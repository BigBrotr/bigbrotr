//! What the old reads give the frame of a question (`crate::question`): the statements of a request inside its budget, what
//! the configuration and maintain say, and the months without provenance. It goes with them.

use bigbrotr_core::doc::{CountOfAll, Sought, Source};
use bigbrotr_core::time::Date;
use bigbrotr_store::pg::rows::role_status::Role;
use bigbrotr_store::reading::Flow;
use clickhouse::{RowOwned, RowRead};

use super::frame::{Reads, first_off};
use crate::denominator::{month_name, month_of};
use crate::doors::{USE_SQL, refused, unread};
use crate::status::{COUNTING, field};
use crate::{Budget, Query, ReadError};

/// Names of `{…}` in a statement, each with its value as text.
pub(crate) type Params = [(&'static str, String)];

pub(crate) struct Door<'q>(Reads<'q>);

impl<'q> Door<'q> {
    pub(crate) fn new(q: &'q Query, budget: Budget) -> Door<'q> {
        Door(Reads::new(q, budget))
    }

    pub(crate) async fn rows<T: RowOwned + RowRead>(
        &self,
        what: &str,
        sql: &str,
        params: &Params,
    ) -> Result<Vec<T>, ReadError> {
        let params = params.iter().map(|(name, value)| (*name, value.as_str()));
        self.0.rows(what, sql, &params.collect::<Vec<_>>()).await
    }

    /// The rows of `sql` as they come.
    pub(crate) fn flow<T>(&self, what: &str, sql: &str, params: &Params) -> Flow<T> {
        let Budget {
            max_rows_to_read,
            max_time,
        } = self.0.rest.left();
        let log = format!("query {what}");
        let query = self
            .0
            .q
            .statement(sql, max_time, Some(max_rows_to_read), log);
        let query = params
            .iter()
            .fold(query, |query, (name, value)| query.param(name, value));
        query.flow()
    }

    /// The error of a `flow`.
    pub(crate) fn stopped(e: clickhouse::error::Error) -> ReadError {
        let e = unread("the rows of a file", e);
        refused(e, Sought::Relay, None, vec![USE_SQL.to_owned()])
    }

    /// The months from `first` to `last`, `YYYY-MM`, with an event that came without provenance up to the day `to`.
    pub(crate) async fn not_recorded(
        &self,
        (first, last): (Date, Date),
        to: Date,
    ) -> Result<Vec<String>, ReadError> {
        let day = |date: Date| u16::try_from(date.days()).unwrap_or(u16::MAX);
        let off = self.0.within(self.0.q.unrecorded_days(self.0.rest)).await?;
        let months = (month_of(day(first)), month_of(day(last)));
        let months = first_off(self.0, &off, months, day(to)).await?;
        Ok(months.into_keys().map(month_name).collect())
    }

    /// How far a count of all of `table` is, as maintain last said it.
    pub(crate) async fn counting(&self, table: &str) -> Result<Option<CountOfAll>, ReadError> {
        let coordination = self.0.q.coordination.lock().await;
        let roles = coordination
            .role_statuses()
            .await
            .map_err(ReadError::Store)?;
        let maintain = roles.iter().find(|row| row.role == Role::Maintain);
        let counting: Option<Vec<CountOfAll>> = maintain.and_then(|row| field(row, COUNTING));
        let mut counting = counting.into_iter().flatten();
        Ok(counting.find(|of| of.table == table))
    }

    /// Whether an event of one of `kinds`, or of any with none, can have come live.
    pub(crate) fn collects(&self, kinds: &[u16]) -> bool {
        self.0.q.collect.runs && !self.0.q.skips(kinds)
    }

    pub(crate) fn source(&self) -> &Source {
        self.0.q.source()
    }
}
