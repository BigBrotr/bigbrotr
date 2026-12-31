//! `relay_status`: one row per relay. Four writers share it, each with its own columns:
//!
//! - the 10 s tick of collect writes the `Tick` columns and adds what it asked of each relay to the day counters, in
//!   one statement for all relays, only for those with a new value or a count (`upsert_counted`);
//! - the role that gets a refusal writes the host pause into every row of the host (`pause_host`,
//!   docs/spec/collect.md#backoff), and the census the pause of the 403 rule (`pause_403`, `end_403`);
//! - the census writes `refused_since`, in a statement of its own (`refused_since`): no tick, which writes from a row
//!   read earlier, can write over it (docs/spec/census.md#registry-writes);
//! - every role and the CLI count each new connection before its dial (`count_connection`) and give back one that never
//!   reached the relay (`give_back`); the census at its own tick and the CLI add their requests and refusals
//!   (`add_asked`, docs/spec/collect.md#limits).
//!
//! The counts of a day are per host by sum: each row counts its own relay (`read_host`). The budget of new connections
//! has a time of the relay here and one of the host in `host`: a sum would come back faster with each relay of a
//! host. Day counters: `conns_day`, `requests_day`, `refusals_day` and `spot_checks_day` start again at 0 when the UTC
//! day changes (docs/spec/data.md#postgresql).

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::RelayId;
use bigbrotr_core::asks::Asked;
use bigbrotr_core::doc::HistoryState;
use bigbrotr_core::pace::{Conns, HOST_CONNS, Pace, RELAY_CONNS};
use bigbrotr_core::unix_ms;
use schemars::JsonSchema;
use serde::Deserialize;
use tokio_postgres::types::ToSql;
use tokio_postgres::{GenericClient, Row};

use super::{get, json, json_text, text_enum};
use crate::applied::STALE_MS;
use crate::governor::QUOTA_USED;
use crate::{Error, pg_error};

text_enum! {
    /// The socket state of docs/spec/collect.md#backoff.
    #[derive(Deserialize, JsonSchema)]
    #[serde(rename_all = "lowercase")]
    Socket {
        Probe = "probe",
        Connected = "connected",
        /// Waiting on the failure or violation wait.
        Backoff = "backoff",
        /// Its host is paused.
        Refused = "refused",
        /// The new connections of the relay or of its host are spent: it waits for the next one to come back.
        Spent = "spent",
        /// No live socket: live budget, address cap or traffic limit.
        Revisit = "revisit",
    }
}

text_enum! {
    /// Why collect keeps no live connection to a relay (docs/spec/collect.md#no-live): a limit leaves it no live place, or
    /// the relay refuses what live asks, until a probe says otherwise.
    NoLive {
        /// The collect share holds no more live sockets.
        LiveBudget = "live_budget",
        /// Each address of the relay has all its live sockets.
        AddressCap = "address_cap",
        /// `transfer_per_month` has no bytes for its live traffic (docs/spec/flow.md#live-cap).
        TrafficLimit = "traffic_limit",
        /// It lets only a known key read.
        AuthRequired = "auth_required",
        /// It closed the last live `REQ` with `blocked:`.
        Blocked = "blocked",
        /// It refuses a question for all events (`broad_filters_refused`).
        BroadFiltersRefused = "broad_filters_refused",
    }
}

text_enum! {
    /// The history class from the probe (docs/spec/collect.md#class).
    Class {
        Nip77 = "nip77",
        Paged = "paged",
        Live = "live",
    }
}

impl NoLive {
    /// Whether the relay refuses what live asks, so that a live place is of no use to it.
    pub fn refuses(self) -> bool {
        match self {
            NoLive::AuthRequired | NoLive::Blocked | NoLive::BroadFiltersRefused => true,
            NoLive::LiveBudget | NoLive::AddressCap | NoLive::TrafficLimit => false,
        }
    }
}

impl From<Class> for bigbrotr_core::Class {
    fn from(class: Class) -> Self {
        match class {
            Class::Nip77 => Self::Nip77,
            Class::Paged => Self::Paged,
            Class::Live => Self::Live,
        }
    }
}

text_enum! {
    /// The outcome of the last new connection, any role.
    Outcome {
        Answered = "answered",
        Failed = "failed",
        Refused = "refused",
    }
}

text_enum! {
    /// The kinds that a request asks and that the relay took: of the live subscription
    /// (docs/spec/collect.md#live-filter), and of history (docs/spec/collect.md#class).
    ReqFilter {
        /// The kinds that the configuration names, or all but those that it skips.
        Kept = "kept",
        /// The kinds that the kind registry names or the record holds.
        Known = "known",
        /// Those with no private kind.
        Public = "public",
        /// Every kind: the relay takes no list.
        All = "all",
    }
}

/// The socket state of a row that a count or a pause creates before the first tick: every relay starts from the
/// probe (docs/spec/collect.md#backoff).
const NEW_SOCKET: Socket = Socket::Probe;

/// The columns of the tick with their types, in the order of `Tick`. `jsonb` columns bind as text (`super::Json`).
const TICK: [(&str, &str); 33] = [
    ("socket", "text"),
    ("class", "text"),
    ("probed_at", "timestamptz"),
    ("page", "integer"),
    ("depth_limit", "bigint"),
    ("auth_required", "boolean"),
    ("outcome", "text"),
    ("outcome_reason", "text"),
    ("outcome_at", "timestamptz"),
    ("failed_run", "smallint"),
    ("spot_checks_day", "jsonb"),
    ("broad_filters_refused", "boolean"),
    ("attempts", "integer"),
    ("next_attempt", "timestamptz"),
    ("last_error", "text"),
    ("live_rate", "real"),
    ("live_event_at", "timestamptz"),
    ("live_filter", "text"),
    ("given_at", "bigint"),
    ("bucket", "real"),
    ("read_pause_ms", "bigint"),
    ("credit_bytes", "bigint"),
    ("served_today", "bigint"),
    ("cold_bytes", "bigint"),
    ("pinned", "bigint"),
    ("wanted", "integer"),
    ("invalid", "jsonb"),
    ("silence_closes", "integer"),
    ("seen_on_no_other", "real"),
    ("no_live", "text"),
    ("history", "text"),
    ("open_found", "jsonb"),
    ("leaves_out_at", "timestamptz"),
];

/// The columns that the 10 s tick of collect writes. Meanings: docs/spec/data.md#postgresql.
#[derive(Clone, Debug, PartialEq)]
pub struct Tick {
    pub relay: i32,
    pub socket: Socket,
    pub class: Option<Class>,
    pub probed_at: Option<SystemTime>,
    pub page: Option<i32>,
    pub depth_limit: Option<i64>,
    pub auth_required: Option<bool>,
    pub outcome: Option<Outcome>,
    pub outcome_reason: Option<String>,
    pub outcome_at: Option<SystemTime>,
    pub failed_run: i16,
    pub spot_checks_day: Option<serde_json::Value>,
    pub broad_filters_refused: Option<bool>,
    pub attempts: i32,
    pub next_attempt: Option<SystemTime>,
    pub last_error: Option<String>,
    pub live_rate: Option<f32>,
    pub live_event_at: Option<SystemTime>,
    pub live_filter: Option<ReqFilter>,
    pub given_at: Option<i64>,
    pub bucket: Option<f32>,
    pub read_pause_ms: Option<i64>,
    pub credit_bytes: Option<i64>,
    pub served_today: Option<i64>,
    pub cold_bytes: Option<i64>,
    pub pinned: Option<i64>,
    pub wanted: Option<i32>,
    pub invalid: Option<serde_json::Value>,
    pub silence_closes: Option<i32>,
    pub seen_on_no_other: Option<f32>,
    pub no_live: Option<NoLive>,
    pub history: Option<HistoryState>,
    /// The copies so far of each open session, by its id.
    pub open_found: Option<serde_json::Value>,
    pub leaves_out_at: Option<SystemTime>,
}

impl Tick {
    /// A relay that the tick has seen nothing of yet: socket state `probe`, every value unknown.
    pub fn new(relay: i32) -> Tick {
        Tick {
            relay,
            socket: NEW_SOCKET,
            class: None,
            probed_at: None,
            page: None,
            depth_limit: None,
            auth_required: None,
            outcome: None,
            outcome_reason: None,
            outcome_at: None,
            failed_run: 0,
            spot_checks_day: None,
            broad_filters_refused: None,
            attempts: 0,
            next_attempt: None,
            last_error: None,
            live_rate: None,
            live_event_at: None,
            live_filter: None,
            given_at: None,
            bucket: None,
            read_pause_ms: None,
            credit_bytes: None,
            served_today: None,
            cold_bytes: None,
            pinned: None,
            wanted: None,
            invalid: None,
            silence_closes: None,
            seen_on_no_other: None,
            no_live: None,
            history: None,
            open_found: None,
            leaves_out_at: None,
        }
    }
}

/// The whole row.
#[derive(Clone, Debug, PartialEq)]
pub struct RelayStatus {
    /// The time of the last tick that wrote the row, or of the count or pause that made it.
    pub at: SystemTime,
    pub tick: Tick,
    /// The host pause: its end and its current wait in seconds.
    pub refused_until: Option<SystemTime>,
    pub refused_wait: Option<i32>,
    /// The pause is that of the 403 rule (`pause_403`), not one that the relay asked for.
    pub refused_daily: bool,
    /// The first refused round of the current run of refusals, as the census wrote it (`refused_since`).
    pub refused_since: Option<SystemTime>,
    /// When every new connection of the budget of the relay is back (`pace::RELAY_CONNS`).
    pub conns_full: Option<SystemTime>,
    /// The UTC day of the day counters, days since 1970-01-01.
    pub day: Option<i32>,
    pub conns_day: i32,
    pub requests_day: i32,
    /// Refusals by answer (`Refusal::key`).
    pub refusals_day: Option<serde_json::Value>,
}

/// The counts of one host at one time, the sums over the rows of its relays, each counted only in its current day; and
/// the budget and the pause that a new connection to the host must obey.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostStatus {
    pub refused_until: Option<SystemTime>,
    pub refused_wait: Option<i32>,
    /// When every new connection of the budget of the host is back (`pace::HOST_CONNS`).
    pub conns_full: Option<SystemTime>,
    /// The pace that collect found of the host; `None`: none yet.
    pub pace: Option<Pace>,
    pub conns_day: i64,
    pub requests_day: i64,
    pub refusals_day: i64,
    /// The live sockets of collect to the host (`connected`).
    pub sockets: i64,
}

/// The day counters in the `SET` of a statement that adds `EXCLUDED` to the row `s`: counts of a later day than the
/// row's start that day, and counts of an earlier one (a slower clock of another role) are added to the row's, never
/// reset it. An `EXCLUDED.day` that is null adds nothing.
const ADD_DAY: &str = "\
    conns_day = CASE WHEN EXCLUDED.day > coalesce(s.day, '-infinity') THEN EXCLUDED.conns_day \
                ELSE s.conns_day + EXCLUDED.conns_day END, \
    requests_day = CASE WHEN EXCLUDED.day > coalesce(s.day, '-infinity') THEN EXCLUDED.requests_day \
                   ELSE s.requests_day + EXCLUDED.requests_day END, \
    refusals_day = CASE WHEN EXCLUDED.day > coalesce(s.day, '-infinity') THEN EXCLUDED.refusals_day \
                   WHEN EXCLUDED.refusals_day IS NULL THEN s.refusals_day \
                   ELSE (SELECT jsonb_object_agg(answer, n) FROM ( \
                           SELECT answer, sum(n::bigint) AS n FROM ( \
                             SELECT * FROM jsonb_each_text(coalesce(s.refusals_day, '{}')) \
                             UNION ALL SELECT * FROM jsonb_each_text(EXCLUDED.refusals_day)) both_of(answer, n) \
                           GROUP BY answer) sums) END, \
    day = greatest(s.day, EXCLUDED.day)";

fn upsert_sql() -> &'static str {
    static SQL: OnceLock<String> = OnceLock::new();
    SQL.get_or_init(|| {
        let each = |of: &dyn Fn(&str, &str) -> String| -> String {
            let all: Vec<String> = TICK.iter().map(|(c, ty)| of(c, ty)).collect();
            all.join(", ")
        };
        // An array of `jsonb` binds as one of text.
        let ticks = TICK.map(|(_, ty)| if ty == "jsonb" { "text" } else { ty });
        let bound: Vec<String> = ["timestamptz", "integer"]
            .into_iter()
            .chain(ticks)
            .chain(["integer", "integer", "text"])
            .zip(1..)
            .map(|(ty, i)| format!("${i}::{ty}[]"))
            .collect();
        // `at` alone changes at each tick: a row is written only when a value changed or a count came. The unchanged
        // ones are left out before the insert, whose conflict would lock each of them, a write of its own. In the order
        // of the relays, so two statements over many rows never wait for each other (`pause_host`).
        format!(
            "INSERT INTO relay_status AS s (relay, at, {columns}, day, requests_day, refusals_day) \
             SELECT t.relay, t.at, {new}, DATE '1970-01-01' + t.day, coalesce(t.requests, 0), t.refusals::jsonb \
             FROM unnest({bound}) AS t (at, relay, {columns}, day, requests, refusals) \
             LEFT JOIN relay_status o ON o.relay = t.relay \
             WHERE o.relay IS NULL OR t.day IS NOT NULL OR ({old}) IS DISTINCT FROM ({new}) \
             ORDER BY t.relay \
             ON CONFLICT (relay) DO UPDATE SET at = EXCLUDED.at, {set}, {ADD_DAY}",
            columns = each(&|c, _| c.to_owned()),
            new = each(&|c, ty| match ty {
                "jsonb" => format!("t.{c}::jsonb"),
                _ => format!("t.{c}"),
            }),
            bound = bound.join(", "),
            old = each(&|c, _| format!("o.{c}")),
            set = each(&|c, _| format!("{c} = EXCLUDED.{c}")),
        )
    })
}

/// `upsert_counted` with no counts.
pub async fn upsert_changed(
    c: &impl GenericClient,
    at: SystemTime,
    ticks: &[Tick],
) -> Result<u64, Error> {
    upsert_counted(c, at, ticks, &[], &HashMap::new()).await
}

/// Writes the tick of each relay of `ticks` at `at`, and each of `left` at the time beside it, in one statement: a new
/// row, or the tick columns of a row whose values differ; and the counts of `asked` by relay on top of the day counters
/// of the row (`today`). With no change and no count it writes nothing. The pause is never touched. Returns the rows
/// written; a relay of `asked` that has no tick is left out.
pub async fn upsert_counted(
    c: &impl GenericClient,
    at: SystemTime,
    ticks: &[Tick],
    left: &[(SystemTime, Tick)],
    asked: &HashMap<RelayId, Asked>,
) -> Result<u64, Error> {
    let rows: Vec<(SystemTime, &Tick)> = (ticks.iter().map(|t| (at, t)))
        .chain(left.iter().map(|(at, t)| (*at, t)))
        .collect();
    if rows.is_empty() {
        return Ok(0);
    }
    let step = "upsert relay status rows";
    let statement = c.prepare(upsert_sql()).await.map_err(pg_error(step))?;
    let asked = |t: &Tick| {
        let a = asked.get(&RelayId(u32::try_from(t.relay).ok()?));
        a.filter(today(at))
    };
    let params: [&(dyn ToSql + Sync); 38] = [
        &rows.iter().map(|(at, _)| *at).collect::<Vec<_>>(),
        &column(&rows, |t| t.relay),
        &column(&rows, |t| t.socket.as_str()),
        &column(&rows, |t| t.class.map(Class::as_str)),
        &column(&rows, |t| t.probed_at),
        &column(&rows, |t| t.page),
        &column(&rows, |t| t.depth_limit),
        &column(&rows, |t| t.auth_required),
        &column(&rows, |t| t.outcome.map(Outcome::as_str)),
        &column(&rows, |t| t.outcome_reason.as_deref()),
        &column(&rows, |t| t.outcome_at),
        &column(&rows, |t| t.failed_run),
        &column(&rows, |t| json_text(t.spot_checks_day.as_ref())),
        &column(&rows, |t| t.broad_filters_refused),
        &column(&rows, |t| t.attempts),
        &column(&rows, |t| t.next_attempt),
        &column(&rows, |t| t.last_error.as_deref()),
        &column(&rows, |t| t.live_rate),
        &column(&rows, |t| t.live_event_at),
        &column(&rows, |t| t.live_filter.map(ReqFilter::as_str)),
        &column(&rows, |t| t.given_at),
        &column(&rows, |t| t.bucket),
        &column(&rows, |t| t.read_pause_ms),
        &column(&rows, |t| t.credit_bytes),
        &column(&rows, |t| t.served_today),
        &column(&rows, |t| t.cold_bytes),
        &column(&rows, |t| t.pinned),
        &column(&rows, |t| t.wanted),
        &column(&rows, |t| json_text(t.invalid.as_ref())),
        &column(&rows, |t| t.silence_closes),
        &column(&rows, |t| t.seen_on_no_other),
        &column(&rows, |t| t.no_live.map(NoLive::as_str)),
        &column(&rows, |t| t.history.map(HistoryState::as_str)),
        &column(&rows, |t| json_text(t.open_found.as_ref())),
        &column(&rows, |t| t.leaves_out_at),
        &column(&rows, |t| asked(t).map(day)),
        &column(&rows, |t| asked(t).map(requests)),
        &column(&rows, |t| asked(t).and_then(refusals)),
    ];
    c.execute(&statement, &params).await.map_err(pg_error(step))
}

/// Adds the counts of `asked` at `at` on top of the day counters of the rows of the relays (`today`), in one statement.
/// A relay with no row gets one; a new day starts the spot checks of collect again too. Returns the rows written.
pub async fn add_asked(
    c: &impl GenericClient,
    at: SystemTime,
    asked: &HashMap<RelayId, Asked>,
) -> Result<u64, Error> {
    let (relays, counts): (Vec<i64>, Vec<&Asked>) = (asked.iter())
        .filter(|(_, a)| today(at)(a))
        .map(|(r, a)| (i64::from(r.0), a))
        .unzip();
    if relays.is_empty() {
        return Ok(0);
    }
    let days: Vec<i32> = counts.iter().copied().map(day).collect();
    let sent: Vec<i32> = counts.iter().copied().map(requests).collect();
    let refused: Vec<Option<String>> = counts.iter().copied().map(refusals).collect();
    c.execute(
        &format!(
            "INSERT INTO relay_status AS s (relay, at, socket, attempts, day, requests_day, refusals_day) \
             SELECT relay, $1, $2, 0, DATE '1970-01-01' + day, requests, refusals::jsonb \
             FROM unnest($3::bigint[], $4::integer[], $5::integer[], $6::text[]) \
               AS t (relay, day, requests, refusals) ORDER BY relay \
             ON CONFLICT (relay) DO UPDATE SET \
               spot_checks_day = CASE WHEN s.day >= EXCLUDED.day THEN s.spot_checks_day END, {ADD_DAY}"
        ),
        &[&at, &NEW_SOCKET.as_str(), &relays, &days, &sent, &refused],
    )
    .await
    .map_err(pg_error("add to the day counters of the relay status rows"))
}

/// Whether counts are still to add at `at`. Those of a day that is over by the clock of their own process are not: that
/// day ended in the row too, and the row may count the next one already.
fn today(at: SystemTime) -> impl Fn(&&Asked) -> bool {
    let today = unix_ms(at).div_euclid(86_400_000);
    move |a| a.day >= today
}

/// The UTC day of `a`, days since 1970-01-01; past the range of the column, its end.
fn day(a: &Asked) -> i32 {
    i32::try_from(a.day).unwrap_or(i32::MAX)
}

fn requests(a: &Asked) -> i32 {
    i32::try_from(a.requests).unwrap_or(i32::MAX)
}

/// The refusals of `a` by answer, as JSON; `None` with none.
fn refusals(a: &Asked) -> Option<String> {
    (!a.refusals.is_empty()).then(|| serde_json::json!(a.refusals).to_string())
}

/// One column of the ticks of `rows`, as an array.
fn column<'t, T>(rows: &[(SystemTime, &'t Tick)], of: impl Fn(&'t Tick) -> T) -> Vec<T> {
    rows.iter().map(|(_, t)| of(t)).collect()
}

/// A row with the URL of its relay, as `list` gives it.
#[derive(Clone, Debug, PartialEq)]
pub struct Listed {
    /// The stored text of the registry.
    pub url: String,
    pub row: RelayStatus,
    /// `HostStatus::conns_full` of its host.
    pub host_conns_full: Option<SystemTime>,
    /// The pace that collect found of its host; `None`: none yet.
    pub host_pace: Option<Pace>,
}

/// The one read of the rows: the columns of `decode`, with the URL of each relay, in relay order. `filter` is the
/// `WHERE` clause of the caller. A relay with no row gives a row of nulls, so a filter that names no `s` column
/// tells "no relay" from "no row".
fn select_sql(filter: &str) -> String {
    let tick: Vec<String> = TICK.iter().map(|(c, _)| format!("s.{c}")).collect();
    format!(
        "SELECT s.relay, r.url, s.at, s.refused_until, s.refused_wait, s.conns_full, h.conns_full, \
           s.day - DATE '1970-01-01', s.conns_day, s.requests_day, s.refusals_day, \
           s.refused_since, s.refused_daily, {}, \
           h.pace, h.pace_refused, h.pace_refused_until \
         FROM relay r LEFT JOIN relay_status s ON s.relay = r.id LEFT JOIN host h ON h.id = r.host {filter} \
         ORDER BY s.relay",
        tick.join(", ")
    )
}

/// A row of `select_sql`.
fn decode(r: &Row, at: &str) -> Result<Listed, Error> {
    // The tick columns start after the 13 others, in the order of TICK.
    let t = |i: usize| 13 + i;
    let tick = Tick {
        relay: get(r, 0, at)?,
        socket: get(r, t(0), at)?,
        class: get(r, t(1), at)?,
        probed_at: get(r, t(2), at)?,
        page: get(r, t(3), at)?,
        depth_limit: get(r, t(4), at)?,
        auth_required: get(r, t(5), at)?,
        outcome: get(r, t(6), at)?,
        outcome_reason: get(r, t(7), at)?,
        outcome_at: get(r, t(8), at)?,
        failed_run: get(r, t(9), at)?,
        spot_checks_day: json(r, t(10), at)?,
        broad_filters_refused: get(r, t(11), at)?,
        attempts: get(r, t(12), at)?,
        next_attempt: get(r, t(13), at)?,
        last_error: get(r, t(14), at)?,
        live_rate: get(r, t(15), at)?,
        live_event_at: get(r, t(16), at)?,
        live_filter: get(r, t(17), at)?,
        given_at: get(r, t(18), at)?,
        bucket: get(r, t(19), at)?,
        read_pause_ms: get(r, t(20), at)?,
        credit_bytes: get(r, t(21), at)?,
        served_today: get(r, t(22), at)?,
        cold_bytes: get(r, t(23), at)?,
        pinned: get(r, t(24), at)?,
        wanted: get(r, t(25), at)?,
        invalid: json(r, t(26), at)?,
        silence_closes: get(r, t(27), at)?,
        seen_on_no_other: get(r, t(28), at)?,
        no_live: get(r, t(29), at)?,
        history: history(get(r, t(30), at)?),
        open_found: json(r, t(31), at)?,
        leaves_out_at: get(r, t(32), at)?,
    };
    Ok(Listed {
        url: get(r, 1, at)?,
        row: RelayStatus {
            at: get(r, 2, at)?,
            tick,
            refused_until: get(r, 3, at)?,
            refused_wait: get(r, 4, at)?,
            refused_daily: get(r, 12, at)?,
            refused_since: get(r, 11, at)?,
            conns_full: get(r, 5, at)?,
            day: get(r, 7, at)?,
            conns_day: get(r, 8, at)?,
            requests_day: get(r, 9, at)?,
            refusals_day: json(r, 10, at)?,
        },
        host_conns_full: get(r, 6, at)?,
        host_pace: host_pace(r, t(TICK.len()), at)?,
    })
}

/// The value of the column `history`, whose `CHECK` holds the words of the enum.
fn history(word: Option<&str>) -> Option<HistoryState> {
    let word = word?;
    HistoryState::ALL.into_iter().find(|s| s.as_str() == word)
}

/// Whether collect asks now. It changes with each tick of collect, and when the ticks end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Asking {
    /// The time of the last tick; `None`: collect never ran.
    pub at_ms: Option<i64>,
    /// It ticks now.
    pub runs: bool,
    /// It runs, and the disk and `transfer_per_month` let it ask.
    asks: bool,
}

/// What collect says of the history of the relays.
#[derive(Clone, Debug, Default)]
pub struct Histories {
    /// Of each relay that it reads.
    pub of: HashMap<RelayId, HistoryState>,
    pub now: Asking,
}

impl Histories {
    /// The state of `relay` now: one that is asked is `stopped` while nothing is asked.
    pub fn state(&self, relay: RelayId) -> Option<HistoryState> {
        self.of.get(&relay).map(|state| match state {
            HistoryState::Asking if !self.now.asks => HistoryState::Stopped,
            state => *state,
        })
    }
}

/// `Asking` at `now_ms`.
pub async fn asking(c: &impl GenericClient, now_ms: i64) -> Result<Asking, Error> {
    let at = "read whether history is asked";
    let tick = c
        .query_opt(
            "SELECT (stages #>> '{collect,at_ms}')::bigint, stages #> '{collect,stopped}' = 'true', \
                    guard = 'none' AND stages -> 'store' -> $1::text IS DISTINCT FROM 'true' \
             FROM governor WHERE stages ? 'collect'",
            &[&QUOTA_USED],
        )
        .await
        .map_err(pg_error(at))?;
    let Some(r) = &tick else {
        return Ok(Asking::default());
    };
    let at_ms: Option<i64> = get(r, 0, at)?;
    let is_stopped: Option<bool> = get(r, 1, at)?;
    let ticks = |at_ms: i64| now_ms.saturating_sub(at_ms) <= STALE_MS;
    let runs = is_stopped != Some(true) && at_ms.is_some_and(ticks);
    Ok(Asking {
        at_ms,
        runs,
        asks: runs && get(r, 2, at)?,
    })
}

/// `Histories` at `now_ms`.
pub async fn histories(c: &impl GenericClient, now_ms: i64) -> Result<Histories, Error> {
    let at = "read the history of the relays";
    let mut all = Histories {
        now: asking(c, now_ms).await?,
        ..Histories::default()
    };
    let sql = "SELECT relay, history FROM relay_status WHERE history IS NOT NULL";
    for r in &c.query(sql, &[]).await.map_err(pg_error(at))? {
        let relay: i32 = get(r, 0, at)?;
        if let (Ok(relay), Some(state)) = (u32::try_from(relay), history(get(r, 1, at)?)) {
            all.of.insert(RelayId(relay), state);
        }
    }
    Ok(all)
}

/// The three pace columns of a host, from the column `first` of the row on.
fn host_pace(r: &Row, first: usize, at: &str) -> Result<Option<Pace>, Error> {
    let pace: Option<i16> = get(r, first, at)?;
    let refused: Option<i16> = get(r, first + 1, at)?;
    let until: Option<SystemTime> = get(r, first + 2, at)?;
    let of = |n: i16| u32::from(n.unsigned_abs());
    Ok(pace.map(|n| Pace {
        per_minute: of(n),
        refused: refused.map(of).zip(until.map(unix_ms)),
    }))
}

fn time(unix_ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(unix_ms).unwrap_or(0))
}

/// Writes what collect found of the pace of each host, by name, in one statement. A host of no row is left out.
pub async fn write_paces(c: &impl GenericClient, paces: &[(String, Pace)]) -> Result<(), Error> {
    let n = |n: u32| i16::try_from(n).unwrap_or(i16::MAX);
    let names: Vec<&str> = paces.iter().map(|(name, _)| name.as_str()).collect();
    let pace: Vec<i16> = paces.iter().map(|(_, p)| n(p.per_minute)).collect();
    let refused = || paces.iter().map(|(_, p)| p.refused);
    let at: Vec<Option<i16>> = refused().map(|r| r.map(|(at, _)| n(at))).collect();
    let until: Vec<Option<SystemTime>> = refused().map(|r| r.map(|(_, ms)| time(ms))).collect();
    c.execute(
        "UPDATE host SET pace = t.pace, pace_refused = t.refused, pace_refused_until = t.until \
         FROM unnest($1::text[], $2::smallint[], $3::smallint[], $4::timestamptz[]) AS t (name, pace, refused, until) \
         WHERE host.name = t.name",
        &[&names, &pace, &at, &until],
    )
    .await
    .map_err(pg_error("write the paces of the hosts"))?;
    Ok(())
}

/// The row of `relay`, or `None` before its first write.
pub async fn read(c: &impl GenericClient, relay: i32) -> Result<Option<RelayStatus>, Error> {
    let at = "read a relay status row";
    let row = c
        .query_opt(select_sql("WHERE s.relay = $1").as_str(), &[&relay])
        .await
        .map_err(pg_error(at))?;
    row.map(|r| decode(&r, at).map(|l| l.row)).transpose()
}

/// The row of the relay whose stored URL is `url`, in one statement: `None` when no relay has the URL, `Some(None)`
/// for a relay with no row yet.
pub async fn read_url(
    c: &impl GenericClient,
    url: &str,
) -> Result<Option<Option<RelayStatus>>, Error> {
    let at = "read the relay status row of a URL";
    of_relay(c, "WHERE r.url = $1", &url, at).await
}

/// As `read_url`, of the relay `relay` while the census measures it: `None` also in the state `alias` or `blocked`.
pub async fn read_measured(
    c: &impl GenericClient,
    relay: i32,
) -> Result<Option<Option<RelayStatus>>, Error> {
    let filter = "WHERE r.id = $1 AND r.state IN ('active', 'dormant')";
    of_relay(c, filter, &relay, "read the status row of a measured relay").await
}

async fn of_relay(
    c: &impl GenericClient,
    filter: &str,
    key: &(dyn ToSql + Sync),
    at: &str,
) -> Result<Option<Option<RelayStatus>>, Error> {
    let row = c
        .query_opt(select_sql(filter).as_str(), &[key])
        .await
        .map_err(pg_error(at))?;
    row.map(|r| {
        let relay: Option<i32> = get(&r, 0, at)?;
        relay.map(|_| decode(&r, at).map(|l| l.row)).transpose()
    })
    .transpose()
}

/// Every row, with the URL of its relay, in relay order, in one statement: one snapshot, so the rows that one
/// transaction wrote are all in it or none.
pub async fn list(c: &impl GenericClient) -> Result<Vec<Listed>, Error> {
    let at = "read the relay status rows";
    let rows = c
        .query(select_sql("WHERE s.relay IS NOT NULL").as_str(), &[])
        .await
        .map_err(pg_error(at))?;
    rows.iter().map(|r| decode(r, at)).collect()
}

/// Each relay with a `given_at`, and that second.
pub async fn given(c: &impl GenericClient) -> Result<Vec<(RelayId, u64)>, Error> {
    let at = "read when each relay gave an event";
    let sql = "SELECT relay, given_at FROM relay_status WHERE given_at IS NOT NULL ORDER BY relay";
    let rows = c.query(sql, &[]).await.map_err(pg_error(at))?;
    rows.iter()
        .map(|r| {
            let (relay, given): (i32, i64) = (get(r, 0, at)?, get(r, 1, at)?);
            let relay = RelayId(u32::try_from(relay).unwrap_or(0));
            Ok((relay, u64::try_from(given).unwrap_or(0)))
        })
        .collect()
}

/// The relays whose row has the socket state `connected`.
pub async fn connected(c: &impl GenericClient) -> Result<HashSet<RelayId>, Error> {
    let step = "read the relays with a live socket";
    let sql = "SELECT relay FROM relay_status WHERE socket = 'connected'";
    let rows = c.query(sql, &[]).await.map_err(pg_error(step))?;
    let ids = rows.iter().map(|r| get::<i32>(r, 0, step));
    ids.filter_map(|id| id.map(|id| u32::try_from(id).ok().map(RelayId)).transpose())
        .collect()
}

/// The rows of `list` that an alert rule reads at `at`: those of the `active` relays, for their shares, and those that
/// counted something on that UTC day, for the refusals of the hosts. The rest is most of the registry: relays that no
/// one asks.
pub async fn of_rules(c: &impl GenericClient, at: SystemTime) -> Result<Vec<Listed>, Error> {
    let step = "read the relay status rows of the alert rules";
    let filter = "WHERE s.relay IS NOT NULL \
                    AND (r.state = 'active' OR s.day = ($1::timestamptz AT TIME ZONE 'UTC')::date)";
    c.query(select_sql(filter).as_str(), &[&at])
        .await
        .map_err(pg_error(step))?
        .iter()
        .map(|r| decode(r, step))
        .collect()
}

/// The rows of the relays in the state `active` whose socket is in `backoff`, `spent` or `revisit`, or whose host is
/// paused at `at`: an actor that ended leaves the last socket state in the row of a relay that collect no longer asks.
pub async fn out_of_live(c: &impl GenericClient, at: SystemTime) -> Result<Vec<Listed>, Error> {
    let step = "read the relays without a live socket";
    let filter = "WHERE r.state = 'active' \
                    AND (s.socket IN ('backoff', 'spent', 'revisit') OR s.no_live IS NOT NULL OR s.refused_until > $1)";
    c.query(select_sql(filter).as_str(), &[&at])
        .await
        .map_err(pg_error(step))?
        .iter()
        .map(|r| decode(r, step))
        .collect()
}

/// The counts, the budget and the pause of `host` at `at`, in one statement. A row whose day is not the one of `at`
/// counts 0.
pub async fn read_host(
    c: &impl GenericClient,
    host: i32,
    at: SystemTime,
) -> Result<HostStatus, Error> {
    let step = "read the status of a host";
    let r = c
        .query_one(
            "SELECT max(s.refused_until), max(s.refused_wait), \
               (SELECT conns_full FROM host WHERE id = $1), \
               coalesce(sum(s.conns_day) FILTER (WHERE s.day = ($2::timestamptz AT TIME ZONE 'UTC')::date), 0)::bigint, \
               coalesce(sum(s.requests_day) FILTER (WHERE s.day = ($2::timestamptz AT TIME ZONE 'UTC')::date), 0)::bigint, \
               coalesce(sum(f.n) FILTER (WHERE s.day = ($2::timestamptz AT TIME ZONE 'UTC')::date), 0)::bigint, \
               count(*) FILTER (WHERE s.socket = 'connected'), \
               (SELECT pace FROM host WHERE id = $1), (SELECT pace_refused FROM host WHERE id = $1), \
               (SELECT pace_refused_until FROM host WHERE id = $1) \
             FROM relay_status s JOIN relay ON relay.id = s.relay \
             LEFT JOIN LATERAL (SELECT sum(value::bigint) AS n FROM jsonb_each_text(s.refusals_day)) f ON true \
             WHERE relay.host = $1",
            &[&host, &at],
        )
        .await
        .map_err(pg_error(step))?;
    Ok(HostStatus {
        refused_until: get(&r, 0, step)?,
        refused_wait: get(&r, 1, step)?,
        conns_full: get(&r, 2, step)?,
        conns_day: get(&r, 3, step)?,
        requests_day: get(&r, 4, step)?,
        refusals_day: get(&r, 5, step)?,
        sockets: get(&r, 6, step)?,
        pace: host_pace(&r, 7, step)?,
    })
}

/// Writes the pause of `host`, its end `until` and its wait in seconds, into the row of every relay of the host, in
/// one statement, so a read of any one row obeys it. A relay without a row gets one. A row keeps the later end of two
/// pauses, with the wait of that end (the larger wait of two equal ends), so a pause written late never shortens a
/// newer one and two writers end with the same row in either order (docs/spec/collect.md#backoff, rule 1). A pause that
/// begins at `at` is not of the 403 rule; one that runs then and only gets longer stays what it was. The rows are taken
/// in relay order, so two pauses of one host at once never deadlock. Returns the rows written.
pub async fn pause_host(
    c: &impl GenericClient,
    host: i32,
    at: SystemTime,
    until: SystemTime,
    wait: i32,
) -> Result<u64, Error> {
    // In SET, `s` is the row before the statement: each column compares with the old end.
    let wait_of_the_end = "CASE \
         WHEN s.refused_until IS NULL OR EXCLUDED.refused_until > s.refused_until THEN EXCLUDED.refused_wait \
         WHEN EXCLUDED.refused_until = s.refused_until THEN greatest(s.refused_wait, EXCLUDED.refused_wait) \
         ELSE s.refused_wait END";
    let runs = "s.refused_daily AND s.refused_until > EXCLUDED.at";
    pause(c, host, at, (until, wait, false), (wait_of_the_end, runs)).await
}

/// `pause_host`, of the 403 rule when `daily`, with `wait_sql` and `daily_sql` for the wait and the rule of a row that
/// has a pause already.
async fn pause(
    c: &impl GenericClient,
    host: i32,
    at: SystemTime,
    (until, wait, daily): (SystemTime, i32, bool),
    (wait_sql, daily_sql): (&str, &str),
) -> Result<u64, Error> {
    c.execute(
        &format!(
            "INSERT INTO relay_status AS s (relay, at, socket, attempts, refused_until, refused_wait, refused_daily) \
             SELECT id, $2, $5, 0, $3, $4, $6 FROM relay WHERE host = $1 ORDER BY id \
             ON CONFLICT (relay) DO UPDATE SET \
               refused_until = greatest(s.refused_until, EXCLUDED.refused_until), refused_wait = {wait_sql}, \
               refused_daily = {daily_sql}"
        ),
        &[&host, &at, &until, &wait, &NEW_SOCKET.as_str(), &daily],
    )
    .await
    .map_err(pg_error("write the pause of a host"))
}

/// The pause of the 403 rule, in seconds: 24 h (docs/spec/census.md#refusals).
const WAIT_403: i32 = 86_400;

/// The end of a pause of the 403 rule that a round at `at` begins or renews.
fn until_403(at: SystemTime) -> SystemTime {
    at + std::time::Duration::from_secs(WAIT_403.unsigned_abs().into())
}

/// Writes the pause of the 403 rule of `host` at `at`: `WAIT_403` seconds from `at`, as `pause_host` writes a pause,
/// so a further 403 renews it. A longer pause stays (a relay can ask for 24 h itself, from its answer on), with the
/// wait of the rule: the rule holds the host all the same. Returns the rows written.
pub async fn pause_403(c: &impl GenericClient, host: i32, at: SystemTime) -> Result<u64, Error> {
    let of_the_rule = ("EXCLUDED.refused_wait", "true");
    pause(c, host, at, (until_403(at), WAIT_403, true), of_the_rule).await
}

/// Ends the pause of the 403 rule of `host` that a `pause_403` at or before `at` wrote, in one statement: the rows of
/// the host whose pause is of that rule and ends no later than `at` plus its wait get no pause, so the refusal rule
/// starts again from its first wait. A pause of the refusal rule, also one of 24 h that the relay asked for, and a 403
/// pause renewed after `at` stay. The rows are taken in relay order, as `pause_host` takes them: the tick of collect
/// holds its rows until its commit. Returns the rows written.
pub async fn end_403(c: &impl GenericClient, host: i32, at: SystemTime) -> Result<u64, Error> {
    c.execute(
        "WITH held AS ( \
           SELECT s.relay FROM relay_status s JOIN relay r ON r.id = s.relay \
           WHERE r.host = $1 AND s.refused_daily AND s.refused_until <= $2 ORDER BY s.relay FOR UPDATE OF s) \
         UPDATE relay_status s SET refused_until = NULL, refused_wait = NULL, refused_daily = false FROM held \
         WHERE s.relay = held.relay",
        &[&host, &until_403(at)],
    )
    .await
    .map_err(pg_error("end the 403 pause of a host"))
}

/// Writes `refused_since` of `relay`, the first refused round of its current run of refusals, `None` after an
/// answered, `limited` or failed round (docs/spec/census.md#refusals). One statement, and no other column: the tick
/// of collect never writes the column, so a tick from a row read before this write keeps it. A relay with no row
/// gets one for a run that starts; a clear of a relay with no row writes nothing.
pub async fn refused_since(
    c: &impl GenericClient,
    relay: i32,
    since: Option<SystemTime>,
) -> Result<(), Error> {
    let at = "write refused_since";
    match since {
        Some(since) => {
            c.execute(
                "INSERT INTO relay_status AS s (relay, at, socket, attempts, refused_since) VALUES ($1, $2, $3, 0, $2) \
                 ON CONFLICT (relay) DO UPDATE SET refused_since = EXCLUDED.refused_since",
                &[&relay, &since, &NEW_SOCKET.as_str()],
            )
            .await
        }
        None => {
            c.execute(
                "UPDATE relay_status SET refused_since = NULL WHERE relay = $1",
                &[&relay],
            )
            .await
        }
    }
    .map_err(pg_error(at))?;
    Ok(())
}

/// `Conns::taken` in SQL: the time `full` of the budget `conns` after one more connection at `at`.
fn taken(conns: Conns, full: &str, at: &str) -> String {
    let (every, whole) = (conns.every_ms, conns.whole_ms());
    format!("least(greatest({full}, {at}) + interval '{every} ms', {at} + interval '{whole} ms')")
}

/// Counts one new connection attempt to `relay` at `at`: it takes one of the budgets of the relay and of its host, and
/// counts in the day of the relay, also when it is refused or fails. The day is that of `ADD_DAY`, and a new one starts
/// the spot checks of collect again too. The row of the relay is taken before that of the host, as `give_back` takes
/// them, so two counts at once never deadlock.
pub async fn count_connection(
    c: &impl GenericClient,
    relay: i32,
    at: SystemTime,
) -> Result<(), Error> {
    let of_host = taken(HOST_CONNS, "conns_full", "$2::timestamptz");
    let of_relay = taken(RELAY_CONNS, "s.conns_full", "$2::timestamptz");
    let first = taken(RELAY_CONNS, "NULL", "$2::timestamptz");
    c.execute(
        &format!(
            "WITH of_host AS (UPDATE host SET conns_full = {of_host} \
               WHERE id = (SELECT host FROM relay WHERE id = $1)) \
             INSERT INTO relay_status AS s (relay, at, socket, attempts, conns_full, day, conns_day) \
             VALUES ($1, $2, $3, 0, {first}, ($2::timestamptz AT TIME ZONE 'UTC')::date, 1) \
             ON CONFLICT (relay) DO UPDATE SET conns_full = {of_relay}, \
               spot_checks_day = CASE WHEN s.day >= EXCLUDED.day THEN s.spot_checks_day END, \
               {ADD_DAY}"
        ),
        &[&relay, &at, &NEW_SOCKET.as_str()],
    )
    .await
    .map_err(pg_error("count a connection on a relay status row"))?;
    Ok(())
}

/// Gives one connection of `relay` back to the budgets of the relay and of its host: `count_connection` took it, and
/// its dial never reached the relay. The attempt stays in the count of the day.
pub async fn give_back(c: &impl GenericClient, relay: i32) -> Result<(), Error> {
    let (of_relay, of_host) = (RELAY_CONNS.every_ms, HOST_CONNS.every_ms);
    c.execute(
        &format!(
            "WITH of_host AS (UPDATE host SET conns_full = conns_full - interval '{of_host} ms' \
               WHERE id = (SELECT host FROM relay WHERE id = $1)) \
             UPDATE relay_status SET conns_full = conns_full - interval '{of_relay} ms' WHERE relay = $1"
        ),
        &[&relay],
    )
    .await
    .map_err(pg_error("give back a connection on a relay status row"))?;
    Ok(())
}
