//! The slices of a read newest first (docs/spec/api.md#read-paths, "Slices"): the range of `created_at` that comes
//! next, its halves, and which estimate fits. Pure: `walk` estimates the ranges and reads them.

/// The length of the first slice; a slice over it takes at most a quarter of the budget.
const HOUR: u64 = 3_600;
/// Each slice is this many times as long as the one before it.
const GROWTH: u64 = 16;

/// A range of `created_at`, both ends included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Slice {
    pub(crate) from: u64,
    /// `None`: no end, also after the request.
    to: Option<u64>,
    /// Its seconds up to the second of the request, at least 1: the time after the request does not count.
    len: u64,
}

/// The slices of one request.
pub(crate) struct Slicer {
    since: u64,
    /// The second of the request.
    now: u64,
    /// The rows of the budget of the request.
    budget: u64,
    /// The estimates of the slices read so far.
    taken: u64,
    /// The length of the next slice; `None` before the first one.
    len: Option<u64>,
}

impl Slicer {
    pub(crate) fn new(since: Option<u64>, now: u64, budget: u64) -> Slicer {
        Slicer {
            since: since.unwrap_or(0),
            now,
            budget,
            taken: 0,
            len: None,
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

    fn slice(&self, top: Option<u64>, len: u64) -> Slice {
        let end = top.map_or(self.now, |t| t.min(self.now));
        let from = end.saturating_sub(len - 1).max(self.since);
        Slice {
            from,
            to: top,
            len: end.saturating_sub(from).saturating_add(1),
        }
    }

    /// `s` without the older half of its time before the request; `None` when that is one second.
    pub(crate) fn halved(&self, s: &Slice) -> Option<Slice> {
        (s.len > 1).then(|| self.slice(s.to, s.len.div_ceil(2)))
    }

    /// Whether a slice estimated at `rows` leaves a quarter of the budget for the reads that follow the slices, and,
    /// when it is longer than an hour, takes at most a quarter itself.
    pub(crate) fn fits(&self, s: &Slice, rows: u64) -> bool {
        (s.len <= HOUR || self.is_quarter(rows))
            && self.taken.saturating_add(rows) <= self.budget - self.budget.div_ceil(4)
    }

    /// Whether the rest of a range, estimated at `rest` rows, is read in place of its first slice of `rows`: a sorted
    /// read never takes a range whole only because it fits the budget, for every row of it can match.
    pub(crate) fn takes_rest(&self, s: &Slice, rest: u64, rows: u64) -> bool {
        rest <= rows.saturating_mul(2) && self.is_quarter(rest) && self.fits(s, rest)
    }

    fn is_quarter(&self, rows: u64) -> bool {
        rows <= self.budget / 4
    }

    /// Counts `s`, which the walk reads now. A read that goes on inside it asks for a slice of the same length.
    pub(crate) fn take(&mut self, s: &Slice, rows: u64) {
        self.taken = self.taken.saturating_add(rows);
        self.len = Some(s.len);
    }

    /// The newest second below `s`, which was read to its end; `None` when the range of the filter ends with `s`.
    pub(crate) fn below(&mut self, s: &Slice) -> Option<u64> {
        self.len = Some(s.len.saturating_mul(GROWTH));
        s.from.checked_sub(1).filter(|top| *top >= self.since)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    /// The slices of a walk from `top` that reads each to its end, with no halving.
    fn walk(s: &mut Slicer, mut top: Option<u64>) -> Vec<Slice> {
        let mut out = Vec::new();
        while s.reaches(top) {
            let slice = s.next(top);
            s.take(&slice, 0);
            out.push(slice);
            match s.below(&slice) {
                Some(t) => top = Some(t),
                None => break,
            }
        }
        out
    }

    // Property: the slices of a walk follow each other with no gap and no second twice, the first is an hour, each next
    // one 16 times as long, five reach back 8 years less 10 days and six the second 0; `since` cuts the last one, and a
    // range with no second gives none. Source of truth: docs/spec/api.md#read-paths ("The first slice", "The next
    // slice"), the lengths added by hand.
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
            let below = s.below(&halves[1]);
            assert_eq!(below, Some(NOW - 1_800));
            assert_eq!(s.next(below).from, NOW - 1_800 - 16 * 1_800 + 1);
        }
        let s = Slicer::new(Some(NOW + 10), NOW, 100);
        let ahead = s.next(None);
        assert_eq!((ahead.from, ahead.to), (NOW + 10, None));
        assert_eq!(s.halved(&ahead), None);
        assert_eq!(s.whole(None), ahead);
    }

    // Property: the slices of a request take at most three quarters of its budget together, one longer than an hour at
    // most a quarter, at the limit and one row over; the rest of a sorted read also at most twice its slice. Source of
    // truth: docs/spec/api.md#read-paths ("The size", "The rest of the range of a sorted read").
    #[test]
    fn shares_of_the_budget() {
        let mut s = Slicer::new(None, NOW, 1_000);
        assert!(s.is_new());
        let hour = s.next(None);
        let whole = s.whole(None);
        assert!(s.fits(&hour, 750) && !s.fits(&hour, 751));
        assert!(s.fits(&whole, 250) && !s.fits(&whole, 251));
        assert!(s.takes_rest(&whole, 250, 125) && !s.takes_rest(&whole, 250, 124));
        assert!(!s.takes_rest(&whole, 251, 200));
        s.take(&hour, 600);
        assert!(!s.is_new() && s.fits(&hour, 150) && !s.fits(&hour, 151));
        assert!(s.fits(&whole, 150) && !s.fits(&whole, 151));
        assert!(!s.takes_rest(&whole, 151, 150));
        // a budget that no four divides, and none
        let odd = Slicer::new(None, NOW, 7);
        assert!(odd.fits(&hour, 5) && !odd.fits(&hour, 6));
        assert!(odd.fits(&whole, 1) && !odd.fits(&whole, 2));
        let none = Slicer::new(None, NOW, 0);
        assert!(none.fits(&whole, 0) && !none.fits(&hour, 1));
    }
}
