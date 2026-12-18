//! The relay status rows of collect (docs/spec/flow.md#status, docs/spec/data.md#postgresql, `relay_status`) and the
//! host pauses that they share (docs/spec/collect.md#backoff, rule 1).
//!
//! - A refusal: the pause that the shared table of the actors holds for the host goes into the rows of every relay
//!   of that host at once (`Rows::refused`).
//! - The 10 s tick (`Rows::tick`): the rows give the table each pause in force that it does not hold yet (another
//!   role wrote it, or an earlier process); each pause of the table that the rows do not hold yet is written again
//!   (its first write failed); then each relay gets the tick columns of its actor's snapshot and of collect's own
//!   values, and only a row whose values changed is written.
//! - The start (`Rows::start`) takes the pauses of the rows before any actor dials, and the stop writes the last
//!   snapshot of each actor (`Rows::last`).
//!
//! The columns that other writers own keep the values of the row: the probe fields and the depth limit, the run of
//! refused rounds, the spot checks, the pause and the counters. The runner's probe write and the tick hold one lock
//! (`Board::writes`), so a tick never writes back a probe field that it read before that probe was written.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::RelayId;
use bigbrotr_core::refusal::{Pause, Refusal};
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_net::actor::status::{Outcome, Socket, Status};
use bigbrotr_net::addr::Table;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::relay_status::{self, Listed, Tick};
use bigbrotr_store::writer::ColdBytes;
use tokio::sync::watch;

use super::flow::{Actors, Shares, read_actors};

/// The URL of each relay that has an actor: the role and the runner add one with each actor they start.
pub(super) type Urls = Arc<RwLock<BTreeMap<RelayId, RelayUrl>>>;

/// What the history runner tells the rows, shared with them. A clone is the same board.
#[derive(Clone, Default)]
pub(super) struct Board {
    pub(super) urls: Urls,
    /// The `wanted` rows of each relay as the runner counted them at its last plan step.
    wanted: Arc<Mutex<HashMap<RelayId, u64>>>,
    /// The last snapshot of each actor that the runner stopped, for the next tick.
    ended: Arc<Mutex<Vec<(RelayId, Status)>>>,
    /// Held by each write of the tick columns.
    writes: Arc<tokio::sync::Mutex<()>>,
}

impl Board {
    pub(super) fn url(&self, relay: RelayId) -> Option<RelayUrl> {
        self.urls
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&relay)
            .cloned()
    }

    pub(super) fn add(&self, relay: RelayId, url: RelayUrl) {
        self.urls
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(relay, url);
    }

    pub(super) fn wanted(&self, relay: RelayId, rows: u64) {
        self.wanted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(relay, rows);
    }

    /// The actor of `relay` ended with `last`: the next tick writes it, so the row of a removed relay shows how it
    /// ended.
    pub(super) fn ended(&self, relay: RelayId, last: Status) {
        self.ended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((relay, last));
    }

    /// The lock of a write of the tick columns outside the tick: the probe of the runner.
    pub(super) async fn write(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.writes.lock().await
    }

    fn take_ended(&self) -> Vec<(RelayId, Status)> {
        std::mem::take(&mut *self.ended.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Puts back the snapshots of a write that failed, before any that came during it: the later one of a relay wins.
    fn put_back(&self, earlier: Vec<(RelayId, Status)>) {
        let mut ended = self.ended.lock().unwrap_or_else(PoisonError::into_inner);
        let later = std::mem::replace(&mut *ended, earlier);
        ended.extend(later);
    }
}

/// The writer of the rows, on a PostgreSQL connection of its own that opens again after it ended.
pub(super) struct Rows {
    coordination: Coordination,
    table: Table,
    board: Board,
    actors: Actors,
    shares: Shares,
    cold: watch::Receiver<ColdBytes>,
}

impl Rows {
    /// The rows of the role, started before any actor dials: the pauses in force in the rows go into the table, so
    /// no actor dials a paused host, also after a restart. Not read: the first tick takes them.
    pub(super) async fn start(
        coordination: Coordination,
        table: Table,
        board: Board,
        actors: Actors,
        shares: Shares,
        cold: watch::Receiver<ColdBytes>,
    ) -> Rows {
        let rows = Rows {
            coordination,
            table,
            board,
            actors,
            shares,
            cold,
        };
        match rows.coordination.relay_statuses().await {
            Ok(listed) => rows.take_pauses(&listed, SystemTime::now()),
            Err(e) => {
                tracing::warn!(error = %e, "host pauses not read at the start; the first tick reads them")
            }
        }
        rows
    }

    /// The actors of `relays` were refused: the pause of each host goes into the rows of all its relays, once per
    /// host. A write that fails is written again at the next tick.
    pub(super) async fn refused(&self, relays: impl IntoIterator<Item = RelayId>) {
        let at = SystemTime::now();
        let mut hosts = HashSet::new();
        for relay in relays {
            let Some(url) = self.board.url(relay) else {
                continue;
            };
            let Some(pause) = self.table.paused(&url) else {
                continue;
            };
            if hosts.insert(url.host().to_owned()) {
                self.pause_host(relay, at, pause).await;
            }
        }
    }

    /// The 10 s tick at `at`.
    pub(super) async fn tick(&self, at: SystemTime) {
        let running: Vec<(RelayId, Status)> = read_actors(&self.actors)
            .iter()
            .map(|(relay, a)| (*relay, a.status()))
            .collect();
        self.write(at, running).await;
    }

    /// The stop: the last snapshot of each actor of the role, as `Handle::join` gave it.
    pub(super) async fn last(&self, at: SystemTime, joined: Vec<(RelayId, Status)>) {
        self.write(at, joined).await;
    }

    async fn write(&self, at: SystemTime, snapshots: Vec<(RelayId, Status)>) {
        let _writes = self.board.writes.lock().await;
        let ended = self.board.take_ended();
        let rows = match self.coordination.relay_statuses().await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "relay status rows not read; the next tick writes them");
                self.board.put_back(ended);
                return;
            }
        };
        self.take_pauses(&rows, at);
        // A running actor of a relay wins over the last snapshot of an earlier actor of it. The others wait for the
        // next tick if this write fails: no actor of theirs gives a later snapshot.
        let running: HashSet<RelayId> = snapshots.iter().map(|(relay, _)| *relay).collect();
        let removed: Vec<(RelayId, Status)> = ended
            .iter()
            .filter(|(relay, _)| !running.contains(relay))
            .cloned()
            .collect();
        let snapshots: BTreeMap<RelayId, Status> = ended.into_iter().chain(snapshots).collect();
        let rows: HashMap<i32, &Listed> = rows.iter().map(|l| (l.row.tick.relay, l)).collect();
        self.write_pauses(at, &rows, snapshots.keys().copied())
            .await;
        let cold = self.cold.borrow().clone();
        let shares = self.shares.of(unix_ms(at));
        let wanted = self
            .board
            .wanted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let ticks: Vec<Tick> = snapshots
            .iter()
            .filter_map(|(relay, s)| {
                let key = i32::try_from(relay.0).ok()?;
                let ours = Ours {
                    cold: cold.relays.get(relay).copied().unwrap_or(0),
                    wanted: wanted.get(relay).copied(),
                    sole: shares
                        .as_ref()
                        .map(|m| m.get(relay).copied().unwrap_or(0.0)),
                };
                Some(tick(key, rows.get(&key).map(|l| &l.row.tick), s, ours))
            })
            .collect();
        if let Err(e) = self.coordination.upsert_relay_status(at, &ticks).await {
            tracing::warn!(error = %e, "relay status rows not written; the next tick writes them");
            self.board.put_back(removed);
        }
    }

    /// Each pause of `rows` in force at `at` that ends later than the table's pause of its host goes into the table.
    fn take_pauses(&self, rows: &[Listed], at: SystemTime) {
        let now = unix_ms(at);
        for l in rows {
            let Some(until_ms) = l.row.refused_until.map(unix_ms).filter(|&u| u > now) else {
                continue;
            };
            let Ok(url) = canonical(&l.url) else {
                continue;
            };
            if self
                .table
                .paused(&url)
                .is_some_and(|p| p.until_ms >= until_ms)
            {
                continue;
            }
            let wait_s = l
                .row
                .refused_wait
                .and_then(|w| u32::try_from(w).ok())
                .unwrap_or(0);
            self.table.pause(&url, Pause { until_ms, wait_s });
        }
    }

    /// Each pause of the table in force for a relay of `relays` that its row does not hold yet is written, once per
    /// host: a pause whose write failed, or one that a refusal set between two reads.
    async fn write_pauses(
        &self,
        at: SystemTime,
        rows: &HashMap<i32, &Listed>,
        relays: impl Iterator<Item = RelayId>,
    ) {
        let mut hosts = HashSet::new();
        for relay in relays {
            let Some(url) = self.board.url(relay) else {
                continue;
            };
            let Some(pause) = self.table.paused(&url) else {
                continue;
            };
            let held = i32::try_from(relay.0)
                .ok()
                .and_then(|k| rows.get(&k))
                .and_then(|l| l.row.refused_until)
                .is_some_and(|u| unix_ms(u) >= pause.until_ms);
            if !held && hosts.insert(url.host().to_owned()) {
                self.pause_host(relay, at, pause).await;
            }
        }
    }

    async fn pause_host(&self, relay: RelayId, at: SystemTime, pause: Pause) {
        let until = time(pause.until_ms).unwrap_or(at);
        let wait = i32::try_from(pause.wait_s).unwrap_or(i32::MAX);
        if let Err(e) = self.coordination.pause_host(relay, at, until, wait).await {
            tracing::warn!(error = %e, relay = relay.0, "host pause not written; the next tick writes it");
        }
    }
}

/// The values of a row that collect knows beside the actor: the cold bytes of the writer, the `wanted` rows that the
/// runner counted (`None`: not counted, the row keeps its value) and the sole-source share (`None`: under the floor
/// of the sample, NULL).
struct Ours {
    cold: u64,
    wanted: Option<u64>,
    sole: Option<f64>,
}

/// The tick columns of `relay`: the row's own `base` with the snapshot `s` and `ours` over it.
fn tick(relay: i32, base: Option<&Tick>, s: &Status, ours: Ours) -> Tick {
    let mut t = base.cloned().unwrap_or_else(|| Tick::new(relay));
    t.socket = match s.socket {
        Socket::Probe => relay_status::Socket::Probe,
        Socket::Connected => relay_status::Socket::Connected,
        Socket::Backoff => relay_status::Socket::Backoff,
        Socket::Refused => relay_status::Socket::Refused,
        Socket::Revisit => relay_status::Socket::Revisit,
    };
    (t.outcome, t.outcome_reason) = match s.outcome {
        None => (None, None),
        Some(Outcome::Answered) => (Some(relay_status::Outcome::Answered), None),
        Some(Outcome::Failed(r)) => (Some(relay_status::Outcome::Failed), reason(r)),
        Some(Outcome::Refused(r)) => (Some(relay_status::Outcome::Refused), Some(answer(r))),
    };
    t.outcome_at = s.outcome_at_ms.and_then(time);
    t.failed_run = i16::try_from(s.failed_run).unwrap_or(i16::MAX);
    t.attempts = i32::try_from(s.attempts).unwrap_or(i32::MAX);
    t.next_attempt = s.next_attempt_ms.and_then(time);
    t.last_error = s.last_error.and_then(reason);
    t.live_rate = Some(real(s.live_rate));
    t.live_event_at = s.live_event_at_ms.and_then(time);
    t.bucket = Some(real(s.bucket));
    t.read_pause_ms = Some(i64::try_from(s.read_pause.as_millis()).unwrap_or(i64::MAX));
    t.credit_bytes = Some(int(s.credit_bytes));
    t.served_today = Some(int(s.served_today));
    t.silence_closes = Some(i32::try_from(s.silence_closes).unwrap_or(i32::MAX));
    t.cold_bytes = Some(int(ours.cold));
    if let Some(w) = ours.wanted {
        t.wanted = Some(i32::try_from(w).unwrap_or(i32::MAX));
    }
    t.sole_source = ours.sole.map(real);
    t
}

/// The name of a check reason, as the `checks` rows store it (docs/spec/census.md#check-result).
fn reason(r: CheckReason) -> Option<String> {
    serde_json::to_value(r)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
}

/// The refused answer, as the keys of `refusals_day` name it.
fn answer(r: Refusal) -> String {
    let word = match r {
        Refusal::Http(429) => relay_status::Refusal::Http429,
        Refusal::Http(403) => relay_status::Refusal::Http403,
        Refusal::Http(503) => relay_status::Refusal::Http503,
        Refusal::Http(status) => return status.to_string(),
        Refusal::ClosedRateLimited => relay_status::Refusal::RateLimited,
        Refusal::Notice => relay_status::Refusal::Notice,
    };
    word.as_str().to_owned()
}

fn time(unix_ms: i64) -> Option<SystemTime> {
    u64::try_from(unix_ms)
        .ok()
        .map(|ms| UNIX_EPOCH + Duration::from_millis(ms))
}

fn unix_ms(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn int(x: u64) -> i64 {
    i64::try_from(x).unwrap_or(i64::MAX)
}

// The column is a `real`: its last bits change no reading of a rate, a level or a share.
#[allow(clippy::as_conversions, clippy::cast_possible_truncation)]
fn real(x: f64) -> f32 {
    x as f32
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    // Property: the outcome of a snapshot goes into the row as its words: a failure by the name of its check reason, a
    // refusal by its answer, as `refusals_day` keys it; the columns of other writers keep the row's values. Source of
    // truth: docs/spec/data.md#postgresql (`outcome_reason`: the check reason of census.md#check-result or the
    // refused answer; `refusals_day` keys 429, 403, 503, rate-limited, notice) and the reason list of
    // docs/spec/census.md#check-result, by hand.
    #[test]
    fn outcome_words_and_kept_columns() {
        let cases = [
            (Outcome::Answered, "answered", None),
            (Outcome::Failed(CheckReason::Tls), "failed", Some("tls")),
            (
                Outcome::Failed(CheckReason::BlockedAddress),
                "failed",
                Some("blocked-address"),
            ),
            (Outcome::Refused(Refusal::Http(429)), "refused", Some("429")),
            (Outcome::Refused(Refusal::Http(403)), "refused", Some("403")),
            (Outcome::Refused(Refusal::Http(503)), "refused", Some("503")),
            (Outcome::Refused(Refusal::Http(418)), "refused", Some("418")),
            (
                Outcome::Refused(Refusal::ClosedRateLimited),
                "refused",
                Some("rate-limited"),
            ),
            (Outcome::Refused(Refusal::Notice), "refused", Some("notice")),
        ];
        let mut base = Tick::new(7);
        base.class = Some(relay_status::Class::Nip77);
        base.depth_limit = Some(1_700_000_000);
        base.wanted = Some(12);
        for (outcome, word, reason) in cases {
            let s = Status {
                socket: Socket::Connected,
                outcome: Some(outcome),
                outcome_at_ms: Some(1_700_000_000_000),
                failed_run: 70_000,
                attempts: 0,
                next_attempt_ms: None,
                last_error: None,
                live_rate: 0.0,
                live_event_at_ms: None,
                bucket: 0.0,
                credit_bytes: 0,
                broad_filters_refused: None,
                day: 0,
                served_today: 0,
                silence_closes: 0,
                read_pause: Duration::ZERO,
            };
            let ours = Ours {
                cold: 5,
                wanted: None,
                sole: None,
            };
            let t = tick(7, Some(&base), &s, ours);
            assert_eq!(t.outcome.map(relay_status::Outcome::as_str), Some(word));
            assert_eq!(t.outcome_reason.as_deref(), reason);
            assert_eq!(t.failed_run, i16::MAX, "a count past the column saturates");
            assert_eq!(
                (
                    t.class,
                    t.depth_limit,
                    t.wanted,
                    t.cold_bytes,
                    t.sole_source
                ),
                (
                    Some(relay_status::Class::Nip77),
                    Some(1_700_000_000),
                    Some(12),
                    Some(5),
                    None
                )
            );
        }
    }
}
