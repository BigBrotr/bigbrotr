//! Property: the window that a closed walk writes is exactly the stretch it read and checked (docs/spec/collect.md#sessions,
//! "Partial coverage, one rule"), and a failed spot check covers nothing.
//! Source of truth: the driver's own log of the events returned and of the spot checks that passed, against the
//! generated content of `FakeRelay`.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use bigbrotr_core::{EventId, Kind};
use bigbrotr_net::walk::{CheckResult, Status, Walk, Window};
use common::{Ev, FakeRelay, Stop, asked, config, drive, kinds, page, relay_content, window};
use proptest::collection;
use proptest::option;
use proptest::prelude::*;
use proptest::sample::Index;

const STOPS: [Stop; 7] = [
    Stop::Silence,
    Stop::Budget,
    Stop::Closed("rate-limited"),
    Stop::Closed("auth-required"),
    Stop::Closed("restricted"),
    Stop::Closed("error"),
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
        prop_assert_eq!(out.window.to, w.to);

        if matches!(
            out.status,
            Status::Inconsistent | Status::Violation | Status::RefusedAuth
        ) {
            prop_assert_eq!(out.window.from, w.to, "{:?} covers nothing", out.status);
            prop_assert!(out.saturated.is_empty());
            return Ok(());
        }
        // The passed checks tile [from, to) down from the top; the written window is their union.
        let mut top = w.to;
        for (stretch, _) in &run.checks {
            prop_assert_eq!(stretch.to, top, "checks in sequence");
            prop_assert!(stretch.from < stretch.to, "an empty check");
            top = stretch.from;
        }
        prop_assert_eq!(out.window.from, top, "{:?}", out);
        if matches!(out.status, Status::Ok | Status::Saturated) {
            prop_assert_eq!(out.window.from, w.from.min(w.to));
        }
        let gaps: Vec<u64> = out.saturated.iter().map(|g| g.second).collect();
        prop_assert!(
            gaps.iter()
                .all(|s| (out.window.from..out.window.to).contains(s)),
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
    let w = Window { from: 0, to: 1_000 };
    let nothing = Window {
        from: 1_000,
        to: 1_000,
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
