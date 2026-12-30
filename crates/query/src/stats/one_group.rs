//! `stats one-group`: the events of each month whose every holder is on one host, in one network, in one country and so on,
//! from `holder_month`: a line for each property of the relays, or the groups of one of them.

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_core::doc::{
    Common, Missing, MissingWord, OneGroup, OneGroupDoc, OneGroupFormat, OneGroupItem,
    OneGroupMeaning, OneGroupParams, Period, Question, share,
};
use clickhouse::Row as ChRow;
use serde::Deserialize;

use super::ask::{Filter, Paging, Range, first_day};
use super::frame::{ByRun, Frame, OF_PAIRS, Origin, Reads, Start, Tables, kept_months, of_months};
use super::months::{Row, list, not_recorded};
use crate::cost::answered;
use crate::denominator::month_name;
use crate::error::date;
use crate::{Budget, Query, ReadError};

const TABLE: &str = "holder_month";
pub(super) const TABLES: Tables = Tables {
    needed: &[TABLE],
    daily: &[],
    monthly: &[],
    by_run: Some(ByRun {
        month: "toYYYYMM(month)",
        ..OF_PAIRS
    }),
    origin: Origin::Sightings,
};
const VIEW: &str = "bb.holder_month";

#[derive(Clone, Debug, Default)]
pub struct OneGroupAsk {
    pub range: Range,
    /// The groups of this property, one item each; with `None` an item is a month and a property, with every group of it.
    pub by: Option<Common>,
    /// An insert day: refused, as the table keeps only its last state.
    pub as_of: Option<u16>,
}

/// The events of one month in one group each: of one group, or of all.
#[derive(Clone, ChRow, Deserialize)]
struct Held {
    month: u32,
    /// `no_other_<by>`.
    dim: String,
    /// Empty for all groups together.
    name: String,
    events: u64,
    notes: u64,
    on_one_relay: u64,
    not_known: u64,
    /// What stands for the name in a cursor, which holds numbers.
    place: u64,
}

impl Held {
    /// No event counts by a known value of the property: each is on one relay of which it is not known, or there is none.
    fn is_open(&self) -> bool {
        self.events == self.not_known
    }
}

/// The events of a month with a holder.
#[derive(ChRow, Deserialize)]
struct Total {
    month: u32,
    events: u64,
}

/// The events that are on the relays of one group only, the oldest month first. Of a month one item for each property, or
/// with `by` one for each group of it, the most events first.
pub async fn one_group(
    q: &Query,
    ask: &OneGroupAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<OneGroupDoc, ReadError> {
    answered(q, (ask, page), budget, async {
        ask.range.check()?;
        let mut filter = Filter::new(Period::Month);
        filter.range(&ask.range);
        if let Some(by) = ask.by {
            filter.word(format!("by {}", by.as_str()));
            filter.arg("by", by.as_str());
        }

        let r = Reads::new(q, budget);
        let start = Start::Page(ask.as_of, page);
        let frame: Frame<3> = Frame::open(r, Question::OneGroup, filter, &TABLES, start).await?;
        let totals = totals(r, &frame).await?;
        let found = match ask.by {
            Some(by) => groups(r, &frame, by).await?,
            None => properties(r, &frame, &totals).await?,
        };
        let seen = seen(r, &frame, ask.by, &found).await?;
        let is_known = |h: &Held| !h.is_open() || seen.contains(&(h.month, h.dim.clone()));
        // with `by` a relay is a group by its URL when the property is not known; none of them says a thing of the others
        let is_unknown = ask.by.is_some_and(|by| {
            frame.key.is_none()
                && found.iter().all(Held::is_open)
                && !totals.is_empty()
                && totals.keys().all(|m| !seen.contains(&(*m, dim(by))))
        });
        let key = |h: &Held| match ask.by {
            Some(_) => [h.month.into(), h.events, h.place],
            None => [h.month.into(), h.place, 0],
        };
        let (rows, next) = frame.with_unknown(&frame.not_recorded, found, frame.limit, key);

        let last = totals.keys().next_back().copied();
        let counted = rows.iter().filter_map(|row| match row {
            Row::Counted(h) => Some(h.month),
            Row::Unknown(_) => None,
        });
        let months: BTreeSet<u32> = counted.collect();
        let coverage = of_months(r, months, last, frame.day).await?;
        let mut runs = BTreeMap::new();
        let items = rows.into_iter().filter_map(|row| match row {
            Row::Unknown(month) => Some(OneGroupItem::NotRecorded(not_recorded(month))),
            Row::Counted(h) => {
                let run = *frame.runs.get(&h.month)?;
                runs.insert(h.month, run);
                let of_events = totals.get(&h.month).copied().unwrap_or_default();
                let is_known = ask.by.is_some() || is_known(&h);
                let has_notes = h.notes > 0 || !q.skips(&[NOTES]);
                let words = [
                    ("events", is_known, MissingWord::NotMeasured),
                    ("notes", has_notes, MissingWord::NotCollected),
                    ("notes", is_known || !has_notes, MissingWord::NotMeasured),
                    ("share", is_known, MissingWord::NotMeasured),
                ];
                let words = words.into_iter().filter(|(_, has, _)| !has);
                Some(OneGroupItem::Counted(OneGroup {
                    month: month_name(h.month),
                    as_of: date(run.into()),
                    by: Common::EVERY.into_iter().find(|by| dim(*by) == h.dim)?,
                    name: Some(h.name).filter(|name| !name.is_empty()),
                    events: is_known.then_some(h.events),
                    notes: (is_known && has_notes).then_some(h.notes),
                    on_one_relay: h.on_one_relay,
                    not_known: h.not_known,
                    of_events,
                    share: share(h.events, of_events).filter(|_| is_known),
                    missing: Missing(words.map(|(of, _, word)| (of.to_owned(), word)).collect()),
                }))
            }
        });
        let items: Vec<OneGroupItem> = items.collect();
        let mut missing = Missing::default();
        missing.0.extend(coverage.missing("coverage"));
        let mut items = frame.known(q, items, ("items", &[]), &mut missing)?;
        if is_unknown && items.is_some() {
            missing
                .0
                .push(("items".to_owned(), MissingWord::NotMeasured));
            items = None;
        }
        let complete = frame.complete(&mut missing);
        let page = frame.page(next.filter(|_| items.is_some()));
        Ok(q.give(OneGroupDoc {
            format: OneGroupFormat::V1,
            meaning: OneGroupMeaning::Sentence,
            params: OneGroupParams { by: ask.by },
            range: frame.range(),
            items: list(VIEW, items)?,
            coverage: coverage.months,
            missing,
            complete,
            kept: kept_months(frame.kept(TABLE, &runs)),
            citation: frame.citation(coverage.slot),
            page,
        }))
    })
    .await
}

/// The `dim` of the groups of `by`.
fn dim(by: Common) -> String {
    format!("no_other_{}", by.as_str())
}

/// The months of `frame` that count, of the rows of the table with the alias `h`.
fn of_frame(frame: &Frame<3>) -> String {
    let (from, to) = frame.months;
    format!(
        "h.month BETWEEN toDate({}) AND toDate({}){}",
        first_day(from),
        first_day(to),
        frame.recorded("toYYYYMM(h.month)"),
    )
}

/// The events of each month of `frame` with a holder: each is in one row of `cover`.
async fn totals(r: Reads<'_>, frame: &Frame<3>) -> Result<BTreeMap<u32, u64>, ReadError> {
    let sql = format!(
        "SELECT toYYYYMM(h.month) AS month, sum(h.events) AS events FROM bigbrotr.{TABLE} AS h \
         WHERE {} AND h.dim = 'cover' GROUP BY month HAVING events > 0",
        of_frame(frame)
    );
    let totals: Vec<Total> = r.rows("events with a holder", &sql, &[]).await?;
    Ok(totals.into_iter().map(|t| (t.month, t.events)).collect())
}

/// The kind of the notes.
const NOTES: u16 = 1;

/// The days before a run that say what the census knew of the relays then (start value).
const KNEW: u16 = 30;

/// The months and the dims of `frame` of which the census knew the property of some relay when the month was counted. It is
/// asked only where the rows do not say it: the name and the network of a relay are in its URL, and each month of `found`
/// has a group by a known value.
async fn seen(
    r: Reads<'_>,
    frame: &Frame<3>,
    by: Option<Common>,
    found: &[Held],
) -> Result<BTreeSet<(u32, String)>, ReadError> {
    let in_the_url = [Common::Host, Common::Network];
    let mut seen = BTreeSet::new();
    for by in in_the_url {
        seen.extend(frame.runs.keys().map(|month| (*month, dim(by))));
    }
    let is_said = |h: &Held| !h.is_open() || seen.contains(&(h.month, h.dim.clone()));
    let is_asked = match by {
        Some(by) => !in_the_url.contains(&by) && found.iter().all(Held::is_open),
        None => !found.iter().all(is_said),
    };
    let runs: BTreeSet<u16> = frame.runs.values().copied().collect();
    if !is_asked || runs.is_empty() {
        return Ok(seen);
    }
    let days = |run: &u16| {
        format!(
            "day BETWEEN toDate({}) AND toDate({run})",
            run.saturating_sub(KNEW)
        )
    };
    let days: Vec<String> = runs.iter().map(days).collect();
    let sql = format!(
        "SELECT DISTINCT toUInt16(day), if(dim = 'all', 'address', toString(dim)) FROM bigbrotr.relay_census_day \
         WHERE ({}) AND (dim IN ('asn', 'country', 'operator', 'software') AND relays > 0 \
           OR dim = 'all' AND addresses + addresses_cdn > 0)",
        days.join(" OR ")
    );
    let known: Vec<(u16, String)> = r.rows("facts of the census", &sql, &[]).await?;
    for (month, run) in &frame.runs {
        let then = known
            .iter()
            .filter(|(day, _)| (run.saturating_sub(KNEW)..=*run).contains(day));
        seen.extend(then.map(|(_, by)| (*month, format!("no_other_{by}"))));
    }
    Ok(seen)
}

/// The columns of `Held` after its name; `key`: that of the row, which begins with `relay:` for a relay of which the
/// property is not known.
const COLUMNS: &str = "sum(h.events) AS events, sum(h.notes) AS notes, sum(h.on_one_relay) AS on_one_relay, \
                       sumIf(h.events, startsWith(h.key, 'relay:')) AS not_known";

/// One line for each property of each month of `totals`, also one with no event. They are few, so no page cuts the read.
async fn properties(
    r: Reads<'_>,
    frame: &Frame<3>,
    totals: &BTreeMap<u32, u64>,
) -> Result<Vec<Held>, ReadError> {
    let sql = format!(
        "SELECT toYYYYMM(h.month) AS month, toString(h.dim) AS dim, '' AS name, {COLUMNS}, toUInt64(0) AS place \
         FROM bigbrotr.{TABLE} AS h WHERE {} AND startsWith(h.dim, 'no_other_') GROUP BY month, dim",
        of_frame(frame)
    );
    let found: Vec<Held> = r.rows("events in one group", &sql, &[]).await?;
    let mut found: BTreeMap<(u32, String), Held> = found
        .into_iter()
        .map(|h| ((h.month, h.dim.clone()), h))
        .collect();
    let after = frame.key.map_or((0, 0), |[month, place, _]| (month, place));
    let mut rows = Vec::new();
    for month in totals.keys() {
        for (place, by) in (1..).zip(Common::EVERY) {
            if (u64::from(*month), place) <= after || rows.len() > frame.limit {
                continue;
            }
            let none = Held {
                month: *month,
                dim: dim(by),
                name: String::new(),
                events: 0,
                notes: 0,
                on_one_relay: 0,
                not_known: 0,
                place,
            };
            let held = found.remove(&(*month, dim(by)));
            rows.push(held.map_or(none, |held| Held { place, ..held }));
        }
    }
    Ok(rows)
}

/// The groups of `by` of the page of `frame`, and one more when others follow.
async fn groups(r: Reads<'_>, frame: &Frame<3>, by: Common) -> Result<Vec<Held>, ReadError> {
    let after = frame.key.map(|[month, events, place]| {
        format!(
            "WHERE month > {month} OR month = {month} AND (events < {events} OR events = {events} AND place > {place})"
        )
    });
    let sql = format!(
        "SELECT g.month AS month, g.dim AS dim, \
                multiIf(startsWith(g.key, 'relay:'), ifNull(u.url, g.key), g.dim = 'no_other_host', ifNull(n.name, g.key), \
                        g.key) AS name, \
                g.events AS events, g.notes AS notes, g.on_one_relay AS on_one_relay, g.not_known AS not_known, \
                g.place AS place \
         FROM (SELECT * \
               FROM (SELECT toYYYYMM(h.month) AS month, toString(h.dim) AS dim, h.key AS key, {COLUMNS}, \
                            cityHash64(h.key) AS place \
                     FROM bigbrotr.{TABLE} AS h WHERE {of} AND h.dim = '{dim}' GROUP BY month, dim, key) \
               {after} ORDER BY month, events DESC, place LIMIT {limit}) AS g \
         LEFT JOIN (SELECT toString(id) AS id, toNullable(argMax(url, discovered_at)) AS url FROM bigbrotr.relays \
                    GROUP BY id) AS u ON u.id = if(startsWith(g.key, 'relay:'), substring(g.key, 7), '') \
         LEFT JOIN (SELECT toString(id) AS id, toNullable(any(name)) AS name FROM bigbrotr.hosts GROUP BY id) AS n \
                ON n.id = g.key \
         ORDER BY month, events DESC, place",
        of = of_frame(frame),
        dim = dim(by),
        after = after.unwrap_or_default(),
        limit = frame.limit + 1,
    );
    r.rows("events in each group", &sql, &[]).await
}
