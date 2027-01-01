//! Where the events of an author are, and how many each month has (docs/spec/api.md#author-months): `events` holds a key in
//! the parts of every partition, so a read of one author that names none opens all of them for the few that have a row. The
//! partitions are used only where they are known to be all. `by_author` gets the rows of an epoch after `events` has them, so
//! those of the epochs that it can lack come from `by_arrival`, which is written before `events`.

use std::collections::BTreeSet;

use bigbrotr_core::Kind;
use bigbrotr_core::doc::{MissingWord, MonthEvents};
use bigbrotr_core::policy::STANDING;
use bigbrotr_store::locator::{Locator, Look};
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::partition::{any_of, partition};
use clickhouse::{Row, RowOwned, RowRead};
use serde::Deserialize;

use super::Author;
use crate::coverage::month_name;

/// The month of `created_at`, as a number.
const MONTH: &str = "toYYYYMM(toDateTime(least(created_at, 4294967295), 'UTC'))";

/// One of the events of the author in a partition.
#[derive(Debug, Row, Deserialize)]
struct One {
    of_kind: u16,
    at: u64,
}

/// The partitions of `events` that have an event of the author, `None` where they are not known: `by_author` can lack
/// rows, or has more than the request reads.
#[derive(Debug)]
pub(super) struct Written(Option<BTreeSet<u32>>);

impl Author<'_> {
    /// Read once, in the first half of the time that is left: each read does without it, and then opens every month.
    pub(super) async fn written(&self) -> Result<&Written, LookupError> {
        self.written.get_or_try_init(|| self.partitions()).await
    }

    async fn partitions(&self) -> Result<Written, LookupError> {
        // before the read: an epoch that is acknowledged later is read twice, and none is left out
        let before = self.look().await?;
        let sql = self.one_of_each(&before);
        let ones: Result<Vec<One>, _> = self.whole(&before, &sql).await?;
        let partition = |one: One| partition(Kind(one.of_kind), one.at);
        let held = ones.ok().map(|ones| ones.into_iter().map(partition));
        Ok(Written(held.map(Iterator::collect)))
    }

    /// The events per month, or why they are not known: of a key that has other kinds, without those of the one-time kinds.
    /// The window goes through the rows in the order of the key, so a copy that no merge took yet stands behind its event, and
    /// it holds none of them, however many the author has.
    pub(super) async fn months(
        &self,
        one_time_key: bool,
    ) -> Result<Result<Vec<MonthEvents>, MissingWord>, LookupError> {
        let before = self.look().await?;
        let of = match one_time_key {
            true => "",
            false => " AND kind NOT IN bigbrotr.one_time_kinds",
        };
        let sql = format!(
            "SELECT {MONTH} AS month, countIf(is_first) AS events FROM ( \
               SELECT created_at, (created_at, kind, id8) != lagInFrame((created_at, kind, id8)) OVER ( \
                 PARTITION BY pk8 ORDER BY created_at, kind, id8 ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS is_first \
               FROM bigbrotr.by_author WHERE pk8 = {}{of}) \
             GROUP BY month ORDER BY month",
            self.pk8
        );
        let rows: Result<Vec<(u32, u64)>, MissingWord> = self.whole(&before, &sql).await?;
        let of = |(month, events)| MonthEvents {
            month: month_name(month),
            events,
        };
        Ok(rows.map(|rows| rows.into_iter().map(of).collect()))
    }

    /// The rows of `sql`, a read of `by_author` since the look `before`.
    async fn whole<T: RowOwned + RowRead>(
        &self,
        before: &Look,
        sql: &str,
    ) -> Result<Result<Vec<T>, MissingWord>, LookupError> {
        let read = self.rest.extra(async |rest| {
            let rows = self.q.read(sql, "months of the author", rest).await?;
            let later = self.q.look_again(Locator::ByAuthor).await?;
            let is_whole = before.proves_absence(&later, false).is_ok();
            Ok(is_whole.then_some(rows).ok_or(MissingWord::NotMeasured))
        });
        read.await.map(Result::flatten)
    }

    /// One event for each month, and one for each month of the kinds with a partition of their own; not the number of the
    /// events: with no `FINAL` the read takes two columns that are small, and an author with 2.2 million events costs about
    /// what one with ten does. The first four bytes of a key can be those of another one, so a row of `by_arrival` can name
    /// a partition too many.
    fn one_of_each(&self, before: &Look) -> String {
        let pk8 = &self.pk8;
        let standing = STANDING.map(|kind| kind.0.to_string()).join(", ");
        format!(
            "SELECT any(kind) AS of_kind, any(created_at) AS at \
             FROM (SELECT created_at, kind FROM bigbrotr.by_author WHERE pk8 = {pk8} \
                   UNION ALL SELECT created_at, kind FROM bigbrotr.by_arrival \
                   WHERE {} AND pk4 = substring({pk8}, 1, 4)) \
             GROUP BY kind IN ({standing}), {MONTH}",
            before.epochs()
        )
    }
}

impl Written {
    /// The condition of a read of `events` that keeps the partitions with an event of the author.
    pub(super) fn here(&self) -> String {
        match &self.0 {
            None => String::new(),
            Some(none) if none.is_empty() => " AND 0".to_owned(),
            Some(held) => format!(" AND {}", any_of(held.iter().copied())),
        }
    }
}
