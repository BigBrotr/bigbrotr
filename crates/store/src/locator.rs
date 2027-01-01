//! What a miss in a locator proves (docs/spec/data.md#locators, docs/spec/statistics.md#rebuild, "Locators"). A
//! locator can lack the row of a stored event while a rebuild fills the table from empty, also one that stopped or
//! failed, and while the epoch that stored the event is open or in a journal of collect. A `Look` reads both signs, so no
//! reader knows one of them alone.
//!
//! One look proves nothing about a read beside it: a rebuild can end between a read and a later look, or empty the
//! table between an earlier look and the read. So a reader looks before it reads, and again when a row is missing
//! (`Look::proves_miss`). One that says of an id or an author that the record has nothing first asks `by_arrival` for the
//! epochs that its first look could not count on (`Look::unfinished`, `Look::proves_absence`).

use std::time::SystemTime;

use bigbrotr_core::{clock, unix_ms};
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
        Lists = "lists",
        Ids = "ids",
        Tags = "tags",
        ByTime = "by_time",
        ByAuthor = "by_author",
        ByArrival = "by_arrival",
    }
}

/// The locators that an epoch writes with its bodies (`lists`) and after them. `by_arrival` is written before them.
pub const LOCATORS: [Locator; 5] = [
    Locator::Lists,
    Locator::Ids,
    Locator::Tags,
    Locator::ByTime,
    Locator::ByAuthor,
];

/// The first `bytes` bytes of the pubkey or the id `of`, as the locators hold them: each statement that makes a short key
/// has it from here. `substring` gives a `String`, and a `FixedString` column that ends in a zero byte is not found among
/// those of a subquery: ClickHouse takes the zero off for `IN` and for `JOIN`. One key in 256 is such a one.
pub fn short_key(of: &str, bytes: u8) -> String {
    format!("toFixedString(substring({of}, 1, {bytes}), {bytes})")
}

/// The signs of one locator at one time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Look {
    pub locator: Locator,
    /// The epochs whose rows the locator can lack.
    unfinished: Unfinished,
    /// When it was taken, Unix ms.
    at_ms: i64,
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
        let at_ms = clock::now_ms();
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
            at_ms,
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

    /// The epochs whose rows a read since this look can have missed, a condition over the columns of `by_arrival`. That
    /// table names each body before it is stored.
    pub fn epochs(&self) -> String {
        let Unfinished {
            open,
            journaled,
            last,
        } = &self.unfinished;
        let numbers = open.iter().chain(journaled);
        let numbers: String = numbers.map(|n| format!("epoch = {n} OR ")).collect();
        format!("({numbers}epoch > {last})")
    }

    /// The statement that finds whether one of `epochs` has a body of `of`, a condition over the columns of `by_arrival`.
    pub fn unfinished(&self, of: &str) -> String {
        let epochs = self.epochs();
        format!("SELECT count() > 0 FROM bigbrotr.by_arrival WHERE {epochs} AND {of}")
    }

    /// `proves_miss`, for an answer that says that the record has none of what was asked, not even in an epoch that is not
    /// acknowledged. `found` is the answer of `unfinished`, read before `later`.
    pub fn proves_absence(&self, later: &Later, found: bool) -> Result<(), Incomplete> {
        self.proves_miss(&later.look)?;
        // The number of an epoch is a time before its first row. One that no look has seen yet has a later one than this look.
        let first = self.unfinished.open.first().unwrap_or(&self.at_ms);
        // A rebuild of this locator that ended after one of a journal has read its bodies: no insert of it ran any more.
        let rebuilt = self.rebuild.map_or(0, |(_, at)| unix_ms(at));
        let lost = |n: &i64| (rebuilt + 1..=later.emptied).contains(n);
        if found || *first <= later.emptied || self.unfinished.journaled.iter().any(lost) {
            return Err(Incomplete {
                locator: self.locator,
                progress: None,
            });
        }
        Ok(())
    }
}

/// A look after the reads of an answer that says that the record has none of what was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Later {
    look: Look,
    /// `rebuild::emptied`.
    emptied: i64,
}

impl Later {
    async fn take(pg: &Client, locator: Locator) -> Result<Later, Error> {
        let (look, emptied) = tokio::try_join!(Look::take(pg, locator), rebuild::emptied(pg))?;
        Ok(Later { look, emptied })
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

    pub(crate) async fn look_again(&self, locator: Locator) -> Result<Later, Error> {
        self.postgres_run(Again::Always, |pg| Later::take(pg, locator))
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

    pub async fn look_again(&self, locator: Locator) -> Result<Later, Error> {
        self.run(Again::Always, |pg| async move {
            let later = Later::take(&pg, locator).await;
            (pg, later)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::{Incomplete, Later, Locator, Look, State, Unfinished};

    /// A look after a rebuild that wrote its state at the second `at`.
    fn look(rebuild: Option<(State, u64)>) -> Look {
        Look {
            locator: Locator::Tags,
            unfinished: Unfinished {
                open: vec![7, 9],
                journaled: Vec::new(),
                last: 12,
            },
            at_ms: 13,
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

    // Property: the epochs that a look does not count on are those that were open, those of the journals and each later one.
    #[test]
    fn unfinished_epochs_are_the_open_and_the_later_ones() {
        let mut look = look(None);
        look.unfinished.journaled = vec![5];
        let sql = look.unfinished("id8 = 1");
        let end = "FROM bigbrotr.by_arrival WHERE (epoch = 7 OR epoch = 9 OR epoch = 5 OR epoch > 12) AND id8 = 1";
        assert!(sql.ends_with(end), "{sql}");
    }

    // Property: `by_arrival` proves that nothing is being stored while it has the rows of each epoch that a look does not
    // count on: it was last emptied before the oldest of them took its number, and before the look with none open. Source
    // of truth: docs/spec/data.md#locators; by hand.
    #[test]
    fn an_emptied_arrival_table_proves_no_absence() {
        let begun = Some((State::Rebuilding, 20));
        let later = |emptied| Later {
            look: look(None),
            emptied,
        };
        let mut none_open = look(None);
        none_open.unfinished.open.clear();
        for (before, last_safe) in [(look(None), 6), (none_open, 12)] {
            assert_eq!(before.proves_absence(&later(last_safe), false), Ok(()));
            for (emptied, found) in [
                (last_safe + 1, false),
                (i64::MAX, false),
                (last_safe, true),
                (0, true),
            ] {
                let lacks = before.proves_absence(&later(emptied), found).unwrap_err();
                assert_eq!(lacks.progress, None, "{emptied} {found}");
            }
        }
        // An epoch of a journal with no open number, so nothing of it still runs. After a restore, and after a rebuild of the
        // locator, it lacks nothing.
        for (rebuilt, emptied, stands) in [
            (None, 4_000, true),
            (None, 5_000, false),
            (Some((State::Ok, 4)), 6_000, false),
            (Some((State::Ok, 5)), 6_000, true),
        ] {
            let mut before = look(rebuilt);
            (before.unfinished.open, before.at_ms) = (Vec::new(), 13_000);
            before.unfinished.journaled = vec![5_000];
            let later = Later {
                look: before.clone(),
                emptied,
            };
            let got = before.proves_absence(&later, false);
            assert_eq!(got.is_ok(), stands, "{rebuilt:?} {emptied}");
        }
        let rebuilt = Later {
            look: look(begun),
            emptied: 0,
        };
        let lacks = look(None).proves_absence(&rebuilt, true).unwrap_err();
        assert_eq!(lacks.progress, Some(0));
    }
}
