//! Which times of a relay are to be read, in their order. One rule for a gap of live, for the past and for reading again: each
//! second of `created_at` was heard by live as it came, was read at some moment, or neither. What is neither comes first, the
//! newest first; the rest again when its age doubled, and 30 days later at most, as events come late and vanish: the most
//! late first. A time of which the relay listed events that it did not give is as young as that. No I/O and no clock.

#[cfg(test)]
mod tests;

use bigbrotr_core::Window;

pub(super) const HOUR: u64 = 3_600;
pub(super) const DAY: u64 = 24 * HOUR;
/// An event can come this long after its `created_at` and count as heard (9 of 10 come within a minute).
const LATE: u64 = 180;

/// What a relay was asked, second by second.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Times(Vec<Part>);

/// Neighbours differ in `at`; the parts are in the order of their time and never meet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Part {
    from: u64,
    to: u64,
    at: At,
}

/// The day on which somebody looked at a part last, in days since 1970. Every rest is a number of days, so what was read bit
/// by bit on one day is one part and is due as one: a relay that gives a second at a time leaves one part a day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum At {
    /// Live heard it as it came, in a session that got to this day.
    Heard(u64),
    /// A reading that began on `day`.
    Read {
        day: u64,
        /// From this day on the relay lists events of it that it does not give; 0: none.
        lacks_since: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    /// Nobody heard or read it.
    New,
    /// Its age doubled since it was read, or `LONGEST` passed.
    Again,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Now {
    pub(crate) now: u64,
    /// The oldest second that is wanted, and the end of the newest one: `now`, or a second before it.
    pub(crate) since: u64,
    pub(crate) until: u64,
    /// Reading again is on, and its share of the time of this relay allows it.
    pub(crate) again: bool,
}

/// The longest rest of a time that was read, on every relay (the owner): what vanished from the far past is noticed within a
/// month, where the share of the time allows it.
pub(super) const LONGEST: u64 = 30 * DAY;

impl Part {
    /// How late the day of `second` is on the day `today`, in hundredths of its rest; `None`: it still rests. A young day rests
    /// little, so it comes early.
    fn late(&self, second: u64, today: u64) -> Option<u64> {
        let end = second / DAY + 1;
        let (born, age) = match self.at {
            At::Heard(_) => (end, 0),
            At::Read { day, lacks_since } => {
                let born = end.max(lacks_since);
                (born, day.saturating_sub(born))
            }
        };
        let rest = (2 * age).clamp(1, age + LONGEST / DAY) - age;
        let since = today.checked_sub(born + age)?;
        (since >= rest).then(|| since * 100 / rest)
    }

    /// The newest days of this part that are due side by side, and how late the first of them is. One reading rests the longer
    /// the older a day is, so these are the most late of what it read.
    fn due(&self, now: Now) -> Option<(u64, Window)> {
        let today = now.now / DAY;
        // The day of today is not whole yet.
        let to = self.to.min(now.until).min(today * DAY);
        let from = self.from.max(now.since);
        let day_below = |top: &u64| (*top > from).then(|| (top - 1) / DAY * DAY);
        let mut tops = std::iter::successors(Some(to), day_below).take_while(|top| *top > from);
        // The last days can still rest where live heard them, or a reading before they were over.
        let (late, t_to) = tops.find_map(|top| Some((self.late(top - 1, today)?, top)))?;
        let still = tops.find(|top| self.late(top - 1, today).is_none());
        let t_from = still.unwrap_or(from);
        Some((late, Window { t_from, t_to }))
    }
}

impl Times {
    /// What counts at `now`: with what live hears since `hears`, and without what was looked at later than that, which a clock
    /// that was wrong wrote.
    pub(crate) fn at(&self, now: u64, hears: Option<u64>) -> Times {
        let is_past = |p: &&Part| match p.at {
            At::Heard(day) | At::Read { day, .. } => day <= now / DAY,
        };
        let mut times = Times(self.0.iter().filter(is_past).copied().collect());
        if let Some(from) = hears {
            times.heard(from, now);
        }
        times
    }

    /// Live had the relay open from `opened` to `until`, Unix seconds of arrival.
    pub(crate) fn heard(&mut self, opened: u64, until: u64) {
        let at = At::Heard(until / DAY);
        let mut from = opened;
        let until = until.saturating_sub(LATE);
        let known = std::mem::take(&mut self.0);
        for part in known.iter().filter(|p| p.to > opened) {
            let to = part.from.min(until);
            if from < to {
                self.0.push(Part { from, to, at });
            }
            from = from.max(part.to);
        }
        if from < until {
            let to = until;
            self.0.push(Part { from, to, at });
        }
        self.0.extend(known);
        self.settle();
    }

    /// All of `window` was read, or named as a second that cannot be read, by a reading that began at `at`. Readings come
    /// in the order of their beginnings. The relay listed `not_given` events of it that it did not give.
    pub(crate) fn read(&mut self, window: Window, at: u64, not_given: u32) {
        // What is dated later than the reading can still come.
        let (from, to) = (window.t_from, window.t_to.min(at));
        if from >= to {
            return;
        }
        let hole = Window {
            t_from: from,
            t_to: to,
        };
        let day = at / DAY;
        let lacked = self.0.iter().filter(|p| p.from < to && from < p.to);
        let lacked = lacked.filter_map(|p| match p.at {
            At::Read { lacks_since, .. } if lacks_since > 0 => Some(lacks_since),
            _ => None,
        });
        let lacks_since = match not_given {
            0 => 0,
            _ => lacked.max().unwrap_or(day),
        };
        let around = std::mem::take(&mut self.0).into_iter().flat_map(|p| {
            let time = Window {
                t_from: p.from,
                t_to: p.to,
            };
            outside(time, hole).map(move |w| Part {
                from: w.t_from,
                to: w.t_to,
                at: p.at,
            })
        });
        self.0 = around.collect();
        let at = At::Read { day, lacks_since };
        self.0.push(Part { from, to, at });
        self.settle();
    }

    fn settle(&mut self) {
        self.0.retain(|p| p.from < p.to);
        self.0.sort_unstable_by_key(|p| p.from);
        self.0.dedup_by(|p, before| {
            let is_one = before.to == p.from && before.at == p.at;
            if is_one {
                before.to = p.to;
            }
            is_one
        });
    }

    /// All that is due, what is read first before the rest. A window can be longer than one turn reads: what is left of it is
    /// due again, and what was read is not. The past waits for what is young, and for what is due again: that changes most.
    pub(crate) fn due(&self, now: Now) -> impl Iterator<Item = (Why, Window)> {
        let is_young = move |w: &Window| w.t_to > now.now.saturating_sub(DAY);
        let new = |young| {
            let new = self.not_read(now).filter(move |w| is_young(w) == young);
            new.map(|w| (Why::New, w))
        };
        let again = std::iter::once_with(move || self.again(now)).flatten();
        new(true)
            .chain(again.map(|w| (Why::Again, w)))
            .chain(new(false))
    }

    /// The times that nobody heard or read, the newest first. One that ends now counts from an hour on: without live there is
    /// always one.
    pub(crate) fn unread(&self, now: Now) -> impl Iterator<Item = Window> {
        let mut top = now.until;
        let ends = self.0.iter().rev().map(|p| (p.from, p.to));
        ends.chain([(0, 0)]).filter_map(move |(from, to)| {
            let window = Window {
                t_from: to.max(now.since),
                t_to: top,
            };
            top = top.min(from);
            let is_short =
                window.t_to == now.now && window.t_to < window.t_from.saturating_add(HOUR);
            (!window.is_empty() && !is_short).then_some(window)
        })
    }

    /// Those times as they are read: the newest one with the whole last day, as events come late.
    fn not_read(&self, now: Now) -> impl Iterator<Item = Window> {
        self.unread(now).map(move |w| {
            let day = now.now.saturating_sub(DAY).max(now.since);
            let t_from = match w.t_to == now.now {
                true => w.t_from.min(day),
                false => w.t_from,
            };
            Window { t_from, ..w }
        })
    }

    /// What is due again, the most late first, so that none waits for ever however little time there is. Each part with what is
    /// due right below it: a window is read from its newest second down, so nothing of that goes before its turn.
    fn again(&self, now: Now) -> impl Iterator<Item = Window> {
        let mut due: Vec<(u64, Window)> = Vec::new();
        for part in self.0.iter().filter(|_| now.again) {
            let Some((late, mut window)) = part.due(now) else {
                continue;
            };
            if let Some((_, below)) = due.last().filter(|(_, b)| b.t_to >= window.t_from) {
                window.t_from = window.t_from.min(below.t_from);
            }
            due.push((late, window));
        }
        due.sort_unstable_by_key(|(late, w)| std::cmp::Reverse((*late, w.t_to)));
        due.into_iter().map(|(_, window)| window)
    }

    /// The first second from `second` up that a reading read.
    pub(crate) fn read_above(&self, second: u64) -> Option<u64> {
        let is_read = |p: &&Part| matches!(p.at, At::Read { .. }) && p.to > second;
        self.0.iter().find(is_read).map(|p| p.from.max(second))
    }
}

/// How long a relay rests after a reading again of `spent` seconds, so that it gets `share` percent of its time.
pub(crate) fn rest(spent: u64, share: u64) -> u64 {
    spent * 100_u64.saturating_sub(share) / share.max(1)
}

/// What of `time` is not in `hole`: below it, and above it.
pub(super) fn outside(time: Window, hole: Window) -> impl Iterator<Item = Window> {
    let below = Window {
        t_to: time.t_to.min(hole.t_from),
        ..time
    };
    let above = Window {
        t_from: time.t_from.max(hole.t_to),
        ..time
    };
    [below, above].into_iter().filter(|w| !w.is_empty())
}
