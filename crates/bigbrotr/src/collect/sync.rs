//! The windows that the operator asks of a relay (`relay sync`, docs/spec/collect.md#relay-sync): one `job` row each. A
//! step reads the rows, the plan gives each relay its oldest one before every other session, and the end of each session
//! says what comes of the row. What a row has left to ask is in RAM alone: a row that runs and that this runner does not
//! hold is one that a stop left, and it starts again from its top.

use std::collections::{BTreeMap, HashMap};

use bigbrotr_core::session::Status;
use bigbrotr_core::{RelayId, SessionId, Window};
use bigbrotr_store::pg::rows::job::SyncRow;

/// A row whose relay refused its window at first this long ago, and of which nothing was covered since, ends `failed` at the
/// next refusal (docs/spec/collect.md#relay-sync; start value): twice the time in which a relay that asked for a login is
/// probed again.
const REFUSED_S: u64 = 2 * 86_400;
/// A window whose relay asked for a login waits this long at most for the probe (start value), which comes within a day.
/// Less than `REFUSED_S`, or the refusal after a probe with no result would be a first one each time.
const WAIT_S: u64 = 36 * 3_600;

#[derive(Debug, Default)]
pub(super) struct Syncs(BTreeMap<i64, Asked>);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Asked {
    relay: RelayId,
    /// What no session covered yet: sessions go from its top down.
    left: Window,
    /// The row says `running`.
    runs: bool,
    /// The first refusal since a session covered a part of the window, and the last one, Unix seconds.
    refused: Option<(u64, u64)>,
    /// How its last session ended, and that session.
    last: Option<Status>,
    session: Option<SessionId>,
    /// How it ended, `done` or not, until the row says so.
    end: Option<bool>,
}

/// The end of a session that asked a part of a window.
#[derive(Clone, Copy, Debug)]
pub(super) struct Came {
    pub(super) session: SessionId,
    pub(super) status: Status,
    pub(super) covered: Window,
    /// The relay did not end it for good: a fault, a stop or a brake of this installation cut it, the window goes on by
    /// pages, or the next probe of the relay says how to ask it.
    pub(super) again: bool,
    /// When it ended, by the clock of the last plan, Unix seconds.
    pub(super) at: u64,
}

impl Asked {
    /// The relay refused it at `at`: whether it is asked again after that. A refusal long after the last one is a first one:
    /// the relay was not asked in between, as at credit 0.
    fn refused_at(&mut self, at: u64) -> bool {
        let goes_on = |(_, last): &(u64, u64)| at < last.saturating_add(REFUSED_S);
        let (first, _) = self.refused.filter(goes_on).unwrap_or((at, at));
        self.refused = Some((first, at));
        at < first.saturating_add(REFUSED_S)
    }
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
                refused: None,
                last: None,
                session: None,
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

    /// The relay refused the window of the row `id` so short a time before `now` that the row can still wait for a probe.
    pub(super) fn is_refused(&self, id: i64, now: u64) -> bool {
        let refused = self.0.get(&id).and_then(|a| a.refused);
        refused.is_some_and(|(_, last)| now < last.saturating_add(WAIT_S))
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
        let Came {
            session,
            status,
            covered,
            again,
            at,
        } = came;
        (a.last, a.session) = (Some(status), Some(session));
        if covered.t_from < a.left.t_to && a.left.t_to <= covered.t_to {
            a.left.t_to = covered.t_from.max(a.left.t_from);
            a.refused = None;
        }
        let goes_on = match status {
            Status::Ok | Status::Saturated => !covered.is_empty(),
            // Credit 0 or the end of a visit: what is left is asked after it.
            Status::NoCredit => true,
            // The host pauses.
            Status::Refused => a.refused_at(at),
            Status::RefusedAuth => again && a.refused_at(at),
            _ => again,
        };
        a.end = match goes_on {
            true => a.left.is_empty().then_some(true),
            false => Some(false),
        };
    }

    /// `relay`, or its host, refused at `at` a session that is of no row: its oldest row would get the same answer.
    pub(super) fn refuses(&mut self, relay: RelayId, at: u64) {
        let mut rows = self.0.values_mut();
        if let Some(a) = rows.find(|a| a.relay == relay && a.end.is_none())
            && !a.refused_at(at)
        {
            (a.last, a.end) = (Some(Status::Refused), Some(false));
        }
    }

    /// The rows that ended, `done` or not, and do not say so yet, each with the end of its last session.
    pub(super) fn ends(&self) -> Vec<(i64, (bool, Option<Status>))> {
        let ends = self.0.iter();
        ends.filter_map(|(id, a)| Some((*id, (a.end?, a.last))))
            .collect()
    }

    /// The last session of the row `id`. The rows of those before it are in the record no later than its own.
    pub(super) fn last_session(&self, id: i64) -> Option<SessionId> {
        self.0.get(&id)?.session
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
            session: SessionId(1),
            status,
            covered,
            again: false,
            at: 0,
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
        let done = [(4, (true, Some(Status::Saturated)))];
        assert_eq!(s.ends(), done);
        s.read(rows());
        assert_eq!(s.ends(), done);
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
                        again,
                        ..came(status, covered)
                    },
                );
                let failed = (4, (false, Some(status)));
                let want = if again { vec![] } else { vec![failed] };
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
        assert_eq!(s.ends(), [(4, (false, None))]);
        assert!(s.is_empty());
    }

    // Property: a window whose relay asked for a login waits no longer than a day and a half for the probe, and a relay whose
    // probes give no result ends the row all the same, at the first refusal two days after the first one. Source of truth:
    // docs/spec/collect.md#relay-sync, the times by hand.
    #[test]
    fn a_probe_with_no_result_ends_the_wait() {
        const HOUR: u64 = 3_600;
        let mut s = Syncs::default();
        s.read(vec![row(4, A, w(10, 100))]);
        for (at, ends) in [(0, 0), (36 * HOUR, 0), (72 * HOUR, 1)] {
            assert!(!s.is_refused(4, at), "{at}");
            let came = Came {
                again: true,
                at,
                ..came(Status::RefusedAuth, Window::EMPTY)
            };
            s.came(4, came);
            assert_eq!(s.ends().len(), ends, "{at}");
            assert!(s.is_refused(4, at + 36 * HOUR - 1));
        }
    }

    // Property: a refusal two days or more after the last one is a first one: the relay was not asked in between, as at
    // credit 0, so it did not refuse each time. Source of truth: docs/spec/collect.md#relay-sync, the times by hand.
    #[test]
    fn a_refusal_long_after_the_last_one_ends_no_row() {
        const DAY: u64 = 86_400;
        let mut s = Syncs::default();
        s.read(vec![row(4, A, w(10, 100))]);
        for (status, at) in [
            (Status::Refused, 0),
            (Status::NoCredit, DAY),
            (Status::Refused, 10 * DAY),
        ] {
            let came = Came {
                again: true,
                at,
                ..came(status, Window::EMPTY)
            };
            s.came(4, came);
            assert_eq!(s.ends(), [], "{at}");
        }
    }

    // Property: a relay that refuses the window each time, with `rate-limited:` or, on NIP-77, for a login, ends the row at
    // the first refusal two days after the first one; each part that a session covers starts the two days again, and what
    // this installation cut or credit 0 does not. Source of truth: docs/spec/collect.md#relay-sync, the times by hand.
    #[test]
    fn refusals_of_two_days_fail_the_row() {
        const DAY: u64 = 86_400;
        for status in [Status::Refused, Status::RefusedAuth] {
            let mut s = Syncs::default();
            s.read(vec![row(4, A, w(10, 100))]);
            let mut end = |status, covered, at| {
                let came = Came {
                    again: true,
                    at,
                    ..came(status, covered)
                };
                s.came(4, came);
                (s.is_refused(4, at), s.ends())
            };
            let none = Window::EMPTY;
            assert_eq!(end(Status::NoCredit, none, 0), (false, vec![]));
            assert_eq!(end(status, none, DAY), (true, vec![]));
            assert_eq!(end(status, none, 3 * DAY - 1), (true, vec![]));
            assert_eq!(end(status, w(60, 100), 3 * DAY), (true, vec![]));
            assert_eq!(end(Status::NoCredit, none, 4 * DAY), (true, vec![]));
            assert_eq!(end(status, none, 5 * DAY - 1), (true, vec![]));
            assert_eq!(end(Status::NoCredit, none, 5 * DAY), (true, vec![]));
            let failed = (4, (false, Some(status)));
            assert_eq!(end(status, none, 6 * DAY).1, [failed]);
        }

        let mut s = Syncs::default();
        s.read(vec![row(4, A, w(10, 100)), row(7, A, w(10, 100))]);
        for at in [0, 2 * DAY - 1] {
            s.refuses(B, at);
            s.refuses(A, at);
            assert_eq!(s.ends(), []);
        }
        s.refuses(B, 3 * DAY);
        assert_eq!(s.ends(), []);
        s.refuses(A, 2 * DAY);
        assert_eq!(s.ends(), [(4, (false, Some(Status::Refused)))]);
        // The next row has two days of its own.
        s.refuses(A, 2 * DAY);
        assert_eq!(s.ends().len(), 1);
    }
}
