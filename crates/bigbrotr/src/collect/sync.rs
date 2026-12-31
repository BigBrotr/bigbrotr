//! The windows that the operator asks of a relay (`relay sync`), one `job` row each: a relay is asked its oldest one before
//! everything else. What a row has left to ask is in RAM alone: one that runs and that this process does not hold is one
//! that a stop left, and it starts again from its top. No I/O and no clock.

use std::collections::BTreeMap;

use bigbrotr_core::reading::Reason;
use bigbrotr_core::{RelayId, Window};
use bigbrotr_store::pg::rows::job::SyncRow;

use super::course::Job;

/// A window ends `failed` when its relay gave nothing of it for this long (start value).
const FAILS_S: u64 = 2 * 86_400;

#[derive(Debug, Default)]
pub(super) struct Syncs(BTreeMap<i64, Asked>);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Asked {
    relay: RelayId,
    /// What was not read yet: readings go from its top down.
    left: Window,
    /// What the disk does not have yet.
    unstored: Window,
    is_tried: bool,
    /// The row says `running`.
    runs: bool,
    /// Since when the relay gives nothing of it, and why at last.
    fails: Option<(u64, Reason)>,
    /// It ends `failed`.
    has_failed: bool,
}

impl Asked {
    fn is_open(&self) -> bool {
        !self.has_failed && !self.left.is_empty()
    }
}

impl Syncs {
    /// The rows of now. One that the operator deleted is asked no more.
    pub(super) fn read(&mut self, rows: Vec<SyncRow>) {
        let mut before = std::mem::take(&mut self.0);
        for row in rows {
            let new = || Asked {
                relay: row.relay,
                left: row.window,
                unstored: row.window,
                is_tried: false,
                runs: row.running,
                fails: None,
                has_failed: false,
            };
            let asked = before.remove(&row.id).unwrap_or_else(new);
            self.0.insert(row.id, asked);
        }
    }

    /// What `relay` is asked now.
    pub(super) fn next(&self, relay: RelayId) -> Option<Job> {
        let mut open = self
            .0
            .iter()
            .filter(|(_, a)| a.relay == relay && a.is_open());
        open.next().map(|(id, a)| Job {
            id: *id,
            window: a.left,
            is_tried: a.is_tried,
        })
    }

    pub(super) fn is_empty(&self) -> bool {
        !self.0.values().any(Asked::is_open)
    }

    /// Each window of a relay that collect does not read ends `failed`.
    pub(super) fn fail(&mut self, reads: impl Fn(RelayId) -> bool) {
        for a in self.0.values_mut().filter(|a| !reads(a.relay)) {
            a.has_failed |= a.is_open();
        }
    }

    /// The window of `id` is asked: `true` when its row does not say so yet.
    pub(super) fn asked(&mut self, id: i64) -> bool {
        self.0.get_mut(&id).is_some_and(|a| {
            a.is_tried = true;
            !std::mem::replace(&mut a.runs, true)
        })
    }

    /// A reading of the window of `id` got down to `reached`; `why`: what of the relay ended it.
    pub(super) fn came(&mut self, id: i64, reached: u64, why: Option<Reason>, now: u64) {
        let Some(a) = self.0.get_mut(&id).filter(|a| a.is_open()) else {
            return;
        };
        if reached < a.left.t_to {
            a.left.t_to = reached.max(a.left.t_from);
            a.fails = None;
        }
        if let Some(why) = why {
            let since = a.fails.map_or(now, |(since, _)| since);
            a.fails = Some((since, why));
            a.has_failed = a.is_open() && now >= since.saturating_add(FAILS_S);
        }
    }

    /// The disk has a reading of this time of `relay`.
    pub(super) fn stored(&mut self, relay: RelayId, read: Window) {
        for a in self.0.values_mut().filter(|a| a.relay == relay) {
            if read.t_from < a.unstored.t_to && a.unstored.t_to <= read.t_to {
                a.unstored.t_to = read.t_from.max(a.unstored.t_from);
            }
        }
    }

    /// The rows that ended and do not say so yet, each with `None` when all of it is read and on the disk, or why not.
    pub(super) fn ends(&self) -> Vec<(i64, Option<Option<Reason>>)> {
        let end = |(id, a): (&i64, &Asked)| match a.has_failed {
            true => Some((*id, Some(a.fails.map(|(_, why)| why)))),
            false => a.unstored.is_empty().then_some((*id, None)),
        };
        self.0.iter().filter_map(end).collect()
    }

    /// The row says how it ended.
    pub(super) fn ended(&mut self, id: i64) {
        self.0.remove(&id);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const A: RelayId = RelayId(1);
    const B: RelayId = RelayId(2);

    fn w(t_from: u64, t_to: u64) -> Window {
        Window { t_from, t_to }
    }

    fn row(id: i64, relay: RelayId, window: Window) -> SyncRow {
        SyncRow {
            id,
            relay,
            window,
            running: false,
        }
    }

    fn next(s: &Syncs, relay: RelayId) -> Option<(i64, Window)> {
        s.next(relay).map(|j| (j.id, j.window))
    }

    /// A relay is asked its oldest row first; a window is done when the disk has all of it, and not before.
    #[test]
    fn a_window_goes_down_to_its_bottom() {
        let mut s = Syncs::default();
        let rows = || {
            vec![
                row(4, A, w(10, 100)),
                row(7, A, w(200, 300)),
                row(9, B, w(0, 50)),
            ]
        };
        s.read(rows());
        assert_eq!(
            (next(&s, A), next(&s, B)),
            (Some((4, w(10, 100))), Some((9, w(0, 50))))
        );
        assert!(s.asked(4) && !s.asked(4));
        s.came(4, 60, Some(Reason::NoAnswer), 0);
        s.read(rows());
        assert_eq!(next(&s, A), Some((4, w(10, 60))));
        s.stored(A, w(60, 100));
        s.came(4, 10, None, 5);
        assert_eq!((next(&s, A), s.ends()), (Some((7, w(200, 300))), vec![]));
        s.stored(B, w(0, 60));
        s.stored(A, w(10, 60));
        assert_eq!(s.ends(), [(4, None)]);
        s.ended(4);
        s.fail(|relay| relay == A);
        assert_eq!(s.ends(), [(9, Some(None))]);
        s.read(Vec::new());
        assert!(s.is_empty());
    }

    /// Two days without anything of it end a window; each part that came begins them again.
    #[test]
    fn a_relay_that_gives_nothing_ends_it() {
        let mut s = Syncs::default();
        s.read(vec![row(4, A, w(10, 100))]);
        let why = Reason::ConnectionLost;
        s.came(4, 100, Some(why), 0);
        s.came(4, 100, None, FAILS_S - 1);
        s.came(4, 100, Some(why), FAILS_S - 1);
        s.came(4, 90, Some(why), FAILS_S);
        s.came(4, 90, Some(why), 2 * FAILS_S - 1);
        assert_eq!(s.ends(), []);
        s.came(4, 90, Some(why), 2 * FAILS_S);
        assert_eq!((s.ends(), s.next(A)), (vec![(4, Some(Some(why)))], None));
    }
}
