//! What history asks of one relay next, and when it rests. The times come from the record at a start and from the stage
//! while collect runs; the end of each reading says whether the relay rests. No I/O and no clock: times are Unix seconds.

#[cfg(test)]
mod tests;

use bigbrotr_core::reading::{End, Reason};
use bigbrotr_core::{KindRuns, Window};
use bigbrotr_net::actor::Part;
use bigbrotr_store::writer::LookedAt;

use super::due::{self, Now, Times, Why};

/// Some events are dated ahead: a time that nobody heard is asked this far past its end.
const AHEAD: u64 = 900;
/// A relay with no lists is asked for them again after this long.
const BY_PAGES: u64 = 86_400;

/// What this installation wants of the past, alike for every relay.
#[derive(Clone, Debug)]
pub(super) struct Wants {
    /// The first second of history; `None`: history asks nothing by itself.
    pub(super) since: Option<u64>,
    /// The kinds that a reading of all has to ask for its time to count as read.
    pub(super) all: KindRuns,
    /// Those of the present state of people, which are wanted from before `since` too; `None`: the policy keeps none.
    pub(super) present: Option<KindRuns>,
    /// The part of its time in which a relay is read again, in percent; 0: never.
    pub(super) again: u64,
}

/// A window that the operator asks (`relay sync`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Job {
    pub(super) id: i64,
    pub(super) window: Window,
    /// It was asked before, so it rests with its relay.
    pub(super) is_tried: bool,
}

/// A reading to order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Asks {
    pub(super) part: Part,
    pub(super) window: Window,
    /// A second at or below which the relay has an event, as far as that can be known.
    pub(super) proof: u64,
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
    /// Something of ours stood between us and the relay.
    pub(super) is_our_fault: bool,
    /// Whether the relay compares lists, when the reading showed it.
    pub(super) has_lists: Option<bool>,
}

/// A second that the relay does not let us pass: it fails there, or says no. What is above it is read all the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stuck {
    at: u64,
    since: u64,
    /// Nothing below `at` is asked before.
    until: u64,
    why: Reason,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Course {
    all: Times,
    present: Times,
    /// Live hears the relay from this second on, with a question that counts for all, and for the present state.
    hears: Option<(u64, bool, bool)>,
    /// What runs, and when it began.
    reads: Option<(Asks, u64)>,
    stuck: Option<Stuck>,
    /// No reading again before.
    again_from: u64,
    /// By pages until then.
    by_pages: u64,
    last: u64,
}

impl Course {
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
        if matches!(at, LookedAt::Heard { .. }) {
            self.hears = None;
        }
        for (counts, times) in [(all, &mut self.all), (present, &mut self.present)] {
            match at {
                _ if !counts => {}
                LookedAt::Heard { from_ms, until_ms } => {
                    times.heard(second(from_ms), second(until_ms));
                }
                LookedAt::Read { window, started_ms } => times.read(window, second(started_ms)),
            }
        }
    }

    /// The reading to order now; `None`: one runs, nothing is due, or what is due rests.
    pub(super) fn next(&self, job: Option<Job>, wants: &Wants, now: u64) -> Option<Asks> {
        if self.reads.is_some() {
            return None;
        }
        let asks = match job {
            Some(job) => Asks {
                part: Part::All,
                window: job.window,
                proof: self.proof(job.window, now),
                of: Of::Job(job.id),
            },
            None => self.due(wants, now)?,
        };
        let is_new = job.is_some_and(|job| !job.is_tried);
        let rests = |s: Stuck| s.until > now && asks.window.t_from < s.at;
        (is_new || !self.stuck.is_some_and(rests)).then_some(asks)
    }

    /// What is due, also while it rests. The present state of people from before `since` comes after all the rest.
    fn due(&self, wants: &Wants, now: u64) -> Option<Asks> {
        let since = wants.since?;
        let again = wants.again > 0 && self.again_from <= now;
        let (hears_all, hears_present) = self.hears.map_or((None, None), |(from, all, present)| {
            (all.then_some(from), present.then_some(from))
        });
        let of = |times: &Times, hears: Option<u64>, since, until| {
            let mut times = times.clone();
            if let Some(from) = hears {
                times.heard(from, now);
            }
            times.next(Now {
                now,
                since,
                until,
                again,
            })
        };
        if let Some((why, window)) = of(&self.all, hears_all, since, now) {
            let ahead = if why == Why::New { AHEAD } else { 0 };
            return Some(Asks {
                part: Part::All,
                window: Window {
                    t_to: window.t_to + ahead,
                    ..window
                },
                proof: self.proof(window, now),
                of: Of::Due(why),
            });
        }
        wants.present.as_ref()?;
        let (why, window) = of(&self.present, hears_present, 0, since)?;
        Some(Asks {
            part: Part::Present,
            window,
            proof: self.proof(window, now),
            of: Of::Due(why),
        })
    }

    /// The relay has to show that it answers with an event from before it got stuck, where it is asked to pass that.
    fn proof(&self, window: Window, now: u64) -> u64 {
        let stuck = self.stuck.filter(|s| window.t_from < s.at);
        due::proof(stuck.map(|s| s.since), now)
    }

    pub(super) fn has_lists(&self, now: u64) -> bool {
        self.by_pages <= now
    }

    /// The end of its last reading, for its place among the others.
    pub(super) fn last(&self) -> u64 {
        self.last
    }

    pub(super) fn reads(&self) -> Option<Asks> {
        self.reads.map(|(asks, _)| asks)
    }

    /// When what runs was ordered.
    pub(super) fn reads_since(&self) -> Option<u64> {
        self.reads.map(|(_, since)| since)
    }

    /// Why it does not go on below some second, and from when on it is asked there again.
    pub(super) fn stuck(&self) -> Option<(Reason, u64)> {
        self.stuck.map(|s| (s.why, s.until))
    }

    /// The times since `wants.since` that nobody looked at, the newest first.
    pub(super) fn left(&self, wants: &Wants, now: u64) -> Vec<Window> {
        let mut times = self.all.clone();
        if let Some((from, true, _)) = self.hears {
            times.heard(from, now);
        }
        let all = Now {
            now,
            since: wants.since.unwrap_or(now),
            until: now,
            again: false,
        };
        times.unread(all).collect()
    }

    pub(super) fn began(&mut self, asks: Asks, now: u64) {
        self.reads = Some((asks, now));
    }

    /// What was ordered is over. The time that it read came with `looked`.
    pub(super) fn ended(&mut self, came: Came, wants: &Wants, now: u64) -> Option<Asks> {
        let (asks, began) = self.reads.take()?;
        self.last = now;
        if came.has_lists == Some(false) {
            self.by_pages = now + BY_PAGES;
        }
        if asks.of == Of::Due(Why::Again) {
            self.again_from = now + due::rest(now.saturating_sub(began), wants.again);
        }
        let reached = came.end.read(asks.window).t_from;
        let passed = self.stuck.filter(|s| reached < s.at);
        match came.end {
            End::Short { reason, .. } if reason.is_of_relay() && !came.is_our_fault => {
                // It was to pass the same second again, and did not.
                let before = self
                    .stuck
                    .filter(|s| passed.is_none() && asks.window.t_from < s.at);
                let since = before.map_or(now, |s| s.since);
                self.stuck = Some(Stuck {
                    at: reached,
                    since,
                    until: now + due::wait(since, now),
                    why: reason,
                });
            }
            _ if passed.is_some() => self.stuck = None,
            _ => {}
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
