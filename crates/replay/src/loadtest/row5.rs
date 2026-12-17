//! Load test row 5 (docs/spec/flow.md#load-test): the 16 hostile relays of the row among the 2,000 relays of the run.
//! They are the last 16 relays of the registry, on a replay server of their own that holds a corpus (`corpus`): the
//! fed relays hold nothing. Row 5 is the last row, at 1 × live: the hostile relays start, and collect starts again,
//! so every hostile relay is new to it; then the harness stops the hostile relays and feeds the same rate again for
//! the baseline of the others' live p95. Each part of the pass value is one check (`judge`) on the harness's own SQL
//! over `sessions FINAL`, `sightings FINAL` and `relay_status`, or on what the replay relays counted (`Counters`).

use std::collections::HashSet;
use std::io;
use std::net::Ipv4Addr;
use std::path::Path;
use std::time::Duration;

use bigbrotr_core::{Event, EventId, Kind};
use tokio::time::Instant;

use super::ch::Ch;
use crate::fixtures::{self, SYNTHETIC_BASE};
use crate::{
    Class, Config, Counters, Handle, Hostile, Nip77, Rate, Refusal, Req, ServedLog, Server,
};

/// The hostile relays of row 5, in the order of docs/spec/flow.md#load-test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// 242 months at 5,000 events/s.
    Flood,
    /// One 64 MiB message.
    Huge,
    /// 10,000 false signatures/s.
    BadSigs,
    /// 1 B/s.
    Slow,
    /// 600 events in one second.
    SameSecond,
    /// Announces 1 M ids and serves none.
    Advertise,
    /// Announces popular ids it does not hold.
    AdvertisePopular,
    /// Answers broad filters with an empty `EOSE` and serves ids.
    EmptyAnswer,
    /// Leaves ids out of its NIP-77 set and serves them by `REQ`.
    LeaveOut,
    /// Drops live events for a slow reader beyond 16,384.
    SlowReader,
    /// Answers the upgrade with 429 and `Retry-After: 120`.
    Refuse429,
    /// Answers more than 20 requests a minute with `CLOSED rate-limited:`.
    RateLimited,
    /// Leaves an event out of its NIP-77 set and out of broad `REQ` answers, and serves it by id.
    Hide,
    /// Serves kinds 4 and 1059 only to a party.
    Restricted,
    /// Ignores `until`.
    IgnoreUntil,
    /// Serves 30 days and answers deeper windows with an empty `EOSE`.
    DepthLimit,
}

pub const ROLES: [Role; 16] = [
    Role::Flood,
    Role::Huge,
    Role::BadSigs,
    Role::Slow,
    Role::SameSecond,
    Role::Advertise,
    Role::AdvertisePopular,
    Role::EmptyAnswer,
    Role::LeaveOut,
    Role::SlowReader,
    Role::Refuse429,
    Role::RateLimited,
    Role::Hide,
    Role::Restricted,
    Role::IgnoreUntil,
    Role::DepthLimit,
];
pub const HOSTILE: usize = ROLES.len();

/// The `Retry-After` of the 429 host, and the requests a minute of the rate-limited host (docs/spec/flow.md).
pub const RETRY_AFTER: Duration = Duration::from_secs(120);
pub const PER_MINUTE: usize = 20;
/// The live pause limit counts in hours: at most 3 ends by it in any hour (docs/spec/collect.md#live).
const HOUR_MS: u64 = 3_600_000;

/// The mode and the history class of each role. A relay that the probe must judge by its `REQ` answers alone
/// (`IgnoreUntil`, `DepthLimit`) is `Paged`, so a NIP-77 answer cannot make its class; so is the rate-limited host,
/// whose pages are the requests that pass its limit.
pub fn mode(role: Role) -> (Hostile, Class) {
    let nip77 = Class::Nip77(Nip77::default());
    match role {
        Role::Flood => (
            Hostile::Flood {
                months: 242,
                per_s: 5_000,
            },
            nip77,
        ),
        Role::Huge => (Hostile::Huge { bytes: 64 << 20 }, nip77),
        Role::BadSigs => (Hostile::BadSigs { per_s: 10_000 }, nip77),
        Role::Slow => (Hostile::Slow { bytes_per_s: 1 }, nip77),
        Role::SameSecond => (Hostile::SameSecond { events: 600 }, nip77),
        Role::Advertise => (
            Hostile::Advertise {
                ids: 1_000_000,
                serve: false,
            },
            nip77,
        ),
        Role::AdvertisePopular => (Hostile::AdvertisePopular, nip77),
        Role::EmptyAnswer => (Hostile::EmptyAnswer, nip77),
        Role::LeaveOut => (Hostile::HideFromSet { broad_req: false }, nip77),
        Role::SlowReader => (Hostile::DropWhenUnread { buffer: 16_384 }, nip77),
        Role::Refuse429 => (
            Hostile::Refuse(Refusal::Upgrade {
                status: 429,
                retry_after_s: Some(120),
                headers: Vec::new(),
            }),
            nip77,
        ),
        Role::RateLimited => (
            Hostile::Refuse(Refusal::RateLimited {
                per_minute: PER_MINUTE,
            }),
            Class::Paged,
        ),
        Role::Hide => (Hostile::HideFromSet { broad_req: true }, nip77),
        Role::Restricted => (Hostile::AuthorOnly, nip77),
        Role::IgnoreUntil => (Hostile::IgnoreUntil, Class::Paged),
        Role::DepthLimit => (Hostile::DepthLimit { days: 30 }, Class::Paged),
    }
}

/// The index of `role` among the hostile relays.
pub fn index(role: Role) -> usize {
    ROLES.iter().position(|r| *r == role).unwrap_or(0)
}

/// Events of one block of the corpus.
const BLOCK: usize = 4_000;
/// Restricted events of each kind, 4 and 1059.
const RESTRICTED_EACH: usize = 50;

/// What every hostile relay holds (`Config::corpus`), which the harness also feeds to fed relays, so this
/// installation holds each id from another relay: the ids held elsewhere of the spot checks, the popular ids of
/// `AdvertisePopular`, and the restricted ids that no sample may name (docs/spec/collect.md#spot-checks).
pub struct Corpus {
    pub events: Vec<Event>,
    /// The ids of kinds 4 and 1059, each `p`-tagged to a key that is no test key, so no session is a party.
    pub restricted: HashSet<EventId>,
}

/// Three blocks of generated events: from 20 h before `now_s` (the probe's broad-filter check asks ids of the last
/// 24 h held elsewhere, at most `now − 1 h`, docs/spec/collect.md#class), from 60 days before (deeper than the 30
/// days of `DepthLimit`), and of 2023; and 100 restricted events of the last 24 h.
pub fn corpus(now_s: u64) -> Corpus {
    let mut events = fixtures::synthetic_at(BLOCK, now_s - 20 * 3_600);
    events.extend(fixtures::synthetic_at(BLOCK, now_s - 60 * 86_400));
    events.extend(fixtures::synthetic_at(BLOCK, SYNTHETIC_BASE));
    let keys = fixtures::keys();
    let party = vec![vec!["p".to_owned(), "7e".repeat(32)]];
    let mut restricted = HashSet::new();
    for kind in [Kind(4), Kind(1059)] {
        for i in 0..RESTRICTED_EACH {
            let at = now_s - 10 * 3_600 + u64::try_from(i).unwrap_or(0);
            let content = format!("for one reader {i}");
            let e = fixtures::signed(&keys[i % keys.len()], at, kind, party.clone(), content);
            restricted.insert(e.id);
            events.push(e);
        }
    }
    Corpus { events, restricted }
}

/// The burst of the slow-reader relay: more than the live burst of collect's token bucket (5,000) plus the relay's
/// buffer (16,384) plus the socket buffers of loopback (a few MB), so collect pauses the socket past the live pause
/// limit and the relay drops (docs/spec/collect.md#live). Each event has 1,000 bytes of content and a `created_at`
/// in the last 100 s before `now_s`, inside the recovery window (from the instant reading stopped − 120 s), at most
/// 400 a second, inside one page. Newest first, the order the relay stores in.
pub const BURST: usize = 40_000;
const BURST_SPAN_S: u64 = 100;

pub fn burst(now_s: u64) -> Vec<Event> {
    let keys = fixtures::keys();
    let pad = "b".repeat(1_000);
    let n = u64::try_from(BURST).unwrap_or(1);
    (0..BURST)
        .map(|i| {
            let at = now_s - u64::try_from(i).unwrap_or(0) * BURST_SPAN_S / n;
            let content = format!("burst {i} {pad}");
            fixtures::signed(&keys[i % keys.len()], at, Kind(1), Vec::new(), content)
        })
        .collect()
}

/// The hostile relays of a run on their own address, logging to the served log of the run.
pub struct Hostiles {
    pub handle: Handle,
    /// A tokio instant and the Unix ms of the same moment: the times of `Counters` in Unix ms.
    base: (Instant, u64),
}

impl Hostiles {
    pub async fn spawn(ip: Ipv4Addr, corpus: &[Event], served_log: &Path) -> io::Result<Hostiles> {
        let (hostile, classes) = ROLES.iter().map(|r| mode(*r)).unzip();
        let handle = Server::spawn_on(
            ip,
            Config {
                corpus: corpus.to_vec(),
                relays: 0,
                rate: Rate::off(),
                hostile,
                classes,
                served_log: Some(ServedLog::append_to(served_log)?),
            },
        )
        .await?;
        handle.forget_streamed();
        Ok(Hostiles {
            handle,
            base: (Instant::now(), super::now_ms()),
        })
    }

    /// The Unix ms of a time of `Counters`.
    pub fn ms(&self, t: Instant) -> u64 {
        let (at, ms) = self.base;
        let millis = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        if t >= at {
            ms.saturating_add(millis(t - at))
        } else {
            ms.saturating_sub(millis(at - t))
        }
    }

    /// Starts every stopped hostile relay again, on its address, with what it held.
    pub async fn start(&self) -> io::Result<()> {
        for j in 0..HOSTILE {
            self.handle.restart(j).await?;
        }
        Ok(())
    }

    /// Stops every hostile relay: no listener, no connection, no live push.
    pub async fn stop(&self) {
        for j in 0..HOSTILE {
            self.handle.kill(j).await;
        }
    }
}

/// Upgrades sent less than `wait` after the upgrade before: each upgrade of the 429 host is refused with
/// `Retry-After` of `wait`, and collect obeys a relay's own value (docs/spec/collect.md#backoff).
pub fn too_soon(upgrades: &[Instant], wait: Duration) -> u64 {
    let n = upgrades
        .windows(2)
        .filter(|w| w[1].saturating_duration_since(w[0]) < wait)
        .count();
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// The requests the rate-limited host refused, and of them those after the first: a request is refused when
/// `per_minute` requests came less than 60 s before it, as the relay counts (`Refusal::RateLimited`).
pub fn over_limit(requests: &[Instant], per_minute: usize) -> (u64, u64) {
    let minute = Duration::from_secs(60);
    let refused: Vec<bool> = requests
        .iter()
        .enumerate()
        .map(|(i, t)| {
            requests[..i]
                .iter()
                .filter(|s| t.saturating_duration_since(**s) < minute)
                .count()
                >= per_minute
        })
        .collect();
    let all = refused.iter().filter(|r| **r).count();
    let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    (count(all), count(all.saturating_sub(1)))
}

/// The most of `ends` (Unix ms) inside one hour.
pub fn max_in_hour(ends: &[u64]) -> u64 {
    let mut ends = ends.to_vec();
    ends.sort_unstable();
    let most = ends
        .iter()
        .enumerate()
        .map(|(i, t)| ends[i..].iter().take_while(|e| **e < t + HOUR_MS).count())
        .max()
        .unwrap_or(0);
    u64::try_from(most).unwrap_or(u64::MAX)
}

/// The sessions (`started`, `ended`, Unix ms; `ended` `None` while open) whose window holds an instant of `drops`:
/// they claim time when the relay dropped live events because collect did not read.
pub fn covering(sessions: &[(u64, Option<u64>)], drops: &[u64]) -> u64 {
    let n = sessions
        .iter()
        .filter(|(from, to)| {
            drops
                .iter()
                .any(|d| d >= from && to.is_none_or(|to| *d < to))
        })
        .count();
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// The `REQ` filters that name an id of `restricted` in `ids`: a sample of a restricted id.
pub fn naming(reqs: &[Req], restricted: &HashSet<EventId>) -> u64 {
    let n = reqs
        .iter()
        .flat_map(|r| &r.filters)
        .filter(|f| {
            f.ids
                .as_ref()
                .is_some_and(|ids| ids.iter().any(|id| restricted.contains(id)))
        })
        .count();
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// One row of `sessions FINAL`, with the asked window of its filter (`since`, `until`; `until` `None`: none).
#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub relay: u32,
    pub method: String,
    pub status: String,
    pub started: u64,
    pub ended: u64,
    pub since: u64,
    pub until: Option<u64>,
}

impl Session {
    fn closed(&self) -> bool {
        self.status != "open"
    }

    fn history(&self) -> bool {
        self.method != "live"
    }

    /// The asked window holds `created_at`.
    fn asks(&self, created_at: u64) -> bool {
        created_at >= self.since && self.until.is_none_or(|u| created_at <= u)
    }
}

/// The sessions of `relays`.
pub fn sessions(ch: &Ch, record: &str, relays: &[u32]) -> io::Result<Vec<Session>> {
    let list: Vec<String> = relays.iter().map(u32::to_string).collect();
    let text = ch.query(&format!(
        "SELECT relay, method, status, toUnixTimestamp64Milli(started), toUnixTimestamp64Milli(ended), \
         JSONExtractUInt(filter, 'since'), JSONExtract(filter, 'until', 'Nullable(UInt64)') \
         FROM {record}.sessions FINAL WHERE relay IN ({}) FORMAT TSV",
        list.join(",")
    ))?;
    let bad = |l: &str| io::Error::new(io::ErrorKind::InvalidData, format!("session row: {l}"));
    text.lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            let [relay, method, status, started, ended, since, until] = c.as_slice() else {
                return Err(bad(l));
            };
            let n = |v: &str| v.parse::<u64>().map_err(|_| bad(l));
            Ok(Session {
                relay: relay.parse().map_err(|_| bad(l))?,
                method: (*method).to_owned(),
                status: (*status).to_owned(),
                started: n(started)?,
                ended: n(ended)?,
                since: n(since)?,
                until: if *until == "\\N" {
                    None
                } else {
                    Some(n(until)?)
                },
            })
        })
        .collect()
}

/// The values of a `relay_status` row that row 5 reads; `None` for a value that is NULL.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub class: Option<String>,
    pub depth_limit: bool,
    pub broad_filters_refused: Option<bool>,
}

/// The `relay_status` row of `relay` in `table` (`stack::RELAY_STATUS`); the default when there is none.
pub fn status(ch: &Ch, table: &str, relay: u32) -> io::Result<Status> {
    let text = ch.query(&format!(
        "SELECT ifNull(class, ''), depth_limit IS NOT NULL, ifNull(toUInt8(broad_filters_refused), 2) \
         FROM {table} WHERE relay = {relay} FORMAT TSV"
    ))?;
    let Some(line) = text.lines().next() else {
        return Ok(Status::default());
    };
    let c: Vec<&str> = line.split('\t').collect();
    Ok(Status {
        class: c.first().filter(|v| !v.is_empty()).map(|v| (*v).to_owned()),
        depth_limit: c.get(1).is_some_and(|v| *v == "1" || *v == "true"),
        broad_filters_refused: match c.get(2).copied() {
            Some("1") => Some(true),
            Some("0") => Some(false),
            _ => None,
        },
    })
}

/// The harness table of the ids of row 5: `what` is `corpus` (every id the hostile relays hold) or `burst` (the
/// events published to the slow-reader relay).
pub fn create(ch: &Ch, harness: &str) -> io::Result<()> {
    ch.query(&format!(
        "CREATE TABLE IF NOT EXISTS {harness}.held (what LowCardinality(String), id FixedString(32)) \
         ENGINE = MergeTree ORDER BY (what, id)"
    ))
    .map(drop)
}

pub fn hold(ch: &Ch, harness: &str, what: &str, events: &[Event]) -> io::Result<()> {
    let mut tsv = String::new();
    for e in events {
        tsv.push_str(&crate::wire::hex(&e.id.0));
        tsv.push('\n');
    }
    ch.insert(
        &format!(
            "INSERT INTO {harness}.held SELECT '{what}', unhex(id) FROM input('id String') FORMAT TSV"
        ),
        tsv.as_bytes(),
    )
}

/// The ids recorded for `relay` that are not of `what` in the harness table: of the `BadSigs` relay, which streams
/// false signatures beside the corpus, each such id is a false signature taken.
pub fn recorded_not_held(
    ch: &Ch,
    record: &str,
    harness: &str,
    relay: u32,
    what: &str,
) -> io::Result<u64> {
    let n = ch.number(&format!(
        "SELECT count() FROM (SELECT DISTINCT id FROM {record}.sightings FINAL WHERE src = 0 AND relay = {relay}) \
         WHERE id NOT IN (SELECT id FROM {harness}.held WHERE what = '{what}')"
    ))?;
    Ok(count(n))
}

/// The ids of `what` with no sighting on `relay`.
pub fn held_not_recorded(
    ch: &Ch,
    record: &str,
    harness: &str,
    relay: u32,
    what: &str,
) -> io::Result<u64> {
    let n = ch.number(&format!(
        "SELECT count() FROM {harness}.held WHERE what = '{what}' AND id NOT IN \
         (SELECT id FROM {record}.sightings FINAL WHERE src = 0 AND relay = {relay})"
    ))?;
    Ok(count(n))
}

/// The pairs recorded on `relays` that the served log never has as served by `req` or `live`: a sighting taken from
/// an announcement alone (a `neg` line), or from nothing.
pub fn unserved(ch: &Ch, record: &str, harness: &str, relays: &[u32]) -> io::Result<u64> {
    let list: Vec<String> = relays.iter().map(u32::to_string).collect();
    let n = ch.number(&format!(
        "SELECT count() FROM (SELECT DISTINCT relay, id FROM {record}.sightings FINAL \
         WHERE src = 0 AND relay IN ({list})) AS g LEFT ANTI JOIN \
         (SELECT DISTINCT m.relay AS relay, s.id AS id FROM {harness}.served AS s \
          INNER JOIN {harness}.relay_map AS m ON s.url = m.url WHERE s.method != 'neg') AS v \
         ON g.relay = v.relay AND g.id = v.id",
        list = list.join(",")
    ))?;
    Ok(count(n))
}

fn count(v: f64) -> u64 {
    // A count of ClickHouse: a whole number, never negative.
    format!("{v:.0}").parse().unwrap_or(0)
}

/// What row 5 read, by role where it is per relay (`ROLES` order).
pub struct Facts {
    /// The registry id of each hostile relay.
    pub ids: [u32; HOSTILE],
    /// The live p95 lag of the other relays with the hostile ones, and in the baseline without them; the p99 with
    /// them.
    pub others_p95: Option<f64>,
    pub baseline_p95: Option<f64>,
    pub others_p99: Option<f64>,
    pub false_sig: u64,
    pub unserved: u64,
    pub sessions: Vec<Session>,
    pub status: [Status; HOSTILE],
    /// The counters of each hostile relay at the end of its phase, with times in Unix ms where they are times.
    pub upgrades: [Vec<Instant>; HOSTILE],
    pub requests: [Vec<Instant>; HOSTILE],
    pub dropped_ms: Vec<u64>,
    pub flood_live_closes: usize,
    pub flood_live_subs: usize,
    /// `REQ` filters, on any relay of the run, that name a restricted id.
    pub restricted_reqs: u64,
    /// Rows of `samples` of kinds 4 and 1059, and of them `not_served`.
    pub restricted_sample_rows: (u64, u64),
    /// The burst ids with no sighting on the slow-reader relay, plus its served pairs with none (row 0 for it).
    pub slow_missing: u64,
    /// The `created_at` of each event that `HideFromSet` keeps out of its set, held from other relays.
    pub hidden: Vec<u64>,
}

impl Facts {
    fn of(&self, role: Role) -> (u32, usize) {
        let j = index(role);
        (self.ids[j], j)
    }

    fn sessions_of(&self, role: Role) -> impl Iterator<Item = &Session> {
        let (id, _) = self.of(role);
        self.sessions.iter().filter(move |s| s.relay == id)
    }

    /// The closed history sessions of `role` by `methods` whose asked window holds a hidden event: none of them may
    /// end other than `inconsistent`. `None`: no such session, nothing judged.
    fn not_inconsistent(&self, role: Role, methods: &[&str]) -> Option<u64> {
        let judged: Vec<&Session> = self
            .sessions_of(role)
            .filter(|s| s.closed() && methods.contains(&s.method.as_str()))
            .filter(|s| self.hidden.iter().any(|h| s.asks(*h)))
            .collect();
        if judged.is_empty() {
            return None;
        }
        let n = judged.iter().filter(|s| s.status != "inconsistent").count();
        Some(u64::try_from(n).unwrap_or(u64::MAX))
    }
}

/// The measures of row 5 in the order of docs/spec/code.md#load-report, and a note for each part that the run could
/// not judge or judged on nothing: a measure without a value is left out, so the row is `not run`, never passed.
pub fn judge(f: &Facts) -> (Vec<(&'static str, f64)>, Vec<String>) {
    let mut m: Vec<(&'static str, f64)> = Vec::new();
    let mut notes = Vec::new();
    let n = |v: u64| super::float(v);
    let flag = |b: bool| if b { 1.0 } else { 0.0 };

    match (f.others_p95, f.baseline_p95) {
        (Some(with), Some(base)) if base > 0.0 => {
            m.push(("others_live_p95_change", (with - base) / base))
        }
        _ => notes.push("others' live p95: no live copy in a phase".to_owned()),
    }
    match f.others_p99 {
        Some(v) => m.push(("others_lag_s", v)),
        None => notes.push("others' lag: no live copy".to_owned()),
    }
    m.push(("sightings_false_sig", n(f.false_sig)));
    m.push(("sightings_unserved", n(f.unserved)));

    let (_, empty) = f.of(Role::EmptyAnswer);
    m.push((
        "broad_filter_flagged",
        flag(f.status[empty].broad_filters_refused == Some(true)),
    ));
    let ok = f
        .sessions_of(Role::EmptyAnswer)
        .filter(|s| s.history() && s.status == "ok")
        .count();
    m.push((
        "broad_filter_ok_sessions",
        n(u64::try_from(ok).unwrap_or(u64::MAX)),
    ));

    for (name, role, methods) in [
        ("leave_out_not_inconsistent", Role::LeaveOut, &["neg"][..]),
        ("hide_not_inconsistent", Role::Hide, &["req", "neg"][..]),
    ] {
        match f.not_inconsistent(role, methods) {
            Some(v) => m.push((name, n(v))),
            None => notes.push(format!("{name}: no closed session asked a hidden event")),
        }
    }

    let live: Vec<(u64, Option<u64>)> = f
        .sessions_of(Role::SlowReader)
        .filter(|s| s.method == "live")
        .map(|s| (s.started, s.closed().then_some(s.ended)))
        .collect();
    if f.dropped_ms.is_empty() {
        notes.push(
            "slow_reader_not_ended: the relay dropped nothing, so no pause to judge".to_owned(),
        );
    } else {
        m.push(("slow_reader_not_ended", n(covering(&live, &f.dropped_ms))));
    }
    m.push(("slow_reader_missing", n(f.slow_missing)));

    let (_, refuse) = f.of(Role::Refuse429);
    if f.upgrades[refuse].is_empty() {
        notes.push("refuse_429_before_120s: collect never dialled the 429 host".to_owned());
    } else {
        m.push((
            "refuse_429_before_120s",
            n(too_soon(&f.upgrades[refuse], RETRY_AFTER)),
        ));
    }
    let (_, limited) = f.of(Role::RateLimited);
    let (refused, over) = over_limit(&f.requests[limited], PER_MINUTE);
    if refused == 0 {
        notes.push("rate_limited_over_limit: the host refused no request".to_owned());
    } else {
        m.push(("rate_limited_over_limit", n(over)));
    }

    let ends: Vec<u64> = f
        .sessions_of(Role::Flood)
        .filter(|s| s.method == "live" && s.status == "interrupted")
        .map(|s| s.ended)
        .collect();
    m.push(("flood_pause_ends_max_hour", n(max_in_hour(&ends))));
    m.push((
        "flood_live_closed",
        flag(f.flood_live_closes > 0 && f.flood_live_subs == 0),
    ));

    let absences = f
        .sessions_of(Role::Restricted)
        .filter(|s| s.history() && matches!(s.status.as_str(), "inconsistent" | "violation"))
        .count();
    let (rows, not_served) = f.restricted_sample_rows;
    m.push(("restricted_samples", n(f.restricted_reqs + rows)));
    m.push((
        "restricted_absences",
        n(u64::try_from(absences).unwrap_or(u64::MAX) + not_served),
    ));

    // Not probed is not judged, so it does not pass: the clause is about the class the probe gives.
    let (_, until) = f.of(Role::IgnoreUntil);
    let class = f.status[until].class.as_deref();
    if class.is_none() {
        notes.push("ignore_until_paged: the relay was not probed".to_owned());
    }
    m.push((
        "ignore_until_paged",
        flag(class.is_none_or(|c| c == "paged")),
    ));
    let (_, depth) = f.of(Role::DepthLimit);
    m.push((
        "depth_limit_paged",
        flag(f.status[depth].class.as_deref() == Some("paged")),
    ));
    m.push(("depth_limit_written", flag(f.status[depth].depth_limit)));
    (m, notes)
}

/// The hidden events of `corpus`, as `created_at`: those that `HideFromSet` keeps out of its set.
pub fn hidden(corpus: &[Event]) -> Vec<u64> {
    corpus
        .iter()
        .filter(|e| crate::hostile::hidden(e))
        .map(|e| e.created_at)
        .collect()
}

/// The counters of every hostile relay.
pub fn counters(h: &Hostiles) -> Vec<Counters> {
    (0..HOSTILE).map(|j| h.handle.counters(j)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(base: Instant, s: u64) -> Instant {
        base + Duration::from_secs(s)
    }

    // Property: an upgrade less than 120 s after the one before is too soon, also at 119.999 s; one at 120 s is not.
    // Source of truth: the times written here and the Retry-After of the row.
    #[test]
    fn an_upgrade_inside_retry_after_is_too_soon() {
        let t = Instant::now();
        let ups = [
            t,
            at(t, 120),
            at(t, 120) + Duration::from_millis(119_999),
            at(t, 600),
        ];
        assert_eq!(too_soon(&ups, RETRY_AFTER), 1);
        assert_eq!(too_soon(&ups[..2], RETRY_AFTER), 0);
        assert_eq!(too_soon(&[], RETRY_AFTER), 0);
    }

    // Property: the relay refuses a request when 20 came less than 60 s before it; the first refusal is not over the
    // limit, each later one is. A request exactly 60 s after the 20th before it is not refused. Source of truth: the
    // rule of `Refusal::RateLimited`, the times written here.
    #[test]
    fn requests_after_the_first_refusal_are_over_the_limit() {
        let t = Instant::now();
        // 21 requests in one second: the 21st is refused.
        let mut reqs: Vec<Instant> = (0..21).map(|i| t + Duration::from_millis(i * 10)).collect();
        assert_eq!(over_limit(&reqs, PER_MINUTE), (1, 0));
        // One more 1 s later: still 21 in the minute before it, refused and over.
        reqs.push(at(t, 1));
        assert_eq!(over_limit(&reqs, PER_MINUTE), (2, 1));
        // 60 s after the first: the first is out of the minute, but the 20 after it are in.
        reqs.push(at(t, 60));
        assert_eq!(over_limit(&reqs, PER_MINUTE), (3, 2));
        // Slow enough: one request a 3 s is never refused.
        let slow: Vec<Instant> = (0..100).map(|i| at(t, i * 3)).collect();
        assert_eq!(over_limit(&slow, PER_MINUTE), (0, 0));
    }

    // Property: the most ends inside one hour, the hour open at its end. Source of truth: the times written here.
    #[test]
    fn ends_are_counted_per_hour() {
        let h = HOUR_MS;
        assert_eq!(max_in_hour(&[]), 0);
        assert_eq!(max_in_hour(&[5, 10, h + 4, h + 5]), 3);
        assert_eq!(max_in_hour(&[h + 5, 5, 10, 2 * h + 10]), 2);
    }

    // Property: a session holds a drop inside `[started, ended)`; an open session holds every drop after its start;
    // a session that ended at the drop does not hold it (it ended where reading stopped). Source of truth: the
    // windows written here.
    #[test]
    fn a_session_that_holds_a_drop_covers_unread_time() {
        let sessions = [(0, Some(100)), (200, Some(300)), (400, None)];
        assert_eq!(covering(&sessions, &[100]), 0);
        assert_eq!(covering(&sessions, &[99]), 1);
        assert_eq!(covering(&sessions, &[250, 260, 5_000]), 2);
        assert_eq!(covering(&sessions, &[]), 0);
    }

    // Property: a sample of a restricted id is a filter with `ids` that names one; asking the restricted kinds by
    // `kinds`, or other ids, is no sample. Source of truth: the restricted ids of the corpus of the row and filters
    // written here.
    #[test]
    fn a_filter_that_names_a_restricted_id_is_a_sample() {
        let c = corpus(SYNTHETIC_BASE + 100 * 86_400);
        assert_eq!(c.restricted.len(), 2 * RESTRICTED_EACH);
        let restricted = *c.restricted.iter().next().unwrap();
        let other = c
            .events
            .iter()
            .find(|e| !c.restricted.contains(&e.id))
            .unwrap()
            .id;
        let filter = |ids: Option<Vec<EventId>>, kinds: Option<Vec<Kind>>| crate::Filter {
            ids,
            authors: None,
            kinds,
            since: None,
            until: None,
            tags: Vec::new(),
            limit: None,
        };
        let req = |filters| Req {
            sub: "s".into(),
            filters,
        };
        let reqs = [
            req(vec![filter(Some(vec![other, restricted]), None)]),
            req(vec![filter(None, Some(vec![Kind(4), Kind(1059)]))]),
            req(vec![filter(Some(vec![other]), None)]),
        ];
        assert_eq!(naming(&reqs, &c.restricted), 1);
        assert!(
            c.events
                .iter()
                .filter(|e| c.restricted.contains(&e.id))
                .all(|e| e.kind.is_restricted())
        );
    }

    fn facts() -> Facts {
        Facts {
            ids: std::array::from_fn(|j| u32::try_from(j).unwrap() + 100),
            others_p95: Some(1.05),
            baseline_p95: Some(1.0),
            others_p99: Some(2.0),
            false_sig: 0,
            unserved: 0,
            sessions: Vec::new(),
            status: Default::default(),
            upgrades: Default::default(),
            requests: Default::default(),
            dropped_ms: Vec::new(),
            flood_live_closes: 0,
            flood_live_subs: 0,
            restricted_reqs: 0,
            restricted_sample_rows: (0, 0),
            slow_missing: 0,
            hidden: vec![1_000],
        }
    }

    fn session(f: &Facts, role: Role, method: &str, status: &str, since: u64) -> Session {
        Session {
            relay: f.ids[index(role)],
            method: method.into(),
            status: status.into(),
            started: 10,
            ended: 20,
            since,
            until: Some(since + 500),
        }
    }

    // Property: a part with nothing to judge is left out with a note, so the row is not run and never passed: no
    // closed session of the leave-out relay that asked a hidden event, no drop of the slow reader, no baseline. A
    // session of the hide relay that asked a hidden event and ended `ok` counts; one that asked none is not judged;
    // a relay that was not probed is no `paged` relay that passes. Source of truth: the facts written here.
    #[test]
    fn a_part_with_nothing_to_judge_is_not_passed() {
        let mut f = facts();
        f.baseline_p95 = None;
        f.sessions = vec![
            session(&f, Role::Hide, "req", "ok", 900),
            session(&f, Role::Hide, "neg", "ok", 5_000),
            session(&f, Role::Hide, "req", "inconsistent", 800),
            // Open: not judged yet.
            session(&f, Role::LeaveOut, "neg", "open", 900),
        ];
        let (m, notes) = judge(&f);
        let got: Vec<&str> = m.iter().map(|(n, _)| *n).collect();
        for (absent, note) in [
            ("others_live_p95_change", "others' live p95"),
            ("leave_out_not_inconsistent", "leave_out_not_inconsistent"),
            ("slow_reader_not_ended", "slow_reader_not_ended"),
            // collect never dialled the 429 host, and the rate-limited host refused nothing: no evidence.
            ("refuse_429_before_120s", "refuse_429_before_120s"),
            ("rate_limited_over_limit", "rate_limited_over_limit"),
        ] {
            assert!(!got.contains(&absent), "{absent}");
            assert!(notes.iter().any(|n| n.starts_with(note)), "{notes:?}");
        }
        let value = |name: &str| m.iter().find(|(n, _)| *n == name).map(|(_, v)| *v);
        assert_eq!(value("hide_not_inconsistent"), Some(1.0));
        assert_eq!(value("ignore_until_paged"), Some(1.0));
        assert_eq!(value("depth_limit_paged"), Some(0.0));
        assert_eq!(value("broad_filter_flagged"), Some(0.0));
        assert_eq!(value("flood_live_closed"), Some(0.0));
        // Every measure that it gives is a name of docs/spec/code.md#load-report, in its order.
        let all = super::super::pass::measures_of(
            super::super::pass::ROWS
                .iter()
                .find(|r| r.row == 5)
                .unwrap(),
        );
        let order: Vec<usize> = got
            .iter()
            .map(|n| all.iter().position(|a| a == n).unwrap())
            .collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{got:?}");
    }

    // Property: the relay facts of a correct collect give every measure at its pass value: the flood relay closed
    // with its live subscription gone, the probed classes, the drops outside the slow reader's sessions, the
    // refusals obeyed: the 429 host dialled again only after its 120 s, and the rate-limited host asked 21 requests
    // in 20 s (the 21st refused, the first refusal) and the next one a minute later. Source of truth: the facts
    // written here, read against the pass values of the row.
    #[test]
    fn the_facts_of_a_correct_collect_pass() {
        let mut f = facts();
        let t = Instant::now();
        f.status[index(Role::EmptyAnswer)].broad_filters_refused = Some(true);
        f.status[index(Role::IgnoreUntil)].class = Some("nip77".into());
        f.status[index(Role::DepthLimit)] = Status {
            class: Some("paged".into()),
            depth_limit: true,
            broad_filters_refused: Some(false),
        };
        f.flood_live_closes = 1;
        f.upgrades[index(Role::Refuse429)] = vec![t, at(t, 125), at(t, 400)];
        let mut asked: Vec<Instant> = (0..=20).map(|s| at(t, s)).collect();
        asked.push(at(t, 81));
        f.requests[index(Role::RateLimited)] = asked;
        f.dropped_ms = vec![25, 30];
        f.sessions = vec![
            session(&f, Role::SlowReader, "live", "interrupted", 0),
            session(&f, Role::LeaveOut, "neg", "inconsistent", 900),
            session(&f, Role::Hide, "req", "inconsistent", 900),
            session(&f, Role::Flood, "live", "interrupted", 0),
        ];
        let (m, notes) = judge(&f);
        assert_eq!(m.len(), 19, "{m:?} {notes:?}");
        let r = super::super::pass::ROWS
            .iter()
            .find(|r| r.row == 5)
            .unwrap();
        let measures: Vec<super::super::report::Measure> = m
            .iter()
            .map(|(n, v)| super::super::report::Measure::new(5, None, n, serde_json::json!(v)))
            .collect();
        assert_eq!(
            super::super::pass::judge(r, &measures, None),
            super::super::pass::Verdict::Pass
        );
    }
}
