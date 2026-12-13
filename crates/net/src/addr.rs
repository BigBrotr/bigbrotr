//! The per-address table and the per-host budget (docs/spec/collect.md#limits): one `Table` per process, shared by
//! every actor and by `dial`. It bounds the opens and the sockets on one resolved address, and the new connections,
//! the requests and the refusal pause of one host. A limit that is reached makes only that address or host wait.
//!
//! Every count is a sliding window on the injected clock: a limit of `n` in a span holds for every span, not only
//! for aligned ones. The census and the CLI share the connection counts through `relay_status` from v0.3; before
//! that the table is the whole budget.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::refusal::Pause;
use bigbrotr_core::url::RelayUrl;
use tokio::sync::Notify;

use crate::dial::reached;
use crate::metrics::NetMetrics;

/// Connection opens per address, in any second, live and other together.
pub const OPENS_PER_SECOND: usize = 4;
/// Live sockets of collect per address; the relays beyond get socket state `revisit`.
pub const LIVE_SOCKETS: usize = 32;
/// History, audit and body fetch sockets of collect per address.
pub const OTHER_SOCKETS: usize = 12;
/// Requests per host in any minute while no refusal came.
pub const REQUESTS_PER_MINUTE: u32 = 18;
/// Each refusal halves the request rate of the host, down to this.
pub const REQUESTS_FLOOR: u32 = 1;
/// After a refusal the rate rises by 1 a minute each time this passes without a refusal.
pub const RISE_EVERY: Duration = Duration::from_secs(600);
/// New connections per relay in any hour.
pub const CONNECTIONS_PER_RELAY: usize = 12;
/// New connections per host in any hour, all relays of the host together.
pub const CONNECTIONS_PER_HOST: usize = 60;

const SECOND: Duration = Duration::from_secs(1);
const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);

/// The time of the table. The binary uses `TokioClock`; a test moves its own clock.
pub trait Clock: Send + Sync {
    /// Monotonic time since a fixed start: the windows count on it, so a step of the wall clock moves no limit.
    fn now(&self) -> Duration;
    /// The wall clock in Unix milliseconds: the clock of a refusal pause (`Pause::until_ms`).
    fn unix_ms(&self) -> i64;
    /// Ends when `now` has moved by `wait`.
    fn sleep(&self, wait: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>>;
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
        let since = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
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
    /// History, audit and body fetch.
    Other,
}

impl Kind {
    /// The socket cap of an address for this kind.
    fn cap(self) -> usize {
        match self {
            Kind::Live => LIVE_SOCKETS,
            Kind::Other => OTHER_SOCKETS,
        }
    }
}

/// One socket place on an address; the place returns when the slot drops, so the socket holds it.
pub struct SocketSlot {
    table: Arc<Inner>,
    /// `None` on a CDN address: no cap, nothing to return.
    counted: Option<(IpAddr, Kind)>,
}

impl fmt::Debug for SocketSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SocketSlot")
            .field("counted", &self.counted)
            .finish_non_exhaustive()
    }
}

impl Drop for SocketSlot {
    fn drop(&mut self) {
        if let Some(key) = self.counted {
            if let Some(held) = self.table.state().sockets.get_mut(&key) {
                *held = held.saturating_sub(1);
            }
            self.table.room.notify_waiters();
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

/// The stamps of one count in its span, oldest first.
#[derive(Default)]
struct Window {
    stamps: VecDeque<Duration>,
}

impl Window {
    /// `Ok` when fewer than `cap` stamps are in the span that ends at `now`; else the wait until enough leave it.
    fn room(&mut self, now: Duration, span: Duration, cap: usize) -> Result<(), Duration> {
        while self.stamps.front().is_some_and(|s| *s + span <= now) {
            self.stamps.pop_front();
        }
        match self.stamps.len().checked_sub(cap) {
            None => Ok(()),
            // The stamp whose leaving brings the count under `cap`. A cap of 0 waits a whole span.
            Some(over) => Err(self
                .stamps
                .get(over)
                .map_or(span, |s| (*s + span).saturating_sub(now))),
        }
    }

    fn take(&mut self, now: Duration) {
        self.stamps.push_back(now);
    }
}

/// The request rate of a host: `rate` at `since`, then 1 more each `RISE_EVERY`, up to `REQUESTS_PER_MINUTE`.
#[derive(Clone, Copy)]
struct Ceiling {
    rate: u32,
    since: Duration,
}

impl Ceiling {
    fn at(self, now: Duration) -> u32 {
        let rises = now.saturating_sub(self.since).as_secs() / RISE_EVERY.as_secs();
        u32::try_from(rises)
            .unwrap_or(u32::MAX)
            .saturating_add(self.rate)
            .min(REQUESTS_PER_MINUTE)
    }
}

struct Host {
    requests: Window,
    connections: Window,
    ceiling: Ceiling,
    pause: Option<Pause>,
    /// Live connections that wait for room on this host: the host keeps that many places from other connections.
    live_waiting: usize,
}

impl Default for Host {
    fn default() -> Self {
        Self {
            requests: Window::default(),
            connections: Window::default(),
            ceiling: Ceiling {
                rate: REQUESTS_PER_MINUTE,
                since: Duration::ZERO,
            },
            pause: None,
            live_waiting: 0,
        }
    }
}

impl Host {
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
    sockets: HashMap<(IpAddr, Kind), usize>,
    relays: HashMap<String, Window>,
    hosts: HashMap<String, Host>,
}

struct Inner {
    state: Mutex<State>,
    /// Woken when a place returns: a socket slot drops, or a live connection stops waiting.
    room: Notify,
    clock: Arc<dyn Clock>,
    metrics: NetMetrics,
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
}

impl fmt::Debug for Table {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Table").finish_non_exhaustive()
    }
}

impl Table {
    pub fn new(clock: Arc<dyn Clock>, metrics: &NetMetrics) -> Self {
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State::default()),
                room: Notify::new(),
                clock,
                metrics: metrics.clone(),
            }),
        }
    }

    /// One connection open to `ip` now, or the wait until the address has room.
    pub fn try_open(&self, ip: IpAddr) -> Result<(), Duration> {
        let now = self.inner.clock.now();
        let mut state = self.inner.state();
        let opens = state.opens.entry(reached(ip)).or_default();
        opens.room(now, SECOND, OPENS_PER_SECOND)?;
        opens.take(now);
        Ok(())
    }

    /// Waits until `ip` has room for one more open, and counts it.
    pub async fn open(&self, ip: IpAddr) {
        self.wait(|| self.try_open(ip).map_err(Some)).await;
    }

    /// A socket place on `ip`, or `None` when the address holds its cap of that kind. A shared CDN address has no
    /// cap.
    pub fn socket(&self, ip: IpAddr, kind: Kind) -> Option<SocketSlot> {
        self.place(&mut self.inner.state(), ip, kind)
    }

    fn place(&self, state: &mut State, ip: IpAddr, kind: Kind) -> Option<SocketSlot> {
        let ip = reached(ip);
        if is_cdn(ip) {
            return Some(SocketSlot {
                table: Arc::clone(&self.inner),
                counted: None,
            });
        }
        let held = state.sockets.entry((ip, kind)).or_default();
        if *held >= kind.cap() {
            return None;
        }
        *held += 1;
        Some(SocketSlot {
            table: Arc::clone(&self.inner),
            counted: Some((ip, kind)),
        })
    }

    /// The places and the new connection of one dial of `relay` to `addrs`, in one step, or the wait. Nothing is
    /// held or counted while it waits, so a relay or host at its limit makes no other relay or host wait. In order:
    /// no place on any address for `Kind::Live` gives no places (the relay goes to `revisit`); then the refusal pause
    /// of the host, the hourly count of the relay, the hourly count of the host; then a place on each address that
    /// has one (none for `Kind::Other`: the wait for a returned place). A connection that is not live leaves the
    /// places of the live connections that wait on the host count.
    pub fn try_admit(
        &self,
        relay: &RelayUrl,
        addrs: &[SocketAddr],
        kind: Kind,
    ) -> Result<Vec<(SocketAddr, SocketSlot)>, Option<Duration>> {
        self.step(relay, addrs, kind, &mut Waiter::Not)
    }

    /// Waits until `try_admit` gives its answer. A live connection that waits on the host count alone keeps a place
    /// of that count from the other connections of its host: it goes before them.
    pub async fn admit(
        &self,
        relay: &RelayUrl,
        addrs: &[SocketAddr],
        kind: Kind,
    ) -> Vec<(SocketAddr, SocketSlot)> {
        let mut waiter = LiveWaiting {
            table: self,
            host: relay.host(),
            keeps: false,
        };
        let mut role = match kind {
            Kind::Live => Waiter::Live(&mut waiter.keeps),
            Kind::Other => Waiter::Not,
        };
        self.wait(|| self.step(relay, addrs, kind, &mut role)).await
    }

    fn step(
        &self,
        relay: &RelayUrl,
        addrs: &[SocketAddr],
        kind: Kind,
        waiter: &mut Waiter<'_>,
    ) -> Result<Vec<(SocketAddr, SocketSlot)>, Option<Duration>> {
        let now = self.inner.clock.now();
        let unix_ms = self.inner.clock.unix_ms();
        let mut guard = self.inner.state();
        let state = &mut *guard;
        let room = |ip: IpAddr| {
            let ip = reached(ip);
            is_cdn(ip) || state.sockets.get(&(ip, kind)).copied().unwrap_or(0) < kind.cap()
        };
        let no_place = !addrs.iter().any(|a| room(a.ip()));
        let host = state.hosts.entry(relay.host().to_owned()).or_default();
        if kind == Kind::Live && no_place {
            waiter.keep(host, false, &self.inner.room);
            return Ok(Vec::new());
        }
        if let Some(wait) = host.paused_for(unix_ms) {
            waiter.keep(host, false, &self.inner.room);
            return Err(Some(wait));
        }
        let ours = state.relays.entry(relay.as_str().to_owned()).or_default();
        if let Err(wait) = ours.room(now, HOUR, CONNECTIONS_PER_RELAY) {
            waiter.keep(host, false, &self.inner.room);
            return Err(Some(wait));
        }
        let kept = match kind {
            Kind::Live => 0,
            Kind::Other => host.live_waiting,
        };
        let counted = match CONNECTIONS_PER_HOST.checked_sub(kept) {
            Some(cap) if cap > 0 => host.connections.room(now, HOUR, cap).map_err(Some),
            _ => Err(None),
        };
        if let Err(wait) = counted {
            // Only here does a live connection wait on the host count alone: here it keeps its place.
            waiter.keep(host, true, &self.inner.room);
            return Err(wait);
        }
        if no_place {
            return Err(None);
        }
        waiter.keep(host, false, &self.inner.room);
        ours.take(now);
        host.connections.take(now);
        self.inner.metrics.connections_opened.inc();
        // Every check is done: no slot made below drops while the lock is held.
        Ok(addrs
            .iter()
            .filter_map(|a| self.place(state, a.ip(), kind).map(|slot| (*a, slot)))
            .collect())
    }

    // The calls on a host take the `RelayUrl`, never a host text: a name in another spelling would be a second host
    // with a budget of its own, and `admit` would not see its pause.

    /// One request to `relay` now, or the wait: the refusal pause of its host, then the ceiling of its host.
    pub fn try_request(&self, relay: &RelayUrl) -> Result<RequestSlot, Duration> {
        let now = self.inner.clock.now();
        let unix_ms = self.inner.clock.unix_ms();
        let mut state = self.inner.state();
        let host = state.hosts.entry(relay.host().to_owned()).or_default();
        if let Some(wait) = host.paused_for(unix_ms) {
            return Err(wait);
        }
        let cap = usize::try_from(host.ceiling.at(now)).unwrap_or(usize::MAX);
        host.requests.room(now, MINUTE, cap)?;
        host.requests.take(now);
        self.inner.metrics.requests.inc();
        Ok(RequestSlot { _given: () })
    }

    /// Waits for room under the ceiling of the host of `relay`. Waiting for room is not silence
    /// (docs/spec/collect.md#req-walk, rule 6): the silence clock of the caller starts when the request goes out.
    pub async fn request(&self, relay: &RelayUrl) -> RequestSlot {
        self.wait(|| self.try_request(relay).map_err(Some)).await
    }

    /// The request rate of the host of `relay` now, per minute.
    pub fn ceiling(&self, relay: &RelayUrl) -> u32 {
        let now = self.inner.clock.now();
        self.inner
            .state()
            .hosts
            .get(relay.host())
            .map_or(REQUESTS_PER_MINUTE, |h| h.ceiling.at(now))
    }

    /// `relay` refused a request or a connection: the request rate of its host halves, down to `REQUESTS_FLOOR`.
    pub fn on_refused(&self, relay: &RelayUrl) {
        let now = self.inner.clock.now();
        let mut state = self.inner.state();
        let host = state.hosts.entry(relay.host().to_owned()).or_default();
        host.ceiling = Ceiling {
            rate: (host.ceiling.at(now) / 2).max(REQUESTS_FLOOR),
            since: now,
        };
    }

    /// Sets the refusal pause of the host of `relay`: nothing new goes to that host before `pause.until_ms`,
    /// whatever budget is left.
    pub fn pause(&self, relay: &RelayUrl, pause: Pause) {
        self.inner
            .state()
            .hosts
            .entry(relay.host().to_owned())
            .or_default()
            .pause = Some(pause);
    }

    /// The refusal pause of the host of `relay`, while it runs.
    pub fn paused(&self, relay: &RelayUrl) -> Option<Pause> {
        let unix_ms = self.inner.clock.unix_ms();
        let state = self.inner.state();
        let host = state.hosts.get(relay.host())?;
        host.paused_for(unix_ms).and(host.pause)
    }

    /// Runs `attempt` until it gives a value; between tries it sleeps for the wait it names, or until a place
    /// returns. The notification is armed before each try, so a place that returns during the try is not missed.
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

/// Whether a try of `step` is the wait of a live connection, which keeps a place of its host while it waits on the
/// host count alone.
enum Waiter<'a> {
    Not,
    Live(&'a mut bool),
}

impl Waiter<'_> {
    /// Sets whether this live connection keeps a place of `host`. A place it gives back wakes the waiting others.
    fn keep(&mut self, host: &mut Host, keeps: bool, room: &Notify) {
        let Waiter::Live(kept) = self else { return };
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

/// Whether `ip` is in the shipped ranges of a CDN, exempt from the socket caps. The range file
/// `config/cdn-ranges.txt` comes with v0.3 (docs/spec/collect.md#limits); until then every address is capped.
fn is_cdn(_ip: IpAddr) -> bool {
    false
}
