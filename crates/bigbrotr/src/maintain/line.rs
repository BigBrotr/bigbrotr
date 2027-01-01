//! When a line of the worker's list is due. What there is to do the record says; of a line only this is kept: the last
//! night that it ended, since when it has work that is not finished or that fails, and how often a kill cut it.

use bigbrotr_store::upkeep::told::Failed;
use bigbrotr_store::upkeep::{Turn, Waits};
use serde::{Deserialize, Serialize};

const DAY_MS: i64 = 86_400_000;
const MINUTE_MS: i64 = 60_000;
/// A line that fails is tried again after as long as it has failed so far, and at most so much later (start value): an
/// engine that started again costs a minute, and a step that always fails is not run all day.
const AGAIN_MS: i64 = 60 * MINUTE_MS;
/// An act that waits is asked again so much later (start value).
const WAITS_MS: i64 = MINUTE_MS;

/// When the worker asks a line for work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum When {
    /// At any hour, and so much later once it had none.
    Every(i64),
    /// From the quiet hour on, until the line has nothing more to do that night.
    Night,
}

/// What is known of a line: in its `job` row, and the last two fields in the memory of this process.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Line {
    /// The last night that it ended (`night`).
    night: Option<i64>,
    /// Since when it has work that is not finished, in Unix ms.
    open_ms: Option<i64>,
    pub(crate) failed: Option<Failed>,
    /// How often in a row it began and the program died before the end of its step. None is no key.
    #[serde(skip_serializing_if = "is_none")]
    pub(crate) starts: u32,
    /// What the act waits for.
    #[serde(skip)]
    pub(crate) waits: Option<Waits>,
    /// It had nothing to do, or waits: it is asked again from this time on.
    #[serde(skip)]
    rests_ms: Option<i64>,
}

fn is_none(starts: &u32) -> bool {
    *starts == 0
}

/// The night that runs at `now_ms`, in days since 1970. It begins `quiet_ms` after midnight UTC.
pub(crate) fn night(now_ms: i64, quiet_ms: i64) -> i64 {
    (now_ms - quiet_ms).div_euclid(DAY_MS)
}

impl Line {
    /// The time from which the line is asked for work.
    pub(crate) fn due_ms(&self, when: When, now_ms: i64, quiet_ms: i64) -> i64 {
        let tonight = night(now_ms, quiet_ms);
        // One day ahead is a clock that was set back a little; more than that is one that was wrong.
        let ended = self.night.filter(|n| (tonight..=tonight + 1).contains(n));
        let night = match (when, ended) {
            (When::Night, Some(night)) => (night + 1) * DAY_MS + quiet_ms,
            _ => now_ms,
        };
        let again = self.failed.as_ref().map(|f| {
            let pause = (f.tried_ms - f.since_ms).clamp(MINUTE_MS, AGAIN_MS);
            // A later one was tried by a clock that was ahead.
            let is_past = f.tried_ms <= now_ms;
            if is_past { f.tried_ms + pause } else { now_ms }
        });
        let again = again.unwrap_or(now_ms);
        // No rest is longer: it was told by a clock that was ahead.
        let longest = match when {
            When::Every(ms) => ms.max(WAITS_MS),
            When::Night => WAITS_MS,
        };
        let rests = self.rests_ms.filter(|at| at - now_ms <= longest);
        night.max(again).max(rests.unwrap_or(now_ms))
    }

    /// The line of a process that starts: what its row says, asked from now on.
    pub(crate) fn taken_up(self, now_ms: i64) -> Line {
        Line {
            rests_ms: Some(now_ms),
            ..self
        }
    }

    /// For how long its work waits: since a step began that did not finish it, or since it had to be asked and was not, as
    /// while a step of another line runs. 0: it is not late.
    pub(crate) fn late_ms(&self, when: When, now_ms: i64, quiet_ms: i64) -> i64 {
        let night = self.night.filter(|_| when == When::Night);
        let asked = night.map(|night| (night + 1) * DAY_MS + quiet_ms);
        let since = self.open_ms.or(asked).or(self.rests_ms);
        since.map_or(0, |since| (now_ms - since).max(0))
    }

    /// The line while a step runs. What a kill leaves of it is a start without an end.
    pub(crate) fn begun(&self, now_ms: i64) -> Line {
        Line {
            open_ms: self.open_ms.or(Some(now_ms)),
            starts: self.starts.saturating_add(1),
            waits: None,
            ..self.clone()
        }
    }

    /// The line once its step was stopped by this process: that is no kill.
    pub(crate) fn stopped(&self) -> Line {
        Line {
            starts: 0,
            ..self.clone()
        }
    }

    /// The line after a step, or after the look that found `Turn::Done`, which began at `from_ms`. The error: why it failed.
    pub(crate) fn ended(
        &self,
        how: Result<Turn, String>,
        when: When,
        (from_ms, now_ms): (i64, i64),
        quiet_ms: i64,
    ) -> Line {
        let open = Line {
            night: self.night,
            open_ms: self.open_ms.or(Some(from_ms)),
            ..Line::default()
        };
        match (how, when) {
            (Ok(Turn::More), _) => open,
            (Ok(Turn::Done), When::Night) => Line {
                night: Some(night(from_ms, quiet_ms)),
                ..Line::default()
            },
            (Ok(Turn::Done), When::Every(ms)) => Line {
                night: self.night,
                rests_ms: Some(now_ms + ms),
                ..Line::default()
            },
            (Ok(Turn::Waits(waits)), _) => Line {
                waits: Some(waits),
                rests_ms: Some(now_ms + WAITS_MS),
                failed: self.failed.clone(),
                ..open
            },
            (Err(why), _) => Line {
                failed: Some(Failed {
                    since_ms: self.failed.as_ref().map_or(now_ms, |f| f.since_ms),
                    tried_ms: now_ms,
                    why,
                }),
                ..open
            },
        }
    }

    /// What it failed on, rested for or ended the night with has changed: it is asked again at once.
    pub(crate) fn again(&mut self) {
        *self = Line {
            open_ms: self.open_ms,
            starts: self.starts,
            ..Line::default()
        };
    }

    /// It did not do all that there was to do.
    pub(crate) fn is_behind(&self) -> bool {
        self.failed.is_some() || self.waits.is_some()
    }

    /// Whether the row of the line has to be written in the place of `old`.
    pub(crate) fn differs(&self, old: &Line) -> bool {
        let row = |line: &Line| (line.night, line.open_ms, line.failed.clone(), line.starts);
        row(self) != row(old)
    }
}

#[cfg(test)]
mod tests;
