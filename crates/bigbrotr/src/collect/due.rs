//! Which time of a relay is read next. One rule for a gap of live, for the past and for reading again: each second of
//! `created_at` was heard by live as it came, was read at some moment, or neither. What is neither is read at once, the
//! newest first; the rest again when its age doubled, and 30 days later at most, as events come late and vanish: the most
//! late first. No I/O and no clock.

#[cfg(test)]
mod tests;

use bigbrotr_core::Window;

const HOUR: u64 = 3_600;
const DAY: u64 = 24 * HOUR;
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
    /// When it was read, in Unix seconds; `None`: live heard it as it came.
    at: Option<u64>,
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
const LONGEST: u64 = 30 * DAY;

impl Times {
    /// Live had the relay open from `opened` to `until`, Unix seconds of arrival.
    pub(crate) fn heard(&mut self, opened: u64, until: u64) {
        let mut from = opened;
        let until = until.saturating_sub(LATE);
        let known = std::mem::take(&mut self.0);
        for part in known.iter().filter(|p| p.to > opened) {
            if from < part.from.min(until) {
                self.0.push(Part {
                    from,
                    to: part.from.min(until),
                    at: None,
                });
            }
            from = from.max(part.to);
        }
        if from < until {
            self.0.push(Part {
                from,
                to: until,
                at: None,
            });
        }
        self.0.extend(known);
        self.settle();
    }

    /// All of `window` was read, or named as a second that cannot be read, by a reading that began at `at`. Readings come
    /// in the order of their beginnings.
    pub(crate) fn read(&mut self, window: Window, at: u64) {
        // What is dated later than the reading can still come.
        let (from, to) = (window.t_from, window.t_to.min(at));
        if from >= to {
            return;
        }
        let around = std::mem::take(&mut self.0).into_iter().flat_map(|p| {
            let below = Part {
                to: p.to.min(from),
                ..p
            };
            let above = Part {
                from: p.from.max(to),
                ..p
            };
            [below, above]
        });
        self.0 = around.collect();
        self.0.push(Part {
            from,
            to,
            at: Some(at),
        });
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

    /// The time that is read next. A window can be longer than one turn reads: what is left is due again.
    pub(crate) fn next(&self, now: Now) -> Option<(Why, Window)> {
        let new = self.not_read(now).next();
        // The past waits for what is young and due again: that changes most.
        let is_young = |w: &Window| w.t_to > now.now.saturating_sub(DAY);
        let again = if new.as_ref().is_some_and(is_young) {
            None
        } else {
            self.again(now)
        };
        again
            .map(|w| (Why::Again, w))
            .or(new.map(|w| (Why::New, w)))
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
            let is_young =
                window.t_to == now.now && window.t_to < window.t_from.saturating_add(HOUR);
            (!window.is_empty() && !is_young).then_some(window)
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

    /// The whole day that is the most late, with those below it that are due too. A window is read from its newest second down,
    /// so the most late day is read first and none waits for ever, however little time there is. How late a day is counts in
    /// its rests: a young day rests little, so it still comes early.
    fn again(&self, now: Now) -> Option<Window> {
        let mut most: Option<(u64, Window)> = None;
        let mut parts = self.0.iter().rev().peekable();
        // A day of today is not whole yet.
        let mut end = now.until.min(now.now - now.now % DAY);
        while now.again && end > now.since {
            let day = Window {
                t_from: ((end - 1) / DAY * DAY).max(now.since),
                t_to: end,
            };
            while parts.next_if(|p| p.from >= day.t_to).is_some() {}
            // Below the last part nothing was read.
            if parts.peek().is_none() {
                break;
            }
            let late = self
                .age(day, parts.clone().copied())
                .and_then(|age| late(now.now - end, age));
            match &mut most {
                Some((_, window)) if window.t_from == end && late.is_some() => {
                    window.t_from = day.t_from;
                }
                _ => {}
            }
            if let Some(late) = late
                && most.is_none_or(|(most, _)| late > most)
            {
                most = Some((late, day));
            }
            end = day.t_from;
        }
        most.map(|(_, window)| window)
    }

    /// The age that the end of `day` had when the day was read, of the part that was read first; `None`: not all of it was.
    fn age(&self, day: Window, parts: impl Iterator<Item = Part>) -> Option<u64> {
        let mut top = day.t_to;
        let mut age = u64::MAX;
        for part in parts {
            if part.to < top {
                return None;
            }
            age = age.min(part.at.map_or(0, |at| at.saturating_sub(day.t_to)));
            top = part.from;
            if top <= day.t_from {
                return Some(age);
            }
        }
        None
    }
}

/// How late a day is whose end is `old` seconds ago, when it was `age` seconds ago as the day was read: the time since then in
/// hundredths of its rest; `None`: it still rests.
fn late(old: u64, age: u64) -> Option<u64> {
    let rest = DAY.max(2 * age).min(age.saturating_add(LONGEST)) - age;
    let since = old.checked_sub(age)?;
    (since >= rest).then(|| since * 100 / rest)
}

/// How long a relay rests after a reading again of `spent` seconds, so that it gets `share` percent of its time.
pub(crate) fn rest(spent: u64, share: u64) -> u64 {
    spent * 100_u64.saturating_sub(share) / share.max(1)
}

/// How long a relay in trouble since `since` waits: as long as that, a minute at least and a day at most.
pub(crate) fn wait(since: u64, now: u64) -> u64 {
    now.saturating_sub(since).clamp(60, DAY)
}

/// The second up to which a relay proves that it answers. Its newest hour can still be filling; and in a trouble that
/// lasts, one bad event at the top must not hide all that is below, so the proof goes back with it.
pub(crate) fn proof(trouble_since: Option<u64>, now: u64) -> u64 {
    let lasts = trouble_since.map_or(0, |since| now.saturating_sub(since));
    now.saturating_sub(lasts.max(HOUR))
}
