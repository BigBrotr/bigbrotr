//! The times of which a relay gave nothing when it was asked, each with its rest. A try that failed says something of the
//! newest second alone, so the upper half of what was asked rests, and the lower half is free at once. What was good in it is
//! read then, and the bad second stays alone, tried less and less often. No I/O and no clock.

use bigbrotr_core::Window;
use bigbrotr_core::reading::Reason;

use crate::collect::due::{HOUR, LONGEST, outside};

/// The shortest and the longest rest of a time.
const TIME: (u64, u64) = (HOUR, LONGEST);

/// Something is not asked from `at` until `until`. One that begins later than now is of a clock that was wrong, and holds
/// nothing back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Rest {
    pub(super) at: u64,
    pub(super) until: u64,
}

impl Rest {
    pub(super) fn holds(self, now: u64) -> bool {
        self.at <= now && now < self.until
    }
}

/// It gives nothing since `since`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Tried {
    since: u64,
    pub(super) rest: Rest,
    pub(super) why: Reason,
}

impl Tried {
    /// It rests as long as it gives nothing already, between `least` and `most`.
    pub(super) fn again(
        before: Option<Tried>,
        why: Reason,
        (least, most): (u64, u64),
        now: u64,
    ) -> Tried {
        let since = before.map_or(now, |t| t.since);
        let until = now + now.saturating_sub(since).clamp(least, most);
        Tried {
            since,
            rest: Rest { at: now, until },
            why,
        }
    }
}

/// The newest last. No two of these times meet, and each one ends when it is read.
#[derive(Clone, Debug, Default)]
pub(super) struct Tries(Vec<(Window, Tried)>);

impl Tries {
    /// The newest part of `window` that does not rest.
    pub(super) fn free(&self, window: Window, now: u64) -> Option<Window> {
        let mut free = window;
        let below = self.0.partition_point(|(t, _)| t.t_from < window.t_to);
        let below = self.0[..below].iter().rev();
        for (time, _) in below.filter(|(_, tried)| tried.rest.holds(now)) {
            if time.t_to < free.t_to {
                free.t_from = free.t_from.max(time.t_to);
                break;
            }
            free.t_to = time.t_from;
        }
        (!free.is_empty()).then_some(free)
    }

    /// `window` gave nothing. Its upper half is one with what gave nothing right above it: a relay that gives nothing below some
    /// second has one such time, and not a thousand.
    pub(super) fn failed(&mut self, window: Window, why: Reason, now: u64) {
        let mut half = Window {
            t_from: window.t_from.midpoint(window.t_to),
            ..window
        };
        let mut before: Option<Tried> = None;
        for (time, tried) in &self.0 {
            if time.t_from <= window.t_to && half.t_from < time.t_to {
                half.t_to = half.t_to.max(time.t_to);
                before = before.into_iter().chain([*tried]).min_by_key(|t| t.since);
            }
        }
        self.ends(half);
        let place = self.0.partition_point(|(t, _)| t.t_from < half.t_from);
        let tried = Tried::again(before, why, TIME, now);
        self.0.insert(place, (half, tried));
    }

    /// `window` was read. What gave nothing right above it is shorter than it was thought, so it is tried again soon.
    pub(super) fn read(&mut self, window: Window) {
        self.ends(window);
        for (time, tried) in &mut self.0 {
            if time.t_from == window.t_to {
                *tried = Tried::again(None, tried.why, TIME, tried.rest.at);
            }
        }
    }

    fn ends(&mut self, window: Window) {
        let around = std::mem::take(&mut self.0).into_iter();
        self.0 = around
            .flat_map(|(time, tried)| outside(time, window).map(move |time| (time, tried)))
            .collect();
    }

    /// The one that is tried next.
    pub(super) fn next(&self) -> Option<Tried> {
        let tried = self.0.iter().map(|(_, tried)| *tried);
        tried.min_by_key(|tried| tried.rest.until)
    }
}
