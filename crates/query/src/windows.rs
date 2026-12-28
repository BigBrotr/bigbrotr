//! What the sessions of a relay covered of the `created_at` axis (docs/spec/statistics.md#coverage). One rule for the
//! coverage and for the `history` of a relay, so that both give the same numbers for the same sessions.

use bigbrotr_core::doc::share;
use bigbrotr_store::coverage::SYNC;

/// `[from, to)` on the `created_at` axis.
pub(crate) type Range = (u64, u64);

/// The time that the sessions of one relay covered, as a union: `of` holds for each access and method the written
/// windows and the seconds in them that a session saturated. Such a second is covered only by another access or method.
pub(crate) fn covered(of: impl IntoIterator<Item = (Vec<Range>, Vec<u64>)>) -> Vec<Range> {
    union(of.into_iter().flat_map(|(windows, saturated)| {
        let saturated = union(saturated.into_iter().map(second));
        without(&union(windows), &saturated)
    }))
}

/// The share of `range` that `covered`, a union, holds. The time starts at `since` of `[collect]`; with `"all"`, 0, at
/// `oldest`, the first second that the history of the relay asked or covered. `None`: there is no such time.
pub(crate) fn covered_share(
    covered: &[Range],
    since: u64,
    oldest: u64,
    (from, to): Range,
) -> Option<f64> {
    let since = if since == 0 { oldest } else { since };
    let from = from.max(since);
    let covered = cut(covered, (from, to));
    let covered = covered.iter().map(|(a, b)| b - a).sum();
    share(covered, to.saturating_sub(from))
}

/// The two columns of a group of sessions that say where their history starts: `first`, the oldest second that one of
/// them covered, and `failed`, the oldest that one asked and did not cover, each `u64::MAX` for none. A window that the
/// operator asked (docs/spec/collect.md#relay-sync) can lie anywhere, so it says neither. `f` is the `since` and the
/// `until` of the filter.
pub(crate) fn starts() -> String {
    let none = u64::MAX;
    let own = format!("JSONHas(filter, 'until') AND NOT {SYNC}");
    format!(
        "min(if({own} AND t_from < t_to, t_from, {none})) AS first, \
         min(if({own} AND (f.since < t_from OR t_to <= f.until), f.since, {none})) AS failed"
    )
}

/// How far back `covered`, a union, goes with no gap from `first` (`starts`). `None`: history covered nothing.
pub(crate) fn bottom(covered: &[Range], first: u64) -> Option<u64> {
    let run = covered.iter().find(|(_, to)| *to > first);
    run.map(|(from, _)| *from)
}

/// The window of the second `s`.
pub(crate) fn second(s: u64) -> Range {
    (s, s.saturating_add(1))
}

/// The union of `ranges`: sorted, with no two that touch and none that is empty.
pub(crate) fn union(ranges: impl IntoIterator<Item = Range>) -> Vec<Range> {
    let mut ranges: Vec<Range> = ranges.into_iter().filter(|(a, b)| a < b).collect();
    ranges.sort_unstable();
    let mut out: Vec<Range> = Vec::new();
    for (from, to) in ranges {
        match out.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => out.push((from, to)),
        }
    }
    out
}

/// The part of `ranges` that is in none of `holes`, a union.
pub(crate) fn without(ranges: &[Range], holes: &[Range]) -> Vec<Range> {
    let mut out = Vec::new();
    for &(mut from, to) in ranges {
        let first = holes.partition_point(|h| h.1 <= from);
        for &(a, b) in holes.iter().skip(first).take_while(|h| h.0 < to) {
            out.push((from, a));
            from = from.max(b);
        }
        out.push((from, to));
    }
    out.retain(|(a, b)| a < b);
    out
}

/// The part of `ranges` inside `range`.
pub(crate) fn cut(ranges: &[Range], range: Range) -> Vec<Range> {
    let inside = ranges.iter().map(|r| (r.0.max(range.0), r.1.min(range.1)));
    inside.filter(|(a, b)| a < b).collect()
}
