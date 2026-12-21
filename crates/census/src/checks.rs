//! The `open` + `read` checks of a round (docs/spec/census.md#checks, #cadence, #pace): which relays are due, the
//! budget that the census shares with collect (docs/spec/collect.md#limits), the pause of a refused answer, and the
//! check itself on a fresh connection. A round holds its rows until it ends; `cycle` stores them with the round.
//!
//! Budget, before each dial: the counts and the pause of the host from `Coordination::host`, read anew, so the
//! connections of collect count; the count of the relay from the `relay_status` rows of the round start; then
//! `Coordination::count_connection`, the instant of the check (`at`). A host or relay at its hourly ceiling waits: the
//! check is late, the relay is due again in the next round, and no row is written. A paused host gets `skip`
//! `monitor` rows. A refused answer pauses the host in the table of the process and in PostgreSQL, for both roles.
//!
//! A check runs in the round of its `at`: one that would start at or after the end of its round does not start in it.
//! It is late, as at the ceiling, so the rows of a round never hold a time of the next one.
//!
//! Hostile relays: an open and a read each end at their timeout (10 s), a message is read up to `MESSAGE_MAX`, and a
//! relay text never enters a log.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{CheckStatus, Health, RelayState};
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_net::addr::{CONNECTIONS_PER_HOST, CONNECTIONS_PER_RELAY, Clock, Kind, Part, Table};
use bigbrotr_net::dial::{self, Guard, Resolve, Socket};
use bigbrotr_net::msg::{ClientMsg, Filter};
use bigbrotr_net::validate::READ_TIMEOUT;
use bigbrotr_store::Store;
use bigbrotr_store::census_reads::CensusRelay;
use bigbrotr_store::chain;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::relay_status::{RelayStatus, Socket as SocketState};
use bigbrotr_store::writer::{CheckKind, CheckRow};
use futures_util::{SinkExt, StreamExt};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use crate::Error;
use crate::monitor::{self, Check, Open, Read, ReadEnd, Reader, Subject};

/// The interval of the `open` + `read` check of an `active` relay that answers (start value,
/// docs/spec/census.md#cadence).
pub const OPEN_READ_MS: i64 = 1_800_000;
/// An `active` `down` relay that collect does not read: the step of the retry ladder after its first hour
/// (docs/spec/collect.md#backoff).
pub const DOWN_MS: i64 = 3_600_000;
/// A `dormant` relay with no `recheck_at`: once a day (docs/spec/census.md#cadence).
pub const DORMANT_MS: i64 = 86_400_000;
/// Parallel checks on clearnet (start value, docs/spec/census.md#pace, rule 5).
pub const PARALLEL: usize = 200;
/// Between two connection starts on one host (start value, docs/spec/census.md#pace, rule 2). The census keeps one
/// connection to a host at a time, under the 2 of the rule.
pub const HOST_GAP: Duration = Duration::from_secs(1);
/// The close frame at the end waits this long at most: a relay that reads nothing does not hold the check.
const CLOSE_WAIT: Duration = Duration::from_secs(1);
/// The send of the `REQ` waits this long at most.
const SEND_WAIT: Duration = Duration::from_secs(10);
const HOUR_MS: i64 = 3_600_000;

/// What the checks of a round and the validation attempts dial with: the one guard, resolver and per-address table of
/// the process, its clock (the waits between two starts on a host), and the coordination rows of the shared budget.
pub struct Net<R> {
    pub(crate) guard: Guard,
    pub(crate) resolver: R,
    pub(crate) table: Table,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) coordination: Coordination,
}

impl<R> Net<R> {
    /// The dialer of a census run, with `table` paced at `gap`, the census part of `[resources]
    /// new_connections_per_second` (docs/spec/census.md#pace, rule 6): every open of a check or of a validation
    /// attempt waits for its turn, one every `gap` over all addresses. The table is paced here, before any dial, and
    /// every dial path of the census takes this `Net`. The wait for a turn is outside the open timeout and `ms`
    /// (`net::dial::dial`), so a check that waits is late, never failed; its `at` stays the start of the check, the
    /// instant of its count. A zero gap paces nothing: the role passes the gap of `config check`, never zero. Here too
    /// the table takes the census part of the shared limits (`Part::CENSUS`, rules 2 and 3): 4 check sockets on an
    /// address, 2 requests to a host in any minute; a socket or a request beyond waits for its place.
    pub fn new(
        guard: Guard,
        resolver: R,
        table: Table,
        clock: Arc<dyn Clock>,
        coordination: Coordination,
        gap: Duration,
    ) -> Net<R> {
        table.pace(gap);
        table.part(Part::CENSUS);
        Net {
            guard,
            resolver,
            table,
            clock,
            coordination,
        }
    }
}

/// The rows of the checks of one round, and each `dormant` relay that they checked, with the time of its check.
#[derive(Debug, Default)]
pub struct Checked {
    pub rows: Vec<CheckRow>,
    /// Kept by `Checks::stored` once the round is stored: a round that is not stored checked none of them, so they
    /// stay due.
    pub dormant: Vec<(RelayId, i64)>,
}

/// The checks of a census run on the dialer of the run: the relays that the run measures, the relays that waited in
/// the last round, and the last check of each `dormant` relay in a stored round of this run.
pub struct Checks<'n, R> {
    net: &'n Net<R>,
    /// The URLs of `[collect] relays = [list]`, read at the start of the run; `None` for `"discovered"`.
    listed: Option<HashSet<RelayUrl>>,
    late: HashSet<RelayId>,
    dormant_checked: HashMap<RelayId, i64>,
}

/// How the check of one relay ended.
enum Done {
    Rows(Box<[CheckRow; 2]>),
    /// The host or the relay is at its hourly ceiling, the count failed, or the round ended before the check started:
    /// no connection, no row.
    Late,
}

impl<'n, R: Resolve + Sync> Checks<'n, R> {
    /// The checks of a run on `net`. With `listed`, the list of `[collect] relays`, a round checks only the relays of
    /// the list; with `None` (`"discovered"`), every relay of the registry (docs/spec/census.md#scope).
    pub fn new(net: &'n Net<R>, listed: Option<&[RelayUrl]>) -> Checks<'n, R> {
        Checks {
            net,
            listed: listed.map(|l| l.iter().cloned().collect()),
            late: HashSet::new(),
            dormant_checked: HashMap::new(),
        }
    }

    /// The checks of the round `[started, finished)`: each due relay of `Store::census_relays` that the run measures
    /// (`Checks::new`), on a fresh connection, the relays of one host one after the other, at most `PARALLEL` hosts at
    /// once. The time of each check is the time of `clock` at its start; a check whose time would be `finished` or
    /// later is late, so each row is inside the round.
    pub async fn round(
        &mut self,
        store: &Store,
        clock: &dyn chain::Clock,
        started: i64,
        finished: i64,
    ) -> Result<Checked, Error> {
        let registry = store.census_relays().await.map_err(Error::Store)?;
        let statuses: HashMap<String, RelayStatus> = self
            .net
            .coordination
            .relay_statuses()
            .await
            .map_err(Error::Store)?
            .into_iter()
            .map(|l| (l.url, l.row))
            .collect();
        let status = |r: &CensusRelay| statuses.get(r.url.as_str());
        // Every `active` relay of the host, listed or not, as `relay show` counts them (docs/spec/api.md#res-relay,
        // `host_active_relays`).
        let mut active_on: HashMap<u32, usize> = HashMap::new();
        // The live sockets of collect to each host (`connected`), for `host_sockets`.
        let mut live_on: HashMap<u32, u16> = HashMap::new();
        for r in &registry.relays {
            if r.state == RelayState::Active {
                *active_on.entry(r.host).or_default() += 1;
            }
            if status(r).is_some_and(|s| s.tick.socket == SocketState::Connected) {
                *live_on.entry(r.host).or_default() += 1;
            }
        }
        // Owned by host: a stream of borrowed relays would make the future of the round `Send` for one lifetime only,
        // and the loop of rounds runs on a task of its own.
        let mut by_host: BTreeMap<u32, Vec<CensusRelay>> = BTreeMap::new();
        for r in registry.relays {
            let is_due = match (r.state, r.health) {
                // With a list, only its relays (docs/spec/census.md#scope).
                _ if self.listed.as_ref().is_some_and(|l| !l.contains(&r.url)) => false,
                _ if self.late.contains(&r.id) => true,
                // Only clearnet before v0.5 (docs/spec/census.md#networks).
                _ if r.network != Network::Clearnet => false,
                (RelayState::Active, Health::Down) => {
                    !collect_reads(status(&r)) && due(r.id, DOWN_MS, started, finished)
                }
                (RelayState::Active, _) => due(
                    r.id,
                    host_interval_ms(active_on.get(&r.host).copied().unwrap_or(1)),
                    started,
                    finished,
                ),
                (RelayState::Dormant, _) => match r.recheck_at.map(unix_ms) {
                    Some(at) => {
                        at < finished && self.dormant_checked.get(&r.id).is_none_or(|c| *c < at)
                    }
                    None => due(r.id, DORMANT_MS, started, finished),
                },
                _ => false,
            };
            if is_due {
                by_host.entry(r.host).or_default().push(r);
            }
        }
        let hosts = futures_util::stream::iter(by_host.into_values())
            .map(|relays| self.host(relays, &statuses, &live_on, clock, finished))
            .buffer_unordered(PARALLEL)
            .collect::<Vec<_>>()
            .await;
        self.late.clear();
        let mut out = Checked::default();
        for (relays, done) in hosts {
            for (r, d) in relays.into_iter().zip(done) {
                match d {
                    Done::Late => {
                        self.late.insert(r.id);
                    }
                    Done::Rows(rows) => {
                        // A check that a pause skipped is no check of the dormant relay.
                        if r.state == RelayState::Dormant && rows[0].status != CheckStatus::Skip {
                            out.dormant.push((r.id, rows[0].at_ms));
                        }
                        out.rows.extend(*rows);
                    }
                }
            }
        }
        Ok(out)
    }

    /// Keeps the checks of `dormant` relays of a stored round (`Checked::dormant`): a relay with a `recheck_at` is due
    /// again only once its `recheck_at` is after its last check.
    pub fn stored(&mut self, dormant: Vec<(RelayId, i64)>) {
        self.dormant_checked.extend(dormant);
    }

    /// The checks of the due relays of one host, one after the other, `HOST_GAP` apart.
    async fn host(
        &self,
        relays: Vec<CensusRelay>,
        statuses: &HashMap<String, RelayStatus>,
        live_on: &HashMap<u32, u16>,
        clock: &dyn chain::Clock,
        finished: i64,
    ) -> (Vec<CensusRelay>, Vec<Done>) {
        let mut done = Vec::with_capacity(relays.len());
        let mut dialed = false;
        for r in &relays {
            if dialed {
                self.net.clock.sleep(HOST_GAP).await;
            }
            let collect = live_on.get(&r.host).copied().unwrap_or(0);
            let d = self
                .relay(r, statuses.get(r.url.as_str()), collect, clock, finished)
                .await;
            // A check whose host was paused, or that waits, started no connection.
            dialed = matches!(&d, Done::Rows(rows) if rows[0].status != CheckStatus::Skip);
            done.push(d);
        }
        (relays, done)
    }

    /// The check of one relay in the round that ends at `finished`: the budget, then the `open` and the `read`, then
    /// the pause of a refused answer.
    async fn relay(
        &self,
        r: &CensusRelay,
        status: Option<&RelayStatus>,
        collect_sockets: u16,
        clock: &dyn chain::Clock,
        finished: i64,
    ) -> Done {
        let at_ms = clock.now_ms();
        if at_ms >= finished {
            return Done::Late;
        }
        let at = system_time(at_ms);
        let s = Subject {
            relay: r.id,
            host: r.host,
            at_ms,
        };
        let paused = |s| {
            Done::Rows(Box::new([
                Check::Paused(CheckKind::Open).row(s),
                Check::Paused(CheckKind::Read).row(s),
            ]))
        };
        let coordination = &self.net.coordination;
        let host = match coordination.host(r.host, at).await {
            Ok(host) => host,
            Err(e) => {
                tracing::warn!(relay = r.id.0, error = %e, "the budget of a host is not read: the check waits");
                return Done::Late;
            }
        };
        if host.refused_until.is_some_and(|u| u > at) || self.net.table.paused(&r.url).is_some() {
            return paused(s);
        }
        let hour = at_ms - at_ms.rem_euclid(HOUR_MS);
        let relay_hour = status
            .filter(|s| s.hour_start.map(unix_ms) == Some(hour))
            .map_or(0, |s| usize::try_from(s.conns_hour).unwrap_or(0));
        let host_hour = usize::try_from(host.conns_hour).unwrap_or(usize::MAX);
        if host_hour >= CONNECTIONS_PER_HOST || relay_hour >= CONNECTIONS_PER_RELAY {
            return Done::Late;
        }
        if let Err(e) = coordination.count_connection(r.id, at).await {
            tracing::warn!(relay = r.id.0, error = %e, "a connection is not counted: the check waits");
            return Done::Late;
        }
        let host_sockets = collect_sockets
            .saturating_add(u16::try_from(self.net.table.host_sockets(&r.url)).unwrap_or(u16::MAX));
        let (open, read) = self.open_read(&r.url, host_sockets).await;
        if let Some((refusal, own)) = monitor::refusal(&open, read.as_ref(), at_ms) {
            let spread = rand::random_range(
                -bigbrotr_core::refusal::SPREAD_PERMILLE..=bigbrotr_core::refusal::SPREAD_PERMILLE,
            );
            let pause = self.net.table.refused(&r.url, refusal, own, spread);
            let wait = i32::try_from(pause.wait_s).unwrap_or(i32::MAX);
            if let Err(e) = coordination
                .pause_host(r.id, at, system_time(pause.until_ms), wait)
                .await
            {
                tracing::warn!(relay = r.id.0, error = %e, "the pause of a host is not written");
            }
        } else if read
            .as_ref()
            .is_some_and(|r| matches!(r.end, ReadEnd::Eose | ReadEnd::Event))
        {
            self.net.table.on_success(&r.url);
        }
        Done::Rows(Box::new([
            Check::Open(open).row(s),
            Check::Read(read).row(s),
        ]))
    }

    /// The `open` on a fresh connection and, when it opened, the `read` on its socket.
    async fn open_read(&self, url: &RelayUrl, host_sockets: u16) -> (Open, Option<Read>) {
        let net = &self.net;
        // The room of the `REQ` before the open, its slot after it (`read`): the socket does not wait idle for the
        // slot, which a relay or a proxy can close.
        net.table.request_room(url).await;
        match dial::dial(
            url,
            &net.guard,
            &net.resolver,
            &net.table,
            Kind::Other,
            monitor::MESSAGE_MAX,
        )
        .await
        {
            Err(failed) => {
                let failed = *failed;
                let open = Open {
                    failure: Some(failed.reason),
                    phases: failed.phases,
                    families: failed.families.settled().await,
                    peer: None,
                    kept: failed.kept,
                    cdn: None,
                    host_sockets,
                };
                (open, None)
            }
            Ok(dialed) => {
                let peer: IpAddr = dialed.socket.peer.ip();
                let mut socket = dialed.socket;
                let (read, families) = tokio::join!(
                    read(&mut socket, &net.table, url),
                    dialed.families.settled()
                );
                let _ = tokio::time::timeout(CLOSE_WAIT, socket.ws.close(None)).await;
                let open = Open {
                    failure: None,
                    phases: dialed.phases,
                    families,
                    peer: Some(peer),
                    kept: Default::default(),
                    cdn: net.table.cdn(peer).map(str::to_owned),
                    host_sockets,
                };
                (open, Some(read))
            }
        }
    }
}

/// `["REQ", SUB, {"limit":1}]` with a request slot of the host, then its answer until `READ_TIMEOUT` after the send.
async fn read(socket: &mut Socket, table: &Table, url: &RelayUrl) -> Read {
    let reader = Reader::default();
    let Ok(slot) = table.request(url).await else {
        return reader.read(ReadEnd::Paused);
    };
    let req = ClientMsg::Req {
        sub: monitor::SUB.to_owned(),
        filter: Filter {
            limit: Some(1),
            ..Filter::default()
        },
    };
    let sent = tokio::time::timeout(SEND_WAIT, socket.ws.send(Message::text(req.encode()))).await;
    drop(slot);
    if !matches!(sent, Ok(Ok(()))) {
        return reader.read(ReadEnd::Broken);
    }
    let start = Instant::now();
    let deadline = start + READ_TIMEOUT;
    let mut reader = reader;
    loop {
        let end = match tokio::time::timeout_at(deadline, socket.ws.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => {
                let ms = u32::try_from(start.elapsed().as_millis()).unwrap_or(u32::MAX);
                match reader.frame(text.as_bytes(), ms) {
                    Some(end) => end,
                    None => continue,
                }
            }
            // A close frame ends the socket at the next read; a binary message marks a message above the limit or
            // no NIP-01 message; tungstenite answers a ping.
            Ok(Some(Ok(_))) => continue,
            Ok(Some(Err(_)) | None) => reader.broken(),
            Err(_) => reader.timed_out(),
        };
        return reader.read(end);
    }
}

/// Collect reads a relay when its socket state is `connected` or `backoff`: its live socket, or its own connection
/// attempts, are the rounds of the relay (docs/spec/census.md#cadence, `active` · down).
fn collect_reads(status: Option<&RelayStatus>) -> bool {
    status.is_some_and(|s| matches!(s.tick.socket, SocketState::Connected | SocketState::Backoff))
}

/// The interval of the checks of an `active` relay on a host with `relays` active relays: the smallest multiple of
/// `OPEN_READ_MS` that keeps the census connections of the host under its hourly ceiling
/// (docs/spec/census.md#pace, rule 2). A host with 40 relays gets 60 min.
pub fn host_interval_ms(relays: usize) -> i64 {
    let per_hour_each = usize::try_from(HOUR_MS / OPEN_READ_MS).unwrap_or(1);
    let k = relays
        .saturating_mul(per_hour_each)
        .div_ceil(CONNECTIONS_PER_HOST)
        .max(1);
    OPEN_READ_MS.saturating_mul(i64::try_from(k).unwrap_or(i64::MAX / OPEN_READ_MS))
}

/// Whether a check point of `relay`, every `period` from its fixed offset `hash(relay id) mod period`, falls in
/// `[started, finished)` (docs/spec/census.md#pace, rule 1). Rounds tile the time, so each point falls in one round.
pub fn due(relay: RelayId, period: i64, started: i64, finished: i64) -> bool {
    let offset = offset(relay, period);
    started + (offset - started).rem_euclid(period) < finished
}

/// The fixed offset of `relay` in `period`: the same in every run (SplitMix64 of the id).
pub fn offset(relay: RelayId, period: i64) -> i64 {
    let mut z = u64::from(relay.0).wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    let period = u64::try_from(period.max(1)).unwrap_or(1);
    i64::try_from(z % period).unwrap_or(0)
}

pub(crate) fn system_time(ms: i64) -> SystemTime {
    let d = Duration::from_millis(ms.unsigned_abs());
    if ms >= 0 {
        UNIX_EPOCH + d
    } else {
        UNIX_EPOCH - d
    }
}

fn unix_ms(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_millis()).unwrap_or(i64::MAX),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the interval of a host is the smallest multiple of 30 min that keeps 2 census connections an hour per
    // relay at 30 min under 60 an hour for the host: 30 min up to 30 relays, 60 min for 40, 90 min for 61.
    // Source of truth: docs/spec/census.md#pace, rule 2 (the example: 40 active relays get 60 min).
    #[test]
    fn host_intervals() {
        let min = 60_000;
        for (relays, interval) in [
            (0, 30),
            (1, 30),
            (30, 30),
            (31, 60),
            (40, 60),
            (60, 60),
            (61, 90),
        ] {
            assert_eq!(host_interval_ms(relays), interval * min, "{relays}");
        }
    }

    // Property: over any run of whole periods cut into 5-min rounds that tile the time, each relay is due in exactly
    // one round per period, at the same offset in each period; and the offsets of 1,000 relays spread over the period
    // (no 5-min slice of a 30-min period holds more than a third of them). Source of truth: docs/spec/census.md#pace,
    // rule 1; docs/spec/census.md#canary ("Round": a slice of 5 min); the counts worked out here.
    #[test]
    fn spread_and_once_per_period() {
        let slice = 300_000;
        let t0 = 1_796_854_500_000;
        let mut per_slice = [0usize; 6];
        for id in 1..=1_000u32 {
            for period in [OPEN_READ_MS, 2 * OPEN_READ_MS, DOWN_MS] {
                let rounds: Vec<i64> = (0..(2 * period / slice))
                    .map(|k| t0 + k * slice)
                    .filter(|s| due(RelayId(id), period, *s, s + slice))
                    .collect();
                assert_eq!(rounds.len(), 2, "{id} {period}");
                assert_eq!(rounds[1] - rounds[0], period, "{id} {period}");
            }
            let first = (0..6)
                .find(|k| {
                    due(
                        RelayId(id),
                        OPEN_READ_MS,
                        t0 + k * slice,
                        t0 + (k + 1) * slice,
                    )
                })
                .unwrap_or(0);
            per_slice[usize::try_from(first).unwrap_or(0)] += 1;
        }
        assert!(per_slice.iter().all(|n| *n < 334), "{per_slice:?}");
    }
}
