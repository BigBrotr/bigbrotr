//! Properties of the paged REQ walk (docs/spec/collect.md#req-walk, docs/spec/code.md#unit): over a window a walk
//! returns every event of the relay or names its second in a `saturated` gap, and it never loops.
//! Source of truth: generated relay content served by `FakeRelay` with the NIP-01 rules.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::BTreeSet;

use bigbrotr_core::{EventId, Kind};
use bigbrotr_net::walk::{CHECK_EVERY, CheckResult, Filter, Gap, Status, Step, Walk, Window};
use common::{CASES, Ev, FakeRelay, Stop, asked, drive, kinds, page, relay_content, rng, window};

/// An id whose order among the events of one second is `n`.
fn nth(n: u64) -> EventId {
    let mut id = [0u8; 32];
    id[..8].copy_from_slice(&n.to_be_bytes());
    EventId(id)
}

fn ev(n: u64, created_at: u64, kind: u16) -> Ev {
    Ev {
        id: nth(n),
        created_at,
        kind: Kind(kind),
    }
}

fn request(walk: &Walk) -> Filter {
    match walk.next() {
        Step::Request(f) => f,
        other => panic!("not a request: {other:?}"),
    }
}

fn page_of(events: &[Ev]) -> Vec<(EventId, u64, Kind)> {
    events
        .iter()
        .map(|e| (e.id, e.created_at, e.kind))
        .collect()
}

#[test]
fn boundary_second_not_lost() {
    for seed in 0..CASES {
        let mut r = rng(seed);
        let events = relay_content(&mut r);
        let (page, w, kinds) = (page(&mut r), window(&mut r), kinds(&mut r));
        let kinds = kinds.as_deref();
        let relay = FakeRelay::new(&events, page);
        let run = drive(
            Walk::new(w, kinds.map(<[Kind]>::to_vec), page),
            &relay,
            kinds,
            &events,
            None,
        );
        let gaps: Vec<u64> = run.outcome.saturated.iter().map(|g| g.second).collect();
        for e in events.iter().filter(|e| asked(e, w, kinds)) {
            assert!(
                run.ids.contains(&e.id) || gaps.contains(&e.created_at),
                "seed {seed}: lost {e:?}"
            );
        }
        for s in &gaps {
            let n = events
                .iter()
                .filter(|e| e.created_at == *s && asked(e, w, kinds))
                .count();
            assert!(
                n >= page,
                "seed {seed}: the gap {s} holds {n} events, under the page {page}"
            );
        }
        // Every known id that the walk did not return is in a gap, so every check passes and the walk covers all.
        let status = if gaps.is_empty() {
            Status::Ok
        } else {
            Status::Saturated
        };
        assert_eq!(
            (run.outcome.status, run.outcome.window),
            (status, w),
            "seed {seed}"
        );
    }
}

#[test]
fn no_infinite_loop() {
    for seed in 0..CASES {
        let mut r = rng(seed);
        let events = relay_content(&mut r);
        let (page, w, kinds) = (page(&mut r), window(&mut r), kinds(&mut r));
        // A relay that cuts below the page it is asked for.
        let cut = common::page(&mut r).min(page);
        let relay = FakeRelay::new(&events, cut);
        // drive panics past MAX_REQUESTS.
        let run = drive(
            Walk::new(w, kinds.clone(), page),
            &relay,
            kinds.as_deref(),
            &events,
            None,
        );
        assert!(
            matches!(
                run.outcome.status,
                Status::Ok | Status::Saturated | Status::Inconsistent
            ),
            "seed {seed}: {:?}",
            run.outcome
        );
    }
}

#[test]
fn saturated_second() {
    // 600 events in second 1,000, 550 of them of kind 1; a page of 500.
    let s = 1_000;
    let mut events: Vec<Ev> = (0..600)
        .map(|n| ev(n, s, if n % 12 == 0 { 7 } else { 1 }))
        .collect();
    events.extend((0..5).map(|n| ev(1_000 + n, 1_500 + n, 1)));
    events.extend((0..10).map(|n| ev(2_000 + n, 500 + n, 3)));
    let relay = FakeRelay::new(&events, 500);
    let w = Window { from: 0, to: 2_000 };
    let run = drive(Walk::new(w, None, 500), &relay, None, &events, None);

    let first = run
        .requests
        .iter()
        .position(|f| f.since == s && f.until == s)
        .unwrap();
    let full = relay.answer(&run.requests[first - 1]);
    assert_eq!(full.len(), 500);
    assert!(
        full.iter().all(|e| e.1 == s),
        "the page before the split is full inside one second"
    );
    let present: Vec<Kind> = full
        .iter()
        .map(|e| e.2)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let split: Vec<&Filter> = run.requests[first..]
        .iter()
        .take_while(|f| f.since == s && f.until == s)
        .collect();
    assert_eq!(
        split.iter().map(|f| f.kinds.clone()).collect::<Vec<_>>(),
        present.iter().map(|k| Some(vec![*k])).collect::<Vec<_>>()
    );
    assert_eq!(
        run.requests[first + split.len()].until,
        s - 1,
        "the walk goes on below the second"
    );
    assert_eq!(run.outcome.status, Status::Saturated);
    assert_eq!(
        run.outcome.saturated,
        vec![Gap {
            second: s,
            kinds: vec![Kind(1)]
        }]
    );
    assert_eq!(run.outcome.window, w);
    assert!(
        events
            .iter()
            .filter(|e| e.created_at != s || e.kind == Kind(7))
            .all(|e| run.ids.contains(&e.id))
    );

    // With a kinds list the kinds that were on no page are asked together; when no request fills a page, the second
    // is complete and no gap stays. Kind 9 has the last ids of the second, so the full page holds kinds 1 and 7 only.
    let mut events: Vec<Ev> = (0..300).map(|n| ev(n, s, 1)).collect();
    events.extend((300..550).map(|n| ev(n, s, 7)));
    events.extend((550..590).map(|n| ev(n, s, 9)));
    let relay = FakeRelay::new(&events, 500);
    let kinds = [Kind(1), Kind(7), Kind(9)];
    let run = drive(
        Walk::new(w, Some(kinds.to_vec()), 500),
        &relay,
        Some(&kinds),
        &events,
        None,
    );
    let split: Vec<Option<Vec<Kind>>> = run
        .requests
        .iter()
        .filter(|f| f.since == s)
        .map(|f| f.kinds.clone())
        .collect();
    assert_eq!(
        split,
        vec![
            Some(vec![Kind(1)]),
            Some(vec![Kind(7)]),
            Some(vec![Kind(9)])
        ]
    );
    assert_eq!(
        (run.outcome.status, run.outcome.saturated.len()),
        (Status::Ok, 0)
    );
    assert_eq!(run.ids.len(), 590);

    // The same second in a walk over every kind: kind 9 cannot be asked apart, so the second stays a gap.
    let run = drive(Walk::new(w, None, 500), &relay, None, &events, None);
    assert_eq!(run.outcome.status, Status::Saturated);
    assert_eq!(
        run.outcome.saturated,
        vec![Gap {
            second: s,
            kinds: vec![]
        }]
    );
}

#[test]
fn short_page_is_not_end() {
    // One event a second; the relay cuts at 300, the walk asks 500.
    let events: Vec<Ev> = (0..2_000).map(|n| ev(n, n, 1)).collect();
    let w = Window { from: 0, to: 2_000 };
    let run = drive(
        Walk::new(w, None, 500),
        &FakeRelay::new(&events, 300),
        None,
        &events,
        None,
    );
    assert_eq!(run.requests[0].limit, 500);
    assert_eq!(
        run.requests[1].until, 1_700,
        "the short first page goes on from its oldest second"
    );
    assert!(
        run.requests[2..].iter().all(|f| f.limit == 300),
        "the page after the cut is the measured one"
    );
    assert_eq!(run.outcome.page, Some(300));
    assert_eq!((run.outcome.status, run.outcome.window), (Status::Ok, w));
    assert_eq!(run.ids.len(), 2_000);

    // A short page that reaches the bottom of the relay's content shows no cut.
    let run = drive(
        Walk::new(w, None, 500),
        &FakeRelay::new(&events[..10], 300),
        None,
        &events,
        None,
    );
    assert_eq!((run.outcome.status, run.outcome.page), (Status::Ok, None));

    // A relay that cuts at 300 and a top second of 400 events (350 of kind 1, 50 of kind 2, last in id order): its
    // first page is 300 events of that second, and the second page, all seen, looks like a complete second. The next
    // page has new ids: the cut shows that the second was a full page, so it is asked as a saturated second and the
    // walk asks again below it.
    let mut events: Vec<Ev> = (0..400)
        .map(|n| ev(n, 1_999, if n < 350 { 1 } else { 2 }))
        .collect();
    events.extend((0..1_000).map(|n| ev(1_000 + n, 1_998 - n, 1)));
    let relay = FakeRelay::new(&events, 300);
    let kinds = [Kind(1), Kind(2)];
    let run = drive(
        Walk::new(w, Some(kinds.to_vec()), 500),
        &relay,
        Some(&kinds),
        &events,
        None,
    );
    let asked: Vec<(u64, u64, Option<Vec<Kind>>)> = run
        .requests
        .iter()
        .take(6)
        .map(|f| (f.since, f.until, f.kinds.clone()))
        .collect();
    let all = Some(kinds.to_vec());
    assert_eq!(
        asked,
        vec![
            (0, 1_999, all.clone()),
            (0, 1_999, all.clone()),
            (0, 1_998, all.clone()),
            (1_999, 1_999, Some(vec![Kind(1)])),
            (1_999, 1_999, Some(vec![Kind(2)])),
            (0, 1_998, all),
        ]
    );
    assert_eq!(run.outcome.status, Status::Saturated);
    assert_eq!(
        run.outcome.saturated,
        vec![Gap {
            second: 1_999,
            kinds: vec![Kind(1)]
        }]
    );
    assert_eq!(run.outcome.page, Some(300));
    assert!(
        events
            .iter()
            .filter(|e| e.created_at < 1_999 || e.kind == Kind(2))
            .all(|e| run.ids.contains(&e.id))
    );

    // The same with 300 events in that second, 250 of kind 1: asked kind by kind, no kind fills a page, so the second is complete.
    let relay = FakeRelay::new(&events[100..], 300);
    let run = drive(
        Walk::new(w, Some(kinds.to_vec()), 500),
        &relay,
        Some(&kinds),
        &events[100..],
        None,
    );
    assert_eq!(
        (run.outcome.status, run.outcome.page),
        (Status::Ok, Some(300))
    );
    assert_eq!(run.ids.len(), 1_300);
}

#[test]
fn out_of_filter_counted() {
    let w = Window { from: 100, to: 300 };
    let mut walk = Walk::new(w, Some(vec![Kind(1)]), 500);
    assert_eq!(
        request(&walk),
        Filter {
            since: 100,
            until: 299,
            kinds: Some(vec![Kind(1)]),
            limit: 500
        }
    );
    let mut events: Vec<Ev> = (0..200).map(|n| ev(n, 299 - n / 2, 1)).collect();
    let below = ev(900, 50, 1); // below since: it must not move the boundary
    let other = ev(901, 200, 2); // a kind not asked
    events.extend([below, other]);
    let keep = walk.on_page(&page_of(&events), true);
    assert_eq!(keep.iter().filter(|k| !**k).count(), 2);
    assert!(!keep[200] && !keep[201]);
    assert_eq!(
        request(&walk).until,
        200,
        "the boundary is the oldest event inside the filter"
    );
    walk.on_page(&[], true);
    walk.on_check(CheckResult::Passed);
    let Step::Done(out) = walk.next() else {
        panic!()
    };
    assert_eq!(
        (out.status, out.out_of_filter, out.window),
        (Status::Ok, 2, w)
    );

    // 1% of a page is counted; above 1% the session is a violation and covers nothing.
    for (out_count, status) in [(1, Status::Ok), (2, Status::Violation)] {
        let mut walk = Walk::new(w, None, 500);
        let mut events: Vec<Ev> = (0..100 - out_count).map(|n| ev(n, 250, 1)).collect();
        events.extend((0..out_count).map(|n| ev(900 + n, 400, 1)));
        walk.on_page(&page_of(&events), true);
        if status == Status::Ok {
            assert!(matches!(walk.next(), Step::Request(_)));
            continue;
        }
        let Step::Done(out) = walk.next() else {
            panic!()
        };
        assert_eq!(
            (out.status, out.out_of_filter, out.window),
            (status, 2, Window { from: 300, to: 300 })
        );
    }

    // A relay's limit counts every event it sends, a stray one too, so a page fills with the events sent. A relay holds
    // 600 events of kind 1 at second 1000 and answers each request that covers that second with `limit - 1` of them
    // and 1 event of kind 2 (under 1%). The walk cannot tell this relay from one that holds 499: only the gap is safe
    // for both, and the walk must not end `ok` with 101 events taken as absent.
    let w = Window { from: 0, to: 2_000 };
    let mut walk = Walk::new(w, Some(vec![Kind(1)]), 500);
    let mut pages = 0;
    let out = loop {
        match walk.next() {
            Step::Request(f) => {
                pages += 1;
                assert!(pages < 20, "the walk loops");
                let mut events = Vec::new();
                if f.since <= 1_000 && 1_000 <= f.until {
                    let sent = u64::try_from(f.limit).unwrap() - 1;
                    events.extend((0..sent).map(|n| ev(n, 1_000, 1)));
                    events.push(ev(600, 1_000, 2));
                }
                walk.on_page(&page_of(&events), true);
            }
            Step::Check { .. } => walk.on_check(CheckResult::Passed),
            Step::Done(out) => break out,
        }
    };
    assert_eq!(
        (out.status, out.saturated, out.window),
        (
            Status::Saturated,
            vec![Gap {
                second: 1_000,
                kinds: vec![Kind(1)]
            }],
            w
        )
    );

    // The measured page counts the events sent too: a relay that cuts at 300 sends 299 events inside the filter and
    // 1 outside, and the page that shows the cut measures 300.
    let mut walk = Walk::new(w, Some(vec![Kind(1)]), 500);
    let mut events: Vec<Ev> = (0..299).map(|n| ev(n, 1_999 - n, 1)).collect();
    events.push(ev(299, 1_999, 2));
    walk.on_page(&page_of(&events), true);
    walk.on_page(&page_of(&[ev(300, 1_700, 1)]), true);
    assert_eq!(request(&walk).limit, 300);
}

#[test]
fn absence_spot_check() {
    let w = Window { from: 0, to: 100 };
    for (result, status, window) in [
        (CheckResult::Passed, Status::Ok, w),
        (
            CheckResult::Served,
            Status::Inconsistent,
            Window { from: 100, to: 100 },
        ),
    ] {
        let mut walk = Walk::new(w, None, 500);
        walk.on_page(&[], true);
        assert_eq!(
            walk.next(),
            Step::Check {
                stretch: w,
                saturated: vec![]
            },
            "an empty page is never the end alone"
        );
        walk.on_check(result);
        let Step::Done(out) = walk.next() else {
            panic!()
        };
        assert_eq!((out.status, out.window), (status, window));
    }

    // An until below since ends the walk the same way.
    let mut walk = Walk::new(Window { from: 10, to: 100 }, None, 500);
    let at_since = [(nth(1), 10, Kind(1))];
    walk.on_page(&at_since, true);
    assert_eq!(request(&walk).until, 10);
    walk.on_page(&at_since, true);
    assert!(matches!(walk.next(), Step::Check { .. }));

    // A relay that leaves an event out of its pages and serves it by id.
    let events: Vec<Ev> = (0..50).map(|n| ev(n, n, 1)).collect();
    let relay = FakeRelay::new(&events, 500).hide([events[20].id]);
    let run = drive(Walk::new(w, None, 500), &relay, None, &events, None);
    assert_eq!(run.checks, vec![(w, CheckResult::Served)]);
    assert_eq!(
        (run.outcome.status, run.outcome.window),
        (Status::Inconsistent, Window { from: 100, to: 100 })
    );
}

#[test]
fn refused_ends_at_point_reached() {
    // One event a second and a page of 5: each page moves 4 seconds, a checkpoint comes every 100 pages.
    let events: Vec<Ev> = (0..1_000).map(|n| ev(n, n, 1)).collect();
    let w = Window { from: 0, to: 1_000 };
    let relay = FakeRelay::new(&events, 5);
    let full = drive(Walk::new(w, None, 5), &relay, None, &events, None);
    let stretch = full.checks[0].0;
    assert_eq!(stretch.to, 1_000);
    assert!(stretch.from > 0 && stretch.from < 1_000);
    assert_eq!(
        full.requests
            .iter()
            .take_while(|f| f.until >= stretch.from)
            .count(),
        usize::try_from(CHECK_EVERY).unwrap()
    );

    let cases = [
        (Stop::Closed("rate-limited"), Status::Refused, true),
        (Stop::Silence, Status::Interrupted, true),
        (Stop::Closed("error"), Status::Interrupted, true),
        (Stop::Budget, Status::Budget, true),
        (Stop::Closed("auth-required"), Status::RefusedAuth, false),
        (Stop::Closed("restricted"), Status::RefusedAuth, false),
    ];
    for (stop, status, covers) in cases {
        // Before the first checkpoint nothing is checked; after it the checked stretch is written.
        for (at, from) in [(50, 1_000), (150, stretch.from)] {
            let run = drive(
                Walk::new(w, None, 5),
                &relay,
                None,
                &events,
                Some((at, stop)),
            );
            let from = if covers { from } else { 1_000 };
            assert_eq!(
                (run.outcome.status, run.outcome.window),
                (status, Window { from, to: 1_000 }),
                "{stop:?} at {at}"
            );
            assert!(
                events[usize::try_from(from).unwrap()..]
                    .iter()
                    .all(|e| run.ids.contains(&e.id))
            );
        }
    }
}
