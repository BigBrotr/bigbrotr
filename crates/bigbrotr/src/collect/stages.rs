//! The stage summary of collect (docs/spec/flow.md#status): the `collect` part of the `governor` row, which collect
//! builds at its own 10 s tick and gives the governor on a `watch` channel, so `bigbrotr status` reads every number of
//! collect from PostgreSQL alone. `status::stages::Collect` is its shape; this file fills it.
//!
//! One `Tally` per process; its clones share it. Each part of collect tells it what only that part sees:
//!
//! - the admission stage: each live copy it takes (`Tally::live`), each copy it sends to the chain, with how the dedupe
//!   map decided it (`Tally::copy`), and the copies that wait in it (`Tally::queue`);
//! - the governor flow: each acknowledged epoch, with its W, its slowest locator step and the bodies that the chain
//!   found stored (`Tally::ack`);
//! - the history runner: the relays of the history classes and those with a second left to ask, by the function of
//!   the plan (docs/spec/collect.md#history-asks), with what each of these waits for, the hosts that hold one by their
//!   pause, the months that they are asked, what they gave and when they end (`Tally::history`); and the bodies
//!   asked by id (`Tally::fetched`, `Tally::waiting_since`).
//!
//! The tick reads the rest at its own instant (`Reading`): the socket states that the relay status rows of the same
//! tick hold, the host pauses, the relays that wait for their host, the pools, the cold bytes, the chain in flight, the
//! byte counters of the sockets, the time that the verify pool worked and the cgroup. A rate or a share of copies is of
//! the last minute, each lag a nearest-rank p95 of the last minute, the busy share of the verify pool since the tick
//! before, the share of known ids that the map answered since the start, and that of repeated bodies since the chain
//! started.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{CollectRelays, HistoryWaits, Ingest, NoLiveRelays, PresentLeft};
use bigbrotr_core::path::Opens;
use bigbrotr_core::relay_state::refuses;
use bigbrotr_core::session::Status;
use bigbrotr_net::actor::OwnFault;
use bigbrotr_net::actor::status::Socket;
use bigbrotr_net::verify::Verify;
use bigbrotr_store::pg::rows::relay_status::NoLive;
use bigbrotr_store::writer::{Ack, Lane, Lanes, UnsureBodies};

use super::rows::Seen;
use super::scheduler::plan::Months;
use crate::render::form::{float, ratio, whole};
use crate::status::stages::{
    Admission, Collect, Dedupe, Derived, Ends, History, Hosts, Lag, Memory, Permits, Received,
    Sizes, Sockets, Stages, Wanted, Writer,
};

/// Rates, the shares of the last minute and the lags span this much.
const MINUTE_MS: i64 = 60_000;
/// The read pauses of the `sockets` row span the last 10 min.
const PAUSES_MS: i64 = 600_000;
/// The rate of history spans the last hour.
const HOUR_MS: i64 = 3_600_000;
/// A host refused in the last 24 h counts in `hosts.refusing_24h`.
const DAY_MS: i64 = 86_400_000;

/// How the admission stage decided a copy that it sent to the chain (docs/spec/collect.md#dedupe-map).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Decided {
    /// The map knew the id: no read of the engine.
    Map,
    /// The known read found the body: a known id that needed a read.
    Read,
    /// A new body: the known read found none.
    New,
    /// A live copy of an id that the map lacks: the chain asks the record, and its acknowledgement says whether it was a
    /// body or a copy of a stored one (`Ack::unsure`).
    Unsure,
}

/// The time that the threads of the verify pool worked, read at one instant.
#[derive(Clone, Copy, Debug)]
pub(super) struct Worked {
    /// Real time, as the pool counts it: neither the time of the tick nor a clock that steps.
    pub(super) at: Instant,
    /// All threads added up, since the start of the pool.
    pub(super) worked: Duration,
    pub(super) threads: usize,
}

impl Worked {
    pub(super) fn of(pool: &Verify) -> Worked {
        Worked {
            at: Instant::now(),
            worked: pool.worked(),
            threads: pool.threads(),
        }
    }

    /// The part of the time of every thread since `before` that the threads worked. The pool counts a check when it
    /// ends, so one that began before `before` can bring more than the time between: at most 1. `None` with no time
    /// between.
    fn share_since(self, before: Worked) -> Option<f64> {
        let threads = float(u64::try_from(self.threads).unwrap_or(u64::MAX));
        let whole = self.at.duration_since(before.at).as_secs_f64() * threads;
        let worked = self.worked.saturating_sub(before.worked).as_secs_f64();
        (whole > 0.0).then(|| (worked / whole).min(1.0))
    }
}

/// The copies that wait in the admission stage at one instant (the rows `admission` and `dedupe` of
/// `status collect`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Queue {
    /// Ids that wait for a known read, the read in flight included.
    pub(super) waiting: u64,
    /// The receive time of the first of them in line, Unix ms.
    pub(super) fallback_first_ms: Option<i64>,
    /// Bytes of every copy that waits in the stage: the copies that wait for a known read and the history copies that
    /// wait for room.
    pub(super) bytes: u64,
    /// The receive time of the first of them in line, Unix ms.
    pub(super) first_ms: Option<i64>,
}

/// What the tick reads at its own instant, beside the tally.
#[derive(Debug, Default)]
pub(super) struct Reading {
    /// What the relay status rows of the same tick hold of the running relays.
    pub(super) seen: Seen,
    pub(super) sizes: Sizes,
    /// The history connections that hold a place.
    pub(super) history: usize,
    /// Bytes in use of the live pool and of the history pool.
    pub(super) live_bytes: u64,
    pub(super) history_bytes: u64,
    /// The total of the cold buffers on its quota, and the oldest `pinned` time, Unix ms.
    pub(super) cold_bytes: u64,
    /// The cold total of history is at its quota.
    pub(super) cold_holds: bool,
    pub(super) pinned_ms: Option<i64>,
    /// The time at which the chain took the epoch in flight, Unix ms; `None` with none in flight.
    pub(super) chain_ms: Option<i64>,
    /// The counters of the sockets since the start: bytes received live, bytes received by every other method,
    /// seconds of read pauses.
    pub(super) received_live: u64,
    pub(super) received_other: u64,
    pub(super) read_pause_s: f64,
    /// The memory in use and its limit, in bytes (`memory`).
    pub(super) memory: (u64, u64),
    /// The hold of the memory of history (docs/spec/flow.md#history-memory).
    pub(super) memory_hold: bool,
    /// The ids of the dedupe map at the last read of a tick that found the map free; `None` before the first.
    pub(super) map_entries: Option<u64>,
    /// The verify pool of the actors.
    pub(super) verify: Option<Worked>,
    /// The counts of the dials (`Table::opens`), and the gap of the pace now, which the census can have made longer.
    pub(super) opens: Opens,
    pub(super) gap: Duration,
}

/// The relays by socket state (docs/spec/collect.md#backoff), as their status rows hold it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct States {
    pub(super) connected: u32,
    /// `revisit`, but for the traffic limit.
    pub(super) revisit: u32,
    /// `revisit` for the traffic limit (docs/spec/flow.md#live-cap).
    pub(super) traffic: u32,
    /// `probe`, but for those with no live connection by rule.
    pub(super) probe: u32,
    pub(super) no_live: NoLiveRelays,
    pub(super) spent: u32,
    pub(super) backoff: u32,
    /// `refused` with a run of refused rounds shorter than 7 days, or with none known.
    pub(super) paused: u32,
    /// `refused` with a run of 7 days or more: "refuses this installation" (docs/spec/census.md#refusals).
    pub(super) refusing: u32,
    /// Of `probe`: no connection of the relay has ended yet, not even with an error.
    pub(super) first_dial: u32,
}

impl States {
    /// Counts one relay: its socket state, why it has no live connection by rule, and the start of its run of refused
    /// rounds, at `at_ms`.
    pub(super) fn count(
        &mut self,
        socket: Socket,
        why: Option<NoLive>,
        refused_since_ms: Option<i64>,
        at_ms: i64,
    ) {
        let n = match (socket, why) {
            (_, Some(NoLive::AuthRequired)) => &mut self.no_live.auth_required,
            (_, Some(NoLive::Blocked)) => &mut self.no_live.blocked,
            (_, Some(NoLive::BroadFiltersRefused)) => &mut self.no_live.broad_filters_refused,
            (_, Some(NoLive::TrafficLimit)) => &mut self.traffic,
            (Socket::Revisit, _) => &mut self.revisit,
            (Socket::Connected, _) => &mut self.connected,
            (Socket::Spent, _) => &mut self.spent,
            (Socket::Backoff, _) => &mut self.backoff,
            (Socket::Refused, _) if refused_since_ms.is_some_and(|s| refuses(s, at_ms)) => {
                &mut self.refusing
            }
            (Socket::Refused, _) => &mut self.paused,
            (Socket::Probe, _) => &mut self.probe,
        };
        *n += 1;
    }
}

/// What the parts of collect tell the stage summary between two ticks. Clones share it.
#[derive(Clone)]
pub(super) struct Tally(Arc<Mutex<Inner>>);

struct Inner {
    since_ms: i64,
    loaded: String,
    /// `Collect::auth_clock_off_s`.
    clock_off_s: Option<i64>,
    /// `since` as the file writes it.
    since: String,
    share: u64,
    /// The gap between two opens of the role.
    gap: Duration,
    copies_total: u64,
    /// Copies of known ids, by the map and by a read.
    by_map: u64,
    by_read: u64,
    copies: Counts,
    new: Counts,
    admit: Lags,
    live: Lags,
    derived: Lags,
    fetched: Counts,
    run: Run,
    /// The hosts that refused collect, with the time of the last refusal.
    refused: HashMap<String, i64>,
    /// The counters of the sockets at each tick of the last hour and the one before, in the order of their times.
    /// At first the 0 of the start is among them.
    samples: VecDeque<Sample>,
    /// The sessions since the last line of them, and the time of that line, or of the start.
    sessions: Sessions,
    said_ms: i64,
}

/// What the relays did in one minute, for one log line: a line for each of them would hide what a person may act on
/// (docs/spec/code.md#logs).
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Sessions {
    started: u64,
    /// The ends by status; those of live sessions that broke off also by `SessionEnd::cause`.
    ended: BTreeMap<&'static str, u64>,
    live_interrupted: BTreeMap<String, u64>,
}

impl Sessions {
    pub(super) fn log(&self) {
        tracing::info!(
            started = self.started,
            ended = %counts(&self.ended),
            live_interrupted = %counts(&self.live_interrupted),
            "sessions with relays in the last minute"
        );
    }
}

/// `ok 12, interrupted 3`, or `none`.
fn counts<K: std::fmt::Display>(of: &BTreeMap<K, u64>) -> String {
    let parts: Vec<String> = of.iter().map(|(k, n)| format!("{k} {n}")).collect();
    match parts.is_empty() {
        true => "none".to_owned(),
        false => parts.join(", "),
    }
}

/// What a relay with history left waits for at the end of a step of the plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Wait {
    /// A session or a probe of it runs; the tick knows whether its request waits for the host or for its cold rows.
    Asked,
    /// The refusal pause of its host.
    Host,
    /// It or its host has no new connection left.
    Connection,
    /// The wait after a session that failed.
    Relay,
    /// The memory of the sessions has no room.
    Memory,
    /// Nothing of its own: no place of the history pool is free.
    Place,
    /// History has no credit: a disk guard, the quota of the day, or the governor.
    Credit,
    /// A fault of this installation (docs/spec/collect.md#own-fault).
    Fault(OwnFault),
}

/// How far the history of each relay is at a step of the plan.
#[derive(Clone, Debug, Default)]
pub(super) struct Progress {
    /// The relays of the history classes.
    pub(super) relays: BTreeSet<RelayId>,
    /// Those of them with a second left to ask (`plan::left`).
    pub(super) left: BTreeMap<RelayId, Wait>,
    /// How many of those of `left` had a session of history.
    pub(super) begun: usize,
    /// The hosts that hold one of those: by their refusal pause, or with no new connection left for it.
    pub(super) holding: BTreeSet<String>,
    pub(super) months: Months,
    pub(super) received: Option<Received>,
    pub(super) reached: Option<String>,
    pub(super) ends: Option<Ends>,
    pub(super) present: Option<PresentLeft>,
}

impl Progress {
    /// The relays with work left by what they wait for, with what the tick `seen`.
    fn waits(&self, seen: &Seen) -> HistoryWaits {
        let mut waits = HistoryWaits::default();
        for (relay, wait) in &self.left {
            let cold = *wait == Wait::Asked && seen.cold_full.contains(relay);
            let dial = !cold && seen.dial_waits.contains(relay);
            let of_host = !cold && !dial && seen.host_waits.contains_key(relay);
            let host = *wait == Wait::Host || of_host;
            let n = match wait {
                _ if cold => &mut waits.memory,
                _ if host => &mut waits.host_pace,
                _ if dial => &mut waits.hourly_connections,
                Wait::Asked | Wait::Host => &mut waits.asked,
                Wait::Connection => &mut waits.hourly_connections,
                Wait::Relay => &mut waits.relay_wait,
                Wait::Memory => &mut waits.memory,
                Wait::Place => &mut waits.sockets,
                Wait::Credit => &mut waits.credit,
                Wait::Fault(_) => &mut waits.own_fault,
            };
            *n += 1;
            let fault = |f| u32::from(!host && !dial && *wait == Wait::Fault(f));
            waits.own_fault_clock += fault(OwnFault::Clock);
            waits.own_fault_path += fault(OwnFault::Path);
            if host && *wait != Wait::Host && seen.at_key.contains(relay) {
                waits.host_pace_at_key += 1;
            }
        }
        waits
    }
}

/// What the parts of one run of the role tell of their own state: the stage, the runner and the acknowledgements of the
/// chain. A run after a pause starts with none of it (`Tally::next_run`); the rest of the tally is by time or since the
/// start of the process.
#[derive(Default)]
struct Run {
    /// Live copies that no acknowledged W covers yet, by receive time.
    live_waiting: BTreeMap<i64, u64>,
    queue: Queue,
    history: Progress,
    wanted_since_ms: Option<i64>,
    /// The bodies of this run: those that the stage found new, and those that the chain found so.
    bodies: u64,
    /// The last acknowledged epoch of each lane.
    acked: Lanes<Option<u64>>,
    /// Its `Ack::unsure`, a total of the chain of its lane of this run.
    unsure: Lanes<UnsureBodies>,
    /// The verify pool at the tick before: each run has a pool of its own.
    verify: Option<Worked>,
    /// The time and the count of the first tick of the first dials that go on now.
    first_dials: Option<(i64, u32)>,
}

impl Run {
    /// The age at `at_ms` of the oldest live copy that no acknowledged W covers yet, in seconds; 0 with none
    /// (docs/spec/flow.md#metrics, the lag of the stage `record`).
    fn oldest_wait_s(&self, at_ms: i64) -> f64 {
        let oldest = self.live_waiting.first_key_value();
        oldest.map_or(0.0, |(recv_ms, _)| float(lag(*recv_ms, at_ms)) / 1000.0)
    }

    /// The seconds until each of the `waiting` relays has had its first dial: at the rate since the first tick that saw
    /// them wait, as a relay can take two turns of the pace and history takes some too; before one of them went, and since
    /// the pace got slower than that rate, at one relay each `gap`.
    fn first_dial_s(&mut self, at_ms: i64, waiting: u32, gap: Duration) -> Option<u32> {
        if waiting == 0 {
            self.first_dials = None;
            return None;
        }
        // More than at the first tick: collect started more relays since.
        let begun = self.first_dials.filter(|(_, most)| waiting <= *most);
        let (from_ms, most) = *self.first_dials.insert(begun.unwrap_or((at_ms, waiting)));
        let measured_ms = match (at_ms - from_ms, most - waiting) {
            (ms, gone) if ms > 0 && gone > 0 => float(lag(from_ms, at_ms)) / f64::from(gone),
            _ => 0.0,
        };
        let each_ms = measured_ms.max(gap.as_secs_f64() * 1000.0);
        let left = Duration::try_from_secs_f64(f64::from(waiting) * each_ms / 1000.0);
        Some(left.map_or(u32::MAX, |left| {
            u32::try_from(left.as_secs()).unwrap_or(u32::MAX).max(1)
        }))
    }
}

#[derive(Clone, Copy, Debug)]
struct Sample {
    at_ms: i64,
    live: u64,
    other: u64,
    pause_s: f64,
}

/// The counters of the sockets at one instant, read or interpolated.
#[derive(Clone, Copy, Debug, Default)]
struct Counters {
    live: f64,
    other: f64,
    pause_s: f64,
}

impl Sample {
    fn counters(self) -> Counters {
        Counters {
            live: float(self.live),
            other: float(self.other),
            pause_s: self.pause_s,
        }
    }
}

/// The counters at `t`, a time before the newest of `samples`, which are in the order of their times: linear between
/// the two readings around `t`. Before the oldest reading they are those of that reading: the 0 of the start, or the
/// first reading after a step back of the clock, so a window never holds what came before its oldest reading. The
/// ticks are not exactly 10 s apart by the clock of `at_ms` (a late wake, a slewed clock), so the edge of a window
/// seldom falls on a reading: the window holds its exact length only by the counter at its edge
/// (docs/spec/flow.md#status: "the 60 s before its tick").
fn counters_at(samples: &VecDeque<Sample>, t: i64) -> Counters {
    let before = samples.iter().rev().find(|s| s.at_ms <= t);
    let after = samples.iter().find(|s| s.at_ms > t);
    match (before, after) {
        (Some(b), Some(a)) => {
            let share = float(u64::try_from(t - b.at_ms).unwrap_or(0))
                / float(u64::try_from(a.at_ms - b.at_ms).unwrap_or(1).max(1));
            let (b, a) = (b.counters(), a.counters());
            Counters {
                live: b.live + (a.live - b.live) * share,
                other: b.other + (a.other - b.other) * share,
                pause_s: b.pause_s + (a.pause_s - b.pause_s) * share,
            }
        }
        (Some(s), None) | (None, Some(s)) => s.counters(),
        (None, None) => Counters::default(),
    }
}

/// Counts by second, of the last minute. Each count is in the second of its own time, in any order of arrival: a
/// time behind the last (another thread's clock read, a clock that stepped back) moves no other count.
#[derive(Default)]
struct Counts(BTreeMap<i64, u64>);

impl Counts {
    fn add(&mut self, at_ms: i64, n: u64) {
        let s = at_ms.div_euclid(1000);
        *self.0.entry(s).or_default() += n;
        while self
            .0
            .first_key_value()
            .is_some_and(|(f, _)| *f <= s - MINUTE_MS / 1000)
        {
            self.0.pop_first();
        }
    }

    /// The count of the minute that ends at `now_ms`.
    fn minute(&self, now_ms: i64) -> u64 {
        self.0.range(minute_to(now_ms)).map(|(_, n)| n).sum()
    }
}

/// The 60 seconds that end with the second of `now_ms`.
fn minute_to(now_ms: i64) -> std::ops::RangeInclusive<i64> {
    let now = now_ms.div_euclid(1000);
    now - MINUTE_MS / 1000 + 1..=now
}

/// Lags in ms by second, of the last minute: each second holds how many samples had each lag.
#[derive(Default)]
struct Lags(BTreeMap<i64, BTreeMap<u64, u64>>);

impl Lags {
    fn add(&mut self, at_ms: i64, lag_ms: u64, n: u64) {
        let s = at_ms.div_euclid(1000);
        *self.0.entry(s).or_default().entry(lag_ms).or_default() += n;
        while self
            .0
            .first_key_value()
            .is_some_and(|(f, _)| *f <= s - MINUTE_MS / 1000)
        {
            self.0.pop_first();
        }
    }

    /// The nearest-rank p95 of the samples of the minute that ends at `now_ms`, in seconds; 0 with none.
    fn p95(&self, now_ms: i64) -> f64 {
        let mut all: BTreeMap<u64, u64> = BTreeMap::new();
        for (_, m) in self.0.range(minute_to(now_ms)) {
            for (lag, n) in m {
                *all.entry(*lag).or_default() += n;
            }
        }
        let total: u64 = all.values().sum();
        let rank = (total * 95).div_ceil(100).max(1);
        let mut seen = 0;
        for (lag, n) in all {
            seen += n;
            if seen >= rank {
                return float(lag) / 1000.0;
            }
        }
        0.0
    }
}

impl Tally {
    /// The tally of a collect that started at `since_ms`, with `since` as the file writes it and the collect share of
    /// the memory, the limit when the cgroup has none; `gap`: the time between two opens of the role; `loaded` is the
    /// hash of what it runs (`config::Start`).
    pub(super) fn new(
        since_ms: i64,
        since: &str,
        (share, gap): (u64, Duration),
        loaded: String,
    ) -> Tally {
        Tally(Arc::new(Mutex::new(Inner {
            since_ms,
            loaded,
            clock_off_s: None,
            since: since.to_owned(),
            share,
            gap,
            copies_total: 0,
            by_map: 0,
            by_read: 0,
            copies: Counts::default(),
            new: Counts::default(),
            admit: Lags::default(),
            live: Lags::default(),
            derived: Lags::default(),
            fetched: Counts::default(),
            run: Run::default(),
            refused: HashMap::new(),
            samples: VecDeque::from([Sample {
                at_ms: since_ms,
                live: 0,
                other: 0,
                pause_s: 0.0,
            }]),
            sessions: Sessions::default(),
            said_ms: since_ms,
        })))
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The tally for the run of the role that starts now, the first or one after a pause: this tally, without what the
    /// parts of the run before told of their own state: the totals of the new chain begin at 0, and the runner tells
    /// nothing at its stop, so its windows would stay open in the summary.
    pub(super) fn next_run(&self) -> Tally {
        self.inner().run = Run::default();
        self.clone()
    }

    pub(super) fn opened(&self) {
        self.inner().sessions.started += 1;
    }

    /// A session ended as its row has it; `cause`: `SessionEnd::cause`.
    pub(super) fn ended(&self, status: Status, cause: Option<String>) {
        let sessions = &mut self.inner().sessions;
        *sessions.ended.entry(status.as_str()).or_default() += 1;
        if let Some(cause) = cause {
            *sessions.live_interrupted.entry(cause).or_default() += 1;
        }
    }

    /// The sessions since the last line, when that is a minute old at the tick at `now_ms`, or when collect stops
    /// (`last`); `None` too when no session started or ended. A tick is seldom exactly a minute after another one: half
    /// of a tick early is on time.
    pub(super) fn sessions(&self, now_ms: i64, last: bool) -> Option<Sessions> {
        let mut inner = self.inner();
        if !last && inner.said_ms.abs_diff(now_ms) < MINUTE_MS.unsigned_abs() - 5_000 {
            return None;
        }
        inner.said_ms = now_ms;
        let sessions = std::mem::take(&mut inner.sessions);
        if let Some(live) = sessions.live_interrupted.get("machine_slept") {
            tracing::warn!(
                sessions = live,
                "this machine slept, or its clock was set forward: live covers nothing of that time and asks it again"
            );
        }
        (sessions != Sessions::default()).then_some(sessions)
    }

    /// A live copy received at `recv_ms`, told as the stage takes it: it waits for the first acknowledged W at or after
    /// its receive time, also while the stage holds it for a known read. The stage sends no such W before the copy, so
    /// no acknowledgement comes first.
    pub(super) fn live(&self, recv_ms: i64) {
        *self.inner().run.live_waiting.entry(recv_ms).or_default() += 1;
    }

    /// The lag of the stage `record` at `at_ms` (`Run::oldest_wait_s`).
    pub(super) fn live_lag_s(&self, at_ms: i64) -> f64 {
        self.inner().run.oldest_wait_s(at_ms)
    }

    /// A copy received at `recv_ms` that the stage sends to the chain at `now_ms`, decided by `how`.
    pub(super) fn copy(&self, now_ms: i64, recv_ms: i64, how: Decided) {
        let mut t = self.inner();
        t.copies_total += 1;
        t.copies.add(now_ms, 1);
        match how {
            Decided::Map => t.by_map += 1,
            Decided::Read => t.by_read += 1,
            Decided::New => {
                t.run.bodies += 1;
                t.new.add(now_ms, 1);
            }
            Decided::Unsure => {}
        }
        t.admit.add(now_ms, lag(recv_ms, now_ms), 1);
    }

    /// The copies that wait in the stage now.
    pub(super) fn queue(&self, q: Queue) {
        self.inner().run.queue = q;
    }

    /// An epoch of `lane` acknowledged at `at_ms`: each live copy that the W of the live lane covers is acknowledged
    /// now (docs/spec/flow.md#metrics, the stage `record`). Returns how many of the copies whose keys the chain of the
    /// lane read since its last one were known, and how many new. An epoch told twice counts once.
    pub(super) fn ack(&self, at_ms: i64, lane: Lane, ack: &Ack) -> (u64, u64) {
        let mut t = self.inner();
        if t.run.acked.of_mut(lane).replace(ack.epoch) == Some(ack.epoch) {
            return (0, 0);
        }
        let before = std::mem::replace(t.run.unsure.of_mut(lane), ack.unsure);
        let (known, new) = ack.unsure.since(&before);
        t.by_read += known;
        t.run.bodies += new;
        t.new.add(at_ms, new);
        if lane == Lane::Bulk {
            return (known, new);
        }
        let later = t.run.live_waiting.split_off(&ack.w_ms.saturating_add(1));
        let covered = std::mem::replace(&mut t.run.live_waiting, later);
        for (recv_ms, n) in covered {
            t.live.add(at_ms, lag(recv_ms, at_ms), n);
        }
        t.derived.add(at_ms, u64::from(ack.locators_ms), 1);
        (known, new)
    }

    /// At the end of a step of the plan.
    pub(super) fn history(&self, progress: Progress) {
        self.inner().run.history = progress;
    }

    /// Since when the pace of history counts at `now_ms`: the last 24 h, or the start of collect; `None` in its first
    /// hour.
    pub(super) fn paced_since_ms(&self, now_ms: i64) -> Option<i64> {
        let since_ms = self.inner().since_ms.max(now_ms - DAY_MS);
        (now_ms - since_ms >= HOUR_MS).then_some(since_ms)
    }

    /// `n` bodies came at `at_ms` for the NIP-77 sessions that asked them.
    pub(super) fn fetched(&self, at_ms: i64, n: u64) {
        if n > 0 {
            self.inner().fetched.add(at_ms, n);
        }
    }

    /// Since when the ids of the oldest open piece wait for a body; `None` with none.
    pub(super) fn waiting_since(&self, since_ms: Option<i64>) {
        self.inner().run.wanted_since_ms = since_ms;
    }

    /// The hosts of `hosts` refused collect at `at_ms`.
    pub(super) fn refused(&self, at_ms: i64, hosts: impl IntoIterator<Item = String>) {
        let mut t = self.inner();
        for h in hosts {
            t.refused.insert(h, at_ms);
        }
        t.refused.retain(|_, at| at_ms - *at < DAY_MS);
    }

    /// The clock of the host is off by `off_s`, which keeps collect from signing; `None`: nothing does.
    pub(super) fn clock(&self, off_s: Option<i64>) {
        self.inner().clock_off_s = off_s;
    }

    /// The summary of the tick at `at_ms`, from the tally and the `reading` of the same instant. The counters of the
    /// reading are kept, so the next ticks take their differences.
    pub(super) fn collect(&self, at_ms: i64, reading: &Reading) -> Collect {
        let mut t = self.inner();
        let t = &mut *t;
        // The clock stepped back past the tick before: what the windows hold has no place in the new time, and a
        // reading with a later time and a lower counter would raise every difference for as long as the step. Each
        // window starts again at this tick: it reads low until it is full, never high, so step 1 of the bottleneck
        // rule does not answer for a clock step.
        if t.samples.back().is_some_and(|s| s.at_ms > at_ms) {
            t.samples.clear();
            for counts in [&mut t.copies, &mut t.new, &mut t.fetched] {
                counts.0.clear();
            }
            for lags in [&mut t.admit, &mut t.live, &mut t.derived] {
                lags.0.clear();
            }
        }
        let sample = Sample {
            at_ms,
            live: reading.received_live,
            other: reading.received_other,
            pause_s: reading.read_pause_s,
        };
        t.samples.push_back(sample);
        // The newest reading at or before an hour ago stays: the edge of the longest window lies after it.
        while t.samples.get(1).is_some_and(|s| s.at_ms <= at_ms - HOUR_MS) {
            t.samples.pop_front();
        }
        // The windows of the counters: the last minute, 10 min and hour, or the time since the start when shorter.
        // A clock behind the start (a step back) tells no time since the start: the whole window, so a rate reads low.
        let up_ms = at_ms - t.since_ms;
        let window_s = |ms: i64| {
            let ms = if up_ms < 0 { ms } else { ms.min(up_ms).max(1) };
            float(u64::try_from(ms).unwrap_or(1)) / 1000.0
        };
        let now = sample.counters();
        let minute = counters_at(&t.samples, at_ms - MINUTE_MS);
        let ten = counters_at(&t.samples, at_ms - PAUSES_MS);
        let live_60s = (now.live - minute.live).max(0.0);
        let history_60s = (now.other - minute.other).max(0.0);
        let hour = counters_at(&t.samples, at_ms - HOUR_MS);
        let copies = t.copies.minute(at_ms);
        let new = t.new.minute(at_ms);
        // Copies and bodies of the minute, over its part since the start.
        let per_s = window_s(MINUTE_MS);
        let s = reading.seen.states;
        let gap = t.gap.max(reading.gap);
        let first_dial_s = t.run.first_dial_s(at_ms, s.first_dial, gap);
        // A host that the runner found holding, or that holds a request at this instant, of a relay with work left.
        let mut holding: BTreeSet<&str> =
            t.run.history.holding.iter().map(String::as_str).collect();
        let waiting = &reading.seen.host_waits;
        holding.extend(
            (waiting.iter())
                .filter(|(relay, _)| t.run.history.left.contains_key(relay))
                .map(|(_, host)| host.as_str()),
        );
        let before = std::mem::replace(&mut t.run.verify, reading.verify);
        let verify_busy_share = reading
            .verify
            .zip(before)
            .and_then(|(now, before)| now.share_since(before));
        let age = |ms: Option<i64>| ms.map_or(0, |m| lag(m, at_ms));
        // The table knows a pause at once; the tally gets its host once the pause is in the rows, and not after a
        // restart.
        let refused = t.refused.iter().filter(|(_, at)| at_ms - **at < DAY_MS);
        let refusing: HashSet<&String> = (refused.map(|(host, _)| host))
            .chain(&reading.seen.paused)
            .collect();
        Collect {
            at_ms,
            since_ms: t.since_ms,
            stopped: false,
            started_ms: None,
            config_loaded: t.loaded.clone(),
            no_other: reading.seen.no_other,
            auth_clock_off_s: t.clock_off_s,
            opens: Opens {
                live: reading.seen.on_path,
                ..reading.opens
            },
            relays: CollectRelays {
                live: s.connected,
                beyond_live_budget: s.revisit,
                beyond_traffic: s.traffic,
                no_live: s.no_live,
                connecting: s.probe,
                first_dial: s.first_dial,
                first_dial_s,
                spent: s.spent,
                backoff: s.backoff,
                paused: s.paused,
                refusing: s.refusing,
                history: count(t.run.history.relays.len()),
                history_done: count(t.run.history.relays.len() - t.run.history.left.len()),
                history_begun: count(t.run.history.begun),
            },
            ingest: Ingest {
                events_per_s: float(new) / per_s,
                received_per_s: float(copies) / per_s,
                // Of the copies of known ids, none needed a read while none came.
                dedupe_hit_share: if t.by_map + t.by_read == 0 {
                    1.0
                } else {
                    ratio(t.by_map, t.by_map + t.by_read)
                },
                repeated_bodies_share: ratio(
                    t.run.unsure.both().iter().map(|u| u.repeated).sum(),
                    t.run.bodies,
                ),
            },
            lag: Lag {
                admit_s: t.admit.p95(at_ms),
                derived_s: t.derived.p95(at_ms),
                // The p95 is of the copies acknowledged in the last minute: 0 while W stands for longer.
                live_p95_s: t.live.p95(at_ms).max(t.run.oldest_wait_s(at_ms)),
            },
            memory: Memory {
                used_bytes: reading.memory.0,
                limit_bytes: reading.memory.1,
            },
            history: History {
                memory_hold: reading.memory_hold,
                since: t.since.clone(),
                months: t.run.history.months.all,
                months_done: t.run.history.months.done,
                received: t.run.history.received,
                bytes_per_s_1h: (now.other - hour.other).max(0.0) / window_s(HOUR_MS),
                reached: t.run.history.reached.clone(),
                waits: t.run.history.waits(&reading.seen),
                ends: t.run.history.ends.clone(),
                present: t.run.history.present.clone(),
            },
            sizes: reading.sizes,
            stages: Stages {
                sockets: Sockets {
                    live: s.connected,
                    live_bytes_per_s: live_60s / window_s(MINUTE_MS),
                    read_pause_s: (now.pause_s - ten.pause_s).max(0.0),
                    out_of_live: s.revisit + s.traffic,
                    history: count(reading.history),
                    history_requests: reading.seen.requests,
                    history_bytes_per_s: history_60s / window_s(MINUTE_MS),
                    history_bytes_60s: whole(history_60s),
                },
                hosts: Hosts {
                    paused: count(reading.seen.paused.len()),
                    refusing_24h: count(refusing.len()),
                    hosts: count(reading.seen.hosts.len()),
                    holding: count(holding.len()),
                },
                permits: Permits {
                    live_bytes: reading.live_bytes,
                    history_bytes: reading.history_bytes,
                },
                admission: Admission {
                    queue_bytes: t.run.queue.bytes,
                    oldest_ms: age(t.run.queue.first_ms),
                    received_per_s: float(copies) / per_s,
                    new_share: ratio(new, copies),
                    verify_busy_share,
                },
                dedupe: Dedupe {
                    waiting: u32::try_from(t.run.queue.waiting).unwrap_or(u32::MAX),
                    oldest_ms: age(t.run.queue.fallback_first_ms),
                    entries: reading.map_entries,
                },
                writer: Writer {
                    oldest_ms: age(reading.pinned_ms),
                    cold_bytes: reading.cold_bytes,
                    cold_holds: reading.cold_holds,
                },
                wanted: Wanted {
                    oldest_ms: age(t.run.wanted_since_ms),
                    fetch_per_s: float(t.fetched.minute(at_ms)) / per_s,
                },
                derived: Derived {
                    tables: if reading.chain_ms.is_some() {
                        bigbrotr_store::ops::LOCATORS
                            .iter()
                            .map(|l| l.as_str().to_owned())
                            .collect()
                    } else {
                        Vec::new()
                    },
                    oldest_ms: age(reading.chain_ms),
                },
            },
        }
    }

    /// The copies sent to the chain since the start.
    #[cfg(test)]
    pub(super) fn copies(&self) -> u64 {
        self.inner().copies_total
    }

    /// The memory limit when the cgroup has none: the collect share.
    pub(super) fn share(&self) -> u64 {
        self.inner().share
    }
}

/// The tally of a collect with history of all time that starts now, for a test that reads no memory limit.
#[cfg(test)]
impl Default for Tally {
    fn default() -> Tally {
        Tally::new(
            bigbrotr_core::clock::now_ms(),
            "all",
            (0, Duration::ZERO),
            String::new(),
        )
    }
}

/// From `from_ms` to `to_ms`, 0 when `to_ms` is earlier.
fn lag(from_ms: i64, to_ms: i64) -> u64 {
    u64::try_from(to_ms - from_ms).unwrap_or(0)
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// The memory of collect (docs/spec/flow.md#status): `memory.current` and `memory.max` of the cgroup of the process
/// (cgroup v2); with no limit (`max`) the collect `share`. Where the cgroup has no reading (a host with cgroup v1), the
/// resident memory of the process.
pub(super) fn memory(share: u64) -> (u64, u64) {
    let read = |name: &str| crate::machine::cgroup(std::path::Path::new("/"), name);
    let used = read("memory.current").or_else(|| {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| resident(&s))
    });
    (used.unwrap_or(0), read("memory.max").unwrap_or(share))
}

/// `VmRSS` of `/proc/self/status`, in bytes.
fn resident(status: &str) -> Option<u64> {
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::status::stages::HostEnd;

    fn tally() -> Tally {
        Tally::new(
            1_700_000_000_000,
            "all",
            (1 << 30, Duration::ZERO),
            String::new(),
        )
    }

    /// An epoch with this W and a number of its own, a slowest locator step of 40 ms and no `Unsure` body.
    fn acked(w_ms: i64) -> Ack {
        Ack {
            epoch: w_ms.unsigned_abs(),
            w_ms,
            rows: 0,
            chain_ms: 300,
            copies: 0,
            unsure: UnsureBodies::default(),
            locators_ms: 40,
        }
    }

    /// The nearest-rank p95 of `lags`, by hand: the value at rank ceil(0.95 n) of the sorted list.
    fn p95_by_hand(lags: &[i64]) -> f64 {
        let mut sorted = lags.to_vec();
        sorted.sort_unstable();
        let rank = (sorted.len() * 95).div_ceil(100);
        float(u64::try_from(sorted[rank - 1]).unwrap()) / 1000.0
    }

    // stages::lag_p95. Property: a tally fed 100 live copies with known receive times, and the acknowledgements whose
    // W covers them, gives the nearest-rank p95 of receipt to acknowledgement: each copy counts at the first
    // acknowledgement whose W is at or after its receipt, and a copy of another method counts in no live lag. Source of
    // truth: the receive times and the four acknowledgements written here, each lag taken by that rule, sorted, rank
    // ceil(0.95 × 100) = 95. Race: a copy received after the W of an acknowledgement waits for the next one.
    #[test]
    fn lag_p95() {
        let t = tally();
        let base = 1_700_000_100_000;
        let recv: Vec<i64> = (0..100).map(|i| base + i * 10 + (i * 7) % 13).collect();
        // (time, W) of each acknowledgement, in order.
        let acks = [
            (base + 1_200, base + 230),
            (base + 1_900, base + 480),
            (base + 2_700, base + 761),
            (base + 4_100, base + 5_000),
        ];
        for r in &recv {
            t.live(*r);
            t.copy(r + 5, *r, Decided::Map);
            t.copy(r + 5, r - 50_000, Decided::New);
        }
        for (at, w) in acks {
            t.ack(at, Lane::Live, &acked(w));
        }
        let lags: Vec<i64> = recv
            .iter()
            .map(|r| {
                let (at, _) = acks.iter().find(|(_, w)| w >= r).unwrap();
                at - r
            })
            .collect();
        let at = base + 4_100;
        let c = t.collect(at, &Reading::default());
        assert_eq!(c.lag.live_p95_s, p95_by_hand(&lags));
        assert_eq!(c.lag.derived_s, 0.04);
        // A minute later no sample is left.
        let c = t.collect(at + 61_000, &Reading::default());
        assert_eq!((c.lag.live_p95_s, c.lag.admit_s), (0.0, 0.0));
    }

    // Property: the busy share of the verify pool is the time that its threads worked since the tick before over that
    // time of every thread, at most 1; the first tick of a run has none, null and never 0, also after a pause, whose
    // new pool counts from 0. The time between two ticks is real time: a wall clock that steps back changes nothing.
    // Source of truth: docs/spec/flow.md#status (the bottleneck rule, step 2, `admission`),
    // docs/spec/api.md#conventions ("a value that was not measured is `null`, never `0`"); the times written here, by
    // hand.
    #[test]
    fn verify_busy_between_two_ticks() {
        let t = tally();
        let start = Instant::now();
        let at = |t: &Tally, at_ms: i64, s: u64, worked: u64| {
            let reading = Reading {
                verify: Some(Worked {
                    at: start + Duration::from_secs(s),
                    worked: Duration::from_secs(worked),
                    threads: 4,
                }),
                ..Reading::default()
            };
            let c = t.collect(at_ms, &reading);
            c.stages.admission.verify_busy_share
        };
        let ms = 1_700_000_100_000;
        assert_eq!(at(&t, ms, 0, 8), None);
        assert_eq!(at(&t, ms + 10_000, 10, 38), Some(0.75));
        assert_eq!(at(&t, ms - 90_000, 20, 38), Some(0.0));
        // A check of 5 s that ended in this span and began before it.
        assert_eq!(at(&t, ms + 30_000, 30, 83), Some(1.0));
        assert_eq!(at(&t, ms + 30_000, 30, 83), None, "no time between");
        let next = t.next_run();
        assert_eq!(at(&next, ms + 40_000, 40, 1), None);
        assert_eq!(at(&next, ms + 50_000, 50, 21), Some(0.5));
        let c = tally().collect(ms, &Reading::default());
        let row = serde_json::to_value(&c).unwrap();
        assert_eq!(
            row["stages"]["admission"].get("verify_busy_share"),
            Some(&serde_json::Value::Null)
        );
    }

    // Property: `stages.hosts.holding` counts each host once that holds history work that is due: by its pause, as the
    // runner finds it, or by a request of a relay with work left that waits for the host at the tick; the wait of a
    // relay with no work left (its revisit) is none. The months of those relays go into the summary as they are. Source
    // of truth: docs/spec/flow.md#status (the bottleneck rule, step 3; `history.months`).
    #[test]
    fn hosts_that_hold_work() {
        let t = tally();
        let host = |h: &str| h.to_owned();
        t.history(Progress {
            relays: (1..=4).map(RelayId).collect(),
            left: BTreeMap::from([
                (RelayId(1), Wait::Host),
                (RelayId(2), Wait::Asked),
                (RelayId(3), Wait::Asked),
            ]),
            holding: BTreeSet::from([host("paused.example")]),
            months: Months { all: 340, done: 91 },
            ..Progress::default()
        });
        let mut reading = Reading::default();
        let c = t.collect(1, &reading);
        assert_eq!(c.stages.hosts.holding, 1);
        assert_eq!((c.history.months, c.history.months_done), (340, 91));
        reading.seen.host_waits = BTreeMap::from([
            (RelayId(1), host("paused.example")),
            (RelayId(2), host("full.example")),
            (RelayId(3), host("full.example")),
            (RelayId(4), host("done.example")),
        ]);
        assert_eq!(t.collect(2, &reading).stages.hosts.holding, 2);
    }

    // Property: each relay with history left counts once, by what the step of the plan found; a request that waits for the
    // host at the tick counts for the pace of the host, also of a relay that is asked, but one whose dial waits counts for
    // the connections, one that is asked and has its most cold rows for the memory, and `host_pace_at_key` is those of
    // them whose host has all of the pace of the key: a pause is the word of the host. A relay with nothing left counts
    // nowhere. Source of truth: docs/spec/flow.md#history-limit, the relays written here.
    #[test]
    fn relays_by_what_they_wait_for() {
        let t = tally();
        let waits = [
            Wait::Asked,
            Wait::Asked,
            Wait::Asked,
            Wait::Host,
            Wait::Connection,
            Wait::Relay,
            Wait::Memory,
            Wait::Place,
            Wait::Place,
            Wait::Fault(OwnFault::Clock),
            Wait::Asked,
            Wait::Credit,
            Wait::Fault(OwnFault::Proxy),
            Wait::Fault(OwnFault::Path),
            Wait::Asked,
            Wait::Relay,
        ];
        t.history(Progress {
            relays: (1..=17).map(RelayId).collect(),
            left: (1..).map(RelayId).zip(waits).collect(),
            ..Progress::default()
        });
        let mut reading = Reading::default();
        let host = |relay| (RelayId(relay), "full.example".to_owned());
        reading.seen.host_waits = BTreeMap::from([2, 3, 5, 11, 15, 17].map(host));
        reading.seen.dial_waits = BTreeSet::from([5, 11].map(RelayId));
        reading.seen.at_key = BTreeSet::from([1, 3, 4, 11, 15].map(RelayId));
        reading.seen.cold_full = BTreeSet::from([15, 16].map(RelayId));
        let c = t.collect(1, &reading);
        assert_eq!(
            c.history.waits,
            HistoryWaits {
                asked: 1,
                host_pace: 3,
                host_pace_at_key: 1,
                hourly_connections: 2,
                relay_wait: 2,
                memory: 2,
                sockets: 2,
                credit: 1,
                own_fault: 3,
                own_fault_clock: 1,
                own_fault_path: 1,
            }
        );
        assert_eq!((c.relays.history, c.relays.history_done), (17, 1));
    }

    // stages::history_rate_last_hour. Property: the rate of history is the bytes of the last 60 min over those 60 min,
    // whatever came before; in the first hour it is that of the time since the start. Live bytes are not in it. Source of
    // truth: the bytes of each tick, written here.
    #[test]
    fn history_rate_last_hour() {
        let t = tally();
        let start = t.inner().since_ms;
        let mut other = 0;
        for tick in 1..=420_i64 {
            // 70 min: 9 MB a tick in the first ten, then 2 MB a tick.
            other += if tick <= 60 { 9_000_000 } else { 2_000_000 };
            let reading = Reading {
                received_live: u64::try_from(tick).unwrap() * 50_000_000,
                received_other: other,
                ..Reading::default()
            };
            let c = t.collect(start + tick * 10_000, &reading);
            let rate = c.history.bytes_per_s_1h;
            let want = match tick {
                30 => 900_000.0,
                // 50 min: 10 min of 9 MB and 40 min of 2 MB.
                300 => (60.0 * 9e6 + 240.0 * 2e6) / 3_000.0,
                420 => 200_000.0,
                _ => continue,
            };
            assert!((rate - want).abs() < 1e-6, "{tick}: {rate}");
        }
    }

    // Property: the pace of history counts from the start of collect, once that is an hour ago, and never from longer
    // than 24 h ago. Source of truth: docs/spec/flow.md#history-days.
    #[test]
    fn a_pace_after_an_hour() {
        let t = tally();
        let start = t.inner().since_ms;
        assert_eq!(t.paced_since_ms(start + HOUR_MS - 1), None);
        assert_eq!(t.paced_since_ms(start + HOUR_MS), Some(start));
        assert_eq!(t.paced_since_ms(start + DAY_MS), Some(start));
        assert_eq!(t.paced_since_ms(start + DAY_MS + 5), Some(start + 5));
        assert_eq!(t.paced_since_ms(start - 5), None);
    }

    // Property: a host that refused counts for 24 h, once, and from the tick that sees its pause: the count is never under
    // that of the paused hosts, also while the pause goes into the rows, which tells the tally of the host, and after a
    // restart. Source of truth: `Hosts::refusing_24h`; the hosts by hand.
    #[test]
    fn a_paused_host_refused() {
        let t = tally();
        let host = |h: &str| h.to_owned();
        let mut reading = Reading::default();
        reading.seen.paused = BTreeSet::from([host("a.example")]);
        let hosts = |at_ms, reading: &Reading| {
            let c = t.collect(at_ms, reading);
            (c.stages.hosts.paused, c.stages.hosts.refusing_24h)
        };
        assert_eq!(hosts(10_000, &reading), (1, 1));
        t.refused(11_000, [host("a.example"), host("b.example")]);
        assert_eq!(hosts(20_000, &reading), (1, 2));
        reading.seen.paused.clear();
        assert_eq!(hosts(11_000 + DAY_MS - 1, &reading), (0, 2));
        assert_eq!(hosts(11_000 + DAY_MS, &reading), (0, 0));
    }

    // Property: the time that the first connections take is one gap for each relay before one of them went, then the rate
    // since the first tick that saw them wait; more relays than at that tick begin it again; with none there is no time, and it
    // is never under a second or over what the field holds. Source of truth: the rule of `first_dial_s`, by hand.
    #[test]
    fn first_connections_take_the_time_of_the_pace() {
        let gap = Duration::from_millis(67);
        let mut run = Run::default();
        let steps = [
            (0, 0, None),
            // 1,650 relays, one each 67 ms.
            (10_000, 1_650, Some(110)),
            // 100 went in 10 s, not 149, as a relay can take two turns.
            (20_000, 1_550, Some(155)),
            // A clock that stepped back tells no rate.
            (9_000, 1_500, Some(100)),
            (110_000, 650, Some(65)),
            (119_000, 1, Some(1)),
            // More than at the first tick: they begin again.
            (120_000, 1_651, Some(110)),
            (130_000, 0, None),
            (140_000, u32::MAX, Some(287_762_808)),
        ];
        for (at_ms, waiting, want) in steps {
            assert_eq!(
                run.first_dial_s(at_ms, waiting, gap),
                want,
                "{at_ms} {waiting}"
            );
        }
        // The network broke after 40 s at one each 67 ms, and carries one each 1,334 ms now.
        let mut run = Run::default();
        assert_eq!(run.first_dial_s(0, 1_812, gap), Some(121));
        let slower = Duration::from_millis(1_334);
        assert_eq!(run.first_dial_s(40_000, 1_212, slower), Some(1_616));
        let slow = Duration::from_secs(3_600);
        assert_eq!(
            Run::default().first_dial_s(0, u32::MAX, slow),
            Some(u32::MAX)
        );
    }

    // Property (#2313): the live lag of the summary is the larger of the p95 of the last minute and the age of the oldest
    // live copy that no acknowledged W covers. While each epoch is acknowledged with one and the same W, it grows with
    // the clock, past the minute of the p95; once W covers the copy, it is the p95; a copy that came since is younger
    // than that and changes nothing. Source of truth: the receive times and the acknowledgements written here, by hand.
    #[test]
    fn live_lag_while_w_stands() {
        let t = tally();
        let base = 1_700_000_100_000;
        let live = |now| t.collect(now, &Reading::default()).lag.live_p95_s;
        t.live(base);
        for s in (10..=300_i64).step_by(10) {
            let epoch = Ack {
                epoch: s.unsigned_abs(),
                ..acked(base - 1)
            };
            t.ack(base + s * 1_000, Lane::Live, &epoch);
            assert_eq!(live(base + s * 1_000), float(s.unsigned_abs()));
        }
        t.ack(base + 301_000, Lane::Live, &acked(base));
        assert_eq!(live(base + 302_000), 301.0);
        t.live(base + 303_000);
        assert_eq!(live(base + 310_000), 301.0);
        assert_eq!(live(base + 363_000), 60.0, "the p95 has left the minute");
    }

    // Property: the sessions of a minute go in one line: at the first tick from 55 s after the line before, or at the
    // stop, each start and end once and none twice; a minute with none has no line. Source of truth:
    // docs/spec/code.md#logs, the calls of this test.
    #[test]
    fn sessions_of_a_minute() {
        let base = 1_700_000_100_000;
        let t = Tally::new(base, "all", (0, Duration::ZERO), String::new());
        let line = |at_ms, last| {
            t.sessions(base + at_ms, last).map(|s| {
                let of = (counts(&s.ended), counts(&s.live_interrupted));
                (s.started, of.0, of.1)
            })
        };
        assert_eq!(line(60_000, false), None, "nothing happened");
        for _ in 0..3 {
            t.opened();
        }
        t.ended(Status::Ok, None);
        t.ended(Status::Interrupted, Some("read_error".to_owned()));
        assert_eq!(line(114_999, false), None);
        let ended = "interrupted 1, ok 1".to_owned();
        let first = (3, ended, "read_error 1".to_owned());
        assert_eq!(line(115_000, false), Some(first));
        t.ended(Status::Refused, None);
        assert_eq!(line(125_000, false), None);
        let rest = (0, "refused 1".to_owned(), "none".to_owned());
        assert_eq!(line(126_000, true), Some(rest));
        assert_eq!(line(127_000, true), None);
        // The clock stepped back a day: the next minute is not a day away.
        t.opened();
        let one = (1, "none".to_owned(), "none".to_owned());
        assert_eq!(line(-86_400_000, false), Some(one));
    }

    // Property: a run of the role after a pause starts with none of what the parts of the run before told of their
    // own state, on the one tally of the process: the live copies that no acknowledgement of that run covered count in
    // no lag of the next one; the copies that waited in the stage, the plan counts and the wait of the ids without a body are
    // gone. What is since the start of the process stays: its start and its copies. Source of truth: the
    // receive times and the acknowledgement of the second run written here, each lag by hand (the acknowledgement at
    // 191 s less the receipt), rank 95 of 100; a tally that no run told anything, for the values of no state. Race: the
    // acknowledgement of the tail never comes here. Hostile: the pause of 120 s is 60 times the real lag; with the tail
    // counted, 20 of 120 copies have a lag of 132 s and the p95 is 131.994 s.
    #[test]
    fn next_run_forgets_the_run_before() {
        let t = tally();
        let base = 1_700_000_100_000;
        for i in 0..100 {
            let r = base + 50_000 + i * 10;
            t.live(r);
            t.copy(r + 5, r, Decided::Map);
        }
        t.ack(base + 52_000, Lane::Live, &acked(base + 51_500));
        // The tail of the clean stop, and the state of the stage and of the runner at that stop.
        for i in 0..20 {
            let r = base + 59_000 + i;
            t.live(r);
            t.copy(r + 5, r, Decided::Map);
        }
        t.queue(Queue {
            waiting: 3,
            fallback_first_ms: Some(base + 58_000),
            bytes: 4_096,
            first_ms: Some(base + 58_000),
        });
        t.history(Progress {
            relays: BTreeSet::from([RelayId(1), RelayId(2)]),
            left: BTreeMap::from([(RelayId(2), Wait::Host)]),
            begun: 1,
            holding: BTreeSet::from(["a.example".to_owned()]),
            months: Months { all: 85, done: 3 },
            received: Some(Received {
                events: 7,
                bytes: 900,
            }),
            reached: Some("2024-03-01".to_owned()),
            ends: Some(Ends {
                slowest: Some(HostEnd {
                    host: "a.example".to_owned(),
                    days: 3.0,
                }),
                all_days: 1.0,
            }),
            present: Some(PresentLeft {
                before: "2024-03-01".to_owned(),
                relays: 1,
                alone: false,
            }),
        });
        t.waiting_since(Some(base + 57_000));

        // The pause, then the next run: 100 live copies that one acknowledgement covers.
        let next = t.next_run();
        let recv: Vec<i64> = (0..100).map(|i| base + 189_000 + i * 10).collect();
        for r in &recv {
            next.live(*r);
            next.copy(r + 5, *r, Decided::Map);
        }
        next.ack(base + 191_000, Lane::Live, &acked(base + 190_000));
        let lags: Vec<i64> = recv.iter().map(|r| base + 191_000 - r).collect();
        let at = base + 195_000;
        let c = t.collect(at, &Reading::default());
        assert_eq!(c.lag.live_p95_s, p95_by_hand(&lags));
        assert_eq!(c.lag.live_p95_s, 1.95);
        assert_eq!((c.history.months, c.history.months_done), (0, 0));
        assert_eq!((c.relays.history, c.relays.history_done), (0, 0));
        assert_eq!(c.relays.history_begun, 0);
        assert_eq!(c.stages.hosts.holding, 0);
        assert_eq!(c.history.waits, HistoryWaits::default());
        assert_eq!(
            (c.history.received, c.history.reached, c.history.ends),
            (None, None, None)
        );
        assert_eq!(
            (c.stages.admission.queue_bytes, c.stages.admission.oldest_ms),
            (0, 0)
        );
        assert_eq!((c.stages.dedupe.waiting, c.stages.dedupe.oldest_ms), (0, 0));
        assert_eq!(c.stages.wanted.oldest_ms, 0);
        assert_eq!((c.since_ms, next.copies()), (1_700_000_000_000, 220));
    }

    // Property: the share of copies of known ids that the map answered without a read is since the start; that of the
    // repeated bodies, those that the chain writes over a poorer row, is since the chain started, so a run after a pause
    // starts at 0; the rates are of the last minute. A live copy that the chain checks is a body or a known id once its
    // epoch is acknowledged. Source of truth: the counts by hand (6 by the map, 2 by a read, 2 bodies; of 3 that the
    // chain read, 1 stored, 1 stored poorer and 1 new: 4 bodies and 3 reads that found one).
    #[test]
    fn shares_and_rates() {
        let t = tally();
        let now = 1_700_000_100_000;
        let none = t.collect(now, &Reading::default());
        assert_eq!(
            (
                none.ingest.dedupe_hit_share,
                none.ingest.repeated_bodies_share
            ),
            (1.0, 0.0)
        );
        for (how, n) in [
            (Decided::Map, 6),
            (Decided::Read, 2),
            (Decided::New, 2),
            (Decided::Unsure, 3),
        ] {
            for _ in 0..n {
                t.copy(now, now - 3, how);
            }
        }
        let of_live = Ack {
            unsure: UnsureBodies {
                asked: 3,
                known: 1,
                repeated: 1,
            },
            ..acked(now)
        };
        t.ack(now + 500, Lane::Live, &of_live);
        // Each lane has totals of its own: an epoch of history that read no key is no new start of those of live.
        t.ack(now + 600, Lane::Bulk, &acked(now));
        let next = Ack {
            epoch: of_live.epoch + 1,
            ..of_live
        };
        t.ack(now + 700, Lane::Live, &next);
        let c = t.collect(now + 1_000, &Reading::default());
        let hits = 6.0 / 9.0;
        assert_eq!(c.ingest.dedupe_hit_share, hits);
        assert_eq!(c.ingest.repeated_bodies_share, 0.25);
        assert_eq!(c.stages.admission.new_share, 4.0 / 13.0);
        assert_eq!(c.ingest.received_per_s, 13.0 / 60.0);
        assert_eq!(c.ingest.events_per_s, 4.0 / 60.0);
        let later = t.collect(now + 61_000, &Reading::default());
        assert_eq!(
            (later.ingest.received_per_s, later.ingest.dedupe_hit_share),
            (0.0, hits)
        );
        let resumed = t.next_run().collect(now + 61_000, &Reading::default());
        assert_eq!(
            (
                resumed.ingest.dedupe_hit_share,
                resumed.ingest.repeated_bodies_share
            ),
            (hits, 0.0)
        );
    }

    // Property: the bytes of history in the 60 s before the tick are the counter of the sockets now less its value
    // 60 s before, or less 0 while collect runs for less than 60 s; the read pauses are those of the last 10 min. A
    // window edge between two readings takes the counter linear between them. Source of truth: counter readings by
    // hand; after 610 s of 4 s of pauses, 600 s hold 4 × 600 / 610 s.
    #[test]
    fn socket_counters_by_difference() {
        let t = tally();
        let since = 1_700_000_000_000;
        let reading = |other: u64, pause: f64| Reading {
            received_other: other,
            read_pause_s: pause,
            ..Reading::default()
        };
        let c = t.collect(since + 30_000, &reading(1_000, 2.0));
        assert_eq!(c.stages.sockets.history_bytes_60s, 1_000);
        assert_eq!(c.stages.sockets.history_bytes_per_s, 1_000.0 / 30.0);
        let c = t.collect(since + 60_000, &reading(1_500, 2.0));
        assert_eq!(c.stages.sockets.history_bytes_60s, 1_500);
        let c = t.collect(since + 90_000, &reading(4_000, 5.0));
        assert_eq!(c.stages.sockets.history_bytes_60s, 3_000);
        assert_eq!(c.stages.sockets.read_pause_s, 5.0);
        let c = t.collect(since + 700_000, &reading(4_000, 9.0));
        assert_eq!(c.stages.sockets.history_bytes_60s, 0);
        assert!((c.stages.sockets.read_pause_s - 4.0 * 600.0 / 610.0).abs() < 1e-9);
    }

    // Property: with ticks that are not whole multiples of 10 s apart (a late wake, a slewed wall clock), the 60 s and
    // the 10 min windows still hold exactly 60 s and 600 s: history at 80% of `bandwidth` reads 80%, below the 90% of
    // step 1 of the bottleneck rule. Source of truth: docs/spec/flow.md#status (step 1: "the 60 s before its tick");
    // counters that grow at a constant rate, so each window holds rate × length, by hand: 80 B/s × 60 s = 4,800 B, and
    // 0.01 s of pauses a second × 600 s = 6 s. Hostile: the sixth tick back is 1 ms after the window's start, so no
    // reading is at or before it (the review of #1893: 5,600 B, read as 93%).
    #[test]
    fn windows_exact_under_jittered_ticks() {
        let t = Tally::new(0, "all", (0, Duration::ZERO), String::new());
        let reading = |at: i64| Reading {
            received_other: u64::try_from(at * 80 / 1000).unwrap(),
            read_pause_s: f64::from(u32::try_from(at).unwrap()) / 100_000.0,
            ..Reading::default()
        };
        let mut c = t.collect(10_001, &reading(10_001));
        for at in (20_000..=70_000).step_by(10_000) {
            c = t.collect(at, &reading(at));
        }
        assert_eq!(c.stages.sockets.history_bytes_60s, 4_800);
        assert!(
            c.stages.sockets.history_bytes_60s < 5_400,
            "90% of 60 s of 100 B/s"
        );
        assert!(
            (c.stages.sockets.history_bytes_per_s - 80.0).abs() < 0.01,
            "{c:?}"
        );
        // Ticks 0 to 6 ms late for 12 minutes: the edges 60 s and 600 s back fall between two readings.
        let t = Tally::new(0, "all", (0, Duration::ZERO), String::new());
        for k in 1..=72 {
            let at = k * 10_000 + k % 7;
            c = t.collect(at, &reading(at));
        }
        assert!((c.stages.sockets.read_pause_s - 6.0).abs() < 1e-9, "{c:?}");
        assert!(
            (c.stages.sockets.history_bytes_per_s - 80.0).abs() < 0.01,
            "{c:?}"
        );
    }

    /// One tick of collect, `k` ticks of 10 s (0 to 6 ms late) after its start at `since`, by a wall clock that is
    /// `ahead` ms off. Since the start the sockets received 80 B/s of history and paused their reads 0.01 s a second;
    /// since the tick before, the stage sent 10 copies, all new, `lag_ms` after their receipt, and 10 bodies came
    /// that a session asked by id.
    fn tick(t: &Tally, since: i64, k: i64, ahead: i64, lag_ms: i64) -> Collect {
        let real = k * 10_000 + k % 7;
        let wall = since + real + ahead;
        for _ in 0..10 {
            t.copy(wall, wall - lag_ms, Decided::New);
        }
        t.fetched(wall, 10);
        let real = u64::try_from(real).unwrap();
        t.collect(
            wall,
            &Reading {
                received_other: real * 80 / 1000,
                read_pause_s: float(real) / 100_000.0,
                ..Reading::default()
            },
        )
    }

    // Property: after a step of the wall clock, back or forward, no figure of a window reads above its true value, and
    // each reads its true value again once its window (60 s, 10 min) lies after the step: history at 80% of
    // `bandwidth` never reads 90%, so step 1 of the bottleneck rule does not answer for a clock step. Source of truth:
    // docs/spec/flow.md#status (step 1: "the 60 s before its tick"; the read pauses of 10 min) and constant true rates,
    // by hand: 80 B/s × 60 s = 4,800 B, 0.01 × 600 s = 6 s of pauses, 10 copies a tick = 1 a second, and a p95 of
    // 3 ms once the copies of the minute all waited 3 ms (5 ms before the step). Hostile: 1 h back after 2 h (the
    // review of #1893, round 2: up to 292,800 B for 30 min); 100 s back, where readings from before the step lie
    // before the new time; 1 h back after 20 min, to a time before the start. Restricted: 100 s forward, where one
    // tick spans 110 s by the clock. Race: the copies of the tick of the step come before its reading, in the new
    // time; and a copy whose time was read before the step is told after that tick: it holds no later copy in its
    // second. It is left out of the step of 100 s back, where the clock comes to its second within the ticks checked
    // and it counts there, once.
    #[test]
    fn windows_after_a_clock_step() {
        // The start, the tick of the step, the step in ms.
        for (since, stepped, step) in [
            (0, 720, -3_600_000),
            (0, 720, -100_000),
            (1_700_000_000_000, 120, -3_600_000),
            (0, 720, 100_000),
        ] {
            let t = Tally::new(since, "all", (0, Duration::ZERO), String::new());
            for k in 1..stepped {
                tick(&t, since, k, 0, 5);
            }
            for k in stepped..stepped + 72 {
                if k == stepped + 1 && step != -100_000 {
                    let before = since + k * 10_000 - 5_000;
                    t.copy(before, before - 5, Decided::New);
                    t.fetched(before, 1);
                }
                let c = tick(&t, since, k, step, 3);
                let case = format!("step {step} ms, tick {} after it: {c:?}", k - stepped);
                let rates = [
                    c.ingest.received_per_s,
                    c.ingest.events_per_s,
                    c.stages.admission.received_per_s,
                    c.stages.wanted.fetch_per_s,
                ];
                let s = &c.stages.sockets;
                // The byte counter is whole: a rate of 60 s is within 1 B / 60 s.
                assert!(s.history_bytes_60s <= 4_800, "{case}");
                assert!(s.history_bytes_per_s < 80.02, "{case}");
                assert!(s.read_pause_s <= 6.0 + 1e-6, "{case}");
                assert!(rates.iter().all(|r| *r <= 1.0), "{case}");
                // From the seventh tick the 60 s before the tick lie after the step, with a reading before their edge.
                if k - stepped >= 7 {
                    assert_eq!(s.history_bytes_60s, 4_800, "{case}");
                    assert!((s.history_bytes_per_s - 80.0).abs() < 0.02, "{case}");
                    assert_eq!(rates, [1.0; 4], "{case}");
                    assert_eq!(c.lag.admit_s, 0.003, "{case}");
                }
                if k - stepped >= 61 {
                    assert!((s.read_pause_s - 6.0).abs() < 1e-6, "{case}");
                }
            }
        }
    }

    // Property: a relay is `refusing` when its run of refused rounds is 7 days or more, else `paused`. Source of
    // truth: docs/spec/census.md#refusals, the 7 days by hand.
    #[test]
    fn refused_split_at_seven_days() {
        let at = 1_700_000_000_000;
        let mut s = States::default();
        let week = 7 * 86_400_000;
        s.count(Socket::Refused, None, Some(at - week), at);
        s.count(Socket::Refused, None, Some(at - week + 1), at);
        s.count(Socket::Refused, None, None, at);
        s.count(Socket::Probe, None, None, at);
        assert_eq!((s.refusing, s.paused, s.probe), (1, 2, 1));
        for why in [None, Some(NoLive::AddressCap), Some(NoLive::TrafficLimit)] {
            s.count(Socket::Revisit, why, None, at);
        }
        for why in [
            NoLive::AuthRequired,
            NoLive::Blocked,
            NoLive::BroadFiltersRefused,
        ] {
            s.count(Socket::Probe, Some(why), None, at);
        }
        assert_eq!((s.revisit, s.traffic, s.probe), (2, 1, 1));
        let NoLiveRelays {
            auth_required,
            blocked,
            broad_filters_refused,
        } = s.no_live;
        assert_eq!((auth_required, blocked, broad_filters_refused), (1, 1, 1));
    }

    // Property: the memory of this process is above 0, and with no limit of its cgroup the collect share is the limit.
    // Source of truth: `memory.max` of the root cgroup, which has none.
    #[test]
    fn memory_of_this_process() {
        let (used, limit) = memory(7);
        assert!(used > 0);
        let own = crate::machine::cgroup(std::path::Path::new("/"), "memory.max");
        assert_eq!(limit, own.unwrap_or(7));
    }

    // Property: the resident memory is read from `VmRSS` in kB. Source of truth: a status file written by hand.
    #[test]
    fn resident_of_status() {
        assert_eq!(
            resident("Name:\tbigbrotr\nVmRSS:\t  2048 kB\nThreads:\t9\n"),
            Some(2 * 1024 * 1024)
        );
        assert_eq!(resident("Name:\tbigbrotr\n"), None);
    }
}
