//! `stats replication`: the events of each month and kind by the relays that were seen holding them, from `replication`,
//! or by their content groups, from `replication_month`.

use std::collections::BTreeMap;

use bigbrotr_core::doc::{
    Cost, CountBy, Missing, NoParams, Question, Replication, ReplicationDoc, ReplicationFormat,
    ReplicationMeaning, StatsPage,
};

use clickhouse::Row;
use serde::Deserialize;

use super::ask::{Filter, Paging, Range, kinds};
use super::events::{Which, of_kinds};
use super::frame::{Frame, Origin, Reads, Start, Tables, bad, kept_months, of_months_and_kinds};
use crate::cost::costed;
use crate::denominator::month_name;
use crate::error::date;
use crate::{Budget, Query, ReadError};

pub(super) const SEEN: Tables = Tables {
    needed: &["replication"],
    daily: &["coverage_month", "relay_day"],
    monthly: &[],
    by_run: None,
    origin: Origin::Sightings,
};
const GROUPS: Tables = Tables {
    needed: &["replication_month"],
    daily: &["coverage_month", "relay_day"],
    monthly: &[],
    by_run: Some("month"),
    origin: Origin::Sightings,
};

#[derive(Clone, Debug)]
pub struct ReplicationAsk {
    pub range: Range,
    /// Empty: every kind.
    pub kinds: Vec<u16>,
    pub count_by: CountBy,
    /// An insert day, days since 1970-01-01; only with `SeenAtAnyTime`.
    pub as_of: Option<u16>,
}

impl Default for ReplicationAsk {
    fn default() -> ReplicationAsk {
        ReplicationAsk {
            range: Range::default(),
            kinds: Vec::new(),
            count_by: CountBy::SeenAtAnyTime,
            as_of: None,
        }
    }
}

/// The events of a month and kind by the relays, or the content groups, that held them.
#[derive(Row, Deserialize)]
struct Histogram {
    month: u32,
    kind: u16,
    buckets: Vec<(u32, u64)>,
    /// The last insert day in the rows.
    as_of: u16,
}

/// The events of each month and kind by the number of relays that held them, the oldest month first.
pub async fn replication(
    q: &Query,
    ask: &ReplicationAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<ReplicationDoc, ReadError> {
    costed(q, budget, async {
        ask.range.check()?;
        let kinds = kinds(&ask.kinds)?;
        let mut filter = Filter::default();
        filter.range(&ask.range);
        filter.kinds(&kinds);
        let (table, tables) = match ask.count_by {
            CountBy::SeenAtAnyTime => ("replication", &SEEN),
            CountBy::HeldAtLastAudit => {
                return Err(bad("count_by", "held_at_last_audit comes with v0.5"));
            }
            CountBy::ContentGroups => {
                filter.word("count_by content_groups".to_owned());
                filter.arg("--count-by", "content_groups");
                ("replication_month", &GROUPS)
            }
        };

        let r = Reads::new(q, budget);
        let question = Question::Replication(ask.count_by);
        let start = Start::Page(ask.as_of, page);
        let asked = (filter, &ask.range);
        let frame: Frame<2> = Frame::open(r, question, asked, tables, start).await?;
        let which = Which::Page(frame.key, frame.limit + 1);
        let read = async |which| histograms(r, ask.count_by, &frame, &kinds, which).await;
        let mut found = read(which).await?;
        let has_next = found.len() > frame.limit;
        found.truncate(frame.limit);
        let next = found.last().filter(|_| has_next);
        let next = next.map(|h| frame.next([h.month.into(), h.kind.into()]));
        // the first kind of the last month
        let last = if frame.is_part(has_next) {
            read(Which::Last).await?.first().map(|h| (h.month, h.kind))
        } else {
            let month = found.last().map(|h| h.month);
            let first = found.iter().find(|h| Some(h.month) == month);
            first.map(|h| (h.month, h.kind))
        };
        let page = found.iter().map(|h| (h.month, h.kind)).collect();
        let coverage = of_months_and_kinds(r, page, last, frame.day).await?;

        let runs: BTreeMap<u32, u16> = found.iter().map(|h| (h.month, h.as_of)).collect();
        let items = found.into_iter().filter_map(|h| {
            Replication::of(
                month_name(h.month),
                date(h.as_of.into()),
                h.kind,
                &h.buckets.into_iter().collect(),
            )
        });
        let mut missing = Missing::default();
        missing.0.extend(coverage.missing("coverage"));
        Ok(ReplicationDoc {
            format: ReplicationFormat::V1,
            meaning: ReplicationMeaning::Sentence,
            params: NoParams {},
            count_by: ask.count_by,
            not_recorded: frame.months_not_recorded(),
            items: frame.known(q, items.collect(), ("items", &kinds), &mut missing),
            coverage: coverage.months,
            missing,
            complete: frame.complete(),
            kept: kept_months(frame.kept(table, &runs)),
            citation: frame.citation(coverage.slot),
            page: StatsPage {
                next,
                plan: "stats.replication".to_owned(),
                cost: Cost::default(),
            },
        })
    })
    .await
}

/// The histograms of the months of `frame` and of `kinds`, by month and kind. A histogram comes whole, so no page cuts
/// one in two.
async fn histograms(
    r: Reads<'_>,
    count_by: CountBy,
    frame: &Frame<2>,
    kinds: &[u16],
    which: Which<2>,
) -> Result<Vec<Histogram>, ReadError> {
    let (from, to) = frame.months;
    let cut = frame.day;
    // the rows of `replication` are changes of a bucket, those of `replication_month` the slices of its month
    let (events, day, table, rows) = if count_by == CountBy::SeenAtAnyTime {
        (
            "toUInt64(sum(delta))",
            format!("toUInt16({cut})"),
            "replication FINAL",
            format!("ins <= {cut}"),
        )
    } else {
        (
            "sum(n)",
            "max(as_of)".to_owned(),
            "replication_month",
            "count_by = 'content_groups'".to_owned(),
        )
    };
    let (key, order, limit) = match which {
        Which::Page(Some([month, kind]), limit) => {
            let key = format!(" AND (month, kind) > ({month}, {kind})");
            (key, "month", limit)
        }
        Which::Page(None, limit) => (String::new(), "month", limit),
        Which::Last => (String::new(), "month DESC", 1),
    };
    let sql = format!(
        "SELECT month, kind, groupArray((k, events)) AS buckets, max(day) AS as_of FROM (\
           SELECT month, kind, k, {events} AS events, {day} AS day FROM bigbrotr.{table} \
           WHERE {rows} AND month BETWEEN {from} AND {to}{recorded}{of}{key} \
           GROUP BY month, kind, k HAVING events > 0) \
         GROUP BY month, kind ORDER BY {order}, kind LIMIT {limit}",
        recorded = frame.recorded("month"),
        of = of_kinds(kinds),
    );
    r.rows("relays per event by month and kind", &sql, &[])
        .await
}
