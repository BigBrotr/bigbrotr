//! What the relays get of us, in one `Table` a process, shared by every actor and by `dial`: the opens and the sockets of an
//! address, the new connections of a relay and of a host, the questions of a server (`questions`), and the pause of a host
//! that refused us. What is spent makes only that address, relay or host wait. The pace of the process spaces its opens,
//! in the order of the relays (`Table::order`), and the history sockets share a pool that leaves live its part. The
//! budgets of new connections are shared with the other roles and the CLI in PostgreSQL: the role tells the table what it read
//! there (`Table::told`) and writes what the table lets through (`Table::new_connections`).
//!
//! On a host of the user (`Table::own_hosts`) no limit of a host or of an address holds; the budget of the relay, the pace
//! of the process and what the host says of our speed stay.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::hash::{BuildHasher, RandomState};
use std::net::{IpAddr, SocketAddr};
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bigbrotr_core::clock;
use bigbrotr_core::pace::{Conns, HOST_CONNS, OwnHosts, RELAY_CONNS};
use bigbrotr_core::path::{Opens, Path};
use bigbrotr_core::refusal::Pause;
use bigbrotr_core::url::{Network, RelayUrl, reached};
use tokio::sync::{Notify, mpsc};

use crate::dial::{DialError, Outcomes, Tcp};
use crate::metrics::NetMetrics;
use crate::way::Way;

mod cdn;
mod questions;
pub use cdn::{CdnError, CdnRanges};
use questions::{Gap, Server};
pub use questions::{QUESTIONS_AT_ONCE, RequestSlot};

/// Connection opens per address, in any second, live and other together.
pub const OPENS_PER_SECOND: usize = 4;
/// The default of the key `[machine] new_connections_per_second`, which `config` owns: the new connections a second
/// of the whole host. Each process that dials relays paces its table at its part of the key, as a gap between two opens
/// (`Table::pace`). A start value, no limit measured on any path (`DECISIONS.md`, the row of the key).
pub const NEW_CONNECTIONS_PER_SECOND: u32 = 20;
/// Live sockets of collect per address; the relays beyond get socket state `revisit`.
pub const LIVE_SOCKETS: usize = 32;
/// History, audit and body fetch sockets of collect per address.
pub const OTHER_SOCKETS: usize = 12;
/// New connections of the budget of a relay, all roles and the CLI together: one comes back each 5 min.
pub const CONNECTIONS_PER_RELAY: usize = RELAY_CONNS.size;
/// New connections of the budget of a host, over all its relays, all roles and the CLI together: one comes back each
/// minute.
pub const CONNECTIONS_PER_HOST: usize = HOST_CONNS.size;
/// The part of live in the budget of a relay: a history socket of collect opens only while it leaves this many, so a
/// live socket that drops has them.
pub const LIVE_PER_RELAY: usize = 6;
/// The last connections of the budget of a relay that collect reads live: of the census only the `open` check takes one of
/// them, once in 30 min at most, and no probe and no command does. So four starts of collect in a row find one each,
/// whatever the others asked. Less than `LIVE_PER_RELAY`: a check that is due goes before a history socket.
pub const LIVE_ONLY: usize = 5;
/// The part of the live sockets of all relays of a host in its budget.
pub const LIVE_PER_HOST: usize = 30;
/// What live leaves of the budget of a host: the census takes it when it has a check, so a host of many relays that
/// reconnect without end still gets its checks.
pub const CENSUS_PER_HOST: usize = 1;
/// The visit of a history socket to its relay, from its dial (`Reach::Visit`): 4 dials an hour of the 12 connections
/// that come back.
pub const VISIT: Duration = Duration::from_secs(900);

const SECOND: Duration = Duration::from_secs(1);
/// How often the table forgets what says nothing any more.
const MINUTE: Duration = Duration::from_secs(60);

/// The time of the table. The binary uses `TokioClock`; a test moves its own clock.
pub trait Clock: Send + Sync {
    /// Monotonic time since a fixed start: the windows count on it, so a step of the wall clock moves no such limit.
    fn now(&self) -> Duration;
    /// The wall clock in Unix milliseconds: the clock of a refusal pause (`Pause::until_ms`) and of the budgets of
    /// new connections.
    fn unix_ms(&self) -> i64;
    /// Ends when `now` has moved by `wait`.
    fn sleep(&self, wait: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>>;
    /// How far the wall clock is ahead of `now`, which stands still while the machine sleeps: it grows by each sleep, and
    /// by each step of the wall clock.
    fn ahead_ms(&self) -> i64 {
        let now = i64::try_from(self.now().as_millis()).unwrap_or(i64::MAX);
        self.unix_ms().saturating_sub(now)
    }
}

/// The clock of the binary: tokio's monotonic clock and the system wall clock.
pub struct TokioClock {
    start: tokio::time::Instant,
}

impl Default for TokioClock {
    fn default() -> Self {
        Self {
            start: tokio::time::Instant::now(),
        }
    }
}

impl Clock for TokioClock {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn unix_ms(&self) -> i64 {
        clock::now_ms()
    }

    /// By the clock of the host: a test that tells the time puts no machine to sleep.
    fn ahead_ms(&self) -> i64 {
        let now = i64::try_from(self.now().as_millis()).unwrap_or(i64::MAX);
        clock::host_ms().saturating_sub(now)
    }

    fn sleep(&self, wait: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(tokio::time::sleep(wait))
    }
}

/// What a socket is for: the two socket caps of an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// The live subscription of a relay.
    Live,
    /// History, audit and body fetch of collect; the checks and the validation attempts of the census.
    Other,
}

/// The part of one role in the limits that collect and the census share. A table holds the part of collect until
/// `Table::part` sets another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part {
    /// The cap of `Kind::Other` sockets on an address outside the CDN ranges.
    pub other_sockets: usize,
    /// The questions that wait for an answer at one server.
    pub questions: usize,
}

impl Part {
    /// The part of the census: 4 check sockets on an address.
    pub const CENSUS: Part = Part {
        other_sockets: 4,
        questions: QUESTIONS_AT_ONCE,
    };
}

impl Default for Part {
    /// The part of collect.
    fn default() -> Self {
        Self {
            other_sockets: OTHER_SOCKETS,
            questions: QUESTIONS_AT_ONCE,
        }
    }
}

/// How a history request to a relay would go out now (`Table::reach`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// On the history socket of the relay, which holds its place of the pool for less than `VISIT`: the request needs no
    /// new connection, and the work of another relay can close the socket.
    Visit,
    /// On that socket, for longer.
    Open,
    /// On a new connection: the relay has one left, and its host this many for the history of all its relays, at least 1.
    Dial(usize),
    /// It would wait: the relay has no history socket, and it or its host has no new connection left for one, its dial
    /// waits already, for a connection or for a place on an address, or the network takes no new connection.
    Wait,
}

/// One socket place on an address; the place returns when the slot drops, so the socket holds it.
pub struct SocketSlot {
    table: Arc<Inner>,
    /// `None` on a CDN address and behind a proxy: no cap, nothing to return.
    counted: Option<(IpAddr, Kind)>,
    /// The host whose open sockets count this one (`Table::host_sockets`): set on the socket that the dial opened,
    /// never on a place that lost the race.
    host: Option<String>,
    /// The dial of the place; every slot of one dial holds it. `None` for a place of the tests of the caps.
    dial: Option<Arc<Counted>>,
}

impl fmt::Debug for SocketSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SocketSlot")
            .field("counted", &self.counted)
            .finish_non_exhaustive()
    }
}

impl SocketSlot {
    /// TCP is up, so the relay saw the connection: it stays taken from the budgets.
    pub fn reached(&self) {
        if let Some(dial) = &self.dial {
            dial.reached.store(true, Ordering::Relaxed);
        }
    }

    /// The socket of this place is open: it counts in the open sockets of `relay`'s host until it drops.
    pub(crate) fn opened(&mut self, relay: &RelayUrl) {
        let host = relay.host().to_owned();
        let mut state = self.table.state();
        let open = state.host_sockets.entry(host.clone()).or_default();
        open.sockets += 1;
        open.address = self.counted.map(|(ip, _)| ip);
        self.host = Some(host);
    }
}

impl Drop for SocketSlot {
    fn drop(&mut self) {
        if let Some(host) = self.host.take() {
            let mut state = self.table.state();
            if let Some(open) = state.host_sockets.get_mut(&host) {
                open.sockets = open.sockets.saturating_sub(1);
                if open.sockets == 0 {
                    state.host_sockets.remove(&host);
                }
            }
        }
        if let Some(key) = self.counted {
            let mut state = self.table.state();
            if let Some(held) = state.sockets.get_mut(&key) {
                *held = held.saturating_sub(1);
                if *held == 0 {
                    state.sockets.remove(&key);
                }
            }
            drop(state);
            self.table.room.notify_waiters();
        }
    }
}

/// One dial that the table counted, to the end of its socket. It holds the place of a history socket in the pool
/// (`Table::history_pool`), and the new connection, which goes back to the budgets when TCP never came up: the relay saw
/// nothing of it.
struct Counted {
    table: Arc<Inner>,
    relay: RelayUrl,
    pooled: bool,
    reached: AtomicBool,
}

impl Drop for Counted {
    fn drop(&mut self) {
        let reached = self.reached.load(Ordering::Relaxed);
        if reached && !self.pooled {
            return;
        }
        let unix_ms = self.table.clock.unix_ms();
        let mut state = self.table.state();
        if self.pooled {
            state.pool.held = state.pool.held.saturating_sub(1);
            state.pool.since.remove(self.relay.as_str());
        }
        if !reached {
            state.changed(&self.relay, unix_ms, true);
        }
        drop(state);
        self.table.room.notify_waiters();
    }
}

/// The open sockets of a host, live and other together.
#[derive(Default)]
struct Open {
    sockets: usize,
    /// The address of the last one; `None`: that of a CDN, or behind a proxy.
    address: Option<IpAddr>,
}

/// The history sockets of the process: at most `max` hold a place, open or in their dial. One with no work keeps no other relay
/// waiting, whatever is full, the pool or its address: the one idle longest closes.
#[derive(Default)]
struct Pool {
    /// `None`: a process with no history pool, as the census and the CLI. Nothing bounds its sockets, and live has no
    /// part in its new connections.
    max: Option<usize>,
    held: usize,
    /// When the socket of each relay took its place, on the monotonic clock: a relay has one history socket.
    since: HashMap<String, Duration>,
    /// The sockets with no work, by the order in which they became idle.
    idle: BTreeMap<u64, Sits>,
    /// The number of the next idle socket.
    next: u64,
}

/// An open history socket with no work.
struct Sits {
    /// The address whose cap counts it, if one does.
    at: Option<IpAddr>,
    close: Arc<Notify>,
    /// It holds its place until it is closed.
    is_asked: bool,
}

impl Pool {
    /// The places that are missing for `more` sockets.
    fn lacks(&self, more: usize) -> usize {
        let wants = self.held.saturating_add(more);
        self.max.map_or(0, |max| wants.saturating_sub(max))
    }

    /// What a dial of `kind` leaves in the budgets of its relay and of its host. Only collect has a pool.
    fn leaves(&self, kind: Kind) -> (usize, usize) {
        match (kind, self.max) {
            (_, None) => (0, 0),
            (Kind::Live, Some(_)) => (0, CENSUS_PER_HOST),
            (Kind::Other, Some(_)) => (LIVE_PER_RELAY, LIVE_PER_HOST),
        }
    }

    /// Asks idle sockets to close, those idle longest first, until `places` come free of those that `is_one` tells.
    fn free(&mut self, places: usize, is_one: impl Fn(&Sits) -> bool) {
        let asked = self.idle.values().filter(|s| s.is_asked && is_one(s));
        let places = places.saturating_sub(asked.count());
        let rest = self.idle.values_mut().filter(|s| !s.is_asked && is_one(s));
        for sits in rest.take(places) {
            sits.is_asked = true;
            sits.close.notify_one();
        }
    }
}

/// An open history socket with no work (`Table::idle`), until it gets work or closes.
pub(crate) struct Idle {
    table: Arc<Inner>,
    n: u64,
    close: Arc<Notify>,
}

impl Idle {
    /// Another relay needs the place of this socket. Work that came first keeps the socket: then the pool asks the next
    /// idle one, when this guard drops.
    pub(crate) async fn asked(&self) {
        self.close.notified().await;
    }
}

impl Drop for Idle {
    fn drop(&mut self) {
        let mut state = self.table.state();
        if state.pool.idle.remove(&self.n).is_none_or(|s| !s.is_asked) {
            return;
        }
        let lacks = state.pool.lacks(0);
        state.pool.free(lacks, |_| true);
        drop(state);
        self.table.room.notify_waiters();
    }
}

/// What `Table::counting` gives: until it drops, the table forgets nothing of the relay.
pub struct Counting {
    table: Arc<Inner>,
    relay: RelayUrl,
    before: i64,
}

impl Counting {
    /// Whether a connection reached the relay since.
    pub fn reached(&self) -> bool {
        let state = self.table.state();
        let of_relay = state.relays.get(self.relay.as_str());
        of_relay.is_some_and(|b| b.unwritten != self.before)
    }
}

impl Drop for Counting {
    fn drop(&mut self) {
        if let Some(of_relay) = self.table.state().relays.get_mut(self.relay.as_str()) {
            of_relay.counting = of_relay.counting.saturating_sub(1);
        }
    }
}

/// The waits of the history part of each relay that has one (`State::holding`, `State::undialled`).
type Waits = HashMap<String, usize>;

/// One history request or dial of a relay that waits: the relay counts in one of the two `Waits` until it drops.
struct Holding {
    table: Arc<Inner>,
    relay: String,
    of: fn(&mut State) -> &mut Waits,
}

impl Drop for Holding {
    fn drop(&mut self) {
        let mut state = self.table.state();
        let waits = (self.of)(&mut state);
        if let Some(n) = waits.get_mut(&self.relay) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                waits.remove(&self.relay);
            }
        }
    }
}

/// The stamps of one count in its span, oldest first.
#[derive(Default)]
struct Window {
    stamps: VecDeque<Duration>,
}

impl Window {
    /// `Ok` when fewer than `cap` stamps are in the span that ends at `now`; else the wait until enough leave it.
    /// The span of the pace is the caller's gap, which can be as long as `Duration::MAX`: a stamp's end saturates.
    fn room(&mut self, now: Duration, span: Duration, cap: usize) -> Result<(), Duration> {
        while self
            .stamps
            .front()
            .is_some_and(|s| s.saturating_add(span) <= now)
        {
            self.stamps.pop_front();
        }
        match self.stamps.len().checked_sub(cap) {
            None => Ok(()),
            // The stamp whose leaving brings the count under `cap`. A cap of 0 waits a whole span.
            Some(over) => Err(self
                .stamps
                .get(over)
                .map_or(span, |s| s.saturating_add(span).saturating_sub(now))),
        }
    }

    fn take(&mut self, now: Duration) {
        self.stamps.push_back(now);
    }

    /// No stamp is in the span that ends at `now`.
    fn is_empty(&self, now: Duration, span: Duration) -> bool {
        let last = self.stamps.back();
        last.is_none_or(|s| s.saturating_add(span) <= now)
    }
}

/// The budget of new connections of one relay or one host (`Conns`), as this process knows it: what the role last read
/// (`Table::told`), with the connections of this process.
#[derive(Default)]
struct Bucket {
    /// When every connection is back, in Unix milliseconds.
    full_ms: i64,
    /// The connections of this process that are in `full_ms` and that the role has not written yet, less those given
    /// back since that it has not written either.
    unwritten: i64,
    /// The `Counting`s of the relay.
    counting: usize,
}

impl Bucket {
    /// One connection goes, or with `back` comes back, at `unix_ms`.
    fn change(&mut self, conns: Conns, unix_ms: i64, back: bool) {
        if back {
            self.full_ms = self.full_ms.saturating_sub(conns.every_ms);
            self.unwritten = self.unwritten.saturating_sub(1);
        } else {
            self.full_ms = conns.taken(self.full_ms, unix_ms);
            self.unwritten = self.unwritten.saturating_add(1);
        }
    }

    /// All connections are back, and nobody asks what they were. `is_reported`: a role writes them.
    fn is_idle(&self, unix_ms: i64, is_reported: bool) -> bool {
        let is_written = !is_reported || self.unwritten == 0;
        self.full_ms <= unix_ms && self.counting == 0 && is_written
    }

    /// The role read that all are back at `full_ms`: what it has not written yet comes on top. Whether that is sooner
    /// than before.
    fn told(&mut self, conns: Conns, full_ms: i64, unix_ms: i64) -> bool {
        let own = self.unwritten.saturating_mul(conns.every_ms);
        let full_ms = match own {
            0 => full_ms,
            own => (full_ms.max(unix_ms).saturating_add(own))
                .min(unix_ms.saturating_add(conns.whole_ms())),
        };
        let sooner = full_ms < self.full_ms;
        self.full_ms = full_ms;
        sooner
    }
}

/// A new connection that the table let through, or one that comes back: for the role to write in the budgets that it
/// shares with the other roles and the CLI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewConnection {
    pub relay: RelayUrl,
    /// The wall clock of the table then.
    pub at_ms: i64,
    /// Its dial ended before TCP was up: the connection reported before for it goes back.
    pub back: bool,
}

#[derive(Default)]
struct Host {
    connections: Bucket,
    gap: Gap,
    /// The last pause; its `wait_s` is the wait of the run of refusals.
    pause: Option<Pause>,
    /// A request to the host succeeded since that pause began (`Table::on_success`).
    answered: bool,
    /// The host counts in `bb_net_hosts_paused`.
    counted: bool,
    /// Live connections that wait for room on this host: the host keeps that many places from other connections.
    live_waiting: usize,
}

impl Host {
    /// The wait that a refusal at `unix_ms`, with no pause running, doubles; 0: it starts a new run. A run ends when a
    /// request succeeded since its last pause began and the wait of that pause has passed after it with no refusal.
    fn run_wait_s(&self, unix_ms: i64) -> u32 {
        let Some(last) = self.pause else { return 0 };
        let quiet_ms = last
            .until_ms
            .saturating_add(i64::from(last.wait_s).saturating_mul(1000));
        if self.answered && unix_ms >= quiet_ms {
            return 0;
        }
        last.wait_s
    }

    /// Nothing of the host decides a later connection or request, so an entry made anew says the same.
    fn is_idle(&self, now: Duration, unix_ms: i64, is_reported: bool) -> bool {
        self.connections.is_idle(unix_ms, is_reported)
            && self.gap.is_none(now)
            && self.paused_for(unix_ms).is_none()
            && self.run_wait_s(unix_ms) == 0
            && !self.counted
            && self.live_waiting == 0
    }

    /// The rest of the refusal pause at `unix_ms`, if any.
    fn paused_for(&self, unix_ms: i64) -> Option<Duration> {
        let left = self.pause?.until_ms.checked_sub(unix_ms)?;
        u64::try_from(left)
            .ok()
            .filter(|ms| *ms > 0)
            .map(Duration::from_millis)
    }
}

#[derive(Default)]
struct State {
    opens: HashMap<IpAddr, Window>,
    /// The last open over every address while a pace runs: a window of the gap that holds one stamp.
    all_opens: Window,
    /// The least time between two opens over every address (`Table::pace`); `None`: no global pace.
    pace: Option<Duration>,
    turns: Turns,
    /// The part of the role of the process (`Table::part`).
    part: Part,
    own: OwnHosts,
    sockets: HashMap<(IpAddr, Kind), usize>,
    host_sockets: HashMap<String, Open>,
    /// The questions that wait for their answer at each server.
    questions: HashMap<Server, usize>,
    relays: HashMap<String, Bucket>,
    hosts: HashMap<String, Host>,
    /// The pause ends of the hosts that count in `bb_net_hosts_paused`, the first on top; an end that a longer
    /// pause replaced stays until it is due.
    ends: BinaryHeap<Reverse<(i64, String)>>,
    /// The history requests and dials that wait for their host now, per relay (`Table::holding`).
    holding: Waits,
    /// The history dials that wait for room at their relay, host or address now, per relay (`Reach::Wait`).
    undialled: Waits,
    /// The live dials that wait for a new connection of their relay or host now, per relay (`Table::spent_until`).
    spent: Waits,
    pool: Pool,
    /// Where each new connection goes (`Table::new_connections`); `None`: nowhere.
    counted: Option<mpsc::UnboundedSender<NewConnection>>,
    /// What the dials did since the start (`Table::opens`).
    done: Opens,
    /// The last probe of the path that the table was told, with its time.
    probed: (i64, Path),
    /// The relays that their last direct dial reached over IPv6, by the hash of their URL, each with the time of that
    /// dial: a break of IPv4 alone is none for them.
    over_v6: HashMap<u64, Duration>,
    /// The key of those hashes: no relay can choose a URL that has the hash of another one.
    key: RandomState,
    /// A direct dial reached a relay over IPv4 since the start.
    had_v4: bool,
    /// The last time of `forget`.
    forgotten: Duration,
}

/// The hosts whose run of refusals the table remembers at most (start value), under 8 MB with the longest names. A run ends
/// only with a success, and a host that nobody asks again has none.
const RUNS: usize = 10_000;
/// The relays reached over IPv6 that the table remembers at most (start value), 24 bytes each.
const OVER_V6: usize = 50_000;

/// The last of the `values` that go when `most` of them stay, the largest; `None`: all stay.
fn last_over<T: Ord + Copy>(values: impl Iterator<Item = T>, most: usize) -> Option<T> {
    let mut values: Vec<T> = values.collect();
    let last = values.len().checked_sub(most)?.checked_sub(1)?;
    Some(*values.select_nth_unstable(last).1)
}

/// The new connections that can go now to a host whose budget is back at `full_ms`, beside `kept`, or the wait. A host
/// of the user (`own`) has no budget of its own: what goes there counts, and nobody asks.
fn host_room(own: bool, full_ms: i64, unix_ms: i64, kept: usize) -> Result<usize, i64> {
    match own {
        true => Ok(usize::MAX),
        false => HOST_CONNS.room(full_ms, unix_ms, kept),
    }
}

impl State {
    /// The new connections that `relay` has now for all but live, as many as its host has left; `None`: it waits for one.
    fn left(&self, relay: &RelayUrl, unix_ms: i64) -> Option<usize> {
        let (of_relay, part) = self.pool.leaves(Kind::Other);
        let full_ms = self.relays.get(relay.as_str()).map_or(0, |b| b.full_ms);
        RELAY_CONNS.room(full_ms, unix_ms, of_relay).ok()?;
        let host = self.hosts.get(relay.host());
        let kept = host.map_or(0, |h| h.live_waiting).max(part);
        let full_ms = host.map_or(0, |h| h.connections.full_ms);
        host_room(self.own.hold(relay), full_ms, unix_ms, kept).ok()
    }

    fn has_way(&self, relay: &RelayUrl) -> bool {
        let mark = self.key.hash_one(relay.as_str());
        self.probed.1 == Path::BrokenV4 && self.over_v6.contains_key(&mark)
    }

    /// Once a minute, with a dial: the entries that say nothing any more leave, so a stranger with a name for each of
    /// any number of hosts fills no map. What the pace of the opens does not bound has a bound of its own: of the runs
    /// of refusals and of the relays reached over IPv6 the oldest leave. The census reads the pause of a host in
    /// PostgreSQL too, and a relay with no way waits for the end of the break as any other.
    fn forget(&mut self, now: Duration, unix_ms: i64, metrics: &NetMetrics) {
        if now < self.forgotten.saturating_add(MINUTE) {
            return;
        }
        self.forgotten = now;
        let is_reported = self.counted.is_some();
        self.opens.retain(|_, opens| !opens.is_empty(now, SECOND));
        self.relays
            .retain(|_, conns| !conns.is_idle(unix_ms, is_reported));
        if let Some(last) = last_over(self.over_v6.values().copied(), OVER_V6) {
            self.over_v6.retain(|_, at| *at > last);
        }
        let ends = |h: &Host| h.pause.map(|p| p.until_ms);
        if let Some(last) = last_over(self.hosts.values().filter_map(ends), RUNS) {
            for host in self.hosts.values_mut() {
                if ends(host).is_some_and(|end| end <= last) {
                    host.pause = None;
                    if std::mem::take(&mut host.counted) {
                        metrics.hosts_paused.dec();
                    }
                }
            }
            let hosts = &self.hosts;
            self.ends.retain(|Reverse((end, name))| {
                let host = hosts.get(name).filter(|h| h.counted);
                host.and_then(ends) == Some(*end)
            });
        }
        self.hosts
            .retain(|_, host| !host.is_idle(now, unix_ms, is_reported));
    }

    /// The host has IPv6 and no IPv4: a relay with IPv4 alone has no route, whatever the path does.
    fn v6_alone(&self) -> bool {
        !self.had_v4 && !self.over_v6.is_empty()
    }

    /// A new connection of `relay` goes at `unix_ms`, or with `back` one that never reached it comes back.
    fn changed(&mut self, relay: &RelayUrl, unix_ms: i64, back: bool) {
        let of_relay = self.relays.entry(relay.as_str().to_owned()).or_default();
        of_relay.change(RELAY_CONNS, unix_ms, back);
        let host = self.hosts.entry(relay.host().to_owned()).or_default();
        host.connections.change(HOST_CONNS, unix_ms, back);
        let new = NewConnection {
            relay: relay.clone(),
            at_ms: unix_ms,
            back,
        };
        // A receiver that is gone takes no more: the table counts on alone.
        if let Some(to) = &self.counted
            && to.send(new).is_err()
        {
            self.counted = None;
        }
    }

    /// The wait until `ip` has room for one more open; `None`, an address that is not known or has no limit, has it.
    fn address_room(&mut self, now: Duration, ip: Option<IpAddr>) -> Result<(), Duration> {
        ip.map_or(Ok(()), |ip| {
            let opens = self.opens.entry(reached(ip)).or_default();
            opens.room(now, SECOND, OPENS_PER_SECOND)
        })
    }

    /// One open to `ip`, which has room, or the wait until the pace has room too.
    fn take_open(&mut self, now: Duration, ip: Option<IpAddr>) -> Result<(), Duration> {
        if let Some(gap) = self.pace {
            self.all_opens.room(now, gap, 1)?;
            self.all_opens.take(now);
        }
        if let Some(ip) = ip {
            self.opens.entry(reached(ip)).or_default().take(now);
        }
        self.done.turns += 1;
        Ok(())
    }

    /// The socket cap of an address for `kind`.
    fn cap(&self, kind: Kind) -> usize {
        match kind {
            Kind::Live => LIVE_SOCKETS,
            Kind::Other => self.part.other_sockets,
        }
    }

    /// The host of `relay`, after `sweep`.
    fn host(&mut self, relay: &RelayUrl, unix_ms: i64, metrics: &NetMetrics) -> &mut Host {
        self.sweep(unix_ms, metrics);
        self.hosts.entry(relay.host().to_owned()).or_default()
    }

    /// The pauses due at `unix_ms` leave `bb_net_hosts_paused`. Every call on a host runs it first, so the gauge
    /// is right at each call of the table.
    fn sweep(&mut self, unix_ms: i64, metrics: &NetMetrics) {
        while let Some(Reverse((end, _))) = self.ends.peek()
            && *end <= unix_ms
        {
            let Some(Reverse((end, name))) = self.ends.pop() else {
                break;
            };
            if let Some(h) = self.hosts.get_mut(&name)
                && h.counted
                && h.pause.is_some_and(|p| p.until_ms == end)
            {
                h.counted = false;
                metrics.hosts_paused.dec();
            }
        }
    }

    /// Sets the pause of the host of `relay`. An end goes onto `ends` only when the host does not count yet or its
    /// end changes: a counted host has its end there already, so refusals that leave the end as it was, a flood of
    /// them too, add nothing. Whether the end went onto `ends`: a pause that began, or one that moved.
    fn set_pause(
        &mut self,
        relay: &RelayUrl,
        pause: Pause,
        unix_ms: i64,
        metrics: &NetMetrics,
    ) -> bool {
        let host = self.host(relay, unix_ms, metrics);
        let moved = !host.counted || host.pause.is_none_or(|p| p.until_ms != pause.until_ms);
        // A pause that begins, not one that a late refusal makes longer.
        if host.paused_for(unix_ms).is_none() {
            host.answered = false;
        }
        host.pause = Some(pause);
        if !host.counted {
            host.counted = true;
            metrics.hosts_paused.inc();
        }
        if moved {
            self.ends
                .push(Reverse((pause.until_ms, relay.host().to_owned())));
        }
        // A pause that is already over leaves the gauge at once.
        self.sweep(unix_ms, metrics);
        moved
    }
}

/// The opens that wait for the pace. One that waits for its address is not among them, so it holds up no other.
#[derive(Default)]
struct Turns {
    /// The place of each relay, by its URL (`Table::order`); a relay with none comes after them.
    order: HashMap<String, usize>,
    /// The first one goes next.
    waiting: BTreeMap<Place, Waiting>,
    next: u64,
}

/// The place of an open among those that wait for the pace: what it is for, then the place of its relay, then its
/// arrival.
type Place = (For, usize, u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum For {
    /// `Table::ahead`.
    Probe,
    Live,
    Other,
}

struct Waiting {
    relay: String,
    /// Woken when this open comes to the head of the queue.
    head: Arc<Notify>,
}

/// One open that waits for its turn. It leaves the queue when it drops, so a cancelled one frees its turn.
struct Turn<'a> {
    table: &'a Table,
    relay: &'a RelayUrl,
    key: Place,
    head: Arc<Notify>,
}

impl Turn<'_> {
    /// One try, or the wait until the address has room, or until the turns of the opens before this one are over.
    fn take(&self, ip: Option<IpAddr>) -> Result<(), Duration> {
        let mut state = self.table.inner.state();
        let now = self.table.inner.clock.now();
        if let Err(wait) = state.address_room(now, ip) {
            self.leave(&mut state);
            return Err(wait);
        }
        if let Some(gap) = state.pace {
            let waiting = &mut state.turns.waiting;
            waiting.entry(self.key).or_insert_with(|| Waiting {
                relay: self.relay.as_str().to_owned(),
                head: Arc::clone(&self.head),
            });
            let before = u32::try_from(waiting.range(..self.key).count()).unwrap_or(u32::MAX);
            if before > 0 {
                let next = state.all_opens.room(now, gap, 1).err().unwrap_or_default();
                return Err(next.saturating_add(gap.saturating_mul(before)));
            }
        }
        state.take_open(now, ip)?;
        self.leave(&mut state);
        Ok(())
    }

    /// Out of the queue; the open at its head looks again.
    fn leave(&self, state: &mut State) {
        let waiting = &mut state.turns.waiting;
        if waiting.remove(&self.key).is_some()
            && let Some((_, first)) = waiting.first_key_value()
        {
            first.head.notify_one();
        }
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.leave(&mut self.table.inner.state());
    }
}

struct Inner {
    state: Mutex<State>,
    /// Woken when a place returns: a socket slot drops, or a live connection stops waiting; when a history socket of a
    /// full pool becomes idle, so a dial that waits for a place asks it; and when the pause of a host begins or moves,
    /// which ends the waits of `admit` (not live) and `request` on that host.
    room: Notify,
    clock: Arc<dyn Clock>,
    metrics: NetMetrics,
    cdn: CdnRanges,
    /// The path of the network that takes the new connections (`Table::path`).
    path: Way,
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        // The state stays consistent at every point a panic could leave it: each change is one statement.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The per-address table and the per-host budget of the process. A clone is the same table.
#[derive(Clone)]
pub struct Table {
    inner: Arc<Inner>,
    ahead: bool,
}

impl fmt::Debug for Table {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Table").finish_non_exhaustive()
    }
}

impl Table {
    /// The table of the binary, with the shipped CDN ranges.
    pub fn new(clock: Arc<dyn Clock>, metrics: &NetMetrics) -> Self {
        Self::with_cdn(clock, metrics, CdnRanges::shipped())
    }

    /// A table whose addresses inside `cdn` have no socket cap; every other limit holds for them.
    pub fn with_cdn(clock: Arc<dyn Clock>, metrics: &NetMetrics, cdn: CdnRanges) -> Self {
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State::default()),
                room: Notify::new(),
                clock,
                metrics: metrics.clone(),
                cdn,
                path: Way::default(),
            }),
            ahead: false,
        }
    }

    /// From now on each connection open over every address of the table starts at least `gap` after the open before,
    /// beside the limit of each address: a start that dials thousands of relays at once opens no burst, and a part of
    /// the key under one open a second holds. Each role passes the gap of its part of `[machine]
    /// new_connections_per_second`. A gap of zero, like a table never paced, has no global pace. An open that waits for
    /// its turn holds none: a cancelled one frees it.
    pub fn pace(&self, gap: Duration) {
        self.inner.state().pace = (!gap.is_zero()).then_some(gap);
    }

    /// The same table for the probes of the canary: an open through it goes before all others that wait for the pace, as
    /// what it finds decides whether those can pass at all.
    #[must_use]
    pub fn ahead(&self) -> Table {
        Table {
            ahead: true,
            ..self.clone()
        }
    }

    /// From now on an open that waits for the pace goes before those of its kind of the relays after it in `relays`; a
    /// relay that is not here goes after them all, and two opens of one place go as they came. An open that waits already
    /// keeps its place. With no such call the turns of one kind go by arrival. The live sockets go before the others.
    pub fn order<'a>(&self, relays: impl IntoIterator<Item = &'a RelayUrl>) {
        let name = |(place, relay): (usize, &RelayUrl)| (relay.as_str().to_owned(), place);
        let order = relays.into_iter().enumerate().map(name).collect();
        self.inner.state().turns.order = order;
    }

    /// What the dials of the process did since its start, for the pace that the census learns. Its `live` is 0: the
    /// table does not know which sockets are connected.
    pub fn opens(&self) -> Opens {
        self.inner.state().done
    }

    /// What the last probe of the census said of the path that the new connections take, with its time; `None`: it
    /// passed. While the path is broken no relay is judged by a dial that fails, and one relay at a time tries it,
    /// until a dial or a later probe passes. A probe that the table knows already changes nothing.
    pub fn path(&self, probed: Option<(i64, Path)>) {
        let mut state = self.inner.state();
        let known = state.probed;
        let probed = probed.unwrap_or((known.0, Path::Works));
        if probed == known {
            return;
        }
        state.probed = probed;
        match probed.1 {
            Path::Works => self.inner.path.works(),
            Path::Broken | Path::BrokenV4 => self.inner.path.failed(),
        }
    }

    /// The path of the network to `relay`; `None` behind a proxy, and at a host of the user, whose machines need none.
    pub(crate) fn path_to(&self, relay: &RelayUrl) -> Option<Way> {
        self.on_path(relay).then(|| self.inner.path.clone())
    }

    /// Whether the new connections to `relay` take the path of the network (`path_to`).
    pub fn on_path(&self, relay: &RelayUrl) -> bool {
        relay.network() == Network::Clearnet && !self.is_own_host(relay)
    }

    /// The gap of the pace now; zero with none.
    pub fn gap(&self) -> Duration {
        self.inner.state().pace.unwrap_or_default()
    }

    /// Whether the path that is down is up for `relay`: IPv4 alone broke, and its last dial reached it over IPv6.
    pub(crate) fn has_way(&self, relay: &RelayUrl) -> bool {
        self.inner.state().has_way(relay)
    }

    /// The race of a dial to the addresses of `relay` ended with `outcomes`; of a race that was won, that of the winner
    /// alone, as the loser can still run. A host of the user says nothing of the path.
    pub(crate) fn raced(&self, relay: &RelayUrl, outcomes: Outcomes) {
        if self.is_own_host(relay) {
            return;
        }
        let passed = |tcp| matches!(tcp, Tcp::Ok | Tcp::PortClosed);
        let mut state = self.inner.state();
        if self.inner.path.is_down() {
            let [v4, v6] = [outcomes.v4, outcomes.v6].map(|tcp| tcp.is_some_and(passed));
            match (v4, v6) {
                // It says nothing of IPv4.
                (false, true) if state.probed.1 == Path::BrokenV4 => {}
                (false, false) => self.inner.path.failed(),
                _ => self.inner.path.works(),
            }
        }
        let mark = state.key.hash_one(relay.as_str());
        match outcomes.v6 {
            Some(Tcp::Ok) => _ = state.over_v6.insert(mark, self.inner.clock.now()),
            _ => _ = state.over_v6.remove(&mark),
        }
        state.had_v4 |= outcomes.v4.is_some_and(passed);
        let v6_alone = state.v6_alone();
        let done = &mut state.done;
        // A host with no IPv4, or no IPv6, says nothing of its path.
        if let Some(tcp) =
            (outcomes.v4).filter(|tcp| *tcp != Tcp::NotTried && !(v6_alone && *tcp == Tcp::Monitor))
        {
            done.v4.add(passed(tcp));
        }
        if let Some(tcp) = (outcomes.v6).filter(|tcp| !matches!(tcp, Tcp::NotTried | Tcp::Monitor))
        {
            done.v6.add(passed(tcp));
        }
    }

    /// A dial to `relay`, whose dial before did not fail, ended with this failure or with none. One that did not go out,
    /// or that takes another way, says nothing of the path.
    pub fn fresh(&self, relay: &RelayUrl, failed: Option<DialError>) {
        let passed = match failed {
            Some(
                DialError::NotApplicable
                | DialError::ProxyUnreachable
                | DialError::Dns(_)
                | DialError::Blocked { .. }
                | DialError::Revisit
                | DialError::Paused(_),
            ) => return,
            Some(DialError::Timeout | DialError::Unreachable | DialError::Monitor) => false,
            None
            | Some(
                DialError::PortClosed
                | DialError::Tls(_)
                | DialError::Http(_)
                | DialError::Closed
                | DialError::Protocol,
            ) => true,
        };
        if self.on_path(relay) {
            let mut state = self.inner.state();
            if !(state.v6_alone() && matches!(failed, Some(DialError::Monitor))) {
                state.done.fresh.add(passed);
            }
        }
    }

    /// From now on the table holds its process to `part`: the census sets `Part::CENSUS` on the table of its process
    /// before its first dial. The places and the requests already given stay: under a lower cap an address gives no new
    /// place until its sockets are under it. A higher cap wakes the dials that wait for a place.
    pub fn part(&self, part: Part) {
        self.inner.state().part = part;
        self.inner.room.notify_waiters();
    }

    /// From now on the limits of a host and of its address hold for no host of `own`.
    pub fn own_hosts(&self, own: OwnHosts) {
        self.inner.state().own = own;
        self.inner.room.notify_waiters();
    }

    /// Whether `relay` is on a host of the user.
    pub fn is_own_host(&self, relay: &RelayUrl) -> bool {
        self.inner.state().own.hold(relay)
    }

    /// From now on at most `sockets` history sockets (`Kind::Other`) are open or in their dial at one time: a dial over
    /// it waits for a place (`Pool`). Under a lower bound the idle sockets over it
    /// close now, and the others when their work ends. A relay with a socket never waits for a second one, so work on
    /// fewer than `sockets` relays always goes on. These sockets also leave live its part of the new
    /// connections (`LIVE_PER_RELAY`, `LIVE_PER_HOST`). A table with no such call has neither bound.
    pub fn history_pool(&self, sockets: usize) {
        let mut state = self.inner.state();
        state.pool.max = Some(sockets);
        let lacks = state.pool.lacks(0);
        state.pool.free(lacks, |_| true);
        drop(state);
        self.inner.room.notify_waiters();
    }

    /// The open history socket in `place` has no work from now on: it holds its place until another relay needs it
    /// (`Idle::asked`).
    pub(crate) fn idle(&self, place: Option<&SocketSlot>) -> Idle {
        let at = place.and_then(|p| p.counted).map(|(ip, _)| ip);
        let close = Arc::new(Notify::new());
        let mut state = self.inner.state();
        let sockets = at.and_then(|ip| state.sockets.get(&(ip, Kind::Other)));
        let is_full = sockets.is_some_and(|n| *n >= state.cap(Kind::Other));
        let pool = &mut state.pool;
        let n = pool.next;
        pool.next += 1;
        let sits = Sits {
            at,
            close: Arc::clone(&close),
            is_asked: false,
        };
        pool.idle.insert(n, sits);
        pool.free(pool.lacks(0), |_| true);
        let wakes = is_full || pool.lacks(1) > 0;
        drop(state);
        if wakes {
            self.inner.room.notify_waiters();
        }
        Idle {
            table: Arc::clone(&self.inner),
            n,
            close,
        }
    }

    /// How a history request to `relay` would go out now. collect asks this before it gives a relay work: work that
    /// would wait here holds a session, a month or a request that another relay could use. The refusal pause is not in
    /// it: `paused` tells it.
    pub fn reach(&self, relay: &RelayUrl) -> Reach {
        let (now, unix_ms) = (self.inner.clock.now(), self.inner.clock.unix_ms());
        let mut guard = self.inner.state();
        let state = &mut *guard;
        let name = relay.as_str();
        if let Some(since) = state.pool.since.get(name) {
            return if now.saturating_sub(*since) < VISIT {
                Reach::Visit
            } else {
                Reach::Open
            };
        }
        let own = state.own.hold(relay);
        let direct = relay.network() == Network::Clearnet && !own;
        let is_cut = direct && self.inner.path.waits() && !state.has_way(relay);
        if state.undialled.contains_key(name) || is_cut {
            return Reach::Wait;
        }
        state.left(relay, unix_ms).map_or(Reach::Wait, Reach::Dial)
    }

    /// Whether `relay` and its host have a new connection left now that is not for live. Who gives out a few places asks this
    /// first: a connection that waits in `admit` would keep its place for minutes. The refusal pause is not in it, as in
    /// `reach`.
    pub fn has_connection(&self, relay: &RelayUrl) -> bool {
        let unix_ms = self.inner.clock.unix_ms();
        self.inner.state().left(relay, unix_ms).is_some()
    }

    /// The history sockets that hold a place of the pool now: open, or in their dial.
    pub fn history_sockets(&self) -> usize {
        self.inner.state().pool.held
    }

    /// The role read from PostgreSQL when every new connection of the budget of `relay` and of its host is back, in
    /// Unix milliseconds, those of all roles and the CLI together. It reads after it wrote what it calls `written`. A
    /// sooner time wakes the dials that wait for room.
    pub fn told(&self, relay: &RelayUrl, relay_full_ms: i64, host_full_ms: i64) {
        let unix_ms = self.inner.clock.unix_ms();
        let mut guard = self.inner.state();
        let state = &mut *guard;
        let of_relay = state.relays.entry(relay.as_str().to_owned()).or_default();
        let host = state.hosts.entry(relay.host().to_owned()).or_default();
        let sooner = of_relay.told(RELAY_CONNS, relay_full_ms, unix_ms)
            | host.connections.told(HOST_CONNS, host_full_ms, unix_ms);
        drop(guard);
        if sooner {
            self.inner.room.notify_waiters();
        }
    }

    /// The role wrote `new`, or gave its write up: a later `told` has it.
    pub fn written(&self, new: &NewConnection) {
        let one = if new.back { 1 } else { -1 };
        let mut guard = self.inner.state();
        let state = &mut *guard;
        let of_relay = state.relays.get_mut(new.relay.as_str());
        let host = state.hosts.get_mut(new.relay.host());
        for b in of_relay.into_iter().chain(host.map(|h| &mut h.connections)) {
            b.unwritten = b.unwritten.saturating_add(one);
        }
    }

    /// Counts the connections of this process that reach `relay` from here on.
    pub fn counting(&self, relay: &RelayUrl) -> Counting {
        let mut state = self.inner.state();
        let of_relay = state.relays.entry(relay.as_str().to_owned()).or_default();
        of_relay.counting += 1;
        Counting {
            table: Arc::clone(&self.inner),
            relay: relay.clone(),
            before: of_relay.unwritten,
        }
    }

    /// From now on each new connection that the table lets through (`admit`) goes to the returned receiver once, and
    /// once more, as one that comes `back`, when its dial ends before TCP is up; for the role to write in the budgets
    /// that it shares with the other roles and the CLI. A dial that ends before the count (the dial guard refused an
    /// address, a lookup failed, the pause of the host, no live place) gives none. A later call replaces the receiver,
    /// whose channel then ends. The channel holds what the role has not taken yet: at most what the budgets let
    /// through. A receiver that is dropped ends the reports; the table still counts.
    pub fn new_connections(&self) -> mpsc::UnboundedReceiver<NewConnection> {
        let (to, from) = mpsc::unbounded_channel();
        self.inner.state().counted = Some(to);
        from
    }

    /// The open sockets of the process to relays of the host of `relay`, live and other together: the `host_sockets` of
    /// an `open` row.
    pub fn host_sockets(&self, relay: &RelayUrl) -> usize {
        self.inner
            .state()
            .host_sockets
            .get(relay.host())
            .map_or(0, |open| open.sockets)
    }

    /// The provider of the CDN range that holds `ip`, for the `cdn` field of an `open` row; `None` outside every range.
    pub fn cdn(&self, ip: IpAddr) -> Option<&str> {
        self.inner.cdn.provider(reached(ip))
    }

    /// The wall clock of the table, in Unix milliseconds: the clock of a relay's own wait in a refusal.
    pub(crate) fn unix_ms(&self) -> i64 {
        self.inner.clock.unix_ms()
    }

    /// Ends when the monotonic clock of the table has moved by `wait`.
    pub(crate) async fn sleep(&self, wait: Duration) {
        self.inner.clock.sleep(wait).await;
    }

    /// The counters of the process, for the actors: the table is the one handle that every actor holds.
    pub(crate) fn metrics(&self) -> &NetMetrics {
        &self.inner.metrics
    }

    /// One connection open to `ip` now, or the wait until the address and the global pace have room, for the tests of the
    /// limits: it asks for no turn.
    #[cfg(feature = "testkit")]
    pub fn try_open(&self, ip: IpAddr) -> Result<(), Duration> {
        let mut state = self.inner.state();
        let now = self.inner.clock.now();
        state.address_room(now, Some(ip))?;
        state.take_open(now, Some(ip))
    }

    /// Waits until `ip`, an address of `relay`, has room for one more open and the turn of the relay in the global pace
    /// has come (`order`), and counts it. At a host of the user the address has no limit.
    pub async fn open(&self, relay: &RelayUrl, ip: IpAddr, kind: Kind) {
        let ip = (!self.is_own_host(relay)).then_some(ip);
        self.open_in_turn(relay, ip, kind).await;
    }

    /// `open` for a connection through a proxy, whose address at the relay's end is not known: the global pace alone.
    pub(crate) async fn open_proxied(&self, relay: &RelayUrl, kind: Kind) {
        self.open_in_turn(relay, None, kind).await;
    }

    /// Whether an open of `relay` waits for its turn in the pace now.
    pub fn in_line(&self, relay: &RelayUrl) -> bool {
        let state = self.inner.state();
        let mut waiting = state.turns.waiting.values();
        waiting.any(|w| w.relay == relay.as_str())
    }

    async fn open_in_turn(&self, relay: &RelayUrl, ip: Option<IpAddr>, kind: Kind) {
        let what = match kind {
            _ if self.ahead => For::Probe,
            Kind::Live => For::Live,
            Kind::Other => For::Other,
        };
        let turn = {
            let turns = &mut self.inner.state().turns;
            turns.next += 1;
            let place = turns.order.get(relay.as_str()).copied();
            Turn {
                table: self,
                relay,
                key: (what, place.unwrap_or(usize::MAX), turns.next),
                head: Arc::default(),
            }
        };
        while let Err(wait) = turn.take(ip) {
            tokio::select! {
                () = self.inner.clock.sleep(wait) => {}
                () = turn.head.notified() => {}
            }
        }
    }

    /// `place` alone, for the tests of the caps.
    #[cfg(feature = "testkit")]
    pub fn socket(&self, ip: IpAddr, kind: Kind) -> Option<SocketSlot> {
        self.place(&mut self.inner.state(), ip, kind)
    }

    /// A socket place on `ip`, or `None` when the address holds its cap of that kind. A shared CDN address has no
    /// cap.
    fn place(&self, state: &mut State, ip: IpAddr, kind: Kind) -> Option<SocketSlot> {
        let ip = reached(ip);
        if self.cdn(ip).is_some() {
            return Some(self.uncapped());
        }
        let cap = state.cap(kind);
        let held = state.sockets.entry((ip, kind)).or_default();
        if *held >= cap {
            return None;
        }
        *held += 1;
        Some(SocketSlot {
            table: Arc::clone(&self.inner),
            counted: Some((ip, kind)),
            host: None,
            dial: None,
        })
    }

    /// A place that no cap counts.
    fn uncapped(&self) -> SocketSlot {
        SocketSlot {
            table: Arc::clone(&self.inner),
            counted: None,
            host: None,
            dial: None,
        }
    }

    /// `step` once, with no wait and no place kept, for the tests of the limits: a dial that reached its relay.
    #[cfg(feature = "testkit")]
    pub fn try_admit(
        &self,
        relay: &RelayUrl,
        addrs: &[SocketAddr],
        kind: Kind,
    ) -> Result<Vec<(SocketAddr, SocketSlot)>, Option<Duration>> {
        self.step(
            relay,
            Some(addrs),
            kind,
            &mut Waiter::Other(&mut Wants::Nothing),
        )
        .map(|places| {
            places.slots.iter().for_each(|(_, slot)| slot.reached());
            places.slots
        })
    }

    /// Waits until `step` gives its answer. A live connection that waits on the host count alone keeps a place of that
    /// count from the other connections of its host: it goes before them. A live connection waits for the end of the
    /// refusal pause of its host; any other ends with the pause (`Err`) when the pause runs at the call or begins
    /// during the wait: its request cannot go out in the pause. A connection that is not live (the history socket of an
    /// actor; in the census, its dials) counts its relay in `holding` while it waits on the budget of its relay or of
    /// its host, and its relay is at `Reach::Wait` then and while it waits for a place on an address; a live one has a
    /// time in `spent_until`. A wait for the budget ends when a connection comes back: by itself, from a dial that
    /// reached nothing, or in what the role read (`told`).
    pub async fn admit(
        &self,
        relay: &RelayUrl,
        addrs: &[SocketAddr],
        kind: Kind,
    ) -> Result<Vec<(SocketAddr, SocketSlot)>, Pause> {
        Ok(self.admitted(relay, Some(addrs), kind).await?.slots)
    }

    /// `admit` for a connection through a proxy: the address of the relay is not known, so no cap of an address holds
    /// and a live connection always has a place. The counts and the pause of the host hold as for every relay.
    pub(crate) async fn admit_proxied(
        &self,
        relay: &RelayUrl,
        kind: Kind,
    ) -> Result<SocketSlot, Pause> {
        let places = self.admitted(relay, None, kind).await?;
        let mut slot = self.uncapped();
        slot.dial = places.dial;
        Ok(slot)
    }

    /// `admit`, or with no `addrs` the wait of `admit_proxied`, which gives no place.
    async fn admitted(
        &self,
        relay: &RelayUrl,
        addrs: Option<&[SocketAddr]>,
        kind: Kind,
    ) -> Result<Places, Pause> {
        let mut waiter = LiveWaiting {
            table: self,
            host: relay.host(),
            keeps: false,
        };
        let (mut held, mut undialled) = (None, None);
        self.wait(|| {
            if let (Kind::Other, Some(pause)) = (kind, self.paused(relay)) {
                return Ok(Err(pause));
            }
            let mut wants = Wants::Nothing;
            let (mut role, of): (_, fn(&mut State) -> &mut Waits) = match kind {
                Kind::Live => (Waiter::Live(&mut waiter.keeps, &mut wants), |s| {
                    &mut s.spent
                }),
                Kind::Other => (Waiter::Other(&mut wants), |s| &mut s.holding),
            };
            let answer = self.step(relay, addrs, kind, &mut role);
            self.hold_while(wants == Wants::Budget, &mut held, relay, of);
            let waits = kind == Kind::Other && wants != Wants::Nothing;
            self.hold_while(waits, &mut undialled, relay, |s| &mut s.undialled);
            answer.map(Ok)
        })
        .await
    }

    /// The places and the new connection of one dial of `relay` to `addrs`, in one step, or the wait. Nothing is
    /// held or counted while it waits, so a relay or host at its limit makes no other relay or host wait. In order:
    /// no place on any address for `Kind::Live` gives no places (the relay goes to `revisit`); then the refusal pause
    /// of the host, the budget of the relay and that of the host, each with the connections of the other roles (`told`),
    /// a spent one until the next connection comes back; then a place on each address that
    /// has one, and for `Kind::Other` one in the pool of the history sockets: with none it waits, and a socket with no
    /// work closes for it (`Pool`). A connection that
    /// is not live leaves the places of the live connections that wait on the budget of the host; `Pool::leaves` says
    /// what else each leaves. With no `addrs` there is no address to have a place on, and the answer has no slot
    /// (`admit_proxied`). The connection goes to `new_connections` in the step that counts it, so it goes there once.
    fn step(
        &self,
        relay: &RelayUrl,
        addrs: Option<&[SocketAddr]>,
        kind: Kind,
        waiter: &mut Waiter<'_>,
    ) -> Result<Places, Option<Duration>> {
        let (now, unix_ms) = (self.inner.clock.now(), self.inner.clock.unix_ms());
        let mut guard = self.inner.state();
        let state = &mut *guard;
        let (cap, own) = (state.cap(kind), state.own.hold(relay));
        let room = |ip: IpAddr| {
            let ip = reached(ip);
            own || self.cdn(ip).is_some()
                || state.sockets.get(&(ip, kind)).copied().unwrap_or(0) < cap
        };
        let no_place = addrs.is_some_and(|addrs| !addrs.iter().any(|a| room(a.ip())));
        state.sweep(unix_ms, &self.inner.metrics);
        state.forget(now, unix_ms, &self.inner.metrics);
        let host = state.hosts.entry(relay.host().to_owned()).or_default();
        if kind == Kind::Live && no_place {
            waiter.keep(host, false, &self.inner.room);
            return Ok(Places::default());
        }
        if let Some(wait) = host.paused_for(unix_ms) {
            waiter.keep(host, false, &self.inner.room);
            return Err(Some(wait));
        }
        let millis = |ms: i64| Duration::from_millis(ms.unsigned_abs());
        let full_ms = state.relays.get(relay.as_str()).map_or(0, |b| b.full_ms);
        let (of_relay, of_host) = state.pool.leaves(kind);
        if let Err(wait) = RELAY_CONNS.room(full_ms, unix_ms, of_relay) {
            waiter.keep(host, false, &self.inner.room);
            waiter.wants(Wants::Budget);
            return Err(Some(millis(wait)));
        }
        let waiting = match kind {
            Kind::Live => 0,
            Kind::Other => host.live_waiting,
        };
        let kept = waiting.max(of_host);
        if let Err(wait) = host_room(own, host.connections.full_ms, unix_ms, kept) {
            // Only here does a live connection wait on the host alone: here it keeps its place.
            waiter.keep(host, true, &self.inner.room);
            waiter.wants(Wants::Budget);
            return Err(Some(millis(wait)));
        }
        if no_place {
            let here = |ip: IpAddr| {
                addrs
                    .iter()
                    .flat_map(|a| a.iter())
                    .any(|a| reached(a.ip()) == ip)
            };
            state.pool.free(1, |s| s.at.is_some_and(here));
            waiter.wants(Wants::Address);
            return Err(None);
        }
        if kind == Kind::Other {
            let lacks = state.pool.lacks(1);
            if lacks > 0 {
                state.pool.free(lacks, |_| true);
                return Err(None);
            }
            state.pool.held += 1;
            state.pool.since.insert(relay.as_str().to_owned(), now);
        }
        waiter.keep(host, false, &self.inner.room);
        state.changed(relay, unix_ms, false);
        self.inner.metrics.connections_opened.inc();
        let dial = Arc::new(Counted {
            table: Arc::clone(&self.inner),
            relay: relay.clone(),
            pooled: kind == Kind::Other,
            reached: AtomicBool::new(false),
        });
        // Every check is done: no place made here drops while the lock is held.
        let slots = addrs
            .unwrap_or_default()
            .iter()
            .filter_map(|a| {
                let mut slot = match own {
                    true => self.uncapped(),
                    false => self.place(state, a.ip(), kind)?,
                };
                slot.dial = Some(Arc::clone(&dial));
                Some((*a, slot))
            })
            .collect();
        Ok(Places {
            slots,
            dial: Some(dial),
        })
    }

    // The calls on a host take the `RelayUrl`, never a host text: a name in another spelling would be a second host
    // with a budget of its own, and `admit` would not see its pause.

    /// A successful request to `relay`: the run of refusals of its host ends once the host has also been quiet for the
    /// wait of its last pause (`Host::run_wait_s`). A pause that runs stays.
    pub fn on_success(&self, relay: &RelayUrl) {
        let unix_ms = self.inner.clock.unix_ms();
        let mut state = self.inner.state();
        state.host(relay, unix_ms, &self.inner.metrics).answered = true;
    }

    /// Sets the refusal pause of the host of `relay`: nothing new goes to that host before `pause.until_ms`, whatever
    /// budget is left. The pause comes from another role, which counts a run of refusals of its own: its wait can raise
    /// the wait of the run here and never lowers it.
    pub fn pause(&self, relay: &RelayUrl, mut pause: Pause) {
        let unix_ms = self.inner.clock.unix_ms();
        let mut state = self.inner.state();
        let run = state
            .host(relay, unix_ms, &self.inner.metrics)
            .run_wait_s(unix_ms);
        pause.wait_s = pause.wait_s.max(run);
        let moved = state.set_pause(relay, pause, unix_ms, &self.inner.metrics);
        drop(state);
        if moved {
            self.inner.room.notify_waiters();
        }
    }

    /// Ends the run of refusals of the host of `relay` with its pause, whatever is left of it: the next refusal of the
    /// host waits its first wait. The one end with no quiet time: the first answer that is no 403 after the 403 rule,
    /// which the caller knows from the rounds of the relay.
    pub fn end_refusals(&self, relay: &RelayUrl) {
        let unix_ms = self.inner.clock.unix_ms();
        let metrics = &self.inner.metrics;
        let mut state = self.inner.state();
        let host = state.host(relay, unix_ms, metrics);
        host.pause = None;
        if std::mem::take(&mut host.counted) {
            metrics.hosts_paused.dec();
        }
        drop(state);
        self.inner.room.notify_waiters();
    }

    /// The refusal pause of the host of `relay`, while it runs.
    pub fn paused(&self, relay: &RelayUrl) -> Option<Pause> {
        let unix_ms = self.inner.clock.unix_ms();
        let mut state = self.inner.state();
        state.sweep(unix_ms, &self.inner.metrics);
        // Most are asked of a host that has none: no entry for them.
        let host = state.hosts.get(relay.host())?;
        host.paused_for(unix_ms).and(host.pause)
    }

    /// Whether a history request of `relay` waits for its host now: for the request ceiling of the host
    /// (`history_request`), or in the dial of its socket for a new connection of the budget of the relay or of the host
    /// (`admit`). The input of the bottleneck rule, step 3; the refusal pause is not in it: `paused` tells it. The
    /// table does not know the hold of collect, so a relay that collect holds can count here: a reader of the
    /// bottleneck rule reads `Status::host_wait` (`Handle::status`), which is this without such relays.
    pub fn holding(&self, relay: &RelayUrl) -> bool {
        self.inner.state().holding.contains_key(relay.as_str())
    }

    /// Whether that wait is one of the dial: the relay or its host has no new connection left.
    pub fn dial_waits(&self, relay: &RelayUrl) -> bool {
        let state = self.inner.state();
        let name = relay.as_str();
        state.holding.contains_key(name) && state.undialled.contains_key(name)
    }

    /// When the live dial of `relay` that waits for a new connection of the budget of the relay or of its host can go,
    /// in Unix milliseconds; `None`: no such dial waits.
    pub fn spent_until(&self, relay: &RelayUrl) -> Option<i64> {
        let unix_ms = self.inner.clock.unix_ms();
        let state = self.inner.state();
        if !state.spent.contains_key(relay.as_str()) {
            return None;
        }
        let kept = state.pool.leaves(Kind::Live);
        let of_relay = state.relays.get(relay.as_str()).map_or(0, |b| b.full_ms);
        let of_host = state.hosts.get(relay.host());
        let of_host = of_host.map_or(0, |h| h.connections.full_ms);
        let waits = [
            RELAY_CONNS.room(of_relay, unix_ms, kept.0),
            host_room(state.own.hold(relay), of_host, unix_ms, kept.1),
        ];
        let wait = waits.iter().filter_map(|w| w.err()).max();
        Some(unix_ms.saturating_add(wait.unwrap_or(0)))
    }

    /// `relay` counts in the waits `of` through `held` while `waits`, and from the first try only once. Called after a
    /// try, with the lock of the state free.
    fn hold_while(
        &self,
        waits: bool,
        held: &mut Option<Holding>,
        relay: &RelayUrl,
        of: fn(&mut State) -> &mut Waits,
    ) {
        match (waits, held.is_some()) {
            (true, false) => {
                let name = relay.as_str().to_owned();
                *of(&mut self.inner.state()).entry(name.clone()).or_default() += 1;
                *held = Some(Holding {
                    table: Arc::clone(&self.inner),
                    relay: name,
                    of,
                });
            }
            (false, true) => *held = None,
            _ => {}
        }
    }

    /// Runs `attempt` until it gives a value; between tries it sleeps for the wait it names, or until a place
    /// returns or a pause begins (`Inner::room`). The notification is armed before each try, so a place that returns
    /// during the try is not missed.
    async fn wait<T>(&self, mut attempt: impl FnMut() -> Result<T, Option<Duration>>) -> T {
        loop {
            let mut returned = pin!(self.inner.room.notified());
            returned.as_mut().enable();
            match attempt() {
                Ok(value) => return value,
                Err(Some(wait)) => {
                    tokio::select! {
                        () = self.inner.clock.sleep(wait) => {}
                        () = returned => {}
                    }
                }
                Err(None) => returned.await,
            }
        }
    }
}

/// The places of one dial: a slot on each address that has room, and the dial that they share, `None` with no place.
#[derive(Default)]
struct Places {
    slots: Vec<(SocketAddr, SocketSlot)>,
    dial: Option<Arc<Counted>>,
}

/// What a try of `step` waits for beside the refusal pause and the pool.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Wants {
    Nothing,
    /// A new connection of the budget of the relay or of its host.
    Budget,
    /// A place on an address.
    Address,
}

/// Whether a try of `step` is the wait of a live connection, which keeps a place of its host while it waits on the
/// host alone, or any other try; and what it waits for.
enum Waiter<'a> {
    Live(&'a mut bool, &'a mut Wants),
    Other(&'a mut Wants),
}

impl Waiter<'_> {
    fn wants(&mut self, what: Wants) {
        let (Waiter::Live(_, wants) | Waiter::Other(wants)) = self;
        **wants = what;
    }

    /// Sets whether this live connection keeps a place of `host`. A place it gives back wakes the waiting others.
    fn keep(&mut self, host: &mut Host, keeps: bool, room: &Notify) {
        let Waiter::Live(kept, _) = self else { return };
        if **kept == keeps {
            return;
        }
        **kept = keeps;
        if keeps {
            host.live_waiting += 1;
        } else {
            host.live_waiting = host.live_waiting.saturating_sub(1);
            room.notify_waiters();
        }
    }
}

/// The wait of one live connection in `admit`: a place it keeps on its host returns when the wait ends or drops.
struct LiveWaiting<'a> {
    table: &'a Table,
    host: &'a str,
    keeps: bool,
}

impl Drop for LiveWaiting<'_> {
    fn drop(&mut self) {
        if !self.keeps {
            return;
        }
        if let Some(host) = self.table.inner.state().hosts.get_mut(self.host) {
            host.live_waiting = host.live_waiting.saturating_sub(1);
        }
        self.table.inner.room.notify_waiters();
    }
}

/// The file `config/cdn-ranges.txt` of the build, copied by `build.rs` after `cdn::shipped_text` parsed it; empty
/// when the build had none.
const SHIPPED_CDN: &str = include_str!(concat!(env!("OUT_DIR"), "/cdn-ranges.txt"));

impl CdnRanges {
    /// The ranges that this build ships.
    #[allow(
        clippy::expect_used,
        reason = "build.rs parsed this text with the same code, or the build failed"
    )]
    pub fn shipped() -> Self {
        Self::parse(SHIPPED_CDN).expect("build.rs parsed config/cdn-ranges.txt")
    }
}

#[cfg(test)]
mod tests;
