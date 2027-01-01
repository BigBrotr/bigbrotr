//! What the nights counted of sets of relays, of the events of the last full month: the relays that together have most, what is
//! only with one company or software, and the copies when mirrors count as one. A large record is counted on a sample
//! (`Night::one_in`), so a number of events is multiplied by it, and a share is as it stands.

use bigbrotr_core::num;
use bigbrotr_pages::shape::Counts;
use clickhouse::Row;
use serde::Deserialize;

use super::{Night, copies_apart};
use crate::ReadError;
use crate::reader::Reader;

/// How many relays have together each share of the events of a month that was asked for, in that order.
#[derive(Debug, Row, Deserialize)]
pub(crate) struct ForMost {
    /// As 202101.
    pub(crate) month: u32,
    pub(crate) relays: Vec<u64>,
}

/// What is found with one company, country, software or operator.
#[derive(Debug, Row, Deserialize)]
pub(crate) struct Group {
    /// `company`, `as_number`, `country`, `software` or `operator`; empty for all events.
    pub(crate) property: String,
    /// The software in lower case without its version, the AS number without "AS".
    pub(crate) value: String,
    pub(crate) events: u64,
    /// Of these, those on no relay outside the group.
    pub(crate) alone: u64,
    /// The events of each full month that a night counted.
    pub(crate) months: Vec<(u32, u64)>,
}

impl Night {
    /// How many relays have together each of `shares` of the events that are on a relay that is online, by month.
    pub(crate) async fn relays_for<const N: usize>(
        &self,
        shares: [f64; N],
        db: Reader<'_>,
    ) -> Result<Vec<ForMost>, ReadError> {
        let needed = shares.map(|share| format!("toUInt64(countIf(before < {share} * total))"));
        let sql = format!(
            "SELECT month, [{}] AS relays FROM ( \
               SELECT month, sum(n) OVER (PARTITION BY month ORDER BY place ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) - n AS before, \
                      sum(n) OVER (PARTITION BY month) AS total \
               FROM (SELECT month, place, sum(events) AS n FROM bigbrotr.relays_for_most WHERE {} GROUP BY month, place HAVING n > 0)) \
             GROUP BY month ORDER BY month",
            needed.join(", "),
            self.all()
        );
        db.rows("the relays for most events", &sql).await
    }

    /// The first relays of them, each with the events of the sample that it adds to those before it, the sum of all, and how many
    /// relays there are. Relay 0 has the last few events together: it is in the sum and is no relay.
    pub(crate) async fn first_for_most(
        &self,
        first: usize,
        db: Reader<'_>,
    ) -> Result<(Vec<(u32, u64)>, u64, u64), ReadError> {
        let sql = format!(
            "SELECT relay_id, toUInt64(sum(events)) AS n, toUInt64(sum(n) OVER ()), countIf(relay_id != 0) OVER () FROM bigbrotr.relays_for_most \
             WHERE {} AND month = {} GROUP BY place, relay_id HAVING n > 0 ORDER BY place LIMIT {first}",
            self.all(),
            self.full_month()
        );
        let rows: Vec<(u32, u64, u64, u64)> = db.rows("the first relays for most", &sql).await?;
        let (events, relays) = rows.first().map_or((0, 0), |row| (row.2, row.3));
        let rows = rows.into_iter().filter(|(relay, ..)| *relay != 0);
        Ok((
            rows.map(|(relay, n, ..)| (relay, n)).collect(),
            events,
            relays,
        ))
    }

    /// The groups of the last full month, and what each had in the months before it; the one with an empty property has all events.
    pub(crate) async fn groups(&self, db: Reader<'_>) -> Result<Vec<Group>, ReadError> {
        let sql = format!(
            "SELECT of AS property, value, maxIf(n, month = {full}) AS events, maxIf(only, month = {full}) AS alone, groupArray((month, n)) AS months FROM ( \
               SELECT month, toString(property) AS of, value, toUInt64(sum(events)) AS n, toUInt64(greatest(sum(alone), 0)) AS only \
               FROM bigbrotr.group_month WHERE {} GROUP BY month, of, value HAVING sum(events) > 0) \
             GROUP BY of, value HAVING events > 0 ORDER BY alone DESC, of, value",
            self.all(),
            full = self.full_month()
        );
        db.rows("the groups of relays", &sql).await
    }

    /// The share of the events of each month that is only with one company, the one with the most of them.
    pub(crate) async fn only_with_one_company(
        &self,
        db: Reader<'_>,
    ) -> Result<Vec<(u32, f64)>, ReadError> {
        let sql = format!(
            "SELECT month, toUInt64(maxIf(only, of = 'company')), toUInt64(maxIf(n, of = '')) FROM ( \
               SELECT month, toString(property) AS of, value, sum(events) AS n, greatest(sum(alone), 0) AS only \
               FROM bigbrotr.group_month WHERE {} AND property IN ('', 'company') GROUP BY month, of, value HAVING n > 0) \
             GROUP BY month HAVING countIf(of = 'company') > 0 AND countIf(of = '') > 0 ORDER BY month",
            self.all()
        );
        let rows: Vec<(u32, u64, u64)> = db.rows("the largest company", &sql).await?;
        let share = |(month, only, all)| (month, num::float(only) / num::float(all));
        Ok(rows.into_iter().map(share).collect())
    }

    /// The events of the last full month by their relays, where relays with nearly the same events count as one; `None`: no
    /// night counted this.
    pub(crate) async fn mirrors_as_one(&self, db: Reader<'_>) -> Result<Option<Counts>, ReadError> {
        let sql = format!(
            "SELECT copies, toUInt64(sum(events)) * {} FROM bigbrotr.copies_apart WHERE {} AND month = {} \
             GROUP BY copies HAVING sum(events) > 0 ORDER BY copies",
            self.one_in(),
            self.all(),
            self.full_month()
        );
        let rows: Vec<(u32, u64)> = db.rows("copies without mirrors", &sql).await?;
        Ok((!rows.is_empty()).then(|| copies_apart(&rows, self.one_in())))
    }
}
