//! Properties of `Pauses`, against a count of the unread milliseconds made here from the stops and resumes the test
//! gives, one millisecond at a time.
//!
//! - `over_at` is the first millisecond at which the unread time of the last 60 s passes 10 s while reading stays
//!   stopped, and `passed` says so there and not one millisecond before.
//! - Past the cap of kept spans, the sum only grows: a session can end earlier, never cover more unread time.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::Duration;

use proptest::prelude::*;

use super::{PAUSE_LIMIT, PAUSE_WINDOW, Pauses, SPANS};

const MS: Duration = Duration::from_millis(1);

/// The unread milliseconds of the window that ends at `now` (ms), from the disjoint spans `[from, to)` given in ms:
/// the part of each span inside `[now - 60 s, now)`.
fn counted(spans: &[(u64, u64)], now: u64) -> u64 {
    let start = now.saturating_sub(60_000);
    spans
        .iter()
        .map(|&(f, t)| t.min(now).saturating_sub(f.max(start)))
        .sum()
}

/// The stops and resumes of `gaps`: reading runs `read` ms, then stops `unread` ms, in turn, from 0; the last stop
/// stays. Returns the pauses and the spans in ms, the last one open (`to` = `u64::MAX`).
fn play(gaps: &[(u64, u64)]) -> (Pauses, Vec<(u64, u64)>, u64) {
    let mut p = Pauses::new(Duration::ZERO);
    let mut spans = Vec::new();
    let mut t = 0;
    for (i, &(read, unread)) in gaps.iter().enumerate() {
        t += read;
        p.stop(MS * u32::try_from(t).unwrap(), i64::try_from(t).unwrap());
        if i + 1 == gaps.len() {
            spans.push((t, u64::MAX));
        } else {
            spans.push((t, t + unread));
            t += unread;
            p.resume(MS * u32::try_from(t).unwrap());
        }
    }
    (p, spans, t)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    /// `over_at` is the first instant at which the counted unread time passes the limit; `passed` is quiet one
    /// millisecond before it and answers at it with the first stop inside the window.
    #[test]
    fn over_at_is_the_first_pass(gaps in proptest::collection::vec((0u64..20_000, 0u64..9_000), 1..12)) {
        let (mut p, spans, last_stop) = play(&gaps);
        let now = MS * u32::try_from(last_stop).unwrap();
        // Before this stop no pass happened: the count peaks where a span ends, and stays at the limit or below there.
        let earlier_pass = spans.iter().any(|&(_, t)| t <= last_stop && counted(&spans, t) > 10_000);
        prop_assume!(!earlier_pass);
        let over = p.over_at(now).unwrap();
        let over_ms = u64::try_from(over.as_millis()).unwrap();
        prop_assert!(counted(&spans, over_ms) > 10_000);
        prop_assert!(counted(&spans, over_ms - 1) <= 10_000);
        prop_assert_eq!(over, MS * u32::try_from(over_ms).unwrap());
        prop_assert_eq!(p.passed(over - MS), None);
        let first = spans
            .iter()
            .find(|&&(f, t)| t > over_ms.saturating_sub(60_000) && f < over_ms)
            .unwrap()
            .0;
        prop_assert_eq!(p.passed(over), Some(i64::try_from(first).unwrap()));
        // The sum starts again with the next stop: the rest of this one counts no more.
        prop_assert_eq!(p.unread(over + PAUSE_WINDOW), Duration::ZERO);
        prop_assert_eq!(p.over_at(over), None);
        p.resume(over + PAUSE_WINDOW);
        p.stop(over + PAUSE_WINDOW, 1);
        prop_assert_eq!(p.over_at(over + PAUSE_WINDOW), Some(over + PAUSE_WINDOW + PAUSE_LIMIT + MS));
    }
}

/// A brake that frees at the instant the unread total reaches exactly 10 s keeps the session: 10 s is not more than
/// the limit.
#[test]
fn exactly_the_limit_is_not_over() {
    let mut p = Pauses::new(Duration::ZERO);
    p.stop(Duration::from_secs(5), 5_000);
    assert_eq!(
        p.over_at(Duration::from_secs(5)),
        Some(Duration::from_secs(15) + MS)
    );
    assert_eq!(p.passed(Duration::from_secs(15)), None);
    p.resume(Duration::from_secs(15));
    assert_eq!(p.unread(Duration::from_secs(15)), PAUSE_LIMIT);
    assert_eq!(p.passed(Duration::from_secs(15)), None);
    // Read on: the span leaves the window 60 s after it ended, and the restart is 60 s after the resume.
    assert_eq!(p.unread(Duration::from_secs(75)), Duration::ZERO);
    assert_eq!(p.may_start(), Some(Duration::from_secs(75)));
}

/// More stops than the cap of kept spans: the kept sum is never below the counted one, and never more than the
/// read time that the merges added.
#[test]
fn merged_spans_only_add() {
    let mut p = Pauses::new(Duration::ZERO);
    let mut spans = Vec::new();
    // 1 ms unread, then 2 ms or 7 ms of reading, in turn, for twice the cap.
    let cap = u64::try_from(SPANS).unwrap();
    let mut t = 0u64;
    for i in 0..2 * cap {
        p.stop(MS * u32::try_from(t).unwrap(), 0);
        spans.push((t, t + 1));
        t += 1;
        p.resume(MS * u32::try_from(t).unwrap());
        t += if i % 2 == 0 { 2 } else { 7 };
    }
    let now = MS * u32::try_from(t).unwrap();
    let kept = u64::try_from(p.unread(now).as_millis()).unwrap();
    let truth = counted(&spans, t);
    assert!(kept >= truth, "kept {kept} ms, counted {truth} ms");
    // Each merge adds the shortest read between two spans: 2 ms, of the SPANS merges.
    assert!(kept <= truth + 2 * cap, "kept {kept} ms");
    assert!(p.unread(now) < PAUSE_WINDOW);
}
