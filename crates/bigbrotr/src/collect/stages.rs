//! The stage summary of collect: the `collect` part of the `governor` row, which collect
//! builds at its own 10 s tick and gives the governor on a `watch` channel, so `bigbrotr status` reads every number of
//! collect from PostgreSQL alone. `status::stages::Collect` is its shape; this file fills it.
//!
//! One `Tally` per process; its clones share it. Each part of collect tells it what only that part sees:
//!
//! - the admission stage: each live copy it takes (`Tally::live`), each copy it sends to the chain, with how the dedupe
//!   map decided it (`Tally::copy`), and the copies that wait in it (`Tally::queue`);
//! - the governor flow: each acknowledged epoch, with its W, its slowest locator step and the bodies that the chain
//!   found stored (`Tally::ack`);
//! - the runner of history: how far each relay is, what each one with work left waits for, and when all ends
//!   (`Tally::history`).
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
use bigbrotr_core::doc::{CollectRelays, HistoryWaits, Ingest, NoLiveRelays};
use bigbrotr_core::path::Opens;
use bigbrotr_core::reading::End;
use bigbrotr_core::relay_state::refuses;
use bigbrotr_net::actor::OwnFault;
use bigbrotr_net::actor::status::Socket;
use bigbrotr_net::verify::Verify;
use bigbrotr_store::pg::rows::relay_status::NoLive;
use bigbrotr_store::writer::{Ack, Lane, Lanes, UnsureBodies};

use super::ends::Months;
use super::rows::Seen;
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

/// How the admission stage decided a copy that it sent to the chain.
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
    /// The hold of the memory of history.
    pub(super) memory_hold: bool,
    /// The ids of the dedupe map at the last read of a tick that found the map free; `None` before the first.
    pub(super) map_entries: Option<u64>,
    /// The verify pool of the actors.
    pub(super) verify: Option<Worked>,
    /// The counts of the dials (`Table::opens`), and the gap of the pace now, which the census can have made longer.
    pub(super) opens: Opens,
    pub(super) gap: Duration,
}

/// The relays by socket state, as their status rows hold it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct States {
    pub(super) connected: u32,
    /// `revisit`, but for the traffic limit.
    pub(super) revisit: u32,
    /// `revisit` for the traffic limit.
    pub(super) traffic: u32,
    /// `probe`, but for those with no live connection by rule.
    pub(super) probe: u32,
    pub(super) no_live: NoLiveRelays,
    pub(super) spent: u32,
    pub(super) backoff: u32,
    /// `refused` with a run of refused rounds shorter than 7 days, or with none known.
    pub(super) paused: u32,
    /// `refused` with a run of 7 days or more: "refuses this installation".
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
    run: Run,
    /// The hosts that refused collect, with the time of the last refusal.
    refused: HashMap<String, i64>,
    /// The counters of the sockets at each tick of the last hour and the one before, in the order of their times.
    /// At first the 0 of the start is among them.
    samples: VecDeque<Sample>,
    /// The readings since the last line of them, and the time of that line, or of the start.
    readings: Readings,
    said_ms: i64,
}

/// What the relays did in one minute, for one log line: a line for each of them would hide what a person may act on.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Readings {
    whole: u64,
    /// Those that ended before their end, by reason.
    short: BTreeMap<String, u64>,
}

impl Readings {
    pub(super) fn log(&self) {
        tracing::info!(
            whole = self.whole,
            short = %counts(&self.short),
            "readings of relays that ended in the last minute"
        );
    }
}

/// `no-answer 12, turn-over 3`, or `none`.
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
    /// It is read; the tick knows whether its request waits for the host or for its cold rows.
    Asked,
    /// The refusal pause of its host.
    Host,
    /// It or its host has no new connection left.
    Connection,
    /// The wait after a reading that failed.
    Relay,
    /// The memory of the readings has no room.
    Memory,
    /// Nothing of its own: no place of the history pool is free.
    Place,
    /// History has no credit: a disk guard, the quota of the day, or the governor.
    Credit,
    /// A fault of this installation.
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
    ///.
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
///.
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
            run: Run::default(),
            refused: HashMap::new(),
            samples: VecDeque::from([Sample {
                at_ms: since_ms,
                live: 0,
                other: 0,
                pause_s: 0.0,
            }]),
            readings: Readings::default(),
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

    /// A reading ended.
    pub(super) fn ended(&self, end: End) {
        let readings = &mut self.inner().readings;
        match end {
            End::Complete => readings.whole += 1,
            End::Short { reason, .. } => *readings.short.entry(reason.word()).or_default() += 1,
        }
    }

    /// The readings since the last line, when that is a minute old at the tick at `now_ms`, or when collect stops (`last`);
    /// `None` too when none ended. A tick is seldom exactly a minute after another one: half of a tick early is on time.
    pub(super) fn readings(&self, now_ms: i64, last: bool) -> Option<Readings> {
        let mut inner = self.inner();
        if !last && inner.said_ms.abs_diff(now_ms) < MINUTE_MS.unsigned_abs() - 5_000 {
            return None;
        }
        inner.said_ms = now_ms;
        let readings = std::mem::take(&mut inner.readings);
        (readings != Readings::default()).then_some(readings)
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
    /// now. Returns how many of the copies whose keys the chain of the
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
            for counts in [&mut t.copies, &mut t.new] {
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
                present: None,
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
                    oldest_ms: 0,
                    fetch_per_s: 0.0,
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

/// The memory of collect: `memory.current` and `memory.max` of the cgroup of the process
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
mod tests;
