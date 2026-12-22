//! Properties of `Pauses`, against a count of the unread milliseconds made here from the stops and resumes the test
//! gives, one millisecond at a time.
//!
//! - `over_at` is the first millisecond at which the unread time of the last 60 s passes 10 s while reading stays
//!   stopped, and `passed` says so there and not one millisecond before.
//! - Past the cap of kept spans, the sum only grows: a session can end earlier, never cover more unread time.
//! - A pass is the relay's (`Pass::bucket`) exactly when a stop that the token bucket held has unread time in its
//!   window, against the spans written here.
//! - An answer to `limit:0` is of the relay's store from its 100th event or from an event more than 120 s old, and
//!   not one event or one second before (docs/spec/collect.md#live).
//! - The kind note of a live session row is short: the skipped kinds as runs, at most `RUNS_MAX`, and every skipped
//!   kind inside one, against runs written here by hand from the rules of the policy.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::Duration;

use proptest::prelude::*;
use proptest::test_runner::RngSeed;

use bigbrotr_core::policy::Selector;
use bigbrotr_core::{Kind, KindPolicy, Level};

use super::{Kinds, PAUSE_LIMIT, PAUSE_WINDOW, Pass, Pauses, RUNS_MAX, SPANS, from_store};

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

/// `over_at` is the first instant at which the counted unread time passes the limit; `passed` is quiet one
/// millisecond before it and answers at it with the first stop whose unread time lies inside the window. A stop that
/// resumes at the instant it began has no unread time: it is no pause (docs/spec/collect.md#live, rule 1), so it is
/// never that first stop.
fn first_pass(gaps: &[(u64, u64)]) -> Result<(), TestCaseError> {
    let (mut p, spans, last_stop) = play(gaps);
    let now = MS * u32::try_from(last_stop).unwrap();
    // Before this stop no pass happened: the count peaks where a span ends, and stays at the limit or below there.
    let earlier_pass = spans
        .iter()
        .any(|&(_, t)| t <= last_stop && counted(&spans, t) > 10_000);
    prop_assume!(!earlier_pass);
    let over = p.over_at(now).unwrap();
    let over_ms = u64::try_from(over.as_millis()).unwrap();
    prop_assert!(counted(&spans, over_ms) > 10_000);
    prop_assert!(counted(&spans, over_ms - 1) <= 10_000);
    prop_assert_eq!(over, MS * u32::try_from(over_ms).unwrap());
    prop_assert_eq!(p.passed(over - MS), None);
    let first = spans
        .iter()
        .find(|&&span| counted(&[span], over_ms) > 0)
        .unwrap()
        .0;
    // No stop of the play was the token bucket's: the pass is collect's alone.
    let pass = Pass {
        first_ms: i64::try_from(first).unwrap(),
        bucket: false,
    };
    prop_assert_eq!(p.passed(over), Some(pass));
    // The sum starts again with the next stop: the rest of this one counts no more.
    prop_assert_eq!(p.unread(over + PAUSE_WINDOW), Duration::ZERO);
    prop_assert_eq!(p.over_at(over), None);
    p.resume(over + PAUSE_WINDOW);
    p.stop(over + PAUSE_WINDOW, 1);
    prop_assert_eq!(
        p.over_at(over + PAUSE_WINDOW),
        Some(over + PAUSE_WINDOW + PAUSE_LIMIT + MS)
    );
    Ok(())
}

proptest! {
    // A fixed seed: the same 256 cases at each run, so the gate cannot pass and fail on one commit (#1534).
    #![proptest_config(ProptestConfig { cases: 256, rng_seed: RngSeed::Fixed(1534), ..ProptestConfig::default() })]

    #[test]
    fn over_at_is_the_first_pass(gaps in proptest::collection::vec((0u64..20_000, 0u64..9_000), 1..12)) {
        first_pass(&gaps)?;
    }
}

/// Whether an answer to `limit:0` is of the store of the relay, by the number of its events and the age of the last.
#[test]
fn stored_answer_to_limit_zero() {
    let now = 1_700_000_000;
    for (events, created_at, stored) in [
        (1, Some(now), false),
        (1, Some(now - 120), false),
        (1, Some(now - 121), true),
        (1, Some(0), true),
        // A clock ahead, up to the largest `created_at`.
        (1, Some(u64::MAX), false),
        // An event that failed its checks has no time to trust.
        (1, None, false),
        (99, Some(now), false),
        (100, Some(now), true),
        (100, None, true),
    ] {
        assert_eq!(
            from_store(events, created_at, now),
            stored,
            "event {events} at {created_at:?}"
        );
    }
}

/// The smallest case that the random seed found (#1534): a stop of length 0 at 1 ms, then the stop at 2 ms that
/// passes the limit at 10,003 ms. The session ends at 2 ms, not at the empty stop.
#[test]
fn empty_stop_is_no_first_stop() {
    first_pass(&[(1, 0), (1, 0)]).unwrap();
    // An empty stop at 61,000 ms, after the first stop has left the window: the pass at 71,006 ms ends at 61,005 ms.
    first_pass(&[(0, 5_000), (56_000, 0), (5, 0)]).unwrap();
}

/// A random seed found this case (#1534): a stop of 1,561 ms at 0, then the stop at 51,561 ms. The total reaches
/// 10 s at 60,000 ms and stays there while the first span leaves the window, up to 61,561 ms; it passes the limit
/// 1 ms later. The old walk took one step per millisecond of that flat time, ran out of steps and answered early.
#[test]
fn flat_time_while_a_span_leaves() {
    first_pass(&[(0, 1_561), (50_000, 0)]).unwrap();
    let (p, _, _) = play(&[(0, 1_561), (50_000, 0)]);
    assert_eq!(
        p.over_at(Duration::from_millis(51_561)),
        Some(Duration::from_millis(61_562))
    );
    // The total passes the limit at the very instant the first span starts to leave: 1,001 ms + 9,000 ms.
    first_pass(&[(0, 1_001), (49_999, 0)]).unwrap();
    let (p, _, _) = play(&[(0, 1_001), (49_999, 0)]);
    assert_eq!(p.over_at(Duration::from_millis(51_000)), Some(PAUSE_WINDOW));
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

/// A pass is the relay's only when the token bucket held some of the unread time of its window
/// (docs/spec/collect.md#live, rule 3): a hold of collect alone is not; a stop of the bucket 30 s earlier is; one that
/// left the window is not; a mark while reading runs, or after the pass of the stop, marks nothing; a merge past the
/// cap keeps the mark.
#[test]
fn the_bucket_marks_its_passes() {
    let s = Duration::from_secs;
    // Collect holds the reads 11 s from 1 s: its pass.
    let mut p = Pauses::new(Duration::ZERO);
    p.bucket_holds();
    p.stop(s(1), 1_000);
    let ours = Pass {
        first_ms: 1_000,
        bucket: false,
    };
    assert_eq!(p.passed(s(12)), Some(ours));
    // The bucket holds the rest of that stop, after its pass: no mark, and the next hold of collect is collect's.
    p.bucket_holds();
    p.resume(s(13));
    p.stop(s(20), 20_000);
    assert_eq!(p.passed(s(31)).map(|p| p.bucket), Some(false));

    // A stop of the bucket of 1 s at 100 s, then a hold of collect of 10 s at 130 s: both in the window.
    let mut p = Pauses::new(Duration::ZERO);
    p.stop(s(100), 100_000);
    p.bucket_holds();
    p.resume(s(101));
    p.stop(s(130), 130_000);
    let both = Pass {
        first_ms: 100_000,
        bucket: true,
    };
    assert_eq!(p.passed(s(140) + MS), Some(both));
    // The same stop of the bucket, then a hold of collect at 151 s: when the hold passes 10 s, the stop of the
    // bucket has left the window, and the pass is collect's.
    let mut p = Pauses::new(Duration::ZERO);
    p.stop(s(100), 100_000);
    p.bucket_holds();
    p.resume(s(101));
    p.stop(s(151), 151_000);
    assert_eq!(p.passed(s(161)), None);
    let ours = Pass {
        first_ms: 151_000,
        bucket: false,
    };
    assert_eq!(p.passed(s(161) + MS), Some(ours));

    // The bucket holds the stop that runs when the limit passes.
    let mut p = Pauses::new(Duration::ZERO);
    p.stop(s(5), 5_000);
    p.bucket_holds();
    assert_eq!(p.passed(s(16)).map(|p| p.bucket), Some(true));

    // One stop of the bucket among twice the cap of short stops of collect: the first merge takes it into the span
    // before it, which keeps its mark.
    let mut p = Pauses::new(Duration::ZERO);
    let cap = u32::try_from(SPANS).unwrap();
    for i in 0..2 * cap {
        p.stop(MS * (3 * i), 0);
        if i == 1 {
            p.bucket_holds();
        }
        p.resume(MS * (3 * i + 1));
    }
    p.stop(MS * (6 * cap), 0);
    let over = p.over_at(MS * (6 * cap)).unwrap();
    assert_eq!(p.passed(over).map(|p| p.bucket), Some(true));
}

/// The policy of collect (`KindPolicy::new(&[], Level::Full)`: the ephemeral kinds 20000 to 29999 at `skip`) gives
/// one run: a note of 25 B, where the list of the 10,000 kinds was 60 KB in each live session row.
#[test]
fn production_note_is_one_run() {
    let kinds = Kinds::of(&KindPolicy::new(&[], Level::Full).unwrap());
    let note = kinds.note();
    assert_eq!(note, r#""skipped":[[20000,29999]]"#);
    assert_eq!(note.len(), 25);
    // A kind named at `skip` and an ephemeral kind named at `full`: the runs around them.
    let rules = [
        (Selector::Kind(Kind(7)), Level::Skip),
        (Selector::Kind(Kind(24_133)), Level::Full),
    ];
    let kinds = Kinds::of(&KindPolicy::new(&rules, Level::Full).unwrap());
    assert_eq!(
        kinds.note(),
        r#""skipped":[[7,7],[20000,24132],[24134,29999]]"#
    );
}

/// Hostile: the rules skip 2,000 single kinds far apart (0, 2, ..., 3998) under an open default, so the skipped kinds
/// make 2,001 runs with the ephemeral one. The note holds `RUNS_MAX` runs: the 1,937 gaps of one kept kind that come
/// first are filled, the wide gap before the ephemeral run stays. So the note can name kept kinds (1, 3, ..., 3873) as
/// skipped, which makes only their absence unknown, and every skipped kind stays inside a run. The bound of any
/// policy: 64 runs of at most 13 B, 63 commas, 2 brackets and the key, 907 B.
#[test]
fn many_runs_merge_to_the_cap() {
    let rules: Vec<(Selector, Level)> = (0..2_000u16)
        .map(|i| (Selector::Kind(Kind(2 * i)), Level::Skip))
        .collect();
    let policy = KindPolicy::new(&rules, Level::Full).unwrap();
    let kinds = Kinds::of(&policy);
    let Kinds::Skipped(runs) = &kinds else {
        panic!("want skipped runs, got {kinds:?}");
    };
    let want: Vec<_> = std::iter::once(0..=3874u16)
        .chain((3876..=3998u16).step_by(2).map(|k| k..=k))
        .chain(std::iter::once(20_000..=29_999))
        .collect();
    assert_eq!(want.len(), RUNS_MAX);
    assert_eq!(runs, &want);
    for k in 0..=u16::MAX {
        if policy.level(Kind(k)) == Level::Skip {
            assert!(runs.iter().any(|r| r.contains(&k)), "kind {k} not in a run");
        }
    }
    assert!(kinds.note().len() <= 907);

    // The worst case of length: 64 runs of 5-digit kinds, kept kinds between them.
    let rules: Vec<(Selector, Level)> = (0..64u16)
        .map(|i| (Selector::Kind(Kind(65_535 - 2 * i)), Level::Skip))
        .collect();
    let kinds = Kinds::of(&KindPolicy::new(&rules, Level::Full).unwrap());
    let Kinds::Skipped(runs) = &kinds else {
        panic!("want skipped runs, got {kinds:?}");
    };
    // The ephemeral run and 64 singles: 65 runs, so the closest pair, 65409 and 65411, becomes one.
    assert_eq!(runs.len(), RUNS_MAX);
    assert_eq!(runs[1], 65_409..=65_411);
    let note = kinds.note();
    // `[20000,29999]`, `[65409,65411]` and 62 singles `[n,n]` of 13 B each, 63 commas, 2 brackets, the key.
    assert_eq!(note.len(), 13 * 64 + 63 + 2 + 10);
    assert_eq!(note.len(), 907);
}

/// History never asks for an ephemeral kind, and an ephemeral kind named at `full` or `meta` is kept from live only:
/// the note of a history row names it skipped, so its history coverage stays unknown. Source of truth:
/// docs/spec/collect.md#levels, and the `config check --kind` example of docs/spec/config.md#filters (24133 at `full`
/// is "live only"; the history filter asks all kinds and not 24133); the runs resolved here by hand.
#[test]
fn history_kinds_leave_out_the_ephemeral() {
    // The policy of collect: every ephemeral kind skipped, as for live.
    let policy = KindPolicy::new(&[], Level::Full).unwrap();
    assert_eq!(Kinds::history(&policy), Kinds::of(&policy));

    // An open default with 24133 at `full`: live skips the ephemeral kinds around it, history every one.
    let policy =
        KindPolicy::new(&[(Selector::Kind(Kind(24_133)), Level::Full)], Level::Full).unwrap();
    assert_eq!(
        Kinds::of(&policy).note(),
        r#""skipped":[[20000,24132],[24134,29999]]"#
    );
    let history = Kinds::history(&policy);
    assert_eq!(history.asked(), None);
    assert_eq!(history.note(), r#""skipped":[[20000,29999]]"#);

    // `default = "skip"` and a short list: live lists 24133, history only the kinds that relays store.
    let rules = [
        (Selector::Kind(Kind(1)), Level::Full),
        (Selector::Kind(Kind(7)), Level::Meta),
        (Selector::Kind(Kind(24_133)), Level::Full),
    ];
    let policy = KindPolicy::new(&rules, Level::Skip).unwrap();
    let asked = |k: &Kinds| k.asked().map(|k| k.to_vec());
    assert_eq!(
        asked(&Kinds::of(&policy)),
        Some(vec![Kind(1), Kind(7), Kind(24_133)])
    );
    let history = Kinds::history(&policy);
    assert_eq!(asked(&history), Some(vec![Kind(1), Kind(7)]));
    assert_eq!(history.note(), r#""kept":[[1,1],[7,7]]"#);

    // Only ephemeral kinds kept: history asks for no kind, and its note keeps none.
    let rules = [(Selector::Range(Kind(20_000), Kind(29_999)), Level::Full)];
    let history = Kinds::history(&KindPolicy::new(&rules, Level::Skip).unwrap());
    assert_eq!(asked(&history), Some(Vec::new()));
    assert_eq!(history.note(), r#""kept":[]"#);

    // 65 kinds kept, one of them ephemeral: live asks for all kinds, history lists the other 64.
    let rules: Vec<(Selector, Level)> = (1..=64u16)
        .map(|k| (Selector::Kind(Kind(k)), Level::Full))
        .chain(std::iter::once((Selector::Kind(Kind(24_133)), Level::Full)))
        .collect();
    let policy = KindPolicy::new(&rules, Level::Skip).unwrap();
    assert_eq!(Kinds::of(&policy).asked(), None);
    assert_eq!(
        asked(&Kinds::history(&policy)),
        Some((1..=64u16).map(Kind).collect::<Vec<_>>())
    );
}
