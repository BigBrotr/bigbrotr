//! `stats no-holder-left`: the events that no audited holder still has, by month and kind, from `no_holder_left`.

use std::collections::BTreeMap;

use bigbrotr_core::doc::{
    Cost, Missing, NoHolderLeft, NoHolderLeftDoc, NoHolderLeftFields, NoHolderLeftFormat,
    NoHolderLeftItem, NoHolderLeftMeaning, NoParams, Question, StatsPage,
};
use clickhouse::Row as ChRow;
use serde::Deserialize;

use super::ask::{Filter, Paging, Range, unrestricted};
use super::events::of_kinds;
use super::frame::{Frame, Origin, Reads, Start, Tables, kept_months};
use super::months::{Row, broken, list, not_recorded};
use crate::cost::answered;
use crate::denominator::month_name;
use crate::error::date;
use crate::{Budget, Query, ReadError};

pub(super) const TABLES: Tables = Tables {
    needed: &["no_holder_left"],
    daily: &[],
    monthly: &[],
    by_run: Some("month"),
    origin: Origin::Sightings,
};
const VIEW: &str = "bb.no_holder_left";

#[derive(Clone, Debug, Default)]
pub struct NoHolderLeftAsk {
    pub range: Range,
    /// Empty: every kind but the restricted ones, which are refused by name: no audit marks one gone.
    pub kinds: Vec<u16>,
    /// An insert day: refused, as the table keeps only its last state.
    pub as_of: Option<u16>,
}

/// The events of one month and kind.
#[derive(ChRow, Deserialize)]
struct Holders {
    month: u32,
    kind: u16,
    events: u64,
    none_left: u64,
    caused: u64,
    not_audited: u64,
    /// The insert day of the run that counted the month.
    run: u16,
}

/// The events that no audited holder still has, the oldest month first, then by kind.
pub async fn no_holder_left(
    q: &Query,
    ask: &NoHolderLeftAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<NoHolderLeftDoc, ReadError> {
    answered(q, (ask, page), budget, async {
    ask.range.check()?;
    let kinds = unrestricted(&ask.kinds)?;
    let mut filter = Filter::default();
    filter.range(&ask.range);
    filter.kinds(&kinds);

    let r = Reads::new(q, budget);
    let start = Start::Page(ask.as_of, page);
    let asked = (filter, &ask.range);
    let frame: Frame<2> = Frame::open(r, Question::NoHolderLeft, asked, &TABLES, start).await?;
    let (from, to) = frame.months;
    let after = frame
        .key
        .map(|[month, kind]| format!(" AND (month, kind) > ({month}, {kind})"));
    let sql = format!(
        "SELECT month, kind, sum(h.events) AS events, sum(h.none_left) AS none_left, sum(h.caused) AS caused, \
                sum(h.not_audited) AS not_audited, max(h.as_of) AS run \
         FROM bigbrotr.no_holder_left AS h WHERE month BETWEEN {from} AND {to}{recorded}{of}{after} \
         GROUP BY month, kind ORDER BY month, kind LIMIT {limit}",
        recorded = frame.recorded("month"),
        of = of_kinds(&kinds),
        after = after.unwrap_or_default(),
        limit = frame.limit + 1,
    );
    let found: Vec<Holders> = r.rows("events with no holder left", &sql, &[]).await?;
    let key = |h: &Holders| [h.month.into(), h.kind.into()];
    let (rows, next) = frame.with_not_recorded(found, usize::MAX, key);

    let mut runs = BTreeMap::new();
    let item = |row: Row<Holders>| match row {
        Row::NotRecorded(month) => Ok(NoHolderLeftItem::NotRecorded(not_recorded(month))),
        Row::Counted(h) => {
            runs.insert(h.month, h.run);
            NoHolderLeft::try_from(NoHolderLeftFields {
                month: month_name(h.month),
                as_of: date(h.run.into()),
                kind: h.kind,
                events: h.events,
                none_left: h.none_left,
                caused: h.caused,
                not_audited: h.not_audited,
                missing: Missing::default(),
            })
            .map(NoHolderLeftItem::Counted)
        }
    };
    let items = rows.into_iter().map(item).collect::<Result<Vec<_>, _>>();
    let items = items.map_err(broken(VIEW))?;
    let mut missing = Missing::default();
    let items = frame.known(q, items, ("items", &kinds), &mut missing);
    let params = NoParams {};
    Ok(NoHolderLeftDoc {
        format: NoHolderLeftFormat::V1,
        meaning: NoHolderLeftMeaning::Sentence,
        params,
        items: list(VIEW, items)?,
        missing,
        complete: frame.complete(),
        kept: kept_months(frame.kept("no_holder_left", &runs)),
        citation: frame.citation_with(&params)?,
        page: StatsPage {
            next,
            plan: "stats.no_holder_left".to_owned(),
                cost: Cost::default(),
        },
    })
    })
    .await
}
