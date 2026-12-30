//! Property: a NIP-77 session whose pieces all completed asks the three samples that collect gives by id before it ends
//! (docs/spec/collect.md#spot-checks): the need sample until 3 answers served none of the ids left, the have and the
//! held-elsewhere samples once, each answer read out of the reservation of the session, also at credit 0 on the socket
//! that the session holds, never during a host pause. A request that must dial at credit 0 does not go out: the session
//! ends `no_credit`. Collect judges the need ids (`Judged`), and a served have or held-elsewhere id is `inconsistent`; a
//! `CLOSED` that refuses nothing and an answer with no `EOSE` are not checkable; no ids pass. Collect gets what came of
//! each id whose request went out, before the end (`Report::Checked`).
//! Source of truth: what each replay relay holds and serves (its hostile mode), the `REQ` filters that it logged, and
//! the frames of the tap; never the code of the actor.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use bigbrotr_core::permit::PoolKind;
use bigbrotr_core::refusal::Pause;
use bigbrotr_core::session::Status;
use bigbrotr_core::{Class, Event, EventId, Method, SessionId, Window};
use bigbrotr_net::actor::{IdOutcome, Judged, LocalSet, Report, Samples, SessionEnd, Stop};
use bigbrotr_net::addr::Clock;
use bigbrotr_replay::fixtures::{SYNTHETIC_BASE, synthetic};
use bigbrotr_replay::{Class as ReplayClass, Hostile, Nip77};
use common::DAY;
use common::actor::{POOL_BYTES, Run, config, limits, replay, spawn_sampling};
use common::tap::{Play, Tap, Up, lower_limit};
use tokio::sync::{Notify, oneshot};

/// The window of every session: the generated events lie in its first hour after `SYNTHETIC_BASE`.
const W: Window = Window {
    t_from: SYNTHETIC_BASE - DAY,
    t_to: SYNTHETIC_BASE + DAY,
};
/// The reservation of the answers of the three samples: 3 samples of 20 ids, 2,500 B each
/// (docs/spec/collect.md#spot-checks, docs/spec/flow.md#permits, item 3).
const ANSWERS: u64 = 3 * 20 * 2_500;

/// A replay relay of class nip77 with `corpus`, playing `hostile` when given, behind a tap with `play`; and its actor,
/// whose NIP-77 sessions ask their samples.
async fn relay(
    corpus: &[Event],
    hostile: Option<Hostile>,
    play: Play,
) -> (bigbrotr_replay::Handle, Tap, Run) {
    let mut config = match hostile {
        Some(mode) => config(corpus.to_vec(), 0, vec![mode]),
        None => config(corpus.to_vec(), 1, Vec::new()),
    };
    config.classes = vec![ReplayClass::Nip77(Nip77::default())];
    let net = replay(config).await;
    let tap = Tap::play(net.addr(0), play).await;
    let run = spawn_sampling(tap.addr, limits());
    (net, tap, run)
}

fn local(events: &[&Event]) -> LocalSet {
    LocalSet::from(
        events
            .iter()
            .map(|e| (e.created_at, e.id))
            .collect::<Vec<_>>(),
    )
}

fn ids(events: &[&Event]) -> Vec<EventId> {
    events.iter().map(|e| e.id).collect()
}

/// An id that no relay holds, with a `created_at` inside `W`: a local id that the relay lacks, or an id held only
/// elsewhere.
fn made_up(n: u8) -> (u64, EventId) {
    (SYNTHETIC_BASE + 7, EventId([n; 32]))
}

/// The events that `Hostile::HideFromSet` leaves out of its NIP-77 set: those whose id starts with an even byte (the
/// rule of the replay crate, read again here).
fn hidden(e: &Event) -> bool {
    e.id.0[0].is_multiple_of(2)
}

/// The next report of session `id`: the reports of the live part, which runs beside it, are skipped, and so are
/// refusals, which name no session.
async fn next_of(run: &mut Run, id: SessionId) -> Report {
    loop {
        let r = run.unjudged().await;
        let of = match &r {
            Report::Copy { copy, .. } => Some(copy.session()),
            Report::Skipped(s) => Some(s.session),
            Report::Need { session, .. }
            | Report::Have { session, .. }
            | Report::Piece { session, .. }
            | Report::Cut { session, .. }
            | Report::Bodies { session, .. }
            | Report::Asked { session }
            | Report::Fetched { session, .. }
            | Report::Checkpoint { session, .. }
            | Report::Checked { session, .. }
            | Report::Targets { session, .. }
            | Report::Samples { session, .. } => Some(*session),
            Report::SessionOpen(o) => Some(o.session),
            Report::SessionEnd(e) => Some(e.session),
            Report::Refused { .. }
            | Report::Dial(_)
            | Report::Answered { .. }
            | Report::Delivered(_)
            | Report::Mark { .. } => None,
        };
        if of == Some(id) {
            return r;
        }
    }
}

/// The reports of the NIP-77 session `id` up to its `Samples`, on which it waits: the reports before it, and its reply.
async fn to_samples(run: &mut Run, id: SessionId) -> (Vec<Report>, oneshot::Sender<Samples>) {
    match next_of(run, id).await {
        Report::SessionOpen(open) => assert_eq!(open.method, Method::Neg),
        other => panic!("want the open of the session, got {other:?}"),
    }
    let mut before = Vec::new();
    loop {
        match next_of(run, id).await {
            Report::Samples {
                session,
                window,
                reply,
                ..
            } => {
                assert_eq!((session, window), (id, W));
                // After its last piece: the lists of the piece came first.
                assert!(
                    matches!(before.last(), Some(Report::Piece { .. })),
                    "{before:?}"
                );
                return (before, reply);
            }
            Report::SessionEnd(e) => panic!("the session ended before its samples: {e:?}"),
            other => before.push(other),
        }
    }
}

/// The session `id` on `W` against `local`, with the samples `given`: the ids of the copies that it reported after
/// its samples (each a `req` copy of the session), and its end.
async fn sampled(
    run: &mut Run,
    id: SessionId,
    local: LocalSet,
    given: Samples,
) -> (BTreeSet<EventId>, SessionEnd) {
    run.actor.history(W, Class::Nip77, id, Some(local));
    let (_, reply) = to_samples(run, id).await;
    reply.send(given).unwrap();
    after_samples(run, id).await
}

/// The copies of the samples of session `id` and its end.
async fn after_samples(run: &mut Run, id: SessionId) -> (BTreeSet<EventId>, SessionEnd) {
    let (outcomes, end) = outcomes(run, id).await;
    (outcomes.map(|[served, ..]| served).unwrap_or_default(), end)
}

/// The open of session `id`, which goes on where the last one stopped.
async fn goes_on(run: &mut Run, id: SessionId) {
    match next_of(run, id).await {
        Report::SessionOpen(open) => assert!(open.resumes),
        other => panic!("want the open of the session, got {other:?}"),
    }
}

/// What came of the ids of the samples of session `id`, as collect gets it: served, not served, not checkable; `None`
/// when no request went out. And its end. The served ids are those of the copies that came before it.
async fn outcomes(run: &mut Run, id: SessionId) -> (Option<[BTreeSet<EventId>; 3]>, SessionEnd) {
    judged(run, id, Judged::Passed).await
}

/// `outcomes`, of a session whose need sample collect judges `verdict`.
async fn judged(
    run: &mut Run,
    id: SessionId,
    verdict: Judged,
) -> (Option<[BTreeSet<EventId>; 3]>, SessionEnd) {
    let mut copies = BTreeSet::new();
    let mut outcomes = None;
    let end = loop {
        match next_of(run, id).await {
            Report::Copy { copy, .. } => {
                assert_eq!(copy.method(), Method::Req);
                assert!(outcomes.is_none(), "a copy after what came of the samples");
                copies.insert(copy.event().id);
            }
            Report::Checked { ids, reply, .. } => {
                if let Some(reply) = reply {
                    reply.send(verdict.clone()).unwrap();
                }
                let of = |outcome| {
                    let of = ids.iter().filter(|c| c.outcome == outcome);
                    of.map(|c| c.id).collect::<BTreeSet<EventId>>()
                };
                let lists = [
                    IdOutcome::Served,
                    IdOutcome::NotServed,
                    IdOutcome::NotCheckable,
                ]
                .map(of);
                let all: usize = lists.iter().map(BTreeSet::len).sum();
                assert_eq!(all, ids.len(), "an id twice");
                assert!(outcomes.replace(lists).is_none(), "one report a session");
            }
            Report::SessionEnd(end) => break end,
            other => panic!("want the copies of the samples, got {other:?}"),
        }
    };
    assert_eq!((end.session, end.method), (id, Method::Neg));
    if end.status != Status::Ok {
        // A session that does not pass its checks covers nothing.
        assert_eq!(end.window.t_from, end.window.t_to, "{end:?}");
    }
    let served = outcomes.as_ref().map(|[served, ..]| served.clone());
    assert_eq!(served.unwrap_or_default(), copies);
    (outcomes, end)
}

/// The ids of each `REQ` by ids that the relay received, in order.
fn asked(net: &bigbrotr_replay::Handle) -> Vec<BTreeSet<EventId>> {
    net.counters(0)
        .reqs
        .into_iter()
        .flat_map(|q| q.filters)
        .filter_map(|f| f.ids.map(|ids| ids.into_iter().collect()))
        .collect()
}

fn set(ids: &[EventId]) -> BTreeSet<EventId> {
    ids.iter().copied().collect()
}

/// A relay that announces the corpus in its NIP-77 set and serves none of it (`AdvertisePopular`): each need id of
/// the sample is asked 3 times, never served, and the session ends `violation`. Collect gives 25 ids: the actor asks
/// the first 20, the most of a sample.
#[tokio::test(start_paused = true)]
async fn need_never_served_is_violation() {
    let corpus = synthetic(30);
    let (net, _tap, mut run) = relay(&corpus, Some(Hostile::AdvertisePopular), Play::pass()).await;
    run.actor
        .history(W, Class::Nip77, SessionId(101), Some(LocalSet::default()));
    let (before, reply) = to_samples(&mut run, SessionId(101)).await;
    let need: BTreeSet<EventId> = before
        .iter()
        .filter_map(|r| match r {
            Report::Need { ids, .. } => Some(ids.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(need, corpus.iter().map(|e| e.id).collect());
    let given: Vec<EventId> = corpus.iter().take(25).map(|e| e.id).collect();
    reply
        .send(Samples {
            need: given.clone(),
            ..Samples::default()
        })
        .unwrap();
    let (outcomes, end) = judged(&mut run, SessionId(101), Judged::Violation).await;
    assert_eq!(end.status, Status::Violation);
    assert_eq!(asked(&net), vec![set(&given[..20]); 3]);
    let none = BTreeSet::new();
    assert_eq!(outcomes, Some([none.clone(), set(&given[..20]), none]));
}

/// A normal relay: the first request asks the three samples together, a need id that its answer did not bring (the
/// tap drops the first copy of `a`) is asked again alone and served, the have and held-elsewhere ids that the relay
/// does not hold are not served: the session ends `ok` and covers its window, and the served ids are `req` copies of
/// it, counted in `found`.
#[tokio::test(start_paused = true)]
async fn need_served_again_and_absent_ids_pass() {
    let corpus = synthetic(30);
    let (a, b, c) = (corpus[0].id, corpus[1].id, corpus[2].id);
    let first = AtomicBool::new(true);
    let a_hex = hex::encode(a.0);
    let play = Play {
        down: Box::new(move |text| {
            let drop = text.starts_with(r#"["EVENT""#)
                && text.contains(&a_hex)
                && first.swap(false, Ordering::SeqCst);
            (!drop).then(|| text.to_owned())
        }),
        ..Play::pass()
    };
    let (net, _tap, mut run) = relay(&corpus, None, play).await;
    let seen: Vec<&Event> = corpus.iter().skip(3).collect();
    let mut set_of = local(&seen);
    let lacked = made_up(0xa1);
    set_of.ids.push(lacked);
    let elsewhere = made_up(0xe1).1;
    let given = Samples {
        need: vec![a, b],
        have: vec![lacked.1],
        elsewhere: vec![elsewhere],
    };
    run.actor
        .history(W, Class::Nip77, SessionId(101), Some(set_of));
    let (_, reply) = to_samples(&mut run, SessionId(101)).await;
    reply.send(given).unwrap();
    let (outcomes, end) = outcomes(&mut run, SessionId(101)).await;
    assert_eq!((end.status, end.window), (Status::Ok, W));
    let absent = set(&[lacked.1, elsewhere]);
    assert_eq!(
        outcomes,
        Some([set(&[a, b]), absent, BTreeSet::new()]),
        "`a` came with its second request"
    );
    assert_eq!(end.found, 2);
    assert_eq!(
        asked(&net),
        vec![set(&[a, b, lacked.1, elsewhere]), set(&[a])]
    );
    // `c` was in the need list, not in the sample: never asked.
    assert!(asked(&net).iter().all(|ids| !ids.contains(&c)));
}

/// A relay that serves at most 5 events per filter (`max_limit`, NIP-11) and holds the 20 need ids of the sample: each
/// answer that serves some of them can be a cut and counts no attempt, so 4 requests serve all, and the session ends
/// `ok`. The have and the held-elsewhere id go out in the first request
/// only. Hostile: with 6 need ids that the relay announces and never serves beside 9 that it serves, the ids left get
/// their 3 attempts after the cut answers, and the session ends `violation`. Race: the relay closes the socket on the
/// request after a cut answer: the ids left are not checkable, and the session ends `ok`. Source of truth: the corpus,
/// the `REQ`s in the log of the tap, and the filters that the relay got.
#[tokio::test(start_paused = true)]
async fn cut_need_sample_counts_no_attempt() {
    let corpus = synthetic(20);
    let absent: Vec<EventId> = (0xb1..=0xb6).map(|n| EventId([n; 32])).collect();
    let once = [made_up(0xa1).1, made_up(0xe1).1];
    let mut some = ids(&corpus.iter().take(9).collect::<Vec<_>>());
    some.extend(&absent);
    let all = ids(&corpus.iter().collect::<Vec<_>>());
    let cases = [
        ("cut", all.clone(), 4, Status::Ok),
        ("absent", some, 5, Status::Violation),
        ("closed", all, 2, Status::Ok),
    ];
    for (case, need, requests, status) in cases {
        let nth = AtomicUsize::new(0);
        let play = Play {
            up: Box::new(move |text| {
                if text.contains(r#""ids":"#) {
                    let n = nth.fetch_add(1, Ordering::SeqCst);
                    if case == "closed" && n == 1 {
                        return Up::Close;
                    }
                }
                Up::Pass(lower_limit(text, 5))
            }),
            ..Play::pass()
        };
        let (net, tap, mut run) = relay(&corpus, None, play).await;
        let given = Samples {
            need,
            have: vec![once[0]],
            elsewhere: vec![once[1]],
        };
        run.actor
            .history(W, Class::Nip77, SessionId(101), Some(LocalSet::default()));
        let (_, reply) = to_samples(&mut run, SessionId(101)).await;
        reply.send(given).unwrap();
        let verdict = match status {
            Status::Violation => Judged::Violation,
            _ => Judged::Passed,
        };
        let (outcomes, end) = judged(&mut run, SessionId(101), verdict).await;
        assert_eq!(end.status, status, "{case}");
        // Served, not served (the have and the held-elsewhere id with them), not checkable.
        let want = match case {
            "cut" => [20, 2, 0],
            "absent" => [9, 6 + 2, 0],
            _ => [5, 2, 15],
        };
        assert_eq!(outcomes.unwrap().map(|ids| ids.len()), want, "{case}");
        let sent = tap
            .history()
            .iter()
            .filter(|f| f.out && f.head().0 == "REQ")
            .count();
        assert_eq!(sent, requests, "{case}");
        // The second request of `closed` did not reach the relay.
        let asked = asked(&net);
        assert!(set(&once).is_subset(&asked[0]), "{case}");
        assert!(
            asked[1..].iter().all(|ids| ids.is_disjoint(&set(&once))),
            "{case}"
        );
    }
}

/// Collect names more need ids after a sample with one that the relay did not serve: they go out 500 a request, each id
/// until 3 answers served none of those left, never the ids of the sample again, and come to collect in one more
/// report; then collect gives the status. Restricted: with a served have id the session is `inconsistent` already, so
/// it asks none of them. A second answer of collect that names more goes the same way. Source of truth: the corpus of
/// the relay, and the filters that it got.
#[tokio::test(start_paused = true)]
async fn more_need_ids_that_collect_names() {
    let corpus = synthetic(720);
    let held = ids(&corpus.iter().collect::<Vec<_>>());
    let absent: Vec<EventId> = (0xb1..=0xb3).map(|n| EventId([n; 32])).collect();
    for (verdict, status) in [
        (Judged::Passed, Status::Ok),
        (Judged::Violation, Status::Violation),
    ] {
        let (net, _tap, mut run) = relay(&corpus, None, Play::pass()).await;
        run.actor
            .history(W, Class::Nip77, SessionId(101), Some(LocalSet::default()));
        let (_, reply) = to_samples(&mut run, SessionId(101)).await;
        let sample: Vec<EventId> = [&held[..19], &absent[..1]].concat();
        reply
            .send(Samples {
                need: sample.clone(),
                ..Samples::default()
            })
            .unwrap();
        // 499 and one absent id in the first request, 201 and one absent id in the second.
        let more: Vec<EventId> =
            [&held[19..518], &absent[1..2], &held[518..719], &absent[2..]].concat();
        let mut answers = vec![verdict, Judged::Ask(more.clone())];
        let mut came = Vec::new();
        let end = loop {
            match next_of(&mut run, SessionId(101)).await {
                Report::Checked { ids, reply, .. } => {
                    let of = |o| ids.iter().filter(move |c| c.outcome == o).map(|c| c.id);
                    came.push((
                        of(IdOutcome::Served).collect::<BTreeSet<_>>(),
                        of(IdOutcome::NotServed).collect::<BTreeSet<_>>(),
                    ));
                    assert_eq!(
                        came.last().unwrap().0.len() + came.last().unwrap().1.len(),
                        ids.len()
                    );
                    reply.unwrap().send(answers.pop().unwrap()).unwrap();
                }
                Report::Copy { .. } => {}
                Report::SessionEnd(end) => break end,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(end.status, status);
        assert_eq!(
            came,
            [
                (set(&held[..19]), set(&absent[..1])),
                (set(&held[19..719]), set(&absent[1..])),
            ]
        );
        let last = |id: usize| set(&absent[id..=id]);
        let want = [
            vec![set(&sample), last(0), last(0), last(0)],
            vec![set(&more[..500]), last(1), last(1), last(1)],
            vec![set(&more[500..]), last(2), last(2), last(2)],
        ];
        assert_eq!(asked(&net), want.concat());
    }

    let (net, _tap, mut run) = relay(&corpus, None, Play::pass()).await;
    run.actor
        .history(W, Class::Nip77, SessionId(101), Some(LocalSet::default()));
    let (_, reply) = to_samples(&mut run, SessionId(101)).await;
    let given = Samples {
        need: vec![absent[0]],
        have: vec![held[0]],
        ..Samples::default()
    };
    reply.send(given).unwrap();
    let more = Judged::Ask(held[1..].to_vec());
    let (_, end) = judged(&mut run, SessionId(101), more).await;
    assert_eq!(end.status, Status::Inconsistent);
    assert!(asked(&net).iter().all(|ids| !ids.contains(&held[1])));
}

/// A relay that leaves half of its events out of its NIP-77 set and serves them by id (`HideFromSet`): a hidden event
/// seen there is a have id, and served it ends the session `inconsistent`; a hidden event never seen there is held
/// elsewhere, and served it ends the session `inconsistent` too; an id held elsewhere that the relay does not have
/// passes.
#[tokio::test(start_paused = true)]
async fn served_have_or_elsewhere_is_inconsistent() {
    let corpus = synthetic(40);
    let hide = Hostile::HideFromSet { broad_req: false };
    let (_net, _tap, mut run) = relay(&corpus, Some(hide), Play::pass()).await;
    let gone: Vec<&Event> = corpus.iter().filter(|e| hidden(e)).take(3).collect();
    assert_eq!(gone.len(), 3);
    let shown: Vec<&Event> = corpus.iter().filter(|e| !hidden(e)).collect();

    // Seen there: the relay's set lacks them, so they are have ids.
    let all: Vec<&Event> = corpus.iter().collect();
    run.actor
        .history(W, Class::Nip77, SessionId(101), Some(local(&all)));
    let (before, reply) = to_samples(&mut run, SessionId(101)).await;
    let have: BTreeSet<EventId> = before
        .iter()
        .filter_map(|r| match r {
            Report::Have { ids, .. } => Some(ids.iter().map(|(id, _)| *id).collect::<Vec<_>>()),
            _ => None,
        })
        .flatten()
        .collect();
    assert!(set(&ids(&gone)).is_subset(&have));
    reply
        .send(Samples {
            have: ids(&gone),
            ..Samples::default()
        })
        .unwrap();
    let (copies, end) = after_samples(&mut run, SessionId(101)).await;
    assert_eq!(end.status, Status::Inconsistent);
    assert_eq!(copies, set(&ids(&gone)));

    // Never seen there: in no list of the session, held from other relays.
    let given = Samples {
        elsewhere: ids(&gone),
        ..Samples::default()
    };
    let (copies, end) = sampled(&mut run, SessionId(102), local(&shown), given).await;
    assert_eq!(end.status, Status::Inconsistent);
    assert_eq!(copies, set(&ids(&gone)));

    let given = Samples {
        elsewhere: vec![made_up(0xe2).1],
        ..Samples::default()
    };
    let (copies, end) = sampled(&mut run, SessionId(103), local(&shown), given).await;
    assert_eq!((end.status, end.window), (Status::Ok, W));
    assert!(copies.is_empty());
}

/// The tap answers each `REQ` by ids of the actor in place of a relay that never serves its need ids
/// (`AdvertisePopular`): with `CLOSED` `auth-required:`, `restricted:` or another prefix, or with nothing at all. The
/// ids of every sample are then not checkable: asked once, they change no status, and the session ends `ok`. So are the
/// have and the held-elsewhere ids of a session with no need sample, which no need id shows.
#[tokio::test(start_paused = true)]
async fn refused_and_silent_answers_are_not_checkable() {
    let corpus = synthetic(10);
    for answer in [
        Some("auth-required: we only serve members"),
        Some("restricted: not for you"),
        Some("error: internal"),
        None,
    ] {
        let play = Play {
            up: Box::new(move |text| {
                if !(text.starts_with(r#"["REQ""#) && text.contains(r#""ids""#)) {
                    return Up::Pass(text.to_owned());
                }
                let sub = text.split('"').nth(3).unwrap();
                match answer {
                    Some(why) => Up::Answer(format!(r#"["CLOSED","{sub}","{why}"]"#)),
                    None => Up::Later(Vec::new()),
                }
            }),
            ..Play::pass()
        };
        let (_net, tap, mut run) = relay(&corpus, Some(Hostile::AdvertisePopular), play).await;
        let once = Samples {
            have: vec![made_up(0xa1).1],
            elsewhere: vec![made_up(0xe1).1],
            ..Samples::default()
        };
        let all = Samples {
            need: vec![corpus[0].id, corpus[1].id],
            ..once.clone()
        };
        for (n, given) in [(1, all), (2, once)] {
            let id = SessionId(100 + n);
            let asked = [&given.need, &given.have, &given.elsewhere].map(|ids| ids.clone());
            run.actor
                .history(W, Class::Nip77, id, Some(LocalSet::default()));
            let (_, reply) = to_samples(&mut run, id).await;
            reply.send(given).unwrap();
            let (outcomes, end) = outcomes(&mut run, id).await;
            assert_eq!((end.status, end.window), (Status::Ok, W), "{answer:?}");
            let none = BTreeSet::new();
            let want = [none.clone(), none, set(&asked.concat())];
            assert_eq!(outcomes, Some(want), "{answer:?}");
            let requests = tap
                .history()
                .iter()
                .filter(|f| f.out && f.head().0 == "REQ")
                .count();
            assert_eq!(requests, usize::try_from(n).unwrap(), "{answer:?}");
        }
    }
}

/// No ids, or a reply that collect drops: nothing to test, the checks pass, and no `REQ` goes out.
#[tokio::test(start_paused = true)]
async fn no_ids_pass() {
    let corpus = synthetic(10);
    let (net, _tap, mut run) = relay(&corpus, Some(Hostile::AdvertisePopular), Play::pass()).await;
    let (copies, end) = sampled(
        &mut run,
        SessionId(101),
        LocalSet::default(),
        Samples::default(),
    )
    .await;
    assert_eq!((end.status, end.window), (Status::Ok, W));
    assert!(copies.is_empty());

    run.actor
        .history(W, Class::Nip77, SessionId(102), Some(LocalSet::default()));
    let (_, reply) = to_samples(&mut run, SessionId(102)).await;
    drop(reply);
    let (none, end) = outcomes(&mut run, SessionId(102)).await;
    assert_eq!((end.status, end.window), (Status::Ok, W));
    assert_eq!(none, None);
    assert!(asked(&net).is_empty());
}

/// The session reserves the answers of its samples at its start and holds them for its life: at the samples the history
/// pool holds that reservation alone, the local set nothing of it (docs/spec/flow.md#neg-lists), and at its end
/// nothing. At credit 0 the samples still go out and are
/// read from it: a served need id passes and a served have id ends the session `inconsistent`. A relay whose first
/// message is larger than the reservation (`Huge`) ends a session at credit 0 `no_credit`; the next one, with credit,
/// asks the same samples and nothing else, the same answer takes a top-up, and it passes.
#[tokio::test(start_paused = true)]
async fn samples_read_the_reservation_at_credit_0() {
    let corpus = synthetic(40);
    let hide = Hostile::HideFromSet { broad_req: false };
    let (_net, _tap, mut run) = relay(&corpus, Some(hide), Play::pass()).await;
    let shown: Vec<&Event> = corpus.iter().filter(|e| !hidden(e)).collect();
    let gone = corpus.iter().find(|e| hidden(e)).unwrap();
    // The need list is `shown[0]`; the hidden events are have ids.
    let seen: Vec<&Event> = corpus.iter().filter(|e| e.id != shown[0].id).collect();
    run.actor
        .history(W, Class::Nip77, SessionId(101), Some(local(&seen)));
    let (_, reply) = to_samples(&mut run, SessionId(101)).await;
    assert_eq!(run.pool.in_use(PoolKind::History), ANSWERS);
    run.pool.credit().set(0);
    reply
        .send(Samples {
            need: vec![shown[0].id],
            have: vec![gone.id],
            ..Samples::default()
        })
        .unwrap();
    let (copies, end) = after_samples(&mut run, SessionId(101)).await;
    assert_eq!(end.status, Status::Inconsistent);
    assert_eq!(copies, set(&[shown[0].id, gone.id]));
    assert_eq!(run.pool.in_use(PoolKind::History), 0);

    let huge = Hostile::Huge {
        bytes: usize::try_from(ANSWERS).unwrap() + 10_000,
    };
    let (_net, _tap, mut run) = relay(&corpus, Some(huge), Play::pass()).await;
    let need = corpus[0].id;
    let seen: Vec<&Event> = corpus.iter().skip(1).collect();
    run.actor
        .history(W, Class::Nip77, SessionId(101), Some(local(&seen)));
    let (_, reply) = to_samples(&mut run, SessionId(101)).await;
    run.pool.credit().set(0);
    reply
        .send(Samples {
            need: vec![need],
            ..Samples::default()
        })
        .unwrap();
    let (copies, end) = after_samples(&mut run, SessionId(101)).await;
    assert_eq!(end.status, Status::NoCredit);
    assert!(copies.is_empty());

    run.pool.credit().set(POOL_BYTES);
    run.actor
        .history(W, Class::Nip77, SessionId(102), Some(local(&seen)));
    goes_on(&mut run, SessionId(102)).await;
    let (copies, end) = after_samples(&mut run, SessionId(102)).await;
    assert_eq!((end.status, end.window), (Status::Ok, W));
    assert_eq!(end.pages, 1);
    assert_eq!(copies, set(&[need]));
}

/// The second request of the samples must dial: the host of the relay resets the history connection right after the
/// answer to the first one, so the `CLOSE` before the second fails and the socket is gone. The governor removed the
/// credit while the session waited for collect. The dial gives the reservation of the answers back,
/// and at credit 0 it does not come back: the second request does not go out, and the session ends
/// `no_credit` with no wait for credit (docs/spec/collect.md#spot-checks), holding no permit. Before the fix the
/// session waited for credit with no end. The need id is one that the relay lacks, so it is asked again: by the next
/// session, with credit, which has two attempts left.
#[tokio::test(start_paused = true)]
async fn samples_that_must_dial_at_credit_0() {
    let corpus = synthetic(10);
    // The subscription of the first `REQ` by ids, and the reset of the tap, which exists only after `play`.
    let first: Arc<Mutex<Option<String>>> = Arc::default();
    let reset: Arc<OnceLock<Arc<Notify>>> = Arc::default();
    let (asked_on, answered_on, resets) = (first.clone(), first.clone(), reset.clone());
    let play = Play {
        up: Box::new(move |text| {
            if text.starts_with(r#"["REQ""#) && text.contains(r#""ids""#) {
                let sub = text.split('"').nth(3).unwrap().to_owned();
                asked_on.lock().unwrap().get_or_insert(sub);
            }
            Up::Pass(text.to_owned())
        }),
        down: Box::new(move |text| {
            let first = answered_on.lock().unwrap().clone();
            if first.is_some_and(|sub| text.starts_with(&format!(r#"["EOSE","{sub}""#))) {
                resets.get().unwrap().notify_waiters();
            }
            Some(text.to_owned())
        }),
    };
    let (net, tap, mut run) = relay(&corpus, None, play).await;
    assert!(reset.set(tap.reset.clone()).is_ok());
    let seen: Vec<&Event> = corpus.iter().collect();
    run.actor
        .history(W, Class::Nip77, SessionId(101), Some(local(&seen)));
    let (_, reply) = to_samples(&mut run, SessionId(101)).await;
    run.pool.credit().set(0);
    let need = made_up(0xa1).1;
    reply
        .send(Samples {
            need: vec![need],
            ..Samples::default()
        })
        .unwrap();
    let (outcomes, end) = outcomes(&mut run, SessionId(101)).await;
    assert_eq!(end.status, Status::NoCredit);
    assert!(end.parked);
    assert_eq!(outcomes, None);
    assert_eq!(
        asked(&net),
        vec![set(&[need])],
        "one request of the samples"
    );
    assert_eq!(run.pool.in_use(PoolKind::History), 0);

    run.pool.credit().set(POOL_BYTES);
    run.actor
        .history(W, Class::Nip77, SessionId(102), Some(local(&seen)));
    goes_on(&mut run, SessionId(102)).await;
    let (outcomes, end) = self::outcomes(&mut run, SessionId(102)).await;
    assert_eq!((end.status, end.window), (Status::Ok, W));
    let none = BTreeSet::new();
    assert_eq!(outcomes, Some([none.clone(), set(&[need]), none]));
    assert_eq!(asked(&net).len(), 3);
}

/// A host pause that begins while the session waits for collect: no sample goes out, and the session ends
/// `refused`, covering nothing.
#[tokio::test(start_paused = true)]
async fn host_pause_stops_the_samples() {
    let corpus = synthetic(10);
    let (net, _tap, mut run) = relay(&corpus, None, Play::pass()).await;
    let seen: Vec<&Event> = corpus.iter().skip(1).collect();
    run.actor
        .history(W, Class::Nip77, SessionId(101), Some(local(&seen)));
    let (_, reply) = to_samples(&mut run, SessionId(101)).await;
    let pause = Pause {
        until_ms: run.clock.unix_ms() + 600_000,
        wait_s: 600,
    };
    run.table.pause(&run.url, pause);
    reply
        .send(Samples {
            need: vec![corpus[0].id],
            ..Samples::default()
        })
        .unwrap();
    let (none, end) = outcomes(&mut run, SessionId(101)).await;
    assert_eq!(end.status, Status::Refused);
    assert_eq!(none, None);
    assert!(asked(&net).is_empty());
}

/// An audit that the relay refuses in its checks: no next session goes on with them, so collect gets what came of each id
/// that went out before the end. A need id that the relay lacks, asked a second time and refused then, is not checkable,
/// and so is a have id of the refused request; the have ids of the first request are not served. Source of truth:
/// docs/spec/data.md#samples ("One row per id asked per session"); the ids that the relay got.
#[tokio::test(start_paused = true)]
async fn a_refused_audit_gives_what_came() {
    let corpus = synthetic(10);
    let seen: Vec<&Event> = corpus.iter().collect();
    // 41 have ids are one more than the first request takes.
    let have: Vec<EventId> = (1..=41).map(|n| made_up(n).1).collect();
    let need = made_up(0xa1).1;
    for (need, refused_at) in [(vec![need], 1), (Vec::new(), 1), (vec![need], 0)] {
        let requests = AtomicUsize::new(0);
        let play = Play {
            up: Box::new(move |text| {
                if !(text.starts_with(r#"["REQ""#) && text.contains(r#""ids""#)) {
                    return Up::Pass(text.to_owned());
                }
                let sub = text.split('"').nth(3).unwrap();
                match requests.fetch_add(1, Ordering::SeqCst) == refused_at {
                    true => Up::Answer(format!(r#"["CLOSED","{sub}","rate-limited: slow down"]"#)),
                    false => Up::Pass(text.to_owned()),
                }
            }),
            ..Play::pass()
        };
        let (_net, _tap, mut run) = relay(&corpus, None, play).await;
        run.actor.audit(W, SessionId(101), local(&seen));
        let (_, reply) = to_samples(&mut run, SessionId(101)).await;
        let given = Samples {
            need: need.clone(),
            have: have.clone(),
            ..Samples::default()
        };
        reply.send(given).unwrap();
        let (came, end) = outcomes(&mut run, SessionId(101)).await;
        assert_eq!((end.status, end.parked), (Status::Refused, false));
        let first = [&need[..], &have[..40]].concat();
        let want = match (refused_at, need.is_empty()) {
            (0, _) => [Vec::new(), first],
            (_, false) => [have[..40].to_vec(), need],
            (_, true) => [have[..40].to_vec(), have[40..].to_vec()],
        };
        let [none, lost] = want.map(|ids| set(&ids));
        assert_eq!(came, Some([BTreeSet::new(), none, lost]), "{refused_at}");
    }
}

/// `stop` while the session waits for collect: it ends `interrupted` at that instant, covering nothing, and every
/// permit returns.
#[tokio::test(start_paused = true)]
async fn stop_while_samples_wait() {
    let corpus = synthetic(10);
    let (_net, _tap, mut run) = relay(&corpus, None, Play::pass()).await;
    run.actor
        .history(W, Class::Nip77, SessionId(101), Some(LocalSet::default()));
    // The reply stays unanswered while the actor stops.
    let (_, _reply) = to_samples(&mut run, SessionId(101)).await;
    let stopped_ms = run.clock.unix_ms();
    let pool = run.pool.clone();
    let rest = run.stop(Stop::Removed).await;
    let end = rest
        .iter()
        .find_map(|r| match r {
            Report::SessionEnd(e) if e.method == Method::Neg => Some(e),
            _ => None,
        })
        .unwrap();
    assert_eq!(end.status, Status::Interrupted);
    assert_eq!(end.window.t_from, end.window.t_to);
    assert_eq!(end.ended_ms, stopped_ms);
    for kind in [PoolKind::Live, PoolKind::History, PoolKind::Message] {
        assert_eq!(pool.in_use(kind), 0, "{kind:?}");
    }
}

/// A relay that sends each served event twice, the second copy with a bad signature (`ForgedCopy`): the samples
/// count in the 1% rule of the session, which ends `violation`, and its sightings of the served bodies are kept.
#[tokio::test(start_paused = true)]
async fn forged_sample_copies_are_violation() {
    let corpus = synthetic(30);
    let (_net, _tap, mut run) = relay(&corpus, Some(Hostile::ForgedCopy), Play::pass()).await;
    let need: Vec<&Event> = corpus.iter().take(20).collect();
    let seen: Vec<&Event> = corpus.iter().skip(20).collect();
    let have = made_up(0xa1).1;
    let given = Samples {
        need: ids(&need),
        have: vec![have],
        ..Samples::default()
    };
    run.actor
        .history(W, Class::Nip77, SessionId(101), Some(local(&seen)));
    let (_, reply) = to_samples(&mut run, SessionId(101)).await;
    reply.send(given).unwrap();
    let (came, end) = outcomes(&mut run, SessionId(101)).await;
    assert_eq!(end.status, Status::Violation);
    let [served, _, not_checkable] = came.unwrap();
    assert!(!served.is_empty());
    assert_eq!(not_checkable, set(&[have]));
    assert!(
        end.rejected.get("bad_sig").copied().unwrap_or(0) >= 10,
        "{end:?}"
    );
}

/// What came of the targets of the session `id`, `None` when no request for them went out, and its end.
async fn targets(run: &mut Run, id: SessionId) -> (Option<[BTreeSet<EventId>; 2]>, SessionEnd) {
    let mut came = None;
    loop {
        match next_of(run, id).await {
            Report::Targets { ids, .. } => {
                let of = |outcome| {
                    let of = ids.iter().filter(|c| c.outcome == outcome);
                    of.map(|c| c.id).collect::<BTreeSet<EventId>>()
                };
                let lists = [IdOutcome::Served, IdOutcome::NotServed].map(of);
                assert!(came.replace(lists).is_none(), "one report a session");
            }
            Report::Checked { reply: Some(r), .. } => r.send(Judged::Passed).unwrap(),
            Report::Checkpoint { .. } => run.actor.check(id, Vec::new()),
            Report::SessionEnd(end) => return (came, end),
            _ => {}
        }
    }
}

/// The targets of deletion requests go out once by id, in a request of their own after the checks, and what came of them
/// changes nothing of the session: one that the relay serves and one that it does not, in a NIP-77 session and in a walk
/// that end `ok`, and in one that ends `inconsistent` by its samples. Those that collect gave another session are not
/// asked.
#[tokio::test(start_paused = true)]
async fn targets_change_no_end() {
    let corpus = synthetic(30);
    let (net, _tap, mut run) = relay(&corpus, None, Play::pass()).await;
    let (held, lost) = (corpus[0].id, made_up(0xd1).1);
    let want = Some([set(&[held]), set(&[lost])]);
    for (id, class, status) in [
        (101, Class::Nip77, Status::Ok),
        (102, Class::Paged, Status::Ok),
        (103, Class::Nip77, Status::Inconsistent),
    ] {
        let id = SessionId(id);
        run.actor.targets(SessionId(7), vec![corpus[1].id]);
        run.actor.targets(id, vec![held, lost]);
        let set_of = local(&corpus.iter().collect::<Vec<_>>());
        run.actor.history(W, class, id, Some(set_of));
        if class == Class::Nip77 {
            let (before, reply) = to_samples(&mut run, id).await;
            let sizes = before.iter().find_map(|r| match r {
                Report::Need { local, shared, .. } => Some((*local, *shared)),
                _ => None,
            });
            let oldest = corpus.iter().map(|e| e.created_at).min();
            assert_eq!(sizes, Some((30, oldest)));
            let elsewhere = if status == Status::Ok {
                Vec::new()
            } else {
                vec![corpus[2].id]
            };
            let given = Samples {
                elsewhere,
                ..Samples::default()
            };
            reply.send(given).unwrap();
        }
        let before = asked(&net).len();
        let (came, end) = targets(&mut run, id).await;
        assert_eq!((came, end.status), (want.clone(), status), "{id:?}");
        let now = asked(&net);
        assert_eq!(now.last(), Some(&set(&[held, lost])), "{id:?}");
        let checks = usize::from(status != Status::Ok);
        assert!(now.len() <= before + 1 + checks, "{id:?}: once");
        assert!(now.iter().all(|ids| !ids.contains(&corpus[1].id)));
    }
}
