//! The times of which a relay gave nothing when it was asked, each with its rest. A try that failed says something of the
//! newest second alone, so the upper half of what was asked rests, and the lower half is free at once. What was good in it is
//! read then, and the bad second stays alone, tried less and less often. No I/O and no clock.

use bigbrotr_core::Window;
use bigbrotr_core::reading::Reason;

use crate::collect::due::{DAY, HOUR, LONGEST, outside};

/// The shortest and the longest rest of a time.
const TIME: (u64, u64) = (HOUR, LONGEST);
/// The same of a relay that gives nothing at all: what is new there waits with the rest.
pub(super) const RELAY: (u64, u64) = (60, DAY / 2);

/// It gave nothing from `since` on, and was asked last at `at`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Tried {
    since: u64,
    at: u64,
    pub(super) why: Reason,
}

impl Tried {
    pub(super) fn again(before: Option<Tried>, why: Reason, now: u64) -> Tried {
        Tried {
            since: before.map_or(now, |t| t.since),
            at: now,
            why,
        }
    }

    /// It rests as long as it gives nothing already.
    pub(super) fn until(self, (least, most): (u64, u64)) -> u64 {
        self.at + self.at.saturating_sub(self.since).clamp(least, most)
    }

    /// A try that is dated ahead is of a clock that was wrong.
    pub(super) fn rests(self, bounds: (u64, u64), now: u64) -> bool {
        self.at <= now && now < self.until(bounds)
    }
}

/// No two of these times meet, and each one ends when it is read.
#[derive(Clone, Debug, Default)]
pub(super) struct Tries(Vec<(Window, Tried)>);

impl Tries {
    /// The newest part of `window` that does not rest.
    pub(super) fn free(&self, window: Window, now: u64) -> Option<Window> {
        let rests = || self.0.iter().filter(|(_, t)| t.rests(TIME, now));
        let mut free = window;
        let holds = |time: &Window, to| time.t_from < to && to <= time.t_to;
        while let Some((time, _)) = rests().find(|(time, _)| holds(time, free.t_to)) {
            free.t_to = time.t_from;
        }
        let below = rests().map(|(time, _)| time.t_to);
        let below = below.filter(|to| *to <= free.t_to);
        free.t_from = below.fold(free.t_from, u64::max);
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
        self.0.push((half, Tried::again(before, why, now)));
    }

    /// `window` was read. What gave nothing right above it is shorter than it was thought, so it is tried again soon.
    pub(super) fn read(&mut self, window: Window) {
        self.ends(window);
        for (time, tried) in &mut self.0 {
            if time.t_from == window.t_to {
                tried.since = tried.at;
            }
        }
    }

    fn ends(&mut self, window: Window) {
        let around = std::mem::take(&mut self.0).into_iter();
        self.0 = around
            .flat_map(|(time, tried)| outside(time, window).map(move |time| (time, tried)))
            .collect();
    }

    /// Why the one that is tried next gave nothing, and when that is.
    pub(super) fn next(&self) -> Option<(Reason, u64)> {
        let times = self.0.iter().map(|(_, t)| (t.why, t.until(TIME)));
        times.min_by_key(|(_, until)| *until)
    }
}
