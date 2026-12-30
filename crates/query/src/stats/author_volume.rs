//! `stats author-volume`: the authors of each month and group of kinds, and how the events are spread over them, from
//! `author_volume_month`.

use std::collections::BTreeMap;

use bigbrotr_core::doc::{
    AuthorVolume, AuthorVolumeDoc, AuthorVolumeFormat, AuthorVolumeMeaning, AuthorVolumeNumbers,
    AuthorVolumeThen, By, ByParams, Compare, Missing, Period, Question, VolumeBucket, top_shares,
};
use bigbrotr_core::kinds::ONE_TIME_KEY;
use bigbrotr_core::num::float;
use clickhouse::Row;
use serde::Deserialize;

use super::ask::{Filter, Paging, Range, first_day};
use super::compare::{Comparison, Value, covered, ends, is_one_of};
use super::events::{Which, one_period};
use super::frame::{ByRun, Frame, Origin, Reads, Start, Tables, bad, kept_months, of_months};
use super::groups::{Groups, GroupsAsk, Sort, among, families, nips, place_of};
use crate::cost::answered;
use crate::denominator::{month_name, month_of};
use crate::error::date;
use crate::{Budget, Query, ReadError};

pub(super) const TABLES: Tables = Tables {
    needed: &["author_volume_month"],
    daily: &["coverage_month", "relay_day"],
    monthly: &[],
    by_run: Some(ByRun {
        month: "toYYYYMM(month)",
        fed_by: "kind_day",
        fed_month: "if(kind IN bigbrotr.one_time_kinds, 0, toYYYYMM(day))",
    }),
    origin: Origin::Record,
};

#[derive(Clone, Debug, Default)]
pub struct AuthorVolumeAsk {
    pub range: Range,
    /// With `kinds` or `family` only `by=kind`: the table has no count of the authors of a chosen set of kinds.
    pub groups: GroupsAsk,
    pub sort: Sort,
    pub compare: Option<Compare>,
    /// An insert day: refused, as the table keeps only its last state.
    pub as_of: Option<u16>,
}

/// The authors of one group in one month.
#[derive(Row, Deserialize)]
struct Volume {
    month: u32,
    /// `Groups::group`.
    g: u16,
    authors: u64,
    events: u64,
    in_no_other: u64,
    top: Vec<u64>,
    /// The bucket, its authors and their events.
    buckets: Vec<(u8, u64, u64)>,
}

impl Volume {
    fn numbers(&self) -> Option<AuthorVolumeNumbers> {
        let [top10_share, top100_share, top1000_share] = top_shares(&self.top, self.events)?;
        let bucket =
            |(b, authors, events): &(u8, u64, u64)| VolumeBucket::of(*b, *authors, *events);
        Some(AuthorVolumeNumbers {
            authors: self.authors,
            events: self.events,
            in_no_other: self.in_no_other,
            top10_share,
            top100_share,
            top1000_share,
            buckets: self.buckets.iter().map(bucket).collect::<Option<_>>()?,
        })
    }
}

/// The authors of each month and group of kinds.
pub async fn author_volume(
    q: &Query,
    ask: &AuthorVolumeAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<AuthorVolumeDoc, ReadError> {
    answered(q, (ask, page), budget, async {
        ask.range.check()?;
        let groups = Groups::read(&ask.groups)?;
        let some = [
            ("kinds", !groups.kinds.is_empty()),
            ("family", !groups.families.is_empty()),
        ];
        if let Some((field, _)) = some.iter().find(|(_, some)| *some && groups.by != By::Kind) {
            let reason = "it needs by=kind: the authors of a set of kinds are not counted together";
            return Err(bad(field, reason));
        }
        if ask.sort == Sort::Events {
            one_period(&ask.range, Period::Month)?;
        }
        let mut filter = Filter::new(Period::Month);
        filter.range(&ask.range);
        groups.cite(&mut filter, ask.sort);
        filter.compare(ask.compare);

        let r = Reads::new(q, budget);
        let start = Start::Page(ask.as_of, page);
        let frame: Frame<2> =
            Frame::open(r, Question::AuthorVolume, filter, &TABLES, start).await?;
        let read = async |which| volumes(r, &frame, &groups, (which, ask.sort)).await;
        let mut found = read(Which::Page(frame.key, frame.limit + 1)).await?;
        let has_next = found.len() > frame.limit;
        found.truncate(frame.limit);
        let next = found.last().filter(|_| has_next);
        let next = next.map(|v| {
            let first = match ask.sort {
                Sort::Start => v.month.into(),
                Sort::Events => v.events,
            };
            frame.next([first, v.g.into()])
        });
        let last = if frame.is_part(has_next) {
            read(Which::Last).await?.first().map(|v| v.month)
        } else {
            found.last().map(|v| v.month)
        };
        let comparison = Comparison::of(ask.compare, Period::Month);
        let page = found.iter().map(|v| (first_day(v.month), v.g));
        let keys = comparison.map_or(Vec::new(), |c| c.others(page));
        let others = if keys.is_empty() {
            Vec::new()
        } else {
            read(Which::Of(&keys)).await?
        };
        let months = found.iter().map(|v| v.month);
        let months = months.chain(keys.iter().map(|(start, _)| month_of(*start)));
        let coverage = of_months(r, months.collect(), last, frame.day).await?;

        let runs: BTreeMap<u32, u16> = found
            .iter()
            .chain(&others)
            .filter_map(|v| Some((v.month, *frame.runs.get(&v.month)?)))
            .collect();
        let value = |v: &Volume| {
            let as_of = *runs.get(&v.month)?;
            let of = float(v.authors);
            Some(Value { of, as_of })
        };
        let then = others.iter().filter_map(|v| {
            let value = value(v)?;
            let then = AuthorVolumeThen {
                month: month_name(v.month),
                as_of: date(value.as_of.into()),
                numbers: v.numbers()?,
            };
            Some(((first_day(v.month), v.g), (value, then)))
        });
        let then = then.collect();
        let items = found.iter().filter_map(|v| {
            let value = value(v)?;
            Some(AuthorVolume {
                month: month_name(v.month),
                as_of: date(value.as_of.into()),
                group: groups.group(v.g),
                numbers: v.numbers()?,
                against: comparison.map(|c| {
                    let covered = |start| covered(&coverage.months, start);
                    c.against(((first_day(v.month), v.g), value), &then, covered)
                }),
            })
        });
        let items = items.collect();
        let mut missing = Missing::default();
        missing.0.extend(coverage.missing("coverage"));
        let complete = frame.complete(&mut missing);
        let page = frame.page(next);
        Ok(AuthorVolumeDoc {
            format: AuthorVolumeFormat::V1,
            meaning: AuthorVolumeMeaning::Sentence,
            params: ByParams {
                by: groups.by,
                compare: ask.compare,
            },
            range: frame.range(),
            items: frame.known(q, items, ("items", &groups.asked()), &mut missing)?,
            skipped_kinds: q.skipped_of(&groups.kinds),
            left_out_kinds: among(&ONE_TIME_KEY, &groups.kinds),
            coverage: coverage.months,
            missing,
            complete,
            kept: kept_months(frame.kept("author_volume_month", &runs)),
            citation: frame.citation(coverage.slot),
            page,
        })
    })
    .await
}

/// The authors of the months of `frame` and of `groups`. A group comes whole, so no page cuts its buckets in two.
async fn volumes(
    r: Reads<'_>,
    frame: &Frame<2>,
    groups: &Groups,
    (which, sort): (Which<'_, 2>, Sort),
) -> Result<Vec<Volume>, ReadError> {
    // a month of 16 bits as a day: the first month after the last one of the range begins behind it
    let (from, to) = match which {
        Which::Of(keys) => ends(keys),
        _ => (first_day(frame.months.0), first_day(frame.months.1)),
    };
    let label = "toString(label)";
    let (scope, group) = match groups.by {
        By::Kind => ("kind", groups.of_kind()),
        By::All => ("all", groups.of_kind()),
        By::Nip => ("nip", place_of(label, &nips())),
        By::Family => ("family", place_of(label, &families())),
    };
    let of = if groups.by == By::Kind {
        groups.condition()
    } else {
        String::new()
    };
    let (key, order, limit) = match (which, sort) {
        (Which::Last, _) => (String::new(), "month DESC, g", 1),
        (Which::Of(keys), _) => {
            let is_asked = is_one_of("(month, g)", keys, month_of);
            (is_asked, "month, g", keys.len())
        }
        (Which::Page(after, limit), Sort::Start) => {
            let after = after.map(|[month, g]| format!(" AND (month, g) > ({month}, {g})"));
            (after.unwrap_or_default(), "month, g", limit)
        }
        (Which::Page(after, limit), Sort::Events) => {
            let after = after.map(|[events, g]| {
                format!(" AND (events < {events} OR events = {events} AND g > {g})")
            });
            (after.unwrap_or_default(), "events DESC, g", limit)
        }
    };
    let sql = format!(
        "SELECT toYYYYMM(t.month) AS month, g, sumIf(a, b = 0) AS authors, sumIf(n, b = 0) AS events, \
                sumIf(only, b = 0) AS in_no_other, arrayFlatten(groupArrayIf(most, b = 0)) AS top, \
                arraySort(groupArrayIf((b, a, n), b > 0)) AS buckets FROM (\
           SELECT month, {group} AS g, b, sum(authors) AS a, sum(events) AS n, sum(in_no_other) AS only, \
                  arrayReverseSort(groupArrayArray(top)) AS most FROM bigbrotr.author_volume_month \
           WHERE month BETWEEN toDate({from}) AND toDate({to}) AND scope = '{scope}'{of} \
           GROUP BY month, g, b) AS t \
         GROUP BY month, g HAVING events > 0{key} ORDER BY {order} LIMIT {limit}"
    );
    r.rows("authors per month and group of kinds", &sql, &[])
        .await
}
