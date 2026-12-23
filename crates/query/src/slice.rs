//! The slices of a walk (docs/spec/api.md#read-paths, "Slices"): the range that comes next, its halves, and which
//! estimate fits. `Slicer` goes down the seconds of `created_at`, `Epochs` up the numbers of the epochs. Pure: `walk`
//! estimates the ranges and reads them.

/// The length of the first slice; a slice over it takes at most a quarter of the budget.
const HOUR: u64 = 3_600;
/// Each slice of a page is this many times as long as the one before it.
const GROWTH: u64 = 16;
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

/// The slices of one request.
pub(crate) struct Slicer {
    since: u64,
    /// The second of the request.
    now: u64,
    share: Share,
    /// The length of the next slice; `None` before the first one.
    len: Option<u64>,
    growth: u64,
}

impl Slicer {
    pub(crate) fn new(since: Option<u64>, now: u64, budget: u64) -> Slicer {
        Slicer {
            since: since.unwrap_or(0),
            now,
            share: Share::new(budget),
            len: None,
            growth: GROWTH,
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

    /// Whether `s`, estimated at `rows`, is inside the share of the slices.
    pub(crate) fn fits(&self, s: &Slice, rows: u64) -> bool {
        self.share.holds(s.len > HOUR, rows)
    }

    /// Whether the rest of a range, estimated at `rest` rows, is read in place of its first slice of `rows`: a sorted
    /// read never takes a range whole only because it fits the budget, for every row of it can match. The rest can take
    /// more than a quarter: each shorter slice of it costs half as much at least, so a walk of them ends far from it.
    pub(crate) fn takes_rest(&self, rest: u64, rows: u64) -> bool {
        rest <= rows.saturating_mul(2) && self.share.holds(false, rest)
    }

    /// Counts `s`, which the walk reads now. A read that goes on inside it asks for a slice of the same length.
    pub(crate) fn take(&mut self, s: &Slice, rows: u64) {
        self.share.take(rows);
        self.len = Some(s.len);
    }

    /// The newest second below `s`, which was read to its end; `None` when the range of the filter ends with `s`.
    pub(crate) fn below(&mut self, s: &Slice) -> Option<u64> {
        self.len = Some(s.len.saturating_mul(self.growth));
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
        assert!(s.takes_rest(250, 125) && !s.takes_rest(250, 124));
        assert!(s.takes_rest(750, 400) && !s.takes_rest(751, 400));
        s.take(&hour, 600);
        assert!(!s.is_new() && s.fits(&hour, 150) && !s.fits(&hour, 151));
        assert!(s.fits(&whole, 150) && !s.fits(&whole, 151));
        assert!(s.takes_rest(150, 100) && !s.takes_rest(151, 100));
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
