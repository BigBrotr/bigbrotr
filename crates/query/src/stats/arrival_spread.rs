//! `stats arrival-spread`: the time between the first and the last live arrival of an event on distinct relays, by month,
//! kind and band of relays, from `arrival_spread`.

use std::collections::BTreeMap;

use bigbrotr_core::doc::{
    ArrivalSpread, ArrivalSpreadDoc, ArrivalSpreadFormat, ArrivalSpreadItem, ArrivalSpreadMeaning,
    KBand, Missing, MissingWord, NoParams, Period, Question,
};
use clickhouse::Row as ChRow;
use serde::Deserialize;

use super::ask::{Filter, Paging, Range, kinds};
use super::events::{of_kinds, one_period};
use super::frame::{Frame, Origin, Reads, Start, Tables};
use super::groups::Sort;
use super::months::{Row, broken, list, not_recorded};
use crate::cost::answered;
use crate::denominator::month_name;
use crate::error::date;
use crate::{Budget, Query, ReadError};

pub(super) const TABLES: Tables = Tables {
    needed: &["arrival_spread"],
    daily: &[],
    monthly: &[],
    by_run: None,
    origin: Origin::Sightings,
};
const VIEW: &str = "bb.arrival_spread";

#[derive(Clone, Debug, Default)]
pub struct ArrivalSpreadAsk {
    pub range: Range,
    /// Empty: every kind.
    pub kinds: Vec<u16>,
    pub sort: Sort,
    /// An insert day, days since 1970-01-01.
    pub as_of: Option<u16>,
}

/// The events of a month, kind and band by the bucket of their spread.
#[derive(ChRow, Deserialize)]
struct Band {
    month: u32,
    kind: u16,
    kb: u8,
    buckets: Vec<(i8, u64)>,
}

/// The insert day that brings the first rows: that of the first start of collect, and the 7 days in which its events may
/// arrive on other relays (docs/spec/statistics.md#arrival-spread). `None`: collect never started, or the day is closed
/// at `cut`.
pub(super) async fn first_day(r: Reads<'_>, cut: u16) -> Result<Option<u16>, ReadError> {
    const SQL: &str =
        "SELECT toUInt16(min(toDate(at, 'UTC'))) FROM bigbrotr.config_log HAVING count() > 0";
    let start: Vec<u16> = r.rows("the first start of collect", SQL, &[]).await?;
    let first = start.first().map(|day| day.saturating_add(8));
    Ok(first.filter(|first| *first > cut))
}

/// The arrival spread by month, kind and band, the oldest month first or the most events. A histogram comes whole, so no
/// page cuts one.
pub async fn arrival_spread(
    q: &Query,
    ask: &ArrivalSpreadAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<ArrivalSpreadDoc, ReadError> {
    answered(q, (ask, page), budget, async {
        ask.range.check()?;
        let kinds = kinds(&ask.kinds)?;
        let mut filter = Filter::new(Period::Month);
        filter.range(&ask.range);
        filter.kinds(&kinds);
        filter.sort(ask.sort);
        if ask.sort == Sort::Events {
            one_period(&ask.range, Period::Month)?;
        }

        let r = Reads::new(q, budget);
        let start = Start::Page(ask.as_of, page);
        let frame: Frame<3> =
            Frame::open(r, Question::ArrivalSpread, filter, &TABLES, start).await?;
        let (from, to) = frame.months;
        let (order, after) = match ask.sort {
            Sort::Start => (
                "month",
                frame.key.map(|[month, kind, kb]| {
                    format!("(month, kind, kb) > ({month}, {kind}, {kb})")
                }),
            ),
            Sort::Events => (
                "sum(events) DESC",
                frame.key.map(|[n, kind, kb]| {
                    format!(
                        "sum(events) < {n} OR sum(events) = {n} AND (kind, kb) > ({kind}, {kb})"
                    )
                }),
            ),
        };
        let sql = format!(
            "SELECT month, kind, kb, arraySort(groupArray((b, events))) AS buckets FROM (\
           SELECT month, kind, kb, b, sum(n) AS events FROM bigbrotr.arrival_spread FINAL \
           WHERE ins <= {cut} AND month BETWEEN {from} AND {to}{recorded}{of} \
           GROUP BY month, kind, kb, b HAVING events > 0) \
         GROUP BY month, kind, kb HAVING {after} ORDER BY {order}, kind, kb LIMIT {limit}",
            cut = frame.day,
            recorded = frame.recorded("month"),
            of = of_kinds(&kinds),
            after = after.as_deref().unwrap_or("true"),
            limit = frame.limit + 1,
        );
        let found: Vec<Band> = r
            .rows("arrival spread by month and kind", &sql, &[])
            .await?;
        let key = |b: &Band| {
            let first = match ask.sort {
                Sort::Start => b.month.into(),
                Sort::Events => b.buckets.iter().map(|(_, events)| events).sum(),
            };
            [first, b.kind.into(), b.kb.into()]
        };
        let (rows, next) = frame.with_unknown(&frame.not_recorded, found, usize::MAX, key);

        let item = |row| match row {
            Row::Unknown(month) => Ok(ArrivalSpreadItem::NotRecorded(not_recorded(month))),
            Row::Counted(Band {
                month,
                kind,
                kb,
                buckets,
            }) => {
                let band = KBand::try_from(kb)?;
                let histogram: BTreeMap<i8, u64> = buckets.into_iter().collect();
                let spread = ArrivalSpread::of(month_name(month), kind, band, &histogram)?;
                Ok(ArrivalSpreadItem::Counted(spread))
            }
        };
        let items = rows.into_iter().map(item).collect::<Result<Vec<_>, _>>();
        let items = items.map_err(broken(VIEW))?;
        let mut missing = Missing::default();
        let first_day = first_day(r, frame.day).await?;
        let mut items = frame.known(q, items, ("items", &kinds), &mut missing)?;
        if first_day.is_some() && items.as_ref().is_some_and(Vec::is_empty) {
            missing.0.push(("items".to_owned(), MissingWord::NotYet));
            items = None;
        }
        let params = NoParams {};
        let complete = frame.complete(&mut missing);
        let page = frame.page(next);
        Ok(ArrivalSpreadDoc {
            format: ArrivalSpreadFormat::V1,
            meaning: ArrivalSpreadMeaning::Sentence,
            params,
            range: frame.range(),
            items: list(VIEW, items)?,
            first_day: first_day.map(|day| date(day.into())),
            missing,
            complete,
            citation: frame.citation_with(&params)?,
            page,
        })
    })
    .await
}
