//! The denominators of a count by month (docs/spec/statistics.md#coverage). The tables that they read are steps of the
//! day job.

use clickhouse::Row;
use serde::Deserialize;

use super::run::{self, Job};
use super::{config, sql};
use crate::Error;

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

/// The denominators of the month `month` (YYYYMM) for one kind, `None` for a count with no kind, at the cut `cut`: an
/// insert day that `coverage_month` holds, or an earlier one, computed from the sessions again. `None`: the month is
/// outside the time window that the configuration asked for at the cut.
pub async fn denominators(
    job: Job<'_>,
    month: u32,
    kind: Option<u16>,
    cut: u16,
) -> Result<Option<Denominators>, Error> {
    const FILE: &str = "denominators";
    let Some(asked) = config::at(job, cut).await? else {
        return Ok(None);
    };
    let params = [
        ("month", month.into()),
        ("any", kind.is_none().into()),
        ("kind", kind.unwrap_or(0).into()),
        ("cut", cut.into()),
        ("since", asked.since.into()),
        ("skipped", asked.skipped.into()),
    ];
    let rows = run::rows(job, sql::load(FILE)?, &params, FILE).await?;
    Ok(rows.first().copied())
}
