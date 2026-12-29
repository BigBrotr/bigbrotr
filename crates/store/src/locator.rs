//! What a miss in a locator proves (docs/spec/data.md#locators, docs/spec/statistics.md#rebuild, "Locators"). A
//! locator can lack the row of a stored event while a rebuild fills the table from empty, also one that stopped or
//! failed, and while the epoch that stored the event is not acknowledged. A `Look` reads both signs, so no reader knows
//! one of them alone.
//!
//! One look proves nothing about a read beside it: a rebuild can end between a read and a later look, or empty the
//! table between an earlier look and the read. So a reader looks before it reads, and again when a row is missing
//! (`Look::proves_miss`). One that says of an id or an author that the record has nothing then asks `by_arrival` for the
//! epochs that the first look could not count on (`Look::unfinished`).

use std::time::SystemTime;

use tokio_postgres::Client;

use crate::coordination::Coordination;
use crate::ops::rebuild;
use crate::pg::Again;
use crate::pg::rows::derived::{self, State};
use crate::pg::rows::open_epoch::{self, Unfinished};
use crate::pg::rows::{job, text_enum};
use crate::{Error, Store};

text_enum! {
    /// The tables that find an event by something other than its key, made from `events`.
    Locator {
        IdIndex = "id_index",
        Tags = "tags",
        ByTime = "by_time",
        ByAuthor = "by_author",
        ByArrival = "by_arrival",
    }
}

/// The locators that an epoch writes after its bodies. `by_arrival` is written before them.
pub const LOCATORS: [Locator; 4] = [
    Locator::IdIndex,
    Locator::Tags,
    Locator::ByTime,
    Locator::ByAuthor,
];

/// The signs of one locator at one time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Look {
    pub locator: Locator,
    /// The epochs whose rows the locator can lack.
    unfinished: Unfinished,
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
    /// How much of its rebuild is done, in percent of the months; `None`: no rebuild of it runs, and what the read missed
    /// is in an epoch that is not acknowledged yet.
    pub progress: Option<u8>,
}

impl Look {
    /// The signs of `locator` now, for a caller with a session of its own.
    pub async fn take(pg: &Client, locator: Locator) -> Result<Look, Error> {
        // one trip for the two: `tokio-postgres` sends them in a pipeline
        let (unfinished, row) = tokio::try_join!(
            open_epoch::unfinished(pg),
            derived::get(pg, locator.as_str())
        )?;
        let progress = match &row {
            Some(row) if row.state != State::Ok => rebuild::progress(pg, locator).await?,
            _ => 0,
        };
        Ok(Look {
            locator,
            unfinished,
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

    /// `Err` when a rebuild has not filled the locator at this look.
    pub fn complete(&self) -> Result<(), Incomplete> {
        match self.rebuild {
            None | Some((State::Ok, _)) => Ok(()),
            Some(_) => Err(Incomplete {
                locator: self.locator,
                progress: Some(self.progress),
            }),
        }
    }

    /// Whether a row that a read between this look and the `later` one missed is the row of no event of an acknowledged
    /// epoch: `Ok` when the locator was complete at both looks, and between them no rebuild ran and no week of
    /// `by_arrival` went.
    pub fn proves_miss(&self, later: &Look) -> Result<(), Incomplete> {
        self.complete()?;
        later.complete()?;
        if (self.rebuild, self.gone) == (later.rebuild, later.gone) {
            return Ok(());
        }
        Err(Incomplete {
            locator: self.locator,
            progress: Some(0),
        })
    }

    /// The statement that finds whether an epoch whose rows a read since this look can have missed has a body of `of`, a
    /// condition over the columns of `by_arrival`. That table names each body before it is stored, so what it does not
    /// have there is not stored. A rebuild of it empties it first, and the rows of the epochs that were open then come back
    /// at its end: for the first minute, and as long as one of them is open, every body can be there.
    pub fn unfinished(&self, of: &str) -> String {
        let Unfinished { open, last } = &self.unfinished;
        let first = open.first().unwrap_or(last);
        let open: String = open.iter().map(|n| format!("epoch = {n} OR ")).collect();
        format!(
            "SELECT count() > 0 OR assumeNotNull((SELECT argMax(state, updated) IN ('rebuilding', 'failed') \
               AND max(updated) + INTERVAL 1 MINUTE >= fromUnixTimestamp64Milli(toInt64({first})) \
               FROM bigbrotr.derived_state WHERE tbl = 'by_arrival')) \
             FROM bigbrotr.by_arrival WHERE ({open}epoch > {last}) AND {of}"
        )
    }

    /// The answer when `by_arrival` has what the read missed.
    pub fn arrives(&self) -> Incomplete {
        Incomplete {
            locator: self.locator,
            progress: None,
        }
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
    /// The signs of `locator` now.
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

    /// The signs of `locator` now.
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

    use super::{Incomplete, Locator, Look, State, Unfinished};

    /// A look after a rebuild that wrote its state at the second `at`.
    fn look(rebuild: Option<(State, u64)>) -> Look {
        Look {
            locator: Locator::Tags,
            unfinished: Unfinished {
                open: vec![7, 9],
                last: 12,
            },
            rebuild: rebuild.map(|(state, at)| (state, UNIX_EPOCH + Duration::from_secs(at))),
            progress: 0,
            gone: None,
        }
    }

    // Property: a miss stands only between two looks at a complete locator that no rebuild touched. Each other pair is a
    // read that could meet a table with a gap: a rebuild at one of the looks (it began, or it ended, between them), and a
    // whole rebuild between them, the first one of the table too. Source of truth: the order of a rebuild in
    // docs/spec/statistics.md#rebuild, `rebuilding` before the table is emptied and `ok` after its last row, each with a
    // new time, by hand.
    #[test]
    fn a_miss_stands_between_two_equal_looks() {
        let (ok, begun) = (Some((State::Ok, 10)), Some((State::Rebuilding, 20)));
        let ended = Some((State::Ok, 30));
        for state in [None, ok] {
            assert_eq!(look(state).proves_miss(&look(state)), Ok(()));
        }
        let failed = Some((State::Failed, 30));
        for (before, later) in [
            (failed, failed),
            (ok, begun),
            (begun, begun),
            (begun, ended),
            (ok, ended),
            (None, ended),
        ] {
            let gap = Err(Incomplete {
                locator: Locator::Tags,
                progress: Some(0),
            });
            let (before, later) = (look(before), look(later));
            assert_eq!(before.proves_miss(&later), gap, "{before:?} {later:?}");
        }
    }

    // Property: the epochs that a look does not count on are those that were open and each later one. Source of truth: by
    // hand.
    #[test]
    fn unfinished_epochs_are_the_open_and_the_later_ones() {
        let sql = look(None).unfinished("id8 = 1");
        let end =
            "FROM bigbrotr.by_arrival WHERE (epoch = 7 OR epoch = 9 OR epoch > 12) AND id8 = 1";
        assert!(sql.ends_with(end), "{sql}");
    }
}
