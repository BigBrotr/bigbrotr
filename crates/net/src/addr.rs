//! The per-address table and the per-host budget (docs/spec/collect.md#limits): one `Table` per process, shared by
//! every actor and by `dial`. It bounds the opens and the sockets on one resolved address, and the new connections,
//! the requests and the refusal pause of one host; it spaces the opens of the process by the gap of its pace. A limit
//! that is reached makes only that address or host wait; the pace makes each open wait for its turn, in the order of the
//! relays (`Table::order`). The history
//! sockets of collect also share a pool (`Table::history_pool`), which bounds what the process holds open, and leave
//! live its part of the new connections (`LIVE_PER_RELAY`, `LIVE_PER_HOST`). Each role dials on the table of its own
//! process, which holds it to its part of the other sockets of an address and of the requests of a host
//! (`Part`): the parts of collect and of the census add up to the totals of the installation.
//!
//! On a host of the user (`Table::own_hosts`) no limit of the host and of its address holds, and what goes there counts
//! for no other host at that address: the budget of the relay, the pace of the process and the pause after a
//! refusal stay.
//!
//! The opens, the requests and the pace count on sliding windows of the monotonic clock: a limit of `n` in a span
//! holds for every span, not only for aligned ones. The new connections of a relay and of a host have budgets that
//! refill (`core::pace::Conns`) and that the roles and the CLI share in PostgreSQL: the role tells the table what it
//! read there (`Table::told`), and writes there each new connection that the table lets through and each that comes back
//! (`Table::new_connections`). With neither, the table is the budget of its process alone.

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
use bigbrotr_core::pace::{Conns, HOST_CONNS, OwnHosts, Pace, RELAY_CONNS};
use bigbrotr_core::path::{Opens, Path};
use bigbrotr_core::refusal::{Pause, Refusal};
use bigbrotr_core::url::{Network, RelayUrl, reached};
use tokio::sync::{Notify, mpsc};

use crate::dial::{DialError, Outcomes, Tcp};
use crate::metrics::{AnswerLabel, NetMetrics};
use crate::way::Way;

mod cdn;
pub use cdn::{CdnError, CdnRanges};

/// Connection opens per address, in any second, live and other together.
pub const OPENS_PER_SECOND: usize = 4;
/// The default of the key `[resources] new_connections_per_second`, which `config` owns: the new connections
/// a second of the whole host. Each process that dials relays paces its table at its part of the key, as a gap
/// between two opens (`Table::pace`; docs/spec/config.md#resources). A start value, no limit measured on any path
/// (`DECISIONS.md`, the row of the key).
pub const NEW_CONNECTIONS_PER_SECOND: u32 = 20;
/// Live sockets of collect per address; the relays beyond get socket state `revisit`.
pub const LIVE_SOCKETS: usize = 32;
/// History, audit and body fetch sockets of collect per address.
pub const OTHER_SOCKETS: usize = 12;
/// Requests of collect per host in any minute, before the first answer of the host.
pub const REQUESTS_PER_MINUTE: u32 = 18;
/// The most that the pace of a host grows to.
pub const REQUESTS_PER_MINUTE_MAX: u32 = 60;
/// New connections of the budget of a relay, all roles and the CLI together: one comes back each 5 min.
pub const CONNECTIONS_PER_RELAY: usize = RELAY_CONNS.size;
/// New connections of the budget of a host, over all its relays, all roles and the CLI together: one comes back each
/// minute.
pub const CONNECTIONS_PER_HOST: usize = HOST_CONNS.size;
/// The part of live in the budget of a relay: a history socket of collect opens only while it leaves this many, so a
/// live socket that drops has them (docs/spec/collect.md#limits, "The part of live").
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

/// The part of one role in the limits that collect and the census share (docs/spec/collect.md#limits, the census
/// column; docs/spec/census.md#pace, rules 2 to 4): the `Kind::Other` sockets of an address, the requests of a host in
/// any minute, and what a refusal does to them. A table holds the part of collect until `Table::part` sets another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part {
    /// The cap of `Kind::Other` sockets on an address outside the CDN ranges.
    pub other_sockets: usize,
    /// The requests of a host in any minute: the first pace of a part that `learns`.
    pub requests_per_minute: u32,
    /// The most that the pace grows to.
    pub requests_per_minute_max: u32,
    /// The pace of each host follows its answers (`Pace`; collect). Else it stays, and a refusal gives the host only its
    /// pause (the census).
    pub learns: bool,
}

impl Part {
    /// The part of the census: 4 check sockets on an address, and 2 requests to a host in any minute, whatever it answers.
    pub const CENSUS: Part = Part {
        other_sockets: 4,
        requests_per_minute: 2,
        requests_per_minute_max: 2,
        learns: false,
    };
}

impl Default for Part {
    /// The part of collect: `OTHER_SOCKETS`, and a pace that starts at `REQUESTS_PER_MINUTE`.
    fn default() -> Self {
        Self {
            other_sockets: OTHER_SOCKETS,
            requests_per_minute: REQUESTS_PER_MINUTE,
            requests_per_minute_max: REQUESTS_PER_MINUTE_MAX,
            learns: true,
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
        *self
            .table
            .state()
            .host_sockets
            .entry(host.clone())
            .or_default() += 1;
        self.host = Some(host);
    }
}

impl Drop for SocketSlot {
    fn drop(&mut self) {
        if let Some(host) = self.host.take() {
            let mut state = self.table.state();
            if let Some(held) = state.host_sockets.get_mut(&host) {
                *held = held.saturating_sub(1);
                if *held == 0 {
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

/// The history sockets of the process: at most `max` hold a place, open or in their dial, and the ones with no work
/// give theirs when another relay needs it, the one idle longest first (docs/spec/collect.md#limits).
#[derive(Default)]
struct Pool {
    /// `None`: a process with no history pool, as the census and the CLI. Nothing bounds its sockets, and live has no
    /// part in its new connections.
    max: Option<usize>,
    held: usize,
    /// When the socket of each relay took its place, on the monotonic clock: a relay has one history socket.
    since: HashMap<String, Duration>,
    /// The sockets that were asked to close and still hold their place.
    closing: usize,
    /// The sockets with no work that nobody asked to close, by the order in which they became idle.
    idle: BTreeMap<u64, Arc<Notify>>,
    /// The number of the next idle socket.
    next: u64,
}

impl Pool {
    fn full(&self) -> bool {
        self.max.is_some_and(|max| self.held >= max)
    }

    /// What a dial of `kind` leaves in the budgets of its relay and of its host. Only collect has a pool.
    fn leaves(&self, kind: Kind) -> (usize, usize) {
        match (kind, self.max) {
            (_, None) => (0, 0),
            (Kind::Live, Some(_)) => (0, CENSUS_PER_HOST),
            (Kind::Other, Some(_)) => (LIVE_PER_RELAY, LIVE_PER_HOST),
        }
    }

    /// Asks as many idle sockets to close as the pool needs for `more` places.
    fn free(&mut self, more: usize) {
        let Some(max) = self.max else { return };
        while self.held.saturating_sub(self.closing).saturating_add(more) > max
            && let Some((_, close)) = self.idle.pop_first()
        {
            self.closing += 1;
            close.notify_one();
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
        if state.pool.idle.remove(&self.n).is_some() {
            return;
        }
        state.pool.closing = state.pool.closing.saturating_sub(1);
        state.pool.free(0);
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

/// Room for one request to a host under its ceiling: the actor sends a request only with one. The request is
/// counted when the slot is given.
#[must_use = "a request goes out only with its slot"]
#[derive(Debug)]
pub struct RequestSlot {
    _given: (),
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
/// shares with the other roles and the CLI (docs/spec/collect.md#limits).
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
    requests: Window,
    connections: Bucket,
    /// `None`: that of the part of the table (`Part::requests_per_minute`).
    pace: Option<Pace>,
    /// The complete answers since the pace changed.
    complete: u32,
    /// The pace changed since the role took it (`Table::paces`).
    unwritten: bool,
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
    fn pace(&self, part: Part) -> Pace {
        self.pace.unwrap_or(Pace {
            per_minute: part.requests_per_minute,
            refused: None,
        })
    }

    fn set_pace(&mut self, pace: Pace) {
        (self.pace, self.complete, self.unwritten) = (Some(pace), 0, true);
    }

    /// A complete answer: the pace grows (`Pace::grown`) after as many as it has requests a minute, while they fill it. One
    /// that the requests do not reach is not tried, so it says nothing.
    fn answered(&mut self, now: Duration, unix_ms: i64, part: Part, own: bool) {
        self.answered = true;
        if !part.learns {
            return;
        }
        self.complete = self.complete.saturating_add(1);
        let pace = self.pace(part);
        let full = usize::try_from(pace.per_minute).unwrap_or(usize::MAX);
        if self.complete >= pace.per_minute
            && self.requests.room(now, MINUTE, full).is_err()
            && let Some(pace) = pace.grown(unix_ms, part.requests_per_minute_max, own)
        {
            self.set_pace(pace);
        }
    }

    /// A refusal: the pace halves, under a part that learns.
    fn halve(&mut self, unix_ms: i64, part: Part) {
        if part.learns {
            self.set_pace(self.pace(part).halved(unix_ms));
        }
    }

    /// The wait that a refusal at `unix_ms`, with no pause running, doubles; 0: it starts a new run. A run ends when a
    /// request succeeded since its last pause began and the wait of that pause has passed after it with no refusal
    /// (docs/spec/collect.md#backoff).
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
            && self.requests.is_empty(now, MINUTE)
            && self.paused_for(unix_ms).is_none()
            && self.run_wait_s(unix_ms) == 0
            && !self.counted
            && self.pace.is_none()
            && self.complete == 0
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
    /// The open sockets of each host, live and other together (`Table::host_sockets`).
    host_sockets: HashMap<String, usize>,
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

/// The new connections that can go now to a host whose budget is back at `full_ms`, beside `kept`, or the wait. A host of the
/// user (`own`) has no budget of its own (docs/spec/collect.md#own-hosts): what goes there counts, and nobody asks.
fn host_room(own: bool, full_ms: i64, unix_ms: i64, kept: usize) -> Result<usize, i64> {
    match own {
        true => Ok(usize::MAX),
        false => HOST_CONNS.room(full_ms, unix_ms, kept),
    }
}

impl State {
    fn has_way(&self, relay: &RelayUrl) -> bool {
        let mark = self.key.hash_one(relay.as_str());
        self.probed.1 == Path::BrokenV4 && self.over_v6.contains_key(&mark)
    }

    /// Once a minute, with a dial: the entries that say nothing any more leave, so a stranger with a name for each of any
    /// number of hosts fills no map (docs/spec/security.md#held). What the pace of the opens does not bound has a bound of
    /// its own: of the runs of refusals and of the relays reached over IPv6 the oldest leave. The census reads the pause of
    /// a host in PostgreSQL too, and a relay with no way waits for the end of the break as any other.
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

/// Why `take_request` gave no request.
enum NoRequest {
    /// The refusal pause of the host runs.
    Paused(Pause),
    /// The ceiling of the host is full for this long.
    Full(Duration),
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

    /// From now on each connection open over every address of the table starts at least `gap` after the open
    /// before, beside the limit of each address: a start that dials thousands of relays at once opens no burst, and
    /// a part of the key under one open a second holds. Each role passes the gap of its part of
    /// `[resources] new_connections_per_second` (docs/spec/config.md#resources). A gap of zero, like a table never
    /// paced, has no global pace. An open that waits for its turn holds none: a cancelled one frees it.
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

    /// What the dials of the process did since its start, for the pace that the census learns
    /// (docs/spec/collect.md#learned-pace). Its `live` is 0: the table does not know which sockets are connected.
    pub fn opens(&self) -> Opens {
        self.inner.state().done
    }

    /// What the last probe of the census said of the path that the new connections take, with its time; `None`: it
    /// passed. While the path is broken no relay is judged by a dial that fails, and one relay at a time tries it, until a
    /// dial or a later probe passes (docs/spec/collect.md#own-fault). A probe that the table knows already changes
    /// nothing.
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
    /// before its first dial (docs/spec/census.md#pace, rules 2 and 3). The places and the requests already given
    /// stay: under a lower cap an address gives no new place until its sockets are under it. A higher cap wakes the
    /// dials that wait for a place.
    pub fn part(&self, part: Part) {
        self.inner.state().part = part;
        self.inner.room.notify_waiters();
    }

    /// From now on the limits of a host and of its address hold for no host of `own` (docs/spec/collect.md#own-hosts).
    pub fn own_hosts(&self, own: OwnHosts) {
        self.inner.state().own = own;
        self.inner.room.notify_waiters();
    }

    /// Whether `relay` is on a host of the user.
    pub fn is_own_host(&self, relay: &RelayUrl) -> bool {
        self.inner.state().own.hold(relay)
    }

    /// From now on at most `sockets` history sockets (`Kind::Other`) are open or in their dial at one time: a dial over
    /// it waits for a place, and the socket idle longest closes for it. Under a lower bound the idle sockets over it
    /// close now, and the others when their work ends. A relay with a socket never waits for a second one, so work on
    /// fewer than `sockets` relays always goes on. These sockets also leave live its part of the new
    /// connections (`LIVE_PER_RELAY`, `LIVE_PER_HOST`). A table with no such call has neither bound.
    pub fn history_pool(&self, sockets: usize) {
        let mut state = self.inner.state();
        state.pool.max = Some(sockets);
        state.pool.free(0);
        drop(state);
        self.inner.room.notify_waiters();
    }

    /// The open history socket of the caller has no work from now on: it holds its place until the pool asks for it
    /// (`Idle::asked`).
    pub(crate) fn idle(&self) -> Idle {
        let close = Arc::new(Notify::new());
        let mut state = self.inner.state();
        let pool = &mut state.pool;
        let n = pool.next;
        pool.next += 1;
        pool.idle.insert(n, Arc::clone(&close));
        pool.free(0);
        let full = pool.full();
        drop(state);
        if full {
            self.inner.room.notify_waiters();
        }
        Idle {
            table: Arc::clone(&self.inner),
            n,
            close,
        }
    }

    /// How a history request to `relay` would go out now (docs/spec/collect.md#limits, "History sockets"). collect asks
    /// this before it gives a relay work: work that would wait here holds a session, a month or a request that another
    /// relay could use. The refusal pause is not in it: `paused` tells it.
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
        let waits = state.undialled.contains_key(name) || is_cut;
        let kind = Kind::Other;
        let (of_relay, part) = state.pool.leaves(kind);
        let full_ms = state.relays.get(name).map_or(0, |b| b.full_ms);
        if waits || RELAY_CONNS.room(full_ms, unix_ms, of_relay).is_err() {
            return Reach::Wait;
        }
        let host = state.hosts.get(relay.host());
        let kept = host.map_or(0, |h| h.live_waiting).max(part);
        let full_ms = host.map_or(0, |h| h.connections.full_ms);
        host_room(own, full_ms, unix_ms, kept).map_or(Reach::Wait, Reach::Dial)
    }

    /// The history sockets that hold a place of the pool now: open, or in their dial.
    pub fn history_sockets(&self) -> usize {
        self.inner.state().pool.held
    }

    /// The role read from PostgreSQL when every new connection of the budget of `relay` and of its host is back, in Unix
    /// milliseconds, those of all roles and the CLI together (docs/spec/collect.md#limits). It reads after it wrote what
    /// it calls `written`. A sooner time wakes the dials that wait for room.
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
    /// that it shares with the other roles and the CLI (docs/spec/collect.md#limits). A dial that ends before the count
    /// (the dial guard refused an address, a lookup failed, the pause of the host, no live place) gives none.
    /// A later call replaces the receiver, whose channel then ends. The channel holds what the role has not taken
    /// yet: at most what the budgets let through. A receiver that is dropped ends the reports; the table still counts.
    pub fn new_connections(&self) -> mpsc::UnboundedReceiver<NewConnection> {
        let (to, from) = mpsc::unbounded_channel();
        self.inner.state().counted = Some(to);
        from
    }

    /// The open sockets of the process to relays of the host of `relay`, live and other together: the `host_sockets`
    /// of an `open` row (docs/spec/census.md#check-result).
    pub fn host_sockets(&self, relay: &RelayUrl) -> usize {
        self.inner
            .state()
            .host_sockets
            .get(relay.host())
            .copied()
            .unwrap_or(0)
    }

    /// The provider of the CDN range that holds `ip`, for the `cdn` field of an `open` row
    /// (docs/spec/census.md#check-result); `None` outside every range.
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

    /// Waits until `step` gives its answer. A live connection that waits on the host count alone keeps a place of
    /// that count from the other connections of its host: it goes before them. A live connection waits for the end
    /// of the refusal pause of its host; any other ends with the pause (`Err`) when the pause runs at the call or
    /// begins during the wait: its request cannot go out in the pause (docs/spec/collect.md#backoff, rule 3). A
    /// connection that is not live (the history socket of an actor; in the census, its dials) counts its relay in
    /// `holding` while it waits on the budget of its relay or of its host, and its relay is at `Reach::Wait` then and
    /// while it waits for a place on an address; a live one has a time in `spent_until`. A wait for the budget ends when
    /// a connection comes back: by itself, from a dial that reached nothing, or in what the role read (`told`).
    pub async fn admit(
        &self,
        relay: &RelayUrl,
        addrs: &[SocketAddr],
        kind: Kind,
    ) -> Result<Vec<(SocketAddr, SocketSlot)>, Pause> {
        Ok(self.admitted(relay, Some(addrs), kind).await?.slots)
    }

    /// `admit` for a connection through a proxy: the address of the relay is not known, so no cap of an address holds
    /// and a live connection always has a place. The counts and the pause of the host hold as for every relay
    /// (docs/spec/collect.md#limits).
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
    /// has one (none for `Kind::Other`: the wait for a returned place), and for `Kind::Other` one in the pool of the
    /// history sockets (`history_pool`): a full one asks its longest idle socket to close, and waits. A connection that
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
            waiter.wants(Wants::Address);
            return Err(None);
        }
        if kind == Kind::Other {
            if state.pool.full() {
                state.pool.free(1);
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

    /// One request to `relay` now, or the wait, for the tests of the ceiling.
    #[cfg(feature = "testkit")]
    pub fn try_request(&self, relay: &RelayUrl) -> Result<RequestSlot, Duration> {
        self.take_request(relay).map_err(|no| match no {
            NoRequest::Paused(pause) => {
                let left = pause.until_ms.saturating_sub(self.inner.clock.unix_ms());
                Duration::from_millis(u64::try_from(left).unwrap_or(0))
            }
            NoRequest::Full(wait) => wait,
        })
    }

    /// Waits for room under the ceiling of the host of `relay`. Waiting for room is not silence
    /// (docs/spec/collect.md#req-walk, rule 6): the silence clock of the caller starts when the request goes out.
    /// `Err`: the pause of the host, when it runs at the call or begins during the wait: the request cannot go out
    /// (docs/spec/collect.md#backoff, rule 3).
    pub async fn request(&self, relay: &RelayUrl) -> Result<RequestSlot, Pause> {
        self.request_as(relay, false).await
    }

    /// `request` for a history request of an actor: while it waits for the ceiling, its relay counts in `holding`.
    pub(crate) async fn history_request(&self, relay: &RelayUrl) -> Result<RequestSlot, Pause> {
        self.request_as(relay, true).await
    }

    /// `request`; `history`: the wait for the ceiling counts the relay in `holding`.
    async fn request_as(&self, relay: &RelayUrl, history: bool) -> Result<RequestSlot, Pause> {
        let mut held = None;
        self.wait(|| {
            let answer = match self.take_request(relay) {
                Ok(slot) => Ok(Ok(slot)),
                Err(NoRequest::Paused(pause)) => Ok(Err(pause)),
                Err(NoRequest::Full(wait)) => Err(Some(wait)),
            };
            let waits = history && answer.is_err();
            self.hold_while(waits, &mut held, relay, |s| &mut s.holding);
            answer
        })
        .await
    }

    /// Waits until the ceiling of the host of `relay` has room for one request, and takes none; or until the pause
    /// of the host runs, which the next step of the caller meets. A dial that sends one request on its socket waits
    /// here before its open and takes its slot (`request`) after it, so the socket does not wait open and idle for
    /// the slot, which a relay or a proxy can close. Another request of the host can take the room in between: then
    /// `request` waits.
    pub async fn request_room(&self, relay: &RelayUrl) {
        self.requests_room_as(relay, 1, false).await;
    }

    /// As `request_room`, for `n` requests that go out together (`request_pair`).
    pub async fn requests_room(&self, relay: &RelayUrl, n: usize) {
        self.requests_room_as(relay, n, false).await;
    }

    /// `request_room` for a history request that waits for more than its host before it goes out: while it waits for
    /// the ceiling, its relay counts in `holding`.
    pub(crate) async fn history_request_room(&self, relay: &RelayUrl) {
        self.requests_room_as(relay, 1, true).await;
    }

    async fn requests_room_as(&self, relay: &RelayUrl, n: usize, history: bool) {
        let mut held = None;
        self.wait(|| {
            let answer = match self.room_for_requests(relay, n, false) {
                Ok(()) | Err(NoRequest::Paused(_)) => Ok(()),
                Err(NoRequest::Full(wait)) => Err(Some(wait)),
            };
            let waits = history && answer.is_err();
            self.hold_while(waits, &mut held, relay, |s| &mut s.holding);
            answer
        })
        .await;
    }

    /// As `request`, for two requests to the host of `relay` that go out at the same moment, as the two of a
    /// comparison of the alias test do (docs/spec/census.md#alias-test): both slots at once, or a wait for both.
    pub async fn request_pair(&self, relay: &RelayUrl) -> Result<[RequestSlot; 2], Pause> {
        self.wait(|| match self.room_for_requests(relay, 2, true) {
            Ok(()) => Ok(Ok([RequestSlot { _given: () }, RequestSlot { _given: () }])),
            Err(NoRequest::Paused(pause)) => Ok(Err(pause)),
            Err(NoRequest::Full(wait)) => Err(Some(wait)),
        })
        .await
    }

    fn take_request(&self, relay: &RelayUrl) -> Result<RequestSlot, NoRequest> {
        self.room_for_requests(relay, 1, true)
            .map(|()| RequestSlot { _given: () })
    }

    /// Room for `n` requests to `relay` under the ceiling of its host now, or why not; `take`: they count. A ceiling
    /// below `n` has room when nothing went out in the last minute. A host of the user has a ceiling only after a refusal,
    /// until its pace has grown back to the most or 24 h have passed.
    fn room_for_requests(&self, relay: &RelayUrl, n: usize, take: bool) -> Result<(), NoRequest> {
        let now = self.inner.clock.now();
        let unix_ms = self.inner.clock.unix_ms();
        let mut state = self.inner.state();
        let part = state.part;
        let own = state.own.hold(relay);
        let host = state.host(relay, unix_ms, &self.inner.metrics);
        if let (Some(_), Some(pause)) = (host.paused_for(unix_ms), host.pause) {
            return Err(NoRequest::Paused(pause));
        }
        let pace = host.pace(part);
        if own && !pace.is_held(unix_ms) {
            if take {
                self.inner
                    .metrics
                    .requests
                    .inc_by(u64::try_from(n).unwrap_or(u64::MAX));
            }
            return Ok(());
        }
        let cap = usize::try_from(pace.per_minute).unwrap_or(usize::MAX);
        host.requests
            .room(
                now,
                MINUTE,
                cap.saturating_sub(n.saturating_sub(1)).max(cap.min(1)),
            )
            .map_err(NoRequest::Full)?;
        if take {
            for _ in 0..n {
                host.requests.take(now);
                self.inner.metrics.requests.inc();
            }
        }
        Ok(())
    }

    /// The requests that the host of `relay` gets in any minute now.
    pub fn pace_of(&self, relay: &RelayUrl) -> u32 {
        let state = self.inner.state();
        let host = state.hosts.get(relay.host());
        host.map_or(state.part.requests_per_minute, |h| {
            h.pace(state.part).per_minute
        })
    }

    /// Whether a higher key gives the host of `relay` more pace: it has all of the configured one, so it showed no limit
    /// below, and that is under `largest`, the most that the key takes.
    pub fn held_by_key(&self, relay: &RelayUrl, largest: u32) -> bool {
        let most = self.inner.state().part.requests_per_minute_max;
        most < largest && self.pace_of(relay) >= most
    }

    /// The paces that changed since the last call, by the name of the host, for the role to keep.
    pub fn paces(&self) -> Vec<(String, Pace)> {
        let mut state = self.inner.state();
        let hosts = state.hosts.iter_mut().filter(|(_, h)| h.unwritten);
        hosts
            .filter_map(|(name, h)| {
                h.unwritten = false;
                Some((name.clone(), h.pace?))
            })
            .collect()
    }

    /// The pace that an earlier process found of the host of `relay`, at most that of the part, whose key can be lower
    /// since; one that this process found stays.
    pub fn told_pace(&self, relay: &RelayUrl, pace: Pace) {
        let unix_ms = self.inner.clock.unix_ms();
        let mut state = self.inner.state();
        let most = state.part.requests_per_minute_max;
        let host = state.host(relay, unix_ms, &self.inner.metrics);
        host.pace.get_or_insert(Pace {
            per_minute: pace.per_minute.min(most),
            ..pace
        });
    }

    /// `relay` refused a request or a connection: the pace of its host halves, under a part that learns.
    pub fn on_refused(&self, relay: &RelayUrl) {
        let unix_ms = self.inner.clock.unix_ms();
        let mut state = self.inner.state();
        let part = state.part;
        state
            .host(relay, unix_ms, &self.inner.metrics)
            .halve(unix_ms, part);
    }

    /// `relay` answered `refusal` now, with its own wait `own_s` (docs/spec/collect.md#backoff): the pause of its
    /// host starts, or doubles in a run of refusals (`Pause::next`, `spread` as there), and the request rate of the
    /// host halves under a part that halves (`on_refused`). A refusal that comes while the pause of its host runs
    /// answers a request sent before the pause: it lengthens the pause to its own value at most, and neither doubles
    /// the pause nor halves the rate again, so the sessions of a host refused in one instant make one refusal. Every
    /// refusal counts in `bb_net_refused_total`. Returns the pause in force.
    pub fn refused(
        &self,
        relay: &RelayUrl,
        refusal: Refusal,
        own_s: Option<u32>,
        spread: i32,
    ) -> Pause {
        let unix_ms = self.inner.clock.unix_ms();
        let metrics = &self.inner.metrics;
        metrics
            .refused
            .get_or_create(&AnswerLabel::of(refusal))
            .inc();
        let mut state = self.inner.state();
        let part = state.part;
        let host = state.host(relay, unix_ms, metrics);
        let pause = match (host.paused_for(unix_ms), host.pause) {
            (Some(_), Some(running)) => {
                let own_ms = i64::from(refusal.obeyed_s(own_s)) * 1000;
                Pause {
                    until_ms: running.until_ms.max(unix_ms.saturating_add(own_ms)),
                    wait_s: running.wait_s,
                }
            }
            _ => {
                let prev = host.run_wait_s(unix_ms);
                host.halve(unix_ms, part);
                Pause::next(refusal, own_s, prev, unix_ms, spread)
            }
        };
        if state.set_pause(relay, pause, unix_ms, metrics) {
            self.inner.room.notify_waiters();
        }
        pause
    }

    /// A successful request to `relay` (docs/spec/collect.md#backoff): the run of refusals of its host ends once the
    /// host has also been quiet for the wait of its last pause (`Host::run_wait_s`). A pause that runs stays.
    pub fn on_success(&self, relay: &RelayUrl) {
        let (now, unix_ms) = (self.inner.clock.now(), self.inner.clock.unix_ms());
        let mut state = self.inner.state();
        let (part, own) = (state.part, state.own.hold(relay));
        state
            .host(relay, unix_ms, &self.inner.metrics)
            .answered(now, unix_ms, part, own);
    }

    /// Sets the refusal pause of the host of `relay`: nothing new goes to that host before `pause.until_ms`,
    /// whatever budget is left. The pause comes from another role, which counts a run of refusals of its own: its wait
    /// can raise the wait of the run here and never lowers it (docs/spec/collect.md#backoff).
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
    /// host waits its first wait. The one end with no quiet time: the first answer that is no 403 after the 403 rule
    /// (docs/spec/collect.md#backoff, rule 7), which the caller knows from the rounds of the relay.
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
    /// (`admit`). The input of the bottleneck rule, step 3 (docs/spec/flow.md#status); the refusal pause is not in
    /// it: `paused` tells it. The table does not know the hold of collect, so a relay that collect holds can count here:
    /// a reader of the bottleneck rule reads `Status::host_wait` (`Handle::status`), which is this without such relays.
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
mod tests {
    // clippy.toml allows unwrap in #[test] functions only; the clock below is test code too.
    #![allow(clippy::unwrap_used)]

    use bigbrotr_core::path::Tried;
    use bigbrotr_core::refusal::RateWord;

    use super::*;

    /// A clock that moves only when the test moves it.
    #[derive(Default)]
    struct Hand(Mutex<Duration>);

    impl Clock for Hand {
        fn now(&self) -> Duration {
            *self.0.lock().unwrap()
        }

        fn unix_ms(&self) -> i64 {
            1_796_083_200_000 + i64::try_from(self.now().as_millis()).unwrap()
        }

        fn sleep(&self, _wait: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(std::future::ready(()))
        }
    }

    impl Hand {
        fn advance(&self, by: Duration) {
            *self.0.lock().unwrap() += by;
        }
    }

    /// `n` relays on hosts and addresses of their own.
    fn others(n: u8) -> Vec<(RelayUrl, [SocketAddr; 1])> {
        (0..n)
            .map(|n| {
                let url = bigbrotr_core::url::canonical(&format!("wss://r{n}.example.com"));
                (url.unwrap(), [SocketAddr::from(([192, 0, 2, n], 443))])
            })
            .collect()
    }

    /// Property: the counts of the dials hold each turn, and the end of each race by family: a relay that refuses its
    /// port was reached, a family that the race did not try counts nothing, and neither does IPv6 with no route on this
    /// host. Source of truth: docs/spec/collect.md#learned-pace, "The counts", each case by hand.
    #[test]
    fn dials_are_counted() {
        let table = Table::new(Arc::new(Hand::default()), &NetMetrics::default());
        assert_eq!(table.opens(), Opens::default());
        for n in 0..3 {
            table.try_open(IpAddr::from([192, 0, 2, n])).unwrap();
        }
        let relay = &others(1)[0].0;
        let race = |v4, v6| table.raced(relay, Outcomes { v4, v6 });
        race(Some(Tcp::Ok), Some(Tcp::Timeout));
        race(Some(Tcp::NotTried), Some(Tcp::Ok));
        race(Some(Tcp::PortClosed), None);
        race(Some(Tcp::Timeout), Some(Tcp::Monitor));
        race(Some(Tcp::Unreachable), Some(Tcp::Unreachable));
        race(Some(Tcp::Monitor), None);
        for failed in [
            None,
            Some(DialError::Timeout),
            Some(DialError::Dns(crate::dial::Dns::NoName)),
        ] {
            table.fresh(relay, failed);
        }
        let tor = format!("ws://{}d.onion", "c".repeat(55));
        table.fresh(&bigbrotr_core::url::canonical(&tor).unwrap(), None);
        let tried = |asked, passed| Tried { asked, passed };
        let want = Opens {
            turns: 3,
            v4: tried(5, 2),
            v6: tried(3, 1),
            fresh: tried(2, 1),
            live: 0,
        };
        assert_eq!(table.opens(), want);
    }

    /// Property: on a host that reaches relays over IPv6 and never one over IPv4, a relay that has IPv4 alone counts
    /// nowhere; with no relay reached, or after one was over IPv4, the missing route is a failed dial. Source of truth:
    /// docs/spec/collect.md#learned-pace, "The counts", the cases by hand.
    #[test]
    fn a_host_with_ipv6_alone() {
        let table = Table::new(Arc::new(Hand::default()), &NetMetrics::default());
        let relays: Vec<RelayUrl> = others(3).into_iter().map(|(url, _)| url).collect();
        let tried = |asked, passed| Tried { asked, passed };
        let dial = |relay: usize, v4, v6, failed| {
            table.raced(&relays[relay], Outcomes { v4, v6 });
            table.fresh(&relays[relay], failed);
            let opens = table.opens();
            (opens.v4, opens.v6, opens.fresh)
        };
        let (no_route, monitor) = (Some(Tcp::Monitor), Some(DialError::Monitor));
        let down = dial(0, no_route, None, monitor);
        assert_eq!(down, (tried(1, 0), tried(0, 0), tried(1, 0)));
        let over_v6 = (tried(1, 0), tried(1, 1), tried(2, 1));
        assert_eq!(dial(1, None, Some(Tcp::Ok), None), over_v6);
        assert_eq!(dial(0, no_route, None, monitor), over_v6);
        let over_v4 = (tried(2, 1), tried(1, 1), tried(3, 2));
        assert_eq!(dial(2, Some(Tcp::Ok), None, None), over_v4);
        let lost = (tried(3, 1), tried(1, 1), tried(4, 2));
        assert_eq!(dial(0, no_route, None, monitor), lost);
    }

    /// Property: from a probe that finds the path broken a relay is asked on the socket that it has and on no new one,
    /// until a dial or a later probe passes; an IPv6 that passes ends no break of IPv4, a probe that was told before
    /// changes nothing, and a relay behind the proxy or at a host of the user has no part in it. Source of truth:
    /// docs/spec/collect.md#own-fault, the cases by hand.
    #[tokio::test(start_paused = true)]
    async fn a_broken_path_takes_no_new_connection() {
        let table = Table::new(Arc::new(Hand::default()), &NetMetrics::default());
        table.history_pool(4);
        let url = |u: &str| bigbrotr_core::url::canonical(u).unwrap();
        let own = url("ws://box.lan:7777");
        table.own_hosts(OwnHosts::new(["box.lan".to_owned()]));
        let relays = others(2);
        let (a, open) = (&relays[0].0, &relays[1].0);
        let _socket = table.try_admit(open, &relays[1].1, Kind::Other).unwrap();
        let onion = url(&format!("ws://{}.onion", "a".repeat(56)));
        let waits = |relay: &RelayUrl| table.reach(relay) == Reach::Wait;
        let way = table.path_to(a).unwrap();
        assert!(!waits(a) && !way.is_down());

        table.path(Some((10, Path::Broken)));
        assert!(waits(a) && !waits(open) && !waits(&own) && !waits(&onion));
        assert!(table.path_to(&own).is_none() && table.path_to(&onion).is_none());
        let race = |v4, v6| table.raced(a, Outcomes { v4, v6 });
        race(Some(Tcp::Timeout), None);
        assert!(waits(a));
        table.raced(
            &own,
            Outcomes {
                v4: Some(Tcp::Ok),
                v6: None,
            },
        );
        assert!(waits(a), "a host of the user passes no path");
        race(None, Some(Tcp::Ok));
        assert!(!waits(a) && !way.is_down());
        table.path(Some((10, Path::Broken)));
        assert!(!way.is_down(), "the probe of before");

        // IPv4 alone broke: a relay that answered over IPv6 is asked, until it answers there no more; the others wait.
        let b = &url("wss://b.example.com");
        table.path(Some((11, Path::BrokenV4)));
        assert!(!waits(a) && waits(b));
        race(None, Some(Tcp::Ok));
        assert!(!waits(a) && waits(b) && way.is_down());
        race(None, Some(Tcp::Timeout));
        assert!(waits(a));
        race(Some(Tcp::PortClosed), None);
        assert!(!waits(a) && !waits(b));
        // The clock of the census was set back meanwhile.
        table.path(Some((9, Path::Broken)));
        assert!(waits(a));
        table.path(Some((12, Path::Broken)));
        table.path(Some((13, Path::Works)));
        assert!(!waits(a));
        table.path(Some((14, Path::Broken)));
        table.path(None);
        assert!(!waits(a));
        // One try is due after a while, of whoever asks then.
        table.path(Some((15, Path::Broken)));
        tokio::time::advance(Duration::from_secs(60)).await;
        assert!(!waits(a) && way.is_down());
        race(Some(Tcp::Timeout), None);
        assert!(waits(a));
    }

    /// Property: at most the sockets of the pool hold a place at one time, a dial and a socket behind a proxy too; a
    /// dial over it asks the socket idle longest to close and gets its place, one socket for one dial. Work that comes
    /// to a socket which was asked keeps it, and the next idle one is asked. A lower bound closes the idle sockets over
    /// it at once. A live socket and a table with no pool have no part in it. Source of truth:
    /// docs/spec/collect.md#limits ("History sockets"), the places held here, by hand.
    #[test]
    fn pool_closes_the_idle_longest() {
        use futures_util::FutureExt;
        let table = Table::new(Arc::new(Hand::default()), &NetMetrics::default());
        let relays = others(6);
        let dial = |n: usize| table.try_admit(&relays[n].0, &relays[n].1, Kind::Other);
        let asked = |idle: &Idle| idle.asked().now_or_never().is_some();
        let held = || table.inner.state().pool.held;
        let unbounded: Vec<_> = (0..3).map(|n| dial(n).unwrap()).collect();
        assert_eq!(held(), 3);
        drop(unbounded);
        assert_eq!(held(), 0);

        table.history_pool(2);
        let a = dial(0).unwrap();
        let proxied = table.admit_proxied(&relays[1].0, Kind::Other);
        let b = proxied.now_or_never().unwrap().unwrap();
        assert_eq!(dial(2).unwrap_err(), None, "a full pool");
        assert!(
            table
                .try_admit(&relays[2].0, &relays[2].1, Kind::Live)
                .is_ok()
        );
        assert_eq!(held(), 2);

        // B is idle first: one waiting dial asks it, and only it.
        let (idle_b, idle_a) = (table.idle(), table.idle());
        for _ in 0..2 {
            assert_eq!(dial(2).unwrap_err(), None);
        }
        assert_eq!((asked(&idle_b), asked(&idle_a)), (true, false));
        // Work came to B first: its socket stays, and the dial asks A.
        drop(idle_b);
        assert_eq!(dial(2).unwrap_err(), None);
        assert!(asked(&idle_a));
        drop(a);
        let c = dial(2).unwrap();
        // The guard of A drops after its place: the pool is full again, and nothing is idle.
        assert_eq!(dial(3).unwrap_err(), None);
        drop(idle_a);
        assert_eq!((held(), dial(3).unwrap_err()), (2, None));

        // A bound of 1 with both idle: one closes; a higher one asks nothing.
        let (idle_b, idle_c) = (table.idle(), table.idle());
        table.history_pool(1);
        assert_eq!((asked(&idle_b), asked(&idle_c)), (true, false));
        drop((b, idle_b));
        table.history_pool(3);
        let rest = [dial(3).unwrap(), dial(4).unwrap()];
        assert_eq!(held(), 3);
        assert!(!asked(&idle_c));
        drop((c, idle_c, rest));
        assert_eq!(held(), 0);
        assert_eq!(table.inner.state().pool.closing, 0);
    }

    /// Property: the CDN ranges that this build ships parse, so `Table::new` has them all. Source of truth: the file
    /// itself, read again here, with one range per line that is not a comment or blank.
    #[test]
    fn shipped_ranges_parse() {
        let shipped = CdnRanges::shipped();
        let lines = SHIPPED_CDN
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.trim().starts_with('#'))
            .count();
        assert_eq!(shipped.ranges.len(), lines);
    }

    /// A flood of refusals within one pause holds one pause end: memory grows with the ends the pause had, not
    /// with the refusals a relay sends. A refusal that lengthens the pause adds its end once; the ends go at the pause
    /// end, with the gauge. Source of truth: the count of refusals sent, by hand.
    #[test]
    fn refusal_flood_holds_one_end() {
        let clock = Arc::new(Hand::default());
        let metrics = NetMetrics::default();
        let table = Table::new(clock.clone(), &metrics);
        let ends = || table.inner.state().ends.len();
        let (r, other) = (
            bigbrotr_core::url::canonical("wss://a.example.com/1").unwrap(),
            bigbrotr_core::url::canonical("wss://a.example.com/2").unwrap(),
        );
        let first = table.refused(&r, Refusal::Http(429), None, 0);
        for n in 0..100_000 {
            let refusal = [Refusal::Notice(RateWord::Rate), Refusal::ClosedRateLimited][n % 2];
            // Values made to look like another class: an own value shorter than the rest of the pause.
            let own = (n % 3 == 0).then_some(30);
            assert_eq!(table.refused(&other, refusal, own, 0), first);
        }
        assert_eq!(ends(), 1);
        assert_eq!(metrics.hosts_paused.get(), 1);
        // A longer own value moves the end once; the same value in the same instant moves nothing.
        let longer = table.refused(&r, Refusal::Http(503), Some(120), 0);
        for _ in 0..1_000 {
            assert_eq!(table.refused(&r, Refusal::Http(503), Some(120), 0), longer);
        }
        assert_eq!(ends(), 2);
        // The first end leaves at its time; the host counts until the second.
        clock.advance(Duration::from_secs(60));
        assert!(table.paused(&r).is_some());
        assert_eq!((ends(), metrics.hosts_paused.get()), (1, 1));
        clock.advance(Duration::from_secs(60));
        assert!(table.paused(&r).is_none());
        assert_eq!((ends(), metrics.hosts_paused.get()), (0, 0));
        // At the end the next refusal starts a doubled pause with one end; the same pause set again, by hand, adds
        // none; a pause that is over, set again, counts no host and holds no end.
        let doubled = table.refused(&r, Refusal::Notice(RateWord::Rate), None, 0);
        table.pause(&other, doubled);
        assert_eq!((ends(), metrics.hosts_paused.get()), (1, 1));
        clock.advance(Duration::from_secs(240));
        table.pause(&r, doubled);
        assert_eq!((ends(), metrics.hosts_paused.get()), (0, 0));
    }

    /// The entries of each map that a name of a stranger can fill.
    fn entries(table: &Table) -> [usize; 6] {
        let s = table.inner.state();
        [
            s.hosts.len(),
            s.relays.len(),
            s.opens.len(),
            s.sockets.len(),
            s.over_v6.len(),
            s.ends.len(),
        ]
    }

    /// The relay `n` of a stranger with a name in the DNS for every host, and its address.
    fn made_up(n: u32) -> (RelayUrl, [SocketAddr; 1]) {
        let url = bigbrotr_core::url::canonical(&format!("wss://r{n}.example.com/{n}"));
        let ip = std::net::Ipv6Addr::from((0x2600_u128 << 112) | u128::from(n));
        (url.unwrap(), [SocketAddr::from((ip, 443))])
    }

    /// Property: hosts that were dialled and that nothing is left to remember of leave no entry in any map, however many
    /// names one stranger makes. Source of truth: docs/spec/security.md#held; the names made here, counted by hand.
    #[test]
    fn names_of_a_stranger_leave_nothing() {
        const NAMES: u32 = 2_000;
        let clock = Arc::new(Hand::default());
        let table = Table::new(clock.clone(), &NetMetrics::default());
        table.part(Part::CENSUS);
        for n in 0..NAMES {
            let (url, addrs) = made_up(n);
            assert!(table.paused(&url).is_none());
            let slots = table.try_admit(&url, &addrs, Kind::Other).unwrap();
            table.try_open(addrs[0].ip()).unwrap();
            _ = table.try_request(&url).unwrap();
            table.on_success(&url);
            drop(slots);
        }
        clock.advance(Duration::from_hours(2));
        let (url, addrs) = made_up(NAMES);
        drop(table.try_admit(&url, &addrs, Kind::Other).unwrap());
        assert_eq!(entries(&table), [1, 1, 0, 0, 0, 0]);
    }

    /// One more dial, `wait` later: what nobody needs leaves.
    fn later(table: &Table, clock: &Hand, wait: Duration) {
        clock.advance(wait);
        let (url, addrs) = made_up(1_000_000);
        drop(table.try_admit(&url, &addrs, Kind::Other).unwrap());
    }

    /// Property: what decides a later connection or request stays when the others leave: an open socket, the connections of a
    /// budget that are not back, one that the role has not written yet, the requests of the last minute, a run of refusals, the
    /// way over IPv6, the pace that collect found, and the count of a dial under way. Once they are over they leave too, all but the run, the way and
    /// the pace. Source of truth: docs/spec/collect.md#limits and #backoff, each case by hand.
    #[test]
    fn what_decides_stays() {
        let clock = Arc::new(Hand::default());
        let table = Table::new(clock.clone(), &NetMetrics::default());
        table.part(Part::CENSUS);
        let dial = |n| {
            let (url, addrs) = made_up(n);
            table.try_admit(&url, &addrs, Kind::Other)
        };
        let name = |n| made_up(n).0;
        let mut socket = dial(1).unwrap();
        socket[0].1.opened(&name(1));
        for _ in 0..RELAY_CONNS.size {
            drop(dial(2).unwrap());
        }
        assert_eq!(
            table.refused(&name(3), Refusal::Http(429), None, 0).wait_s,
            60
        );
        let way = Outcomes {
            v4: None,
            v6: Some(Tcp::Ok),
        };
        table.raced(&name(4), way);
        table.path(Some((1, Path::BrokenV4)));
        clock.advance(Duration::from_secs(31));
        for _ in 0..2 {
            _ = table.try_request(&name(5)).unwrap();
        }

        later(&table, &clock, Duration::from_secs(30));
        assert_eq!(table.host_sockets(&name(1)), 1);
        assert_eq!(entries(&table)[3], 1);
        assert!(dial(2).is_err(), "a minute gives no connection back");
        assert_eq!(
            table.refused(&name(3), Refusal::Http(429), None, 0).wait_s,
            120
        );
        assert!(table.has_way(&name(4)));
        assert!(table.try_request(&name(5)).is_err());

        // It has a count of 1 from before, which leaves while its next dial waits for its turn.
        drop(dial(6).unwrap());
        clock.advance(Duration::from_hours(1));
        let counting = table.counting(&name(6));
        later(&table, &clock, Duration::from_mins(2));
        assert!(!counting.reached());
        drop(dial(6).unwrap());
        assert!(counting.reached());
        drop((counting, socket));
        later(&table, &clock, Duration::from_hours(25));
        // The last dial, and the run of refusals of a host that never answered.
        assert_eq!(entries(&table), [2, 1, 0, 0, 1, 0]);

        table.part(Part::default());
        let found = table.pace_of(&name(7)) / 2;
        table.refused(&name(7), Refusal::Http(429), None, 0);
        // The run is over, so the pace alone holds the host.
        table.end_refusals(&name(7));
        later(&table, &clock, Duration::from_hours(25));
        assert_eq!(table.pace_of(&name(7)), found);

        // The role has not written a connection yet, and what it reads does not have it.
        let mut reported = table.new_connections();
        drop(dial(8).unwrap());
        assert_eq!(reported.try_recv().unwrap().relay, name(8));
        later(&table, &clock, Duration::from_hours(25));
        table.told(&name(8), 0, 0);
        let left = (0..RELAY_CONNS.size).filter(|_| dial(8).is_ok()).count();
        assert_eq!(left, RELAY_CONNS.size - 1);
    }

    /// Property: the table remembers the refusals of `RUNS` hosts and the way of `OVER_V6` relays, the last ones, whether a
    /// pause runs or not; the gauge and the ends of the pauses follow. Source of truth: docs/spec/security.md#held; the
    /// hosts, counted by hand.
    #[test]
    fn the_last_refusals_stay() {
        let clock = Arc::new(Hand::default());
        let metrics = NetMetrics::default();
        let table = Table::new(clock.clone(), &metrics);
        table.part(Part::CENSUS);
        let runs = u32::try_from(RUNS).unwrap();
        let refuse = |n, own| {
            clock.advance(Duration::from_millis(1));
            table
                .refused(&made_up(n).0, Refusal::Http(429), own, 0)
                .wait_s
        };
        for n in 0..runs {
            assert_eq!(refuse(n, None), 60);
        }
        later(&table, &clock, Duration::from_mins(2));
        assert_eq!(entries(&table)[0], RUNS + 1);
        assert_eq!(refuse(0, None), 120, "as many as the bound: none left");
        assert_eq!(refuse(runs, None), 60);
        later(&table, &clock, Duration::from_mins(3));
        assert_eq!(entries(&table)[0], RUNS + 1);
        assert_eq!((refuse(1, None), refuse(2, None)), (60, 120));

        let hour = Some(3_600);
        for n in 0..=runs {
            refuse(n, hour);
        }
        later(&table, &clock, Duration::from_mins(2));
        let paused = |n| table.paused(&made_up(n).0).is_some();
        assert_eq!((paused(0), paused(1), paused(runs)), (false, true, true));
        assert_eq!(metrics.hosts_paused.get(), i64::from(runs));
        assert_eq!(entries(&table)[5], RUNS);

        let reached = Outcomes {
            v4: None,
            v6: Some(Tcp::Ok),
        };
        for n in 0..=u32::try_from(OVER_V6).unwrap() {
            clock.advance(Duration::from_millis(1));
            table.raced(&made_up(n).0, reached);
        }
        table.path(Some((1, Path::BrokenV4)));
        later(&table, &clock, Duration::from_mins(2));
        assert_eq!(entries(&table)[4], OVER_V6);
        assert!(!table.has_way(&made_up(0).0) && table.has_way(&made_up(1).0));
    }
}
