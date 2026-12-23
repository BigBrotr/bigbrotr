//! The denominators of the counts by month (docs/spec/api.md#denominators). `coverage::denominators` of the store
//! computes them; the functions here give them as the documents print them. Every count of a month has those of its
//! month and kind, or, when it has no kind, those of its month, `low_coverage` with them, so no reader takes a month in
//! which many relays gave no history for a month with fewer events.

use bigbrotr_core::doc::{MonthCoverage, MonthKindCoverage, Sought};
use bigbrotr_store::coverage::{self, Denominators};

use crate::doors::{Rest, USE_SQL, refused};
use crate::error::date;
use crate::{Budget, Query, ReadError};

/// The denominators of the counts of the kind `kind` in the month `month` of `created_at` (YYYYMM) at the end of the
/// insert day `cut` (days since 1970-01-01), the `as_of` of the answer. While the job of `coverage_month` is behind
/// that day, they are those of its last day, as in `bb.replication`. `None`: history did not ask for the month at the
/// cut, so a count of it has no denominator.
pub async fn month(
    q: &Query,
    month: u32,
    kind: u16,
    cut: u16,
    budget: Budget,
) -> Result<Option<MonthKindCoverage>, ReadError> {
    let found = read(q, month, Some(kind), cut, budget).await?;
    Ok(found.map(|(month, d)| MonthKindCoverage {
        month,
        kind,
        relays_covered: d.relays_covered,
        relays_collected: d.relays_collected,
        weighted_share: d.weighted_share,
        low_coverage: d.low_coverage,
    }))
}

/// `month` for the counts with no kind (events per day, active authors, "on no other relay"): a relay covered the month
/// when it did for every kind that history asks for.
pub async fn month_kindless(
    q: &Query,
    month: u32,
    cut: u16,
    budget: Budget,
) -> Result<Option<MonthCoverage>, ReadError> {
    let found = read(q, month, None, cut, budget).await?;
    Ok(found.map(|(month, d)| MonthCoverage {
        month,
        relays_covered: d.relays_covered,
        relays_collected: d.relays_collected,
        weighted_share: d.weighted_share,
        low_coverage: d.low_coverage,
    }))
}

/// The name of the month, `YYYY-MM`, and its denominators.
async fn read(
    q: &Query,
    month: u32,
    kind: Option<u16>,
    cut: u16,
    budget: Budget,
) -> Result<Option<(String, Denominators)>, ReadError> {
    let Some(name) = name(month, cut) else {
        return Ok(None);
    };
    let (door, rest) = (q.door(budget), Rest::of(budget));
    let refused = |e| refused(e, Sought::Event, Some(budget), vec![USE_SQL.to_owned()]);
    let done =
        "SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'coverage_month'";
    let done: Vec<u16> = rest
        .within(q.read(done, "last day of coverage_month", rest))
        .await
        .map_err(refused)?;
    // With no closed day the table is empty, and the store reads the sessions up to any cut.
    let cut = match done.first() {
        Some(&done) if done > 0 => cut.min(done),
        _ => cut,
    };
    let found = coverage::denominators(door, month, kind, cut)
        .await
        .map_err(refused)?;
    Ok(found.map(|d| (name, d)))
}

/// `YYYY-MM` of the month YYYYMM; `None` for a number that names no month from 1970 on, and for a month after the
/// insert day `cut`.
fn name(month: u32, cut: u16) -> Option<String> {
    let last: String = date(cut.into()).split('-').take(2).collect();
    let is_month = (1..=12).contains(&(month % 100)) && month >= 197_001;
    (is_month && month <= last.parse().ok()?)
        .then(|| format!("{:04}-{:02}", month / 100, month % 100))
}
