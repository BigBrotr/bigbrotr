//! What a miss in a locator proves (docs/spec/data.md#locators, docs/spec/statistics.md#rebuild, "Locators"). A
//! locator can lack the row of a stored event while an insert day of it is marked, and while a rebuild fills the table
//! from empty, also one that stopped or failed. A `Look` reads both signs, so no reader knows one of them alone.
//!
//! One look proves nothing about a read beside it: a rebuild can end between a read and a later look, or empty the
//! table between an earlier look and the read. So a reader looks before it reads, and again when a row is missing
//! (`Look::proves_miss`).

use std::time::SystemTime;

use tokio_postgres::Client;

use crate::coordination::Coordination;
use crate::ops::rebuild;
use crate::pg::Again;
use crate::pg::rows::derived::{self, State};
use crate::pg::rows::job;
use crate::pg::rows::marked_day::{self, Locator};
use crate::{Error, Store};

/// The two signs of one locator at one time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Look {
    pub locator: Locator,
    /// The marked insert days, days since 1970-01-01.
    days: Vec<i32>,
    /// What the last rebuild wrote, and when: at its start and at its end. `None` before the first one.
    rebuild: Option<(State, SystemTime)>,
    /// How much of the table that rebuild has written, in percent, while it has not ended.
    progress: u8,
    /// The last insert day that `by_arrival` no longer holds.
    gone: Option<i32>,
}

/// A locator that can lack rows of stored events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Incomplete {
    pub locator: Locator,
    /// The marked insert days, days since 1970-01-01; empty when the whole table is rebuilt.
    pub days: Vec<i32>,
    /// How much of what is missing is written again, in percent: the months of a rebuild of the whole table; 0 for a
    /// marked day, whose rows come in one step, and for a rebuild that has not begun.
    pub progress: u8,
}

impl Look {
    /// The two signs of `locator` now, for a caller with a session of its own.
    pub async fn take(pg: &Client, locator: Locator) -> Result<Look, Error> {
        // one trip for the two: `tokio-postgres` sends them in a pipeline
        let (marks, row) =
            tokio::try_join!(marked_day::list(pg), derived::get(pg, locator.as_str()))?;
        let marks = marks.into_iter().filter(|m| m.tbl == locator);
        let progress = match &row {
            Some(row) if row.state != State::Ok => rebuild::progress(pg, locator).await?,
            _ => 0,
        };
        Ok(Look {
            locator,
            days: marks.map(|m| m.ins).collect(),
            rebuild: row.as_ref().map(|r| (r.state, r.updated)),
            progress,
            gone: row
                .filter(|_| locator == Locator::ByArrival)
                .map(|r| r.rolled)
                .filter(|day| *day > 0),
        })
    }

    /// The first epoch number whose rows `by_arrival` holds, as maintain removed those before it; `None`: it holds all.
    pub fn first_kept(&self) -> Option<u64> {
        let day = u64::try_from(self.gone?).ok()? + 1;
        Some(day * 86_400_000)
    }

    /// `Err` when the locator can lack rows at this look.
    pub fn complete(&self) -> Result<(), Incomplete> {
        let is_filled = matches!(self.rebuild, None | Some((State::Ok, _)));
        if self.days.is_empty() && is_filled {
            return Ok(());
        }
        // the whole table is missing, with its marked days
        let days = if is_filled {
            self.days.clone()
        } else {
            Vec::new()
        };
        Err(Incomplete {
            locator: self.locator,
            days,
            progress: self.progress,
        })
    }

    /// Whether a row that a read between this look and the `later` one missed is the row of no stored event: `Ok` when
    /// the locator was complete at both looks, and between them no rebuild ran and no week of `by_arrival` went.
    pub fn proves_miss(&self, later: &Look) -> Result<(), Incomplete> {
        self.complete()?;
        later.complete()?;
        if (self.rebuild, self.gone) == (later.rebuild, later.gone) {
            return Ok(());
        }
        Err(Incomplete {
            locator: self.locator,
            days: Vec::new(),
            progress: 0,
        })
    }
}

/// Whether the rebuild of one of `locators` waits or runs, which a prune queues: until its end the locator can have
/// rows of removed events.
pub async fn is_queued(pg: &Client, locators: &[Locator]) -> Result<bool, Error> {
    let names: Vec<String> = locators.iter().map(|l| rebuild::job_name(*l)).collect();
    let states = job::states(pg, &names).await?;
    let is_open = |state| matches!(state, job::State::Queued | job::State::Running);
    Ok(states.into_iter().any(|(_, state)| is_open(state)))
}

impl Store {
    /// The two signs of `locator` now.
    pub(crate) async fn look(&self, locator: Locator) -> Result<Look, Error> {
        self.postgres_run(Again::Always, |pg| Look::take(pg, locator))
            .await
    }
}

impl Coordination {
    /// `is_queued` on a session of the pool.
    pub async fn is_queued(&self, locators: &[Locator]) -> Result<bool, Error> {
        self.run(Again::Always, |pg| async move {
            let queued = is_queued(&pg, locators).await;
            (pg, queued)
        })
        .await
    }

    /// The two signs of `locator` now.
    pub async fn look(&self, locator: Locator) -> Result<Look, Error> {
        self.run(Again::Always, |pg| async move {
            let look = Look::take(&pg, locator).await;
            (pg, look)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::{Incomplete, Locator, Look, State};

    /// A look with the marks `days`, and a rebuild that wrote its state at the second `at`.
    fn look(days: &[i32], rebuild: Option<(State, u64)>) -> Look {
        Look {
            locator: Locator::Tags,
            days: days.to_vec(),
            rebuild: rebuild.map(|(state, at)| (state, UNIX_EPOCH + Duration::from_secs(at))),
            progress: 0,
            gone: None,
        }
    }

    // Property: a miss stands only between two looks at a complete locator that no rebuild touched. Each other pair is a
    // read that could meet a table with a gap: a mark or a rebuild at one of the looks (it began, or it ended, between
    // them), and a whole rebuild between them, the first one of the table too. Source of truth: the order of a rebuild in
    // docs/spec/statistics.md#rebuild, `rebuilding` before the table is emptied and `ok` after its last row, each with a
    // new time, by hand.
    #[test]
    fn a_miss_stands_between_two_equal_looks() {
        let (ok, begun) = (Some((State::Ok, 10)), Some((State::Rebuilding, 20)));
        let ended = Some((State::Ok, 30));
        for state in [None, ok] {
            assert_eq!(look(&[], state).proves_miss(&look(&[], state)), Ok(()));
        }
        let gap = |days: &[i32]| {
            Err(Incomplete {
                locator: Locator::Tags,
                days: days.to_vec(),
                progress: 0,
            })
        };
        let failed = Some((State::Failed, 30));
        for (before, later, days) in [
            (look(&[], failed), look(&[], failed), &[][..]),
            (look(&[], ok), look(&[], begun), &[]),
            (look(&[], begun), look(&[], begun), &[]),
            (look(&[], begun), look(&[], ended), &[]),
            (look(&[], ok), look(&[], ended), &[]),
            (look(&[], None), look(&[], ended), &[]),
            (look(&[7, 9], ok), look(&[], ok), &[7, 9]),
            (look(&[], ok), look(&[9], ok), &[9]),
            (look(&[7], begun), look(&[], ended), &[]),
        ] {
            assert_eq!(
                before.proves_miss(&later),
                gap(days),
                "{before:?} {later:?}"
            );
        }
    }
}
