//! Property: the window that a closed walk writes is exactly the stretch it read and checked (docs/spec/collect.md#sessions,
//! "Partial coverage, one rule"), and a failed spot check covers nothing. No written live window covers more than 10 s
//! unread in any 60 s, and none starts or ends inside a time in which the actor did not read (docs/spec/collect.md#live).
//! Source of truth: the driver's own log of the events returned and of the spot checks that passed, against the
//! generated content of `FakeRelay`; for live, the times at which the test held and freed the reads of an actor on
//! the paused clock.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::time::Duration;

use bigbrotr_core::session::Status;
use bigbrotr_core::{EventId, Kind, Method, Window};
use bigbrotr_net::actor::{self, Report, SessionEnd};
use bigbrotr_net::addr::Clock;
use bigbrotr_net::walk::{CheckResult, Walk};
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
