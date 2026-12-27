//! `stats deletions`: the deletion (NIP-09) and vanish (NIP-62) requests of each month, from `kind_day`, and what the
//! requests of all months ask for, as the job counted it once at the end of the day of the answer, from `deletion_log`.

use bigbrotr_core::doc::{
    Compare, CompareParams, Cost, Deletions, DeletionsDoc, DeletionsFormat, DeletionsMeaning,
    DeletionsThen, Denominator, Marked, Missing, MissingWord, Period, Question, StatsPage, Targets,
};
use bigbrotr_core::num::float;
use clickhouse::Row;
use serde::Deserialize;

use super::ask::{Filter, Paging, Range};
use super::compare::{Comparison, Value, covered};
use super::events::{PerGroup, Which, of_kinds, others, others_of, per_group};
use super::frame::{Frame, Origin, Reads, Start, Tables, of_months};
use super::groups::Sort;
use crate::cost::costed;
use crate::denominator::{month_name, month_of};
use crate::presence::{DELETION, Periods, VANISH};
use crate::{Budget, Query, ReadError};

/// The kinds of the requests.
pub(super) const KINDS: [u16; 2] = [DELETION, VANISH];

/// What the job counted of the requests after each insert day.
pub(super) const LOG: &str = "deletion_log";

pub(super) const TABLES: Tables = Tables {
    needed: &["kind_day"],
    daily: &[LOG],
    monthly: &[],
    by_run: None,
    origin: Origin::Record,
};

/// With `compare` the answer has the coverage of its months.
const COMPARED: Tables = Tables {
    daily: &[LOG, "coverage_month", "relay_day"],
    ..TABLES
};

#[derive(Clone, Debug, Default)]
pub struct DeletionsAsk {
    pub range: Range,
    pub compare: Option<Compare>,
    /// An insert day, days since 1970-01-01.
    pub as_of: Option<u16>,
}

/// The requests of each month, the oldest first, and what all requests ask for.
pub async fn deletions(
    q: &Query,
    ask: &DeletionsAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<DeletionsDoc, ReadError> {
    costed(q, budget, async {
        ask.range.check()?;
        let mut filter = Filter::default();
        filter.range(&ask.range);
        filter.compare(ask.compare);
        let comparison = Comparison::of(ask.compare, Period::Month);
        let tables = comparison.map_or(&TABLES, |_| &COMPARED);

        let r = Reads::new(q, budget);
        let start = Start::Page(ask.as_of, page);
        let asked = (filter, &ask.range);
        let frame: Frame<2> = Frame::open(r, Question::Deletions, asked, tables, start).await?;
        let days = ask.range.days(frame.day);
        let which = Which::Page(frame.key, frame.limit + 1);
        let month = "toStartOfMonth(day)";
        let of = ("kind", &*of_kinds(&KINDS));
        let mut found = per_group(r, (month, days), of, frame.day, (which, Sort::Start)).await?;
        let has_next = found.len() > frame.limit;
        found.truncate(frame.limit);
        let next = found.last().filter(|_| has_next);
        let next = next.map(|e| frame.next([e.start.into(), e.group.into()]));

        let keys = others_of(comparison, &found);
        let others = others(r, &keys, month, of, frame.day).await?;
        let starts = found
            .iter()
            .map(|e| e.start)
            .filter(|_| comparison.is_some());
        let starts = starts.chain(keys.iter().map(|(start, _)| *start));
        let coverage = of_months(r, starts.map(month_of).collect(), None, frame.day).await?;

        let mut missing = Missing::default();
        missing.0.extend(coverage.missing("coverage"));
        let periods = r.rows("levels of the periods", Periods::SQL, &[]).await?;
        let periods = q.periods_of(periods).await?;
        let unknown = KINDS.iter().find(|k| !q.has_requests(**k, &periods));
        let unknown = unknown.map(|k| q.not_known(*k));
        let counted = match unknown {
            None => counted(r, frame.day, periods.requests_from()).await?,
            Some(_) => None,
        };
        if counted.is_none() {
            // The log has the newest day, so its row is from before a raise or a removal, and the job writes it again after the
            // rebuild. An older day was counted before it too, or the job closed it together with a later one.
            let is_newest = frame.day == frame.newest;
            let word = unknown.or(frame.left_out(LOG)).unwrap_or(if is_newest {
                MissingWord::NotYet
            } else {
                MissingWord::NotKeptPerInsertDay
            });
            missing
                .0
                .extend(["targets", "marked"].map(|field| (field.to_owned(), word)));
        }
        let (targets, marked) = counted.unzip();

        let value = |e: &PerGroup| Value {
            of: float(e.events),
            as_of: frame.day,
        };
        let then = others.iter().map(|e| {
            let then = DeletionsThen {
                month: month_name(month_of(e.start)),
                requests: e.events,
            };
            ((e.start, e.group), (value(e), then))
        });
        let then = then.collect();
        let items = found.iter().map(|e| Deletions {
            month: month_name(month_of(e.start)),
            kind: e.group,
            requests: e.events,
            against: comparison.map(|c| {
                let covered = |start| covered(&coverage.months, start);
                c.against(((e.start, e.group), value(e)), &then, covered)
            }),
        });
        Ok(DeletionsDoc {
            format: DeletionsFormat::V1,
            meaning: DeletionsMeaning::Sentence,
            params: CompareParams {
                compare: ask.compare,
            },
            targets,
            marked,
            items: frame.known(q, items.collect(), ("items", &KINDS), &mut missing),
            coverage: comparison.map(|_| coverage.months),
            missing,
            complete: frame.complete(),
            citation: frame.citation(Denominator::None),
            page: StatsPage {
                next,
                plan: "stats.deletions".to_owned(),
                cost: Cost::default(),
            },
        })
    })
    .await
}

/// A row of the log.
#[derive(Row, Deserialize)]
struct Counted {
    ids_stored: u64,
    ids_not_stored: u64,
    coordinates: u64,
    vanish_requests: u64,
    marked_by_id: u64,
    marked_by_coordinate: u64,
    marked_by_vanish: u64,
}

/// The numbers of the insert day `day`, counted at `from` or later: a raise of the requests brings targets that an older
/// row does not have, and it can have those of an import that was removed. Only the row of the newest day is written
/// again.
async fn counted(
    r: Reads<'_>,
    day: u16,
    from: i64,
) -> Result<Option<(Targets, Marked)>, ReadError> {
    let sql = format!(
        "SELECT ids_stored, ids_not_stored, coordinates, vanish_requests, \
                marked_by_id, marked_by_coordinate, marked_by_vanish \
         FROM bigbrotr.{LOG} WHERE insert_day = toDate({day}) AND at >= fromUnixTimestamp64Milli({from}) \
         ORDER BY at DESC LIMIT 1"
    );
    let found: Vec<Counted> = r.rows("targets of the requests", &sql, &[]).await?;
    Ok(found.into_iter().next().map(|row| {
        let targets = Targets {
            id: row.ids_stored,
            id_not_stored: row.ids_not_stored,
            coordinate: row.coordinates,
            vanish: row.vanish_requests,
        };
        let marked = Marked {
            deletion_requested_by_id: row.marked_by_id,
            deletion_requested_by_coordinate: row.marked_by_coordinate,
            vanish_requested: row.marked_by_vanish,
        };
        (targets, marked)
    }))
}
