//! What the record has of the collected relays: the `collection` of the relay document, whose fields each item of the
//! relay list shows too (docs/spec/api.md#res-relay, #res-relays). One read gives both.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use bigbrotr_core::doc::{Collection, DayEvents, History, MissingWord, SeenOnNoOther, share};
use bigbrotr_core::session::Status;
use bigbrotr_store::chain::{Clock, Wall};
use bigbrotr_store::coverage::{HISTORY, REVISIT};
use bigbrotr_store::lookup::Collections;
use clickhouse::Row;
use serde::Deserialize;

use super::ask::first_day;
use super::frame::{Reads, newest, of_months};
use super::relay::{NoOther, and_relay, no_other};
use crate::denominator::month_of;
use crate::error::date;
use crate::{Query, ReadError, Rest};

/// The days of `events_30d` and `days`.
const DAYS: u16 = 30;
/// The table of `seen_on_no_other`, which the job of a month fills.
const NO_OTHER: &str = "seen_only_here";

/// A part of the values by relay, or the word for why no relay has one.
type Part<T> = Result<HashMap<u32, T>, MissingWord>;

/// The values of the relay with the registry number `relay`, or of every relay, at the last closed insert day. With
/// collect off no relay is collected, and nothing is read.
pub(crate) async fn collections(
    q: &Query,
    relay: Option<u32>,
    rest: Rest,
) -> Result<Collections, ReadError> {
    let mut all = Collections::default();
    if !q.collect.runs {
        return Ok(all);
    }
    let r = Reads::of_part(q, rest);
    let first = |day| last_month(day).min(first_month(day));
    let (days, no_other) = match newest(r, "relay_day", first).await? {
        None => (Err(MissingWord::NotMeasured), Err(MissingWord::NotMeasured)),
        Some((day, off)) => (
            days(r, relay, day, &off).await?,
            on_no_other(r, relay, day, &off).await?,
        ),
    };
    let history = history(r, relay).await?;

    match &days {
        Ok(_) => {
            all.other.events_30d = Some(0);
            all.other.days = Some(Vec::new());
        }
        Err(word) => all.missing.extend([("events_30d", *word), ("days", *word)]),
    }
    if let Err(word) = &no_other {
        all.missing.push(("seen_on_no_other", *word));
    }
    let other = all.other.clone();
    let of = &mut all.of;
    for (relay, days) in days.unwrap_or_default() {
        let of = entry(of, relay, &other);
        of.events_30d = Some(days.iter().map(|day| day.events).sum());
        of.days = Some(days);
    }
    for (relay, no_other) in no_other.unwrap_or_default() {
        entry(of, relay, &other).seen_on_no_other = Some(no_other);
    }
    for (relay, history) in history {
        entry(of, relay, &other).history = Some(history);
    }
    Ok(all)
}

/// The values of `relay` in `of`: those of `other` before its first one.
fn entry<'a>(
    of: &'a mut HashMap<u32, Collection>,
    relay: u32,
    other: &Collection,
) -> &'a mut Collection {
    of.entry(relay).or_insert_with(|| other.clone())
}

/// The month of the first of the 30 days up to `day`.
fn first_month(day: u16) -> u32 {
    month_of(day.saturating_sub(DAYS - 1))
}

/// The last complete month at the end of `day`: the one before its own.
fn last_month(day: u16) -> u32 {
    month_of(first_day(month_of(day)).saturating_sub(1))
}

/// The events of each of the 30 days up to `day` that has some. `off`: the months that are not recorded, each with its
/// first insert day without provenance.
async fn days(
    r: Reads<'_>,
    relay: Option<u32>,
    day: u16,
    off: &BTreeMap<u32, u16>,
) -> Result<Part<Vec<DayEvents>>, ReadError> {
    if off.range(first_month(day)..).next().is_some() {
        return Ok(Err(MissingWord::NotRecorded));
    }
    let sql = format!(
        "SELECT relay, toUInt16(day), sum(n) AS events FROM bigbrotr.relay_day FINAL WHERE ins <= {day} \
         AND day BETWEEN toDate({}) AND toDate({day}){} GROUP BY relay, day HAVING events > 0 ORDER BY relay, day",
        day.saturating_sub(DAYS - 1),
        and_relay(relay)
    );
    let rows: Vec<(u32, u16, u64)> = r.rows("events of 30 days per relay", &sql, &[]).await?;
    let mut of: HashMap<u32, Vec<DayEvents>> = HashMap::new();
    for (relay, day, events) in rows {
        let day = date(day.into());
        of.entry(relay).or_default().push(DayEvents { day, events });
    }
    Ok(Ok(of))
}

/// The events of the last complete month at `day` that each relay alone has, from the run of the job for that month.
async fn on_no_other(
    r: Reads<'_>,
    relay: Option<u32>,
    day: u16,
    off: &BTreeMap<u32, u16>,
) -> Result<Part<SeenOnNoOther>, ReadError> {
    let month = last_month(day);
    let run = async {
        let coordination = r.q.coordination.lock().await;
        Ok(coordination.month_run(NO_OTHER, month).await?)
    };
    let run = r.within(run).await?;
    // a run after `day` is one that the days without provenance were not looked up for yet
    let Some(run) = run.filter(|run| *run <= day) else {
        return Ok(Err(MissingWord::NotMeasured));
    };
    if off.get(&month).is_some_and(|first| *first <= run) {
        return Ok(Err(MissingWord::NotRecorded));
    }
    let rows = no_other(r, relay, &BTreeMap::from([(month, run)])).await?;
    let (coverage, _) = of_months(r, BTreeSet::from([month]), None, day).await?;
    let of = |row: &NoOther| Some((row.relay, row.object(coverage.first())?));
    Ok(Ok(rows.iter().filter_map(of).collect()))
}

/// The history sessions of one relay.
#[derive(Row, Deserialize)]
struct Sessions {
    canonical: u32,
    /// The oldest `created_at` that one asked.
    asked: u64,
    /// The oldest one that a session covered, `u64::MAX` with none.
    oldest: u64,
    /// The seconds of the window that at least one session covered.
    covered_s: u64,
    last_status: u8,
}

/// The closed history sessions of each relay, of every address of it: the window from `[collect] since`, or from the
/// oldest `created_at` asked, to now, and the part of it that they covered. A session covered its written window
/// without the seconds that it could not read whole (`saturated`), whatever its status: history never asks a covered
/// window again (docs/spec/collect.md#sessions). So a revisit of the recent window covers too, and it is no history: it
/// asks for none and has no say in the status, and a relay with nothing else has no row.
async fn history(r: Reads<'_>, relay: Option<u32>) -> Result<HashMap<u32, History>, ReadError> {
    let now = u64::try_from(Wall.now_ms()).unwrap_or(0) / 1_000;
    let today = u16::try_from(now / 86_400).unwrap_or(u16::MAX);
    let asked = async { Ok(r.q.door(r.rest).asked_at(today).await?) };
    let since = r.within(asked).await?.map_or(u64::MAX, |asked| asked.since);
    let one = relay.map_or_else(String::new, |id| {
        format!(
            " AND relay IN (SELECT id FROM bigbrotr.relays \
             WHERE dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) = {id})"
        )
    });
    // The events before the EOSE of a live REQ have a session with no `until`, which asked no window.
    let sql = format!(
        "WITH JSONExtract(filter, 'Tuple(since UInt64, saturated Array(Tuple(second UInt64, kinds Array(UInt16))))') AS f, \
              arraySort(arrayDistinct(arrayFilter(x -> t_from <= x AND x < t_to, f.saturated.second))) AS full, \
              arrayFilter(p -> p.1 < p.2, arrayZip(arrayPushFront(arrayMap(x -> x + 1, full), t_from), \
                                                   arrayPushBack(full, t_to))) AS held, \
              arrayFilter(p -> p.1 < p.2, arrayMap(p -> (greatest(p.1, {since}), least(p.2, {now})), held)) AS inside \
         SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS canonical, \
                minIf(f.since, NOT {REVISIT}) AS asked, min(if(empty(held), {none}, held[1].1)) AS oldest, \
                intervalLengthSumArray(inside.1, inside.2) AS covered_s, \
                toUInt8(argMaxIf(status, (ended, id), NOT {REVISIT})) AS last_status \
         FROM bigbrotr.sessions FINAL \
         WHERE {HISTORY} AND status != 'open' AND JSONHas(filter, 'until'){one} \
         GROUP BY canonical HAVING countIf(NOT {REVISIT}) > 0",
        none = u64::MAX
    );
    let rows: Vec<Sessions> = r.rows("history sessions of the relays", &sql, &[]).await?;
    let history = |s: Sessions| {
        let status = Status::try_from(s.last_status);
        let last_status = status.map_err(|e| ReadError::Row {
            view: "sessions",
            detail: e.to_string(),
        })?;
        // `since = "all"` is 0
        let from = if since == 0 { s.asked } else { since };
        let history = History {
            t_from: Some(s.oldest).filter(|t| *t < u64::MAX),
            covered_share: share(s.covered_s, now.saturating_sub(from)),
            last_status,
        };
        Ok((s.canonical, history))
    };
    rows.into_iter().map(history).collect()
}
