//! Fake relays on real sockets, with hostile modes, for tests and the load test. Never in the binary or the image.
//!
//! `Server::spawn` starts one listener per relay on `127.0.0.1`. Every relay holds every event of the corpus and
//! answers `REQ` with the stored events that match (newest first, NIP-01), then `EOSE`, then live events. A relay of
//! class `nip77` also answers `COUNT` (NIP-45) and `NEG-*` (NIP-77) like strfry. It speaks its own encoding
//! (`wire`), so it shares no code with `net` (docs/spec/code.md#replay). The served log has a line per copy sent.
//! A relay also takes `EVENT` writes by the NIP-01 storage rules, and answers a request that is not an upgrade with
//! its NIP-11 document (`Handle::set_nip11`) or 404 (`http`).
//! A hostile relay (`Hostile`) plays one mode of the table of docs/spec/code.md#replay among the normal ones.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bigbrotr_core::policy::KindClass;
use bigbrotr_core::{Event, EventId, Kind, PubKey};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::handshake::server::Request;

// The dependency set of v0.2: cargo warns on a dependency that no code uses. Each line goes when code uses its crate.
use clap as _;

pub mod fixtures;
mod hostile;
mod http;
mod neg;
mod served;
mod wire;

use hostile::{Access, View};
pub use hostile::{Hostile, Pair, Redirect, Refusal};
pub use http::HttpRequest;
use served::Method;
pub use served::ServedLog;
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

/// How a relay serves history beside paged `REQ` (docs/spec/collect.md#class).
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
}

impl Default for Nip77 {
    fn default() -> Self {
        Self {
            max_sync: 1_000_000,
            frame_max: 500_000,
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
    /// Live events a `Hostile::DropWhenUnread` relay did not send because the connection had its buffer full.
    pub skipped: u64,
    /// Frames that left but whose served-log lines failed to write: each one makes the log short.
    pub served_log_failures: u64,
    /// Every HTTP request, the upgrades too, with its path and headers, on every listener.
    pub http: Vec<HttpRequest>,
}

pub struct Server;

impl Server {
    pub async fn spawn(config: Config) -> io::Result<Handle> {
        let Config {
            corpus,
            relays: normal,
            rate,
            hostile,
            classes,
            served_log,
        } = config;
        let count = normal + hostile.len();
        for mode in &hostile {
            if let Hostile::Refuse(Refusal::Upgrade { status, .. }) = *mode
                && hostile::upgrade_refusal(status, None, false).is_none()
            {
                let what = format!("upgrade refusal status {status} is not 400 to 599");
                return Err(io::Error::new(io::ErrorKind::InvalidInput, what));
            }
        }
        for class in &classes {
            if let Class::Nip77(n) = class
                && n.frame_max < 4096
            {
                let what = format!("frame_max {} is below 4096", n.frame_max);
                return Err(io::Error::new(io::ErrorKind::InvalidInput, what));
            }
        }
        let mut stored = corpus.clone();
        stored.sort_by_key(newest_first);
        stored.dedup_by_key(|e| e.id);
        let mut relays = Vec::with_capacity(count);
        let mut listeners = Vec::with_capacity(count);
        for i in 0..count {
            let mode = i.checked_sub(normal).map(|j| hostile[j].clone());
            let mut ports = vec![TcpListener::bind(("127.0.0.1", 0)).await?];
            if let Some(Hostile::TwoPorts(_)) = mode {
                ports.push(TcpListener::bind(("127.0.0.1", 0)).await?);
            }
            let held = hostile::hold(mode.as_ref(), &stored);
            relays.push(Mutex::new(Relay {
                addr: ports[0].local_addr()?,
                second: ports.get(1).map(TcpListener::local_addr).transpose()?,
                nip11: None,
                nip11_gets: 0,
                class: classes
                    .get(i)
                    .copied()
                    .unwrap_or(Class::Nip77(Nip77::default())),
                stored: held.stored,
                announced: held.announced,
                depth_from: held.depth_from,
                hostile: mode,
                conns: HashMap::new(),
                next_conn: 0,
                next_live: 0,
                next_streamed: 0,
                counters: Counters::default(),
                tasks: Vec::new(),
            }));
            listeners.push(ports);
        }
        let shared = Arc::new(Shared {
            relays,
            pushed: Mutex::new(Vec::new()),
            corpus,
            period: rate.period(),
            started: Instant::now(),
            served_log,
        });
        for (relay, ports) in listeners.into_iter().enumerate() {
            start(&shared, relay, ports);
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

    pub fn url(&self, relay: usize) -> String {
        format!("ws://{}", self.addr(relay))
    }

    pub fn urls(&self) -> Vec<String> {
        (0..self.shared.relays.len()).map(|r| self.url(r)).collect()
    }

    pub fn addr(&self, relay: usize) -> SocketAddr {
        lock(&self.shared.relays[relay]).addr
    }

    /// The second listener of a `Hostile::TwoPorts` relay.
    pub fn second_url(&self, relay: usize) -> Option<String> {
        self.second_addr(relay).map(|a| format!("ws://{a}"))
    }

    pub fn second_addr(&self, relay: usize) -> Option<SocketAddr> {
        lock(&self.shared.relays[relay]).second
    }

    /// The NIP-11 document the relay serves to a GET with `Accept: application/nostr+json` on any path; `None`, the
    /// start value, answers 404. A hostile mode may add its fields or change the answer (`Hostile`).
    pub fn set_nip11(&self, relay: usize, doc: Option<Value>) {
        lock(&self.shared.relays[relay]).nip11 = doc;
    }

    /// Stores the event on the relay, if new, and sends it to every open subscription of the relay that matches.
    pub fn publish(&self, relay: usize, event: Event) {
        let mut r = lock(&self.shared.relays[relay]);
        r.store(&event);
        r.push_live(&event, true);
        lock(&self.shared.pushed).push(Pushed {
            relay,
            id: event.id,
            at: Instant::now(),
        });
    }

    /// Every live push so far, in order.
    pub fn pushed(&self) -> Vec<Pushed> {
        lock(&self.shared.pushed).clone()
    }

    pub fn counters(&self, relay: usize) -> Counters {
        lock(&self.shared.relays[relay]).counters.clone()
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
    /// listener is closed, so a dial after it fails.
    pub async fn kill(&self, relay: usize) {
        let tasks = std::mem::take(&mut lock(&self.shared.relays[relay]).tasks);
        for task in tasks {
            task.abort();
            // A cancelled task returns once its future is dropped, and with it the listener and the connections.
            let _ = task.await;
        }
        lock(&self.shared.relays[relay]).conns.clear();
    }

    /// Starts a killed relay again on the same addresses, with the same stored events.
    pub async fn restart(&self, relay: usize) -> io::Result<()> {
        let mut ports = vec![TcpListener::bind(self.addr(relay)).await?];
        if let Some(second) = self.second_addr(relay) {
            ports.push(TcpListener::bind(second).await?);
        }
        start(&self.shared, relay, ports);
        Ok(())
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        for relay in &self.shared.relays {
            for task in lock(relay).tasks.drain(..) {
                task.abort();
            }
        }
    }
}

struct Shared {
    relays: Vec<Mutex<Relay>>,
    pushed: Mutex<Vec<Pushed>>,
    corpus: Vec<Event>,
    period: Option<Duration>,
    started: Instant,
    served_log: Option<ServedLog>,
}

struct Relay {
    addr: SocketAddr,
    /// The second listener of `Hostile::TwoPorts`.
    second: Option<SocketAddr>,
    nip11: Option<Value>,
    /// The NIP-11 GETs that got a document.
    nip11_gets: u64,
    class: Class,
    /// Sorted newest first, one copy per id.
    stored: Vec<Event>,
    /// In the NIP-77 set beside `stored`, never served (`hostile::Holding`).
    announced: Vec<Event>,
    depth_from: u64,
    hostile: Option<Hostile>,
    conns: HashMap<u64, Conn>,
    next_conn: u64,
    /// The corpus index of the next live push; a restart goes on from it.
    next_live: usize,
    /// The number of the next event of `Hostile::Flood` or `Hostile::BadSigs`; a restart goes on from it.
    next_streamed: u64,
    counters: Counters,
    /// The accept loop, which owns the connection tasks, and the live pusher.
    tasks: Vec<JoinHandle<()>>,
}

struct Conn {
    tx: mpsc::UnboundedSender<Out>,
    /// Live events queued and not yet taken by the writer.
    queued: Arc<AtomicUsize>,
    subs: HashMap<String, Vec<Filter>>,
    negs: HashMap<String, neg::Session>,
    /// The NIP-42 challenge the connection got, if any, and the keys that answered it.
    challenge: Option<String>,
    authed: Vec<PubKey>,
    /// The listener: 1 for the second one of `Hostile::TwoPorts`.
    port: usize,
}

enum Out {
    Frame(Vec<u8>),
    /// A frame that carries copies: their served-log lines are written once it has left.
    Copies(Vec<u8>, Method, Vec<EventId>),
    /// A live copy: counted in `Conn::queued` until the writer takes it.
    Live(Vec<u8>, EventId),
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
    /// Sends the event to every subscription that matches; an invalid event is no copy, so it has no served-log
    /// line.
    fn push_live(&mut self, event: &Event, valid: bool) {
        let buffer = match self.hostile {
            Some(Hostile::DropWhenUnread { buffer }) => buffer,
            _ => usize::MAX,
        };
        for conn in self.conns.values() {
            let view = View {
                mode: self.hostile.as_ref(),
                depth_from: self.depth_from,
                authed: &conn.authed,
                port: conn.port,
            };
            for (sub, filters) in &conn.subs {
                if !filters.iter().any(|f| view.shows(f, event, Access::Req)) {
                    continue;
                }
                if conn.queued.load(Ordering::Relaxed) >= buffer {
                    self.counters.skipped += 1;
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
    fn refusal(&mut self, sub: &str, neg: bool) -> Option<Vec<u8>> {
        let now = Instant::now();
        let recent = self
            .counters
            .requests
            .iter()
            .rev()
            .take_while(|t| now.duration_since(**t) < hostile::MINUTE)
            .count();
        self.counters.requests.push(now);
        match self.hostile {
            Some(Hostile::Refuse(Refusal::Notice)) => Some(wire::notice_msg(hostile::RATE_NOTICE)),
            Some(Hostile::Refuse(Refusal::RateLimited { per_minute })) if recent >= per_minute => {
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

    /// An `EVENT` write: `OK`, then a taken event goes to the open subscriptions; an ephemeral one is not stored.
    fn write(&mut self, tx: &mpsc::UnboundedSender<Out>, id: &str, raw: &[u8]) {
        let (fresh, text) = match hostile::admit_write(self.hostile.as_ref(), raw) {
            Err(reason) => (None, Err(reason)),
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
            self.push_live(&e, true);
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
                http::document(&doc)
            }
            None => http::not_found(),
        }
    }

    fn on_text(&mut self, conn: u64, text: &[u8]) {
        if !self.conns.contains_key(&conn) {
            return;
        }
        let msg = wire::parse_client(text);
        let refused = match &msg {
            Ok(wire::ClientMsg::Req { sub, .. } | wire::ClientMsg::Count { sub, .. }) => {
                self.refusal(sub, false)
            }
            Ok(wire::ClientMsg::NegOpen { sub, .. }) => self.refusal(sub, true),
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
            mode: self.hostile.as_ref(),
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
                let mut filters = filters;
                if self.hostile == Some(Hostile::IgnoreUntil) {
                    for f in &mut filters {
                        f.until = None;
                    }
                }
                if let Some(Hostile::Huge { bytes }) = self.hostile {
                    c.send_text(&wire::event_msg(&sub, &hostile::huge(bytes, &sub)));
                }
                let first = self
                    .stored
                    .iter()
                    .find(|e| filters.iter().any(|f| view.shows(f, e, Access::Req)));
                if let (Some(Hostile::Malformed), Some(base)) = (&self.hostile, first) {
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
                    for (i, _) in matching.take(f.limit.unwrap_or(usize::MAX)) {
                        take[i] = true;
                    }
                }
                for (e, _) in self.stored.iter().zip(take).filter(|(_, t)| *t) {
                    c.send_event(&sub, e, Method::Req);
                    if self.hostile == Some(Hostile::ForgedCopy) {
                        c.send_text(&wire::event_msg(&sub, &hostile::forged(e)));
                    }
                }
                c.send_text(&wire::eose_msg(&sub));
                self.counters.eoses += 1;
                // Registered under the same lock as the answer, so every live push comes after `EOSE`.
                c.subs.insert(sub, filters);
            }
            Ok(wire::ClientMsg::Close { sub }) => {
                c.subs.remove(&sub);
                self.counters.closes += 1;
            }
            Ok(wire::ClientMsg::Count { sub, filters }) => match self.class {
                Class::Nip77(_) => {
                    // Every stored event that matches a filter, once; `limit` does not cut a count.
                    let n = self
                        .stored
                        .iter()
                        .filter(|e| filters.iter().any(|f| view.shows(f, e, Access::Req)))
                        .count();
                    c.send_text(&wire::count_msg(&sub, n));
                }
                Class::Paged => c.send_text(&wire::closed_msg(&sub, "unsupported: COUNT")),
            },
            Ok(wire::ClientMsg::NegOpen { sub, filter, msg }) => {
                // A new NEG-OPEN on an open subscription id replaces its session (NIP-77).
                c.negs.remove(&sub);
                let answer = match self.class {
                    Class::Nip77(limits) => {
                        let stored = self
                            .stored
                            .iter()
                            .filter(|e| view.shows(&filter, e, Access::Set));
                        let announced = self.announced.iter().filter(|e| filter.matches(e));
                        let members: Vec<&Event> = stored.chain(announced).collect();
                        neg::Session::open(&members, limits)
                            .and_then(|mut s| s.answer(&msg).map(|a| (s, a)))
                    }
                    Class::Paged => Err("error: NIP-77 is not served".to_owned()),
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
                let answer = match &c.challenge {
                    Some(challenge) => hostile::authenticate(&event, challenge),
                    None => Err("error: AUTH is not served"),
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
                let tx = c.tx.clone();
                self.write(&tx, &id, &event);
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
fn start(shared: &Arc<Shared>, relay: usize, listeners: Vec<TcpListener>) {
    let mut tasks: Vec<JoinHandle<()>> = listeners
        .into_iter()
        .enumerate()
        .map(|(port, l)| tokio::spawn(accept(shared.clone(), relay, port, l)))
        .collect();
    if let Some(period) = shared.period
        && !shared.corpus.is_empty()
    {
        tasks.push(tokio::spawn(live(shared.clone(), relay, period)));
    }
    let mut r = lock(&shared.relays[relay]);
    if let Some(Hostile::Flood { per_s, .. } | Hostile::BadSigs { per_s }) = r.hostile
        && let Some(period) = Rate::live(f64::from(per_s)).period()
    {
        tasks.push(tokio::spawn(stream(shared.clone(), relay, period, per_s)));
    }
    r.tasks.extend(tasks);
}

async fn accept(shared: Arc<Shared>, relay: usize, port: usize, listener: TcpListener) {
    // Owned here, so aborting this task drops every connection of the listener.
    let mut conns = JoinSet::new();
    loop {
        if let Ok((tcp, _)) = listener.accept().await {
            conns.spawn(serve(shared.clone(), relay, port, tcp));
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
        r.push_live(event, true);
        lock(&shared.pushed).push(Pushed {
            relay,
            id: event.id,
            at,
        });
    }
}

/// The live events of `Hostile::Flood` (signed) or `Hostile::BadSigs` (wrong signatures), one each period.
async fn stream(shared: Arc<Shared>, relay: usize, period: Duration, per_s: u32) {
    let keys = fixtures::keys();
    let mut ticks = tokio::time::interval_at(Instant::now() + period, period);
    loop {
        let at = ticks.tick().await;
        let (n, valid) = {
            let mut r = lock(&shared.relays[relay]);
            r.next_streamed += 1;
            (
                r.next_streamed - 1,
                matches!(r.hostile, Some(Hostile::Flood { .. })),
            )
        };
        // Signed outside the lock: a Flood relay signs thousands of events a second.
        let event = hostile::streamed(&keys, n, per_s, valid);
        lock(&shared.relays[relay]).push_live(&event, valid);
        lock(&shared.pushed).push(Pushed {
            relay,
            id: event.id,
            at,
        });
    }
}

/// One client connection: the request head, then an HTTP answer, or the upgrade by tokio-tungstenite and the frames
/// of `wire`.
async fn serve(shared: Arc<Shared>, relay: usize, port: usize, tcp: TcpStream) {
    // Each message goes out at once: Nagle and a delayed ACK would hold small answers for 40 ms.
    let _ = tcp.set_nodelay(true);
    let Ok(local) = tcp.local_addr() else {
        return;
    };
    let (mut rd, mut wr) = tcp.into_split();
    let Some((head, request)) = http::read_head(&mut rd).await else {
        return;
    };
    let answer = {
        let mut r = lock(&shared.relays[relay]);
        r.counters.http.push(request.clone());
        (!request.is_upgrade()).then(|| r.http_answer(&request, local))
    };
    if let Some(answer) = answer {
        let _ = wr.write_all(&answer).await;
        let _ = wr.shutdown().await;
        return;
    }
    let mode = lock(&shared.relays[relay]).hostile.clone();
    let upgrade = |_: &Request, response| {
        lock(&shared.relays[relay])
            .counters
            .upgrades
            .push(Instant::now());
        // `Server::spawn` refused a status that gives no answer.
        let refusal = match mode {
            Some(Hostile::Refuse(Refusal::Upgrade {
                status,
                retry_after_s,
                challenge,
            })) => hostile::upgrade_refusal(status, retry_after_s, challenge),
            _ => None,
        };
        refusal.map_or(Ok(response), Err)
    };
    // The handshake reads the head again. The client sends no frame before the upgrade answer, so neither the head
    // nor the handshake buffers a byte of the first frame.
    let stream = tokio::io::join(std::io::Cursor::new(head).chain(rd), wr);
    let Ok(ws) = tokio_tungstenite::accept_hdr_async(stream, upgrade).await else {
        return;
    };
    let (read_side, mut wr) = ws.into_inner().into_inner();
    let (_, rd) = read_side.into_inner();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let queued = Arc::new(AtomicUsize::new(0));
    let id = {
        let mut r = lock(&shared.relays[relay]);
        let id = r.next_conn;
        r.next_conn += 1;
        let challenge = hostile::challenges(mode.as_ref(), port).then(|| {
            let challenge = format!("replay-{relay}-{id}");
            let _ = tx.send(Out::Frame(wire::text_frame(&wire::auth_msg(&challenge))));
            challenge
        });
        let conn = Conn {
            tx: tx.clone(),
            queued: queued.clone(),
            subs: HashMap::new(),
            negs: HashMap::new(),
            challenge,
            authed: Vec::new(),
            port,
        };
        r.conns.insert(id, conn);
        id
    };
    let read = async {
        let mut frames = FrameReader::new(BufReader::new(rd));
        loop {
            match frames.next().await {
                Ok(Incoming::Text(text)) => lock(&shared.relays[relay]).on_text(id, &text),
                Ok(Incoming::Ping(payload)) => {
                    lock(&shared.relays[relay]).counters.pings += 1;
                    if mode != Some(Hostile::NoPong) {
                        let _ = tx.send(Out::Frame(wire::pong_frame(&payload)));
                    }
                }
                Ok(Incoming::Close) | Err(_) => break,
            }
        }
        let _ = tx.send(Out::Close);
        // The writer ends the connection once the close frame is out.
        std::future::pending::<()>().await;
    };
    let url = format!("ws://{local}");
    let slow = match mode {
        Some(Hostile::Slow { bytes_per_s }) => Some(bytes_per_s.max(1)),
        _ => None,
    };
    let write = async {
        // When a `Slow` relay may write its next bytes.
        let mut next = Instant::now();
        while let Some(out) = rx.recv().await {
            let (bytes, copies, last) = match out {
                Out::Frame(bytes) => (bytes, None, false),
                Out::Copies(bytes, method, ids) => (bytes, Some((method, ids)), false),
                Out::Live(bytes, id) => {
                    queued.fetch_sub(1, Ordering::Relaxed);
                    (bytes, Some((Method::Live, vec![id])), false)
                }
                Out::Close => (wire::close_frame(), None, true),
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
