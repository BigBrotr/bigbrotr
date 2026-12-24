//! The denominators of the counts by month (docs/spec/statistics.md#coverage). Three of the tables that they read,
//! `coverage_month`, `relay_day` and `relay_span`, are steps of the day job.

use std::collections::BTreeMap;

use clickhouse::Row;
use serde::Deserialize;

use crate::calendar::Month;
use crate::lookup::{Door, LookupError};
use crate::{ch_error, config_log};

/// What a count of one `created_at` month was counted among.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Denominators {
    /// The canonical relays that collect read from the start of the month to the cut.
    pub relays_collected: u64,
    /// Those of them that could have held events of the month and whose sessions covered it.
    pub relays_covered: u64,
    /// The share of the covered relays, each weighted by its events of the 3 months before; `None`: they had none, or
    /// the share was not asked for.
    pub weighted_share: Option<f64>,
    pub low_coverage: bool,
}

/// A count by month: its month of `created_at` (YYYYMM) and its kind, `None` for a count with no kind.
pub type Count = (u32, Option<u16>);

#[derive(Row, Deserialize)]
struct Found {
    month: u32,
    any_kind: bool,
    kind: u16,
    relays_collected: u64,
    relays_covered: u64,
    weighted_share: Option<f64>,
    low_coverage: bool,
}

/// The denominators of `counts`, at most 5,000, which one parameter holds, at the cut `cut`: an insert day that
/// `relay_day` and `coverage_month` have closed. At a day before the last one of `coverage_month`, or while that table
/// has none, the coverage is computed from the sessions. One statement reads the relays, one the rest for all counts. A
/// count that is not in the result has a month outside the time window that the configuration asked for at the cut, or
/// a number that names no month from 1970 on.
pub async fn denominators(
    door: impl Into<Door<'_>>,
    counts: &[Count],
    cut: u16,
) -> Result<BTreeMap<Count, Denominators>, LookupError> {
    let months: Vec<u32> = counts.iter().map(|(month, _)| *month).collect();
    weighed(door, counts, &months, cut).await
}

/// `denominators` with the `weighted_share` of the months `weights` alone. The weights are the most of the cost: they
/// read `relay_day` from 3 months before the first of these months to the last one.
pub async fn weighed(
    door: impl Into<Door<'_>>,
    counts: &[Count],
    weights: &[u32],
    cut: u16,
) -> Result<BTreeMap<Count, Denominators>, LookupError> {
    let door = door.into();
    door.within(async {
        let asked = config_log::asked_at(&door.clickhouse(), cut).await?;
        let Some(asked) = asked else {
            return Ok(BTreeMap::new());
        };
        let of: Vec<(u32, bool, u16)> = counts
            .iter()
            .filter(|(month, _)| is_asked(*month, asked.since, cut))
            .map(|&(month, kind)| (month, kind.is_none(), kind.unwrap_or(0)))
            .collect();
        let Some(first) = of.iter().map(|(month, ..)| *month).min() else {
            return Ok(BTreeMap::new());
        };
        let read: Vec<(u32, String)> = door
            .clickhouse()
            .query(include_str!("../../sql/collected.sql"))
            .param("first", first)
            .param("T", cut)
            .fetch_all()
            .await
            .map_err(ch_error("read the collected relays"))?;
        let found: Vec<Found> = door
            .clickhouse()
            .query(include_str!("../../sql/denominators.sql"))
            .param("of", of)
            .param("weighed", weights)
            .param("read", read)
            .param("T", cut)
            .param("since", asked.since)
            .param("cfg_skipped", asked.skipped)
            .fetch_all()
            .await
            .map_err(ch_error("read the denominators of the months"))?;
        Ok(found
            .into_iter()
            .map(|f| {
                let count = (f.month, (!f.any_kind).then_some(f.kind));
                let of_count = Denominators {
                    relays_collected: f.relays_collected,
                    relays_covered: f.relays_covered,
                    weighted_share: f.weighted_share,
                    low_coverage: f.low_coverage,
                };
                (count, of_count)
            })
            .collect())
    })
    .await
}

/// True when history asked for a part of the month `month` (YYYYMM), from `since` (Unix seconds) to the end of the
/// insert day `cut`.
fn is_asked(month: u32, since: u64, cut: u16) -> bool {
    let is_month = month >= 197_001 && (1..=12).contains(&(month % 100));
    is_month && {
        let (month, end) = (Month::of_value(month), (u64::from(cut) + 1) * 86_400);
        month.start_s().max(since) < month.next().start_s().min(end)
    }
}
