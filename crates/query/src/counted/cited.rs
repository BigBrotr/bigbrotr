//! What the nights counted of the events that most pubkeys cited, day by day: the first 1,000 of each day, and of each way to cite.

use bigbrotr_core::EventId;
use bigbrotr_core::num;
use bigbrotr_pages::shape::{Count, OverTime};
use clickhouse::Row;
use serde::Deserialize;

use super::{Night, Number, over_months, summed};
use crate::ReadError;
use crate::reader::Reader;

/// So many events of a day are counted.
const OF_A_DAY: usize = 1_000;
const CITED: Count = Count::new("most_cited", "Pubkeys, the most cited event");

/// The ways to cite, each a column of the count; the first one is any of them.
pub(crate) const WAYS: [&str; 6] = [
    "pubkeys",
    "replies",
    "reactions",
    "reposts",
    "quotes",
    "zaps",
];

#[derive(Row, Deserialize)]
struct Cited {
    event_id: EventId,
    n: u64,
}

impl Night {
    /// The events that most pubkeys cited on its last day, by `way`, one of `WAYS`, with the number of these pubkeys.
    pub(crate) async fn cited(
        &self,
        way: &'static str,
        db: Reader<'_>,
    ) -> Result<Vec<(EventId, u64)>, ReadError> {
        let sql = format!(
            "SELECT event_id, toUInt64(sum({way})) AS n FROM bigbrotr.cited_day WHERE day = {} AND {} \
             GROUP BY event_id HAVING sum({way}) > 0 ORDER BY n DESC, event_id LIMIT {OF_A_DAY}",
            self.newest.day,
            self.all()
        );
        let rows: Vec<Cited> = db.rows("the most cited events", &sql).await?;
        Ok(rows.iter().map(|one| (one.event_id, one.n)).collect())
    }

    /// How many pubkeys cited the most cited event of each month on one day.
    pub(crate) async fn most_cited_over_time(
        &self,
        way: &'static str,
        db: Reader<'_>,
    ) -> Result<OverTime, ReadError> {
        let sql = format!(
            "SELECT month, max(n) FROM (SELECT month, day, event_id, toUInt64(greatest(sum({way}), 0)) AS n \
                                        FROM bigbrotr.cited_day WHERE {} GROUP BY month, day, event_id) \
             GROUP BY month HAVING max(n) > 0",
            self.all()
        );
        let months: Vec<(u32, u64)> = db.rows("the most cited event of a month", &sql).await?;
        let number: Number = |sum| Some(num::float(sum.events));
        Ok(over_months(
            self.day(),
            &summed(months.into_iter()),
            &[(CITED, number)],
        ))
    }
}
