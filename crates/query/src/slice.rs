//! The slices of a walk (docs/spec/api.md#read-paths, "Slices"): the range that comes next, its halves, and which
//! estimate fits. `Slicer` goes down the seconds of `created_at`, `Epochs` up the numbers of the epochs. Pure: `walk`
//! estimates the ranges and reads them.

use crate::error::first_of_month;

/// The length of the first slice; a slice over it takes at most a quarter of the budget.
const HOUR: u64 = 3_600;
/// Each slice of a page is this many times as long as the one before it.
const GROWTH: u64 = 16;
/// The same for a slice longer than a month of a table that is cut by months, where so many times as long is enough
/// (`is_near`): the engine opens files in each part of a month, so a slice costs the months that it reaches behind the last
/// row of the page (start value).
const GROWTH_OF_MONTHS: u64 = 4;
const MONTH: u64 = 30 * 86_400;
/// The same for a count, whose slices are as long as its memory lets them be.
const GROWTH_OF_COUNT: u64 = 2;
/// The numbers of an hour of epochs: a number is a millisecond (docs/spec/flow.md#epoch-number).
const HOUR_OF_EPOCHS: u64 = HOUR * 1_000;

/// What the slices of one request take of its budget of rows.
struct Share {
    budget: u64,
    /// The estimates of the slices read so far.
    taken: u64,
}

impl Share {
    fn new(budget: u64) -> Share {
        Share { budget, taken: 0 }
    }

    /// Whether a slice estimated at `rows` leaves a quarter of the budget for the reads that follow the slices, and,
    /// when it is `long`, over an hour, takes at most a quarter itself.
    fn holds(&self, long: bool, rows: u64) -> bool {
        (!long || self.is_quarter(rows))
            && self.taken.saturating_add(rows) <= self.budget - self.budget.div_ceil(4)
    }

    fn is_quarter(&self, rows: u64) -> bool {
        rows <= self.budget / 4
    }

    fn take(&mut self, rows: u64) {
        self.taken = self.taken.saturating_add(rows);
    }
}

/// A range of `created_at`, both ends included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Slice {
    pub(crate) from: u64,
    /// `None`: no end, also after the request.
    pub(crate) to: Option<u64>,
    /// Its seconds up to the second of the request, at least 1: the time after the request does not count.
    len: u64,
}

/// The partitions of `events` (docs/spec/data.md#events): one for each month from the first of these seconds up to the
/// last one, one for the time before, one for the time after.
const MONTHS: std::ops::Range<u64> = 1_577_836_800..2_208_988_800;

/// The first second of the partition of `at`.
fn start_of_partition(at: u64) -> u64 {
    if at < MONTHS.start {
        0
    } else if at >= MONTHS.end {
        MONTHS.end
    } else {
        first_of_month(at / 86_400) * 86_400
    }
}

/// The slices of one request.
pub(crate) struct Slicer {
    since: u64,
    /// The second of the request.
    now: u64,
    share: Share,
    /// The length of the next slice; `None` before the first one.
    len: Option<u64>,
    growth: u64,
    /// A table of the walk is cut by months, so no read and no estimate of it is of months that the walk has not reached.
    is_cut: bool,
    /// Each slice starts where a partition does: the text index says which rows of a part hold a word, whatever their
    /// time, so a part of a month costs as much as the month.
    of_months: bool,
}

impl Slicer {
    pub(crate) fn new(since: Option<u64>, now: u64, budget: u64) -> Slicer {
        Slicer {
            since: since.unwrap_or(0),
            now,
            share: Share::new(budget),
            len: None,
            growth: GROWTH,
            is_cut: false,
            of_months: false,
        }
    }

    /// The slices of a walk that can read a table which is cut by months.
    pub(crate) fn of_cut(since: Option<u64>, now: u64, budget: u64) -> Slicer {
        Slicer {
            is_cut: true,
            ..Slicer::new(since, now, budget)
        }
    }

    /// The slices of a search: the month of the start first, then whole months.
    pub(crate) fn of_months(since: Option<u64>, now: u64, budget: u64) -> Slicer {
        Slicer {
            of_months: true,
            ..Slicer::of_cut(since, now, budget)
        }
    }

    /// The slices of a count, the first one the whole range.
    pub(crate) fn of_count(since: Option<u64>, now: u64, budget: u64) -> Slicer {
        Slicer {
            len: Some(u64::MAX),
            growth: GROWTH_OF_COUNT,
            ..Slicer::new(since, now, budget)
        }
    }

    /// Whether the request took no slice yet.
    pub(crate) fn is_new(&self) -> bool {
        self.len.is_none()
    }

    /// Whether a range that ends at `top` holds a second of the filter.
    pub(crate) fn reaches(&self, top: Option<u64>) -> bool {
        top.is_none_or(|t| t >= self.since)
    }

    /// The next slice, whose newest second is `top`.
    pub(crate) fn next(&self, top: Option<u64>) -> Slice {
        self.slice(top, self.len.unwrap_or(HOUR))
    }

    /// Everything from `top` down to `since`.
    pub(crate) fn whole(&self, top: Option<u64>) -> Slice {
        self.slice(top, u64::MAX)
    }

    /// The newest second of a range up to `top` that counts.
    fn end(&self, top: Option<u64>) -> u64 {
        top.map_or(self.now, |t| t.min(self.now))
    }

    /// The part in one partition of the range that ends at `top`.
    pub(crate) fn month(&self, top: Option<u64>) -> Slice {
        self.slice_from(top, start_of_partition(self.end(top)))
    }

    fn slice(&self, top: Option<u64>, len: u64) -> Slice {
        let from = self.end(top).saturating_sub(len - 1);
        let from = if self.of_months {
            start_of_partition(from)
        } else {
            from
        };
        self.slice_from(top, from)
    }

    fn slice_from(&self, top: Option<u64>, from: u64) -> Slice {
        let (end, from) = (self.end(top), from.max(self.since));
        Slice {
            from,
            to: top,
            len: end.saturating_sub(from).saturating_add(1),
        }
    }

    /// A longer slice from the top of `s`. One inside a month goes down to the start of it, whose parts are open. Any other,
    /// only with `opens_months`, down to that of the month where the next length starts: its parts are estimated once more.
    /// `None` when there is none.
    pub(crate) fn longer(&self, s: &Slice, opens_months: bool) -> Option<Slice> {
        let month = self.month(s.to);
        let longer = if month.from < s.from {
            month
        } else if opens_months {
            let next = self.slice(s.to, s.len.saturating_mul(self.growth));
            self.slice_from(s.to, start_of_partition(next.from))
        } else {
            return None;
        };
        (longer.from < s.from).then_some(longer)
    }

    /// `s` without the older half of its time before the request; `None` when that is one second, or one month of a
    /// search.
    pub(crate) fn halved(&self, s: &Slice) -> Option<Slice> {
        let (mut len, mut half) = (s.len, *s);
        // The half of a search can start in the partition where `s` does: then its quarter, down to one month.
        while half.from == s.from && len > 1 {
            len = len.div_ceil(2);
            half = self.slice(s.to, len);
        }
        (half.from > s.from).then_some(half)
    }

    /// A range longer than `short` and shorter than `long` with the same end, in the middle between the two; `None` when no
    /// second, or no month of a search, starts one.
    pub(crate) fn between(&self, long: &Slice, short: &Slice) -> Option<Slice> {
        let least = match self.of_months {
            // the time before the first month is one partition
            true => long.from.max(MONTHS.start - 1),
            false => long.from,
        };
        let mut from = least + short.from.saturating_sub(least) / 2;
        if self.of_months {
            from = start_of_partition(from);
            if from <= long.from {
                from = start_of_partition(short.from.saturating_sub(1));
            }
        }
        (long.from < from && from < short.from).then(|| self.slice_from(short.to, from))
    }

    /// What `long` has before `short`, which ends where it does and is shorter.
    pub(crate) fn older(&self, long: &Slice, short: &Slice) -> Slice {
        self.slice_from(Some(short.from.saturating_sub(1)), long.from)
    }

    /// Whether `s` is longer than the first slice of a request can be.
    pub(crate) fn is_long(&self, s: &Slice) -> bool {
        if self.of_months {
            s.from < start_of_partition(self.end(s.to))
        } else {
            s.len > HOUR
        }
    }

    /// Whether `s`, estimated at `rows`, is inside the share of the slices.
    pub(crate) fn fits(&self, s: &Slice, rows: u64) -> bool {
        self.share.holds(self.is_long(s), rows)
    }

    /// Whether the rest of a range, estimated at `rows`, fits in place of a slice that costs half of it at least. It can
    /// take more than a quarter: each shorter slice costs half as much, so a walk of them ends far from its end.
    pub(crate) fn takes_rest(&self, rows: u64) -> bool {
        self.share.holds(false, rows)
    }

    /// Counts `s`, which the walk reads now. A read that goes on inside it asks for a slice of the same length.
    pub(crate) fn take(&mut self, s: &Slice, rows: u64) {
        self.share.take(rows);
        self.len = Some(s.len);
    }

    /// Whether a page that lacks `lacks` rows more is near its end after a slice that gave `gave`: as many in each second
    /// before it fill the page with a slice of `GROWTH_OF_MONTHS` times the length.
    pub(crate) fn is_near(gave: usize, lacks: usize) -> bool {
        let gave = u64::try_from(gave).unwrap_or(u64::MAX);
        let lacks = u64::try_from(lacks).unwrap_or(u64::MAX);
        gave.saturating_mul(GROWTH_OF_MONTHS) >= lacks
    }

    /// The newest second below `s`, which was read to its end; `None` when the range of the filter ends with `s`.
    /// `is_near`: whether the page is near its end.
    pub(crate) fn below(&mut self, s: &Slice, is_near: bool) -> Option<u64> {
        let next = s.len.saturating_mul(self.growth);
        self.len = Some(match self.is_cut && is_near && next > MONTH {
            true => s.len.saturating_mul(GROWTH_OF_MONTHS),
            false => next,
        });
        s.from.checked_sub(1).filter(|top| *top >= self.since)
    }
}

/// A position of the walk by arrival, in the order of the key of `by_arrival`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct At {
    pub(crate) epoch: u64,
    /// The first 8 bytes of an id, as a big-endian number.
    pub(crate) id8: u64,
}

impl At {
    /// The position after this one; `None` after the last.
    pub(crate) fn next(self) -> Option<At> {
        match self.id8.checked_add(1) {
            Some(id8) => Some(At { id8, ..self }),
            None => Some(At {
                epoch: self.epoch.checked_add(1)?,
                id8: 0,
            }),
        }
    }
}

/// A range of positions, both ends included: some epochs up to the end of the last one, or a part of one epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    pub(crate) from: At,
    pub(crate) to: At,
}

impl Span {
    /// Its numbers, the first and the last included.
    fn len(&self) -> u64 {
        (self.to.epoch - self.from.epoch).saturating_add(1)
    }
}

/// The slices of a walk by arrival, oldest first, up to the end of the walk.
pub(crate) struct Epochs {
    /// The last epoch of the walk.
    end: u64,
    share: Share,
    /// The numbers of the next slice; `None` before the first one.
    len: Option<u64>,
}

impl Epochs {
    pub(crate) fn new(end: u64, budget: u64) -> Epochs {
        Epochs {
            end,
            share: Share::new(budget),
            len: None,
        }
    }

    /// Whether an epoch of the walk is left at `from`.
    pub(crate) fn reaches(&self, from: At) -> bool {
        from.epoch <= self.end
    }

    /// The next slice, from `from` on.
    pub(crate) fn next(&self, from: At) -> Span {
        self.span(from, self.len.unwrap_or(HOUR_OF_EPOCHS))
    }

    /// Everything from `from` to the end of the walk, before the first slice when that is longer.
    pub(crate) fn whole(&self, from: At) -> Option<Span> {
        let whole = self.span(from, u64::MAX);
        (self.len.is_none() && whole != self.next(from)).then_some(whole)
    }

    fn span(&self, from: At, len: u64) -> Span {
        Span {
            from,
            to: At {
                epoch: from.epoch.saturating_add(len - 1).min(self.end),
                id8: u64::MAX,
            },
        }
    }

    /// The older half of `s`, down to one epoch; while the slices took no row, one epoch too is halved, by the value of
    /// `id8`: it can be larger than the budget. `None` when nothing is left to halve.
    pub(crate) fn halved(&self, s: &Span) -> Option<Span> {
        if s.len() > 1 {
            return Some(self.span(s.from, s.len().div_ceil(2)));
        }
        let more = s.to.id8 - s.from.id8;
        (more > 0 && self.share.taken == 0).then(|| Span {
            from: s.from,
            to: At {
                id8: s.from.id8 + more / 2,
                ..s.from
            },
        })
    }

    /// Whether `s`, estimated at `rows`, is inside the share of the slices.
    pub(crate) fn fits(&self, s: &Span, rows: u64) -> bool {
        self.share.holds(s.len() > HOUR_OF_EPOCHS, rows)
    }

    /// Counts `s`, which the walk reads now to its end.
    pub(crate) fn take(&mut self, s: &Span, rows: u64) {
        self.share.take(rows);
        self.len = Some(s.len().saturating_mul(GROWTH));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    /// The slices of a walk from `top` that reads each to its end, with no halving.
    fn walk(s: &mut Slicer, top: Option<u64>) -> Vec<Slice> {
        walk_near(s, top, false)
    }

    /// The same for a page that is near its end after each slice, or after none.
    fn walk_near(s: &mut Slicer, mut top: Option<u64>, is_near: bool) -> Vec<Slice> {
        let mut out = Vec::new();
        while s.reaches(top) {
            let slice = s.next(top);
            s.take(&slice, 0);
            out.push(slice);
            match s.below(&slice, is_near) {
                Some(t) => top = Some(t),
                None => break,
            }
        }
        out
    }

    // Property: the slices of a walk follow each other with no gap and no second twice, the first is an hour, each next
    // one 16 times as long, five reach back 8 years less 10 days and six the second 0; those of a table that is cut by
    // months grow slower near the end of a page; `since` cuts the last one, and a range with no second gives none. Source
    // of truth: docs/spec/api.md#read-paths ("The first slice", "The next slice"), the lengths added by hand.
    #[test]
    fn slices_reach_back() {
        let all = walk(&mut Slicer::new(None, NOW, 100), Some(NOW));
        let hours = |n: u64| NOW - n * 3_600 + 1;
        let from: Vec<u64> = all.iter().map(|s| s.from).collect();
        assert_eq!(
            from,
            [
                hours(1),
                hours(17),
                hours(273),
                hours(4_369),
                hours(69_905),
                0
            ]
        );
        for pair in all.windows(2) {
            assert_eq!(pair[1].to, Some(pair[0].from - 1));
        }
        // a table that is cut by months, near the end of the page: 4 times as long once 16 times is more than a month
        assert_eq!(walk(&mut Slicer::of_cut(None, NOW, 100), Some(NOW)), all);
        let cut = walk_near(&mut Slicer::of_cut(None, NOW, 100), Some(NOW), true);
        let from: Vec<u64> = cut.iter().map(|s| s.from).collect();
        let back = [1, 17, 273, 1_297, 5_393, 21_777, 87_313, 349_457];
        assert_eq!(from[..8], back.map(hours));
        assert_eq!(from[8..], [0]);
        let since = NOW - 7_200;
        let cut = walk(&mut Slicer::new(Some(since), NOW, 100), Some(NOW));
        assert_eq!(cut.last().map(|s| s.from), Some(since));
        assert_eq!(cut.len(), 2);
        assert!(walk(&mut Slicer::new(Some(5), NOW, 100), Some(4)).is_empty());
        // one second: the range of the filter, or the second 0
        for (since, top) in [(Some(4), 4), (None, 0)] {
            let one = walk(&mut Slicer::new(since, NOW, 100), Some(top));
            assert_eq!(one.len(), 1);
            assert_eq!((one[0].from, one[0].len), (top, 1));
        }
    }

    // Property: a start after the request, or none, gives the hour before the request and all after it, and such a slice
    // counts as one hour: for the next one, and for a halving, which ends at the second of the request and keeps what is
    // after it. A range that is wholly after the request has no half. Source of truth: docs/spec/api.md#read-paths
    // ("The first slice").
    #[test]
    fn time_after_the_request_does_not_count() {
        for top in [None, Some(NOW + 1_000_000), Some(u64::MAX)] {
            let mut s = Slicer::new(None, NOW, 100);
            let first = s.next(top);
            assert_eq!((first.from, first.to), (NOW - 3_599, top));
            let mut halves = vec![first];
            while let Some(h) = s.halved(&halves[halves.len() - 1]) {
                halves.push(h);
            }
            assert_eq!(halves.len(), 13);
            assert_eq!(halves[12].from, NOW);
            assert!(halves.iter().all(|h| h.to == top));
            // read as half an hour: the next one is 8 hours
            s.take(&halves[1], 0);
            let below = s.below(&halves[1], false);
            assert_eq!(below, Some(NOW - 1_800));
            assert_eq!(s.next(below).from, NOW - 1_800 - 16 * 1_800 + 1);
        }
        let s = Slicer::new(Some(NOW + 10), NOW, 100);
        let ahead = s.next(None);
        assert_eq!((ahead.from, ahead.to), (NOW + 10, None));
        assert_eq!(s.halved(&ahead), None);
        assert_eq!(s.whole(None), ahead);
    }

    // Property: a slice gets longer from the same top: first to the start of the month where it starts, which opens no month,
    // then, only where that is asked, to that of the month 16 times as far, at last the second 0; never below `since`. Source of
    // truth: docs/spec/api.md#read-paths ("The rest of the range of a sorted read"), the dates and lengths by hand.
    #[test]
    fn a_slice_gets_longer() {
        let s = Slicer::of_cut(None, NOW, 100);
        // 2027-01-15 08:00, 2027-01-01, and 2026-05-01, for 229 days back are 2026-05-31
        let (hour, jan, may) = (s.next(Some(NOW)), 1_798_761_600, 1_777_593_600);
        let month = s.longer(&hour, false).unwrap();
        assert_eq!((month.from, month.to), (jan, Some(NOW)));
        assert_eq!(s.longer(&month, false), None);
        let longer = s.longer(&month, true).unwrap();
        assert_eq!((longer.from, longer.to), (may, Some(NOW)));
        // of many months: no step to the start of the last one
        let days = s.slice(Some(NOW), 100 * 86_400);
        assert_eq!(s.longer(&days, false), None);
        // 16 times 259 days are before 2020, which is one partition
        let all = s.longer(&longer, true).unwrap();
        assert_eq!((all.from, s.longer(&all, true)), (0, None));
        let s = Slicer::of_cut(Some(jan + 5), NOW, 100);
        let all = s.longer(&hour, true).unwrap();
        assert_eq!((all.from, s.longer(&all, true)), (jan + 5, None));
    }

    // Property: each slice of a search starts where a partition of `events` does, the first one with the month of the
    // request, and they follow each other down to `since` or to the second 0; the time before 2020 is one partition. A
    // slice is halved at such a start, down to one month, which takes three quarters of the budget; more months take one
    // quarter. Source of truth: the partition key of docs/spec/data.md#events, the calendar by hand.
    #[test]
    fn slices_of_months() {
        // 2027-01-15, 2027-01-01, 2026-11-01, 2026-05-01, 2026-04-01, 2026-03-01, 2023-06-01, 2020-01-01
        let (jan, nov, may) = (1_798_761_600, 1_793_491_200, 1_777_593_600);
        let (apr, mar, june) = (1_775_001_600, 1_772_323_200, 1_685_577_600);
        let old = 1_577_836_800;
        assert_eq!(NOW, jan + 14 * 86_400 + 8 * 3_600);
        let all = walk(&mut Slicer::of_months(None, NOW, 100), None);
        let from: Vec<u64> = all.iter().map(|s| s.from).collect();
        // 14.3 days, 229 days back to 2026-05-16, 3,920 days back to 2015
        assert_eq!(from, [jan, may, 0]);
        let all = walk_near(&mut Slicer::of_months(None, NOW, 100), None, true);
        let from: Vec<u64> = all.iter().map(|s| s.from).collect();
        // 14.3 days, 57 days back to 2026-11-04, 244 days back to 2026-03-02, 980 back to 2023-06-25, 4,016 back to 2012
        assert_eq!(from, [jan, nov, mar, june, 0]);
        for pair in all.windows(2) {
            assert_eq!(pair[1].to, Some(pair[0].from - 1));
        }
        let cut = walk(&mut Slicer::of_months(Some(apr + 5), NOW, 100), None);
        assert_eq!(cut.last().map(|s| s.from), Some(apr + 5));

        let s = Slicer::of_months(None, NOW, 1_000);
        let mut halves = vec![s.whole(Some(jan - 1))];
        while let Some(half) = s.halved(&halves[halves.len() - 1]) {
            assert_eq!(half.from, start_of_partition(half.from));
            halves.push(half);
        }
        // the sixteenth of it, for the longer ones start before 2020
        assert_eq!(halves[1].from, june);
        let month = halves[halves.len() - 1];
        // 2026-12-01
        assert_eq!((month.from, month.to), (1_796_083_200, Some(jan - 1)));
        assert_eq!(month, s.month(Some(jan - 1)));
        assert!(s.fits(&month, 750) && !s.fits(&month, 751));
        let two = halves[halves.len() - 2];
        assert!(s.fits(&two, 250) && !s.fits(&two, 251));
        assert_eq!(s.month(Some(old - 1)).from, 0);
        assert_eq!(s.month(Some(old)).from, old);
        assert_eq!(s.month(None).from, jan);
    }

    // Property: between two ranges with one end the search for the longest one that fits leaves out no start: whichever
    // second it is, or month of a search, the halves end at it, in 31 steps at most, and what a range has before a shorter
    // one is the time between their starts. Source of truth: the starts, by hand.
    #[test]
    fn a_range_between_two() {
        let month = |at| start_of_partition(at);
        let (jan, last) = (1_798_761_600, 2_208_988_800);
        for (s, longest) in [
            (
                Slicer::of_count(None, NOW, 100),
                [1, 5, NOW / 2, NOW - 3, NOW - 2],
            ),
            (
                Slicer::of_months(None, NOW, 100),
                [
                    MONTHS.start,
                    month(1_583_020_800),
                    month(1_700_000_000),
                    month(jan - 1),
                    jan,
                ],
            ),
        ] {
            for fits in longest {
                let (mut long, mut short) = (s.whole(Some(NOW)), s.month(Some(NOW)));
                short.from = NOW.max(jan);
                let mut steps = 0;
                while let Some(of) = s.between(&long, &short) {
                    assert!(long.from < of.from && of.from < short.from);
                    let older = s.older(&of, &short);
                    assert_eq!((older.from, older.to), (of.from, Some(short.from - 1)));
                    match of.from >= fits {
                        true => short = of,
                        false => long = of,
                    }
                    steps += 1;
                }
                assert_eq!(short.from, fits, "{steps} steps");
                assert!(steps <= 31, "{fits}: {steps}");
            }
        }
        // no month between the time before 2020 and its first month, nor between two neighbours
        let s = Slicer::of_months(None, last, 100);
        let of = |from| s.slice_from(Some(last), from);
        assert_eq!(s.between(&of(0), &of(MONTHS.start)), None);
        assert_eq!(s.between(&of(month(jan - 1)), &of(jan)), None);
    }

    // Property: the slices of a request take at most three quarters of its budget together, one longer than an hour at
    // most a quarter, at the limit and one row over; the rest of a range at most the three quarters. Source of
    // truth: docs/spec/api.md#read-paths ("The size", "The rest of the range of a sorted read").
    #[test]
    fn shares_of_the_budget() {
        let mut s = Slicer::new(None, NOW, 1_000);
        assert!(s.is_new());
        let hour = s.next(None);
        let whole = s.whole(None);
        assert!(s.fits(&hour, 750) && !s.fits(&hour, 751));
        assert!(s.fits(&whole, 250) && !s.fits(&whole, 251));
        assert!(s.takes_rest(750) && !s.takes_rest(751));
        s.take(&hour, 600);
        assert!(!s.is_new() && s.fits(&hour, 150) && !s.fits(&hour, 151));
        assert!(s.fits(&whole, 150) && !s.fits(&whole, 151));
        assert!(s.takes_rest(150) && !s.takes_rest(151));
        // a budget that no four divides, and none
        let odd = Slicer::new(None, NOW, 7);
        assert!(odd.fits(&hour, 5) && !odd.fits(&hour, 6));
        assert!(odd.fits(&whole, 1) && !odd.fits(&whole, 2));
        let none = Slicer::new(None, NOW, 0);
        assert!(none.fits(&whole, 0) && !none.fits(&hour, 1));
    }

    const FROM: At = At {
        epoch: 5_000,
        id8: 7,
    };

    /// The slices from `from` to the end of the walk, each estimated at `rows` and read to its end.
    fn climb(epochs: &mut Epochs, from: At, rows: u64) -> Vec<Span> {
        let mut out = Vec::new();
        let mut next = Some(from);
        while let Some(from) = next.filter(|from| epochs.reaches(*from)) {
            let span = epochs.next(from);
            epochs.take(&span, rows);
            out.push(span);
            next = span.to.next();
        }
        out
    }

    // Property: the slices of a walk by arrival follow each other with no gap from its first position to the end of its
    // last epoch, an hour of numbers first and each next one 16 times as long; the whole range is offered before the
    // first slice alone, and only when it is longer; the largest epoch and id end the walk without an overflow. Source of
    // truth: docs/spec/api.md#arrival ("Slices of epochs"), the numbers added by hand.
    #[test]
    fn epochs_follow_each_other() {
        let end = 5_000 + 400 * HOUR_OF_EPOCHS;
        let mut epochs = Epochs::new(end, 100);
        let whole = epochs.whole(FROM).unwrap();
        let last = At {
            epoch: end,
            id8: u64::MAX,
        };
        assert_eq!((whole.from, whole.to), (FROM, last));
        let all = climb(&mut epochs, FROM, 0);
        assert_eq!(all[0].from, FROM);
        let ends: Vec<u64> = all.iter().map(|s| s.to.epoch).collect();
        let hours = |n: u64| 5_000 + n * HOUR_OF_EPOCHS - 1;
        assert_eq!(ends, [hours(1), hours(17), hours(273), end]);
        for pair in all.windows(2) {
            assert_eq!(pair[0].to.id8, u64::MAX);
            assert_eq!(Some(pair[1].from), pair[0].to.next());
        }
        assert_eq!(epochs.whole(FROM), None);
        assert_eq!(Epochs::new(FROM.epoch + 1, 100).whole(FROM), None);

        let mut epochs = Epochs::new(u64::MAX, 100);
        let top = At {
            epoch: u64::MAX,
            id8: 0,
        };
        let one = climb(&mut epochs, top, 0);
        assert_eq!((one.len(), one[0].to.next()), (1, None));
        assert!(!Epochs::new(4_999, 100).reaches(FROM));
    }

    // Property: a slice is halved at its newer end down to one epoch, then, while the request read no slice, by the
    // value of `id8` down to one; after a slice with rows one epoch has no half, after an empty one it has. Source of
    // truth: docs/spec/api.md#arrival ("Slices of epochs").
    #[test]
    fn one_epoch_is_halved_by_id() {
        let halves = |epochs: &Epochs| {
            let mut all = vec![epochs.next(FROM)];
            while let Some(half) = epochs.halved(&all[all.len() - 1]) {
                assert_eq!(half.from, FROM);
                assert!(half.to < all[all.len() - 1].to);
                all.push(half);
            }
            all
        };
        let mut epochs = Epochs::new(u64::MAX, 1_000);
        let empty = epochs.next(At { epoch: 0, id8: 0 });
        epochs.take(&empty, 0);
        epochs.len = None;
        let all = halves(&epochs);
        // 3,600,000 numbers take 22 halvings, the 64 bits of `id8` 64 more
        assert_eq!(all[22].to.epoch, FROM.epoch);
        assert_eq!(all[22].to.id8, u64::MAX);
        assert_eq!(all[23].to.id8, 7 + (u64::MAX - 7) / 2);
        assert_eq!(all.len(), 23 + 64);
        assert_eq!(all[all.len() - 1].to, FROM);
        epochs.take(&all[30], 1);
        epochs.len = None;
        assert_eq!(halves(&epochs).len(), 23);
    }

    // Property: the slices of a walk by arrival take the shares of those by `created_at`: three quarters of the budget
    // together, one longer than an hour a quarter at most. Source of truth: docs/spec/api.md#read-paths ("The size").
    #[test]
    fn epochs_share_the_budget() {
        let mut epochs = Epochs::new(u64::MAX, 1_000);
        let (hour, whole) = (epochs.next(FROM), epochs.whole(FROM).unwrap());
        assert!(epochs.fits(&hour, 750) && !epochs.fits(&hour, 751));
        assert!(epochs.fits(&whole, 250) && !epochs.fits(&whole, 251));
        epochs.take(&hour, 600);
        assert!(epochs.fits(&hour, 150) && !epochs.fits(&hour, 151));
    }
}
