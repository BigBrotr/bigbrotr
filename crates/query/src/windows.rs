//! What the sessions of a relay covered of the `created_at` axis (docs/spec/statistics.md#coverage). One rule for the
//! coverage and for the `history` of a relay, so that both give the same numbers for the same sessions.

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

/// The seconds of `ranges`, a union.
pub(crate) fn seconds(ranges: &[Range]) -> u64 {
    ranges.iter().map(|(from, to)| to - from).sum()
}

/// How far back `covered`, a union, goes with no gap from `first`, the oldest second that a session of history covered,
/// `u64::MAX` with none: then `None`. A window that the operator asked (docs/spec/collect.md#relay-sync) can lie anywhere,
/// so it is no such session.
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
