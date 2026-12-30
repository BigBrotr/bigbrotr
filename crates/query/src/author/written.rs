//! Where the events of an author are, and how many each month has (docs/spec/api.md#author-months): `events` holds a key in
//! the parts of every month, so a read of one author that names no month opens all of them for the few that have a row. The
//! months are used only where they are known to be all. `by_author` gets the rows of an epoch after `events` has them, so
//! those of the epochs that it can lack come from `by_arrival`, which is written before `events`.

use bigbrotr_core::doc::{MissingWord, MonthEvents};
use bigbrotr_store::locator::{Locator, Look};
use bigbrotr_store::lookup::LookupError;
use clickhouse::{Row, RowOwned, RowRead};
use serde::Deserialize;

use super::Author;
use crate::denominator::month_name;
use crate::presence::DELETION;

/// The month of `created_at`, as a number.
const MONTH: &str = "toYYYYMM(toDateTime(least(created_at, 4294967295), 'UTC')) AS month";

/// A month of `created_at` with an event of the author.
#[derive(Debug, Row, Deserialize)]
struct InMonth {
    month: u32,
    /// With a request to delete among them.
    has_deletion: bool,
}

/// The months of the author, `None` where they are not known: `by_author` can lack rows, or has more than the request
/// reads.
#[derive(Debug)]
pub(super) struct Written(Option<Vec<InMonth>>);

impl Author<'_> {
    /// Read once, in the first half of the time that is left: each read does without it, and then opens every month.
    pub(super) async fn written(&self) -> Result<&Written, LookupError> {
        self.written.get_or_try_init(|| self.months_read()).await
    }

    async fn months_read(&self) -> Result<Written, LookupError> {
        // before the read: an epoch that is acknowledged later is read twice, and none is left out
        let before = self.look().await?;
        let months = self.whole(&before, &self.months_sql(&before)).await?;
        Ok(Written(months.ok()))
    }

    /// The events per month, or why they are not known: of a key that has other kinds, without those of the one-time kinds.
    /// The window goes through the rows in the order of the key, so a copy that no merge took yet stands behind its event, and
    /// it holds none of them, however many the author has. `FINAL` would read the partition of the hidden events too, and
    /// the cost would tell a visitor of them (docs/spec/api.md#restricted-cost).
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
            "SELECT {MONTH}, countIf(is_first) AS events FROM ( \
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

    /// The rows of `sql`, a read of `by_author` since the look `before`, in half of the time that is left.
    async fn whole<T: RowOwned + RowRead>(
        &self,
        before: &Look,
        sql: &str,
    ) -> Result<Result<Vec<T>, MissingWord>, LookupError> {
        let rest = self.rest.half();
        let read = async {
            let rows = self.q.read(sql, "months of the author", rest).await?;
            let later = self.q.look_again(Locator::ByAuthor).await?;
            let is_whole = before.proves_absence(&later, false).is_ok();
            Ok(is_whole.then_some(rows).ok_or(MissingWord::NotMeasured))
        };
        match rest.within(read).await {
            Err(e) if e.limit().is_some() => Ok(Err(MissingWord::OverBudget)),
            read => read,
        }
    }

    /// The months alone, not the number of the events: with no `FINAL` the read takes two columns that are small, and an
    /// author with 2.2 million events costs about what one with ten does. The first four bytes of a key can be those of
    /// another one, so a row of `by_arrival` can name a month too many.
    fn months_sql(&self, before: &Look) -> String {
        let pk8 = &self.pk8;
        format!(
            "SELECT {MONTH}, toBool(max(kind = {DELETION})) AS has_deletion \
             FROM (SELECT created_at, kind FROM bigbrotr.by_author WHERE pk8 = {pk8} \
                   UNION ALL SELECT created_at, kind FROM bigbrotr.by_arrival \
                   WHERE {} AND pk4 = substring({pk8}, 1, 4)) \
             GROUP BY month ORDER BY month",
            before.epochs()
        )
    }
}

impl Written {
    /// The condition of a read of `events` that keeps the months with an event of the author.
    pub(super) fn in_months(&self) -> String {
        self.partitions(|_| true)
    }

    /// Those with a request of the author to delete an event.
    pub(super) fn with_deletions(&self) -> String {
        self.partitions(|row| row.has_deletion)
    }

    fn partitions(&self, has: impl Fn(&InMonth) -> bool) -> String {
        let Some(rows) = &self.0 else {
            return String::new();
        };
        // the partitions of `events`: one for all months before 2020 and one for those from 2040 on
        let partition = |row: &InMonth| match row.month {
            ..202_001 => 0,
            204_001.. => 1,
            month => month,
        };
        let mut of: Vec<u32> = rows.iter().filter(|row| has(row)).map(partition).collect();
        of.dedup();
        let of: Vec<String> = of.iter().map(|p| format!("'{p}'")).collect();
        match of.join(", ") {
            none if none.is_empty() => " AND 0".to_owned(),
            of => format!(" AND _partition_id IN ({of})"),
        }
    }
}
