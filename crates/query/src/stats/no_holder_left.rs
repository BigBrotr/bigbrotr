//! `stats no-holder-left`: the events that no audited holder still has, by month and kind, from `no_holder_left`.

use std::collections::BTreeMap;

use bigbrotr_core::doc::{
    Missing, NoHolderLeft, NoHolderLeftDoc, NoHolderLeftFormat, NoHolderLeftMeaning, NoParams,
    Period, Question,
};
use clickhouse::Row as ChRow;
use serde::Deserialize;

use super::ask::{Filter, Paging, Range, unrestricted};
use super::deletion_compliance::unknown;
use super::events::{of_kinds, one_period};
use super::frame::{Frame, OF_PAIRS, Origin, Reads, Start, Tables, kept_months};
use super::groups::Sort;
use crate::cost::answered;
use crate::denominator::month_name;
use crate::error::date;
use crate::{Budget, Query, ReadError};

pub(super) const TABLES: Tables = Tables {
    needed: &["no_holder_left"],
    daily: &[],
    monthly: &[],
    by_run: Some(OF_PAIRS),
    origin: Origin::Sightings,
};

#[derive(Clone, Debug, Default)]
pub struct NoHolderLeftAsk {
    pub range: Range,
    /// Empty: every kind but the restricted ones, which are refused by name: no audit marks one gone.
    pub kinds: Vec<u16>,
    pub sort: Sort,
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

/// The events that no audited holder still has, the oldest month first or the most events, then by kind.
pub async fn no_holder_left(
    q: &Query,
    ask: &NoHolderLeftAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<NoHolderLeftDoc, ReadError> {
    answered(q, (ask, page), budget, async {
    ask.range.check()?;
    let kinds = unrestricted(&ask.kinds)?;
    let mut filter = Filter::new(Period::Month);
    filter.range(&ask.range);
    filter.kinds(&kinds);
    filter.sort(ask.sort);
    if ask.sort == Sort::Events {
        one_period(&ask.range, Period::Month)?;
    }

    let r = Reads::new(q, budget);
    let start = Start::Page(ask.as_of, page);
    let frame: Frame<2> = Frame::open(r, Question::NoHolderLeft, filter, &TABLES, start).await?;
    let (from, to) = frame.months;
    let (after, behind, order) = match (frame.key, ask.sort) {
        (None, Sort::Start) => (String::new(), String::new(), "month"),
        (None, Sort::Events) => (String::new(), String::new(), "events DESC"),
        (Some([month, kind]), Sort::Start) => {
            let after = format!(" AND (month, kind) > ({month}, {kind})");
            (after, String::new(), "month")
        }
        (Some([n, kind]), Sort::Events) => {
            let behind = format!(" HAVING events < {n} OR events = {n} AND kind > {kind}");
            (String::new(), behind, "events DESC")
        }
    };
    let sql = format!(
        "SELECT month, kind, sum(h.events) AS events, sum(h.none_left) AS none_left, sum(h.caused) AS caused, \
                sum(h.not_audited) AS not_audited, max(h.as_of) AS run \
         FROM bigbrotr.no_holder_left AS h WHERE month BETWEEN {from} AND {to}{recorded}{of}{after} \
         GROUP BY month, kind{behind} ORDER BY {order}, kind LIMIT {limit}",
        recorded = frame.recorded("month"),
        of = of_kinds(&kinds),
        limit = frame.limit + 1,
    );
    let mut found: Vec<Holders> = r.rows("events with no holder left", &sql, &[]).await?;
    let has_next = found.len() > frame.limit;
    found.truncate(frame.limit);
    let next = found.last().filter(|_| has_next);
    let next = next.map(|h| {
        let first = match ask.sort {
            Sort::Start => h.month.into(),
            Sort::Events => h.events,
        };
        frame.next([first, h.kind.into()])
    });

    let runs: BTreeMap<u32, u16> = found.iter().map(|h| (h.month, h.run)).collect();
    let item = |h: Holders| NoHolderLeft {
        month: month_name(h.month),
        as_of: date(h.run.into()),
        kind: h.kind,
        events: h.events,
        none_left: h.none_left,
        caused: h.caused,
        not_audited: h.not_audited,
    };
    let items = found.into_iter().map(item).collect();
    let mut missing = Missing::default();
    let items = match unknown(q, &r.periods().await?) {
        Some(word) => {
            missing.0.push(("items".to_owned(), word));
            None
        }
        None => frame.known(q, items, ("items", &kinds), &mut missing)?,
    };
    let params = NoParams {};
    let complete = frame.complete(&mut missing);
    let page = frame.page(next.filter(|_| items.is_some()));
    Ok(NoHolderLeftDoc {
        format: NoHolderLeftFormat::V1,
        meaning: NoHolderLeftMeaning::Sentence,
        params,
        range: frame.range(),
        not_recorded: frame.months_not_recorded(),
        items,
        missing,
        complete,
        kept: kept_months(frame.kept("no_holder_left", &runs)),
        citation: frame.citation_with(&params)?,
        page,
    })
    })
    .await
}
