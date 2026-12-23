//! Property: the window that a closed walk writes is exactly the stretch it read and checked (docs/spec/collect.md#sessions,
//! "Partial coverage, one rule"), and a failed spot check covers nothing. No written live window covers more than 10 s
//! unread in any 60 s, and none starts or ends inside a time in which the actor did not read (docs/spec/collect.md#live).
//! Each text message that the relay sent for its sessions counts in `messages` and its payload in `bytes`, in exactly
//! one of them (docs/spec/data.md#session-bytes).
//! Source of truth: the driver's own log of the events returned and of the spot checks that passed, against the
//! generated content of `FakeRelay`; for live, the times at which the test held and freed the reads of an actor on
//! the paused clock; for the counts, the frames that a tap in front of the relay logged.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::policy::Selector;
use bigbrotr_core::session::Status;
use bigbrotr_core::{Class, Event, EventId, Kind, KindPolicy, Level, Method, SessionId, Window};
use bigbrotr_net::actor::{self, LiveSub, LocalSet, Report, Samples, SessionEnd};
use bigbrotr_net::addr::Clock;
use bigbrotr_net::walk::{CheckResult, Walk};
use bigbrotr_replay::fixtures::{self, SYNTHETIC_BASE};
use bigbrotr_replay::{Class as ReplayClass, Nip77};
use common::actor::{BASE_MS, Counter, POOL_BYTES, Run, limits, spawn_with, turn};
use common::raw::{Raw, frame, live_event};
use common::tap::{Play, Tap, Up};
use common::{Ev, FakeRelay, Stop, asked, config, drive, kinds, page, relay_content, window};
use proptest::collection;
use proptest::option;
use proptest::prelude::*;
use proptest::sample::Index;

const STOPS: [Stop; 9] = [
    Stop::Silence,
    Stop::NoCredit,
    Stop::Refused,
    Stop::Closed("rate-limited: slow down"),
    Stop::Closed("auth-required: sign in"),
    Stop::Closed("restricted:"),
    Stop::Closed("error: shutting down"),
    Stop::Closed("auth-required"),
    Stop::Closed(""),
];

proptest! {
    #![proptest_config(config("proptest-regressions/session.txt"))]

    #[test]
    fn written_window_is_read_window(
        events in relay_content(),
        (page, cut) in (page(), prop_oneof![Just(None), page().prop_map(Some)]),
        w in window(),
        kinds in kinds(),
        hidden in collection::vec(any::<Index>(), 0..8),
        stop in option::of((0..300usize, 0..STOPS.len())),
    ) {
        let kinds = kinds.as_deref();
        // A relay that cuts at the page asked, or below it.
        let cut = cut.map_or(page, |cut| cut.min(page));
        // Events left out of every page and served by id fail the spot check of their stretch.
        let hidden: Vec<EventId> = if events.is_empty() {
            Vec::new()
        } else {
            hidden.iter().map(|i| i.get(&events).id).collect()
        };
        let relay = FakeRelay::new(&events, cut).hide(hidden);
        let run = drive(
            Walk::new(w, kinds.map(<[Kind]>::to_vec), page),
            &relay,
            kinds,
            &events,
            stop.map(|(at, stop)| (at, STOPS[stop])),
        );
        let out = &run.outcome;
        let failed = run.checks.iter().any(|c| c.1 == CheckResult::Served);
        prop_assert_eq!(failed, out.status == Status::Inconsistent, "{:?}", out);
        prop_assert_eq!(out.window.t_to, w.t_to);

        if matches!(
            out.status,
            Status::Inconsistent | Status::Violation | Status::RefusedAuth
        ) {
            prop_assert_eq!(out.window.t_from, w.t_to, "{:?} covers nothing", out.status);
            prop_assert!(out.saturated.is_empty());
            return Ok(());
        }
        // The passed checks tile [from, to) down from the top; the written window is their union.
        let mut top = w.t_to;
        for (stretch, _) in &run.checks {
            prop_assert_eq!(stretch.t_to, top, "checks in sequence");
            prop_assert!(stretch.t_from < stretch.t_to, "an empty check");
            top = stretch.t_from;
        }
        prop_assert_eq!(out.window.t_from, top, "{:?}", out);
        if matches!(out.status, Status::Ok | Status::Saturated) {
            prop_assert_eq!(out.window.t_from, w.t_from.min(w.t_to));
        }
        let gaps: Vec<u64> = out.saturated.iter().map(|g| g.second).collect();
        prop_assert!(
            gaps.iter()
                .all(|s| (out.window.t_from..out.window.t_to).contains(s)),
            "a gap outside the window"
        );
        for e in events
            .iter()
            .filter(|e| asked(e, out.window, kinds) && !gaps.contains(&e.created_at))
        {
            prop_assert!(
                run.ids.contains(&e.id),
                "{:?} is in the written window and was not read", e
            );
        }
    }
}

/// Holds of the reads: `read` ms of reading, then `hold` ms held, in turn; short holds and holds near the limit.
fn holds() -> impl Strategy<Value = Vec<(u64, u64)>> {
    collection::vec(
        (
            0u64..80_000,
            prop_oneof![0u64..4_000, 4_000u64..12_000, 12_000u64..30_000],
        ),
        1..10,
    )
}

/// An actor on a relay that sends nothing but its answers, with its reads held as `holds` says. The held spans
/// `[from, to)` in Unix ms, as the test's own clock read them, and the final rows of the live sessions.
async fn held_actor(holds: &[(u64, u64)]) -> (Vec<(i64, i64)>, Vec<SessionEnd>) {
    let net = common::actor::replay(common::actor::config(Vec::new(), 1, Vec::new())).await;
    let mut run = common::actor::spawn(Some((&net, 0)), None);
    let mut reports = Vec::new();
    loop {
        match run.next().await {
            Report::SessionOpen(o) if o.method == Method::Live => break,
            r => reports.push(r),
        }
    }
    let mut spans = Vec::new();
    for &(read, hold) in holds {
        tokio::time::sleep(Duration::from_millis(read)).await;
        let from = run.clock.unix_ms();
        run.actor.hold_reads(true);
        tokio::time::sleep(Duration::from_millis(hold)).await;
        run.actor.hold_reads(false);
        spans.push((from, run.clock.unix_ms()));
        while let Ok(r) = run.reports.try_recv() {
            reports.push(r);
        }
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    reports.extend(run.stop(actor::Stop::Clean).await);
    let lives = reports
        .into_iter()
        .filter_map(|r| match r {
            Report::SessionEnd(e) if e.method == Method::Live => Some(e),
            _ => None,
        })
        .collect();
    (spans, lives)
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 24,
        ..config("proptest-regressions/session-pause.txt")
    })]

    /// No written live window holds more than 10 s of held reads in any 60 s, and none starts or ends inside a hold:
    /// a session that the pause limit or the no-thrash `CLOSE` ended ends where a hold began.
    #[test]
    fn pause_never_covered(holds in holds()) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap();
        let (spans, lives) = rt.block_on(held_actor(&holds));
        prop_assert!(!lives.is_empty());
        for e in &lives {
            let (s, t) = (e.started_ms, e.ended_ms);
            // The held time inside the session, in the 60 s before `w`: its largest is at the end of a hold.
            for w in spans.iter().map(|&(_, to)| to.min(t)).filter(|&w| w > s) {
                let held: i64 = spans
                    .iter()
                    .map(|&(from, to)| (to.min(t).min(w) - from.max(s).max(w - 60_000)).max(0))
                    .sum();
                prop_assert!(held <= 10_000, "{held} ms held in the 60 s before {w} of {e:?}; holds {spans:?}");
            }
            for &(from, to) in &spans {
                prop_assert!(!(from < s && s < to), "{e:?} starts inside the hold {from}..{to}");
                prop_assert!(!(from < t && t < to), "{e:?} ends inside the hold {from}..{to}");
            }
            if e.status == Status::Interrupted {
                prop_assert!(
                    t == s || spans.iter().any(|&(from, _)| from == t),
                    "{e:?} ends where no hold began; holds {spans:?}"
                );
            }
        }
    }
}

#[test]
fn nothing_covered_by_failed_check() {
    // One event a second and a page of 5: the checkpoint after 100 pages checks the top of the window.
    let events: Vec<Ev> = (0..1_000u64)
        .map(|n| {
            let mut id = [0u8; 32];
            id[..8].copy_from_slice(&n.to_be_bytes());
            Ev {
                id: EventId(id),
                created_at: n,
                kind: Kind(1),
            }
        })
        .collect();
    let w = Window {
        t_from: 0,
        t_to: 1_000,
    };
    let nothing = Window {
        t_from: 1_000,
        t_to: 1_000,
    };

    // A hidden event below the checkpoint: the checkpoint passes, the final check fails, and the whole session
    // covers nothing, also the stretch that passed.
    let relay = FakeRelay::new(&events, 5).hide([events[10].id]);
    let run = drive(Walk::new(w, None, 5), &relay, None, &events, None);
    let (last, passed) = run.checks.split_last().unwrap();
    assert_eq!(last.1, CheckResult::Served);
    assert!(!passed.is_empty() && passed.iter().all(|c| c.1 == CheckResult::Passed));
    assert_eq!(
        (run.outcome.status, run.outcome.window),
        (Status::Inconsistent, nothing)
    );

    // A hidden event above it: the checkpoint fails and the walk ends there.
    let relay = FakeRelay::new(&events, 5).hide([events[990].id]);
    let run = drive(Walk::new(w, None, 5), &relay, None, &events, None);
    assert_eq!(
        run.checks.iter().map(|c| c.1).collect::<Vec<_>>(),
        vec![CheckResult::Served]
    );
    assert_eq!(
        (run.outcome.status, run.outcome.window),
        (Status::Inconsistent, nothing)
    );
}

/// Every kind at `full` but the ephemeral ones, as the default configuration (docs/spec/collect.md#levels).
fn no_ephemeral() -> KindPolicy {
    let ephemeral = Selector::Range(Kind(20_000), Kind(29_999));
    KindPolicy::new(&[(ephemeral, Level::Skip)], Level::Full).unwrap()
}

/// A NIP-77 relay with `corpus` behind a tap; it answers each live `REQ` with its 3 newest events, as a relay that
/// ignores `limit:0`. Its actor has the gap from `gap_from_ms`.
async fn counted(
    corpus: &[Event],
    gap_from_ms: Option<i64>,
) -> (bigbrotr_replay::Handle, Tap, Run) {
    let mut config = common::actor::config(corpus.to_vec(), 1, Vec::new());
    config.classes = vec![ReplayClass::Nip77(Nip77::default())];
    let net = common::actor::replay(config).await;
    let play = Play {
        up: Box::new(|text| Up::Pass(text.replace(r#""limit":0"#, r#""limit":3"#))),
        ..Play::pass()
    };
    let tap = Tap::play(net.addr(0), play).await;
    let run = common::actor::spawn_every_session(tap.addr, gap_from_ms, no_ephemeral());
    (net, tap, run)
}

/// The reports up to the first that `last` names, that one the last.
async fn until(run: &mut Run, last: impl Fn(&Report) -> bool) -> Vec<Report> {
    let mut seen = Vec::new();
    loop {
        let r = run.next().await;
        let done = last(&r);
        seen.push(r);
        if done {
            return seen;
        }
    }
}

fn live_opens(r: &Report) -> bool {
    matches!(r, Report::SessionOpen(o) if o.method == Method::Live)
}

/// The reports up to the end of the `n`th recovery, with a live session open: the live socket has nothing to read.
async fn recovered(run: &mut Run, seen: &mut Vec<Report>, n: usize) {
    let live = |r: &Report| match r {
        Report::SessionOpen(o) if o.method == Method::Live => Some(true),
        Report::SessionEnd(e) if e.method == Method::Live => Some(false),
        _ => None,
    };
    let recovery = |r: &&Report| matches!(r, Report::SessionEnd(e) if e.method == Method::Req && e.window.t_to > 0);
    while seen.iter().filter(recovery).count() < n || seen.iter().rev().find_map(live) != Some(true)
    {
        seen.push(run.next().await);
    }
}

/// The messages and their bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Sum {
    messages: u64,
    bytes: u64,
}

impl Sum {
    fn add(&mut self, messages: u64, bytes: usize) {
        self.messages += messages;
        self.bytes += u64::try_from(bytes).unwrap();
    }
}

/// What the relay sent on its live socket and on its history socket.
fn sent(tap: &Tap) -> (Sum, Sum) {
    let (mut all, mut history) = (Sum::default(), Sum::default());
    for f in tap.log().iter().filter(|f| !f.out) {
        all.add(1, f.len);
    }
    for f in tap.history().iter().filter(|f| !f.out) {
        history.add(1, f.len);
    }
    let live = Sum {
        messages: all.messages - history.messages,
        bytes: all.bytes - history.bytes,
    };
    (live, history)
}

/// The sums of the final rows: the sessions of the live socket, and the NIP-77 ones. Each session is open once, ends
/// once, and `found` is its copies.
fn rows(reports: &[Report]) -> (Sum, Sum) {
    let mut copies: BTreeMap<SessionId, u64> = BTreeMap::new();
    let (mut opened, mut ended) = (Vec::new(), Vec::new());
    let (mut live, mut neg) = (Sum::default(), Sum::default());
    for r in reports {
        match r {
            Report::Copy { copy, .. } => *copies.entry(copy.session()).or_default() += 1,
            Report::SessionOpen(o) => opened.push(o.session),
            Report::SessionEnd(e) => {
                ended.push(e.session);
                let sum = if e.method == Method::Neg {
                    &mut neg
                } else {
                    &mut live
                };
                sum.messages += e.messages;
                sum.bytes += e.bytes;
            }
            _ => {}
        }
    }
    for r in reports {
        if let Report::SessionEnd(e) = r {
            assert_eq!(e.found, copies.remove(&e.session).unwrap_or(0), "{e:?}");
        }
    }
    assert!(copies.is_empty(), "copies of no row: {copies:?}");
    opened.sort_unstable();
    ended.sort_unstable();
    assert_eq!(opened, ended);
    (live, neg)
}

/// The rule of docs/spec/data.md#session-bytes over the sessions of one relay: early events, a recovery, a live session
/// with new copies, repeated ones, kinds at `skip`, a `NOTICE` and a message above the limit, a `CLOSED` of the refused
/// class, a `NOTICE` while no session runs, the subscription after the pause, and a NIP-77 session with its `COUNT` and
/// its samples on the history socket. The rows of each socket add up to what the relay sent on it.
#[tokio::test(start_paused = true)]
async fn each_byte_in_one_session() {
    let corpus = fixtures::synthetic(40);
    let gap = BASE_MS - 30_000;
    let (net, tap, mut run) = counted(&corpus, Some(gap)).await;
    let mut seen = Vec::new();
    recovered(&mut run, &mut seen, 1).await;

    let key = &fixtures::keys()[0];
    let new = |n: u64, kind: u16, bytes: usize| {
        fixtures::signed(
            key,
            SYNTHETIC_BASE + n,
            Kind(kind),
            Vec::new(),
            "x".repeat(bytes),
        )
    };
    for n in 0..5 {
        net.publish(0, new(n, 1, 300));
        net.publish(0, new(n, 1, 300));
        net.publish(0, new(n, 20_001, 3_000));
        net.notice(0, "be kind");
    }
    net.publish(0, new(9, 1, limits().message_max));
    seen.extend(until(&mut run, live_opens).await);
    net.publish(0, new(10, 1, 300));
    net.closed(0, "rate-limited: slow down");
    seen.extend(until(&mut run, |r| matches!(r, Report::Refused { .. })).await);
    net.notice(0, "still too fast");
    recovered(&mut run, &mut seen, 2).await;

    // The oldest 10 are not in the local set: the need ids, of which the samples ask 5.
    let ids = |e: &Event| (e.created_at, e.id);
    let w = Window {
        t_from: SYNTHETIC_BASE - 1_000,
        t_to: SYNTHETIC_BASE + 1_000,
    };
    let local = LocalSet::from(corpus[10..].iter().map(ids).collect::<Vec<_>>());
    run.actor
        .history(w, Class::Nip77, SessionId(101), Some(local));
    seen.extend(until(&mut run, |r| matches!(r, Report::Samples { .. })).await);
    let Some(Report::Samples { reply, .. }) = seen.pop() else {
        unreachable!("the last report");
    };
    let need = corpus[..5].iter().map(|e| e.id).collect();
    let samples = Samples {
        need,
        ..Samples::default()
    };
    reply.send(samples).unwrap();
    let neg_ends = |r: &Report| matches!(r, Report::SessionEnd(e) if e.method == Method::Neg);
    seen.extend(until(&mut run, neg_ends).await);
    seen.extend(run.stop(actor::Stop::Clean).await);

    let (live, history) = sent(&tap);
    let (live_rows, neg_rows) = rows(&seen);
    assert_eq!((live_rows, neg_rows), (live, history));
}

/// The reports up to the end of the first live session by a pause over the limit: the next one waits for its start.
async fn past_the_pause_limit(run: &mut Run) -> Vec<Report> {
    let mut seen = until(run, live_opens).await;
    run.actor.hold_reads(true);
    tokio::time::sleep(Duration::from_secs(11)).await;
    run.actor.hold_reads(false);
    let live_ends = |r: &Report| matches!(r, Report::SessionEnd(e) if e.method == Method::Live);
    seen.extend(until(run, live_ends).await);
    seen
}

/// The copies that arrive before a live session starts carry its id, and its row counts them with their messages: after
/// the pause limit, in the 60 s before the restart, and at the 24 h renewal, before the answer of the new `REQ`
/// (docs/spec/collect.md#live).
#[tokio::test(start_paused = true)]
async fn counts_before_the_start() {
    let corpus = fixtures::synthetic(3);
    let (net, tap, mut run) = counted(&corpus, None).await;
    let mut seen = past_the_pause_limit(&mut run).await;
    let key = &fixtures::keys()[0];
    for n in 0..4 {
        let kind = Kind(if n % 2 == 0 { 1 } else { 20_001 });
        let content = "x".repeat(300);
        net.publish(
            0,
            fixtures::signed(key, SYNTHETIC_BASE + n, kind, Vec::new(), content),
        );
        net.notice(0, "be kind");
    }
    // The restart, then the renewal, each with its recovery.
    recovered(&mut run, &mut seen, 1).await;
    recovered(&mut run, &mut seen, 2).await;
    seen.extend(run.stop(actor::Stop::Clean).await);
    let (live, history) = sent(&tap);
    assert_eq!(rows(&seen), (live, history));
    let skipped: u32 = seen
        .iter()
        .filter_map(|r| match r {
            Report::SessionEnd(e) => e.rejected.get("skipped"),
            _ => None,
        })
        .sum();
    let sent = tap
        .log()
        .iter()
        .filter(|f| !f.out && f.text.contains(r#""kind":20001"#))
        .count();
    assert_eq!(usize::try_from(skipped).unwrap(), sent);
    assert!(sent > 0);
}

/// How the live session that waits for its start ends.
#[derive(Clone, Copy, Debug)]
enum End {
    /// `CLOSED rate-limited:`.
    Closed,
    /// The relay closes the socket, and the actor connects again.
    Socket,
    /// Collect asks for the `CLOSE` of the subscription, as a disk guard does.
    Unsubscribed,
    /// 10 wrong signatures: the 1% rule.
    Violation,
    Stop(actor::Stop),
}

/// The live session that waits for its start ends in the 60 s before the restart, by each end that it can have: it gets
/// its row, with the copies that carry its id, and covers no time (docs/spec/collect.md#live, rule 2). A session in
/// which no message counted gets none.
#[tokio::test(start_paused = true)]
async fn ended_before_the_start() {
    for (end, status) in [
        (End::Closed, Status::Refused),
        (End::Socket, Status::Interrupted),
        (End::Unsubscribed, Status::Interrupted),
        (End::Violation, Status::Violation),
        (End::Stop(actor::Stop::Clean), Status::Ok),
        (End::Stop(actor::Stop::Removed), Status::Interrupted),
    ] {
        for copies in [0, 5] {
            ends_before_the_start(end, status, copies).await;
        }
    }
}

async fn ends_before_the_start(end: End, status: Status, copies: usize) {
    let case = format!("{end:?}, {copies} copies");
    let corpus = fixtures::synthetic(20);
    let (net, tap, mut run) = counted(&corpus, None).await;
    let mut seen = past_the_pause_limit(&mut run).await;
    let before = seen.len();
    for e in &corpus[..copies] {
        net.publish(0, e.clone());
        seen.extend(until(&mut run, |r| matches!(r, Report::Copy { .. })).await);
    }
    let waited = match seen.last() {
        Some(Report::Copy { copy, .. }) => Some(copy.session()),
        _ => None,
    };
    // The messages of the relay in the wait, the copies aside.
    let mut more = 0;
    match end {
        End::Closed => {
            net.closed(0, "rate-limited: slow down");
            more = 1;
            seen.extend(until(&mut run, |r| matches!(r, Report::Refused { .. })).await);
        }
        End::Socket => {
            net.kill(0).await;
            net.restart(0).await.unwrap();
            seen.extend(until(&mut run, live_opens).await);
            recovered(&mut run, &mut seen, 1).await;
        }
        End::Unsubscribed => {
            run.actor.live(LiveSub::Close);
            for _ in 0..1_000 {
                turn().await;
            }
        }
        End::Violation => {
            for e in &corpus[copies..copies + 10] {
                let mut e = e.clone();
                e.sig[0] ^= 1;
                net.publish(0, e);
            }
            more = 10;
            for _ in 0..1_000 {
                turn().await;
            }
        }
        End::Stop(_) => {}
    }
    let stop = match end {
        End::Stop(stop) => stop,
        _ => actor::Stop::Clean,
    };
    seen.extend(run.stop(stop).await);

    // The next live row; one that a live session of the next socket wrote has the start of that session.
    let row = seen[before..].iter().find_map(|r| match r {
        Report::SessionEnd(e) if e.method == Method::Live => Some(e),
        _ => None,
    });
    let row = row.filter(|e| !e.filter.contains(r#""start""#));
    let messages = copies + more;
    if messages == 0 {
        assert!(row.is_none(), "{case}: {row:?}");
    } else {
        let row = row.unwrap_or_else(|| panic!("{case}: no row"));
        assert_eq!(row.status, status, "{case}");
        assert_eq!(row.started_ms, row.ended_ms, "{case}");
        if copies > 0 {
            assert_eq!(Some(row.session), waited, "{case}");
        }
        let counts = (
            usize::try_from(row.found).unwrap(),
            usize::try_from(row.messages).unwrap(),
        );
        assert_eq!(counts, (copies, messages), "{case}");
    }
    assert_eq!(rows(&seen), sent(&tap), "{case}");
}

/// A live message that waits for its permit when the socket ends is dropped, and counts in the live session.
#[tokio::test(start_paused = true)]
async fn counts_a_message_without_a_permit() {
    let raw = Raw::bind().await;
    let pool = Pool::new(POOL_BYTES, POOL_BYTES, POOL_BYTES);
    let mut run = spawn_with(raw.addr, pool.clone(), Arc::new(Counter::default()));
    let mut conn = raw.accept().await;
    conn.subscribe().await;
    let open = run.open().await;
    let held = pool.try_take(PoolKind::Live, POOL_BYTES).unwrap();
    let event = live_event(&fixtures::synthetic(1)[0]);
    conn.send(&frame(true, 1, &event)).await;
    for _ in 0..1_000 {
        turn().await;
    }
    let rest = run.stop(actor::Stop::Clean).await;
    let [Report::SessionEnd(end)] = rest.as_slice() else {
        panic!("want one session end: {rest:?}");
    };
    let eose = r#"["EOSE","live"]"#.len();
    let bytes = u64::try_from(eose + event.len()).unwrap();
    assert_eq!((end.session, end.found), (open.session, 0));
    assert_eq!((end.messages, end.bytes), (2, bytes));
    drop(held);
}
