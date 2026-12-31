//! Fake relays on real sockets, with hostile modes, for tests and the load test. Never in the binary or the image.
//!
//! `Server::spawn` starts one listener per relay on `127.0.0.1` (`Server::spawn_on`: on another loopback address);
//! `Server::spawn_with_paths` also puts relays on one listener, each at its own path, below it, or on every other
//! path. Every relay holds every event of the corpus and answers `REQ` with the stored events that match (newest
//! first, NIP-01), then `EOSE`, then live events. A relay of class `nip77` also answers `COUNT` (NIP-45) and `NEG-*`
//! (NIP-77) like strfry. It speaks its own encoding (`wire`), so it shares no code with `net`
//! (docs/spec/code.md#replay). The served log has a line per copy sent.
//! A relay also takes `EVENT` writes by the NIP-01 storage rules, and answers a request that is not an upgrade with
//! its NIP-11 document (`Handle::set_nip11`) or 404 (`http`).
//! A hostile relay (`Hostile`) plays one mode of the table of docs/spec/code.md#replay among the normal ones.
//! `Server::spawn_history_on` gives each relay the events of one relay of a history store on disk (`store`).
//! `Stall` is no relay: a proxy before an engine that holds a large request. Nor is `outage::Outage`: a proxy before a
//! PostgreSQL that goes away and comes back. Nor is `tap::Tap`: a WebSocket tap before a relay, whose hooks see each
//! text frame.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::fd::AsFd;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bigbrotr_core::policy::KindClass;
use bigbrotr_core::{Event, EventId, Kind, PubKey};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::{Notify, mpsc};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::handshake::server::Request;

pub mod cases;
pub mod fixtures;
pub mod generate;
mod hostile;
mod http;
pub mod loadtest;
mod neg;
pub mod outage;
pub mod serve;
mod served;
mod stall;
mod store;
pub mod tap;
mod wire;

use hostile::{Access, View};
pub use hostile::{Header, Hostile, Over, Pair, RATE_NOTICE, Redirect, Refusal, WriteGate};
pub use http::HttpRequest;
use served::Method;
pub use served::ServedLog;
pub use stall::Stall;
use store::Held;
pub use store::{Built, History, Store};
pub use wire::Filter;
use wire::{FrameReader, Incoming};

/// What the fake network serves.
pub struct Config {
    /// The events every relay holds.
    pub corpus: Vec<Event>,
    /// The normal relays: relays `0 .. relays`.
    pub relays: usize,
    pub rate: Rate,
    /// Relay `relays + j` plays `hostile[j]`.
    pub hostile: Vec<Hostile>,
    /// The class of relay `i` is `classes[i]`, also for a hostile relay; a relay past the end of the list is
    /// `Class::Nip77` with the default limits.
    pub classes: Vec<Class>,
    /// Where the copies are logged; `None` logs nothing.
    pub served_log: Option<ServedLog>,
}

// docs/spec/collect.md#class.
/// How a relay serves history beside paged `REQ`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// Answers `COUNT` and `NEG-*`.
    Nip77(Nip77),
    /// Answers `NEG-OPEN` with `NEG-ERR` and `COUNT` with `CLOSED`.
    Paged,
}

/// The NIP-77 limits of a relay; the defaults are strfry's (docs/spec/collect.md#nip77).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Nip77 {
    /// The largest set a `NEG-OPEN` gets; a larger one gets `NEG-ERR blocked`.
    pub max_sync: usize,
    /// The largest negentropy message the relay sends, in bytes before hex; at least 4,096, the smallest the
    /// `negentropy` crate takes.
    pub frame_max: u64,
    /// It answers `COUNT`; else `CLOSED`, as a relay of `Class::Paged`.
    pub count: bool,
}

impl Default for Nip77 {
    fn default() -> Self {
        Self {
            max_sync: 1_000_000,
            frame_max: 500_000,
            count: true,
        }
    }
}

/// How fast each relay pushes live events.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rate {
    per_s: f64,
}

impl Rate {
    /// No live events but the ones of `Handle::publish`.
    pub fn off() -> Self {
        Self { per_s: 0.0 }
    }

    /// Each relay pushes the corpus events in their order, from the first again after the last, at `per_s` events
    /// per second of the tokio clock, the first one period after the relay starts.
    pub fn live(per_s: f64) -> Self {
        Self { per_s }
    }

    fn period(self) -> Option<Duration> {
        if self.per_s > 0.0 {
            Duration::try_from_secs_f64(self.per_s.recip()).ok()
        } else {
            None
        }
    }
}

/// One event a relay pushed live: by `Rate::live` or by `Hostile::Flood` or `Hostile::BadSigs` at its tick time,
/// or by `Handle::publish`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pushed {
    pub relay: usize,
    pub id: EventId,
    pub at: Instant,
}

/// One `REQ` a relay received and answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Req {
    pub sub: String,
    pub filters: Vec<Filter>,
}

/// What one relay received and answered, over all its connections.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub reqs: Vec<Req>,
    pub eoses: u64,
    pub closes: u64,
    /// WebSocket pings from clients; each one got its pong, but on a `Hostile::NoPong` relay.
    pub pings: u64,
    /// The time of each WebSocket upgrade request, the refused ones too.
    pub upgrades: Vec<Instant>,
    /// The time of each `REQ`, `COUNT` and `NEG-OPEN` that parsed, the refused ones too.
    pub requests: Vec<Instant>,
    /// Live events the relay did not send: a `Hostile::DropWhenUnread` connection had its buffer full, or the
    /// `LiveBudget` of `Handle::feed` had no room.
    pub skipped: u64,
    /// The time of each live event that a `Hostile::DropWhenUnread` connection skipped: its buffer was full.
    pub dropped: Vec<Instant>,
    /// The time of each `CLOSE` of a live subscription: one whose filters all have `limit` 0.
    pub live_closes: Vec<Instant>,
    /// Frames that left but whose served-log lines failed to write: each one makes the log short.
    pub served_log_failures: u64,
    /// Every HTTP request, the upgrades too, with its path and headers, on every listener.
    pub http: Vec<HttpRequest>,
    /// Each `EVENT` that a client sent, the refused ones too.
    pub events: Vec<Event>,
    /// The event of each `AUTH` that a client sent, the refused ones too.
    pub auths: Vec<Event>,
}

/// The bytes of live frames that relays hold unsent, over every connection that `Handle::feed` reaches with it: a
/// copy that does not fit is skipped (`Counters::skipped`). The bytes are shared, so a connection of a busy relay
/// holds as many as the others leave. A frame counts from the feed until its line is in the served log, or until
/// its connection ends.
#[derive(Clone, Debug)]
pub struct LiveBudget(Arc<Unsent>);

#[derive(Debug)]
struct Unsent {
    limit: usize,
    bytes: AtomicUsize,
    /// Woken each time `bytes` comes back to 0.
    empty: Notify,
}

impl LiveBudget {
    pub fn new(bytes: usize) -> LiveBudget {
        LiveBudget(Arc::new(Unsent {
            limit: bytes,
            bytes: AtomicUsize::new(0),
            empty: Notify::new(),
        }))
    }

    /// The bytes held now. At 0, every copy fed so far was skipped, or has its line in the served log, or ended
    /// with its connection.
    pub fn unsent(&self) -> usize {
        self.0.bytes.load(Ordering::SeqCst)
    }

    /// Returns when `unsent` is 0.
    pub async fn drained(&self) {
        loop {
            let mut empty = std::pin::pin!(self.0.empty.notified());
            // Waiting from here on: a frame that leaves after the read of `unsent` still wakes this.
            empty.as_mut().enable();
            if self.unsent() == 0 {
                return;
            }
            empty.await;
        }
    }

    /// Takes `bytes` of the budget; `None` when they do not fit.
    fn reserve(&self, bytes: usize) -> Option<Reserved> {
        let fits = |held: usize| held.checked_add(bytes).filter(|sum| *sum <= self.0.limit);
        self.0
            .bytes
            .try_update(Ordering::SeqCst, Ordering::SeqCst, fits)
            .ok()?;
        Some(Reserved {
            of: Arc::clone(&self.0),
            bytes,
        })
    }
}

/// The bytes of one frame in a `LiveBudget`; dropping it gives them back.
struct Reserved {
    of: Arc<Unsent>,
    bytes: usize,
}

impl Drop for Reserved {
    fn drop(&mut self) {
        if self.of.bytes.fetch_sub(self.bytes, Ordering::SeqCst) == self.bytes {
            self.of.empty.notify_waiters();
        }
    }
}

pub struct Server;

/// Relays on one listener of the address of the network: the listener reads the path of each request (without the
/// query) and gives it to the relay that the path reaches, in this order: the relay of `At::Exact` of the path, the
/// relay of the longest `At::Below` path that holds it, the relay of `At::Default`. A path that reaches no relay gets
/// HTTP 404, an upgrade too (docs/spec/code.md#replay-paths).
pub type Paths = Vec<(At, usize)>;

/// The Unix seconds that a relay says at each answer (`Handle::set_date`).
pub type Says = Arc<dyn Fn() -> u64 + Send + Sync>;

/// The paths of a shared listener that one relay takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum At {
    /// The path alone (`/a`).
    Exact(String),
    /// The path and every path below it: `/relay`, `/relay/x`, not `/relayx`.
    Below(String),
    /// Every path of no other relay, `/` included; one per listener.
    Default,
}

impl At {
    /// The rank of the relay for the path `route`, the highest first; `None`: the path does not reach it.
    fn rank(&self, route: &str) -> Option<usize> {
        match self {
            Self::Exact(p) => (p == route).then_some(usize::MAX),
            Self::Below(p) => route
                .strip_prefix(p.as_str())
                .filter(|rest| rest.is_empty() || rest.starts_with('/'))
                .map(|_| p.len()),
            Self::Default => Some(0),
        }
    }
}

/// The relay that the path `route` reaches on a listener of `paths`.
fn reached(paths: &[(At, usize)], route: &str) -> Option<usize> {
    paths
        .iter()
        .filter_map(|(at, relay)| at.rank(route).map(|rank| (rank, *relay)))
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, relay)| relay)
}

impl Server {
    /// `spawn_on` on 127.0.0.1.
    pub async fn spawn(config: Config) -> io::Result<Handle> {
        Self::spawn_on(Ipv4Addr::LOCALHOST, config).await
    }

    /// Every listener of the network binds `ip`, a loopback address, so a test whose dial guard holds the engines
    /// of the gate (on 127.0.0.1) can still dial the relays (docs/spec/code.md#replay). On Linux every address of
    /// 127.0.0.0/8 is local with no setup. The pair of `BrokenAaaa` stays on 127.0.0.1 and ::1. `InvalidInput`: an
    /// address that is not loopback.
    pub async fn spawn_on(ip: Ipv4Addr, config: Config) -> io::Result<Handle> {
        Self::spawn_with_paths_on(ip, config, Vec::new()).await
    }

    /// `spawn_with_paths_on` on 127.0.0.1.
    pub async fn spawn_with_paths(config: Config, ports: Vec<Paths>) -> io::Result<Handle> {
        Self::spawn_with_paths_on(Ipv4Addr::LOCALHOST, config, ports).await
    }

    /// `spawn_on`, with relay `i` answering history from relay `first + i` of the store of `history`
    /// (docs/spec/code.md#history-store): `REQ`, `COUNT` and `NEG-*` by the rules of a relay that holds the same
    /// events in RAM, read off the lock of the relay; `EVENT` gets `blocked:`. Live pushes are as on any relay.
    /// `InvalidInput`: a corpus or a hostile relay in `config`, or a relay past the end of the store.
    pub async fn spawn_history_on(
        ip: Ipv4Addr,
        config: Config,
        history: History,
    ) -> io::Result<Handle> {
        let what = if !config.corpus.is_empty() || !config.hostile.is_empty() {
            Some(
                "a server with a history store holds no corpus and plays no hostile mode"
                    .to_owned(),
            )
        } else if history.first.saturating_add(config.relays) > history.store.relays() {
            Some(format!(
                "relays {} to {} are not all in a store of {} relays",
                history.first,
                history.first.saturating_add(config.relays),
                history.store.relays()
            ))
        } else {
            None
        };
        if let Some(what) = what {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, what));
        }
        Self::spawn_all(loopback(ip)?, config, Vec::new(), Some(history)).await
    }

    /// The normal relays of `config` on the one listener `at`, any address of this host: relay `i` at the path `/r<i>`
    /// (docs/spec/code.md#replay-serve).
    pub async fn spawn_beside(at: SocketAddr, config: Config) -> io::Result<Handle> {
        let paths = (0..config.relays).map(|i| (At::Exact(format!("/r{i}")), i));
        let paths = vec![paths.collect()];
        Self::spawn_all(at, config, paths, None).await
    }

    /// `spawn_on`, with the relays of each entry of `ports` on one listener, each at its paths (`Paths`), and the
    /// others on their own. Such a relay can play every mode but those `needs_own_listener` names: `BrokenAaaa` and
    /// `TwoPorts` bind listeners of their own, and `CatchAll` and `Rebind(Redirect::Chain)` answer on paths that the
    /// shared listener routes to no relay. `InvalidInput`: a bad path, an entry twice (two defaults too), a relay on
    /// two entries or none, or such a mode, or an address `ip` that is not loopback.
    pub async fn spawn_with_paths_on(
        ip: Ipv4Addr,
        config: Config,
        ports: Vec<Paths>,
    ) -> io::Result<Handle> {
        Self::spawn_all(loopback(ip)?, config, ports, None).await
    }

    /// The listener of the first entry of `ports` binds `at`, each other one a free port of its address.
    async fn spawn_all(
        at: SocketAddr,
        config: Config,
        ports: Vec<Paths>,
        history: Option<History>,
    ) -> io::Result<Handle> {
        let free = SocketAddr::from((at.ip(), 0));
        let Config {
            corpus,
            relays: normal,
            rate,
            hostile,
            classes,
            served_log,
        } = config;
        let count = normal + hostile.len();
        if let Some(what) = hostile.iter().find_map(hostile::invalid) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, what));
        }
        for class in &classes {
            if let Class::Nip77(n) = class
                && n.frame_max < 4096
            {
                let what = format!("frame_max {} is below 4096", n.frame_max);
                return Err(io::Error::new(io::ErrorKind::InvalidInput, what));
            }
        }
        let placed = placed(&ports, normal, &hostile)?;
        let mut shared_ports = Vec::with_capacity(ports.len());
        let mut port_listeners = Vec::with_capacity(ports.len());
        for (n, paths) in ports.into_iter().enumerate() {
            let listener = listen_on(if n == 0 { at } else { free })?;
            shared_ports.push(PathPort {
                addr: listener.socket.local_addr()?,
                paths: Arc::new(paths),
                task: Mutex::new(None),
                held: Mutex::new(None),
            });
            port_listeners.push(listener);
        }
        let mut stored = corpus.clone();
        stored.sort_by_key(newest_first);
        stored.dedup_by_key(|e| e.id);
        let mut relays = Vec::with_capacity(count);
        let mut listeners = Vec::with_capacity(count);
        for (i, path) in placed.into_iter().enumerate() {
            let mode = i.checked_sub(normal).map(|j| hostile[j].clone());
            let mut ports = Vec::new();
            let mut v6 = None;
            let addr = match &path {
                Some((p, _)) => shared_ports[*p].addr,
                None => {
                    let first = if mode == Some(Hostile::BrokenAaaa) {
                        let (listener, closed) = bind_v4_beside_closed_v6()?;
                        v6 = Some(closed);
                        listener
                    } else {
                        listen_on(free)?
                    };
                    let addr = first.socket.local_addr()?;
                    ports.push(first);
                    if let Some(Hostile::TwoPorts(_)) = mode {
                        ports.push(listen_on(free)?);
                    }
                    addr
                }
            };
            let held = hostile::hold(mode.as_ref(), &stored);
            let streamed = match mode {
                Some(Hostile::Flood { per_s, .. }) => Some((per_s, true)),
                Some(Hostile::BadSigs { per_s }) => Some((per_s, false)),
                _ => None,
            };
            relays.push(Mutex::new(Relay {
                addr,
                path,
                second: ports.get(1).map(|l| l.socket.local_addr()).transpose()?,
                nip11: None,
                date: None,
                nip11_gets: 0,
                class: classes
                    .get(i)
                    .copied()
                    .unwrap_or(Class::Nip77(Nip77::default())),
                stored: held.stored.into(),
                announced: held.announced,
                unindexed: Vec::new(),
                depth_from: held.depth_from,
                streamed,
                hostile: mode,
                v6,
                backend_down: false,
                open: HashMap::new(),
                conns: HashMap::new(),
                next_conn: 0,
                next_live: 0,
                next_streamed: 0,
                counters: Counters::default(),
                history_at: None,
                tasks: Vec::new(),
                held: Vec::new(),
            }));
            listeners.push(ports);
        }
        let held = (0..count)
            .map(|i| {
                history.as_ref().map(|h| Held {
                    store: Arc::clone(&h.store),
                    rank: h.first + i,
                })
            })
            .collect();
        let shared = Arc::new(Shared {
            relays,
            held,
            pushed: Mutex::new(Vec::new()),
            keep_streamed: AtomicBool::new(true),
            history_closed: AtomicBool::new(false),
            corpus,
            period: rate.period(),
            started: Instant::now(),
            served_log,
            ports: shared_ports,
        });
        for (relay, ports) in listeners.into_iter().enumerate() {
            start(&shared, relay, ports);
        }
        for (p, listener) in port_listeners.into_iter().enumerate() {
            start_port(&shared, p, listener);
        }
        Ok(Handle { shared })
    }
}

/// The running relays. Dropping it stops them.
pub struct Handle {
    shared: Arc<Shared>,
}

impl Handle {
    /// When the relays started: the live ticks of `Rate::live` count from here.
    pub fn started(&self) -> Instant {
        self.shared.started
    }

    /// `ws://<addr>`, with the own path of a relay on a shared listener (`Server::spawn_with_paths`): the path of
    /// `At::Exact` or `At::Below`, `/` for `At::Default`.
    pub fn url(&self, relay: usize) -> String {
        lock(&self.shared.relays[relay]).url()
    }

    pub fn urls(&self) -> Vec<String> {
        (0..self.shared.relays.len()).map(|r| self.url(r)).collect()
    }

    pub fn addr(&self, relay: usize) -> SocketAddr {
        lock(&self.shared.relays[relay]).addr
    }

    /// The second listener of a `Hostile::TwoPorts` relay.
    pub fn second_addr(&self, relay: usize) -> Option<SocketAddr> {
        lock(&self.shared.relays[relay]).second
    }

    /// The NIP-11 document the relay serves to a GET with `Accept: application/nostr+json` on any path; `None`, the
    /// start value, answers 404. A hostile mode may add its fields or change the answer (`Hostile`).
    pub fn set_nip11(&self, relay: usize, doc: Option<Value>) {
        lock(&self.shared.relays[relay]).nip11 = doc;
    }

    /// The time that the relay says in the `Date` of each NIP-11 answer from now on; `None`, the start value: no `Date`.
    pub fn set_date(&self, relay: usize, says: Option<Says>) {
        lock(&self.shared.relays[relay]).date = says;
    }

    /// Stores the event on the relay, if new, and sends it to every open subscription of the relay that matches. A
    /// relay with a history store only sends it: its store never changes.
    pub fn publish(&self, relay: usize, event: Event) {
        let mut r = lock(&self.shared.relays[relay]);
        if self.shared.held[relay].is_none() {
            r.store(&event);
        }
        r.push_live(&event, true, None);
        lock(&self.shared.pushed).push(Pushed {
            relay,
            id: event.id,
            at: Instant::now(),
        });
    }

    /// The readers of a `Hostile::LateRead` relay find every event that it took until now.
    pub fn index(&self, relay: usize) {
        let mut r = lock(&self.shared.relays[relay]);
        for event in std::mem::take(&mut r.unindexed) {
            r.store(&event);
        }
    }

    /// Sends the event to every open subscription of the relay that matches, and keeps nothing: no stored copy and
    /// no line of `pushed`. The load test feeds millions of copies this way, so neither grows with the run; its
    /// relays answer a `REQ` for the past with nothing (docs/spec/code.md#load-test). The unsent frames count in
    /// `budget`, and a copy that does not fit is skipped: the only bound of these copies, whatever the mode.
    pub fn feed(&self, relay: usize, event: &Event, budget: &LiveBudget) {
        lock(&self.shared.relays[relay]).push_live(event, true, Some(budget));
    }

    /// From now on the streamed events of `Flood` and `BadSigs` get no line of `pushed`: the load test streams
    /// 15,000 of them a second for its row 5, and kept they would grow the harness by gigabytes.
    pub fn forget_streamed(&self) {
        self.shared.keep_streamed.store(false, Ordering::Relaxed);
    }

    /// Every live push so far, in order.
    pub fn pushed(&self) -> Vec<Pushed> {
        lock(&self.shared.pushed).clone()
    }

    pub fn counters(&self, relay: usize) -> Counters {
        lock(&self.shared.relays[relay]).counters.clone()
    }

    /// The time of the first history request that the relay received: a `COUNT`, a `NEG-OPEN`, or a `REQ` with
    /// `since` or `until` and a `limit` above 0 (docs/spec/code.md#load-row3); `None` before it. A live
    /// subscription (`limit` 0), a fetch by `ids` and a NIP-11 GET are none.
    pub fn history_started(&self, relay: usize) -> Option<Instant> {
        lock(&self.shared.relays[relay]).history_at
    }

    /// From now on each relay with a history store refuses a new history request (as `history_started` names it)
    /// with `CLOSED` or `NEG-ERR`, and still answers the `NEG-MSG` rounds of an open reconciliation and each fetch
    /// by `ids`: the end of load test row 3, after which the sessions in flight end and the served log stops growing
    /// (docs/spec/code.md#load-row3).
    pub fn close_history(&self) {
        self.shared.history_closed.store(true, Ordering::Relaxed);
    }

    /// The open subscriptions of the relay that ask live events only (every filter with `limit` 0), over its
    /// connections.
    pub fn live_subscriptions(&self, relay: usize) -> usize {
        let r = lock(&self.shared.relays[relay]);
        r.conns
            .values()
            .map(|c| c.subs.values().filter(|f| live_only(f)).count())
            .sum()
    }

    /// Pings every connection of the relay with a live subscription, after all that it has sent there: a client that has
    /// answered (`answered`) has read what came before. The others read when their work lets them, as a socket for history
    /// that waits for its next request.
    pub fn ping(&self, relay: usize) {
        for conn in lock(&self.shared.relays[relay]).conns.values_mut() {
            if conn.subs.values().any(|filters| live_only(filters)) {
                conn.pinged += 1;
                let _ = conn.tx.send(Out::Frame(wire::ping_frame()));
            }
        }
    }

    /// Every open connection of the relay has answered each `ping`.
    pub fn answered(&self, relay: usize) -> bool {
        let r = lock(&self.shared.relays[relay]);
        r.conns.values().all(|conn| conn.pinged == 0)
    }

    /// Sends `NOTICE` with the text on every connection of the relay.
    pub fn notice(&self, relay: usize, text: &str) {
        let r = lock(&self.shared.relays[relay]);
        for conn in r.conns.values() {
            conn.send_text(&wire::notice_msg(text));
        }
    }

    /// Ends every open subscription of the relay with `CLOSED` and the text.
    pub fn closed(&self, relay: usize, text: &str) {
        let mut r = lock(&self.shared.relays[relay]);
        for conn in r.conns.values_mut() {
            for (sub, _) in std::mem::take(&mut conn.subs) {
                conn.send_text(&wire::closed_msg(&sub, text));
            }
        }
    }

    /// Stops the relay: its listener and its connections close, and its live pushes stop. Returns when the
    /// listener is closed, so a dial after it fails. A relay on a shared listener stops with every relay of it.
    /// The ports stay held (`hold`) until `restart`, so no other socket of the host takes them in between.
    pub async fn kill(&self, relay: usize) {
        let port = self.port_of(relay);
        let mut tasks = Vec::new();
        for r in self.group(relay) {
            let mut r = lock(&self.shared.relays[r]);
            if !r.tasks.is_empty() && port.is_none() {
                r.held = [Some(r.addr), r.second]
                    .into_iter()
                    .flatten()
                    .filter_map(hold)
                    .collect();
            }
            tasks.append(&mut r.tasks);
        }
        if let Some(p) = port {
            let shared = &self.shared.ports[p];
            let task = lock(&shared.task).take();
            if task.is_some() {
                *lock(&shared.held) = hold(shared.addr);
            }
            tasks.extend(task);
        }
        for task in tasks {
            task.abort();
            // A cancelled task returns once its future is dropped, and with it the listener and the connections.
            let _ = task.await;
        }
        for r in self.group(relay) {
            lock(&self.shared.relays[r]).conns.clear();
        }
    }

    /// Starts a killed relay again on the same addresses, with the same stored events. A relay on a shared listener
    /// starts with every relay of it; when the listener serves already, nothing changes, and so for a relay that
    /// serves on its own listener.
    pub async fn restart(&self, relay: usize) -> io::Result<()> {
        if let Some(p) = self.port_of(relay) {
            if lock(&self.shared.ports[p].task).is_some() {
                return Ok(());
            }
            let listener = listen_on(self.shared.ports[p].addr)?;
            lock(&self.shared.ports[p].held).take();
            for r in self.group(relay) {
                start(&self.shared, r, Vec::new());
            }
            start_port(&self.shared, p, listener);
            return Ok(());
        }
        if !lock(&self.shared.relays[relay]).tasks.is_empty() {
            return Ok(());
        }
        let mut ports = vec![listen_on(self.addr(relay))?];
        if let Some(second) = self.second_addr(relay) {
            ports.push(listen_on(second)?);
        }
        lock(&self.shared.relays[relay]).held.clear();
        start(&self.shared, relay, ports);
        Ok(())
    }

    /// The shared listener of the relay, if it has a path.
    fn port_of(&self, relay: usize) -> Option<usize> {
        lock(&self.shared.relays[relay])
            .path
            .as_ref()
            .map(|(p, _)| *p)
    }

    /// The relays that stop and start with the relay: every relay of its shared listener, or the relay alone.
    fn group(&self, relay: usize) -> Vec<usize> {
        match self.port_of(relay) {
            Some(p) => self.shared.ports[p].paths.iter().map(|(_, r)| *r).collect(),
            None => vec![relay],
        }
    }

    /// The egress loss of an outage: every relay refuses TCP and its open sockets close (`kill` of each).
    pub async fn cut_all(&self) {
        for relay in 0..self.shared.relays.len() {
            self.kill(relay).await;
        }
    }

    /// Ends `cut_all`: every relay serves again on its address (`restart` of each).
    pub async fn restore_all(&self) -> io::Result<()> {
        for relay in 0..self.shared.relays.len() {
            self.restart(relay).await?;
        }
        Ok(())
    }

    /// The fixed-table answer for a `Hostile::BrokenAaaa` relay: its host name, an IPv6 address on which nothing
    /// listens, and the IPv4 address that serves, on one port. `None` for a relay of another mode at spawn.
    pub fn broken_aaaa(&self, relay: usize) -> Option<(String, SocketAddr, SocketAddr)> {
        let r = lock(&self.shared.relays[relay]);
        let (v6, _) = r.v6.as_ref()?;
        Some((format!("relay{relay}.replay.test"), *v6, r.addr))
    }

    /// The mode a new connection of the relay plays from its upgrade on; `None` makes it normal. A connection
    /// opened before keeps the mode it opened with. The held events, the NIP-77 set and the streamed events of
    /// `Flood` and `BadSigs` stay those of the mode at spawn. `BrokenAaaa` is only a mode at spawn, and
    /// `TwoPorts` only on a relay that had it at spawn: the listeners are bound there. A relay with a path refuses
    /// each mode that `needs_own_listener` names.
    pub fn set_hostile(&self, relay: usize, mode: Option<Hostile>) -> io::Result<()> {
        let mut r = lock(&self.shared.relays[relay]);
        let what = match &mode {
            Some(_) if self.shared.held[relay].is_some() => {
                Some(format!("relay {relay} answers from a history store"))
            }
            Some(Hostile::BrokenAaaa) => Some("BrokenAaaa is only a mode at spawn".to_owned()),
            Some(m)
                if r.path.is_some()
                    && let Some(why) = needs_own_listener(m) =>
            {
                Some(format!("relay {relay} has a path: {why}"))
            }
            Some(Hostile::TwoPorts(_)) if r.second.is_none() => {
                Some("TwoPorts needs the second listener of a TwoPorts relay at spawn".to_owned())
            }
            Some(m) => hostile::invalid(m),
            None => None,
        };
        if let Some(what) = what {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, what));
        }
        r.hostile = mode;
        Ok(())
    }

    /// The relay behind its proxy is gone: from now on every request, an upgrade or a NIP-11 GET, gets HTTP 503
    /// without `Retry-After`, and the open sockets close.
    pub fn stop_backend(&self, relay: usize) {
        let mut r = lock(&self.shared.relays[relay]);
        r.backend_down = true;
        for conn in r.conns.values() {
            let _ = conn.tx.send(Out::Close);
        }
    }
}

/// A message that asks history of a window: a `COUNT`, a `NEG-OPEN`, or a `REQ` of which a filter has `since` or
/// `until` and a `limit` above 0 (docs/spec/code.md#load-row3).
fn asks_history(msg: &wire::ClientMsg) -> bool {
    match msg {
        wire::ClientMsg::Count { .. } | wire::ClientMsg::NegOpen { .. } => true,
        wire::ClientMsg::Req { filters, .. } => filters
            .iter()
            .any(|f| (f.since.is_some() || f.until.is_some()) && f.limit.is_some_and(|l| l > 0)),
        _ => false,
    }
}

/// The method of the stored events of a `REQ` answer: `Probe` for the one filter of step 3 of the probe of collect
/// (`until` and `limit` 1, nothing else), else `Req`.
fn req_method(filters: &[Filter]) -> Method {
    match filters {
        [f] if f.until.is_some()
            && f.limit == Some(1)
            && f.since.is_none()
            && f.ids.is_none()
            && f.authors.is_none()
            && f.kinds.is_none()
            && f.tags.is_empty() =>
        {
            Method::Probe
        }
        _ => Method::Req,
    }
}

/// A subscription that asks no stored event: every filter has `limit` 0, as a live subscription of collect.
fn live_only(filters: &[Filter]) -> bool {
    !filters.is_empty() && filters.iter().all(|f| f.limit == Some(0))
}

/// The shared listener and the path of each relay, by relay; an error names the first entry of `ports` that cannot
/// be served.
fn placed(
    ports: &[Paths],
    normal: usize,
    hostile: &[Hostile],
) -> io::Result<Vec<Option<(usize, String)>>> {
    let mut on_port = vec![None; normal + hostile.len()];
    for (p, paths) in ports.iter().enumerate() {
        for (at, relay) in paths {
            let mode = relay.checked_sub(normal).and_then(|j| hostile.get(j));
            let path = match at {
                At::Exact(path) | At::Below(path) => path.as_str(),
                At::Default => "/",
            };
            let what = if !path.starts_with('/') || path.contains('?') {
                Some(format!("path {path:?} is not a path without a query"))
            } else if matches!(at, At::Below(_)) && path.ends_with('/') {
                // `/` below it is every path: that is the default.
                Some(format!("path {path} below a relay ends with /"))
            } else if paths.iter().filter(|(other, _)| other == at).count() > 1 {
                Some(format!("{at:?} is twice on shared listener {p}"))
            } else if let Some(why) = mode.and_then(needs_own_listener) {
                Some(format!("relay {relay}: {why}"))
            } else {
                match on_port.get(*relay) {
                    None => Some(format!("relay {relay} does not exist")),
                    Some(Some(_)) => Some(format!("relay {relay} has two paths")),
                    Some(None) => None,
                }
            };
            if let Some(what) = what {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, what));
            }
            on_port[*relay] = Some((p, path.to_owned()));
        }
    }
    Ok(on_port)
}

/// Why a relay in `mode` cannot have a path on a shared listener; `None`: it can.
fn needs_own_listener(mode: &Hostile) -> Option<&'static str> {
    match mode {
        Hostile::BrokenAaaa | Hostile::TwoPorts(_) => Some("its mode binds listeners of its own"),
        // The shared listener gives a relay only the requests of the paths that reach it.
        Hostile::CatchAll { .. } => Some("CatchAll answers on every path of its listener"),
        Hostile::Rebind(Redirect::Chain(_)) => {
            Some("Rebind(Chain) redirects to /hop/<k> of its listener")
        }
        _ => None,
    }
}

/// A listener on `127.0.0.1` and a socket bound, not listening, on the same port of `::1`: a connection to it is
/// refused. Another process may hold that IPv6 port, so a few ports are tried.
fn bind_v4_beside_closed_v6() -> io::Result<(Listener, (SocketAddr, TcpSocket))> {
    let mut last = io::Error::from(io::ErrorKind::AddrInUse);
    for _ in 0..16 {
        let listener = listen_on((Ipv4Addr::LOCALHOST, 0).into())?;
        let v6 = SocketAddr::from((Ipv6Addr::LOCALHOST, listener.socket.local_addr()?.port()));
        let socket = TcpSocket::new_v6()?;
        match socket.bind(v6) {
            Ok(()) => return Ok((listener, (v6, socket))),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// A socket of the family of `addr`.
fn socket_for(addr: SocketAddr) -> io::Result<TcpSocket> {
    if addr.is_ipv4() {
        TcpSocket::new_v4()
    } else {
        TcpSocket::new_v6()
    }
}

/// A listening socket and a second descriptor of it. Dropped, it shuts the socket down before its descriptors
/// close: a child process that any thread of this process starts holds a copy of every descriptor from its fork to
/// its exec (the `cargo metadata` of a replay test), and while one copy is open a socket that is only closed still
/// listens, and a dial to a killed relay connects. std has `shutdown` only on a `TcpStream`; on a listening socket the
/// call stops the listening and resets the connections not yet accepted.
struct Listener {
    socket: TcpListener,
    stop: std::net::TcpStream,
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = self.stop.shutdown(std::net::Shutdown::Read);
    }
}

/// A free port of `ip`, which must be a loopback address: a test serves nobody else.
fn loopback(ip: Ipv4Addr) -> io::Result<SocketAddr> {
    if ip.is_loopback() {
        return Ok((ip, 0).into());
    }
    let what = format!("{ip} is not a loopback address");
    Err(io::Error::new(io::ErrorKind::InvalidInput, what))
}

/// A listener on `addr`; port 0 takes a free port. The backlog of `TcpListener::bind`. With `SO_REUSEPORT`, so
/// `kill` can bind its hold beside it and `restart` can listen again beside the hold; with `SO_REUSEADDR`, so the
/// closed connections of the port in `TIME_WAIT` do not stop it.
fn listen_on(addr: SocketAddr) -> io::Result<Listener> {
    let socket = socket_for(addr)?;
    socket.set_reuseaddr(true)?;
    socket.set_reuseport(true)?;
    socket.bind(addr)?;
    let socket = socket.listen(1024)?;
    let stop = std::net::TcpStream::from(socket.as_fd().try_clone_to_owned()?);
    Ok(Listener { socket, stop })
}

/// A socket bound to the port of a killed listener, not listening: a dial is refused, and while it lives no other
/// socket of the host takes the port. Without it the listener of another test, bound to port 0, or the local end of
/// a connect can take the freed port, and `restart` fails with `AddrInUse`. `SO_REUSEPORT` alone: a bound
/// socket with `SO_REUSEADDR` that does not listen lets any socket with `SO_REUSEADDR` bind and listen beside it, as
/// `std::net::TcpListener::bind` does, and a dial then connects to that one. Only a socket of this user with
/// `SO_REUSEPORT` binds beside it: `restart`. `None` when the bind fails: `restart` then binds as without it.
fn hold(addr: SocketAddr) -> Option<TcpSocket> {
    let socket = socket_for(addr).ok()?;
    socket.set_reuseport(true).ok()?;
    socket.bind(addr).ok()?;
    Some(socket)
}

impl Drop for Handle {
    fn drop(&mut self) {
        for relay in &self.shared.relays {
            for task in lock(relay).tasks.drain(..) {
                task.abort();
            }
        }
        for port in &self.shared.ports {
            if let Some(task) = lock(&port.task).take() {
                task.abort();
            }
        }
    }
}

struct Shared {
    relays: Vec<Mutex<Relay>>,
    /// The history store of each relay that has one (`Server::spawn_history_on`); it never changes.
    held: Vec<Option<Held>>,
    pushed: Mutex<Vec<Pushed>>,
    /// The streamed events of `Flood` and `BadSigs` get a line of `pushed` (`Handle::forget_streamed`).
    keep_streamed: AtomicBool,
    /// `Handle::close_history`.
    history_closed: AtomicBool,
    corpus: Vec<Event>,
    period: Option<Duration>,
    started: Instant,
    served_log: Option<ServedLog>,
    ports: Vec<PathPort>,
}

/// A listener that several relays share, each at its path (`Server::spawn_with_paths`).
struct PathPort {
    addr: SocketAddr,
    paths: Arc<Paths>,
    /// The accept loop, which owns the connection tasks; `None` after `Handle::kill`.
    task: Mutex<Option<JoinHandle<()>>>,
    /// The port while killed (`hold`).
    held: Mutex<Option<TcpSocket>>,
}

struct Relay {
    /// The listener: its own, or the shared one of `path`.
    addr: SocketAddr,
    /// The shared listener and the own path of the relay on it (`Handle::url`); `None`: its own listener serves every
    /// path.
    path: Option<(usize, String)>,
    /// The second listener of `Hostile::TwoPorts`.
    second: Option<SocketAddr>,
    nip11: Option<Value>,
    date: Option<Says>,
    /// The NIP-11 GETs that got a document.
    nip11_gets: u64,
    class: Class,
    /// Sorted newest first, one copy per id. A deque: a new event goes in at the front, which takes constant time, so
    /// a relay that is published hundreds of events a second over a whole load test row keeps up (row 7).
    stored: VecDeque<Event>,
    /// In the NIP-77 set beside `stored`, never served (`hostile::Holding`).
    announced: Vec<Event>,
    /// The events that a `Hostile::LateRead` relay took and does not serve yet.
    unindexed: Vec<Event>,
    depth_from: u64,
    /// The rate of `Hostile::Flood` (signed events) or `Hostile::BadSigs` (wrong signatures) at spawn: a restart
    /// streams these, whatever `Handle::set_hostile` set later.
    streamed: Option<(u32, bool)>,
    /// The mode of a new connection (`Handle::set_hostile`).
    hostile: Option<Hostile>,
    /// `Hostile::BrokenAaaa`: the IPv6 address on the port of `addr` and its bound socket that does not listen.
    v6: Option<(SocketAddr, TcpSocket)>,
    /// `Handle::stop_backend`: every upgrade gets HTTP 503.
    backend_down: bool,
    /// `Hostile::LimitConn`: the open connections per client address that the limit let through.
    open: HashMap<IpAddr, usize>,
    conns: HashMap<u64, Conn>,
    next_conn: u64,
    /// The corpus index of the next live push; a restart goes on from it.
    next_live: usize,
    /// The number of the next event of `Hostile::Flood` or `Hostile::BadSigs`; a restart goes on from it.
    next_streamed: u64,
    counters: Counters,
    /// The first history request the relay received (`asks_history`): load test row 3 starts its clock at it.
    history_at: Option<Instant>,
    /// The accept loop, which owns the connection tasks, and the live pusher.
    tasks: Vec<JoinHandle<()>>,
    /// The ports of the own listeners while killed (`hold`).
    held: Vec<TcpSocket>,
}

struct Conn {
    /// The mode of the relay when the connection opened.
    mode: Option<Hostile>,
    tx: mpsc::UnboundedSender<Out>,
    /// Live events queued and not yet taken by the writer.
    queued: Arc<AtomicUsize>,
    /// The pings of `Handle::ping` with no pong yet.
    pinged: usize,
    subs: HashMap<String, Vec<Filter>>,
    negs: HashMap<String, neg::Session>,
    /// The NIP-42 challenge of the connection, whether it was sent, and the keys that answered it.
    challenge: String,
    challenged: bool,
    authed: Vec<PubKey>,
    /// `Hostile::CloseAfter`: the events that it sent in answer to `ids`.
    bodies: usize,
    /// The listener: 1 for the second one of `Hostile::TwoPorts`.
    port: usize,
}

enum Out {
    Frame(Vec<u8>),
    /// A frame that carries copies: their served-log lines are written once it has left.
    Copies(Vec<u8>, Method, Vec<EventId>),
    /// A live copy: counted in `Conn::queued` until the writer takes it.
    Live(Vec<u8>, EventId),
    /// A live copy of `Handle::feed`: its bytes stay reserved until its served-log line is written.
    Fed(Vec<u8>, EventId, Reserved),
    Close,
}

impl Conn {
    fn send_text(&self, msg: &[u8]) {
        // An error means the connection is ending; its task removes it.
        let _ = self.tx.send(Out::Frame(wire::text_frame(msg)));
    }

    fn send_copies(&self, msg: &[u8], method: Method, ids: Vec<EventId>) {
        let _ = self
            .tx
            .send(Out::Copies(wire::text_frame(msg), method, ids));
    }

    fn send_event(&self, sub: &str, event: &Event, method: Method) {
        self.send_copies(&wire::event_msg(sub, event), method, vec![event.id]);
    }
}

/// NIP-01 order: newest first, and the lowest id first within one second.
fn newest_first(e: &Event) -> (std::cmp::Reverse<u64>, EventId) {
    (std::cmp::Reverse(e.created_at), e.id)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The key under which NIP-01 keeps one version of a replaceable or addressable event; `None` for the other kinds.
fn replace_key(e: &Event) -> Option<(PubKey, Kind, &str)> {
    let d = || {
        let tag = e.tags.iter().find(|t| t.first().is_some_and(|n| n == "d"));
        tag.and_then(|t| t.get(1)).map_or("", String::as_str)
    };
    match e.kind.class() {
        Some(KindClass::Replaceable) => Some((e.pubkey, e.kind, "")),
        Some(KindClass::Addressable) => Some((e.pubkey, e.kind, d())),
        _ => None,
    }
}

const DUPLICATE: &str = "duplicate: this relay holds this event or a newer version";

impl Relay {
    /// Keeps the time of the first history request (`asks_history`), refused or not.
    fn note_history(&mut self, msg: &Result<wire::ClientMsg, wire::Refused>) {
        if self.history_at.is_none() && msg.as_ref().is_ok_and(asks_history) {
            self.history_at = Some(Instant::now());
        }
    }

    fn url(&self) -> String {
        let path = self.path.as_ref().map_or("", |(_, p)| p.as_str());
        format!("ws://{}{path}", self.addr)
    }

    /// Sends the event to every subscription that matches; an invalid event is no copy, so it has no served-log
    /// line. With `budget`, a copy is sent only while its frame fits in it.
    fn push_live(&mut self, event: &Event, valid: bool, budget: Option<&LiveBudget>) {
        for conn in self.conns.values() {
            let buffer = match conn.mode {
                Some(Hostile::DropWhenUnread { buffer }) => buffer,
                _ => usize::MAX,
            };
            let view = View {
                mode: conn.mode.as_ref(),
                depth_from: self.depth_from,
                authed: &conn.authed,
                port: conn.port,
            };
            for (sub, filters) in &conn.subs {
                if !filters.iter().any(|f| view.shows(f, event, Access::Req)) {
                    continue;
                }
                if let Some(budget) = budget {
                    let frame = wire::text_frame(&wire::event_msg(sub, event));
                    match budget.reserve(frame.len()) {
                        // An error means the connection is ending: the frame is dropped, and its bytes come back.
                        Some(reserved) => drop(conn.tx.send(Out::Fed(frame, event.id, reserved))),
                        None => self.counters.skipped += 1,
                    }
                } else if conn.queued.load(Ordering::Relaxed) >= buffer {
                    self.counters.skipped += 1;
                    self.counters.dropped.push(Instant::now());
                } else if valid {
                    conn.queued.fetch_add(1, Ordering::Relaxed);
                    let msg = wire::event_msg(sub, event);
                    let _ = conn.tx.send(Out::Live(wire::text_frame(&msg), event.id));
                } else {
                    conn.send_text(&wire::event_msg(sub, event));
                }
            }
        }
    }

    /// The answer of a `Hostile::Refuse` relay to a request instead of the normal one, after the request is
    /// counted.
    fn refusal(&mut self, mode: Option<&Hostile>, sub: &str, neg: bool) -> Option<Vec<u8>> {
        let now = Instant::now();
        let recent = self
            .counters
            .requests
            .iter()
            .rev()
            .take_while(|t| now.duration_since(**t) < hostile::MINUTE)
            .count();
        self.counters.requests.push(now);
        match mode {
            Some(Hostile::Refuse(Refusal::Notice(text))) => Some(wire::notice_msg(text)),
            Some(Hostile::Refuse(Refusal::RateLimited { per_minute })) if recent >= *per_minute => {
                Some(if neg {
                    wire::neg_err_msg(sub, hostile::RATE_LIMITED)
                } else {
                    wire::closed_msg(sub, hostile::RATE_LIMITED)
                })
            }
            _ => None,
        }
    }

    /// Stores the event by the NIP-01 rules: one copy per id, and one version per replaceable or addressable key,
    /// the newest (the lowest id in one second). Returns whether it was stored.
    fn store(&mut self, e: &Event) -> bool {
        if let Some(key) = replace_key(e)
            && let Some(at) = self.stored.iter().position(|s| replace_key(s) == Some(key))
        {
            if newest_first(&self.stored[at]) <= newest_first(e) {
                return false;
            }
            self.stored.remove(at);
        }
        match self
            .stored
            .binary_search_by_key(&newest_first(e), newest_first)
        {
            Ok(_) => false,
            Err(at) => {
                self.stored.insert(at, e.clone());
                true
            }
        }
    }

    /// An `EVENT` write on a connection of `mode`: `OK`, then a taken event goes to the open subscriptions; an
    /// ephemeral one is not stored.
    fn write(
        &mut self,
        mode: Option<&Hostile>,
        authed: bool,
        tx: &mpsc::UnboundedSender<Out>,
        id: &str,
        raw: &[u8],
    ) {
        self.counters
            .events
            .extend(bigbrotr_core::parse(raw).map(|p| p.event));
        let (fresh, text) = match hostile::admit_write(mode, authed, raw) {
            Err(reason) => (None, Err(reason)),
            Ok(e) if mode == Some(&Hostile::LateRead) => {
                self.unindexed.push(e);
                (None, Ok(""))
            }
            Ok(e) if e.kind.class() == Some(KindClass::Ephemeral) || self.store(&e) => {
                (Some(e), Ok(""))
            }
            Ok(_) => (None, Ok(DUPLICATE)),
        };
        let ok = match text {
            Ok(text) => wire::ok_msg(id, true, text),
            Err(reason) => wire::ok_msg(id, false, reason),
        };
        let _ = tx.send(Out::Frame(wire::text_frame(&ok)));
        if let Some(e) = fresh {
            self.push_live(&e, true, None);
        }
    }

    /// The answer to an HTTP request that is not an upgrade, on the listener `local`.
    fn http_answer(&mut self, req: &HttpRequest, local: SocketAddr) -> Vec<u8> {
        if !req.wants_nip11() {
            return http::not_found();
        }
        let route = req.route();
        match &self.hostile {
            Some(Hostile::Rebind(redirect)) => {
                if let Some(location) = hostile::location(redirect, route, local) {
                    return http::redirect(&location);
                }
            }
            Some(Hostile::CatchAll {
                nip11_root_only: true,
                ..
            }) if route != "/" => return http::not_found(),
            _ => {}
        }
        match hostile::document(
            self.hostile.as_ref(),
            self.nip11.as_ref(),
            self.nip11_gets + 1,
        ) {
            Some(doc) => {
                self.nip11_gets += 1;
                http::document(&doc, self.date.as_ref().map(|says| says()))
            }
            None => http::not_found(),
        }
    }

    fn on_msg(&mut self, conn: u64, msg: Result<wire::ClientMsg, wire::Refused>) {
        self.note_history(&msg);
        let Some(mode) = self.conns.get(&conn).map(|c| c.mode.clone()) else {
            return;
        };
        let refused = match &msg {
            Ok(wire::ClientMsg::Req { sub, .. } | wire::ClientMsg::Count { sub, .. }) => {
                self.refusal(mode.as_ref(), sub, false)
            }
            Ok(wire::ClientMsg::NegOpen { sub, .. }) => self.refusal(mode.as_ref(), sub, true),
            _ => None,
        };
        let Some(c) = self.conns.get_mut(&conn) else {
            return;
        };
        if let Some(answer) = refused {
            c.send_text(&answer);
            return;
        }
        // A copy: the `AUTH` branch adds to the keys while the view is held.
        let authed = c.authed.clone();
        let view = View {
            mode: mode.as_ref(),
            depth_from: self.depth_from,
            authed: &authed,
            port: c.port,
        };
        match msg {
            Ok(wire::ClientMsg::Req { sub, filters }) => {
                self.counters.reqs.push(Req {
                    sub: sub.clone(),
                    filters: filters.clone(),
                });
                if let Some(answer) =
                    hostile::refused_req(mode.as_ref(), !authed.is_empty(), &sub, &filters)
                {
                    // A refused `REQ` ends a subscription of the same id that was open (NIP-01: a `REQ` replaces it).
                    c.subs.remove(&sub);
                    c.send_text(&answer);
                    return;
                }
                let mut filters = filters;
                if mode == Some(Hostile::IgnoreUntil) {
                    for f in &mut filters {
                        f.until = None;
                    }
                }
                if let Some(Hostile::Huge { bytes }) = mode {
                    c.send_text(&wire::event_msg(&sub, &hostile::huge(bytes, &sub)));
                }
                if let Some(Hostile::OversizedTwoForms { kind, created_at }) = mode {
                    let e = hostile::oversized(kind, created_at);
                    c.send_text(&wire::event_msg(&sub, &e));
                    c.send_text(&hostile::escaped_msg(&sub, &e));
                }
                let first = self
                    .stored
                    .iter()
                    .find(|e| filters.iter().any(|f| view.shows(f, e, Access::Req)));
                if let (Some(Hostile::Malformed), Some(base)) = (&mode, first) {
                    let (rejected, extra_key) = hostile::malformed(&sub, base);
                    for case in rejected {
                        c.send_text(&case);
                    }
                    c.send_copies(&extra_key, Method::Req, vec![base.id]);
                }
                // Each filter takes its own `limit` of matching events; the answer is their union, each once.
                let mut take = vec![false; self.stored.len()];
                for f in &filters {
                    let matching = self
                        .stored
                        .iter()
                        .enumerate()
                        .filter(|(_, e)| view.shows(f, e, Access::Req));
                    for (i, _) in matching.take(hostile::page(mode.as_ref(), f)) {
                        take[i] = true;
                    }
                }
                let method = req_method(&filters);
                let by_id = filters.iter().all(|f| f.ids.is_some());
                for (e, _) in self.stored.iter().zip(take).filter(|(_, t)| *t) {
                    if by_id && let Some(Hostile::CloseAfter { bodies }) = mode {
                        if c.bodies >= bodies {
                            let _ = c.tx.send(Out::Close);
                            return;
                        }
                        c.bodies += 1;
                    }
                    c.send_event(&sub, e, method);
                    if mode == Some(Hostile::ForgedCopy) {
                        c.send_text(&wire::event_msg(&sub, &hostile::forged(e)));
                    }
                }
                let no_eose = match &mode {
                    Some(Hostile::NoEose) => true,
                    Some(Hostile::NoEoseOf { sub: of }) => sub.starts_with(of),
                    _ => false,
                };
                if !no_eose {
                    c.send_text(&wire::eose_msg(&sub));
                    self.counters.eoses += 1;
                }
                // Registered under the same lock as the answer, so every live push comes after the stored events
                // and the `EOSE`.
                c.subs.insert(sub, filters);
            }
            Ok(wire::ClientMsg::Close { sub }) => {
                if c.subs.remove(&sub).is_some_and(|f| live_only(&f)) {
                    self.counters.live_closes.push(Instant::now());
                }
                self.counters.closes += 1;
            }
            Ok(wire::ClientMsg::Count { sub, filters }) => match self.class {
                Class::Nip77(Nip77 { count: true, .. }) => {
                    // Every stored event that matches a filter, once; `limit` does not cut a count.
                    let n = self
                        .stored
                        .iter()
                        .filter(|e| filters.iter().any(|f| view.shows(f, e, Access::Req)))
                        .count();
                    c.send_text(&wire::count_msg(&sub, n));
                }
                Class::Nip77(_) | Class::Paged => {
                    c.send_text(&wire::closed_msg(&sub, "unsupported: COUNT"));
                }
            },
            Ok(wire::ClientMsg::NegOpen { sub, filter, msg }) => {
                // A new NEG-OPEN on an open subscription id replaces its session (NIP-77).
                c.negs.remove(&sub);
                let refused = hostile::refused_neg(mode.as_ref(), !c.authed.is_empty(), &filter);
                let answer = match (self.class, refused) {
                    (Class::Nip77(_), Some(reason)) => Err(reason.to_owned()),
                    (Class::Nip77(limits), None) => {
                        let stored = self
                            .stored
                            .iter()
                            .filter(|e| view.shows(&filter, e, Access::Set));
                        let announced = self.announced.iter().filter(|e| filter.matches(e));
                        let members: Vec<(u64, EventId)> = stored
                            .chain(announced)
                            .map(|e| (e.created_at, e.id))
                            .collect();
                        neg::Session::open(&members, limits)
                            .and_then(|mut s| s.answer(&msg).map(|a| (s, a)))
                    }
                    (Class::Paged, _) => Err("error: NIP-77 is not served".to_owned()),
                };
                match answer {
                    Ok((session, (out, ids))) => {
                        c.send_copies(&wire::neg_msg(&sub, &out), Method::Neg, ids);
                        c.negs.insert(sub, session);
                    }
                    Err(reason) => c.send_text(&wire::neg_err_msg(&sub, &reason)),
                }
            }
            Ok(wire::ClientMsg::Auth { id, event }) => {
                let sent = bigbrotr_core::parse(&event).map(|p| p.event);
                self.counters.auths.extend(sent);
                let answer = if c.challenged {
                    hostile::authenticate(&event, &c.challenge)
                } else {
                    Err("error: AUTH is not served")
                };
                match answer {
                    Ok(key) => {
                        c.authed.push(key);
                        c.send_text(&wire::ok_msg(&id, true, ""));
                    }
                    Err(reason) => c.send_text(&wire::ok_msg(&id, false, reason)),
                }
            }
            Ok(wire::ClientMsg::Event { id, event }) => {
                let authed = !c.authed.is_empty();
                if hostile::wants_auth_to_write(mode.as_ref(), authed) && !c.challenged {
                    c.challenged = true;
                    c.send_text(&wire::auth_msg(&c.challenge));
                }
                let tx = c.tx.clone();
                self.write(mode.as_ref(), authed, &tx, &id, &event);
            }
            Ok(wire::ClientMsg::NegMsg { sub, msg }) => {
                let answer = match c.negs.get_mut(&sub) {
                    Some(session) => session.answer(&msg),
                    None => Err("closed: no open reconciliation".to_owned()),
                };
                match answer {
                    Ok((out, ids)) => c.send_copies(&wire::neg_msg(&sub, &out), Method::Neg, ids),
                    Err(reason) => {
                        c.negs.remove(&sub);
                        c.send_text(&wire::neg_err_msg(&sub, &reason));
                    }
                }
            }
            Ok(wire::ClientMsg::NegClose { sub }) => {
                c.negs.remove(&sub);
            }
            Err(wire::Refused {
                sub: Some(sub),
                neg: true,
                reason,
            }) => {
                c.negs.remove(&sub);
                c.send_text(&wire::neg_err_msg(&sub, &reason));
            }
            Err(wire::Refused {
                sub: Some(sub),
                neg: false,
                reason,
            }) => c.send_text(&wire::closed_msg(&sub, &reason)),
            Err(wire::Refused {
                sub: None, reason, ..
            }) => c.send_text(&wire::notice_msg(&reason)),
        }
    }
}

/// Starts the relay on its listeners: the first, and the second of `Hostile::TwoPorts`.
fn start(shared: &Arc<Shared>, relay: usize, listeners: Vec<Listener>) {
    let mut tasks: Vec<JoinHandle<()>> = listeners
        .into_iter()
        .enumerate()
        .map(|(port, l)| tokio::spawn(accept(shared.clone(), To::Relay(relay, port), l)))
        .collect();
    if let Some(period) = shared.period
        && !shared.corpus.is_empty()
    {
        tasks.push(tokio::spawn(live(shared.clone(), relay, period)));
    }
    let mut r = lock(&shared.relays[relay]);
    if let Some((per_s, valid)) = r.streamed
        && let Some(period) = Rate::live(f64::from(per_s)).period()
    {
        tasks.push(tokio::spawn(stream(
            shared.clone(),
            relay,
            period,
            per_s,
            valid,
        )));
    }
    r.tasks.extend(tasks);
}

/// Starts the shared listener `p`; the live pushes of its relays start with each relay (`start`).
fn start_port(shared: &Arc<Shared>, p: usize, listener: Listener) {
    let paths = shared.ports[p].paths.clone();
    let task = tokio::spawn(accept(shared.clone(), To::Paths(paths), listener));
    *lock(&shared.ports[p].task) = Some(task);
}

/// Where a listener sends its connections.
#[derive(Clone)]
enum To {
    /// A relay and the number of the listener: 1 for the second one of `Hostile::TwoPorts`, else 0.
    Relay(usize, usize),
    /// The relay of the path of the request.
    Paths(Arc<Paths>),
}

async fn accept(shared: Arc<Shared>, to: To, listener: Listener) {
    // Owned here, so aborting this task drops every connection of the listener, and the listener (`Listener`).
    let mut conns = JoinSet::new();
    loop {
        if let Ok((tcp, _)) = listener.socket.accept().await {
            conns.spawn(serve(shared.clone(), to.clone(), tcp));
        }
        while conns.try_join_next().is_some() {}
    }
}

async fn live(shared: Arc<Shared>, relay: usize, period: Duration) {
    let mut ticks = tokio::time::interval_at(Instant::now() + period, period);
    loop {
        let at = ticks.tick().await;
        let mut r = lock(&shared.relays[relay]);
        let event = &shared.corpus[r.next_live % shared.corpus.len()];
        r.next_live = r.next_live.wrapping_add(1);
        r.push_live(event, true, None);
        lock(&shared.pushed).push(Pushed {
            relay,
            id: event.id,
            at,
        });
    }
}

/// The live events of `Hostile::Flood` (signed) or `Hostile::BadSigs` (wrong signatures), one each period.
async fn stream(shared: Arc<Shared>, relay: usize, period: Duration, per_s: u32, valid: bool) {
    let keys = fixtures::keys();
    let mut ticks = tokio::time::interval_at(Instant::now() + period, period);
    loop {
        let at = ticks.tick().await;
        let n = {
            let mut r = lock(&shared.relays[relay]);
            r.next_streamed += 1;
            r.next_streamed - 1
        };
        // Signed outside the lock: a Flood relay signs thousands of events a second.
        let event = hostile::streamed(&keys, n, per_s, valid);
        lock(&shared.relays[relay]).push_live(&event, valid, None);
        if shared.keep_streamed.load(Ordering::Relaxed) {
            lock(&shared.pushed).push(Pushed {
                relay,
                id: event.id,
                at,
            });
        }
    }
}

/// One client connection: on a shared listener the request head and its path, which names the relay; the proxy of
/// `Hostile::LimitConn`; the request head, then an HTTP answer, or the upgrade by tokio-tungstenite and the frames of
/// `wire`.
async fn serve(shared: Arc<Shared>, to: To, mut tcp: TcpStream) {
    // Each message goes out at once: Nagle and a delayed ACK would hold small answers for 40 ms.
    let _ = tcp.set_nodelay(true);
    let (Ok(local), Ok(peer)) = (tcp.local_addr(), tcp.peer_addr()) else {
        return;
    };
    // Logs `close` when this task ends, however it ends.
    let _logged = shared.served_log.as_ref().map(|log| {
        log.connection(local, peer, served::Conn::Open);
        Logged { log, local, peer }
    });
    let (relay, port, routed) = match to {
        To::Relay(relay, port) => (relay, port, None),
        To::Paths(paths) => {
            let Some((head, request)) = http::read_head(&mut tcp).await else {
                return;
            };
            let Some(relay) = reached(&paths, request.route()) else {
                let _ = tcp.write_all(&http::not_found()).await;
                let _ = tcp.shutdown().await;
                return;
            };
            (relay, 0, Some((head, request)))
        }
    };
    let mode = lock(&shared.relays[relay]).hostile.clone();
    let mut over = None;
    // The place of the connection in the count of its address. It goes back before the bytes that end the
    // connection for the client, the HTTP answer or the close frame: a client that read them finds the place free.
    // Else it goes back when the task ends, however it ends.
    let mut counted = match (&mode, tcp.peer_addr()) {
        (
            Some(Hostile::LimitConn {
                per_address,
                over: o,
            }),
            Ok(peer),
        ) => {
            let mut r = lock(&shared.relays[relay]);
            let open = r.open.entry(peer.ip()).or_default();
            if *open < *per_address {
                *open += 1;
                Some(Counted {
                    shared: &shared,
                    relay,
                    ip: peer.ip(),
                })
            } else {
                over = Some(*o);
                None
            }
        }
        _ => None,
    };
    if over == Some(Over::Drop) {
        // The proxy reads until the client goes and never answers: the request never reaches the relay.
        let _ = tokio::io::copy(&mut tcp, &mut tokio::io::sink()).await;
        return;
    }
    let (mut rd, mut wr) = tcp.into_split();
    let read = match routed {
        Some(read) => Some(read),
        None => http::read_head(&mut rd).await,
    };
    let Some((head, request)) = read else {
        return;
    };
    let answer = {
        let mut r = lock(&shared.relays[relay]);
        r.counters.http.push(request.clone());
        // The proxy answers a GET, as an upgrade, with 503 when it is over the limit or its backend is gone.
        let unavailable = r.backend_down || over == Some(Over::Http503);
        (!request.is_upgrade()).then(|| {
            if unavailable {
                http::unavailable()
            } else {
                r.http_answer(&request, local)
            }
        })
    };
    if let Some(answer) = answer {
        drop(counted);
        let _ = wr.write_all(&answer).await;
        let _ = wr.shutdown().await;
        return;
    }
    let (tx, mut rx) = mpsc::unbounded_channel();
    let queued = Arc::new(AtomicUsize::new(0));
    let mut registered = None;
    let upgrade = |_: &Request, response| {
        let mut r = lock(&shared.relays[relay]);
        r.counters.upgrades.push(Instant::now());
        // `Server::spawn` and `Handle::set_hostile` refused a refusal that gives no answer.
        let refusal = if r.backend_down || over == Some(Over::Http503) {
            hostile::unavailable()
        } else if let Some(Hostile::Refuse(Refusal::Upgrade {
            status,
            retry_after_s,
            headers,
        })) = &mode
        {
            hostile::upgrade_refusal(*status, *retry_after_s, headers)
        } else {
            None
        };
        if let Some(refusal) = refusal {
            return Err(refusal);
        }
        // Registered under the lock that read `backend_down`: `stop_backend` closes every connection that got 101.
        // Its frames wait in the channel until the writer runs.
        let id = r.next_conn;
        r.next_conn += 1;
        let challenge = format!("replay-{relay}-{id}");
        let challenged = hostile::challenges(mode.as_ref(), port);
        if challenged {
            let _ = tx.send(Out::Frame(wire::text_frame(&wire::auth_msg(&challenge))));
        }
        let conn = Conn {
            mode: mode.clone(),
            tx: tx.clone(),
            queued: queued.clone(),
            subs: HashMap::new(),
            negs: HashMap::new(),
            challenge,
            challenged,
            authed: Vec::new(),
            bodies: 0,
            pinged: 0,
            port,
        };
        r.conns.insert(id, conn);
        registered = Some(id);
        Ok(response)
    };
    // The handshake reads the head again. The client sends no frame before the upgrade answer, so neither the head
    // nor the handshake buffers a byte of the first frame.
    let stream = tokio::io::join(std::io::Cursor::new(head).chain(rd), wr);
    let accepted = tokio_tungstenite::accept_hdr_async(stream, upgrade).await;
    let (Ok(ws), Some(id)) = (accepted, registered) else {
        // The 101 failed to leave after the connection was registered.
        if let Some(id) = registered {
            lock(&shared.relays[relay]).conns.remove(&id);
        }
        return;
    };
    let (read_side, mut wr) = ws.into_inner().into_inner();
    let (_, rd) = read_side.into_inner();
    let read = async {
        // The connection log names a connection live once, at its first live subscription.
        let mut logged_live = false;
        let mut frames = FrameReader::new(BufReader::new(rd));
        loop {
            match frames.next().await {
                Ok(Incoming::Text(text)) => {
                    let msg = wire::parse_client(&text);
                    match &shared.held[relay] {
                        Some(held) => on_held(&shared, relay, id, held, msg).await,
                        None => lock(&shared.relays[relay]).on_msg(id, msg),
                    }
                    let r = lock(&shared.relays[relay]);
                    let live = r
                        .conns
                        .get(&id)
                        .is_some_and(|c| c.subs.values().any(|f| live_only(f)));
                    if live
                        && !logged_live
                        && let Some(log) = &shared.served_log
                    {
                        logged_live = true;
                        log.connection(local, peer, served::Conn::Live);
                    }
                }
                Ok(Incoming::Ping(payload)) => {
                    lock(&shared.relays[relay]).counters.pings += 1;
                    if mode != Some(Hostile::NoPong) {
                        let _ = tx.send(Out::Frame(wire::pong_frame(&payload)));
                    }
                }
                Ok(Incoming::Pong) => {
                    if let Some(conn) = lock(&shared.relays[relay]).conns.get_mut(&id) {
                        conn.pinged = conn.pinged.saturating_sub(1);
                    }
                }
                Ok(Incoming::Close) | Err(_) => break,
            }
        }
        let _ = tx.send(Out::Close);
        // The writer ends the connection once the close frame is out.
        std::future::pending::<()>().await;
    };
    // The URL the client dialled: the second listener of `TwoPorts` has its own, and on a shared listener the path
    // of the request names it.
    let url = if lock(&shared.relays[relay]).path.is_some() {
        format!("ws://{local}{}", request.route())
    } else {
        format!("ws://{local}")
    };
    let slow = match mode {
        Some(Hostile::Slow { bytes_per_s }) => Some(bytes_per_s.max(1)),
        _ => None,
    };
    let write = async {
        // When a `Slow` relay may write its next bytes.
        let mut next = Instant::now();
        while let Some(out) = rx.recv().await {
            // `_reserved` lives to the end of this turn of the loop: past the write and the served-log line.
            let (bytes, copies, last, _reserved) = match out {
                Out::Frame(bytes) => (bytes, None, false, None),
                Out::Copies(bytes, method, ids) => (bytes, Some((method, ids)), false, None),
                Out::Live(bytes, id) => {
                    queued.fetch_sub(1, Ordering::Relaxed);
                    (bytes, Some((Method::Live, vec![id])), false, None)
                }
                Out::Fed(bytes, id, reserved) => {
                    (bytes, Some((Method::Live, vec![id])), false, Some(reserved))
                }
                Out::Close => {
                    drop(counted.take());
                    (wire::close_frame(), None, true, None)
                }
            };
            let written = match slow {
                None => wr.write_all(&bytes).await,
                Some(per_s) => {
                    let mut written = Ok(());
                    for chunk in bytes.chunks(per_s) {
                        tokio::time::sleep_until(next).await;
                        written = wr.write_all(chunk).await;
                        next = Instant::now() + Duration::from_secs(1);
                        if written.is_err() {
                            break;
                        }
                    }
                    written
                }
            };
            if written.is_err() || last {
                break;
            }
            if let (Some(log), Some((method, ids))) = (&shared.served_log, copies)
                && log.append(&url, method, &ids).is_err()
            {
                lock(&shared.relays[relay]).counters.served_log_failures += 1;
            }
        }
    };
    tokio::select! {
        () = read => {}
        () = write => {}
    }
    lock(&shared.relays[relay]).conns.remove(&id);
}

/// The part of a message to a relay with a history store that reads the store.
enum Read {
    Req {
        sub: String,
        filters: Vec<Filter>,
    },
    Count {
        sub: String,
        filters: Vec<Filter>,
    },
    NegOpen {
        sub: String,
        filter: Filter,
        msg: Vec<u8>,
        limits: Nip77,
    },
    NegMsg {
        sub: String,
        msg: Vec<u8>,
        session: neg::Session,
    },
}

/// A NEG session after a message: its answer and the ids the answer announces.
type Answered = (neg::Session, (Vec<u8>, Vec<EventId>));

/// The answer of a `Read`, to send under the lock of the relay.
enum Answer {
    Req {
        sub: String,
        filters: Vec<Filter>,
        events: io::Result<Vec<(EventId, Vec<u8>)>>,
    },
    Count {
        sub: String,
        count: io::Result<usize>,
    },
    Neg {
        sub: String,
        answer: Result<Answered, String>,
    },
}

impl Read {
    /// Runs on a blocking thread: the reads of the store hold no lock.
    fn answer(self, held: &Held) -> Answer {
        let store = &held.store;
        match self {
            Read::Req { sub, filters } => Answer::Req {
                events: store.req(held.rank, &filters),
                sub,
                filters,
            },
            Read::Count { sub, filters } => Answer::Count {
                count: store.count(held.rank, &filters),
                sub,
            },
            Read::NegOpen {
                sub,
                filter,
                msg,
                limits,
            } => Answer::Neg {
                answer: store
                    .neg_open(held.rank, &filter, limits)
                    .and_then(|mut s| s.answer(&msg).map(|a| (s, a))),
                sub,
            },
            Read::NegMsg {
                sub,
                msg,
                mut session,
            } => Answer::Neg {
                answer: session.answer(&msg).map(|a| (session, a)),
                sub,
            },
        }
    }
}

const READ_ONLY: &str = "blocked: this relay serves a history store and takes no write";
const HISTORY_CLOSED: &str = "blocked: the history of this relay is closed";

/// One message to a relay with a history store (docs/spec/code.md#history-store): under the lock of the relay the
/// counters and the parts that read no store, then the reads on a blocking thread with no lock held, so a cold read
/// never holds a live push, then the answer under the lock. The connection reads its next message after this, so its
/// answers keep the order of its messages.
async fn on_held(
    shared: &Arc<Shared>,
    relay: usize,
    conn: u64,
    held: &Held,
    msg: Result<wire::ClientMsg, wire::Refused>,
) {
    if shared.history_closed.load(Ordering::Relaxed)
        && let Ok(m) = &msg
        && asks_history(m)
    {
        lock(&shared.relays[relay]).refuse_history(conn, m);
        return;
    }
    let read = lock(&shared.relays[relay]).before_read(conn, msg);
    let Some(read) = read else {
        return;
    };
    let held = held.clone();
    // A panic of a read is a defect of the store code; the message then gets no answer.
    let Ok(answer) = tokio::task::spawn_blocking(move || read.answer(&held)).await else {
        return;
    };
    lock(&shared.relays[relay]).after_read(conn, answer);
}

impl Relay {
    /// The answer of a closed history (`Handle::close_history`) to a history request. A refused `REQ` ends the open
    /// subscription of its id, as any `REQ` replaces it.
    fn refuse_history(&mut self, conn: u64, msg: &wire::ClientMsg) {
        let Some(c) = self.conns.get_mut(&conn) else {
            return;
        };
        let answer = match msg {
            wire::ClientMsg::NegOpen { sub, .. } => {
                c.negs.remove(sub);
                wire::neg_err_msg(sub, HISTORY_CLOSED)
            }
            wire::ClientMsg::Req { sub, .. } => {
                c.subs.remove(sub);
                wire::closed_msg(sub, HISTORY_CLOSED)
            }
            wire::ClientMsg::Count { sub, .. } => wire::closed_msg(sub, HISTORY_CLOSED),
            _ => return,
        };
        c.send_text(&answer);
    }

    /// The part of `on_held` under the lock before the reads: `None` when the message is answered here.
    fn before_read(
        &mut self,
        conn: u64,
        msg: Result<wire::ClientMsg, wire::Refused>,
    ) -> Option<Read> {
        self.note_history(&msg);
        let read = match msg {
            Ok(wire::ClientMsg::Req { sub, filters }) => {
                self.refusal(None, &sub, false);
                self.counters.reqs.push(Req {
                    sub: sub.clone(),
                    filters: filters.clone(),
                });
                // The `REQ` replaces an open subscription of its id from now on.
                self.conns.get_mut(&conn)?.subs.remove(&sub);
                Read::Req { sub, filters }
            }
            Ok(wire::ClientMsg::Count { sub, filters })
                if matches!(self.class, Class::Nip77(Nip77 { count: true, .. })) =>
            {
                self.refusal(None, &sub, false);
                Read::Count { sub, filters }
            }
            Ok(wire::ClientMsg::NegOpen { sub, filter, msg }) => {
                let Class::Nip77(limits) = self.class else {
                    self.on_msg(conn, Ok(wire::ClientMsg::NegOpen { sub, filter, msg }));
                    return None;
                };
                self.refusal(None, &sub, true);
                self.conns.get_mut(&conn)?.negs.remove(&sub);
                Read::NegOpen {
                    sub,
                    filter,
                    msg,
                    limits,
                }
            }
            Ok(wire::ClientMsg::NegMsg { sub, msg }) => {
                let c = self.conns.get_mut(&conn)?;
                let Some(session) = c.negs.remove(&sub) else {
                    c.send_text(&wire::neg_err_msg(&sub, "closed: no open reconciliation"));
                    return None;
                };
                Read::NegMsg { sub, msg, session }
            }
            Ok(wire::ClientMsg::Event { id, .. }) => {
                let c = self.conns.get(&conn)?;
                c.send_text(&wire::ok_msg(&id, false, READ_ONLY));
                return None;
            }
            other => {
                self.on_msg(conn, other);
                return None;
            }
        };
        Some(read)
    }

    /// The part of `on_held` under the lock after the reads. A read that failed answers `CLOSED` or `NEG-ERR`, never
    /// a part of the events.
    fn after_read(&mut self, conn: u64, answer: Answer) {
        let Some(c) = self.conns.get_mut(&conn) else {
            return;
        };
        let failed = |e: io::Error| format!("error: store: {e}");
        match answer {
            Answer::Req {
                sub,
                filters,
                events: Ok(events),
            } => {
                let method = req_method(&filters);
                for (id, json) in events {
                    c.send_copies(&wire::event_json_msg(&sub, &json), method, vec![id]);
                }
                c.send_text(&wire::eose_msg(&sub));
                self.counters.eoses += 1;
                // Under the same lock as the answer, so every live push comes after the stored events and the `EOSE`.
                c.subs.insert(sub, filters);
            }
            Answer::Req {
                sub,
                events: Err(e),
                ..
            } => c.send_text(&wire::closed_msg(&sub, &failed(e))),
            Answer::Count { sub, count } => match count {
                Ok(n) => c.send_text(&wire::count_msg(&sub, n)),
                Err(e) => c.send_text(&wire::closed_msg(&sub, &failed(e))),
            },
            Answer::Neg { sub, answer } => match answer {
                Ok((session, (out, ids))) => {
                    c.send_copies(&wire::neg_msg(&sub, &out), Method::Neg, ids);
                    c.negs.insert(sub, session);
                }
                Err(reason) => c.send_text(&wire::neg_err_msg(&sub, &reason)),
            },
        }
    }
}

/// A connection in the connection log: dropping it logs its `close`.
struct Logged<'a> {
    log: &'a ServedLog,
    local: SocketAddr,
    peer: SocketAddr,
}

impl Drop for Logged<'_> {
    fn drop(&mut self) {
        self.log
            .connection(self.local, self.peer, served::Conn::Close);
    }
}

/// One connection that a `Hostile::LimitConn` limit let through; dropping it gives its place back.
struct Counted<'a> {
    shared: &'a Shared,
    relay: usize,
    ip: IpAddr,
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        let mut r = lock(&self.shared.relays[self.relay]);
        if let Some(open) = r.open.get_mut(&self.ip) {
            *open = open.saturating_sub(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Property: when the accept task of a listener ends, as `Handle::kill` ends it, a dial to its address is refused,
    /// also while a second descriptor of its socket is open: a child process holds one from its fork to its
    /// exec. Source of truth: the connect result of the operating system.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_ended_listener_refuses_beside_a_copy() {
        let config = Config {
            corpus: Vec::new(),
            relays: 1,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        };
        let handle = Server::spawn(config).await.unwrap();
        let listener = listen_on((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
        let addr = listener.socket.local_addr().unwrap();
        let copy = listener.socket.as_fd().try_clone_to_owned().unwrap();
        let task = tokio::spawn(accept(handle.shared.clone(), To::Relay(0, 0), listener));
        TcpStream::connect(addr).await.unwrap();
        task.abort();
        let _ = task.await;
        let refused = TcpStream::connect(addr).await.unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::ConnectionRefused);
        drop(copy);
    }
}
