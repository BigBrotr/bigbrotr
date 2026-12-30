//! `stats relay-census`: how many relays each ended day of the census had, and how many have each value of one fact, from
//! `relay_census_day`.

use bigbrotr_core::doc::{
    CensusFact, CensusScope, Missing, MissingWord, Period, Question, RelayCensus, RelayCensusDoc,
    RelayCensusFormat, RelayCensusMeaning, RelayCensusParams, share,
};
use clickhouse::Row;
use serde::Deserialize;

use super::ask::{Filter, Paging, Range};
use super::frame::{Frame, Origin, Reads, Start, Tables};
use crate::cost::answered;
use crate::doors::USE_SQL;
use crate::error::date;
use crate::{Budget, Query, ReadError};

pub(super) const TABLES: Tables = Tables {
    needed: &["relay_census_day"],
    daily: &[],
    monthly: &[],
    by_run: None,
    origin: Origin::Census,
};

#[derive(Clone, Debug, Default)]
pub struct RelayCensusAsk {
    /// The ended UTC days.
    pub range: Range,
    pub by: CensusFact,
    pub scope: CensusScope,
    /// A day: refused, as the table keeps one state of each day.
    pub as_of: Option<u16>,
}

/// The relays of one day with one value.
#[derive(Row, Deserialize)]
struct Counted {
    day: u16,
    /// Empty for no value.
    value: String,
    relays: u32,
    counted: u32,
    addresses: u32,
    addresses_cdn: u32,
    /// What stands for the value in a cursor, which holds numbers.
    place: u64,
}

/// The relays of each day, the oldest first, and of a day the value of the most relays first.
pub async fn relay_census(
    q: &Query,
    ask: &RelayCensusAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<RelayCensusDoc, ReadError> {
    answered(q, (ask, page), budget, async {
        ask.range.check()?;
        let start = RelayCensusAsk::default();
        let mut filter = Filter::new(Period::Day);
        filter.range(&ask.range);
        for (name, asked, default) in [
            ("by", ask.by.as_str(), start.by.as_str()),
            ("scope", ask.scope.as_str(), start.scope.as_str()),
        ] {
            if asked != default {
                filter.arg(name, asked);
            }
        }

        let r = Reads::new(q, budget).with_fix(&["fewer days", USE_SQL]);
        let start = Start::Page(ask.as_of, page);
        let frame: Frame<3> = Frame::open(r, Question::RelayCensus, filter, &TABLES, start).await?;
        // with the census off there is no list, so no page of one
        let mut found = if frame.is_off {
            Vec::new()
        } else {
            counted(r, ask, &frame).await?
        };
        let has_next = found.len() > frame.limit;
        found.truncate(frame.limit);
        let next = found.last().filter(|_| has_next);
        let next = next.map(|c| frame.next([c.day.into(), c.relays.into(), c.place]));
        let items = found.into_iter().map(|c| RelayCensus {
            day: date(c.day.into()),
            value: Some(c.value).filter(|value| !value.is_empty()),
            relays: c.relays.into(),
            counted: c.counted.into(),
            share: share(c.relays.into(), c.counted.into()),
            addresses: c.addresses.into(),
            addresses_cdn: c.addresses_cdn.into(),
        });
        let mut missing = Missing::default();
        let mut items = frame.known(q, items.collect(), ("items", &[]), &mut missing)?;
        let is_empty = frame.key.is_none() && items.as_ref().is_some_and(Vec::is_empty);
        if is_empty && !is_known(r, ask, &frame).await? {
            let word = match ask.by {
                CensusFact::Write => MissingWord::NotTested,
                _ => MissingWord::NotMeasured,
            };
            missing.0.push(("items".to_owned(), word));
            items = None;
        }
        let params = RelayCensusParams {
            by: ask.by,
            scope: ask.scope,
        };
        let complete = frame.complete(&mut missing);
        let page = frame.page(next);
        let doc = RelayCensusDoc {
            format: RelayCensusFormat::V1,
            meaning: RelayCensusMeaning::Sentence,
            params,
            range: frame.range(),
            items,
            missing,
            complete,
            citation: frame.citation_with(&params)?,
            page,
        };
        Ok(doc)
    })
    .await
}

/// The rows of the page of `frame`, and one more when others follow.
async fn counted(
    r: Reads<'_>,
    ask: &RelayCensusAsk,
    frame: &Frame<3>,
) -> Result<Vec<Counted>, ReadError> {
    let (from, to) = frame.days;
    let of = format!(
        "scope = '{}' AND dim = '{}'",
        ask.scope.as_str(),
        ask.by.as_str()
    );
    let after = frame.key.map(|[day, relays, place]| {
        format!(
            " AND (c.day > toDate({day}) OR c.day = toDate({day}) AND (c.relays < {relays} OR c.relays = {relays} \
             AND c.value > (SELECT max(value) FROM bigbrotr.relay_census_day FINAL \
                            WHERE day = toDate({day}) AND {of} AND cityHash64(value) = {place})))"
        )
    });
    let sql = format!(
        "SELECT toUInt16(c.day) AS day, c.value AS value, c.relays AS relays, c.counted AS counted, \
                c.addresses AS addresses, c.addresses_cdn AS addresses_cdn, cityHash64(c.value) AS place \
         FROM bigbrotr.relay_census_day AS c FINAL \
         WHERE c.day BETWEEN toDate({from}) AND toDate({to}) AND {of}{after} \
         ORDER BY c.day, c.relays DESC, c.value LIMIT {limit}",
        after = after.unwrap_or_default(),
        limit = frame.limit + 1,
    );
    r.rows("relays of the census by day", &sql, &[]).await
}

/// Whether the days of `frame`, which have no row of the fact of `ask`, say that no relay has a value of it: there was no
/// relay to count, or a check or a document says so of some. The table has the relays that a fact counts beside its values
/// alone, so other rows say it.
async fn is_known(r: Reads<'_>, ask: &RelayCensusAsk, frame: &Frame<3>) -> Result<bool, ReadError> {
    let shows = match ask.by {
        // every relay has a network
        CensusFact::All | CensusFact::Network => return Ok(true),
        // a document says each of these, or that it says nothing of it
        CensusFact::Software
        | CensusFact::Version
        | CensusFact::NipDeclared
        | CensusFact::Requires
        | CensusFact::Operator => "dim = 'retention_declared'",
        CensusFact::NipTested => "dim = 'read'",
        // the address of a relay behind no CDN
        CensusFact::Cdn => "dim = 'all' AND addresses > 0",
        // the health is that of the active relays
        CensusFact::Health => "dim = 'state'",
        _ => "false",
    };
    let (from, to) = frame.days;
    let sql = format!(
        "SELECT countIf(dim = 'all' AND relays > 0), countIf({shows}) FROM bigbrotr.relay_census_day \
         WHERE day BETWEEN toDate({from}) AND toDate({to}) AND scope = '{}' \
           AND dim IN ('all', 'state', 'read', 'retention_declared')",
        ask.scope.as_str()
    );
    let counts: Vec<(u64, u64)> = r.rows("facts of the census", &sql, &[]).await?;
    Ok(counts
        .iter()
        .all(|(relays, known)| *relays == 0 || *known > 0))
}
