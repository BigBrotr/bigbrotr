//! The class probe (docs/spec/collect.md#class): `classify` against the step 5 table written by hand, and the probe
//! of the actor over real sockets against the replay server, on a paused clock. The sources of truth: the replay
//! corpus and its counters (requests, upgrades, NIP-11 GETs), the tap that logs the wire and plays each answer in
//! place of the relay (`common::tap`), and the step 5 table.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bigbrotr_core::refusal::{Pause, Refusal};
use bigbrotr_core::session::Status;
use bigbrotr_core::{Class, Event, EventId, Method, SessionId, Window};
use bigbrotr_net::actor::{Report, Stop};
use bigbrotr_net::addr::REQUESTS_PER_MINUTE;
use bigbrotr_net::probe::{Answers, Live, PAGE_START, Probe};
use bigbrotr_replay::fixtures::{self, SYNTHETIC_BASE};
use bigbrotr_replay::{Class as ReplayClass, Hostile, Refusal as Mode};
use common::actor::{BASE_MS, Run, config, replay, spawn, spawn_at};
use common::tap::{Frame, Play, Tap, Up};

/// A test that waits longer than this on the paused clock for the probe has lost its actor.
const LOST: Duration = Duration::from_secs(48 * 3_600);
const HOUR: u64 = 3_600;
/// The silence limit of a history request (`Limits::start`).
const SILENT: Duration = Duration::from_secs(30);

/// Unix seconds of the paused clock at the start of a test.
fn now_s() -> u64 {
    u64::try_from(BASE_MS / 1_000).unwrap()
}

/// Events two hours old at the start of a test: below `until` of step 3, outside the last hour of step 2.
fn old_events(n: usize) -> Vec<Event> {
    fixtures::synthetic_at(n, now_s() - 2 * HOUR)
}

/// The probe of `run`; `None` when it gave no result.
async fn probe(run: &Run, ids: Vec<EventId>) -> Option<Probe> {
    let result = run.actor.probe(ids);
    let Ok(got) = tokio::time::timeout(LOST, result).await else {
        panic!("the probe never ended");
    };
    got.ok()
}

/// Step 5 (docs/spec/collect.md#class): step 2 passes → `nip77`; else step 3 passes → `paged`; else `live`; step 4
/// serves an id → the flag. The frame limit is the largest frame of step 2 between 4,096 and 500,000 B; step 1 sets
/// `auth_required` only. Source of truth: that table, by hand, one row per case.
#[test]
fn classify() {
    let probe = |class, auth_required, page, frame_limit, broad_filters_refused| Probe {
        class,
        auth_required,
        page,
        frame_limit,
        broad_filters_refused,
    };
    let cases = [
        // Every step passes: nip77 with the measured frame; step 4 was not sent.
        (
            (Live::Eose, Some(125_184), true, None, 500),
            probe(Class::Nip77, false, 500, 125_184, false),
        ),
        // A small frame of an empty set, no frame, a frame above strfry's: held in the bounds.
        (
            (Live::Eose, Some(100), true, None, 500),
            probe(Class::Nip77, false, 500, 4_096, false),
        ),
        (
            (Live::Eose, Some(0), false, Some(false), 500),
            probe(Class::Nip77, false, 500, 4_096, false),
        ),
        (
            (Live::Eose, Some(600_000), true, None, 500),
            probe(Class::Nip77, false, 500, 500_000, false),
        ),
        // Step 2 fails, step 3 passes: paged. The page is the one known so far.
        (
            (Live::Eose, None, true, None, 300),
            probe(Class::Paged, false, 300, 4_096, false),
        ),
        // Steps 2 and 3 fail: live, with no step 4, with an id not served, with an id served.
        (
            (Live::Eose, None, false, None, 500),
            probe(Class::Live, false, 500, 4_096, false),
        ),
        (
            (Live::Eose, None, false, Some(false), 500),
            probe(Class::Live, false, 500, 4_096, false),
        ),
        (
            (Live::Eose, None, false, Some(true), 500),
            probe(Class::Live, false, 500, 4_096, true),
        ),
        // A flagged relay keeps NIP-77 when step 2 passed.
        (
            (Live::Eose, Some(8_000), false, Some(true), 500),
            probe(Class::Nip77, false, 500, 8_000, true),
        ),
        // Step 1 decides no class: a failed step 1 with NIP-77, and AUTH, which sets the flag of access only.
        (
            (Live::Failed, Some(8_000), false, Some(false), 500),
            probe(Class::Nip77, false, 500, 8_000, false),
        ),
        (
            (Live::AuthRequired, None, false, Some(false), 500),
            probe(Class::Live, true, 500, 4_096, false),
        ),
        (
            (Live::AuthRequired, None, true, None, 500),
            probe(Class::Paged, true, 500, 4_096, false),
        ),
    ];
    for ((live, nip77, history, ids_served, page), want) in cases {
        let answers = Answers {
            live,
            nip77,
            history,
            ids_served,
        };
        assert_eq!(
            bigbrotr_net::probe::classify(&answers, page),
            want,
            "{answers:?}"
        );
    }
}

/// A replay relay that returns its newest event for any `until` fails step 3 and is not class `paged`, while a relay
/// with the same events that obeys `until` is. Both answer `NEG-OPEN` with `NEG-ERR`. Source of truth: the replay
/// corpus: an event two hours old, and newer ones above `until`.
#[tokio::test(start_paused = true)]
async fn until_ignored_is_not_paged() {
    let mut corpus = old_events(5);
    corpus.extend(fixtures::synthetic(5));
    let mut cfg = config(corpus, 1, vec![Hostile::IgnoreUntil]);
    cfg.classes = vec![ReplayClass::Paged, ReplayClass::Paged];
    let net = replay(cfg).await;

    for (relay, class) in [(0, Class::Paged), (1, Class::Live)] {
        let mut run = spawn(Some((&net, relay)), None);
        assert_eq!(run.open().await.method, Method::Live);
        let got = probe(&run, Vec::new()).await.unwrap();
        assert_eq!(
            (got.class, got.broad_filters_refused),
            (class, false),
            "relay {relay}"
        );
        // Step 3 asked `until` = now − 1 h and `limit` 1.
        let asked = net.counters(relay).reqs;
        let step3 = asked
            .iter()
            .find(|r| r.sub != "live" && r.filters.iter().any(|f| f.until.is_some()))
            .unwrap();
        assert_eq!(step3.filters[0].until, Some(now_s() - HOUR));
        assert_eq!(step3.filters[0].limit, Some(1));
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

/// A replay relay behind a tap that cuts its pages at 300: the first walk asks 500 and measures the cut; the next
/// walk asks 300 from its first page; the probe after them names page 300. Source of truth: the `REQ`s on the wire.
#[tokio::test(start_paused = true)]
async fn page_from_short_page() {
    let corpus = fixtures::synthetic(2_000);
    let net = replay(config(corpus, 1, Vec::new())).await;
    let tap = Tap::spawn(net.addr(0), Some(300)).await;
    let mut run = spawn_at(Some(tap.addr), None);
    assert_eq!(run.open().await.method, Method::Live);

    for (n, from) in [(101, SYNTHETIC_BASE), (102, SYNTHETIC_BASE + 1_000)] {
        let w = Window {
            t_from: from,
            t_to: from + 1_000,
        };
        run.actor.history(w, Class::Paged, SessionId(n), None);
        let end = walk_to_end(&mut run, SessionId(n)).await;
        assert_eq!((end.status, end.window), (Status::Ok, w));
    }
    let got = probe(&run, Vec::new()).await.unwrap();
    assert_eq!(got.page, 300);

    // The walks are h1 and h2: the first page of each.
    let first_limit = |sub: &str| {
        let req = tap
            .history()
            .into_iter()
            .find(|f| f.out && f.head() == ("REQ", sub))
            .unwrap();
        req.text
            .split(r#""limit":"#)
            .nth(1)
            .unwrap()
            .split('}')
            .next()
            .unwrap()
            .to_owned()
    };
    assert_eq!(first_limit("h1"), PAGE_START.to_string());
    assert_eq!(first_limit("h2"), "300");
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
    /// A wrong answer in place of the relay: `CLOSED error:`, `NEG-ERR error:`, an empty `EOSE`.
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

/// Every order of answers: each of the four steps passes, fails, stays silent or refuses (256 cases). The probe sends
/// at most four requests, each with a slot of the host ceiling; step 4 only after a failed step 3; nothing after a
/// refusal, which gives no result and pauses the host; else the class of step 5. Source of truth: the tap log, the
/// table counters, and step 5 applied by hand to the case.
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
        let got = probe(&run, vec![known]).await;

        let mut want_steps = Vec::new();
        let mut refused = false;
        for step in 1..=4 {
            if step == 4 && case[2] == A::Pass {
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
        assert_eq!(got.class, class, "{case:?}");
        assert_eq!(
            got.broad_filters_refused,
            case[2] != A::Pass && case[3] == A::Pass,
            "{case:?}"
        );
        assert!(!got.auth_required);
        // The replay relay has nothing in the last hour: its frames are small, so the frame limit is the least.
        assert_eq!(got.frame_limit, 4_096);
    }
}

/// The steps wait for the host ceiling: with the 18 slots of the minute taken, the first step goes out only when the
/// minute has passed. Source of truth: the time the replay relay counted the request.
#[tokio::test(start_paused = true)]
async fn steps_wait_for_the_ceiling() {
    let net = replay(config(old_events(3), 1, Vec::new())).await;
    let mut run = spawn(Some((&net, 0)), None);
    assert_eq!(run.open().await.method, Method::Live);
    let full = tokio::time::Instant::now();
    for _ in 0..REQUESTS_PER_MINUTE {
        let _slot = run.table.request(&run.url).await.unwrap();
    }
    let got = probe(&run, Vec::new()).await.unwrap();
    assert_eq!(got.class, Class::Nip77);
    let times = net.counters(0).requests;
    assert_eq!(times.len(), 1 + 3, "the live REQ and three steps");
    assert!(times[1] >= full + Duration::from_secs(60), "{times:?}");
}

/// A relay flagged `broad filters refused` (replay `EmptyAnswer` with a known id: every broad filter gets an empty
/// answer, the id is served): four requests, class `nip77` kept since its NIP-77 set is empty but served, the live
/// session ends at the result, and no live `REQ` goes out after it, for an hour. A later probe of the same relay,
/// now normal, clears the flag and the live subscription comes back. Source of truth: the replay counters.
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
    tokio::task::yield_now().await;
    assert_eq!(lives(&net), before, "a live REQ after the flag");
    assert_eq!(net.counters(0).requests.len() - asked, 4);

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
/// `EVENT` above the message limit at step 1, a `NEG-MSG` that is no hex at step 2, an event at step 3 whose signature
/// is wrong, and at step 4 an id that was not asked. The class is `live`, with no flag. Source of truth: the tap's
/// answers.
#[tokio::test(start_paused = true)]
async fn bad_answers_fail_their_step() {
    let corpus = old_events(3);
    let mut forged = corpus[1].clone();
    forged.sig[0] ^= 1;
    let forged_text = String::from_utf8(forged.to_json()).unwrap();
    let other = String::from_utf8(corpus[2].to_json()).unwrap();
    let net = replay(config(corpus, 1, Vec::new())).await;
    let mut play = Play::pass();
    play.up = Box::new(move |text| {
        let sub = sub_of(text);
        match step_of(text) {
            Some(1) => Up::Answer(format!(
                r#"["EVENT","{sub}",{{"content":"{}"}}]"#,
                "x".repeat(600 << 10)
            )),
            Some(2) => Up::Answer(format!(r#"["NEG-MSG","{sub}","zz"]"#)),
            Some(3) => Up::Later(vec![
                (
                    Duration::ZERO,
                    format!(r#"["EVENT","{sub}",{forged_text}]"#),
                ),
                (Duration::ZERO, format!(r#"["EOSE","{sub}"]"#)),
            ]),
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
        (Class::Live, false, false)
    );
    assert_eq!(steps_sent(&tap), [1, 2, 3, 4]);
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

/// A relay that never answers: each step ends at its silence limit and fails; silence is never `EOSE`. Four requests
/// 30 s apart, class `live`, no flag. Source of truth: the tap log and the paused clock.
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
    assert_eq!(steps_sent(&tap), [1, 2, 3, 4]);
    assert!(tokio::time::Instant::now() - start >= SILENT * 4);
}

/// A tap that holds every `NEG-OPEN` unanswered and counts the probe steps it sees.
async fn hold_step_two(net: &bigbrotr_replay::Handle) -> (Tap, Arc<AtomicUsize>) {
    let seen = Arc::new(AtomicUsize::new(0));
    let count = seen.clone();
    let mut play = Play::pass();
    play.up = Box::new(move |text| match step_of(text) {
        Some(2) => {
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
        tokio::task::yield_now().await;
    }
    panic!("the tap saw {} steps", seen.load(Ordering::SeqCst));
}

/// `stop` while step 2 waits: no result, and no step after it. Source of truth: the tap log.
#[tokio::test(start_paused = true)]
async fn stop_during_the_probe() {
    let net = replay(config(old_events(3), 1, Vec::new())).await;
    let (tap, seen) = hold_step_two(&net).await;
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
    let (tap, seen) = hold_step_two(&net).await;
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
            Some(bigbrotr_net::actor::LocalSet(local.clone())),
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
