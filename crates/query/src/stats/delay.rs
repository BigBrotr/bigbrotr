//! `stats delay`: how long after `created_at` the events of each month and kind first arrived live, from `delay_first`
//! and, for all events of the month and kind, `kind_day`.

use std::collections::BTreeMap;

use bigbrotr_core::doc::{
    Delay, DelayMeaning, Denominator, Late, Missing, NoParams, Period, Question, StatsDelayDoc,
    StatsDelayFormat,
};

use super::ask::{Filter, Paging, Range, first_day, kinds};
use super::events::{PerGroup, Which, of_kinds, per_group};
use super::frame::{Frame, Origin, Reads, Start, Tables, bad};
use super::groups::Sort;
use crate::cost::answered;
use crate::denominator::{month_name, month_of};
use crate::error::date;
use crate::{Budget, Query, ReadError};

pub(super) const TABLES: Tables = Tables {
    needed: &["kind_day", "delay_first"],
    daily: &[],
    monthly: &[],
    by_run: None,
    origin: Origin::Sightings,
};

/// NIP-59 has its `created_at` set in the past, so the job counts no delay of it.
pub const GIFT_WRAP: u16 = 1059;

#[derive(Clone, Debug, Default)]
pub struct DelayAsk {
    pub range: Range,
    /// Empty: every kind but 1059, which is refused by name.
    pub kinds: Vec<u16>,
    /// An insert day, days since 1970-01-01.
    pub as_of: Option<u16>,
}

/// The delay of the first live arrival by month and kind, the oldest month first.
pub async fn delay(
    q: &Query,
    ask: &DelayAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<StatsDelayDoc, ReadError> {
    answered(q, (ask, page), budget, async {
        ask.range.check()?;
        let kinds = kinds(&ask.kinds)?;
        if kinds.contains(&GIFT_WRAP) {
            let reason = "1059 has no delay: a gift wrap is dated in the past on purpose (NIP-59)";
            return Err(bad("kinds", reason));
        }
        let mut filter = Filter::new(Period::Month);
        filter.range(&ask.range);
        filter.kinds(&kinds);

        let r = Reads::new(q, budget);
        let start = Start::Page(ask.as_of, page);
        let frame: Frame<2> = Frame::open(r, Question::Delay, filter, &TABLES, start).await?;
        let which = Which::Page(frame.key, frame.limit + 1);
        let start = "toStartOfMonth(day)";
        let days = (first_day(frame.months.0), first_day(frame.months.1));
        let of = format!(
            "{} AND kind != {GIFT_WRAP}{}",
            of_kinds(&kinds),
            frame.recorded("toYYYYMM(day)")
        );
        let (rows, of) = ((which, Sort::Start), ("kind", &*of));
        let mut found = per_group(r, (start, days), of, frame.day, rows).await?;
        let has_next = found.len() > frame.limit;
        found.truncate(frame.limit);
        let next = found.last().filter(|_| has_next);
        let next = next.map(|e| frame.next([e.start.into(), e.group.into()]));
        let mut histograms = histograms(r, &found, frame.day).await?;
        let live_days = live_days(r, &found, frame.day).await?;

        let items = found.iter().filter_map(|e| {
            let month = month_of(e.start);
            let histogram = histograms.remove(&(month, e.group)).unwrap_or_default();
            let live_from = live_days.iter().find(|day| **day >= e.start);
            let live_from = live_from.map(|day| date((*day).into()));
            Delay::of(month_name(month), e.group, e.events, &histogram, live_from)
        });
        let items = items.collect();
        let mut missing = Missing::default();
        let complete = frame.complete(&mut missing);
        let page = frame.page(next);
        Ok(StatsDelayDoc {
            format: StatsDelayFormat::V1,
            meaning: DelayMeaning::Sentence,
            params: NoParams {},
            range: frame.range(),
            not_recorded: frame.months_not_recorded(),
            items: frame.known(q, items, ("items", &kinds), &mut missing)?,
            skipped_kinds: q.skipped_of(&kinds),
            missing,
            complete,
            citation: frame.citation(Denominator::None),
            page,
        })
    })
    .await
}

/// The insert days up to `cut` on which an event had its first live arrival, in their order, from the first month of the
/// page `of` on. A day is of every kind: one that is rare says nothing of whether live ran.
async fn live_days(r: Reads<'_>, of: &[PerGroup], cut: u16) -> Result<Vec<u16>, ReadError> {
    let Some(first) = of.iter().map(|e| e.start).min() else {
        return Ok(Vec::new());
    };
    let sql = format!(
        "SELECT DISTINCT ins FROM bigbrotr.delay_first WHERE n > 0 AND ins BETWEEN {first} AND {cut} ORDER BY ins"
    );
    r.rows("the days with a live arrival", &sql, &[]).await
}

/// The events by bucket and class.
type Histogram = BTreeMap<(i8, Late), u64>;

/// The histograms of the months and kinds of the page `of`, at the end of the insert day `cut`.
async fn histograms(
    r: Reads<'_>,
    of: &[PerGroup],
    cut: u16,
) -> Result<BTreeMap<(u32, u16), Histogram>, ReadError> {
    if of.is_empty() {
        return Ok(BTreeMap::new());
    }
    let of: Vec<String> = of
        .iter()
        .map(|e| format!("({}, {})", month_of(e.start), e.group))
        .collect();
    let sql = format!(
        "SELECT month, kind, b, toUInt8(late) AS class, sum(n) AS events FROM bigbrotr.delay_first FINAL \
         WHERE (month, kind) IN ({}) AND ins <= {cut} GROUP BY month, kind, b, class HAVING events > 0",
        of.join(", ")
    );
    let rows: Vec<(u32, u16, i8, u8, u64)> = r.rows("delays by month and kind", &sql, &[]).await?;
    let mut histograms: BTreeMap<(u32, u16), Histogram> = BTreeMap::new();
    for (month, kind, b, class, events) in rows {
        let late = match class {
            0 => Late::No,
            1 => Late::Unclassified,
            2 => Late::Sync,
            _ => Late::Backdated,
        };
        let histogram = histograms.entry((month, kind)).or_default();
        histogram.insert((b, late), events);
    }
    Ok(histograms)
}
