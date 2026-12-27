//! `stats arrival-spread`: the time between the first and the last live arrival of an event on distinct relays, by month,
//! kind and band of relays, from `arrival_spread`.

use std::collections::BTreeMap;

use bigbrotr_core::doc::{
    ArrivalSpread, ArrivalSpreadDoc, ArrivalSpreadFormat, ArrivalSpreadItem, ArrivalSpreadMeaning,
    Cost, KBand, Missing, NoParams, Question, StatsPage,
};
use clickhouse::Row as ChRow;
use serde::Deserialize;

use super::ask::{Filter, Paging, Range, kinds};
use super::events::of_kinds;
use super::frame::{Frame, Origin, Reads, Start, Tables};
use super::months::{Row, broken, list, not_recorded};
use crate::cost::answered;
use crate::denominator::month_name;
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

/// The arrival spread by month, kind and band, the oldest month first. A histogram comes whole, so no page cuts one.
pub async fn arrival_spread(
    q: &Query,
    ask: &ArrivalSpreadAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<ArrivalSpreadDoc, ReadError> {
    answered(q, (ask, page), budget, async {
        ask.range.check()?;
        let kinds = kinds(&ask.kinds)?;
        let mut filter = Filter::default();
        filter.range(&ask.range);
        filter.kinds(&kinds);

        let r = Reads::new(q, budget);
        let start = Start::Page(ask.as_of, page);
        let asked = (filter, &ask.range);
        let frame: Frame<3> =
            Frame::open(r, Question::ArrivalSpread, asked, &TABLES, start).await?;
        let (from, to) = frame.months;
        let after = frame
            .key
            .map(|[month, kind, kb]| format!(" AND (month, kind, kb) > ({month}, {kind}, {kb})"));
        let sql = format!(
            "SELECT month, kind, kb, arraySort(groupArray((b, events))) AS buckets FROM (\
           SELECT month, kind, kb, b, sum(n) AS events FROM bigbrotr.arrival_spread FINAL \
           WHERE ins <= {cut} AND month BETWEEN {from} AND {to}{recorded}{of}{after} \
           GROUP BY month, kind, kb, b HAVING events > 0) \
         GROUP BY month, kind, kb ORDER BY month, kind, kb LIMIT {limit}",
            cut = frame.day,
            recorded = frame.recorded("month"),
            of = of_kinds(&kinds),
            after = after.unwrap_or_default(),
            limit = frame.limit + 1,
        );
        let found: Vec<Band> = r
            .rows("arrival spread by month and kind", &sql, &[])
            .await?;
        let key = |b: &Band| [b.month.into(), b.kind.into(), b.kb.into()];
        let (rows, next) = frame.with_not_recorded(found, usize::MAX, key);

        let item = |row| match row {
            Row::NotRecorded(month) => Ok(ArrivalSpreadItem::NotRecorded(not_recorded(month))),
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
        let items = frame.known(q, items, ("items", &kinds), &mut missing);
        let params = NoParams {};
        Ok(ArrivalSpreadDoc {
            format: ArrivalSpreadFormat::V1,
            meaning: ArrivalSpreadMeaning::Sentence,
            params,
            items: list(VIEW, items)?,
            missing,
            complete: frame.complete(),
            citation: frame.citation_with(&params)?,
            page: StatsPage {
                next,
                plan: "stats.arrival_spread".to_owned(),
                cost: Cost::default(),
            },
        })
    })
    .await
}
