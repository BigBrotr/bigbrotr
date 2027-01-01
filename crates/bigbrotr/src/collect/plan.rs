//! What history asks of one relay next, and when it rests. The time of a relay is a line of parts (`due::Times`): each was
//! heard, read, or neither, and what is due goes in its order. Where the relay gives nothing, that time rests (`tries`) and all
//! other goes on. No I/O and no clock: times are Unix seconds.

#[cfg(test)]
mod tests;
mod tries;

use bigbrotr_core::keep::Rule;
use bigbrotr_core::reading::{End, Reason};
use bigbrotr_core::{KindRuns, Window};
use bigbrotr_net::actor::Part;
use bigbrotr_store::writer::LookedAt;

use super::due::{self, DAY, Now, Times, Why};
use tries::{Rest, Tried, Tries};

/// Some events are dated ahead: a time that nobody heard is asked this far past its end.
const AHEAD: u64 = 900;
/// A relay with no lists is asked for them again after this long.
const BY_PAGES: u64 = DAY;
/// The shortest and the longest rest of a relay that broke off and brought nothing new: what is new there waits with the rest.
const AWAY: (u64, u64) = (60, DAY / 2);

/// What this installation wants of the past, alike for every relay.
#[derive(Clone, Debug)]
pub(super) struct Wants {
    /// The first second of history; `None`: history asks nothing by itself.
    pub(super) since: Option<u64>,
    /// The kinds that a reading of all has to ask for its time to count as read.
    pub(super) all: KindRuns,
    /// Those of the present state of people, which are wanted from before `since` too; `None`: the rule keeps none.
    pub(super) present: Option<KindRuns>,
    /// The part of its time in which a relay is read again, in percent; 0: never.
    pub(super) again: u64,
}

impl Wants {
    /// What `rule` keeps, and so what history asks.
    pub(super) fn of(rule: &Rule, again: u64) -> Wants {
        let present = rule.kinds().below_since();
        Wants {
            since: rule.history_from(),
            all: KindRuns::wanted(rule.kinds()),
            present: (!present.is_empty()).then(|| present.into_iter().collect()),
            again,
        }
    }
}

/// A window that the operator asks (`relay sync`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Job {
    pub(super) id: i64,
    pub(super) window: Window,
    /// It was asked before, so it rests with its relay, and with its newest second.
    pub(super) is_tried: bool,
}

/// A reading to order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Asks {
    pub(super) part: Part,
    pub(super) window: Window,
    pub(super) of: Of,
}

/// Why a reading is ordered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Of {
    Job(i64),
    Due(Why),
}

/// How a reading ended, as far as its relay goes on from there.
#[derive(Clone, Copy, Debug)]
pub(super) struct Came {
    pub(super) end: End,
    pub(super) brought: Brought,
    /// Something of ours stood between us and the relay.
    pub(super) is_our_fault: bool,
    /// Whether the relay compares lists, when the reading showed it.
    pub(super) has_lists: Option<bool>,
}

/// What the relay gave in a reading, however far it got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Brought {
    /// No event at all: the relay as a whole gives nothing now.
    Nothing,
    /// Events that the record had: the relay gives, but maybe not of the time that was asked.
    Known,
    /// Also some that the record did not have: the same time has less left to give.
    New,
}

#[derive(Clone, Debug, Default)]
pub(super) struct ReadingPlan {
    all: Times,
    present: Times,
    /// Live hears the relay from this second on, with a question that counts for all, and for the present state.
    hears: Option<(u64, bool, bool)>,
    /// What runs, and when it began.
    reads: Option<(Asks, u64)>,
    /// Where the relay gives nothing, though it gives other times.
    tries: Tries,
    /// It broke off and brought nothing new: it rests for a minute, or for as long as it gives nothing at all.
    away: Option<Tried>,
    /// From reading again.
    again: Rest,
    /// From asking for lists: by pages meanwhile.
    lists: Rest,
    /// The end of its last reading.
    last: u64,
}

impl ReadingPlan {
    fn counts(kinds: &KindRuns, wants: &Wants) -> (bool, bool) {
        let present = wants.present.as_ref();
        (
            kinds.covers(&wants.all),
            present.is_some_and(|p| kinds.covers(p)),
        )
    }

    /// Live hears the relay from `from` on.
    pub(super) fn hears(&mut self, from: u64, kinds: &KindRuns, wants: &Wants) {
        let (all, present) = Self::counts(kinds, wants);
        self.hears = Some((from, all, present));
    }

    /// This time was looked at with a question of `kinds`; a live one hears no more.
    pub(super) fn looked(&mut self, at: LookedAt, kinds: &KindRuns, wants: &Wants) {
        let (all, present) = Self::counts(kinds, wants);
        match at {
            LookedAt::Heard { .. } => self.hears = None,
            LookedAt::Read { window, .. } => self.tries.read(window),
        }
        for (counts, times) in [(all, &mut self.all), (present, &mut self.present)] {
            match at {
                _ if !counts => {}
                LookedAt::Heard { from_ms, until_ms } => {
                    times.heard(second(from_ms), second(until_ms));
                }
                LookedAt::Read {
                    window,
                    started_ms,
                    not_given,
                    ..
                } => times.read(window, second(started_ms), not_given),
            }
        }
    }

    /// The times as they count at `now`, all and the present state.
    fn times(&self, now: u64) -> (Times, Times) {
        let from = |counts: fn(&(u64, bool, bool)) -> bool| {
            self.hears.filter(counts).map(|(from, ..)| from)
        };
        (
            self.all.at(now, from(|h| h.1)),
            self.present.at(now, from(|h| h.2)),
        )
    }

    /// The reading to order now; `None`: one runs, or nothing is due that does not rest. A window of the operator goes before
    /// all, and while it rests the others go on.
    pub(super) fn next(&self, job: Option<Job>, wants: &Wants, now: u64) -> Option<Asks> {
        if self.reads.is_some() {
            return None;
        }
        let is_away = self.away.is_some_and(|away| away.rest.holds(now));
        let is_free = |job: &Job| {
            let free = self.tries.free(job.window, now).filter(|_| !is_away);
            !job.is_tried || free.is_some_and(|free| free.t_to == job.window.t_to)
        };
        match job.filter(is_free) {
            Some(job) => Some(Asks {
                part: Part::All,
                window: job.window,
                of: Of::Job(job.id),
            }),
            None if is_away => None,
            None => self.due(wants, now),
        }
    }

    /// The first time that is due and does not rest. The present state of people from before `since` comes after all the rest.
    fn due(&self, wants: &Wants, now: u64) -> Option<Asks> {
        let since = wants.since?;
        let again = wants.again > 0 && !self.again.holds(now);
        let (all, present) = self.times(now);
        let of = |since, until| Now {
            now,
            since,
            until,
            again,
        };
        let ahead = |(why, window): (Why, Window)| {
            let to = window.t_to + if why == Why::New { AHEAD } else { 0 };
            // What a reading read past its end came with that.
            let t_to = all.read_above(window.t_to).map_or(to, |read| read.min(to));
            (Part::All, why, Window { t_to, ..window })
        };
        let present = present.due(of(0, since));
        let present = present.map(|(why, window)| (Part::Present, why, window));
        let present = present.filter(|_| wants.present.is_some());
        let mut due = all.due(of(since, now)).map(ahead).chain(present);
        due.find_map(|(part, why, window)| {
            Some(Asks {
                part,
                window: self.tries.free(window, now)?,
                of: Of::Due(why),
            })
        })
    }

    pub(super) fn has_lists(&self, now: u64) -> bool {
        !self.lists.holds(now)
    }

    /// Its place among the others: the one that waits longest goes first. A reading that ended later than now is of a clock that
    /// was wrong.
    pub(super) fn waits_since(&self, now: u64) -> u64 {
        Some(self.last).filter(|last| *last <= now).unwrap_or(0)
    }

    pub(super) fn reads(&self) -> Option<Asks> {
        self.reads.map(|(asks, _)| asks)
    }

    /// When what runs was ordered.
    pub(super) fn reads_since(&self) -> Option<u64> {
        self.reads.map(|(_, since)| since)
    }

    /// Why it gives nothing, all of it or some time, and from when on it is asked for that again.
    pub(super) fn stuck(&self) -> Option<(Reason, u64)> {
        let tried = self.away.or_else(|| self.tries.next())?;
        Some((tried.why, tried.rest.until))
    }

    /// The times since `wants.since` that nobody looked at, the newest first.
    pub(super) fn left(&self, wants: &Wants, now: u64) -> Vec<Window> {
        let all = Now {
            now,
            since: wants.since.unwrap_or(now),
            until: now,
            again: false,
        };
        self.times(now).0.unread(all).collect()
    }

    /// Again for what runs already, when its window was cut.
    pub(super) fn began(&mut self, asks: Asks, now: u64) {
        self.reads = Some((asks, now));
    }

    /// What was ordered is over. The time that it read came with `looked`.
    pub(super) fn ended(&mut self, came: Came, wants: &Wants, now: u64) -> Option<Asks> {
        let (asks, began) = self.reads.take()?;
        self.last = now;
        if came.has_lists == Some(false) {
            self.lists = Rest {
                at: now,
                until: now + BY_PAGES,
            };
        }
        if asks.of == Of::Due(Why::Again) {
            let spent = now.saturating_sub(began);
            self.again = Rest {
                at: now,
                until: now + due::rest(spent, wants.again),
            };
        }
        let is_read = !came.end.read(asks.window).is_empty();
        let gave = |what| !is_read && came.brought == what;
        match came.end {
            // Events, and none of this time. A whole turn that got nowhere says the same as a relay that breaks off.
            End::Short { reason, .. }
                if gave(Brought::Known)
                    && !came.is_our_fault
                    && (reason.is_of_relay() || reason == Reason::TurnOver) =>
            {
                self.away = None;
                self.tries.failed(asks.window, reason, now);
            }
            // What brought something new goes on at once, however little it was: the same time has less left to give.
            End::Short { reason, .. }
                if came.brought != Brought::New && reason.is_of_relay() && !came.is_our_fault =>
            {
                let before = self.away.filter(|_| gave(Brought::Nothing));
                self.away = Some(Tried::again(before, reason, AWAY, now));
            }
            // It says nothing of the relay.
            _ if gave(Brought::Nothing) => {}
            _ => self.away = None,
        }
        Some(asks)
    }

    /// Its actor stopped: what was ordered is due again.
    pub(super) fn stopped(&mut self) {
        self.reads = None;
    }
}

fn second(ms: i64) -> u64 {
    u64::try_from(ms.div_euclid(1_000)).unwrap_or(0)
}
