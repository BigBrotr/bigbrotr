//! Fake relays on real sockets, with hostile modes, for tests and the load test. Never in the binary or the image.
//!
//! `Server::spawn` starts one listener per relay on `127.0.0.1`. Every relay holds every event of the corpus and
//! answers `REQ` with the stored events that match (newest first, NIP-01), then `EOSE`, then live events. It speaks
//! its own encoding (`wire`), so it shares no code with `net` (docs/spec/code.md#replay).

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bigbrotr_core::{Event, EventId};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;

// The dependency set of v0.2: cargo warns on a dependency that no code uses. Each line goes when code uses its crate.
use clap as _;
use negentropy as _;

pub mod fixtures;
mod wire;

pub use wire::Filter;
use wire::{FrameReader, Incoming};

/// What the fake network serves.
pub struct Config {
    /// The events every relay holds.
    pub corpus: Vec<Event>,
    pub relays: usize,
    pub rate: Rate,
    pub hostile: Vec<Hostile>,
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

/// The hostile modes; they come at v0.2 (#520), so no value exists yet.
#[derive(Clone, Debug)]
pub enum Hostile {}

/// One event a relay pushed live: by `Rate::live` at its tick time, or by `Handle::publish`.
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
    /// WebSocket pings from clients; each one got its pong.
    pub pings: u64,
}

pub struct Server;

impl Server {
    pub async fn spawn(config: Config) -> io::Result<Handle> {
        // `Hostile` has no value before v0.2, so the list is empty.
        let Config {
            corpus,
            relays: count,
            rate,
            hostile: _,
        } = config;
        let mut stored = corpus.clone();
        stored.sort_by_key(newest_first);
        stored.dedup_by_key(|e| e.id);
        let mut relays = Vec::with_capacity(count);
        let mut listeners = Vec::with_capacity(count);
        for _ in 0..count {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
            relays.push(Mutex::new(Relay {
                addr: listener.local_addr()?,
                stored: stored.clone(),
                conns: HashMap::new(),
                next_conn: 0,
                next_live: 0,
                counters: Counters::default(),
                tasks: Vec::new(),
            }));
            listeners.push(listener);
        }
        let shared = Arc::new(Shared {
            relays,
            pushed: Mutex::new(Vec::new()),
            corpus,
            period: rate.period(),
            started: Instant::now(),
        });
        for (relay, listener) in listeners.into_iter().enumerate() {
            start(&shared, relay, listener);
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

    /// Stores the event on the relay, if new, and sends it to every open subscription of the relay that matches.
    pub fn publish(&self, relay: usize, event: Event) {
        let mut r = lock(&self.shared.relays[relay]);
        if let Err(at) = r
            .stored
            .binary_search_by_key(&newest_first(&event), newest_first)
        {
            r.stored.insert(at, event.clone());
        }
        r.push_live(&event);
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

    /// Starts a killed relay again on the same address, with the same stored events.
    pub async fn restart(&self, relay: usize) -> io::Result<()> {
        let listener = TcpListener::bind(self.addr(relay)).await?;
        start(&self.shared, relay, listener);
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
}

struct Relay {
    addr: SocketAddr,
    /// Sorted newest first, one copy per id.
    stored: Vec<Event>,
    conns: HashMap<u64, Conn>,
    next_conn: u64,
    /// The corpus index of the next live push; a restart goes on from it.
    next_live: usize,
    counters: Counters,
    /// The accept loop, which owns the connection tasks, and the live pusher.
    tasks: Vec<JoinHandle<()>>,
}

struct Conn {
    tx: mpsc::UnboundedSender<Out>,
    subs: HashMap<String, Vec<Filter>>,
}

enum Out {
    Frame(Vec<u8>),
    Close,
}

impl Conn {
    fn send_text(&self, msg: &[u8]) {
        // An error means the connection is ending; its task removes it.
        let _ = self.tx.send(Out::Frame(wire::text_frame(msg)));
    }
}

/// NIP-01 order: newest first, and the lowest id first within one second.
fn newest_first(e: &Event) -> (std::cmp::Reverse<u64>, EventId) {
    (std::cmp::Reverse(e.created_at), e.id)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Relay {
    fn push_live(&self, event: &Event) {
        for conn in self.conns.values() {
            for (sub, filters) in &conn.subs {
                if filters.iter().any(|f| f.matches(event)) {
                    conn.send_text(&wire::event_msg(sub, event));
                }
            }
        }
    }

    fn on_text(&mut self, conn: u64, text: &[u8]) {
        let Some(c) = self.conns.get_mut(&conn) else {
            return;
        };
        match wire::parse_client(text) {
            Ok(wire::ClientMsg::Req { sub, filters }) => {
                // Each filter takes its own `limit` of matching events; the answer is their union, each once.
                let mut take = vec![false; self.stored.len()];
                for f in &filters {
                    let matching = self.stored.iter().enumerate().filter(|(_, e)| f.matches(e));
                    for (i, _) in matching.take(f.limit.unwrap_or(usize::MAX)) {
                        take[i] = true;
                    }
                }
                for (e, _) in self.stored.iter().zip(take).filter(|(_, t)| *t) {
                    c.send_text(&wire::event_msg(&sub, e));
                }
                c.send_text(&wire::eose_msg(&sub));
                self.counters.eoses += 1;
                self.counters.reqs.push(Req {
                    sub: sub.clone(),
                    filters: filters.clone(),
                });
                // Registered under the same lock as the answer, so every live push comes after `EOSE`.
                c.subs.insert(sub, filters);
            }
            Ok(wire::ClientMsg::Close { sub }) => {
                c.subs.remove(&sub);
                self.counters.closes += 1;
            }
            Err(wire::Refused {
                sub: Some(sub),
                reason,
            }) => c.send_text(&wire::closed_msg(&sub, &reason)),
            Err(wire::Refused { sub: None, reason }) => c.send_text(&wire::notice_msg(&reason)),
        }
    }
}

fn start(shared: &Arc<Shared>, relay: usize, listener: TcpListener) {
    let mut tasks = vec![tokio::spawn(accept(shared.clone(), relay, listener))];
    if let Some(period) = shared.period
        && !shared.corpus.is_empty()
    {
        tasks.push(tokio::spawn(live(shared.clone(), relay, period)));
    }
    lock(&shared.relays[relay]).tasks.extend(tasks);
}

async fn accept(shared: Arc<Shared>, relay: usize, listener: TcpListener) {
    // Owned here, so aborting this task drops every connection of the relay.
    let mut conns = JoinSet::new();
    loop {
        if let Ok((tcp, _)) = listener.accept().await {
            conns.spawn(serve(shared.clone(), relay, tcp));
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
        r.push_live(event);
        lock(&shared.pushed).push(Pushed {
            relay,
            id: event.id,
            at,
        });
    }
}

/// One client connection: the HTTP upgrade by tokio-tungstenite, then the frames of `wire`.
async fn serve(shared: Arc<Shared>, relay: usize, tcp: TcpStream) {
    // Each message goes out at once: Nagle and a delayed ACK would hold small answers for 40 ms.
    let _ = tcp.set_nodelay(true);
    // The client sends no frame before the upgrade answer, so the upgrade buffers no byte of the first frame.
    let Ok(ws) = tokio_tungstenite::accept_async(tcp).await else {
        return;
    };
    let (rd, mut wr) = ws.into_inner().into_split();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let id = {
        let mut r = lock(&shared.relays[relay]);
        let id = r.next_conn;
        r.next_conn += 1;
        let conn = Conn {
            tx: tx.clone(),
            subs: HashMap::new(),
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
                    let _ = tx.send(Out::Frame(wire::pong_frame(&payload)));
                }
                Ok(Incoming::Close) | Err(_) => break,
            }
        }
        let _ = tx.send(Out::Close);
        // The writer ends the connection once the close frame is out.
        std::future::pending::<()>().await;
    };
    let write = async {
        while let Some(out) = rx.recv().await {
            let (bytes, last) = match out {
                Out::Frame(bytes) => (bytes, false),
                Out::Close => (wire::close_frame(), true),
            };
            if wr.write_all(&bytes).await.is_err() || last {
                break;
            }
        }
    };
    tokio::select! {
        () = read => {}
        () = write => {}
    }
    lock(&shared.relays[relay]).conns.remove(&id);
}
