//! The windows that the operator asks of a relay (`relay sync`, docs/spec/collect.md#relay-sync): one `job` row each. A
//! step reads the rows, the plan gives each relay its oldest one before every other session, and the end of each session
//! says what comes of the row. What a row has left to ask is in RAM alone: a row that runs and that this runner does not
//! hold is one that a stop left, and it starts again from its top.

use std::collections::{BTreeMap, HashMap};

use bigbrotr_core::session::Status;
use bigbrotr_core::{RelayId, Window};
use bigbrotr_store::pg::rows::job::SyncRow;

#[derive(Debug, Default)]
pub(super) struct Syncs(BTreeMap<i64, Asked>);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Asked {
    relay: RelayId,
    /// What no session covered yet: sessions go from its top down.
    left: Window,
    /// The row says `running`.
    runs: bool,
    /// How it ended, `done` or not, until the row says so.
    end: Option<bool>,
}

/// The end of a session that asked a part of a window.
#[derive(Clone, Copy, Debug)]
pub(super) struct Came {
    pub(super) status: Status,
    pub(super) covered: Window,
    /// The relay did not end it for good: a fault, a stop or a brake of this installation cut it, or the window goes on by
    /// pages.
    pub(super) again: bool,
}

impl Syncs {
    /// The rows of now, `queued` or `running`. One that the operator deleted is asked no more.
    pub(super) fn read(&mut self, rows: Vec<SyncRow>) {
        let mut before = std::mem::take(&mut self.0);
        for row in rows {
            let new = || Asked {
                relay: row.relay,
                left: row.window,
                runs: row.running,
                end: None,
            };
            let asked = before.remove(&row.id).unwrap_or_else(new);
            self.0.insert(row.id, asked);
        }
    }

    /// No row waits or runs.
    pub(super) fn is_empty(&self) -> bool {
        self.0.values().all(|a| a.end.is_some())
    }

    /// What each relay is asked now: the oldest of its rows, and what that one has left.
    pub(super) fn turns(&self) -> HashMap<RelayId, (i64, Window)> {
        let mut turns = HashMap::new();
        for (id, a) in self.0.iter().filter(|(_, a)| a.end.is_none()) {
            turns.entry(a.relay).or_insert((*id, a.left));
        }
        turns
    }

    /// Each row of a relay for which `gives_none` is true ends `failed`.
    pub(super) fn fail(&mut self, gives_none: impl Fn(RelayId) -> bool) {
        for a in self.0.values_mut().filter(|a| a.end.is_none()) {
            a.end = gives_none(a.relay).then_some(false);
        }
    }

    /// The first session of the row `id` starts: `true` when the row does not say so yet.
    pub(super) fn starts(&mut self, id: i64) -> bool {
        let row = self.0.get_mut(&id);
        row.is_some_and(|a| !std::mem::replace(&mut a.runs, true))
    }

    /// A session of the row `id` ended.
    pub(super) fn came(&mut self, id: i64, came: Came) {
        // Its relay can have left while the session ran.
        let Some(a) = self.0.get_mut(&id).filter(|a| a.end.is_none()) else {
            return;
        };
        let Came { covered, .. } = came;
        if covered.t_from < a.left.t_to && a.left.t_to <= covered.t_to {
            a.left.t_to = covered.t_from.max(a.left.t_from);
        }
        let goes_on = match came.status {
            Status::Ok | Status::Saturated => !covered.is_empty(),
            // Credit 0, the end of a visit, or a pause of the host: what is left is asked after it.
            Status::NoCredit | Status::Refused => true,
            _ => came.again,
        };
        a.end = match goes_on {
            true => a.left.is_empty().then_some(true),
            false => Some(false),
        };
    }

    /// The rows that ended, `done` or not, and do not say so yet.
    pub(super) fn ends(&self) -> Vec<(i64, bool)> {
        let ends = self.0.iter().filter_map(|(id, a)| Some((*id, a.end?)));
        ends.collect()
    }

    /// The row `id` says how it ended.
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

    fn came(status: Status, covered: Window) -> Came {
        Came {
            status,
            covered,
            again: false,
        }
    }

    // Property: a relay is asked its oldest row first, then the next one; a window goes down with what its sessions cover,
    // and its row is done when none is left; an answer that covers a part goes on below it, and so does a pause or credit
    // 0. A row stays until it says how it ended, also when a read still finds it. Source of truth:
    // docs/spec/collect.md#relay-sync.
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
        assert_eq!(s.turns(), [(A, (4, w(10, 100))), (B, (9, w(0, 50)))].into());
        assert!(s.starts(4) && !s.starts(4));
        for (status, covered, left) in [
            (Status::NoCredit, w(60, 100), w(10, 60)),
            (Status::Refused, Window::EMPTY, w(10, 60)),
            (Status::NoCredit, Window::EMPTY, w(10, 60)),
            (Status::Ok, w(40, 60), w(10, 40)),
        ] {
            s.came(4, came(status, covered));
            s.read(rows());
            assert_eq!(s.turns()[&A], (4, left), "{status:?}");
            assert_eq!(s.ends(), []);
        }
        s.came(4, came(Status::Saturated, w(5, 40)));
        assert_eq!(s.ends(), [(4, true)]);
        s.read(rows());
        assert_eq!(s.ends(), [(4, true)]);
        assert_eq!(s.turns()[&A], (7, w(200, 300)));
        s.ended(4);
        s.read(vec![row(9, B, w(0, 50))]);
        assert_eq!(s.turns(), [(B, (9, w(0, 50)))].into());
        s.read(Vec::new());
        assert!(s.is_empty());
    }

    // Property: every other end of a session is the end of its row, also when the session covered a part; what this
    // installation cut is asked again. Source of truth: docs/spec/collect.md#relay-sync.
    #[test]
    fn another_end_fails_the_row() {
        let ends = [
            Status::Interrupted,
            Status::RefusedAuth,
            Status::RefusedSize,
            Status::RefusedAge,
            Status::Violation,
            Status::Inconsistent,
        ];
        for status in ends {
            for (covered, again) in [
                (Window::EMPTY, false),
                (w(60, 100), false),
                (Window::EMPTY, true),
            ] {
                let mut s = Syncs::default();
                s.read(vec![row(4, A, w(10, 100))]);
                s.came(
                    4,
                    Came {
                        status,
                        covered,
                        again,
                    },
                );
                let want = if again { vec![] } else { vec![(4, false)] };
                assert_eq!(s.ends(), want, "{status:?} {covered:?}");
            }
        }
        let mut s = Syncs::default();
        s.read(vec![row(4, A, w(10, 100))]);
        s.fail(|r| r == B);
        assert_eq!(s.ends(), []);
        s.fail(|r| r == A);
        s.came(
            4,
            Came {
                again: true,
                ..came(Status::Interrupted, Window::EMPTY)
            },
        );
        assert_eq!(s.ends(), [(4, false)]);
        assert!(s.is_empty());
    }
}
