//! What the record has of the collected relays: the `collection` of the relay document, whose fields each item of the
//! relay list shows too (docs/spec/api.md#res-relay, #res-relays). One read gives both.

use std::collections::{BTreeMap, HashMap};

use bigbrotr_core::doc::{
    ArrivedFirst, Collection, DayEvents, DeclaredBy, DmWithoutAuth, GoneByCause, History,
    MissingWord, RelayKeeps, Removals, SeenOnNoOther, share,
};
use bigbrotr_core::session::Status;
use bigbrotr_store::chain::{Clock, Wall};
use bigbrotr_store::coverage::{HISTORY, REVISIT};
use bigbrotr_store::lookup::{Collections, Part};
use bigbrotr_store::periods::{Of, Periods};
use clickhouse::Row;
use serde::Deserialize;

use super::ask::{first_day, next_month};
use super::deletions::KINDS as REQUESTS;
use super::frame::{Closed, Reads};
use super::place::of_relays;
use super::relay::{NoOther, and_relay, no_other};
use super::relay_reach::reach;
use crate::denominator::{Denominator, month_kindless, month_name, month_of};
use crate::error::date;
use crate::windows::{Range, covered, covered_share, union, without};
use crate::{Query, ReadError, Rest};

/// The days of `events_30d`, `days` and `dm_without_auth`.
const DAYS: u16 = 30;
/// The table of `seen_on_no_other`, which the job of a month fills.
const NO_OTHER: &str = "seen_only_here";
/// The table of `removals`.
const REMOVALS: &str = "relay_removal_month";
/// The daily tables of the values.
const TABLES: [&str; 5] = [
    "relay_day",
    REMOVALS,
    "relay_first",
    "relay_list_stats",
    "restricted_served",
];
/// The kinds of direct messages: a relay that follows NIP-17 and NIP-42 gives them to a party alone.
const DIRECT: [u16; 2] = [4, 1059];
/// The relay list of an author (NIP-65).
const RELAY_LIST: u16 = 10_002;
const DAY_MS: i64 = 86_400_000;

/// The relays whose values a document asks for.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Asked {
    Every,
    /// The one with this registry number, and whether collect reads it.
    One(u32, bool),
}

/// The values of `asked` at the last closed insert day. With collect off no relay is collected, and only the census says
/// something of one.
pub(crate) async fn collections(
    q: &Query,
    asked: Asked,
    rest: Rest,
) -> Result<Collections, ReadError> {
    let (relay, is_collected) = match asked {
        Asked::Every => (None, true),
        Asked::One(relay, is_collected) => (Some(relay), is_collected),
    };
    let r = Reads::of_part(q, rest);
    // a statement of the engine comes first: a client that goes away in it uses its quota
    let closed = match q.collect.runs {
        true => Some(Closed::of(r, &TABLES).await?),
        false => None,
    };
    let mut all = Collections {
        reach: match (reach(q, rest).await, relay) {
            // the place of one relay is a count of all: a document has every other field without it
            (Err(ReadError::QueryTooBroad { .. }), Some(_)) => Err(MissingWord::OverBudget),
            (reach, _) => reach?,
        },
        ..Collections::default()
    };
    let Some((closed, periods)) = closed else {
        return Ok(all);
    };
    let (history, audited) = history(r, relay).await?;
    all.keeps = keeps(r, relay, &audited).await?;
    all.declared_by = match closed.day("relay_list_stats") {
        _ if q.never_collects(&[RELAY_LIST]) => Err(MissingWord::NotCollected),
        None => Err(MissingWord::NotYet),
        Some(day) => {
            // the job of a day counts the lists as they stand after its end
            let counted = (i64::from(day) + 1) * DAY_MS;
            match periods.known(&q.kinds, RELAY_LIST, Of::EventsAt(counted)) {
                Err(word) => Err(word),
                Ok(()) => {
                    all.no_author = Some(DeclaredBy {
                        authors: 0,
                        events_share: None,
                        as_of: date(day.into()),
                    });
                    Ok(declared_by(r, relay, day).await?)
                }
            }
        }
    };
    if !is_collected {
        // its document shows them when collect began to read it meanwhile
        let fields = [
            "events_30d",
            "days",
            "seen_on_no_other",
            "removals",
            "arrived_first",
            "history",
        ];
        all.missing = fields.map(|f| (f, MissingWord::NotCollected)).to_vec();
        return Ok(all);
    }
    all.dm_without_auth = without_auth(r, relay, &closed).await?;

    let (days, no_other) = match closed.day("relay_day") {
        None => (Err(MissingWord::NotYet), Err(MissingWord::NotYet)),
        Some(day) => {
            let months = (last_month(day).min(first_month(day)), month_of(day));
            let off = closed.off(r, months, day).await?;
            (
                days(r, relay, day, &off).await?,
                on_no_other(r, relay, day, &off).await?,
            )
        }
    };
    let classed_to = closed.day(REMOVALS);
    let removals = removals(r, relay, classed_to, &mut all.other).await?;
    match &days {
        Ok(_) => {
            all.other.events_30d = Some(0);
            all.other.days = Some(Vec::new());
            all.other.complete_to = closed.day("relay_day").map(|day| date(day.into()));
        }
        Err(word) => all.missing.extend([("events_30d", *word), ("days", *word)]),
    }
    if let Err(word) = &no_other {
        all.missing.push(("seen_on_no_other", *word));
    }
    let lacks = classed_to.and_then(|day| without_requests(q, &periods, day));
    let removals = match (removals, lacks) {
        (Err(word), _) => {
            all.missing.push(("removals", word));
            HashMap::new()
        }
        (Ok(known), None) => known,
        (Ok(known), Some(word)) => {
            all.missing.push(("removals.deleted", word));
            let other = &mut all.other.removals;
            *other = other.take().map(Removals::without_requests);
            let known = known.into_iter();
            known
                .map(|(relay, r)| (relay, r.without_requests()))
                .collect()
        }
    };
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
    for (relay, removals) in removals {
        entry(of, relay, &other).removals = Some(removals);
    }
    for (relay, history) in history {
        entry(of, relay, &other).history = Some(history);
    }
    // the list has no such field
    if let Some(id) = relay {
        match arrived_first(r, id, &closed).await? {
            Ok(first) => entry(&mut all.of, id, &other).arrived_first = first,
            Err(word) => all.missing.push(("arrived_first", word)),
        }
    }
    Ok(all)
}

/// The authors that name each relay in their relay list at the insert day `day`, and the part of its pairs that come from
/// them. A relay that only one of the two tables has is here too.
async fn declared_by(
    r: Reads<'_>,
    relay: Option<u32>,
    day: u16,
) -> Result<HashMap<u32, DeclaredBy>, ReadError> {
    let sql = format!(
        "SELECT if(l.relay = 0, d.relay, l.relay) AS id, l.authors, d.events, d.declared \
         FROM (SELECT toUInt32OrZero(key) AS relay, sum(authors) AS authors \
               FROM bigbrotr.relay_list_stats WHERE class = 'relay'{} GROUP BY relay) AS l \
         FULL JOIN (SELECT relay, events, declared FROM bigbrotr.relay_declared WHERE relay != 0{}) AS d \
           ON d.relay = l.relay",
        relay.map_or_else(String::new, |id| format!(" AND key = '{id}'")),
        and_relay(relay)
    );
    let rows: Vec<(u32, u64, u64, u64)> = r.rows("authors that name a relay", &sql, &[]).await?;
    let of = |(id, authors, events, declared): (u32, u64, u64, u64)| {
        let by = DeclaredBy {
            authors,
            events_share: share(declared, events),
            as_of: date(day.into()),
        };
        (id, by)
    };
    Ok(rows.into_iter().map(of).collect())
}

/// What the audits measured of each relay: when one last compared it with the record, from `audited`, and its newest
/// horizon, by the rule of `bb.retention_horizon`. That of an anonymous session comes first: it is what a reader gets.
async fn keeps(
    r: Reads<'_>,
    relay: Option<u32>,
    audited: &HashMap<u32, i64>,
) -> Result<HashMap<u32, RelayKeeps>, ReadError> {
    let sql = format!(
        "SELECT canonical, x.1 AS observed_ms, intDiv(x.1, 1000) - toInt64(least(x.2, toUInt64(x.1))) AS horizon_s \
         FROM (SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) AS canonical, access, \
                      argMax((toUnixTimestamp64Milli(at), t_min), (toDate(at, 'UTC'), t_min, at)) AS x \
               FROM bigbrotr.retention WHERE t_min - t_from > 3 * 86400{} GROUP BY canonical, access) \
         ORDER BY access LIMIT 1 BY canonical",
        relay.map_or_else(String::new, |id| of_relays([id]))
    );
    let rows: Vec<(u32, i64, i64)> = r.rows("horizons of the relays", &sql, &[]).await?;
    let mut of: HashMap<u32, RelayKeeps> = HashMap::new();
    for (relay, at_ms) in audited {
        of.entry(*relay).or_default().audited_ms = Some(*at_ms);
    }
    for (relay, observed_ms, horizon_s) in rows {
        let keeps = of.entry(relay).or_default();
        keeps.audited_ms = keeps.audited_ms.max(Some(observed_ms));
        keeps.observed_ms = Some(observed_ms);
        keeps.horizon_s = Some(u64::try_from(horizon_s).unwrap_or(0));
    }
    Ok(of)
}

/// The direct messages that each relay gave with no login, in the 30 insert days up to the last closed one.
async fn without_auth(
    r: Reads<'_>,
    relay: Option<u32>,
    closed: &Closed,
) -> Result<Part<DmWithoutAuth>, ReadError> {
    if r.q.never_collects(&DIRECT) {
        return Ok(Err(MissingWord::NotCollected));
    }
    let Some(day) = closed.day("restricted_served") else {
        return Ok(Err(MissingWord::NotYet));
    };
    let first = day.saturating_sub(DAYS - 1);
    if closed.is_off((first, day)) {
        return Ok(Err(MissingWord::NotRecorded));
    }
    let sql = format!(
        "SELECT relay, sum(events) AS n FROM bigbrotr.restricted_served FINAL \
         WHERE kind IN ({}) AND ins BETWEEN {first} AND {day}{} GROUP BY relay HAVING n > 0",
        DIRECT.map(|k| k.to_string()).join(", "),
        and_relay(relay)
    );
    let rows: Vec<(u32, u64)> = r.rows("direct messages without AUTH", &sql, &[]).await?;
    let of = |(relay, events)| {
        let last = format!("{DAYS}d");
        let as_of = date(day.into());
        (
            relay,
            DmWithoutAuth {
                last,
                events,
                as_of,
            },
        )
    };
    Ok(Ok(rows.into_iter().map(of).collect()))
}

/// The events that each relay stopped serving in the last complete month at the insert day `day`, by the rule of
/// `bb.relay_removal_month`; `other` gets the empty month of a relay that no audit compared.
async fn removals(
    r: Reads<'_>,
    relay: Option<u32>,
    day: Option<u16>,
    other: &mut Collection,
) -> Result<Part<Removals>, ReadError> {
    let Some(day) = day else {
        return Ok(Err(MissingWord::NotYet));
    };
    let month = last_month(day);
    let sql = format!(
        "SELECT relay, sum(a), sum(b), sum(c), sum(d), sum(e), sum(f), sum(pass) \
         FROM (SELECT relay, w_month, sum(retention) AS a, sum(superseded) AS b, sum(deleted) AS c, \
                      sum(expired) AS d, sum(unexplained) AS e, sum(back) AS f, \
                      max(audited) AS pass \
               FROM bigbrotr.relay_removal_month FINAL WHERE ins <= {day} AND month = {month}{} \
               GROUP BY relay, w_month) \
         GROUP BY relay",
        and_relay(relay)
    );
    let rows: Vec<(u32, [u64; 7])> = r
        .rows::<(u32, u64, u64, u64, u64, u64, u64, u64)>("removals of the relays", &sql, &[])
        .await?
        .into_iter()
        .map(|(relay, a, b, c, d, e, f, g)| (relay, [a, b, c, d, e, f, g]))
        .collect();
    let object = |[
        retention,
        superseded,
        deleted,
        expired,
        unexplained,
        back,
        audited,
    ]: [u64; 7]| {
        let gone = GoneByCause {
            retention,
            superseded,
            deleted,
            expired,
            unexplained,
        };
        Removals::new(month_name(month), &gone, back, audited)
    };
    other.removals = Some(object([0; 7]));
    Ok(Ok(rows
        .into_iter()
        .map(|(relay, n)| (relay, object(n)))
        .collect()))
}

/// Why the removals of the last complete month at `day` have no number of `deleted`: the job classes those of a day by
/// the requests that the record has then (docs/spec/statistics.md#not-known).
fn without_requests(q: &Query, periods: &Periods, day: u16) -> Option<MissingWord> {
    let month = last_month(day);
    let mut days = first_day(month)..first_day(next_month(month));
    days.find_map(|day| {
        let mut kinds = REQUESTS.iter();
        kinds.find_map(|kind| {
            let known = periods.known_by_requests(&q.kinds, *kind, day, REMOVALS);
            known.err()
        })
    })
}

/// The live events of the last complete month on `relay`, and those that came from it first; no value for a relay that
/// delivered none.
async fn arrived_first(
    r: Reads<'_>,
    relay: u32,
    closed: &Closed,
) -> Result<Result<Option<ArrivedFirst>, MissingWord>, ReadError> {
    let Some(day) = closed.day("relay_first") else {
        return Ok(Err(MissingWord::NotYet));
    };
    let month = last_month(day);
    if closed
        .off(r, (month, month), day)
        .await?
        .contains_key(&month)
    {
        return Ok(Err(MissingWord::NotRecorded));
    }
    let sql = format!(
        "SELECT sum(arrived_live), sum(arrived_first) FROM bigbrotr.relay_first FINAL \
         WHERE relay = {relay} AND month = toDate({}) AND ins <= {day}",
        first_day(month)
    );
    let rows: Vec<(u64, u64)> = r.rows("first arrivals of a relay", &sql, &[]).await?;
    let of = |&(events, first): &(u64, u64)| {
        Some(ArrivedFirst {
            month: month_name(month),
            as_of: date(day.into()),
            events,
            first,
            share: share(first, events)?,
        })
    };
    Ok(Ok(rows.first().and_then(of)))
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
    /// When the last audit that compared the relay ended; 0 with none.
    audited: i64,
}

/// The history of each relay, of every address of it: its sessions up to now, by the rule that `coverage_span` and the
/// coverage document have for those up to the last closed day (docs/spec/statistics.md#coverage). What a session
/// covered counts whatever its status and its reason, as history never asks a covered window again. But a revisit of the
/// recent window and a live recovery are no history: neither has a say in the status, and a relay with nothing else has
/// no history. Beside it, when an audit that ended ok last compared each relay with the record.
async fn history(
    r: Reads<'_>,
    relay: Option<u32>,
) -> Result<(HashMap<u32, History>, HashMap<u32, i64>), ReadError> {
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
                maxIf((toUnixTimestamp64Milli(ended), id, toUInt8(status)), {HISTORY} AND NOT {REVISIT}) AS last, \
                maxIf(toUnixTimestamp64Milli(ended), method = 'neg' AND status = 'ok' AND compared > 0) AS audited \
         FROM bigbrotr.sessions FINAL \
         WHERE method IN ('req', 'neg') AND status != 'open' AND JSONHas(filter, 'until') \
           AND NOT JSONExtractBool(filter, 'present'){one} \
         GROUP BY canonical, access, method",
        none = u64::MAX
    );
    let rows: Vec<Sessions> = r.rows("sessions of the relays", &sql, &[]).await?;
    let sql = "SELECT DISTINCT arrayJoin(JSONExtract(arg, 'Array(UInt32)')) FROM bigbrotr.prune_log FINAL \
               WHERE what IN ('months', 'provenance', 'keep')";
    let removed: Vec<u32> = r.rows("removed months", sql, &[]).await?;
    let removed = union(removed.into_iter().map(of_partition));

    let mut of: HashMap<u32, Vec<Sessions>> = HashMap::new();
    let mut audited: HashMap<u32, i64> = HashMap::new();
    for row in rows {
        if row.audited > 0 {
            let at = audited.entry(row.canonical).or_default();
            *at = row.audited.max(*at);
        }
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
    Ok((all, audited))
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
