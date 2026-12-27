//! `stats authors`: the active authors of each day, week or month, from `active_authors`, and the one-time keys
//! apart, from `author_dist`; of a month also those active on two or more days, from `author_cohort`.

use std::collections::BTreeMap;

use bigbrotr_core::doc::{
    AuthorsDoc, AuthorsFormat, AuthorsMeaning, AuthorsPerPeriod, AuthorsThen, Compare, Cost,
    Missing, Period, PeriodParams, Question, StatsPage,
};
use bigbrotr_core::num::float;

use super::ask::{Filter, Paging, Range};
use super::compare::{Comparison, Value, covered, ends, is_one_of};
use super::frame::{Frame, Origin, Reads, Start, Tables, of_months};
use crate::cost::answered;
use crate::denominator::month_of;
use crate::error::date;
use crate::{Budget, Query, ReadError};

pub(super) const TABLES: Tables = Tables {
    needed: &["active_authors"],
    daily: &["coverage_month", "relay_day"],
    monthly: &["author_dist", "author_cohort"],
    by_run: None,
    origin: Origin::Record,
};

#[derive(Clone, Debug, Default)]
pub struct AuthorsAsk {
    pub range: Range,
    /// `None` is `Day`.
    pub period: Option<Period>,
    pub compare: Option<Compare>,
    /// An insert day: refused, as the table keeps only its last state.
    pub as_of: Option<u16>,
}

/// The active authors of each period, the oldest first.
pub async fn authors(
    q: &Query,
    ask: &AuthorsAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<AuthorsDoc, ReadError> {
    answered(q, (ask, page), budget, async {
    ask.range.check()?;
    let period = ask.period.unwrap_or(Period::Day);
    let word = match period {
        Period::Day => "day",
        Period::Week => "week",
        Period::Month => "month",
    };
    let mut filter = Filter::default();
    filter.arg("--period", word);
    filter.range(&ask.range);
    if period != Period::Day {
        filter.word(format!("period {word}"));
    }
    filter.compare(ask.compare);

    let r = Reads::new(q, budget);
    let start = Start::Page(ask.as_of, page);
    let asked = (filter, &ask.range);
    let frame: Frame<1> = Frame::open(r, Question::Authors, asked, &TABLES, start).await?;
    let days = ask.range.days(frame.day);
    let read = async |(from, to): (u16, u16), key: String, order: &str, limit: usize| {
        let sql = format!(
            "SELECT toUInt16(start), n FROM bigbrotr.active_authors FINAL WHERE period = '{word}' AND n > 0 \
             AND start BETWEEN toDate({from}) AND toDate({to}){key} ORDER BY start{order} LIMIT {limit}"
        );
        r.rows::<(u16, u64)>("active authors", &sql, &[]).await
    };
    let key = frame
        .key
        .map(|[start]| format!(" AND start > toDate({start})"));
    let mut found = read(days, key.unwrap_or_default(), "", frame.limit + 1).await?;
    let has_next = found.len() > frame.limit;
    found.truncate(frame.limit);
    let next = found.last().filter(|_| has_next);
    let next = next.map(|(start, _)| frame.next([u64::from(*start)]));
    let last = if frame.is_part(has_next) {
        read(days, String::new(), " DESC", 1).await?.first().copied()
    } else {
        found.last().copied()
    };
    let last = last.map(|(start, _)| month_of(start));
    let comparison = Comparison::of(ask.compare, period);
    // a period is the whole key
    let page = found.iter().map(|(start, _)| (*start, 0));
    let keys = comparison.map_or(Vec::new(), |c| c.others(page));
    let others = if keys.is_empty() {
        Vec::new()
    } else {
        let is_asked = is_one_of("(toUInt16(start), 0)", &keys, |start| start);
        read(ends(&keys), is_asked, "", keys.len()).await?
    };
    let starts = found.iter().map(|(start, _)| *start);
    let starts = starts.chain(keys.iter().map(|(start, _)| *start));
    let months = starts.map(month_of).collect();
    let coverage = of_months(r, months, last, frame.day).await?;

    let mut missing = Missing::default();
    missing.0.extend(coverage.missing("coverage"));
    let one_time_keys = if let Some(word) = frame.left_out("author_dist") {
        missing.0.push(("one_time_keys".to_owned(), word));
        None
    } else {
        let sql = "SELECT sum(authors) FROM bigbrotr.author_dist WHERE metric = 'one_time_keys'";
        let keys: Vec<u64> = r.rows("one-time keys", sql, &[]).await?;
        keys.first().copied()
    };
    let two_days: BTreeMap<u16, u64> = if period != Period::Month {
        BTreeMap::new()
    } else if let Some(word) = frame.left_out("author_cohort") {
        missing.0.push(("items.two_days".to_owned(), word));
        BTreeMap::new()
    } else {
        let sql = "SELECT toUInt16(month), sumIf(authors, key != '1') FROM bigbrotr.author_cohort \
                   WHERE class = 'days' GROUP BY month";
        let rows: Vec<(u16, u64)> = r.rows("authors of two days", sql, &[]).await?;
        rows.into_iter().collect()
    };
    let value = |authors| Value {
        of: float(authors),
        as_of: frame.day,
    };
    let then = others.into_iter().map(|(start, authors)| {
        let then = AuthorsThen {
            start: date(start.into()),
            authors,
            two_days: two_days.get(&start).copied(),
        };
        ((start, 0), (value(authors), then))
    });
    let then = then.collect();
    let items = found.into_iter().map(|(start, authors)| AuthorsPerPeriod {
        start: date(start.into()),
        authors,
        two_days: two_days.get(&start).copied(),
        against: comparison.map(|c| {
            let covered = |start| covered(&coverage.months, start);
            c.against(((start, 0), value(authors)), &then, covered)
        }),
    });
    Ok(AuthorsDoc {
        format: AuthorsFormat::V1,
        meaning: AuthorsMeaning::Sentence,
        params: PeriodParams {
            period,
            compare: ask.compare,
        },
        one_time_keys,
        items: frame.known(q, items.collect(), ("items", &[]), &mut missing),
        coverage: coverage.months,
        missing,
        complete: frame.complete(),
        citation: frame.citation(coverage.slot),
        page: StatsPage {
            next,
            plan: "stats.authors".to_owned(),
            cost: Cost::default(),
        },
    })
    })
    .await
}
