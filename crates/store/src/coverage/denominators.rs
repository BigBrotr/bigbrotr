//! The denominators of a count by month (docs/spec/statistics.md#coverage). Two of the tables that they read,
//! `coverage_month` and `relay_day`, are steps of the day job.

use clickhouse::Row;
use serde::Deserialize;

use crate::{Error, Store, ch_error};

/// What a count of one `created_at` month was counted among.
#[derive(Clone, Copy, Debug, PartialEq, Row, Deserialize)]
pub struct Denominators {
    /// The canonical relays that collect read from the start of the month to the cut.
    pub relays_collected: u64,
    /// Those of them that could have held events of the month and whose sessions covered it.
    pub relays_covered: u64,
    /// The share of the covered relays, each weighted by its events of the 3 months before; `None`: they had none.
    pub weighted_ratio: Option<f64>,
    pub low_coverage: bool,
}

impl Store {
    /// The denominators of the month `month` (YYYYMM) for one kind, `None` for a count with no kind, at the cut `cut`:
    /// an insert day that `coverage_month` holds, or an earlier one, computed from the sessions again. `None`: the
    /// month is outside the time window that the configuration asked for at the cut.
    pub async fn denominators(
        &self,
        month: u32,
        kind: Option<u16>,
        cut: u16,
    ) -> Result<Option<Denominators>, Error> {
        let Some(asked) = self.asked_at(cut).await? else {
            return Ok(None);
        };
        self.clickhouse()
            .query(include_str!("../../sql/denominators.sql"))
            .param("M", month)
            .param("any", kind.is_none())
            .param("K", kind.unwrap_or(0))
            .param("T", cut)
            .param("since", asked.since)
            .param("cfg_skipped", asked.skipped)
            .fetch_optional()
            .await
            .map_err(ch_error("read the denominators of a month"))
    }
}
