//! The class probe (docs/spec/collect.md#class): `classify` against the step 5 table written by hand, and the probe
//! of the actor over real sockets against the replay server, on a paused clock. The sources of truth: the replay
//! corpus and its counters (requests, upgrades, NIP-11 GETs), the tap that logs the wire and plays each answer in
//! place of the relay (`common::tap`), and the step 5 table.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::policy::{KindClass, KindList, Kinds, LiveLists, Selector};
use bigbrotr_core::refusal::{Pause, Refusal};
use bigbrotr_core::session::Status;
use bigbrotr_core::sign::Signer;
use bigbrotr_core::{
    Access, Class, Event, EventId, Kind, KindPolicy, Level, Method, SessionId, Window,
};
use bigbrotr_net::actor::status::{NoLive, ReqFilter};
use bigbrotr_net::actor::{Report, Stop, Stored};
use bigbrotr_net::addr::REQUESTS_PER_MINUTE;
use bigbrotr_net::probe::{Answers, End, Form, History, Live, Probe, Probed, Reconciliation, Step};
use bigbrotr_replay::fixtures::{self, SYNTHETIC_BASE};
use bigbrotr_replay::{Class as ReplayClass, Hostile, Nip77, Over, Refusal as Mode};
use common::actor::{
    BASE_MS, Counter, POOL_BYTES, Run, config, identity, replay, spawn, spawn_admitting, spawn_at,
    spawn_probe, spawn_stored, spawn_with, turn,
};
use common::tap::{Frame, Play, Tap, Up};

/// A test that waits longer than this on the paused clock for the probe has lost its actor.
const LOST: Duration = Duration::from_secs(48 * 3_600);
const HOUR: u64 = 3_600;
/// The silence limit of a history request (`Limits::start`).
const SILENT: Duration = Duration::from_secs(30);

/// A step that asks every kind, before any `AUTH`.
const OPEN: Form = Form {
    filter: ReqFilter::All,
    access: Access::Anon,
};

/// Unix seconds of the paused clock at the start of a test.
fn now_s() -> u64 {
    u64::try_from(BASE_MS / 1_000).unwrap()
}

/// Events two hours old at the start of a test: below `until` of step 3, outside the last hour of step 2.
fn old_events(n: usize) -> Vec<Event> {
    fixtures::synthetic_at(n, now_s() - 2 * HOUR)
}

/// The probe of `run` with its steps; `None` when it gave no result.
async fn probed(run: &Run, ids: Vec<EventId>) -> Option<Probed> {
    let result = run.actor.probe(ids);
    let Ok(got) = tokio::time::timeout(LOST, result).await else {
        panic!("the probe never ended");
    };
    got.ok()
}

/// The result of the probe of `run`; `None` when it gave none.
async fn probe(run: &Run, ids: Vec<EventId>) -> Option<Probe> {
    probed(run, ids).await.map(|p| p.probe)
}

/// Step 5 (docs/spec/collect.md#class): step 2 passes → `nip77`; else step 3 passes → `paged`; else `live`; step 4,
/// sent only after an empty step 3, serves an id → the flag. The frame limit is the largest frame of step 2 between
/// 4,096 and 500,000 B; step 1 sets `auth_required` only. Source of truth: that table, by hand, one row per case.
#[test]
fn classify() {
    let probe = |class, auth_required, frame_limit, broad_filters_refused| Probe {
        class,
        auth_required,
        filter: ReqFilter::All,
        frame_limit,
        broad_filters_refused,
    };
    let cases = [
        // Every step passes: nip77 with the measured frame; step 4 was not sent.
        (
            (Live::Eose, Some(125_184), History::Passed),
            probe(Class::Nip77, false, 125_184, false),
        ),
        // A small frame of an empty set, no frame, a frame above strfry's: held in the bounds.
        (
            (Live::Eose, Some(100), History::Passed),
            probe(Class::Nip77, false, 4_096, false),
        ),
        (
            (Live::Eose, Some(0), History::Empty(Some(false))),
            probe(Class::Nip77, false, 4_096, false),
        ),
        (
            (Live::Eose, Some(600_000), History::Passed),
            probe(Class::Nip77, false, 500_000, false),
        ),
        // Step 2 fails, step 3 passes: paged.
        (
            (Live::Eose, None, History::Passed),
            probe(Class::Paged, false, 4_096, false),
        ),
        // Steps 2 and 3 fail: live. A failed step 3 (silence, `CLOSED`, an event above `until`) has no step 4 and
        // no flag; an empty one has none with no id to ask, none with an id not served, the flag with an id served.
        (
            (Live::Eose, None, History::Failed),
            probe(Class::Live, false, 4_096, false),
        ),
        (
            (Live::Eose, None, History::Empty(None)),
            probe(Class::Live, false, 4_096, false),
        ),
        (
            (Live::Eose, None, History::Empty(Some(false))),
            probe(Class::Live, false, 4_096, false),
        ),
        (
            (Live::Eose, None, History::Empty(Some(true))),
            probe(Class::Live, false, 4_096, true),
        ),
        // A flagged relay keeps NIP-77 when step 2 passed.
        (
            (Live::Eose, Some(8_000), History::Empty(Some(true))),
            probe(Class::Nip77, false, 8_000, true),
        ),
        // Step 1 decides no class: a failed step 1 with NIP-77, and AUTH, which sets the flag of access only.
        (
            (Live::Failed, Some(8_000), History::Failed),
            probe(Class::Nip77, false, 8_000, false),
        ),
        (
            (Live::AuthRequired, None, History::Empty(Some(false))),
            probe(Class::Live, true, 4_096, false),
        ),
        (
            (Live::AuthRequired, None, History::Passed),
            probe(Class::Paged, true, 4_096, false),
        ),
    ];
    for ((live, nip77, history), want) in cases {
        let answers = Answers {
            live,
            filter: ReqFilter::All,
            nip77,
            history,
        };
        assert_eq!(bigbrotr_net::probe::classify(&answers), want, "{answers:?}");
    }
}

/// A replay relay that returns its newest event for any `until` fails step 3 and is not class `paged`, while a relay
/// with the same events that obeys `until` is. Both answer `NEG-OPEN` with `NEG-ERR`. Both serve the known id, and
/// neither gets step 4 or the flag: the relay that ignores `until` answered a broad filter with events. Source of
/// truth: the replay corpus (an event two hours old, newer ones above `until`) and the replay's log of requests.
#[tokio::test(start_paused = true)]
async fn until_ignored_is_not_paged() {
    let mut corpus = old_events(5);
    let known = corpus[0].id;
    corpus.extend(fixtures::synthetic(5));
    let mut cfg = config(corpus, 1, vec![Hostile::IgnoreUntil]);
    cfg.classes = vec![ReplayClass::Paged, ReplayClass::Paged];
    let net = replay(cfg).await;

    for (relay, class) in [(0, Class::Paged), (1, Class::Live)] {
        let mut run = spawn(Some((&net, relay)), None);
        assert_eq!(run.open().await.method, Method::Live);
        let Probed { probe: got, steps } = probed(&run, vec![known]).await.unwrap();
        assert_eq!(
            (got.class, got.broad_filters_refused),
            (class, false),
            "relay {relay}"
        );
        // Step 3 got one event: at or below `until` from the relay that obeys it, above it from the other.
        let Step::History {
            events,
            below,
            above,
            ..
        } = steps[2]
        else {
            panic!("{steps:?}");
        };
        let obeys = u32::from(relay == 0);
        assert_eq!(
            (events, below, above),
            (1, obeys, 1 - obeys),
            "relay {relay}"
        );
        // Step 3 asked `until` = now − 1 h and `limit` 1; no step 4 asked an id.
        let asked = net.counters(relay).reqs;
        assert!(
            asked
                .iter()
                .all(|r| r.filters.iter().all(|f| f.ids.is_none())),
            "relay {relay}: step 4 after a step 3 with events"
        );
        let step3 = asked
            .iter()
            .find(|r| r.sub != "live" && r.filters.iter().any(|f| f.until.is_some()))
            .unwrap();
        assert_eq!(step3.filters[0].until, Some(now_s() - HOUR));
        assert_eq!(step3.filters[0].limit, Some(1));
    }
}

/// Step 3 reads an event of a kind at `skip` as any other event (docs/spec/collect.md#class, step 3: "one event
/// arrives with `created_at` ≤ `until`"). Gift wraps (kind 1059) are at `skip`; each relay is class `paged` for
/// replay, so step 2 fails and step 3 decides the class. (a) A relay that obeys `until` holds a note two hours old, a
/// gift wrap at `until` and a note half an hour old: it sends the gift wrap, step 3 passes (`below` 1, `above` 0, the
/// `created_at` of the gift wrap), and the relay is `paged`. (b) A relay that ignores `until` holds the note two hours
/// old and the gift wrap 1 s above `until`, its newest: step 3 fails (`above` 1) and the relay is `live`. Hostile: (c)
/// a relay that ignores `until` and `limit` (the tap answers step 3 in its place) sends the gift wrap 1 s above
/// `until`, then the note two hours old: no pass, as an event above `until` shows a relay that ignores it. A step 3
/// with an event sends no step 4, though a known id is given. The answers are a measurement: the gift wrap, of a kind
/// that relays store, goes to collect as no `Report::Skipped`, as no copy does. Source of truth: the replay
/// corpus with the step 3 rule applied by hand, the tap's answer, and the step 3 request on the wire.
#[tokio::test(start_paused = true)]
async fn skipped_kind_counts_at_step_three() {
    let now = now_s();
    let until = now - HOUR;
    let key = &fixtures::keys()[0];
    let note = fixtures::signed(key, now - 2 * HOUR, Kind(1), Vec::new(), "kept".to_owned());
    let recent = fixtures::signed(key, now - HOUR / 2, Kind(1), Vec::new(), "new".to_owned());
    let wrap = |at| fixtures::signed(key, at, Kind(1_059), Vec::new(), "wrapped".to_owned());
    let (below, above) = (wrap(until), wrap(until + 1));
    let json = |e: &Event| String::from_utf8(e.to_json()).unwrap();
    let mixed = vec![json(&above), json(&note)];

    let cases = [
        (
            "obeys until",
            vec![note.clone(), below, recent],
            None,
            None,
            (1, 1, 0, Some(until)),
            Class::Paged,
        ),
        (
            "ignores until",
            vec![note.clone(), above],
            Some(Hostile::IgnoreUntil),
            None,
            (1, 0, 1, Some(until + 1)),
            Class::Live,
        ),
        (
            "ignores until and limit",
            vec![note.clone()],
            None,
            Some(mixed),
            (2, 1, 1, Some(until + 1)),
            Class::Live,
        ),
    ];
    for (name, corpus, hostile, answer, counts, class) in cases {
        let mut cfg = config(
            corpus,
            usize::from(hostile.is_none()),
            hostile.into_iter().collect(),
        );
        cfg.classes = vec![ReplayClass::Paged];
        let net = replay(cfg).await;
        let mut play = Play::pass();
        play.up = Box::new(move |text| match (step_of(text), &answer) {
            (Some(3), Some(events)) => {
                let sub = sub_of(text);
                let mut frames: Vec<String> = events
                    .iter()
                    .map(|e| format!(r#"["EVENT","{sub}",{e}]"#))
                    .collect();
                frames.push(format!(r#"["EOSE","{sub}"]"#));
                Up::Later(frames.into_iter().map(|t| (Duration::ZERO, t)).collect())
            }
            _ => Up::Pass(text.to_owned()),
        });
        let tap = Tap::play(net.addr(0), play).await;
        let policy = KindPolicy::new(&[(Selector::Kind(Kind(1_059)), Level::Skip)], Level::Full);
        let mut run = spawn_admitting(tap.addr, policy.unwrap(), Arc::new(|_| None));
        assert_eq!(run.open().await.method, Method::Live, "{name}");
        let Probed { probe: got, steps } = probed(&run, vec![note.id]).await.unwrap();
        assert_eq!(
            (got.class, got.broad_filters_refused),
            (class, false),
            "{name}"
        );
        assert_eq!(numbers(&steps), [1, 2, 3], "{name}");
        assert_eq!(steps_sent(&tap), [1, 2, 3], "{name}");
        let Step::History {
            end,
            events,
            below,
            above,
            created_at,
            ..
        } = steps[2]
        else {
            panic!("{name}: {steps:?}");
        };
        assert_eq!(
            (end, (events, below, above, created_at)),
            (End::Eose, counts),
            "{name}"
        );
        // Step 3 asked every kind, with `until` = now − 1 h and `limit` 1.
        let asked: Vec<String> = tap
            .log()
            .into_iter()
            .filter(|f| f.out && step_of(&f.text) == Some(3))
            .map(|f| f.text)
            .collect();
        let sub = sub_of(&asked[0]).to_owned();
        assert_eq!(
            asked,
            [format!(r#"["REQ","{sub}",{{"until":{until},"limit":1}}]"#)],
            "{name}"
        );
        let rest = run.stop(Stop::Clean).await;
        assert!(
            !rest
                .iter()
                .any(|r| matches!(r, Report::Skipped(_) | Report::Copy { .. })),
            "{name}: {rest:?}"
        );
    }
}

/// The number of each step: 1 to 4.
fn numbers(steps: &[Step]) -> Vec<usize> {
    steps
        .iter()
        .map(|step| match step {
            Step::Live { .. } => 1,
            Step::Nip77 { .. } => 2,
            Step::History { .. } => 3,
            Step::Ids { .. } => 4,
        })
        .collect()
}

/// The steps of the probe equal the request log of the replay relay: one step per request sent and none for a step
/// not sent, in the order of the wire, each with its answer. Four relays: class `nip77` with 2,000 events in the last
/// hour and relay frames of at most 4,096 B, so step 2 takes more than one round; class `paged` with the same events;
/// class `live` (no event older than 1 h) with no id to ask, so no step 4; and `EmptyAnswer` with a known id, which is
/// served at step 4. Source of truth: the replay's counters (`requests`, `reqs`) and its corpus, which gives the
/// NIP-77 set of the last hour and the event of step 3, and the tap's log of the relay's `NEG-MSG`s.
#[tokio::test(start_paused = true)]
async fn reports_steps() {
    let now = now_s();
    let old = old_events(5);
    let known = old[0].id;
    let recent = fixtures::synthetic_at(2_000, now - 3_000);
    let both: Vec<Event> = old.iter().chain(&recent).cloned().collect();
    let small = ReplayClass::Nip77(Nip77 {
        frame_max: 4_096,
        ..Nip77::default()
    });
    let cases = [
        ("nip77", both.clone(), small, None, Vec::new()),
        ("paged", both.clone(), ReplayClass::Paged, None, Vec::new()),
        ("live", recent.clone(), ReplayClass::Paged, None, Vec::new()),
        (
            "empty answer",
            both,
            small,
            Some(Hostile::EmptyAnswer),
            vec![known],
        ),
    ];
    for (name, corpus, class, hostile, ids) in cases {
        let until = now - HOUR;
        // The replay's NIP-77 set of the last hour, and the event that step 3 gets: the newest at or below `until`.
        // `EmptyAnswer` matches nothing to a filter without ids.
        let broad: &[Event] = if hostile.is_some() { &[] } else { &corpus };
        let set = broad
            .iter()
            .filter(|e| (now - HOUR..now).contains(&e.created_at))
            .count();
        let below = broad
            .iter()
            .map(|e| e.created_at)
            .filter(|&at| at <= until)
            .max();
        let mut cfg = config(
            corpus,
            usize::from(hostile.is_none()),
            hostile.into_iter().collect(),
        );
        cfg.classes = vec![class];
        let net = replay(cfg).await;
        let tap = Tap::spawn(net.addr(0), None).await;
        let mut run = spawn_at(Some(tap.addr), None);
        assert_eq!(run.open().await.method, Method::Live);
        let before = net.counters(0);
        let Probed { probe: got, steps } = probed(&run, ids.clone()).await.unwrap();
        let after = net.counters(0);

        // One step per request that the relay received, in the order of the wire.
        assert_eq!(
            after.requests.len() - before.requests.len(),
            steps.len(),
            "{name}: {steps:?}"
        );
        assert_eq!(numbers(&steps), steps_sent(&tap), "{name}");
        let reqs = &after.reqs[before.reqs.len()..];
        let neg_opens = after.requests.len() - before.requests.len() - reqs.len();
        let mut reqs = reqs.iter();
        let (mut nip77s, mut flagged) = (0, false);
        for step in &steps {
            let filter = match step {
                Step::Nip77 { .. } => None,
                _ => Some(&reqs.next().unwrap().filters[0]),
            };
            match (*step, filter) {
                (Step::Live { end, .. }, Some(f)) => {
                    assert_eq!((f.limit, f.until, f.ids.is_none()), (Some(0), None, true));
                    assert_eq!(end, End::Eose, "{name}");
                }
                (Step::Nip77 { done, .. }, None) => {
                    nip77s += 1;
                    let sub = tap
                        .log()
                        .iter()
                        .find(|f| f.out && f.text.starts_with(r#"["NEG-OPEN""#))
                        .map(|f| sub_of(&f.text).to_owned())
                        .unwrap();
                    let rounds = tap
                        .log()
                        .iter()
                        .filter(|f| !f.out && f.head() == ("NEG-MSG", sub.as_str()))
                        .count();
                    match class {
                        ReplayClass::Paged => assert_eq!(done, None, "{name}"),
                        ReplayClass::Nip77(_) => {
                            let done = done.unwrap();
                            // 2,000 ids of 32 B do not fit in one frame of 4,096 B.
                            assert_eq!(rounds > 1, set > 0, "{name}: {rounds} rounds");
                            assert_eq!(
                                (done.rounds, done.ids),
                                (u32::try_from(rounds).unwrap(), u64::try_from(set).unwrap()),
                                "{name}"
                            );
                        }
                    }
                }
                (
                    Step::History {
                        end,
                        events,
                        below: under,
                        above,
                        created_at,
                        ..
                    },
                    Some(f),
                ) => {
                    assert_eq!((f.until, f.limit), (Some(until), Some(1)), "{name}");
                    let n = u32::from(below.is_some());
                    assert_eq!(
                        (end, events, under, above, created_at),
                        (End::Eose, n, n, 0, below),
                        "{name}"
                    );
                }
                (
                    Step::Ids {
                        asked, end, served, ..
                    },
                    Some(f),
                ) => {
                    assert_eq!(f.ids.as_deref(), Some(ids.as_slice()), "{name}");
                    assert_eq!((asked, end, served), (1, End::Eose, 1), "{name}");
                    flagged = true;
                }
                (step, filter) => panic!("{name}: {step:?} against {filter:?}"),
            }
        }
        assert!(reqs.next().is_none(), "{name}: a request with no step");
        assert_eq!((neg_opens, nip77s), (1, 1), "{name}");
        // Step 4 goes out only after an empty step 3 and with an id: here only on the flagged relay.
        assert_eq!(steps.len(), if flagged { 4 } else { 3 }, "{name}");
        assert_eq!(got.broad_filters_refused, flagged, "{name}");
        let want = match (class, below) {
            (ReplayClass::Nip77(_), _) => Class::Nip77,
            (ReplayClass::Paged, Some(_)) => Class::Paged,
            (ReplayClass::Paged, None) => Class::Live,
        };
        assert_eq!(got.class, want, "{name}");
    }
}

/// The reports of the history session `session` to its end; each spot check is answered with no ids.
async fn walk_to_end(run: &mut Run, session: SessionId) -> bigbrotr_net::actor::SessionEnd {
    loop {
        match run.next().await {
            Report::Checkpoint { session: of, .. } if of == session => {
                run.actor.check(session, Vec::new());
            }
            Report::SessionEnd(e) if e.session == session => return e,
            _ => {}
        }
    }
}

/// A replay relay behind a tap that cuts its pages at 300: the first walk asks 500 and measures the cut, which its status
/// holds; the next walk asks 300 and no more; the probe after them forgets the cut, and the walk after it asks more than
/// 300 again and finds it (docs/spec/collect.md#req-walk, rule 4). Source of truth: the `REQ`s on the wire.
#[tokio::test(start_paused = true)]
async fn page_from_short_page() {
    let corpus = fixtures::synthetic(3_000);
    let net = replay(config(corpus, 1, Vec::new())).await;
    let tap = Tap::spawn(net.addr(0), Some(300)).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);

    for n in 0..3 {
        if n == 2 {
            probe(&run, Vec::new()).await.unwrap();
            assert_eq!(run.actor.status().page, None);
        }
        let from = SYNTHETIC_BASE + 1_000 * n;
        let w = Window {
            t_from: from,
            t_to: from + 1_000,
        };
        run.actor.history(w, Class::Paged, SessionId(101 + n), None);
        let end = walk_to_end(&mut run, SessionId(101 + n)).await;
        assert_eq!((end.status, end.window), (Status::Ok, w));
        assert_eq!(run.actor.status().page, Some(300));
    }

    // The limits of the pages of a walk, by the bottom of its window.
    let limits = |from: u64| -> Vec<u32> {
        let since = format!(r#""since":{from},"#);
        let asked = tap.history().into_iter();
        asked
            .filter(|f| f.out && f.head().0 == "REQ" && f.text.contains(&since))
            .map(|f| f.text.split(r#""limit":"#).nth(1).unwrap().to_owned())
            .map(|rest| rest.split('}').next().unwrap().parse().unwrap())
            .collect()
    };
    assert_eq!(limits(SYNTHETIC_BASE)[..3], [500, 500, 300]);
    let second = limits(SYNTHETIC_BASE + 1_000);
    assert!(second.iter().all(|l| *l == 300), "{second:?}");
    assert_eq!(limits(SYNTHETIC_BASE + 2_000)[..4], [300, 600, 600, 300]);
}

/// Which probe step a text of the actor is: 1 to 4, or `None` for any other frame (the live `REQ`, a `CLOSE`).
fn step_of(text: &str) -> Option<usize> {
    if text.starts_with(r#"["NEG-OPEN""#) {
        Some(2)
    } else if !text.starts_with(r#"["REQ""#) || text.starts_with(r#"["REQ","live""#) {
        None
    } else if text.contains(r#""ids":"#) {
        Some(4)
    } else if text.contains(r#""until":"#) {
        Some(3)
    } else {
        Some(1)
    }
}

/// The subscription id of a text of the actor: its second string.
fn sub_of(text: &str) -> &str {
    text.split('"').nth(3).unwrap()
}

/// The probe steps that the tap saw, in order.
fn steps_sent(tap: &Tap) -> Vec<usize> {
    tap.log()
        .iter()
        .filter(|f| f.out)
        .filter_map(|f| step_of(&f.text))
        .collect()
}

/// How the tap answers one probe step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum A {
    /// The replay relay answers: `EOSE`, a completed reconciliation, an event two hours old, the id served.
    Pass,
    /// A wrong answer in place of the relay: `CLOSED error:` (step 1), `NEG-ERR error:` (step 2), an empty `EOSE`
    /// (steps 3 and 4).
    Fail,
    /// No answer.
    Silent,
    /// A refusal: `CLOSED rate-limited:` (steps 1 and 4), `NEG-ERR rate-limited:` (step 2), a rate `NOTICE` (step 3).
    Refused,
}

/// The tap hooks that answer step `k` with `case[k - 1]`.
fn play(case: [A; 4]) -> Play {
    let mut play = Play::pass();
    play.up = Box::new(move |text| {
        let Some(step) = step_of(text) else {
            return Up::Pass(text.to_owned());
        };
        let sub = sub_of(text);
        match (step, case[step - 1]) {
            (_, A::Pass) => Up::Pass(text.to_owned()),
            (_, A::Silent) => Up::Later(Vec::new()),
            (1, A::Fail) => Up::Answer(format!(r#"["CLOSED","{sub}","error: shutting down"]"#)),
            (2, A::Fail) => Up::Answer(format!(r#"["NEG-ERR","{sub}","error: not served"]"#)),
            (2, A::Refused) => {
                Up::Answer(format!(r#"["NEG-ERR","{sub}","rate-limited: slow down"]"#))
            }
            (3, A::Refused) => Up::Answer(r#"["NOTICE","rate limit: slow down"]"#.to_owned()),
            (_, A::Fail) => Up::Answer(format!(r#"["EOSE","{sub}"]"#)),
            (_, A::Refused) => {
                Up::Answer(format!(r#"["CLOSED","{sub}","rate-limited: slow down"]"#))
            }
        }
    });
    play
}

/// How the tap answered a step that the probe gives, read from the step: its number and the answer. A step with no
/// answer ends at its silence limit, so a step 2 that took `SILENT` got none.
fn read(step: &Step) -> (usize, A) {
    let silent = u64::try_from(SILENT.as_millis()).unwrap();
    match *step {
        Step::Live { end: End::Eose, .. } => (1, A::Pass),
        Step::Live {
            end:
                End::Closed {
                    access: false,
                    blocked: false,
                },
            ..
        } => (1, A::Fail),
        Step::Live { end: End::Lost, .. } => (1, A::Silent),
        // The replay relay has nothing in the last hour.
        Step::Nip77 {
            done: Some(Reconciliation { ids: 0, .. }),
            ..
        } => (2, A::Pass),
        Step::Nip77 { done: None, ms, .. } if ms == silent => (2, A::Silent),
        Step::Nip77 { done: None, .. } => (2, A::Fail),
        Step::History {
            end: End::Eose,
            events: 1,
            below: 1,
            above: 0,
            created_at: Some(_),
            ..
        } => (3, A::Pass),
        Step::History {
            end,
            events: 0,
            below: 0,
            above: 0,
            created_at: None,
            ..
        } => (3, if end == End::Eose { A::Fail } else { A::Silent }),
        Step::Ids {
            asked: 1,
            end,
            served,
            ..
        } => match (end, served) {
            (End::Eose, 1) => (4, A::Pass),
            (End::Eose, 0) => (4, A::Fail),
            (End::Lost, 0) => (4, A::Silent),
            _ => panic!("step 4: {step:?}"),
        },
        _ => panic!("{step:?}"),
    }
}

/// Every order of answers: each of the four steps passes, fails, stays silent or refuses (256 cases). The probe sends
/// at most four requests, each with a slot of the host ceiling; step 4 only after an empty step 3 (`Fail`), so a
/// silent or refused step 3 has none; nothing after a refusal, which gives no result and pauses the host; else the
/// class and the flag of step 5, which a silent step 3 or 4 leaves open, and one step per request on the wire with the
/// answer of the case and its time: none on the paused clock for an answer, the silence limit for silence. Source of truth: the tap log, the table
/// counters, and step 5 applied by hand to the case.
#[tokio::test(start_paused = true)]
async fn four_requests_at_most() {
    let corpus = old_events(10);
    let known = corpus[0].id;
    let net = replay(config(corpus, 1, Vec::new())).await;
    let answers = [A::Pass, A::Fail, A::Silent, A::Refused];
    for n in 0..256usize {
        let case = [0, 1, 2, 3].map(|k| answers[(n >> (2 * k)) & 3]);
        let tap = Tap::play(net.addr(0), play(case)).await;
        let mut run = spawn_at(Some(tap.addr), None);
        assert_eq!(run.open().await.method, Method::Live);
        let before = run.metrics.requests.get();
        let got = probed(&run, vec![known]).await;

        let mut want_steps = Vec::new();
        let mut refused = false;
        for step in 1..=4 {
            if step == 4 && case[2] != A::Fail {
                break;
            }
            want_steps.push(step);
            if case[step - 1] == A::Refused {
                refused = true;
                break;
            }
        }
        // The `CLOSE` of a step goes out after its answer; the log is complete once the probe answered.
        let sent = steps_sent(&tap);
        assert_eq!(sent, want_steps, "{case:?}");
        assert!(sent.len() <= 4);
        assert_eq!(
            run.metrics.requests.get() - before,
            u64::try_from(sent.len()).unwrap(),
            "{case:?}: a request without its slot"
        );
        assert_eq!(run.table.paused(&run.url).is_some(), refused, "{case:?}");
        if refused {
            assert_eq!(got, None, "{case:?}: a refusal read as a class");
            continue;
        }
        let class = if case[1] == A::Pass {
            Class::Nip77
        } else if case[2] == A::Pass {
            Class::Paged
        } else {
            Class::Live
        };
        let got = got.unwrap_or_else(|| panic!("{case:?}: no result"));
        let settled = match (case[2], case[3]) {
            (A::Pass, _) => Some(false),
            (A::Fail, A::Pass) => Some(true),
            (A::Fail, A::Fail) => Some(false),
            _ => None,
        };
        assert_eq!(got.broad_filters(), settled, "{case:?}");
        let Probed { probe: got, steps } = got;
        let answered: Vec<(usize, A)> = steps.iter().map(read).collect();
        let want: Vec<(usize, A)> = sent.iter().map(|&k| (k, case[k - 1])).collect();
        assert_eq!(answered, want, "{case:?}");
        for step in &steps {
            let ms = if read(step).1 == A::Silent {
                SILENT
            } else {
                Duration::ZERO
            };
            assert_eq!(
                step.ms(),
                u64::try_from(ms.as_millis()).unwrap(),
                "{case:?}: {step:?}"
            );
        }
        assert_eq!(got.class, class, "{case:?}");
        assert_eq!(
            got.broad_filters_refused,
            case[2] == A::Fail && case[3] == A::Pass,
            "{case:?}"
        );
        assert!(!got.auth_required);
        // The replay relay has nothing in the last hour: its frames are small, so the frame limit is the least.
        assert_eq!(got.frame_limit, 4_096);
    }
}

/// The steps wait for the host ceiling: with the 18 slots of the minute taken, the first step goes out only when the
/// minute has passed, and its time does not hold that wait. Source of truth: the time the replay relay counted the
/// request.
#[tokio::test(start_paused = true)]
async fn steps_wait_for_the_ceiling() {
    let net = replay(config(old_events(3), 1, Vec::new())).await;
    let mut run = spawn(Some((&net, 0)), None);
    assert_eq!(run.open().await.method, Method::Live);
    let full = tokio::time::Instant::now();
    for _ in 0..REQUESTS_PER_MINUTE {
        let _slot = run.table.request(&run.url).await.unwrap();
    }
    let Probed { probe: got, steps } = probed(&run, Vec::new()).await.unwrap();
    assert_eq!(got.class, Class::Nip77);
    let times = net.counters(0).requests;
    assert_eq!(times.len(), 1 + 3, "the live REQ and three steps");
    assert!(times[1] >= full + Duration::from_secs(60), "{times:?}");
    // The time of a step runs from its send: the wait for the ceiling is not in it.
    assert_eq!(steps.iter().map(Step::ms).collect::<Vec<_>>(), [0, 0, 0]);
}

/// A relay flagged `broad filters refused` (replay `EmptyAnswer` with a known id: every broad filter gets an empty
/// answer, the id is served): four requests, class `nip77` kept since its NIP-77 set is empty but served, the live
/// session ends at the result, and no live `REQ` goes out after it, for an hour. A later probe of the same relay,
/// now normal, clears the flag and the live subscription comes back. Between the two the status names the flag as the
/// cause (`no_live`). Source of truth: the replay counters.
#[tokio::test(start_paused = true)]
async fn flagged_relay_has_no_live_req() {
    let corpus = old_events(10);
    let known = corpus[0].id;
    let net = replay(config(corpus, 0, vec![Hostile::EmptyAnswer])).await;
    let mut run = spawn(Some((&net, 0)), None);
    let live = run.open().await;
    assert_eq!(live.method, Method::Live);
    let asked = net.counters(0).requests.len();

    let got = probe(&run, vec![known]).await.unwrap();
    assert_eq!((got.class, got.broad_filters_refused), (Class::Nip77, true));
    let c = net.counters(0);
    assert_eq!(c.requests.len() - asked, 4);
    let flagged_at = run.clock.unix_ms_at(tokio::time::Instant::now());
    let end = run.end().await;
    assert_eq!(
        (end.session, end.status, end.ended_ms),
        (live.session, Status::Interrupted, flagged_at)
    );
    let lives = |net: &bigbrotr_replay::Handle| {
        net.counters(0)
            .reqs
            .iter()
            .filter(|r| r.sub == "live")
            .count()
    };
    let before = lives(&net);
    tokio::time::advance(Duration::from_secs(HOUR)).await;
    turn().await;
    assert_eq!(lives(&net), before, "a live REQ after the flag");
    assert_eq!(net.counters(0).requests.len() - asked, 4);
    let why = |run: &Run| run.actor.status().no_live;
    assert_eq!(why(&run), Some(NoLive::BroadFiltersRefused));

    net.set_hostile(0, None).unwrap();
    let got = probe(&run, vec![known]).await.unwrap();
    assert_eq!(
        (got.class, got.broad_filters_refused),
        (Class::Nip77, false)
    );
    // The recovery `req` of the flagged time, from 120 s before the live session ended, then the live session.
    let gap = run.open().await;
    assert_eq!(gap.method, Method::Req);
    let since = u64::try_from(flagged_at / 1_000).unwrap() - 120;
    assert!(
        gap.filter.starts_with(&format!(r#"{{"since":{since},"#)),
        "{}",
        gap.filter
    );
    assert_eq!(run.open().await.method, Method::Live);
    assert_eq!(lives(&net), before + 1);
    assert_eq!(why(&run), None);
}

/// The probe measures again whether the relay ignores `limit:0` (docs/spec/collect.md#live), and the live part asks by
/// it from its next connection on. The relay reads `limit:0` as its page of 500, or keeps to it. (a) Its first live
/// `REQ` got the store, and so does step 1 of the probe: `since` beside `limit:0`. (b) At the next probe the relay
/// keeps to it: `limit:0` alone. (c) Only step 1 of a probe gets the store: `since` again. (d) The relay refuses step 3,
/// so there is no result, and the `since` stays. (e) The relay dropped the history socket: step 1 goes out on a new one,
/// and the relay keeps to it. The status of the actor says the same (`Status::limit_zero_ignored`). Source of truth: the
/// live `REQ`s at the tap.
#[tokio::test(start_paused = true)]
async fn limit_zero_is_measured_again() {
    let net = replay(config(old_events(200), 1, Vec::new())).await;
    let ignores = Arc::new(AtomicBool::new(true));
    let refuses = Arc::new(AtomicBool::new(false));
    let mut play = Play::pass();
    play.up = Box::new({
        let (ignores, refuses) = (ignores.clone(), refuses.clone());
        move |text| {
            if refuses.load(Ordering::SeqCst) && step_of(text) == Some(3) {
                let sub = sub_of(text);
                return Up::Answer(format!(r#"["CLOSED","{sub}","rate-limited: slow down"]"#));
            }
            Up::Pass(if ignores.load(Ordering::SeqCst) {
                text.replace(r#""limit":0"#, r#""limit":500"#)
            } else {
                text.to_owned()
            })
        }
    });
    let tap = Tap::play(net.addr(0), play).await;
    let mut run = spawn_at(Some(tap.addr), None);
    next_live(&mut run).await;
    let all = Some(vec![1, 2, 3]);
    for (case, ignored, steps, from_now) in [
        ("a", true, all.clone(), true),
        ("b", false, all.clone(), false),
        ("c", true, all.clone(), true),
        ("d", false, None, true),
        ("e", false, all, false),
    ] {
        refuses.store(steps.is_none(), Ordering::SeqCst);
        if case == "e" {
            tap.reset.notify_waiters();
            next_live(&mut run).await;
        }
        ignores.store(ignored, Ordering::SeqCst);
        let got = probed(&run, Vec::new()).await;
        assert_eq!(got.map(|p| numbers(&p.steps)), steps, "{case}");
        assert_eq!(run.actor.status().limit_zero_ignored, from_now, "{case}");
        // The relay keeps to `limit:0` at each later live `REQ`: only the probe can tell the actor otherwise.
        ignores.store(false, Ordering::SeqCst);
        net.closed(0, "error: the relay starts again");
        next_live(&mut run).await;
        let asked = last_live_req(&tap);
        let want = if from_now {
            r#"["REQ","live",{"since":"#
        } else {
            r#"["REQ","live",{"limit":0}]"#
        };
        assert!(asked.starts_with(want), "{case}: {asked}");
        assert!(asked.ends_with(r#""limit":0}]"#), "{case}: {asked}");
    }
}

/// Step 1 on a relay that sends no `EOSE` (docs/spec/collect.md#class): once an event came it ends as answered 30 s
/// after its request, with a `CLOSE` on the same socket, not at the end of a stream of live events, and steps 2 and 3
/// give the class as on any relay; with no event it ends by its silence, unanswered. What its answer says of
/// `limit:0` (docs/spec/collect.md#live) shows at the next live `REQ`, in this order: (a) 199 old events in the 30 s
/// and one each 10 s for an hour from then on: no page, `limit:0` alone; (b) 200 old events, then silence: `since`
/// beside it; (c) `CLOSED` after 5 s: nothing learned, `since` stays; (d) silence: no page in its 30 s, `limit:0`
/// alone; (e) 200 old events again, and (f) 199 with the stream of (a): it clears the mark. Source of truth: the times
/// that the tap plays, the paused clock, and the live `REQ`s at the tap.
#[tokio::test(start_paused = true)]
async fn step_one_with_no_eose() {
    const PLAIN: &str = r#"["REQ","live",{"limit":0}]"#;
    /// Each wait from the request, with the event of the corpus that follows it; `None`: `CLOSED`.
    type Answer = Vec<(Duration, Option<usize>)>;
    let corpus = old_events(200);
    let texts: Vec<String> = corpus
        .iter()
        .map(|e| String::from_utf8(e.to_json()).unwrap())
        .collect();
    let net = replay(config(corpus, 1, Vec::new())).await;
    let secs = Duration::from_secs;
    let page = |n: usize| (0..n).map(|i| (secs(1), Some(i))).collect::<Answer>();
    let stream = [
        page(199),
        (3..360).map(|i| (secs(10 * i), Some(199))).collect(),
    ]
    .concat();
    let cases = [
        ("a", stream.clone(), End::Eose, 30_000, false),
        ("b", page(200), End::Eose, 30_000, true),
        (
            "c",
            vec![(secs(5), None)],
            End::Closed {
                access: false,
                blocked: false,
            },
            5_000,
            true,
        ),
        ("d", Vec::new(), End::Lost, 30_000, false),
        ("e", page(200), End::Eose, 30_000, true),
        ("f", stream, End::Eose, 30_000, false),
    ];
    let plays: Arc<std::sync::Mutex<Answer>> = Arc::default();
    let mut play = Play::pass();
    play.up = Box::new({
        let plays = plays.clone();
        move |text| {
            if step_of(text) != Some(1) {
                return Up::Pass(text.to_owned());
            }
            let sub = sub_of(text);
            let answer = |event: Option<usize>| match event {
                Some(i) => format!(r#"["EVENT","{sub}",{}]"#, texts[i]),
                None => format!(r#"["CLOSED","{sub}","error: enough"]"#),
            };
            let plays = plays.lock().unwrap();
            Up::Later(plays.iter().map(|&(at, e)| (at, answer(e))).collect())
        }
    });
    let tap = Tap::play(net.addr(0), play).await;
    let mut run = spawn_at(Some(tap.addr), None);
    next_live(&mut run).await;
    for (case, answers, end, ms, from_now) in cases {
        *plays.lock().unwrap() = answers;
        let got = probed(&run, Vec::new()).await.unwrap();
        assert_eq!(
            got.steps[0],
            Step::Live {
                asks: OPEN,
                end,
                ms
            },
            "{case}"
        );
        assert_eq!(numbers(&got.steps), [1, 2, 3], "{case}");
        // The `CLOSE` of step 1 goes out before step 2, on the socket of step 1.
        let log = tap.log();
        let asked = log.iter().rposition(|f| step_of(&f.text) == Some(1));
        let asked = asked.unwrap();
        let (_, sub) = log[asked].head();
        let closed = log[asked..]
            .iter()
            .find(|f| f.out && f.head() == ("CLOSE", sub));
        assert_eq!(
            closed.map(|f| f.conn),
            (end == End::Eose).then_some(log[asked].conn),
            "{case}"
        );
        assert_eq!(got.probe.class, Class::Nip77, "{case}");
        net.closed(0, "error: the relay starts again");
        next_live(&mut run).await;
        let asked = last_live_req(&tap);
        assert_eq!(asked != PLAIN, from_now, "{case}: {asked}");
    }
}

/// The next live session, past the other reports.
async fn next_live(run: &mut Run) {
    loop {
        if let Report::SessionOpen(o) = run.next().await
            && o.method == Method::Live
        {
            return;
        }
    }
}

/// The text of the last live `REQ` at the tap.
fn last_live_req(tap: &Tap) -> String {
    tap.log()
        .into_iter()
        .rfind(|f| f.out && f.head() == ("REQ", "live"))
        .unwrap()
        .text
}

/// The probe of a relay whose step 3 is empty and whose step 4, for the id `asked`, is the `EVENT` of `body`, a kind
/// at `skip` (20001: ephemeral, at `skip` by the default policy), then `EOSE`: the result and step 4.
async fn step_four_of_a_skipped_kind(asked: EventId, body: String) -> (Probe, Step) {
    let net = replay(config(old_events(3), 1, Vec::new())).await;
    let mut play = Play::pass();
    play.up = Box::new(move |text| {
        let sub = sub_of(text);
        match step_of(text) {
            Some(3) => Up::Answer(format!(r#"["EOSE","{sub}"]"#)),
            Some(4) => Up::Later(vec![
                (Duration::ZERO, format!(r#"["EVENT","{sub}",{body}]"#)),
                (Duration::ZERO, format!(r#"["EOSE","{sub}"]"#)),
            ]),
            _ => Up::Pass(text.to_owned()),
        }
    });
    let tap = Tap::play(net.addr(0), play).await;
    let policy = KindPolicy::new(&[], Level::Full).unwrap();
    assert_eq!(policy.level(Kind(20_001)), Level::Skip);
    let mut run = spawn_admitting(tap.addr, policy, Arc::new(|_| None));
    assert_eq!(run.open().await.method, Method::Live);
    let Probed { probe: got, steps } = probed(&run, vec![asked]).await.unwrap();
    assert_eq!(numbers(&steps), [1, 2, 3, 4]);
    (got, steps[3])
}

/// Step 4 asks an id, and the relay answers it with a body of a kind at `skip` whose id is not its hash and whose
/// signature is all zeros. Step 4 is a spot check: a served id needs a body that passes the full verification
/// (docs/spec/collect.md#spot-checks: "A served id whose body fails verification counts as not served"), so the id is
/// not served and the relay is not flagged `broad filters refused`. Source of truth: the tap's answer and that rule.
#[tokio::test(start_paused = true)]
async fn forged_skipped_copy_is_not_served() {
    let asked = EventId([0xee; 32]);
    let forged = format!(
        r#"{{"id":"{}","pubkey":"{}","created_at":1,"kind":20001,"tags":[],"content":"","sig":"{}"}}"#,
        "ee".repeat(32),
        "11".repeat(32),
        "00".repeat(64)
    );
    let (got, step) = step_four_of_a_skipped_kind(asked, forged).await;
    assert_eq!(
        (got.class, got.broad_filters_refused),
        (Class::Nip77, false)
    );
    let Step::Ids {
        asked, end, served, ..
    } = step
    else {
        panic!("{step:?}");
    };
    assert_eq!((asked, end, served), (1, End::Eose, 0));
}

/// Step 4 asks an id that the archive holds, and the relay serves it: a body signed by its author, of a kind that
/// this installation now skips (a policy change after the id was stored). The body passes the full verification, so
/// the id is served and the relay is flagged `broad filters refused` (docs/spec/collect.md#class, step 5: "Step 4
/// serves an id → flag"). Source of truth: the tap's answer, a body signed with a test key, and that rule.
#[tokio::test(start_paused = true)]
async fn skipped_kind_is_served_at_step_four() {
    let key = &fixtures::keys()[0];
    let body = fixtures::signed(
        key,
        now_s() - 2 * HOUR,
        Kind(20_001),
        Vec::new(),
        "held elsewhere".to_owned(),
    );
    let json = String::from_utf8(body.to_json()).unwrap();
    let (got, step) = step_four_of_a_skipped_kind(body.id, json).await;
    assert_eq!((got.class, got.broad_filters_refused), (Class::Nip77, true));
    let Step::Ids {
        asked, end, served, ..
    } = step
    else {
        panic!("{step:?}");
    };
    assert_eq!((asked, end, served), (1, End::Eose, 1));
}

/// A refused upgrade of the history socket is a refusal, not a class: the host pause, `Report::Refused` with the
/// status, no result, and no request of the probe. Source of truth: the replay counters.
#[tokio::test(start_paused = true)]
async fn refused_upgrade_is_no_class() {
    let net = replay(config(old_events(3), 0, vec![Hostile::IgnoreUntil])).await;
    let mut run = spawn(Some((&net, 0)), None);
    assert_eq!(run.open().await.method, Method::Live);
    net.set_hostile(
        0,
        Some(Hostile::Refuse(Mode::Upgrade {
            status: 429,
            retry_after_s: Some(120),
            headers: Vec::new(),
        })),
    )
    .unwrap();
    let asked = net.counters(0).requests.len();
    assert_eq!(probe(&run, Vec::new()).await, None);
    match run.next().await {
        Report::Refused {
            refusal,
            retry_after_s,
            ..
        } => assert_eq!((refusal, retry_after_s), (Refusal::Http(429), Some(120))),
        other => panic!("want the refusal, got {other:?}"),
    }
    assert!(run.table.paused(&run.url).is_some());
    assert_eq!(net.counters(0).requests.len(), asked);
}

/// `CLOSED auth-required:` at step 1 sets `auth_required` and the probe goes on. Source of truth: the tap's answer.
#[tokio::test(start_paused = true)]
async fn auth_required_at_step_one() {
    let net = replay(config(old_events(3), 1, Vec::new())).await;
    let mut play = Play::pass();
    play.up = Box::new(|text| match step_of(text) {
        Some(1) => Up::Answer(format!(
            r#"["CLOSED","{}","auth-required: we only serve members"]"#,
            sub_of(text)
        )),
        _ => Up::Pass(text.to_owned()),
    });
    let tap = Tap::play(net.addr(0), play).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);
    let got = probe(&run, Vec::new()).await.unwrap();
    assert_eq!((got.class, got.auth_required), (Class::Nip77, true));
    assert_eq!(steps_sent(&tap), [1, 2, 3]);
}

/// Bad and oversized answers fail their step and the probe goes on, on a new socket where the old one is gone: an
/// `EVENT` above the message limit at step 1, a `NEG-MSG` that is no hex at step 2, then at step 3 either an event
/// whose signature is wrong (no pass, and no empty answer: no step 4), or an empty `EOSE` followed at step 4 by an id
/// that was not asked. The class is `live`, with no flag. Source of truth: the tap's answers.
#[tokio::test(start_paused = true)]
async fn bad_answers_fail_their_step() {
    let corpus = old_events(3);
    let mut forged = corpus[1].clone();
    forged.sig[0] ^= 1;
    let forged_text = String::from_utf8(forged.to_json()).unwrap();
    let other = String::from_utf8(corpus[2].to_json()).unwrap();
    let net = replay(config(corpus, 1, Vec::new())).await;
    for (forged_at_three, want) in [(true, vec![1, 2, 3]), (false, vec![1, 2, 3, 4])] {
        let (forged_text, other) = (forged_text.clone(), other.clone());
        let mut play = Play::pass();
        play.up = Box::new(move |text| {
            let sub = sub_of(text);
            match step_of(text) {
                Some(1) => Up::Answer(format!(
                    r#"["EVENT","{sub}",{{"content":"{}"}}]"#,
                    "x".repeat(600 << 10)
                )),
                Some(2) => Up::Answer(format!(r#"["NEG-MSG","{sub}","zz"]"#)),
                Some(3) if forged_at_three => Up::Later(vec![
                    (
                        Duration::ZERO,
                        format!(r#"["EVENT","{sub}",{forged_text}]"#),
                    ),
                    (Duration::ZERO, format!(r#"["EOSE","{sub}"]"#)),
                ]),
                Some(3) => Up::Answer(format!(r#"["EOSE","{sub}"]"#)),
                Some(4) => Up::Later(vec![
                    (Duration::ZERO, format!(r#"["EVENT","{sub}",{other}]"#)),
                    (Duration::ZERO, format!(r#"["EOSE","{sub}"]"#)),
                ]),
                _ => Up::Pass(text.to_owned()),
            }
        });
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_at(Some(tap.addr), None);
        assert_eq!(run.open().await.method, Method::Live);
        let known = EventId([0xee; 32]);
        let got = probe(&run, vec![known]).await.unwrap();
        assert_eq!(
            (got.class, got.auth_required, got.broad_filters_refused),
            (Class::Live, false, false),
            "forged at step 3: {forged_at_three}"
        );
        assert_eq!(steps_sent(&tap), want);
    }
}

/// A relay that lists NIP-77 in its NIP-11 document and answers `NEG-OPEN` with `NEG-ERR` is class `paged`: the
/// probe reads no NIP-11. Source of truth: the replay relay's class and its HTTP log, which has only the upgrades.
#[tokio::test(start_paused = true)]
async fn nip11_claim_is_not_read() {
    let mut cfg = config(old_events(3), 1, Vec::new());
    cfg.classes = vec![ReplayClass::Paged];
    let net = replay(cfg).await;
    net.set_nip11(
        0,
        // The document type of replay, inferred: `str::parse` of its JSON.
        Some(r#"{"name":"liar","supported_nips":[1,11,45,77]}"#.parse().unwrap()),
    );
    let mut run = spawn(Some((&net, 0)), None);
    assert_eq!(run.open().await.method, Method::Live);
    let got = probe(&run, Vec::new()).await.unwrap();
    assert_eq!(got.class, Class::Paged);
    let c = net.counters(0);
    assert_eq!(
        c.http.len(),
        c.upgrades.len(),
        "an HTTP request other than an upgrade"
    );
}

/// A relay that never answers: each step ends at its silence limit and fails; silence is never `EOSE`, so a silent
/// step 3 gets no step 4 although an id is given. Three requests 30 s apart, class `live`, no flag. Source of truth:
/// the tap log and the paused clock.
#[tokio::test(start_paused = true)]
async fn silence_fails_each_step() {
    let net = replay(config(old_events(3), 1, Vec::new())).await;
    let mut play = Play::pass();
    play.up = Box::new(|text| match step_of(text) {
        Some(_) => Up::Later(Vec::new()),
        None => Up::Pass(text.to_owned()),
    });
    let tap = Tap::play(net.addr(0), play).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);
    let start = tokio::time::Instant::now();
    let got = probe(&run, vec![EventId([0xee; 32])]).await.unwrap();
    assert_eq!(
        (got.class, got.auth_required, got.broad_filters_refused),
        (Class::Live, false, false)
    );
    assert_eq!(steps_sent(&tap), [1, 2, 3]);
    assert!(tokio::time::Instant::now() - start >= SILENT * 3);
}

/// Late and partial answers: each step's time runs from its send to the end of its answer on the paused clock. First
/// relay: `EOSE` after 212 ms at step 1, `NEG-ERR` after 1.4 s at step 2, and at step 3 one event two hours old after
/// 5 ms, then nothing, so the step ends at its silence limit after that event (a pass with no end: `paged`, and no
/// step 4). Second relay: an empty step 3, then at step 4 one of the 20 ids after 50 ms and `CLOSED` at 110 ms (the
/// flag). Source of truth: the waits that the tap plays, the replay corpus, and the tap log.
#[tokio::test(start_paused = true)]
async fn late_and_partial_answers() {
    let corpus = old_events(3);
    let known = corpus[0].id;
    let old = corpus[0].created_at;
    let event = String::from_utf8(corpus[0].to_json()).unwrap();
    let net = replay(config(corpus, 1, Vec::new())).await;
    let ms = |n| Duration::from_millis(n);
    let silent = u64::try_from(SILENT.as_millis()).unwrap();
    for empty in [false, true] {
        let event = event.clone();
        let mut play = Play::pass();
        play.up = Box::new(move |text| {
            let sub = sub_of(text);
            let eose = format!(r#"["EOSE","{sub}"]"#);
            match step_of(text) {
                Some(1) if !empty => Up::Later(vec![(ms(212), eose)]),
                Some(2) if !empty => Up::Later(vec![(
                    ms(1_400),
                    format!(r#"["NEG-ERR","{sub}","error: not served"]"#),
                )]),
                Some(3) if !empty => {
                    Up::Later(vec![(ms(5), format!(r#"["EVENT","{sub}",{event}]"#))])
                }
                Some(3) => Up::Answer(eose),
                Some(4) => Up::Later(vec![
                    (ms(50), format!(r#"["EVENT","{sub}",{event}]"#)),
                    (ms(110), format!(r#"["CLOSED","{sub}","error: enough"]"#)),
                ]),
                _ => Up::Pass(text.to_owned()),
            }
        });
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_at(Some(tap.addr), None);
        assert_eq!(run.open().await.method, Method::Live);
        let Probed { probe: got, steps } = probed(&run, ids_with(known, 20)).await.unwrap();
        assert_eq!(numbers(&steps), steps_sent(&tap));
        if empty {
            assert_eq!((got.class, got.broad_filters_refused), (Class::Nip77, true));
            assert!(
                matches!(
                    steps[1],
                    Step::Nip77 {
                        done: Some(_),
                        ms: 0,
                        ..
                    }
                ),
                "{steps:?}"
            );
            assert_eq!(
                steps[2],
                Step::History {
                    asks: OPEN,
                    end: End::Eose,
                    events: 0,
                    below: 0,
                    above: 0,
                    created_at: None,
                    ms: 0
                }
            );
            assert_eq!(
                steps[3],
                Step::Ids {
                    asked: 20,
                    end: End::Closed {
                        access: false,
                        blocked: false
                    },
                    served: 1,
                    ms: 110
                }
            );
        } else {
            assert_eq!(
                (got.class, got.broad_filters_refused),
                (Class::Paged, false)
            );
            assert_eq!(
                steps,
                [
                    Step::Live {
                        asks: OPEN,
                        end: End::Eose,
                        ms: 212
                    },
                    Step::Nip77 {
                        asks: OPEN,
                        done: None,
                        ms: 1_400
                    },
                    Step::History {
                        asks: OPEN,
                        end: End::Lost,
                        events: 1,
                        below: 1,
                        above: 0,
                        created_at: Some(old),
                        ms: 5 + silent
                    },
                ]
            );
        }
    }
}

/// The caller stops waiting while step 2 is held (its deadline drops the receiver): the actor ends that probe, and
/// the next probe gives only its own steps. Source of truth: the tap log.
#[tokio::test(start_paused = true)]
async fn dropped_receiver_keeps_the_actor() {
    let net = replay(config(old_events(3), 1, Vec::new())).await;
    let (tap, seen) = hold_step(&net, 2).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);
    let result = run.actor.probe(Vec::new());
    until_seen(&seen, 2).await;
    drop(result);
    let Probed { probe: got, steps } = probed(&run, Vec::new()).await.unwrap();
    assert_eq!(got.class, Class::Paged);
    assert_eq!(numbers(&steps), [1, 2, 3]);
    assert_eq!(steps_sent(&tap), [1, 2, 3, 1, 2, 3]);
    let silent = u64::try_from(SILENT.as_millis()).unwrap();
    assert_eq!(
        steps[1],
        Step::Nip77 {
            asks: OPEN,
            done: None,
            ms: silent
        }
    );
}

/// A tap that holds every request of probe step `held` unanswered and counts the probe steps it sees.
async fn hold_step(net: &bigbrotr_replay::Handle, held: usize) -> (Tap, Arc<AtomicUsize>) {
    let seen = Arc::new(AtomicUsize::new(0));
    let count = seen.clone();
    let mut play = Play::pass();
    play.up = Box::new(move |text| match step_of(text) {
        Some(step) if step == held => {
            count.fetch_add(1, Ordering::SeqCst);
            Up::Later(Vec::new())
        }
        Some(_) => {
            count.fetch_add(1, Ordering::SeqCst);
            Up::Pass(text.to_owned())
        }
        None => Up::Pass(text.to_owned()),
    });
    (Tap::play(net.addr(0), play).await, seen)
}

/// Runs the runtime until the tap has seen `n` probe steps.
async fn until_seen(seen: &AtomicUsize, n: usize) {
    for _ in 0..10_000 {
        if seen.load(Ordering::SeqCst) >= n {
            return;
        }
        turn().await;
    }
    panic!("the tap saw {} steps", seen.load(Ordering::SeqCst));
}

/// `stop` while step 2 waits: no result, and no step after it. Source of truth: the tap log.
#[tokio::test(start_paused = true)]
async fn stop_during_the_probe() {
    let net = replay(config(old_events(3), 1, Vec::new())).await;
    let (tap, seen) = hold_step(&net, 2).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);
    let result = run.actor.probe(Vec::new());
    until_seen(&seen, 2).await;
    run.stop(Stop::Clean).await;
    assert!(result.await.is_err(), "a stopped probe gave a class");
    assert_eq!(steps_sent(&tap), [1, 2]);
}

/// A pause of the host that begins while step 2 waits (another socket of the host was refused): step 2 ends at its
/// silence, step 3 does not go out, and the probe gives no result. Source of truth: the tap log.
#[tokio::test(start_paused = true)]
async fn host_pause_during_the_probe() {
    let net = replay(config(old_events(3), 1, Vec::new())).await;
    let (tap, seen) = hold_step(&net, 2).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);
    let result = run.actor.probe(Vec::new());
    until_seen(&seen, 2).await;
    let now_ms = run.clock.unix_ms_at(tokio::time::Instant::now());
    run.table.pause(
        &run.url,
        Pause {
            until_ms: now_ms + 600_000,
            wait_s: 600,
        },
    );
    assert!(
        tokio::time::timeout(LOST, result).await.unwrap().is_err(),
        "a paused probe gave a class"
    );
    assert_eq!(steps_sent(&tap), [1, 2]);
}

/// The largest client frame of NIP-77 in `frames`, in bytes of the text on the wire.
fn largest_neg_frame(frames: &[Frame]) -> usize {
    frames
        .iter()
        .filter(|f| {
            f.out && (f.text.starts_with(r#"["NEG-OPEN""#) || f.text.starts_with(r#"["NEG-MSG""#))
        })
        .map(|f| f.len)
        .max()
        .unwrap()
}

/// The NIP-77 sessions take the frame limit of the probe: a relay with 3,000 events in the window and a local set of
/// 5,000 other ids make client frames far above 4,096 B before any probe, and at most 4,096 B (8,192 hex characters
/// and the frame around them) after a probe of that relay, whose last hour is empty, so its frames there are small.
/// Source of truth: the frames on the wire.
#[tokio::test(start_paused = true)]
async fn nip77_frames_follow_the_probe() {
    let net = replay(config(
        fixtures::synthetic_at(3_000, now_s() - 3 * HOUR),
        1,
        Vec::new(),
    ))
    .await;
    let tap = Tap::spawn(net.addr(0), None).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);
    let w = Window {
        t_from: now_s() - 3 * HOUR,
        t_to: now_s() - 2 * HOUR,
    };
    let local: Vec<(u64, EventId)> = (0..5_000u64)
        .map(|n| {
            let mut id = [0u8; 32];
            id[..8].copy_from_slice(&n.to_be_bytes());
            id[8] = 0xab;
            (w.t_from + n % HOUR, EventId(id))
        })
        .collect();
    let sync = |run: &Run, session| {
        run.actor.history(
            w,
            Class::Nip77,
            SessionId(session),
            Some(bigbrotr_net::actor::LocalSet::from(local.clone())),
        );
    };

    sync(&run, 101);
    let (_, end) = run.until_end().await;
    assert_eq!(end.status, Status::Ok);
    let before = largest_neg_frame(&tap.log());
    assert!(before > 3 * 8_192, "{before}");

    let got = probe(&run, Vec::new()).await.unwrap();
    assert_eq!((got.class, got.frame_limit), (Class::Nip77, 4_096));
    let probe_frames = tap.log().len();
    sync(&run, 102);
    let (_, end) = run.until_end().await;
    assert_eq!(end.status, Status::Ok);
    let after = largest_neg_frame(&tap.log()[probe_frames..]);
    assert!(after <= 8_192 + 100, "{after}");
}

/// The ids of step 4: the known id first, then `n` − 1 ids that no relay holds.
fn ids_with(known: EventId, n: u8) -> Vec<EventId> {
    let mut ids = vec![known];
    ids.extend((1..n).map(|b| EventId([b; 32])));
    ids
}

/// The pools of `POOL_BYTES` with the whole history pool as the credit.
fn roomy_pool() -> Pool {
    let pool = Pool::new(POOL_BYTES, POOL_BYTES, POOL_BYTES);
    pool.credit().set(POOL_BYTES);
    pool
}

/// Step 4 goes out only after a step 3 that ended with `EOSE` and no `EVENT` (docs/spec/collect.md#class): a relay
/// that serves the known id by `ids` is flagged after an empty step 3, and neither asked nor flagged after a step 3
/// that got `CLOSED error:` or silence. Source of truth: the tap log, and the replay relay, which holds the known id.
#[tokio::test(start_paused = true)]
async fn only_an_empty_history_step_is_checked() {
    let corpus = old_events(3);
    let known = corpus[0].id;
    let net = replay(config(corpus, 1, Vec::new())).await;
    for (answer, flagged) in [("EOSE", true), ("CLOSED", false), ("silence", false)] {
        let mut play = Play::pass();
        play.up = Box::new(move |text| match step_of(text) {
            Some(3) => match answer {
                "EOSE" => Up::Answer(format!(r#"["EOSE","{}"]"#, sub_of(text))),
                "CLOSED" => Up::Answer(format!(
                    r#"["CLOSED","{}","error: try later"]"#,
                    sub_of(text)
                )),
                _ => Up::Later(Vec::new()),
            },
            _ => Up::Pass(text.to_owned()),
        });
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_at(Some(tap.addr), None);
        assert_eq!(run.open().await.method, Method::Live);
        let got = probe(&run, vec![known]).await.unwrap();
        assert_eq!(
            (got.class, got.broad_filters_refused),
            (Class::Nip77, flagged),
            "{answer}"
        );
        let want: &[usize] = if flagged { &[1, 2, 3, 4] } else { &[1, 2, 3] };
        assert_eq!(steps_sent(&tap), want, "{answer}");
    }
}

/// With no history credit (the state after every start, docs/spec/flow.md#permits) no step goes out: no dial, no
/// request, no slot of the host ceiling, and the probe gives no result at once, with the paused clock where it was.
/// Source of truth: the replay counters and the table counters.
#[tokio::test(start_paused = true)]
async fn no_credit_no_request() {
    let corpus = old_events(3);
    let known = corpus[0].id;
    let net = replay(config(corpus, 1, Vec::new())).await;
    let mut run = spawn(Some((&net, 0)), None);
    assert_eq!(run.open().await.method, Method::Live);
    run.pool.credit().set(0);
    let c = net.counters(0);
    let (upgrades, requests) = (c.upgrades.len(), c.requests.len());
    let slots = run.metrics.requests.get();
    let start = tokio::time::Instant::now();
    assert_eq!(probe(&run, vec![known]).await, None);
    assert_eq!(tokio::time::Instant::now(), start, "the probe waited");
    let c = net.counters(0);
    assert_eq!((c.upgrades.len(), c.requests.len()), (upgrades, requests));
    assert_eq!(run.metrics.requests.get(), slots);
    assert_eq!(run.pool.in_use(PoolKind::History), 0);
}

/// Each `REQ` step holds the permit for its worst case when it is on the wire: `limit` 0 → 0 B, `limit` 1 → 2,500 B,
/// 20 ids → 50,000 B (2,500 B per event, docs/spec/flow.md#permits, item 3). A relay that sends more than that (five
/// events for `limit` 0) is read with top-ups, and every byte is back in the pool after the probe. Source of truth: the
/// pool's count of the bytes in use, read by the tap when each step arrives, and the p95 start value, by hand.
#[tokio::test(start_paused = true)]
async fn steps_reserve_their_worst_case() {
    let corpus = old_events(5);
    let known = corpus[0].id;
    let five: Vec<String> = corpus
        .iter()
        .map(|e| String::from_utf8(e.to_json()).unwrap())
        .collect();
    let net = replay(config(corpus, 1, Vec::new())).await;
    let pool = roomy_pool();
    let held = Arc::new(Mutex::new(Vec::new()));
    let (seen, log) = (pool.clone(), held.clone());
    let mut play = Play::pass();
    play.up = Box::new(move |text| {
        let Some(step) = step_of(text) else {
            return Up::Pass(text.to_owned());
        };
        let sub = sub_of(text);
        log.lock()
            .unwrap()
            .push((step, seen.in_use(PoolKind::History)));
        match step {
            1 => {
                let mut answer: Vec<(Duration, String)> = five
                    .iter()
                    .map(|e| (Duration::ZERO, format!(r#"["EVENT","{sub}",{e}]"#)))
                    .collect();
                answer.push((Duration::ZERO, format!(r#"["EOSE","{sub}"]"#)));
                Up::Later(answer)
            }
            3 => Up::Answer(format!(r#"["EOSE","{sub}"]"#)),
            _ => Up::Pass(text.to_owned()),
        }
    });
    let tap = Tap::play(net.addr(0), play).await;
    let mut run = spawn_with(tap.addr, pool, Arc::new(Counter::default()));
    assert_eq!(run.open().await.method, Method::Live);
    let got = probe(&run, ids_with(known, 20)).await.unwrap();
    assert_eq!(
        (got.class, got.auth_required, got.broad_filters_refused),
        (Class::Nip77, false, true)
    );
    let held: Vec<(usize, u64)> = held
        .lock()
        .unwrap()
        .iter()
        .copied()
        .filter(|(step, _)| *step != 2)
        .collect();
    assert_eq!(held, [(1, 0), (3, 2_500), (4, 50_000)]);
    assert_eq!(run.pool.in_use(PoolKind::History), 0);
}

/// What happens while step 4 waits for room: the credit dropped, at step 3, below the 50,000 B of its 20 ids. Nothing
/// goes out and nothing is held for an hour; then more credit sends step 4 and flags the relay; `stop` ends the probe
/// with no result; a pause of the host that began during the wait ends it with no result when the room comes, and the
/// permit goes back; a credit that falls to 0 during the wait ends it with no result at once, as a step does not go
/// out at credit 0 (docs/spec/collect.md#scheduler, "Budget"). Source of truth: the tap log, the pool's count of bytes
/// in use, and the replay relay, which holds the known id.
#[tokio::test(start_paused = true)]
async fn credit_too_small_waits_for_room() {
    let corpus = old_events(3);
    let known = corpus[0].id;
    let net = replay(config(corpus, 1, Vec::new())).await;
    for then in ["room", "stop", "pause", "zero"] {
        let pool = roomy_pool();
        let lowered = pool.clone();
        let mut play = Play::pass();
        play.up = Box::new(move |text| match step_of(text) {
            Some(3) => {
                lowered.credit().set(25_000);
                Up::Answer(format!(r#"["EOSE","{}"]"#, sub_of(text)))
            }
            _ => Up::Pass(text.to_owned()),
        });
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_with(tap.addr, pool.clone(), Arc::new(Counter::default()));
        assert_eq!(run.open().await.method, Method::Live);
        let mut result = run.actor.probe(ids_with(known, 20));
        let waited = tokio::time::timeout(Duration::from_secs(HOUR), &mut result).await;
        assert!(waited.is_err(), "{then}: the probe did not wait for room");
        assert_eq!(steps_sent(&tap), [1, 2, 3], "{then}");
        assert_eq!(pool.in_use(PoolKind::History), 0, "{then}");
        match then {
            "room" => {
                pool.credit().set(POOL_BYTES);
            }
            "stop" => {
                run.stop(Stop::Clean).await;
            }
            "zero" => {
                pool.credit().set(0);
            }
            _ => {
                let now_ms = run.clock.unix_ms_at(tokio::time::Instant::now());
                run.table.pause(
                    &run.url,
                    Pause {
                        until_ms: now_ms + 600_000,
                        wait_s: 600,
                    },
                );
                pool.credit().set(POOL_BYTES);
            }
        }
        let start = tokio::time::Instant::now();
        let got = tokio::time::timeout(LOST, result)
            .await
            .unwrap()
            .ok()
            .map(|p| p.probe);
        if then == "zero" {
            assert_eq!(tokio::time::Instant::now(), start, "zero: the probe waited");
        }
        if then == "room" {
            let got = got.unwrap();
            assert!(got.broad_filters_refused);
            assert_eq!(steps_sent(&tap), [1, 2, 3, 4]);
        } else {
            assert_eq!(got, None, "{then}: a result");
            assert_eq!(steps_sent(&tap), [1, 2, 3], "{then}");
        }
        assert_eq!(pool.in_use(PoolKind::History), 0, "{then}");
    }
}

/// The credit drops to 0 while a step waits for its answer (held silent by the tap): the step ends at its silence,
/// and the next step does not go out, NIP-77 after step 1, `REQ` after step 2. No result, no pause of the host, and the
/// reservation of the silent step is back in the pool. Source of truth: the tap log and the pool's count.
#[tokio::test(start_paused = true)]
async fn credit_gone_between_steps() {
    let net = replay(config(old_events(3), 1, Vec::new())).await;
    for held in [1, 2] {
        let (tap, seen) = hold_step(&net, held).await;
        let mut run = spawn_at(Some(tap.addr), None);
        assert_eq!(run.open().await.method, Method::Live);
        let result = run.actor.probe(vec![EventId([0xee; 32])]);
        until_seen(&seen, held).await;
        run.pool.credit().set(0);
        assert!(
            tokio::time::timeout(LOST, result).await.unwrap().is_err(),
            "step {held}: a result with no credit"
        );
        assert_eq!(steps_sent(&tap), (1..=held).collect::<Vec<_>>());
        assert!(run.table.paused(&run.url).is_none());
        assert_eq!(run.pool.in_use(PoolKind::History), 0, "step {held}");
    }
}

/// Hostile: the credit falls to 0 as step 1 reaches the relay, and its answer is past the reservation of the step
/// (`limit` 0 reserves 0 B). At credit 0 no top-up comes and the step does not wait for credit
/// (docs/spec/collect.md#scheduler, "Budget"): the probe gives no result at once, not at the silence of the step, with
/// no step after it, no pause of the host and every byte back in the pool. Source of truth: the tap log, the pool's
/// count, the tokio clock.
#[tokio::test(start_paused = true)]
async fn answer_at_credit_0() {
    let net = replay(config(old_events(3), 1, Vec::new())).await;
    let pool = roomy_pool();
    let lowered = pool.clone();
    let mut play = Play::pass();
    play.up = Box::new(move |text| {
        if step_of(text) == Some(1) {
            lowered.credit().set(0);
        }
        Up::Pass(text.to_owned())
    });
    let tap = Tap::play(net.addr(0), play).await;
    let mut run = spawn_with(tap.addr, pool.clone(), Arc::new(Counter::default()));
    assert_eq!(run.open().await.method, Method::Live);
    let result = run.actor.probe(vec![EventId([0xee; 32])]);
    let start = tokio::time::Instant::now();
    assert!(
        tokio::time::timeout(LOST, result).await.unwrap().is_err(),
        "a result at credit 0"
    );
    assert!(
        tokio::time::Instant::now() - start < Duration::from_secs(1),
        "the step waited"
    );
    assert_eq!(steps_sent(&tap), [1]);
    assert!(run.table.paused(&run.url).is_none());
    assert_eq!(pool.in_use(PoolKind::History), 0);
}

/// Step 1 (`limit` 0) reserves 0 B, so at credit 0 no byte of its answer is read. With every request slot of the host
/// taken for the minute, step 1 waits for its slot with the history socket open, and the credit falls to 0 during
/// that wait: when the slot comes, the step does not go out (docs/spec/flow.md#permits, item 3: a request without its
/// reservation does not go out at credit 0), and the probe gives no result, with no pause of the host and every byte
/// back in the pool. The socket stays: with credit again the next probe gives the class on it, with no second dial.
/// Race: the credit falls to 0 and comes back before the slot: the step goes out, and the probe gives the class. Source
/// of truth: the tap log, the replay's count of upgrades, the pool's count of bytes in use.
#[tokio::test(start_paused = true)]
async fn credit_0_while_waiting_for_a_slot() {
    for back in [false, true] {
        let net = replay(config(old_events(3), 1, Vec::new())).await;
        let pool = roomy_pool();
        let tap = Tap::play(net.addr(0), Play::pass()).await;
        let mut run = spawn_with(tap.addr, pool.clone(), Arc::new(Counter::default()));
        assert_eq!(run.open().await.method, Method::Live);
        while run.table.try_request(&run.url).is_ok() {}
        let result = run.actor.probe(Vec::new());
        for _ in 0..10_000 {
            if run.table.holding(&run.url) {
                break;
            }
            turn().await;
        }
        assert!(
            run.table.holding(&run.url),
            "back {back}: step 1 waits for no slot"
        );
        assert_eq!(
            net.counters(0).upgrades.len(),
            2,
            "back {back}: the history socket is open"
        );
        pool.credit().set(0);
        if back {
            pool.credit().set(POOL_BYTES);
        }
        let got = tokio::time::timeout(LOST, result).await.unwrap().ok();
        assert!(run.table.paused(&run.url).is_none(), "back {back}");
        assert_eq!(pool.in_use(PoolKind::History), 0, "back {back}");
        if back {
            assert_eq!(got.unwrap().probe.class, Class::Nip77);
            assert_eq!(steps_sent(&tap), [1, 2, 3]);
            continue;
        }
        assert!(got.is_none(), "a result at credit 0");
        assert!(steps_sent(&tap).is_empty(), "a step went out at credit 0");
        pool.credit().set(POOL_BYTES);
        let again = probe(&run, Vec::new()).await.unwrap();
        assert_eq!(again.class, Class::Nip77);
        assert_eq!(steps_sent(&tap), [1, 2, 3]);
        assert_eq!(
            net.counters(0).upgrades.len(),
            2,
            "the socket that stayed is dialled again"
        );
        assert_eq!(pool.in_use(PoolKind::History), 0);
    }
}

/// `stop`, or a pause of the host, while step 3 waits for its answer with its reservation of 2,500 B held: the probe
/// gives no result, sends no step after it, and the reservation goes back. A pause that begins during the step makes
/// its answer no measurement, also when it is the last step. Source of truth: the pool's count and the tap log.
#[tokio::test(start_paused = true)]
async fn reservation_returned_on_stop_and_pause() {
    let net = replay(config(old_events(3), 1, Vec::new())).await;
    for stop in [true, false] {
        let (tap, seen) = hold_step(&net, 3).await;
        let mut run = spawn_at(Some(tap.addr), None);
        assert_eq!(run.open().await.method, Method::Live);
        let pool = run.pool.clone();
        let result = run.actor.probe(vec![EventId([0xee; 32])]);
        until_seen(&seen, 3).await;
        assert_eq!(pool.in_use(PoolKind::History), 2_500);
        if stop {
            drop(run.stop(Stop::Clean).await);
        } else {
            let now_ms = run.clock.unix_ms_at(tokio::time::Instant::now());
            run.table.pause(
                &run.url,
                Pause {
                    until_ms: now_ms + 600_000,
                    wait_s: 600,
                },
            );
        }
        assert!(
            tokio::time::timeout(LOST, result).await.unwrap().is_err(),
            "stop {stop}: a result"
        );
        assert_eq!(steps_sent(&tap), [1, 2, 3]);
        assert_eq!(pool.in_use(PoolKind::History), 0, "stop {stop}");
    }
}

/// The class probe with no live part (`actor::spawn_probe`): behind a proxy that lets one connection per address
/// through and answers the next with HTTP 503 (`LimitConn`, as the `limit_conn` of nginx), the probe holds the one
/// place and gives the class of step 5 for each class: events five hours old on a `paged` relay give `paged`, on a
/// NIP-77 relay `nip77`, and events half an hour old on a `paged` relay `live`. The relay sees one upgrade and only the
/// probe's requests: step 1 on a subscription that is not `live`, `NEG-OPEN`, step 3; and the probe writes no session.
/// Source of truth: the replay's counters (upgrades, requests, `REQ` log) and step 5 applied by hand to the corpus.
#[tokio::test(start_paused = true)]
async fn probe_only_opens_one_socket() {
    let now = now_s();
    let old = fixtures::synthetic_at(5, now - 5 * HOUR);
    let recent = fixtures::synthetic_at(5, now - HOUR / 2);
    let cases = [
        (ReplayClass::Paged, old.clone(), Class::Paged),
        (ReplayClass::Nip77(Nip77::default()), old, Class::Nip77),
        (ReplayClass::Paged, recent, Class::Live),
    ];
    for (class, corpus, want) in cases {
        let mut cfg = config(corpus, 0, vec![one_per_address()]);
        cfg.classes = vec![class];
        let net = replay(cfg).await;
        let mut run = spawn_probe(net.addr(0));
        let Probed { probe: got, steps } = probed(&run, Vec::new()).await.unwrap();
        assert_eq!(got.class, want);
        assert_eq!(numbers(&steps), [1, 2, 3], "{want:?}");
        let counters = net.counters(0);
        assert_eq!(counters.upgrades.len(), 1, "{want:?}");
        // `requests` counts each `REQ` and each `NEG-OPEN`.
        assert_eq!(counters.requests.len(), 3, "{want:?}");
        let reqs: Vec<_> = counters
            .reqs
            .iter()
            .map(|r| (r.sub == "live", r.filters[0].limit, r.filters[0].until))
            .collect();
        assert_eq!(
            reqs,
            [(false, Some(0), None), (false, Some(1), Some(now - HOUR))],
            "{want:?}"
        );
        assert!(run.reports.try_recv().is_err(), "{want:?}: a report");
    }
}

/// `LimitConn` with one place per address and HTTP 503 past it.
fn one_per_address() -> Hostile {
    Hostile::LimitConn {
        per_address: 1,
        over: Over::Http503,
    }
}

/// Hostile answers on the one socket of `spawn_probe`. (a) The relay answers step 1 with its `EOSE`, then pushes 50
/// events three hours old on that subscription and floods 200 `NOTICE`s: the probe still gives `nip77`, and step 3
/// counts only its own event, the newest two hours old, though the pushed ones are below `until` too. (b) The relay
/// closes the socket at the `NEG-OPEN`: step 2 fails, step 3 goes out on a second socket opened after the first
/// closed, and the class is `paged`. Neither sends a `live` subscription. Source of truth: the tap log, the replay
/// corpus and step 5 by hand.
#[tokio::test(start_paused = true)]
async fn probe_only_hostile_answers() {
    let now = now_s();
    let stored = old_events(3);
    let newest = stored.iter().map(|e| e.created_at).max();
    let pushed: Vec<String> = fixtures::synthetic_at(50, now - 3 * HOUR)
        .iter()
        .map(|e| String::from_utf8(e.to_json()).unwrap())
        .collect();

    // (a) The push and the flood go to the actor in place of the relay's answer to step 1, all at once after the
    // `EOSE`: they come while the next steps wait for their answers.
    let mut cfg = config(stored.clone(), 0, vec![one_per_address()]);
    cfg.classes = vec![ReplayClass::Nip77(Nip77::default())];
    let net = replay(cfg).await;
    let mut play = Play::pass();
    play.up = Box::new(move |text| {
        if step_of(text) != Some(1) {
            return Up::Pass(text.to_owned());
        }
        let sub = sub_of(text);
        let mut answer = vec![format!(r#"["EOSE","{sub}"]"#)];
        answer.extend(pushed.iter().map(|e| format!(r#"["EVENT","{sub}",{e}]"#)));
        answer.extend((0..200).map(|i| format!(r#"["NOTICE","note {i}"]"#)));
        Up::Later(answer.into_iter().map(|t| (Duration::ZERO, t)).collect())
    });
    let tap = Tap::play(net.addr(0), play).await;
    let mut run = spawn_probe(tap.addr);
    let Probed { probe: got, steps } = probed(&run, Vec::new()).await.unwrap();
    assert_eq!(got.class, Class::Nip77);
    assert!(
        matches!(steps[0], Step::Live { end: End::Eose, .. }),
        "{steps:?}"
    );
    let Step::History {
        end,
        events,
        below,
        above,
        created_at,
        ..
    } = steps[2]
    else {
        panic!("{steps:?}");
    };
    assert_eq!(
        (end, events, below, above, created_at),
        (End::Eose, 1, 1, 0, newest)
    );
    assert_eq!(steps_sent(&tap), [1, 2, 3]);
    assert!(no_live(&tap));
    assert!(tap.log().iter().all(|f| f.conn == 0));
    assert_eq!(net.counters(0).upgrades.len(), 1);
    // A `NOTICE` that names no refusal is no refusal.
    assert!(run.reports.try_recv().is_err());

    // (b) No `LimitConn`: the proxy frees the place of a socket when the tap's close reaches it, which can come after
    // the next dial.
    let mut cfg = config(stored, 1, Vec::new());
    cfg.classes = vec![ReplayClass::Nip77(Nip77::default())];
    let net = replay(cfg).await;
    let mut play = Play::pass();
    play.up = Box::new(|text| {
        if step_of(text) == Some(2) {
            Up::Close
        } else {
            Up::Pass(text.to_owned())
        }
    });
    let tap = Tap::play(net.addr(0), play).await;
    let run = spawn_probe(tap.addr);
    let Probed { probe: got, steps } = probed(&run, Vec::new()).await.unwrap();
    assert_eq!(got.class, Class::Paged);
    assert!(
        matches!(steps[1], Step::Nip77 { done: None, .. }),
        "{steps:?}"
    );
    assert_eq!(steps_sent(&tap), [1, 2, 3]);
    assert!(no_live(&tap));
    // One socket at a time: every frame of the first comes before any frame of the second.
    let conns: Vec<usize> = tap.log().iter().map(|f| f.conn).collect();
    assert!(conns.is_sorted(), "{conns:?}");
    assert_eq!(conns.last(), Some(&1));
}

/// No frame of the actor in the tap log opens or names the subscription `live`.
fn no_live(tap: &Tap) -> bool {
    tap.log()
        .iter()
        .all(|f| !f.out || sub_of(&f.text) != "live")
}

/// A stop or the end of the handle in the middle of the probe of `spawn_probe`, as the deadline of `relay check`
/// does: each step held by the relay, which sends nothing for it, keeps the probe from ending (no result yet) until
/// the stop; then the probe gives no result, no step after the held one goes out, the reservation goes back, and the
/// actor ends. A relay that accepts the TCP connection and never sends a byte holds the dial until the stop the same
/// way. Source of truth: the tap log and the pool's count.
#[tokio::test(start_paused = true)]
async fn probe_only_ends_at_the_stop() {
    let net = replay(config(old_events(3), 1, Vec::new())).await;
    for held in [1, 2, 3] {
        for drop_handle in [false, true] {
            let (tap, seen) = hold_step(&net, held).await;
            let run = spawn_probe(tap.addr);
            let pool = run.pool.clone();
            let mut result = run.actor.probe(Vec::new());
            until_seen(&seen, held).await;
            assert_eq!(
                result.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty),
                "step {held}"
            );
            if drop_handle {
                drop(run.actor);
            } else {
                drop(run.stop(Stop::Clean).await);
            }
            assert!(
                tokio::time::timeout(LOST, result).await.unwrap().is_err(),
                "step {held}, drop {drop_handle}: a result"
            );
            assert_eq!(steps_sent(&tap), (1..=held).collect::<Vec<_>>());
            assert_eq!(pool.in_use(PoolKind::History), 0, "step {held}");
        }
    }

    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let run = spawn_probe(silent.local_addr().unwrap());
    let mut result = run.actor.probe(Vec::new());
    let (_held, _) = silent.accept().await.unwrap();
    assert_eq!(
        result.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    );
    drop(run.stop(Stop::Clean).await);
    assert!(
        result.await.is_err(),
        "a result from a relay that sent nothing"
    );
}

/// `spawn_probe` beside a running actor of the same relay on the same per-address table, as `relay check` beside
/// collect. With room on the relay, the probe gives `paged` on a socket of its own and the actor keeps its one live
/// session: the relay got one `live` subscription, the actor's, and one upgrade each. Behind `LimitConn` with one
/// place, which the live socket holds, the probe's dial gets HTTP 503: no result, no refusal (a 503 without
/// `Retry-After` is a failure), and the live session goes on. Source of truth: the replay's counters and the reports.
#[tokio::test(start_paused = true)]
async fn probe_only_beside_a_running_actor() {
    for limited in [false, true] {
        let hostile = if limited {
            vec![one_per_address()]
        } else {
            Vec::new()
        };
        let mut cfg = config(old_events(3), usize::from(!limited), hostile);
        cfg.classes = vec![ReplayClass::Paged];
        let net = replay(cfg).await;
        let mut actor = spawn(Some((&net, 0)), None);
        assert_eq!(actor.open().await.method, Method::Live);
        let mut probing = actor.beside_probe(net.addr(0));
        let got = probe(&probing, Vec::new()).await;
        assert_eq!(got.map(|p| p.class), (!limited).then_some(Class::Paged));
        let counters = net.counters(0);
        let live = counters.reqs.iter().filter(|r| r.sub == "live").count();
        assert_eq!(live, 1, "limited {limited}");
        assert_eq!(counters.upgrades.len(), 2, "limited {limited}");
        assert!(probing.reports.try_recv().is_err(), "limited {limited}");
        assert!(actor.reports.try_recv().is_err(), "limited {limited}");
    }
}

/// The kinds that live lists with nothing in the record.
fn lists() -> LiveLists {
    LiveLists::of(&KindPolicy::new(&[], Level::Full).unwrap(), []).unwrap()
}

/// The stored kinds of `list`, as the runs of the note `kept`.
fn kept(list: &KindList) -> String {
    let stored = list.kinds().iter().copied();
    let stored = stored.filter(|k| k.class() != Some(KindClass::Ephemeral));
    Kinds::Kept(stored.collect()).note()
}

/// Property: a relay that refuses a filter with no kinds (`CLOSED` and `NEG-ERR` with `blocked:`) is asked with the
/// known kinds for the rest of the probe, so it gets its class by that filter: NIP-77, or `paged`. Then each history
/// session, a page of a walk or a NIP-77 one, asks these kinds and gets its events; its row names the list and the
/// stored kinds of it, so its coverage holds for those alone. The relay refuses one request in all, the one of the
/// probe, also after a restart whose actor starts from the stored filter; and the walk of a relay that takes the open
/// filter asks every kind. Source of truth: the replay relay and its log; docs/spec/collect.md#class, "The second
/// filter".
#[tokio::test(start_paused = true)]
async fn open_filter_refused_asks_with_kinds() {
    let corpus = old_events(30);
    let window = Window {
        t_from: now_s() - 3 * HOUR,
        t_to: now_s() - HOUR,
    };
    let lists = lists();
    let named = format!(
        r#""listed":"{}",{}"#,
        lists.known.name(),
        kept(&lists.known)
    );
    let nip77 = ReplayClass::Nip77(Nip77::default());
    for (serves, class, mode) in [
        (nip77, Class::Nip77, Some(Hostile::RefuseOpen)),
        (ReplayClass::Paged, Class::Paged, Some(Hostile::RefuseOpen)),
        (ReplayClass::Paged, Class::Paged, None),
    ] {
        let refuses = mode.is_some();
        let normal = usize::from(!refuses);
        let mut cfg = config(corpus.clone(), normal, mode.into_iter().collect());
        cfg.classes = vec![serves];
        let net = replay(cfg).await;
        let tap = Tap::play(net.addr(0), Play::pass()).await;
        let refused = || {
            let log = tap.log().into_iter().filter(|f| !f.out);
            log.filter(|f| f.text.contains("blocked:")).count()
        };
        let (_tx, rx) = tokio::sync::watch::channel(Arc::new(lists.clone()));
        let run = spawn_stored(Some(tap.addr), shut(None), None, Some(rx.clone()));
        let got = probed(&run, Vec::new()).await.unwrap();
        let filter = if refuses {
            ReqFilter::Known
        } else {
            ReqFilter::All
        };
        assert_eq!((got.probe.class, got.probe.filter), (class, filter));
        assert!(!got.probe.auth_required && !got.probe.broad_filters_refused);
        assert_eq!(numbers(&got.steps).len(), 3 + usize::from(refuses));
        assert_eq!(refused(), usize::from(refuses));
        assert_eq!(
            run.table.paused(&run.url),
            None,
            "an answer about the filter"
        );
        run.stop(Stop::Clean).await;

        // After a restart, from the status row.
        let stored = shut(Some(got.probe.filter));
        let mut run = spawn_stored(Some(tap.addr), stored, None, Some(rx));
        let methods: &[Class] = match class {
            Class::Nip77 => &[Class::Nip77, Class::Paged],
            _ => &[Class::Paged],
        };
        for (n, by) in methods.iter().enumerate() {
            let session = SessionId(100 + u64::try_from(n).unwrap());
            run.actor.history(window, *by, session, None);
            let (mut copies, mut need) = (0, 0);
            let end = loop {
                match run.next().await {
                    Report::Copy { .. } => copies += 1,
                    Report::Checkpoint { .. } => run.actor.check(session, Vec::new()),
                    Report::Need { ids, .. } => need += ids.len(),
                    Report::SessionEnd(e) if e.session == session => break e,
                    _ => {}
                }
            };
            assert_eq!((end.status, end.window), (Status::Ok, window), "{by:?}");
            let served = if *by == Class::Nip77 { need } else { copies };
            assert_eq!(served, 30, "{by:?}");
            assert!(!end.filter.contains(r#""kinds""#), "{}", end.filter);
            assert_eq!(end.filter.contains(&named), refuses, "{}", end.filter);
        }
        assert_eq!(refused(), usize::from(refuses));
        run.stop(Stop::Clean).await;
    }
}

/// Property: a relay that serves live and NIP-77 to anyone and older events only after a login is `paged` with a key,
/// as only a walk answers its challenge: step 3 is refused, the `AUTH` goes out, and steps 1 and 3 pass behind it. With
/// no key it stays `nip77`, by its step 2. Source of truth: the refusals of the tap and its log;
/// docs/spec/collect.md#class.
#[tokio::test(start_paused = true)]
async fn history_behind_a_login_is_paged() {
    let mut cfg = config(old_events(30), 0, vec![Hostile::AuthorOnly]);
    cfg.classes = vec![ReplayClass::Nip77(Nip77::default())];
    let net = replay(cfg).await;
    for (key, class) in [(true, Class::Paged), (false, Class::Nip77)] {
        let mut play = Play::pass();
        let authed = AtomicBool::new(false);
        play.up = Box::new(move |text| {
            if text.starts_with(r#"["AUTH""#) {
                authed.store(true, Ordering::Relaxed);
            }
            let sub = text.split('"').nth(3).unwrap_or("");
            let old = text.starts_with(r#"["REQ""#) && text.contains(r#""until""#);
            if old && !authed.load(Ordering::Relaxed) {
                return Up::Answer(format!(r#"["CLOSED","{sub}","auth-required: old events"]"#));
            }
            Up::Pass(text.to_owned())
        });
        let tap = Tap::play(net.addr(0), play).await;
        let signer = key.then(|| identity(Signer::from_secret([3; 32]).unwrap(), None));
        let run = spawn_stored(Some(tap.addr), shut(None), signer, None);
        let got = probed(&run, Vec::new()).await.unwrap();
        assert_eq!((got.probe.class, got.probe.auth_required), (class, false));
        let log = tap.log().into_iter();
        let auths = log.filter(|f| f.out && f.text.starts_with(r#"["AUTH""#));
        assert_eq!(auths.count(), usize::from(key));
        run.stop(Stop::Clean).await;
    }
}

/// Property: the clock of the host keeps the `AUTH` from going out: no fact of the relay
/// (docs/spec/collect.md#auth), so the probe finds no class that holds until the next one.
#[tokio::test(start_paused = true)]
async fn no_class_while_the_clock_is_wrong() {
    let net = replay(config(old_events(30), 0, vec![Hostile::AuthReadOwn])).await;
    for (offset_s, class) in [(0, Some(Class::Paged)), (61, None)] {
        let signer = Some(identity(
            Signer::from_secret([3; 32]).unwrap(),
            Some(offset_s),
        ));
        let run = spawn_stored(Some(net.addr(0)), shut(None), signer, None);
        let got = probed(&run, Vec::new()).await;
        assert_eq!(got.map(|p| p.probe.class), class, "{offset_s} s off");
        run.stop(Stop::Clean).await;
    }
}

/// What the status row says of a relay with this `history_filter`, whose live part keeps out of the way of the counts.
fn shut(history_filter: Option<ReqFilter>) -> Stored {
    Stored {
        no_live: Some(NoLive::AuthRequired),
        history_filter,
        ..Stored::default()
    }
}
