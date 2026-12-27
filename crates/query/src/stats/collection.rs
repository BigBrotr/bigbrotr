//! What the record has of the collected relays: the `collection` of the relay document, whose fields each item of the
//! relay list shows too (docs/spec/api.md#res-relay, #res-relays). One read gives both.

use std::collections::{BTreeMap, HashMap};

use bigbrotr_core::doc::{Collection, DayEvents, History, MissingWord, SeenOnNoOther};
use bigbrotr_core::session::Status;
use bigbrotr_store::chain::{Clock, Wall};
use bigbrotr_store::coverage::{HISTORY, REVISIT};
use bigbrotr_store::lookup::Collections;
use clickhouse::Row;
use serde::Deserialize;

use super::ask::{first_day, next_month};
use super::frame::{Reads, newest};
use super::relay::{NoOther, and_relay, no_other};
use crate::denominator::{Denominator, month_kindless, month_of};
use crate::error::date;
use crate::windows::{Range, covered, covered_share, union, without};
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
    let newest = newest(r, "relay_day", first).await?;
    let complete_to = newest.as_ref().map(|(day, _)| date((*day).into()));
    let (days, no_other) = match newest {
        None => (Err(MissingWord::NotYet), Err(MissingWord::NotYet)),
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
            all.other.complete_to = complete_to;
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
        return Ok(Err(MissingWord::NotYet));
    };
    if off.get(&month).is_some_and(|first| *first <= run) {
        return Ok(Err(MissingWord::NotRecorded));
    }
    let rows = no_other(r, relay, &BTreeMap::from([(month, run)])).await?;
    let found = month_kindless(r.q, &[month], day, r.rest).await?;
    let coverage = found.of.first().and_then(|of| match of {
        Denominator::Of(coverage) => Some(coverage),
        Denominator::NotAsked | Denominator::NotYet => None,
    });
    let of = |row: &NoOther| Some((row.relay, row.object(coverage)?));
    Ok(Ok(rows.iter().filter_map(of).collect()))
}

/// The closed sessions of one relay, access and method that asked a window.
#[derive(Row, Deserialize)]
struct Sessions {
    canonical: u32,
    /// The written windows, sorted, those that overlap or touch as one.
    windows: Vec<Range>,
    /// The seconds in them that a session could not read whole.
    saturated: Vec<u64>,
    /// The first second of the windows that a session asked and did not cover whole, `u64::MAX` with none.
    failed: u64,
    /// The end, the id and the status of the last session of history; with none, zeros, as no closed session has them.
    last: (i64, u64, u8),
}

/// The history of each relay, of every address of it: its sessions up to now, by the rule that `coverage_span` and the
/// coverage document have for those up to the last closed day (docs/spec/statistics.md#coverage). What a session
/// covered counts whatever its status and its reason, as history never asks a covered window again. But a revisit of the
/// recent window and a live recovery are no history: neither has a say in the status, and a relay with nothing else has
/// no history.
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
    // The events before the EOSE of a live REQ have a session with no `until`, which asked no window. Two windows, one
    // after the other, are apart where the start number n + 1 is after the end number n, each sorted by itself.
    let sql = format!(
        "WITH JSONExtract(filter, 'Tuple(since UInt64, until UInt64, \
                                         saturated Array(Tuple(second UInt64, kinds Array(UInt16))))') AS f, \
              arraySort(groupArrayIf(t_from, t_from < t_to)) AS starts, \
              arraySort(groupArrayIf(t_to, t_from < t_to)) AS ends, \
              arrayFilter(n -> starts[n + 1] > ends[n], range(1, length(starts))) AS apart \
         SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS canonical, \
                arrayZip(arrayConcat(arraySlice(starts, 1, 1), arrayMap(n -> starts[n + 1], apart)), \
                         arrayConcat(arrayMap(n -> ends[n], apart), arraySlice(ends, -1))) AS windows, \
                groupUniqArrayArray(arrayFilter(x -> t_from <= x AND x < t_to, f.saturated.second)) AS saturated, \
                min(if(f.since < t_from OR t_to <= f.until, f.since, {none})) AS failed, \
                maxIf((toUnixTimestamp64Milli(ended), id, toUInt8(status)), {HISTORY} AND NOT {REVISIT}) AS last \
         FROM bigbrotr.sessions FINAL \
         WHERE method IN ('req', 'neg') AND status != 'open' AND JSONHas(filter, 'until'){one} \
         GROUP BY canonical, access, method",
        none = u64::MAX
    );
    let rows: Vec<Sessions> = r.rows("sessions of the relays", &sql, &[]).await?;
    let sql = "SELECT DISTINCT arrayJoin(JSONExtract(arg, 'Array(UInt32)')) FROM bigbrotr.prune_log FINAL \
               WHERE what IN ('months', 'provenance', 'keep')";
    let removed: Vec<u32> = r.rows("removed months", sql, &[]).await?;
    let removed = union(removed.into_iter().map(of_partition));

    let mut of: HashMap<u32, Vec<Sessions>> = HashMap::new();
    for row in rows {
        of.entry(row.canonical).or_default().push(row);
    }
    let mut all = HashMap::new();
    for (relay, rows) in of {
        let last = rows.iter().map(|row| row.last).max();
        let Some((_, _, status)) = last.filter(|last| last.2 > 0) else {
            continue;
        };
        let last_status = Status::try_from(status).map_err(|e| ReadError::Row {
            view: "sessions",
            detail: e.to_string(),
        })?;
        let mut oldest = u64::MAX;
        let mut held = Vec::new();
        for row in rows {
            let windows = without(&row.windows, &removed);
            let first = windows.first().map_or(u64::MAX, |window| window.0);
            oldest = oldest.min(first).min(row.failed);
            held.push((windows, row.saturated));
        }
        let covered = covered(held);
        let history = History {
            t_from: covered.first().map(|window| window.0),
            covered_share: covered_share(&covered, since, oldest, (0, now)),
            last_status,
        };
        all.insert(relay, history);
    }
    Ok(all)
}

/// The time of a partition of `events`: a month, or 0 and 1 for the times before 2020 and from 2040 on.
fn of_partition(partition: u32) -> Range {
    let start = |month| u64::from(first_day(month)) * 86_400;
    match partition {
        0 => (0, start(202_001)),
        1 => (start(204_001), u64::MAX),
        month => (start(month), start(next_month(month))),
    }
}
