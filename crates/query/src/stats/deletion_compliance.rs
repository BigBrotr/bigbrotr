//! `stats deletion-compliance`: what the relays that received a deletion request did with its targets, by month of the
//! target, relay and kind, from `deletion_compliance`.

use std::collections::BTreeMap;

use bigbrotr_core::doc::{
    DeletionCompliance, DeletionComplianceDoc, DeletionComplianceFields, DeletionComplianceFormat,
    DeletionComplianceItem, DeletionComplianceMeaning, Missing, MissingWord, NoParams, Period,
    Question,
};
use bigbrotr_core::url::RelayUrl;
use bigbrotr_store::periods::Periods;
use clickhouse::Row as ChRow;
use serde::Deserialize;

use super::ask::{Filter, Paging, Range, unrestricted};
use super::deletions::KINDS as REQUESTS;
use super::events::{of_kinds, one_period};
use super::frame::{Frame, OF_PAIRS, Origin, Reads, Start, Tables, canonical, kept_months};
use super::groups::Sort;
use super::months::{Row, broken, list, not_recorded};
use super::place::{ADDRESSES, after_relay, urls};
use super::relay::{and_relay, is_collected};
use crate::cost::answered;
use crate::denominator::month_name;
use crate::error::date;
use crate::{Budget, Query, ReadError};

pub(super) const TABLES: Tables = Tables {
    needed: &["deletion_compliance"],
    daily: &[],
    monthly: &[],
    by_run: Some(OF_PAIRS),
    origin: Origin::Sightings,
};
const VIEW: &str = "bb.deletion_compliance";

#[derive(Clone, Debug, Default)]
pub struct DeletionComplianceAsk {
    /// Of the months of the targets.
    pub range: Range,
    pub relay: Option<RelayUrl>,
    /// Of the targets; empty: every kind but the restricted ones, which are refused by name: no check asks for one.
    pub kinds: Vec<u16>,
    pub sort: Sort,
    /// An insert day: refused, as the table keeps only its last state.
    pub as_of: Option<u16>,
}

/// The targets of one month and kind that a relay held when the request reached it.
#[derive(ChRow, Deserialize)]
struct Targets {
    month: u32,
    relay: u32,
    url: String,
    kind: u16,
    told: u64,
    still_served: u64,
    still_announced: u64,
    removed: u64,
    /// The insert day of the run that counted the month.
    run: u16,
    /// A spot check had asked the relay for a deleted target by then.
    is_checked: bool,
}

/// What each relay did with the targets, the oldest month first or the most targets, then by relay and kind.
pub async fn deletion_compliance(
    q: &Query,
    ask: &DeletionComplianceAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<DeletionComplianceDoc, ReadError> {
    answered(q, (ask, page), budget, async {
        ask.range.check()?;
        let kinds = unrestricted(&ask.kinds)?;
        let mut filter = Filter::new(Period::Month);
        filter.range(&ask.range);
        if let Some(url) = &ask.relay {
            filter.relay("relay", url);
        }
        filter.kinds(&kinds);
        filter.sort(ask.sort);
        if ask.sort == Sort::Events {
            one_period(&ask.range, Period::Month)?;
        }

        let r = Reads::new(q, budget);
        let start = Start::Page(ask.as_of, page);
        let question = Question::DeletionCompliance;
        let mut frame: Frame<3> = Frame::open(r, question, filter, &TABLES, start).await?;
        let relay = match &ask.relay {
            Some(url) => Some(canonical(r, url).await?.0),
            None => None,
        };
        let of = format!("{}{}", of_kinds(&kinds), and_relay(relay));
        let found = targets(r, &frame, &of, ask.sort).await?;
        if let Some(id) = relay.filter(|_| found.is_empty()) {
            frame.is_collected = is_collected(r, id).await?;
        }
        let key = |t: &Targets| {
            let first = match ask.sort {
                Sort::Start => t.month.into(),
                Sort::Events => t.told,
            };
            [first, t.relay.into(), t.kind.into()]
        };
        let (rows, next) = frame.with_unknown(&frame.not_recorded, found, usize::MAX, key);

        let mut runs = BTreeMap::new();
        let item = |row: Row<Targets>| match row {
            Row::Unknown(month) => Ok(DeletionComplianceItem::NotRecorded(not_recorded(month))),
            Row::Counted(t) => {
                runs.insert(t.month, t.run);
                let is_measured = t.is_checked || t.still_served > 0;
                let word = (!is_measured).then_some(MissingWord::NotMeasured);
                let missing = word.map(|word| ("still_served".to_owned(), word));
                let said = t.still_served + t.still_announced + t.removed;
                DeletionCompliance::try_from(DeletionComplianceFields {
                    month: month_name(t.month),
                    as_of: date(t.run.into()),
                    relay: t.url,
                    kind: t.kind,
                    told: t.told,
                    still_served: is_measured.then_some(t.still_served),
                    still_announced: t.still_announced,
                    removed: t.removed,
                    unknown: t.told.saturating_sub(said),
                    missing: Missing(missing.into_iter().collect()),
                })
                .map(DeletionComplianceItem::Counted)
            }
        };
        let items = rows.into_iter().map(item).collect::<Result<Vec<_>, _>>();
        let items = items.map_err(broken(VIEW))?;
        let mut missing = Missing::default();
        // a request with no tags names no target, and with none stored there is none, whatever its kind: that none is
        // found says nothing then, and the targets of the other requests stand
        let unknown = unknown(q, &r.periods().await?).filter(|_| items.is_empty());
        let items = match unknown {
            Some(word) => {
                missing.0.push(("items".to_owned(), word));
                None
            }
            None => frame.known(q, items, ("items", &kinds), &mut missing)?,
        };
        let params = NoParams {};
        let complete = frame.complete(&mut missing);
        let page = frame.page(next);
        Ok(q.give(DeletionComplianceDoc {
            format: DeletionComplianceFormat::V1,
            meaning: DeletionComplianceMeaning::Sentence,
            params,
            range: frame.range(),
            items: list(VIEW, items)?,
            missing,
            complete,
            kept: kept_months(frame.kept("deletion_compliance", &runs)),
            citation: frame.citation_with(&params)?,
            page,
        }))
    })
    .await
}

/// Why the targets of the requests are not known.
pub(super) fn unknown(q: &Query, periods: &Periods) -> Option<MissingWord> {
    REQUESTS
        .iter()
        .find_map(|kind| q.knows_requests(*kind, periods).err())
}

/// The rows of the page of `frame` that the condition `of` takes, and one more when others follow.
async fn targets(
    r: Reads<'_>,
    frame: &Frame<3>,
    of: &str,
    sort: Sort,
) -> Result<Vec<Targets>, ReadError> {
    let (from, to) = frame.months;
    let (first, order) = match sort {
        Sort::Start => ("t.month", "t.month"),
        Sort::Events => ("t.told", "t.told DESC"),
    };
    let after = after_relay(r, sort, (first, "t.kind"), frame.key).await?;
    let sql = format!(
        "SELECT t.month AS month, t.relay AS relay, u.url AS url, t.kind AS kind, t.told AS told, t.served AS still_served, \
                t.announced AS still_announced, t.gone AS removed, t.run AS run, \
                toBool(c.first > 0 AND c.first <= t.run) AS is_checked \
         FROM (SELECT month, relay, kind, sum(told) AS told, sum(still_served) AS served, \
                      sum(still_announced) AS announced, sum(removed) AS gone, max(as_of) AS run \
               FROM bigbrotr.deletion_compliance WHERE month BETWEEN {from} AND {to}{recorded}{of} \
               GROUP BY month, relay, kind) AS t \
         INNER JOIN {urls} AS u ON u.id = t.relay \
         LEFT JOIN (SELECT a.canonical AS canonical, min(i.first) AS first \
                    FROM (SELECT relay, min(ins) AS first FROM bigbrotr.id_checks WHERE claim = 'deleted_target' \
                          GROUP BY relay) AS i \
                    INNER JOIN {ADDRESSES} AS a ON a.id = i.relay GROUP BY a.canonical) AS c ON c.canonical = t.relay \
         {condition} ORDER BY {order}, u.place, t.kind LIMIT {limit}",
        recorded = frame.recorded("month"),
        urls = urls(),
        condition = after.condition,
        limit = frame.limit + 1,
    );
    r.rows("targets of deletion requests", &sql, &after.params())
        .await
}
