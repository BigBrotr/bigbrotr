//! Property: the window that a closed walk writes is exactly the stretch it read and checked (docs/spec/collect.md#sessions,
//! "Partial coverage, one rule"), and a failed spot check covers nothing.
//! Source of truth: the driver's own log of the events returned and of the spot checks that passed, against the
//! generated content of `FakeRelay`.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use bigbrotr_core::{EventId, Kind};
use bigbrotr_net::walk::{CheckResult, Status, Walk, Window};
use common::{CASES, Ev, FakeRelay, Stop, asked, drive, kinds, page, relay_content, rng, window};
use rand::RngExt;

const STOPS: [Stop; 7] = [
    Stop::Silence,
    Stop::Budget,
    Stop::Closed("rate-limited"),
    Stop::Closed("auth-required"),
    Stop::Closed("restricted"),
    Stop::Closed("error"),
    Stop::Closed(""),
];

#[test]
fn written_window_is_read_window() {
    for seed in 0..CASES {
        let mut r = rng(seed);
        let events = relay_content(&mut r);
        let (page, w, kinds) = (page(&mut r), window(&mut r), kinds(&mut r));
        let kinds = kinds.as_deref();
        let cut = if r.random() {
            page
        } else {
            common::page(&mut r).min(page)
        };
        // Events left out of every page and served by id fail the spot check of their stretch.
        let hidden: Vec<EventId> = events
            .iter()
            .filter(|_| r.random_ratio(1, 400))
            .map(|e| e.id)
            .collect();
        let relay = FakeRelay::new(&events, cut).hide(hidden);
        let stop = r.random::<bool>().then(|| {
            (
                r.random_range(0..300),
                STOPS[r.random_range(0..STOPS.len())],
            )
        });
        let run = drive(
            Walk::new(w, kinds.map(<[Kind]>::to_vec), page),
            &relay,
            kinds,
            &events,
            stop,
        );
        let out = &run.outcome;
        let failed = run.checks.iter().any(|c| c.1 == CheckResult::Served);
        assert_eq!(
            failed,
            out.status == Status::Inconsistent,
            "seed {seed}: {out:?}"
        );
        assert_eq!(out.window.to, w.to, "seed {seed}");

        if matches!(
            out.status,
            Status::Inconsistent | Status::Violation | Status::RefusedAuth
        ) {
            assert_eq!(
                out.window.from, w.to,
                "seed {seed}: {:?} covers nothing",
                out.status
            );
            assert!(out.saturated.is_empty(), "seed {seed}");
            continue;
        }
        // The passed checks tile [from, to) down from the top; the written window is their union.
        let mut top = w.to;
        for (stretch, _) in &run.checks {
            assert_eq!(stretch.to, top, "seed {seed}: checks in sequence");
            assert!(stretch.from < stretch.to, "seed {seed}: an empty check");
            top = stretch.from;
        }
        assert_eq!(out.window.from, top, "seed {seed}: {out:?}");
        if matches!(out.status, Status::Ok | Status::Saturated) {
            assert_eq!(out.window.from, w.from.min(w.to), "seed {seed}");
        }
        let gaps: Vec<u64> = out.saturated.iter().map(|g| g.second).collect();
        assert!(
            gaps.iter()
                .all(|s| (out.window.from..out.window.to).contains(s)),
            "seed {seed}: a gap outside the window"
        );
        for e in events
            .iter()
            .filter(|e| asked(e, out.window, kinds) && !gaps.contains(&e.created_at))
        {
            assert!(
                run.ids.contains(&e.id),
                "seed {seed}: {e:?} is in the written window and was not read"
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
