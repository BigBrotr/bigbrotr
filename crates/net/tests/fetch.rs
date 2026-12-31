//! Property: a body fetch (`Handle::fetch`) ends with one `Report::Fetched` that names each asked id that did not come:
//! in `missed` when its request went out and no admitted copy answered it, in `unsent` when its request never went out,
//! the relay refused it, or credit 0 cut its answer, never in both; `refused` when a refusal or a host pause stopped
//! the fetch, not a failed dial; `budget` when credit 0 stopped it (docs/spec/collect.md#refetch;
//! docs/spec/collect.md#backoff; docs/spec/collect.md#scheduler, "Budget"). An answer that gives
//! some of the ids of its request and not all is a cut, by the relay or by the end of the socket: the ids left are asked
//! again, alone, until an answer gives none of them (docs/spec/collect.md#class, "Limits from measurement"). The report counts each copy that
//! the fetch did not keep, but the first copy of a bad body in each repeat (docs/spec/collect.md#verification, "The 1%
//! rule"), by reason, and says whether that rule ended it. After `stop` there is no `Fetched`.
//! Source of truth: the replay server, its own code and not the actor's: its served log, the requests it counts, the
//! events it holds; for an answer that the replay server does not give (an `EOSE` before the bodies, a copy of an id
//! not asked, a bad signature, a `CLOSED` with `auth-required:`), the tap in front of it, whose frames are written
//! here by hand.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

// The tests sit in `mod fetch` so that their names are `fetch::<name>`, the names of the issue.
mod fetch {
    use std::collections::{BTreeMap, HashSet};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, OnceLock};
    use std::time::Duration;

    use bigbrotr_core::permit::{Pool, PoolKind};
    use bigbrotr_core::policy::Selector;
    use bigbrotr_core::refusal::{Pause, Refusal as Refused};
    use bigbrotr_core::session::Status;
    use bigbrotr_core::{
        Class, Event, EventId, Kind, KindPolicy, Level, Method, RelayId, SessionId, Window,
    };
    use bigbrotr_net::actor::{Limits, Report, Samples, Stop};
    use bigbrotr_replay::{Hostile, Refusal, ServedLog, fixtures};

    use crate::common::actor::{
        BASE_MS, Run, config, limits, replay, spawn, spawn_admitting, spawn_at, spawn_limits,
        spawn_sampling, turn,
    };
    use crate::common::tap::{Play, Tap, Up, lower_limit};

    /// The ids of a fetch that did not come and the counts of the copies that it did not keep, as the actor reports
    /// them, and the ids of its copies of a kind at `skip` that it reported before its end (`Report::Skipped`).
    #[derive(Debug, Default, PartialEq, Eq)]
    struct Fetched {
        skipped: Vec<EventId>,
        missed: Vec<EventId>,
        unsent: Vec<EventId>,
        refused: bool,
        budget: bool,
        rejected: BTreeMap<String, u32>,
        violation: bool,
    }

    /// The fetch session of every test.
    const SESSION: SessionId = SessionId(101);

    /// The reports up to the `Fetched` of `SESSION`: the ids of its copies, in order, and the `Fetched`. A copy of
    /// another session, or an id in both lists, is a failure.
    async fn fetched(run: &mut Run) -> (Vec<EventId>, Fetched) {
        let (mut copies, mut skipped) = (Vec::new(), Vec::new());
        loop {
            match run.next().await {
                Report::Copy { copy, .. } => {
                    assert_eq!((copy.session(), copy.method()), (SESSION, Method::Req));
                    copies.push(copy.event().id);
                }
                Report::Skipped(k) => {
                    assert_eq!(k.session, SESSION);
                    skipped.push(k.event.id);
                }
                Report::Fetched {
                    session,
                    relay,
                    missed,
                    unsent,
                    refused,
                    budget,
                    rejected,
                    violation,
                } => {
                    assert_eq!((session, relay), (SESSION, RelayId(7)));
                    let in_missed: HashSet<&EventId> = missed.iter().collect();
                    assert!(
                        unsent.iter().all(|id| !in_missed.contains(id)),
                        "an id in both lists"
                    );
                    return (
                        copies,
                        Fetched {
                            skipped,
                            missed,
                            unsent,
                            refused,
                            budget,
                            rejected,
                            violation,
                        },
                    );
                }
                // The live session of a relay that `kill` ended, and the refusals of the host.
                Report::SessionEnd(_) | Report::SessionOpen(_) | Report::Refused { .. } => {}
                other => panic!("want the reports of the fetch, got {other:?}"),
            }
        }
    }

    /// The history `REQ`s that the relay answered: every one but the live one.
    fn history_reqs(net: &bigbrotr_replay::Handle) -> Vec<Vec<EventId>> {
        net.counters(0)
            .reqs
            .into_iter()
            .filter(|r| r.sub != "live")
            .map(|r| r.filters[0].ids.clone().unwrap_or_default())
            .collect()
    }

    fn ids(events: &[Event]) -> Vec<EventId> {
        events.iter().map(|e| e.id).collect()
    }

    /// Ids that no relay holds.
    fn unknown(n: u8) -> Vec<EventId> {
        (1..=n).map(|b| EventId([0xa0 + b; 32])).collect()
    }

    /// Hostile (#1668): a relay that never answers the `REQ` of a body fetch and sends other frames every 5 s for 10
    /// minutes, more often than the 30 s silence limit (`Play::unanswered`). None answers the request, so the fetch
    /// ends 30 s after the request went out, every id `missed`. Source of truth: the tokio clock when the tap got the
    /// `REQ`, and the tap's log of the frames it sent in that time.
    #[tokio::test(start_paused = true)]
    async fn other_frames_do_not_hold_a_fetch() {
        let corpus = fixtures::synthetic(3);
        let net = replay(config(corpus.clone(), 1, Vec::new())).await;
        let event = String::from_utf8(corpus[0].to_json()).unwrap();
        let (play, asked) =
            Play::unanswered(&event, Duration::from_secs(5), Duration::from_secs(600));
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_at(Some(tap.addr), None);
        assert_eq!(run.open().await.method, Method::Live);

        run.actor.fetch(ids(&corpus), SESSION);
        let (copies, got) = fetched(&mut run).await;
        let sent = asked.lock().unwrap().expect("the request went out");
        assert_eq!(tokio::time::Instant::now() - sent, Duration::from_secs(30));
        assert!(copies.is_empty());
        assert_eq!(
            got,
            Fetched {
                missed: ids(&corpus),
                unsent: Vec::new(),
                refused: false,
                budget: false,
                ..Fetched::default()
            }
        );
        // The frames at 5 to 25 s came before the end: they kept the socket busy, not the request open.
        let chatter = tap.history().iter().filter(|f| !f.out).count();
        assert!(chatter >= 5, "{chatter}");
    }

    /// A relay that answers the first history `REQ` with the texts `answers` makes of its subscription id, each at
    /// its time after the request; every other frame passes. The run of an actor in front of it, its live session
    /// open, and the tap.
    async fn timed(
        corpus: &[Event],
        answers: impl Fn(&str) -> Vec<(Duration, String)> + Send + Sync + 'static,
    ) -> (Run, bigbrotr_replay::Handle, Tap) {
        let net = replay(config(corpus.to_vec(), 1, Vec::new())).await;
        let asked = AtomicUsize::new(0);
        let play = Play {
            up: Box::new(move |text| {
                let history = text.starts_with(r#"["REQ""#) && !text.contains(r#""live""#);
                if history && asked.fetch_add(1, Ordering::SeqCst) == 0 {
                    Up::Later(answers(text.split('"').nth(3).unwrap()))
                } else {
                    Up::Pass(text.to_owned())
                }
            }),
            ..Play::pass()
        };
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_at(Some(tap.addr), None);
        assert_eq!(run.open().await.method, Method::Live);
        (run, net, tap)
    }

    /// Slow (docs/spec/collect.md#req-walk, rule 8): each `EVENT` of the request starts its 30 s of silence again. The
    /// relay sends the 3 asked bodies 20 s apart and its `EOSE` 20 s after the last, 80 s after the request: no gap
    /// between two answers reaches 30 s, so every id comes and none is `missed`. Source of truth: the times the test
    /// gives the tap, on the tokio clock.
    #[tokio::test(start_paused = true)]
    async fn each_event_restarts_the_silence() {
        let corpus = fixtures::synthetic(3);
        let bodies: Vec<String> = corpus
            .iter()
            .map(|e| String::from_utf8(e.to_json()).unwrap())
            .collect();
        let (mut run, _net, _tap) = timed(&corpus, move |sub| {
            let mut answers: Vec<(Duration, String)> = bodies
                .iter()
                .zip(1..)
                .map(|(body, i)| {
                    (
                        Duration::from_secs(20 * i),
                        format!(r#"["EVENT","{sub}",{body}]"#),
                    )
                })
                .collect();
            answers.push((Duration::from_secs(80), format!(r#"["EOSE","{sub}"]"#)));
            answers
        })
        .await;
        run.actor.fetch(ids(&corpus), SESSION);
        let (copies, got) = fetched(&mut run).await;
        assert_eq!(copies, ids(&corpus));
        assert_eq!(
            got,
            Fetched {
                missed: Vec::new(),
                unsent: Vec::new(),
                refused: false,
                budget: false,
                ..Fetched::default()
            }
        );
    }

    /// Restricted (docs/spec/collect.md#req-walk, rule 7): the wait for the permit of a frame is our own brake, not
    /// silence, also for a frame that answers nothing. The relay sends a `NOTICE` of 4,000 B, more than the 2,500 B
    /// that the fetch of one id reserved, 1 s after the request, and the body with its `EOSE` 45 s after it. The test
    /// holds the rest of the history pool for 40 s from the request, so the `NOTICE` waits 39 s for its permit: its
    /// 1 s and the 5 s after the wait stay under 30 s of silence, and the body comes. Source of truth: the times the
    /// test gives the tap and the pool, on the tokio clock.
    #[tokio::test(start_paused = true)]
    async fn permit_wait_is_no_silence() {
        let corpus = fixtures::synthetic(1);
        let body = String::from_utf8(corpus[0].to_json()).unwrap();
        let notice = format!(r#"["NOTICE","{}"]"#, "x".repeat(4_000));
        let (mut run, _net, tap) = timed(&corpus, move |sub| {
            vec![
                (Duration::from_secs(1), notice.clone()),
                (
                    Duration::from_secs(45),
                    format!(r#"["EVENT","{sub}",{body}]"#),
                ),
                (Duration::from_secs(45), format!(r#"["EOSE","{sub}"]"#)),
            ]
        })
        .await;
        run.actor.fetch(ids(&corpus), SESSION);
        // With the clock held: the request reaches the tap, then the test takes the rest of the pool.
        for _ in 0..1_000 {
            if tap.history().iter().any(|f| f.out && f.head().0 == "REQ") {
                break;
            }
            turn().await;
        }
        let reserved = run.pool.in_use(PoolKind::History);
        assert_eq!(reserved, 2_500);
        let rest = run.pool.size(PoolKind::History) - reserved;
        let held = run.pool.try_take(PoolKind::History, rest).unwrap();
        tokio::time::sleep(Duration::from_secs(40)).await;
        drop(held);
        let (copies, got) = fetched(&mut run).await;
        assert_eq!(copies, ids(&corpus));
        assert!(got.missed.is_empty() && got.unsent.is_empty());
    }

    /// Hostile: the governor removes the credit while the answer of a fetch comes, and the relay sends a `NOTICE`
    /// larger than what is left of the reservation of the request (3 × 2,500 B). At credit 0 no top-up comes: the
    /// fetch does not wait for credit (docs/spec/collect.md#scheduler, "Budget"), the request ends there with its
    /// socket, and the ids that did not come are `unsent`, not `missed`, with `budget`: the relay failed no attempt
    /// (docs/spec/collect.md#nip77). Before the fix the read waited for credit with no end (the findings of #606 from
    /// #1501 and on round 2 of the review of #1878). Race: the credit comes back, and a fetch of the unsent ids gets
    /// them on a new socket. Source of truth: the times the test gives the tap, the credit it sets, the pool's own
    /// count and the corpus.
    #[tokio::test(start_paused = true)]
    async fn credit_0_mid_answer() {
        let corpus = fixtures::synthetic(3);
        let body = String::from_utf8(corpus[0].to_json()).unwrap();
        let notice = format!(r#"["NOTICE","{}"]"#, "x".repeat(10_000));
        let (mut run, net, tap) = timed(&corpus, move |sub| {
            vec![
                (
                    Duration::from_secs(1),
                    format!(r#"["EVENT","{sub}",{body}]"#),
                ),
                (Duration::from_secs(2), notice.clone()),
                (Duration::from_secs(3), format!(r#"["EOSE","{sub}"]"#)),
            ]
        })
        .await;
        run.actor.fetch(ids(&corpus), SESSION);
        // With the clock held: the request reaches the tap, then the credit falls.
        for _ in 0..1_000 {
            if tap.history().iter().any(|f| f.out && f.head().0 == "REQ") {
                break;
            }
            turn().await;
        }
        assert_eq!(run.pool.in_use(PoolKind::History), 3 * 2_500);
        run.pool.credit().set(0);
        // A hang guard on the paused clock: the answer ends within its 3 s.
        let (copies, got) = tokio::time::timeout(Duration::from_secs(60), fetched(&mut run))
            .await
            .expect("the fetch waited for credit");
        assert_eq!(copies, [corpus[0].id]);
        assert_eq!(
            got,
            Fetched {
                missed: Vec::new(),
                unsent: ids(&corpus[1..]),
                refused: false,
                budget: true,
                ..Fetched::default()
            }
        );
        assert_eq!(run.pool.in_use(PoolKind::History), 0);

        run.pool.credit().set(crate::common::actor::POOL_BYTES);
        run.actor.fetch(ids(&corpus[1..]), SESSION);
        let (copies, got) = fetched(&mut run).await;
        let rest: HashSet<EventId> = ids(&corpus[1..]).into_iter().collect();
        assert_eq!(copies.into_iter().collect::<HashSet<_>>(), rest);
        assert!(got.missed.is_empty() && got.unsent.is_empty());
        assert_eq!(
            net.counters(0).upgrades.len(),
            3,
            "live, then a history socket each"
        );
    }

    /// Property: a relay that serves 1 of 3 asked ids: the 2 others are `missed`, none `unsent`, no refusal; the one
    /// served is the one copy. Oracle: the served log of the replay relay, one line per copy it sent.
    #[tokio::test(start_paused = true)]
    async fn reports_missed() {
        let held = fixtures::synthetic(1);
        let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("fetch-reports-missed-{}.log", std::process::id()));
        let mut cfg = config(held.clone(), 1, Vec::new());
        cfg.served_log = Some(ServedLog::create(&path).unwrap());
        let net = replay(cfg).await;
        let mut run = spawn(Some((&net, 0)), None);
        assert_eq!(run.open().await.method, Method::Live);

        let mut asked = unknown(2);
        asked.insert(1, held[0].id);
        run.actor.fetch(asked.clone(), SESSION);
        let (copies, got) = fetched(&mut run).await;

        let served: Vec<EventId> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| {
                let f: Vec<&str> = line.split('\t').collect();
                assert_eq!(f[2], "req", "{line}");
                EventId(hex::decode(f[1]).unwrap().try_into().unwrap())
            })
            .collect();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(served, [held[0].id]);
        assert_eq!(copies, served);
        let missed: Vec<EventId> = asked
            .iter()
            .filter(|id| !served.contains(id))
            .copied()
            .collect();
        assert_eq!(
            got,
            Fetched {
                missed,
                ..Fetched::default()
            }
        );
        // The answer that gave one of three can be a cut, so the two left are asked once more, alone.
        assert_eq!(history_reqs(&net), [asked, got.missed]);
    }

    /// The window of `announced`: the generated events and the ids that `Hostile::Advertise` makes up lie in it.
    const W: Window = Window {
        t_from: fixtures::SYNTHETIC_BASE - 86_400,
        t_to: fixtures::SYNTHETIC_BASE + 86_400,
    };

    /// A NIP-77 session of the relay on `W` against an empty local set, with `need` as its need sample: it ends `ok`.
    /// The ids that the relay announced.
    async fn announced(run: &mut Run, need: Vec<EventId>) -> Vec<EventId> {
        run.actor.history(W, Class::Nip77, SESSION, None);
        let mut listed = Vec::new();
        loop {
            match run.next().await {
                Report::Need { ids, .. } => listed.extend(ids),
                Report::Samples { reply, .. } => reply
                    .send(Samples {
                        need: need.clone(),
                        ..Samples::default()
                    })
                    .unwrap(),
                Report::SessionEnd(e) if e.session == SESSION => {
                    assert_eq!((e.status, e.window), (Status::Ok, W));
                    return listed;
                }
                _ => {}
            }
        }
    }

    fn sorted(mut ids: Vec<EventId>) -> Vec<EventId> {
        ids.sort_unstable();
        ids
    }

    /// The `REQ`s by ids that the relay got: the number of ids and the `limit` of each.
    fn limits_by_ids(net: &bigbrotr_replay::Handle) -> Vec<(usize, Option<usize>)> {
        net.counters(0)
            .reqs
            .into_iter()
            .flat_map(|r| r.filters)
            .filter_map(|f| f.ids.map(|ids| (ids.len(), f.limit)))
            .collect()
    }

    /// Property: a request by ids carries `limit` = its number of ids, so a relay that returns 100 events for a filter
    /// with no `limit` and takes a `limit` up to 1,000 (NIP-11) serves the 400 bodies that it announced by NIP-77 in
    /// one request, none missed. Source of truth: the corpus, and the filters
    /// that the relay got.
    #[tokio::test(start_paused = true)]
    async fn ids_request_has_limit() {
        let corpus = fixtures::synthetic(400);
        let net = replay(config(corpus.clone(), 1, Vec::new())).await;
        let tap = Tap::play(net.addr(0), Play::stated(100, 1_000)).await;
        let mut run = spawn_sampling(tap.addr, limits());
        let need = announced(&mut run, ids(&corpus[..20])).await;
        assert_eq!(sorted(need.clone()), sorted(ids(&corpus)));
        run.actor.fetch(need, SESSION);
        let (copies, got) = fetched(&mut run).await;
        assert_eq!(sorted(copies), sorted(ids(&corpus)));
        assert_eq!(got, Fetched::default());
        assert_eq!(limits_by_ids(&net), [(20, Some(20)), (400, Some(400))]);
    }

    /// Property: an answer that gives some of its ids and not all can be a cut, so the ids left go out again, all in
    /// one request with no other id, until an answer gives none of them. Restricted: a relay whose `max_limit` is 200
    /// announces 500 ids: 3 requests bring the 500 bodies, and no id is `missed`, so none has a failed attempt. A
    /// relay that announces 500 ids and holds 1 of them gets 2 requests, and the 499 are `missed` once. Source of
    /// truth: the corpus in the order of the relay's answers (newest first, then the lowest id; NIP-01), and the
    /// filters that the relay got.
    #[tokio::test(start_paused = true)]
    async fn cut_answer_is_no_attempt() {
        let mut corpus = fixtures::synthetic(500);
        corpus.sort_by_key(|e| (std::cmp::Reverse(e.created_at), e.id));
        let net = replay(config(corpus.clone(), 1, Vec::new())).await;
        let tap = Tap::play(net.addr(0), Play::stated(200, 200)).await;
        let mut run = spawn_sampling(tap.addr, limits());
        let need = announced(&mut run, ids(&corpus[..20])).await;
        run.actor.fetch(need, SESSION);
        let (copies, got) = fetched(&mut run).await;
        assert_eq!(copies, ids(&corpus), "each body once");
        assert_eq!(got, Fetched::default());
        let asked: Vec<Vec<EventId>> = history_reqs(&net).into_iter().map(sorted).collect();
        let left = |n: usize| sorted(ids(&corpus[n..]));
        assert_eq!(asked[1..], [left(0), left(200), left(400)]);

        let made_up = Hostile::Advertise {
            ids: 499,
            serve: false,
        };
        let held = fixtures::synthetic(1);
        let net = replay(config(held.clone(), 0, vec![made_up])).await;
        let mut run = spawn_sampling(net.addr(0), limits());
        let need = announced(&mut run, ids(&held)).await;
        assert_eq!(need.len(), 500);
        run.actor.fetch(need.clone(), SESSION);
        let (copies, got) = fetched(&mut run).await;
        assert_eq!(copies, ids(&held));
        let absent: Vec<EventId> = need.into_iter().filter(|id| *id != held[0].id).collect();
        assert_eq!(
            got,
            Fetched {
                missed: absent.clone(),
                ..Fetched::default()
            }
        );
        assert_eq!(
            limits_by_ids(&net)[1..],
            [(500, Some(500)), (499, Some(499))]
        );
        assert_eq!(history_reqs(&net)[2], absent);
    }

    /// Property: an event above the message limit costs a body fetch its own id and nothing else: the other bodies of
    /// the request come in the same answer, the socket stays for the next fetch, and only the large ones are `missed`
    /// (docs/spec/flow.md#path, step 2). The large ones are the first, one in the middle and the last of the answer.
    /// Hostile: a relay that sends more large messages than the request has ids is not read on: the socket ends and
    /// the id is `missed`. Source of truth: the corpus and the sizes made here, and the upgrades and the filters that
    /// the relay got.
    #[tokio::test(start_paused = true)]
    async fn large_event_costs_its_own_id() {
        const LARGE: usize = 600 << 10;
        let small = fixtures::synthetic(20);
        let mut times: Vec<u64> = small.iter().map(|e| e.created_at).collect();
        times.sort_unstable();
        let large: Vec<Event> = [times[0] - 1, times[10], times[19] + 1]
            .iter()
            .map(|at| fixtures::sized_at(LARGE, *at))
            .collect();
        let corpus: Vec<Event> = small.iter().chain(&large).cloned().collect();
        let net = replay(config(corpus.clone(), 1, Vec::new())).await;
        let mut run = spawn(Some((&net, 0)), None);
        assert_eq!(run.open().await.method, Method::Live);
        run.actor.fetch(ids(&corpus), SESSION);
        let (copies, got) = fetched(&mut run).await;
        assert_eq!(sorted(copies), sorted(ids(&small)));
        let want = Fetched {
            missed: ids(&large),
            ..Fetched::default()
        };
        assert_eq!(got, want);
        // No second request for the ids left: the large messages say why they did not come.
        assert_eq!(history_reqs(&net).len(), 1);
        run.actor.fetch(ids(&small[..1]), SESSION);
        let (copies, got) = fetched(&mut run).await;
        assert_eq!((copies, got), (ids(&small[..1]), Fetched::default()));
        // The live socket and the history socket.
        assert_eq!(net.counters(0).upgrades.len(), 2);

        // It answers each `REQ` first with a large message that nothing asked: with the one asked, two for one id.
        let hostile = vec![Hostile::Huge { bytes: LARGE }];
        let net = replay(config(corpus.clone(), 0, hostile)).await;
        let mut run = spawn(Some((&net, 0)), None);
        run.actor.fetch(ids(&large[..1]), SESSION);
        let (copies, got) = fetched(&mut run).await;
        let want = Fetched {
            missed: ids(&large[..1]),
            ..Fetched::default()
        };
        assert_eq!((copies, got), (Vec::new(), want));
        run.actor.fetch(ids(&small[..1]), SESSION);
        let (copies, _) = fetched(&mut run).await;
        assert_eq!(copies, ids(&small[..1]));
        assert_eq!(net.counters(0).upgrades.len(), 3);
    }

    /// Property: an answer that the end of the socket cuts is no failed attempt for the ids left: the fetch asks them on
    /// the next connection, until each body came, and none is asked again. Hostile: a relay that ends each socket at
    /// the first body gives none, so each id is `missed` after one connection. Source of truth: the corpus in the order of the relay's answers, the filters and
    /// the upgrades that the relay got.
    #[tokio::test(start_paused = true)]
    async fn closed_answer_is_no_attempt() {
        let mut corpus = fixtures::synthetic(500);
        corpus.sort_by_key(|e| (std::cmp::Reverse(e.created_at), e.id));
        let modes = [200, 0].map(|bodies| Hostile::CloseAfter { bodies });
        let net = replay(config(corpus.clone(), 0, modes.to_vec())).await;
        let mut run = spawn(Some((&net, 0)), None);
        run.actor.fetch(ids(&corpus), SESSION);
        let (copies, got) = fetched(&mut run).await;
        assert_eq!(copies, ids(&corpus), "each body once");
        assert_eq!(got, Fetched::default());
        let asked: Vec<Vec<EventId>> = history_reqs(&net).into_iter().map(sorted).collect();
        let left = |n: usize| sorted(ids(&corpus[n..]));
        assert_eq!(asked, [left(0), left(200), left(400)]);
        // The live socket and three of the fetch.
        assert_eq!(net.counters(0).upgrades.len(), 4);

        let mut run = spawn(Some((&net, 1)), None);
        run.actor.fetch(ids(&corpus[..3]), SESSION);
        let (copies, got) = fetched(&mut run).await;
        let want = Fetched {
            missed: ids(&corpus[..3]),
            ..Fetched::default()
        };
        assert_eq!((copies, got), (Vec::new(), want));
        assert_eq!(net.counters(1).upgrades.len(), 2);
    }

    /// Property: ids that the relay does not hold are no cut. A relay announces 500 ids and holds 499: the first fetch
    /// names the id left `missed`, and so does each of the two that collect sends after it, one request each: 3
    /// attempts. The ids of the check of a walk are asked once, though the relay holds one of the two; and no request
    /// by ids changes the page: each walk asks 500 on its first page. Source of truth: the corpus, and the filters
    /// that the relay got.
    #[tokio::test(start_paused = true)]
    async fn absent_ids_are_no_cut() {
        let corpus = fixtures::synthetic(499);
        let made_up = Hostile::Advertise {
            ids: 1,
            serve: false,
        };
        let net = replay(config(corpus.clone(), 0, vec![made_up])).await;
        let mut run = spawn_sampling(net.addr(0), limits());
        let mut need = announced(&mut run, ids(&corpus[..20])).await;
        for attempt in 1..=3 {
            run.actor.fetch(need, SESSION);
            let (copies, got) = fetched(&mut run).await;
            let came = if attempt == 1 { corpus.len() } else { 0 };
            assert_eq!(copies.len(), came, "attempt {attempt}");
            assert_eq!(got.missed.len(), 1, "attempt {attempt}");
            need = got.missed;
        }
        let one = (1, Some(1));
        assert_eq!(limits_by_ids(&net)[1..], [(500, Some(500)), one, one, one]);

        let before = net.counters(0).reqs.len();
        let absent = need[0];
        for (n, check) in [(102, vec![corpus[0].id, absent]), (103, Vec::new())] {
            run.actor.history(W, Class::Paged, SessionId(n), None);
            loop {
                match run.next().await {
                    Report::Checkpoint { session, .. } => run.actor.check(session, check.clone()),
                    Report::SessionEnd(e) if e.session == SessionId(n) => break,
                    _ => {}
                }
            }
        }
        let asked: Vec<_> = net.counters(0).reqs[before..]
            .iter()
            .map(|r| (r.filters[0].ids.as_ref().map(Vec::len), r.filters[0].limit))
            .collect();
        // Of each walk: the page of all 499, their oldest second again, and the empty page below it.
        let page = (None, Some(500));
        let check = (Some(2), Some(2));
        assert_eq!(asked, [page, page, page, check, page, page, page]);
    }

    /// Property: a relay that sends the event of an id, of a kind at `skip`, did not leave it out: the id is not asked
    /// again with the ids that a cut answer left, and it is `missed` once, as no body of it is kept. The relay serves at
    /// most 2 events per filter and holds 3, the newest of the skipped kind: its first answer is that event and one
    /// body, and the second request asks the third id alone. Source of truth: the corpus, and the filters that the relay
    /// got.
    #[tokio::test(start_paused = true)]
    async fn skipped_kind_is_not_left() {
        let mut corpus = fixtures::synthetic(2);
        corpus.sort_by_key(|e| (std::cmp::Reverse(e.created_at), e.id));
        let skipped = fixtures::signed(
            &fixtures::keys()[0],
            corpus[0].created_at + 10,
            Kind(4_242),
            Vec::new(),
            "skipped".into(),
        );
        corpus.insert(0, skipped.clone());
        let net = replay(config(corpus.clone(), 1, Vec::new())).await;
        let tap = Tap::play(net.addr(0), Play::stated(2, 2)).await;
        let policy =
            KindPolicy::new(&[(Selector::Kind(Kind(4_242)), Level::Skip)], Level::Full).unwrap();
        let mut run = spawn_admitting(tap.addr, policy, Arc::new(|_| None));
        assert_eq!(run.open().await.method, Method::Live);
        run.actor.fetch(ids(&corpus), SESSION);
        let (copies, got) = fetched(&mut run).await;
        assert_eq!(copies, ids(&corpus[1..]));
        assert_eq!(
            got,
            Fetched {
                skipped: vec![skipped.id],
                missed: vec![skipped.id],
                rejected: BTreeMap::from([("skipped".into(), 1)]),
                ..Fetched::default()
            }
        );
        assert_eq!(history_reqs(&net), [ids(&corpus), ids(&corpus[2..])]);
    }

    /// Property: a fetch gives collect each body that it asked of a kind at `skip`, an ephemeral one too
    /// (docs/spec/collect.md#skipped-id), under the policy that skips no other kind; one that comes before
    /// the relay refuses the request goes too. Hostile: an ephemeral event that nobody asked is counted and goes
    /// nowhere, so a relay cannot fill the dedupe map with them. Source of truth: the frames that the test gives the tap.
    #[tokio::test(start_paused = true)]
    async fn asked_ephemeral_bodies_reported() {
        let signed = |at: u64, kind: u16| {
            let key = &fixtures::keys()[0];
            let at = fixtures::SYNTHETIC_BASE + at;
            fixtures::signed(key, at, Kind(kind), Vec::new(), String::new())
        };
        let (asked, note, other) = (signed(1, 20_001), signed(2, 1), signed(3, 20_001));
        let corpus = [asked.clone(), note.clone()];
        for refused in [false, true] {
            let bodies: Vec<String> = [&asked, &other, &note][..if refused { 2 } else { 3 }]
                .iter()
                .map(|e| String::from_utf8(e.to_json()).unwrap())
                .collect();
            let play = Play {
                up: Box::new(move |text| {
                    if !text.contains(r#""ids":"#) {
                        return Up::Pass(text.to_owned());
                    }
                    let sub = text.split('"').nth(3).unwrap();
                    let mut answer: Vec<String> = bodies
                        .iter()
                        .map(|e| format!(r#"["EVENT","{sub}",{e}]"#))
                        .collect();
                    answer.push(if refused {
                        format!(r#"["CLOSED","{sub}","rate-limited: slow down"]"#)
                    } else {
                        format!(r#"["EOSE","{sub}"]"#)
                    });
                    Up::Later(answer.into_iter().map(|a| (Duration::ZERO, a)).collect())
                }),
                ..Play::pass()
            };
            let net = replay(config(corpus.to_vec(), 1, Vec::new())).await;
            let tap = Tap::play(net.addr(0), play).await;
            let policy = KindPolicy::new(&[], Level::Full).unwrap();
            let mut run = spawn_admitting(tap.addr, policy, Arc::new(|_| None));
            assert_eq!(run.open().await.method, Method::Live);
            run.actor.fetch(ids(&corpus), SESSION);
            let (copies, got) = fetched(&mut run).await;
            assert_eq!(copies, if refused { vec![] } else { vec![note.id] });
            assert_eq!(got.skipped, [asked.id]);
            assert_eq!(got.rejected, BTreeMap::from([("skipped".into(), 2)]));
            assert_eq!(got.refused, refused);
        }
    }

    /// Hostile: a relay that gives one body per answer cannot hold the fetch longer than it gives bodies. One new body
    /// per answer: 20 ids take 20 requests, each for the ids left. The same body again: it is none of the ids left, so
    /// the second answer is the last, and they are `missed`. Source of truth: the `REQ`s in the log of the tap.
    #[tokio::test(start_paused = true)]
    async fn one_id_per_answer_ends() {
        let corpus = fixtures::synthetic(20);
        let net = replay(config(corpus.clone(), 1, Vec::new())).await;
        let tap = Tap::play(net.addr(0), Play::stated(1, 1)).await;
        let mut run = spawn_at(Some(tap.addr), None);
        assert_eq!(run.open().await.method, Method::Live);
        run.actor.fetch(ids(&corpus), SESSION);
        let (copies, got) = fetched(&mut run).await;
        assert_eq!(sorted(copies), sorted(ids(&corpus)));
        assert_eq!(got, Fetched::default());
        let asked: Vec<usize> = history_reqs(&net).iter().map(Vec::len).collect();
        assert_eq!(asked, (1..=20).rev().collect::<Vec<_>>());

        let body = String::from_utf8(corpus[0].to_json()).unwrap();
        let play = Play {
            up: Box::new(move |text| {
                if !text.contains(r#""ids":"#) {
                    return Up::Pass(text.to_owned());
                }
                let sub = text.split('"').nth(3).unwrap();
                Up::Later(vec![
                    (Duration::ZERO, format!(r#"["EVENT","{sub}",{body}]"#)),
                    (Duration::ZERO, format!(r#"["EOSE","{sub}"]"#)),
                ])
            }),
            ..Play::pass()
        };
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_at(Some(tap.addr), None);
        assert_eq!(run.open().await.method, Method::Live);
        run.actor.fetch(ids(&corpus), SESSION);
        let (copies, got) = fetched(&mut run).await;
        assert_eq!(copies, [corpus[0].id]);
        assert_eq!(got.missed, ids(&corpus[1..]));
        assert_eq!(got.rejected, BTreeMap::from([("out_of_filter".into(), 1)]));
        assert_eq!(requests(&tap), 2);
    }

    /// The history `REQ`s that the actor sent.
    fn requests(tap: &Tap) -> usize {
        let history = tap.history();
        history
            .iter()
            .filter(|f| f.out && f.head().0 == "REQ")
            .count()
    }

    /// Race: something stops the fetch between the cut answer and the end of the request of the ids left. The relay
    /// serves 2 of 5 ids, then:
    /// - it closes the socket on the second request: the ids left are `missed`, as those of any request with no answer;
    /// - it refuses the second request for its rate: they are `unsent`, `refused`: no attempt;
    /// - the credit falls to 0 with the end of the first answer: the second request does not go out, and they are
    ///   `unsent`, `budget`;
    /// - collect stops the actor while the second request is open: no `Fetched`, and no third request.
    ///
    /// Source of truth: the `REQ`s in the log of the tap, whose hooks play each case.
    #[tokio::test(start_paused = true)]
    async fn stopped_between_cut_answers() {
        let mut corpus = fixtures::synthetic(5);
        corpus.sort_by_key(|e| (std::cmp::Reverse(e.created_at), e.id));
        let left = ids(&corpus[2..]);
        let missed = Fetched {
            missed: left.clone(),
            ..Fetched::default()
        };
        let refused = Fetched {
            unsent: left.clone(),
            refused: true,
            ..Fetched::default()
        };
        let budget = Fetched {
            unsent: left,
            budget: true,
            ..Fetched::default()
        };
        let cases = [
            ("closed", Some(missed), 2),
            ("refused", Some(refused), 2),
            ("credit 0", Some(budget), 1),
            ("stop", None, 2),
        ];
        for (case, want, reqs) in cases {
            let net = replay(config(corpus.clone(), 1, Vec::new())).await;
            let pool: Arc<OnceLock<Pool>> = Arc::default();
            let credit = pool.clone();
            let asked = AtomicUsize::new(0);
            let play = Play {
                up: Box::new(move |text| {
                    if !text.contains(r#""ids":"#) {
                        return Up::Pass(text.to_owned());
                    }
                    if asked.fetch_add(1, Ordering::SeqCst) == 0 {
                        return Up::Pass(lower_limit(text, 2));
                    }
                    let sub = text.split('"').nth(3).unwrap();
                    match case {
                        "closed" => Up::Close,
                        "refused" => {
                            Up::Answer(format!(r#"["CLOSED","{sub}","rate-limited: slow down"]"#))
                        }
                        _ => Up::Later(Vec::new()),
                    }
                }),
                down: Box::new(move |text| {
                    if case == "credit 0" && text.starts_with(r#"["EOSE","h"#) {
                        credit.get().unwrap().credit().set(0);
                    }
                    Some(text.to_owned())
                }),
            };
            let tap = Tap::play(net.addr(0), play).await;
            let mut run = spawn_at(Some(tap.addr), None);
            assert!(pool.set(run.pool.clone()).is_ok());
            assert_eq!(run.open().await.method, Method::Live);
            run.actor.fetch(ids(&corpus), SESSION);
            if let Some(want) = want {
                let (copies, got) = fetched(&mut run).await;
                assert_eq!(copies, ids(&corpus[..2]), "{case}");
                assert_eq!(got, want, "{case}");
            } else {
                while requests(&tap) < 2 {
                    turn().await;
                }
                let rest = run.stop(Stop::Removed).await;
                assert!(
                    !rest.iter().any(|r| matches!(r, Report::Fetched { .. })),
                    "{rest:?}"
                );
            }
            assert_eq!(requests(&tap), reqs, "{case}");
        }
    }

    /// One hostile case: the relay plays `hostile` (none: a normal relay), the actor runs with `limits`, and its live
    /// session is open. The run, the relay, and its corpus of 3 events, which the case asks.
    async fn case(
        hostile: Vec<Hostile>,
        limits: Limits,
    ) -> (Run, bigbrotr_replay::Handle, Vec<Event>) {
        let corpus = fixtures::synthetic(3);
        let normal = usize::from(hostile.is_empty());
        let net = replay(config(corpus.clone(), normal, hostile)).await;
        let mut run = spawn_limits(Some(net.addr(0)), None, limits);
        assert_eq!(run.open().await.method, Method::Live);
        (run, net, corpus)
    }

    /// Property (case table): each way a request does not get its bodies lands in its own list.
    /// - a host pause before the fetch: all 3 `unsent`, `refused`, and the relay gets no history `REQ`;
    /// - a host pause that begins while the request waits for a slot under the host ceiling, after its dial: the same;
    /// - `CLOSED rate-limited:`: all 3 `unsent`, `refused`;
    /// - a dial that fails: all 3 `unsent`, not `refused`;
    /// - the relay gone after the first `EVENT`: the 2 others are asked again on a new connection, whose dial fails, so
    ///   `unsent`: the cut answer is no attempt of theirs (docs/spec/collect.md#class, "Limits from measurement");
    /// - an `EOSE` before the bodies: all 3 `missed`, and the late body is no copy of this fetch or the next;
    /// - a copy with a bad signature, or of an id not asked: it answers nothing, so its asked id is `missed`, and it
    ///   counts in `rejected` (`bad_sig`, `out_of_filter`);
    /// - restricted: `CLOSED auth-required:` on the first of two requests: its ids `missed`, and the second still
    ///   goes out and is served;
    /// - 1,200 ids whose second request is refused for rate: the ids of requests 2 and 3 `unsent`, `refused`;
    /// - an id asked twice and served: asked once, one copy, in no list.
    #[tokio::test(start_paused = true)]
    async fn hostile_answers_split() {
        // A host pause before the fetch.
        let (mut run, net, corpus) = case(Vec::new(), limits()).await;
        let pause = Pause {
            until_ms: BASE_MS + 600_000,
            wait_s: 600,
        };
        run.table.pause(&run.url, pause);
        run.actor.fetch(ids(&corpus), SESSION);
        let (copies, got) = fetched(&mut run).await;
        assert!(copies.is_empty());
        let all = Fetched {
            missed: Vec::new(),
            unsent: ids(&corpus),
            refused: true,
            budget: false,
            ..Fetched::default()
        };
        assert_eq!(got, all);
        assert!(history_reqs(&net).is_empty());

        // A host pause that begins while the request waits for its slot, after the dial.
        let (mut run, net, corpus) = case(Vec::new(), limits()).await;
        while run.table.try_request(&run.url).is_ok() {}
        // The lookup of the live dial, then the one of the history dial: the request waits for its slot after it.
        run.lookups.recv().await.unwrap();
        run.actor.fetch(ids(&corpus), SESSION);
        run.lookups.recv().await.unwrap();
        for _ in 0..100 {
            turn().await;
        }
        run.table
            .refused(&run.url, Refused::ClosedRateLimited, Some(120), 0);
        let (copies, got) = fetched(&mut run).await;
        assert!(copies.is_empty());
        assert_eq!(got, all);
        assert!(history_reqs(&net).is_empty());

        // `CLOSED rate-limited:`: the live `REQ` is the one request of the minute.
        let refuse = Hostile::Refuse(Refusal::RateLimited { per_minute: 1 });
        let (mut run, net, corpus) = case(vec![refuse], limits()).await;
        run.actor.fetch(ids(&corpus), SESSION);
        let (copies, got) = fetched(&mut run).await;
        assert!(copies.is_empty());
        assert_eq!(got.unsent, ids(&corpus));
        assert!(got.missed.is_empty() && got.refused);
        assert_eq!(net.counters(0).requests.len(), 2);
        assert!(run.table.paused(&run.url).is_some());

        // A dial that fails: the name has no address any more.
        let (mut run, net, corpus) = case(Vec::new(), limits()).await;
        *run.address.lock().unwrap() = None;
        run.actor.fetch(ids(&corpus), SESSION);
        let (copies, got) = fetched(&mut run).await;
        assert!(copies.is_empty());
        assert_eq!(
            got,
            Fetched {
                missed: Vec::new(),
                unsent: ids(&corpus),
                refused: false,
                budget: false,
                ..Fetched::default()
            }
        );
        assert!(history_reqs(&net).is_empty());
        assert!(run.table.paused(&run.url).is_none());

        // The relay gone after the first `EVENT`: it writes 50 bytes a second, so the next body is still on its way
        // when it ends.
        let patient = Limits {
            silent_s: 3_600,
            ..limits()
        };
        let slow = Hostile::Slow { bytes_per_s: 50 };
        let (mut run, net, corpus) = case(vec![slow], patient).await;
        run.actor.fetch(ids(&corpus), SESSION);
        let first = loop {
            match run.next().await {
                Report::Copy { copy, .. } => break copy.event().id,
                Report::Fetched { .. } => panic!("the fetch ended before its first body"),
                _ => {}
            }
        };
        net.kill(0).await;
        let (copies, got) = fetched(&mut run).await;
        assert!(copies.is_empty());
        let rest: Vec<EventId> = ids(&corpus).into_iter().filter(|id| *id != first).collect();
        assert_eq!(
            got,
            Fetched {
                missed: Vec::new(),
                unsent: rest,
                refused: false,
                budget: false,
                ..Fetched::default()
            }
        );

        eose_first().await;
        not_an_answer().await;
        restricted().await;
        second_request_refused().await;
        asked_twice().await;
    }

    /// An id asked twice and served: each id is asked once, so the one copy answers it and it is in neither list. The
    /// relay's log of the `REQ`s shows each id once.
    async fn asked_twice() {
        let (mut run, net, corpus) = case(Vec::new(), limits()).await;
        let (a, b) = (corpus[0].id, corpus[1].id);
        run.actor.fetch(vec![a, a, b, a], SESSION);
        let (mut copies, got) = fetched(&mut run).await;
        copies.sort_unstable();
        let mut want = vec![a, b];
        want.sort_unstable();
        assert_eq!(copies, want);
        assert_eq!(
            got,
            Fetched {
                missed: Vec::new(),
                unsent: Vec::new(),
                refused: false,
                budget: false,
                ..Fetched::default()
            }
        );
        assert_eq!(history_reqs(&net), [vec![a, b]]);
    }

    /// An `EOSE` before the bodies: the tap answers the first history `REQ` itself with its `EOSE`, then a body of
    /// it. The second fetch, of the same id, goes to the relay.
    async fn eose_first() {
        let corpus = fixtures::synthetic(3);
        let net = replay(config(corpus.clone(), 1, Vec::new())).await;
        let late = corpus[0].to_json();
        let late = String::from_utf8(late).unwrap();
        let answered = AtomicUsize::new(0);
        let play = Play {
            up: Box::new(move |text| {
                let history = text.starts_with(r#"["REQ""#) && !text.contains(r#""live""#);
                if history && answered.fetch_add(1, Ordering::SeqCst) == 0 {
                    let sub = text.split('"').nth(3).unwrap();
                    Up::Later(vec![
                        (Duration::ZERO, format!(r#"["EOSE","{sub}"]"#)),
                        (Duration::ZERO, format!(r#"["EVENT","{sub}",{late}]"#)),
                    ])
                } else {
                    Up::Pass(text.to_owned())
                }
            }),
            ..Play::pass()
        };
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_at(Some(tap.addr), None);
        assert_eq!(run.open().await.method, Method::Live);
        run.actor.fetch(ids(&corpus), SESSION);
        let (copies, got) = fetched(&mut run).await;
        assert!(copies.is_empty());
        assert_eq!(
            got,
            Fetched {
                missed: ids(&corpus),
                unsent: Vec::new(),
                refused: false,
                budget: false,
                ..Fetched::default()
            }
        );
        run.actor.fetch(vec![corpus[0].id], SESSION);
        let (copies, got) = fetched(&mut run).await;
        assert_eq!(copies, [corpus[0].id], "the late body is no copy");
        assert!(got.missed.is_empty() && got.unsent.is_empty());
    }

    /// A copy of an id not asked, and a copy with a bad signature: the tap asks the relay for X in place of B, and
    /// breaks the signature of C on its way back. The relay serves A, X and C; only A answers. B and C are asked again,
    /// and that answer, X and C, gives none of them, so it is the last.
    async fn not_an_answer() {
        let corpus = fixtures::synthetic(4);
        let net = replay(config(corpus.clone(), 1, Vec::new())).await;
        let hex_of = |e: &Event| hex::encode(e.id.0);
        let (b, x, c) = (hex_of(&corpus[1]), hex_of(&corpus[3]), hex_of(&corpus[2]));
        let up_b = b.clone();
        let play = Play {
            up: Box::new(move |text| Up::Pass(text.replace(&up_b, &x))),
            down: Box::new(move |text| {
                if !(text.starts_with(r#"["EVENT""#) && text.contains(&c)) {
                    return Some(text.to_owned());
                }
                // The first hex digit of the signature, changed.
                let at = text.find(r#""sig":""#).unwrap() + 7;
                let digit = if &text[at..=at] == "0" { "1" } else { "0" };
                Some(format!("{}{digit}{}", &text[..at], &text[at + 1..]))
            }),
        };
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_at(Some(tap.addr), None);
        assert_eq!(run.open().await.method, Method::Live);
        let asked = ids(&corpus[..3]);
        run.actor.fetch(asked.clone(), SESSION);
        let (copies, got) = fetched(&mut run).await;
        assert_eq!(copies, [asked[0]]);
        // Each copy that answers nothing is counted in the report: X as `out_of_filter`, C as `bad_sig`, once for its
        // two requests.
        assert_eq!(
            got,
            Fetched {
                skipped: Vec::new(),
                missed: vec![asked[1], asked[2]],
                unsent: Vec::new(),
                refused: false,
                budget: false,
                rejected: BTreeMap::from([("bad_sig".into(), 1), ("out_of_filter".into(), 2)]),
                violation: false,
            }
        );
        // The relay sent X and C, to both requests: it answered, with no answer to what was asked.
        let sent: Vec<String> = tap
            .history()
            .into_iter()
            .filter(|f| !f.out && f.head().0 == "EVENT")
            .map(|f| f.text)
            .collect();
        assert_eq!(sent.len(), 5, "{sent:?}");
        assert!(sent.iter().any(|t| t.contains(&hex_of(&corpus[3]))));
        assert!(!sent.iter().any(|t| t.contains(&b)));
    }

    /// Restricted: the tap answers the first of two requests with `CLOSED auth-required:`, which refuses nothing:
    /// its 500 ids are `missed`, and the second request of 100 goes to the relay on a new id, which serves them.
    async fn restricted() {
        let corpus = fixtures::synthetic(600);
        let net = replay(config(corpus.clone(), 1, Vec::new())).await;
        let answered = AtomicUsize::new(0);
        let play = Play {
            up: Box::new(move |text| {
                let history = text.starts_with(r#"["REQ""#) && !text.contains(r#""live""#);
                if history && answered.fetch_add(1, Ordering::SeqCst) == 0 {
                    let sub = text.split('"').nth(3).unwrap();
                    Up::Answer(format!(
                        r#"["CLOSED","{sub}","auth-required: we only serve our members"]"#
                    ))
                } else {
                    Up::Pass(text.to_owned())
                }
            }),
            ..Play::pass()
        };
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_at(Some(tap.addr), None);
        assert_eq!(run.open().await.method, Method::Live);
        let asked = ids(&corpus);
        run.actor.fetch(asked.clone(), SESSION);
        let (copies, got) = fetched(&mut run).await;
        let mut copies = copies;
        copies.sort_unstable();
        let mut second = asked[500..].to_vec();
        second.sort_unstable();
        assert_eq!(copies, second);
        assert_eq!(
            got,
            Fetched {
                missed: asked[..500].to_vec(),
                unsent: Vec::new(),
                refused: false,
                budget: false,
                ..Fetched::default()
            }
        );
        assert_eq!(history_reqs(&net), [asked[500..].to_vec()]);
        assert!(run.table.paused(&run.url).is_none());
        // The second request has an id of its own, also after the `CLOSED` of the first
        // (docs/spec/collect.md#req-walk, rule 5).
        let subs: Vec<String> = tap
            .history()
            .iter()
            .filter(|f| f.out && f.head().0 == "REQ")
            .map(|f| f.head().1.to_owned())
            .collect();
        assert_eq!(subs.len(), 2, "{subs:?}");
        assert_ne!(subs[0], subs[1]);
    }

    /// 1,200 ids, and a relay that takes 2 requests a minute: the live `REQ` and the first 500 ids. The second
    /// request gets `CLOSED rate-limited:`, the host pauses, and the third does not go out.
    async fn second_request_refused() {
        let corpus = fixtures::synthetic(1_200);
        let refuse = Hostile::Refuse(Refusal::RateLimited { per_minute: 2 });
        let net = replay(config(corpus.clone(), 0, vec![refuse])).await;
        let mut run = spawn(Some((&net, 0)), None);
        assert_eq!(run.open().await.method, Method::Live);
        let asked = ids(&corpus);
        run.actor.fetch(asked.clone(), SESSION);
        let (copies, got) = fetched(&mut run).await;
        let mut copies = copies;
        copies.sort_unstable();
        let mut first = asked[..500].to_vec();
        first.sort_unstable();
        assert_eq!(copies, first);
        assert_eq!(
            got,
            Fetched {
                missed: Vec::new(),
                unsent: asked[500..].to_vec(),
                refused: true,
                budget: false,
                ..Fetched::default()
            }
        );
        assert_eq!(history_reqs(&net), [asked[..500].to_vec()]);
        // The live `REQ`, the first request, and the refused second: the third never reached the relay.
        assert_eq!(net.counters(0).requests.len(), 3);
    }

    /// Property: `stop` while the request is open ends the fetch with no `Fetched`, before or after the stop. The relay
    /// sends the stored body and never its `EOSE`. Source of truth: the replay relay, which counts the `REQ`.
    #[tokio::test(start_paused = true)]
    async fn stop_reports_nothing() {
        let corpus = fixtures::synthetic(1);
        let net = replay(config(corpus.clone(), 0, vec![Hostile::NoEose])).await;
        // The live `REQ` gets no `EOSE` either, so no live session opens before the stop.
        let mut run = spawn(Some((&net, 0)), None);
        let mut asked = ids(&corpus);
        asked.extend(unknown(2));
        run.actor.fetch(asked.clone(), SESSION);
        loop {
            match run.next().await {
                Report::Copy { copy, .. } => {
                    assert_eq!(copy.event().id, corpus[0].id);
                    break;
                }
                Report::Fetched { .. } => panic!("the fetch ended before the stop"),
                _ => {}
            }
        }
        assert_eq!(history_reqs(&net), [asked]);
        let rest = run.stop(Stop::Removed).await;
        assert!(
            !rest.iter().any(|r| matches!(r, Report::Fetched { .. })),
            "{rest:?}"
        );
    }

    /// Property: each copy of a fetch that the fetch does not keep counts once in `Fetched::rejected`, under the key
    /// of its reason as a session row keys it: one message per reject reason of the chain, `too_large` by the kind of
    /// its event, and a body of a kind at `skip` as `skipped`, whose id is then `missed`, and whose copy goes to
    /// collect before the end (`Report::Skipped`, docs/spec/collect.md#skipped-id); the valid copies are
    /// the copies of the fetch. Hostile: the relay plays `Malformed`, which answers the request first with one message per
    /// reject reason made from the newest asked event, then a valid copy of it with an extra key, then the stored
    /// events. Restricted: the kind policy skips the kind of one asked event. Source of truth: the mode text of
    /// `Hostile::Malformed`, the reasons of docs/spec/collect.md#verification and the corpus, written here.
    #[tokio::test(start_paused = true)]
    async fn rejects_reported() {
        let mut corpus = fixtures::synthetic(3);
        let base = corpus
            .iter()
            .min_by_key(|e| (std::cmp::Reverse(e.created_at), e.id))
            .unwrap()
            .clone();
        // Older than the others, so never the base of the hostile messages, and of a kind that no synthetic event has.
        let skipped = fixtures::signed(
            &fixtures::keys()[0],
            fixtures::SYNTHETIC_BASE - 10,
            Kind(4_242),
            Vec::new(),
            "skipped".into(),
        );
        corpus.push(skipped.clone());
        let net = replay(config(corpus.clone(), 0, vec![Hostile::Malformed])).await;
        let policy =
            KindPolicy::new(&[(Selector::Kind(Kind(4_242)), Level::Skip)], Level::Full).unwrap();
        let mut run = spawn_admitting(net.addr(0), policy, Arc::new(|_| None));
        // The relay answers the first `REQ` of the live socket with its messages too: that request ends before the
        // live session opens.
        while !matches!(run.next().await, Report::SessionOpen(o) if o.method == Method::Live) {}
        run.actor.fetch(ids(&corpus), SESSION);
        let (copies, got) = fetched(&mut run).await;
        // The copy with the extra key first, then each stored event of a kept kind.
        assert_eq!(copies.first(), Some(&base.id));
        let kept: HashSet<EventId> = copies.iter().copied().collect();
        assert_eq!(kept, ids(&corpus[..3]).into_iter().collect());
        let rejected = [
            "bad_json".to_owned(),
            "duplicate_key".into(),
            "missing_field".into(),
            "bad_field".into(),
            format!("too_large:{}", base.kind.0),
            "bad_id".into(),
            "bad_sig".into(),
            "skipped".into(),
        ];
        assert_eq!(
            got,
            Fetched {
                skipped: vec![skipped.id],
                missed: vec![skipped.id],
                rejected: rejected.into_iter().map(|k| (k, 1)).collect(),
                ..Fetched::default()
            }
        );
    }

    /// Property: a bad body counts once in a fetch, over all its requests (docs/spec/collect.md#verification, "The 1%
    /// rule"): an answer that gives 495 or 491 of 500 ids and a bad signature for each of the others can be a cut, so
    /// those are asked and sent once more, and the relay stays inside the rule: no `violation`, the 5 or 9 ids `missed`,
    /// counted 5 or 9 times in `rejected`. Restricted: a relay with a `max_limit` of 200 (NIP-11) whose 3 newest events
    /// are bad sends them with each of 4 answers, and they count 3. Source of truth: the corpus and the bound of the
    /// rule (more than 1% and at least 10), written here; the number of ids in each request of the relay's log.
    #[tokio::test(start_paused = true)]
    async fn bad_body_counts_once() {
        let cases = [
            (500, 495..500, vec![500, 5]),
            (500, 491..500, vec![500, 9]),
            (200, 0..3, vec![500, 303, 106, 3]),
        ];
        for (max, bad, asked) in cases {
            let mut corpus = fixtures::synthetic(500);
            corpus.sort_by_key(|e| (std::cmp::Reverse(e.created_at), e.id));
            for e in &mut corpus[bad.clone()] {
                e.sig[0] ^= 1;
            }
            let net = replay(config(corpus.clone(), 1, Vec::new())).await;
            let tap = Tap::play(net.addr(0), Play::stated(max, max)).await;
            let mut run = spawn_at(Some(tap.addr), None);
            assert_eq!(run.open().await.method, Method::Live);
            run.actor.fetch(ids(&corpus), SESSION);
            let (copies, got) = fetched(&mut run).await;
            assert_eq!(copies.len(), 500 - bad.len(), "{bad:?}");
            assert_eq!(
                got,
                Fetched {
                    missed: ids(&corpus[bad.clone()]),
                    rejected: BTreeMap::from([(
                        "bad_sig".into(),
                        u32::try_from(bad.len()).unwrap()
                    )]),
                    ..Fetched::default()
                },
                "{bad:?}"
            );
            let sizes: Vec<usize> = history_reqs(&net).iter().map(Vec::len).collect();
            assert_eq!(sizes, asked, "{bad:?}");
        }
    }

    /// Hostile: only the first copy of a bad body in a repeat is the one that the fetch asked for again; every other
    /// copy counts, so a relay that sends one bad body over and over is still past the rule at its tenth. The relay
    /// gives one of 2 ids and `first` bad copies of the other, then answers the request of the id left with `second` bad
    /// copies: both sides of the bound, in the first answer and in the repeat. Source of truth: the bound of the rule
    /// (more than 1% and at least 10) and the count of each case, written here.
    #[tokio::test(start_paused = true)]
    async fn repeated_bad_body_is_violation() {
        let corpus = fixtures::synthetic(2);
        let mut bad = corpus[1].clone();
        bad.sig[0] ^= 1;
        let good = String::from_utf8(corpus[0].to_json()).unwrap();
        let bad = String::from_utf8(bad.to_json()).unwrap();
        // The bad copies of each answer, those that count, and whether they are a violation.
        let cases = [
            (1, 9, 9, false),
            (1, 10, 10, true),
            (9, 1, 9, false),
            (10, 0, 10, true),
        ];
        for (first, second, counted, violation) in cases {
            let net = replay(config(Vec::new(), 1, Vec::new())).await;
            let (good, bad, nth) = (good.clone(), bad.clone(), AtomicUsize::new(0));
            let play = Play {
                up: Box::new(move |text| {
                    if !text.contains(r#""ids":"#) {
                        return Up::Pass(text.to_owned());
                    }
                    let sub = text.split('"').nth(3).unwrap();
                    let event = |body: &str| format!(r#"["EVENT","{sub}",{body}]"#);
                    let mut answer = Vec::new();
                    let copies = if nth.fetch_add(1, Ordering::SeqCst) == 0 {
                        answer.push(event(&good));
                        first
                    } else {
                        second
                    };
                    answer.extend((0..copies).map(|_| event(&bad)));
                    answer.push(format!(r#"["EOSE","{sub}"]"#));
                    Up::Later(answer.into_iter().map(|t| (Duration::ZERO, t)).collect())
                }),
                ..Play::pass()
            };
            let tap = Tap::play(net.addr(0), play).await;
            let mut run = spawn_at(Some(tap.addr), None);
            assert_eq!(run.open().await.method, Method::Live);
            run.actor.fetch(ids(&corpus), SESSION);
            let (copies, got) = fetched(&mut run).await;
            assert_eq!(copies, [corpus[0].id]);
            assert_eq!(
                got,
                Fetched {
                    missed: vec![corpus[1].id],
                    rejected: BTreeMap::from([("bad_sig".into(), counted)]),
                    violation,
                    ..Fetched::default()
                },
                "{first} bad copies, then {second}"
            );
        }
    }

    /// Hostile: a relay gives one of 13 ids and the others too large, and answers the request of the 12 ids left with a bad
    /// signature for each. The repeat is the first copy that says so, so it counts, and the tenth is past the rule. Source
    /// of truth: the bound of the rule (more than 1% and at least 10), and the bodies written here.
    #[tokio::test(start_paused = true)]
    async fn another_reject_frees_no_forged_body() {
        let corpus = fixtures::synthetic(13);
        let body = |e: &Event| String::from_utf8(e.to_json()).unwrap();
        let (mut large, mut forged) = (corpus.clone(), corpus.clone());
        let max = usize::try_from(limits().max_event_size).unwrap();
        for (l, f) in large.iter_mut().zip(&mut forged).skip(1) {
            l.content = "a".repeat(max);
            f.sig[0] ^= 1;
        }
        let large: Vec<String> = large.iter().map(body).collect();
        let forged: Vec<String> = forged[1..].iter().map(body).collect();
        let net = replay(config(Vec::new(), 1, Vec::new())).await;
        let nth = AtomicUsize::new(0);
        let play = Play {
            up: Box::new(move |text| {
                if !text.contains(r#""ids":"#) {
                    return Up::Pass(text.to_owned());
                }
                let sub = text.split('"').nth(3).unwrap();
                let first = nth.fetch_add(1, Ordering::SeqCst) == 0;
                let events = if first { &large } else { &forged };
                let events = events.iter().map(|e| format!(r#"["EVENT","{sub}",{e}]"#));
                let answer = events.chain([format!(r#"["EOSE","{sub}"]"#)]);
                Up::Later(answer.map(|t| (Duration::ZERO, t)).collect())
            }),
            ..Play::pass()
        };
        let tap = Tap::play(net.addr(0), play).await;
        let mut run = spawn_at(Some(tap.addr), None);
        assert_eq!(run.open().await.method, Method::Live);
        run.actor.fetch(ids(&corpus), SESSION);
        let (copies, got) = fetched(&mut run).await;
        assert_eq!(copies, [corpus[0].id]);
        assert_eq!(got.rejected.get("bad_sig"), Some(&10), "{:?}", got.rejected);
        assert!(got.violation);
    }

    /// Property: the 1% rule counts over the copies of one fetch, but the first copy of a bad body in each repeat
    /// (docs/spec/collect.md#verification): 10 bad signatures in 1,000 copies are 1%, not more, and the fetch ends
    /// with no `violation`; 10 in 999 are more than 1%, and it reports `violation`. In the first case the relay sends
    /// 1,010 copies, 20 of them bad: the repeat for the 10 bad ids counts none. Each counts its 10 bad copies in
    /// `rejected` and names their ids `missed`, as no admitted copy answered them. The fetch asks the ids newest first,
    /// so its second filter gets the oldest, and the bad ones, the oldest 10, are the last copies of the fetch: the rule
    /// holds at no copy before them. Source of truth: the order of the replay server's answer (newest first, then the
    /// lowest id; NIP-01) and the bound of the rule, written here.
    #[tokio::test(start_paused = true)]
    async fn one_percent_rule() {
        for (n, violation) in [(1_000, false), (999, true)] {
            let mut corpus = fixtures::synthetic(n);
            corpus.sort_by_key(|e| (std::cmp::Reverse(e.created_at), e.id));
            let bad: Vec<EventId> = corpus[n - 10..]
                .iter_mut()
                .map(|e| {
                    e.sig[0] ^= 1;
                    e.id
                })
                .collect();
            let net = replay(config(corpus.clone(), 1, Vec::new())).await;
            let mut run = spawn(Some((&net, 0)), None);
            assert_eq!(run.open().await.method, Method::Live);
            run.actor.fetch(ids(&corpus), SESSION);
            let (copies, got) = fetched(&mut run).await;
            assert_eq!(copies, ids(&corpus[..n - 10]), "{n} copies");
            assert_eq!(
                got,
                Fetched {
                    missed: bad,
                    rejected: BTreeMap::from([("bad_sig".into(), 10)]),
                    violation,
                    ..Fetched::default()
                },
                "{n} copies"
            );
            // The rule ends the second case in its second request; in the first, the bad ids are asked once more.
            assert_eq!(history_reqs(&net).len(), if violation { 2 } else { 3 });
        }
    }
}
