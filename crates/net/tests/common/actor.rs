//! The harness of the actor tests: one actor against a replay relay on real loopback sockets, on a paused tokio
//! clock. The clock moves only when the runtime has nothing else to do, so every wait is on an event and no test
//! waits on the wall clock (docs/spec/code.md#tests). The wall clock of the actor is the same paused clock from a
//! fixed Unix time, so the times of the replay counters convert to the times the actor writes. The actor checks its
//! copies on a verify pool, in real time on threads of its own: tokio holds the paused clock while a check runs, and a
//! test that holds the clock for a number of turns counts them with `turn`, which waits for the checks.

// Test code: clippy.toml allows these in #[test] functions only.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::cell::RefCell;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bigbrotr_core::permit::Pool;
use bigbrotr_core::policy::LiveLists;
use bigbrotr_core::sign::Signer;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::{KindPolicy, Level, SessionId};
use bigbrotr_net::actor::{
    self, Fingerprints, Handle, Ids, Limits, Report, SessionEnd, SessionOpen, Shared,
};
use bigbrotr_net::addr::{Clock, Table};
use bigbrotr_net::auth::Identity;
use bigbrotr_net::bandwidth::Bandwidth;
use bigbrotr_net::dial::{Dns, Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_net::neg::ListRoom;
use bigbrotr_net::verify::Verify;
use bigbrotr_replay::{Config, Rate};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::time::Instant;

/// The start values, at the start value of `max_event_size` (docs/spec/config.md#event-size), but for the first piece
/// of a NIP-77 session, which names every id of its window that the lists hold.
pub(crate) fn limits() -> Limits {
    Limits {
        piece_first: u64::MAX,
        ..Limits::start(512 * 1024)
    }
}
/// The pools of the actor tests: room for every message of a test, so no test waits for a permit unless it says so.
pub(crate) const POOL_BYTES: u64 = 64 << 20;
/// The Unix time of the paused clock at its start: one minute after the `created_at` of the generated events
/// (`fixtures::SYNTHETIC_BASE`), so they fall in a recovery window.
pub(crate) const BASE_MS: i64 = (1_700_000_000 + 60) * 1_000;

thread_local! {
    /// The verify pools of the actors of the test that runs on this thread (`turn`).
    static POOLS: RefCell<Vec<Verify>> = const { RefCell::new(Vec::new()) };
}

/// A new verify pool for the actors of this test, one thread per core as in the role.
fn new_pool() -> Verify {
    let verify = Verify::per_core();
    POOLS.with(|pools| pools.borrow_mut().push(verify.clone()));
    verify
}

/// One turn of the runtime with the clock held, then more until no check runs on a verify pool of this test: a
/// check takes real time on a thread of the pool, which a loop that holds the clock for a number of turns must wait
/// for, as it waited for a check on the task of the actor.
pub(crate) async fn turn() {
    tokio::task::yield_now().await;
    while POOLS.with(|pools| pools.borrow().iter().any(|v| !v.idle())) {
        tokio::task::yield_now().await;
    }
}

/// A test that waits longer than this on the paused clock for a report has lost its actor.
const LOST: Duration = Duration::from_secs(48 * 3_600);

/// Holds the paused clock until it drops: only `tokio::time::advance` moves it. When every task waits, tokio moves a
/// paused clock to the next timer, also while bytes of a socket are on their way, which takes real time: in some µs the
/// clock can pass two pings, and the keepalive ends the socket in the middle of a message. tokio moves no clock while a
/// blocking task runs, and this one runs until the guard drops. With the clock held no timeout ends a wait: a test
/// whose report never comes ends at the time limit of the gate.
pub(crate) struct Held(std::sync::mpsc::Sender<()>);

pub(crate) fn hold_clock() -> Held {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    // The task ends when the sender drops.
    drop(tokio::task::spawn_blocking(move || rx.recv()));
    Held(tx)
}

/// The tokio clock, paused in the tests, as the monotonic clock and as Unix time from `BASE_MS`.
pub(crate) struct Paused {
    start: Instant,
    /// The sum of the steps of the Unix time (`step`).
    stepped_ms: AtomicI64,
}

impl Paused {
    pub(crate) fn new() -> Self {
        Self {
            start: Instant::now(),
            stepped_ms: AtomicI64::new(0),
        }
    }

    /// The Unix milliseconds of a tokio instant, as the actor reads them while no step moved them.
    pub(crate) fn unix_ms_at(&self, t: Instant) -> i64 {
        BASE_MS + i64::try_from((t - self.start).as_millis()).unwrap()
    }

    /// The Unix time jumps by `ms` (back when negative) and the monotonic clock does not, as the system clock does
    /// at an NTP step or a VM resume.
    pub(crate) fn step(&self, ms: i64) {
        self.stepped_ms.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for Paused {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn unix_ms(&self) -> i64 {
        self.unix_ms_at(Instant::now()) + self.stepped_ms.load(Ordering::SeqCst)
    }

    fn sleep(&self, wait: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(tokio::time::sleep(wait))
    }
}

/// Session ids 1, 2, 3, … in the order the actor takes them.
#[derive(Default)]
pub(crate) struct Counter(AtomicU64);

impl Ids for Counter {
    fn next(&self) -> Pin<Box<dyn Future<Output = SessionId> + Send + '_>> {
        let id = self.0.fetch_add(1, Ordering::Relaxed) + 1;
        Box::pin(async move { SessionId(id) })
    }
}

/// Session ids 1, 2, 3, …, one each time the test adds a permit to `open`; `asked` counts the requests.
pub(crate) struct Gate {
    pub(crate) open: Semaphore,
    pub(crate) asked: AtomicU64,
    given: AtomicU64,
}

impl Gate {
    pub(crate) fn new() -> Self {
        Self {
            open: Semaphore::new(0),
            asked: AtomicU64::new(0),
            given: AtomicU64::new(0),
        }
    }
}

impl Ids for Gate {
    fn next(&self) -> Pin<Box<dyn Future<Output = SessionId> + Send + '_>> {
        Box::pin(async move {
            self.asked.fetch_add(1, Ordering::Relaxed);
            self.open.acquire().await.unwrap().forget();
            SessionId(self.given.fetch_add(1, Ordering::Relaxed) + 1)
        })
    }
}

/// Answers each lookup with the address of the moment, if any, and sends the time of each lookup: one per connection
/// attempt.
pub(crate) struct Answer {
    ip: Arc<Mutex<Option<IpAddr>>>,
    lookups: mpsc::UnboundedSender<Instant>,
}

impl Resolve for Answer {
    async fn lookup(&self, _host: &str) -> Result<Vec<IpAddr>, Dns> {
        let _ = self.lookups.send(Instant::now());
        let ip = *self.ip.lock().unwrap();
        ip.map(|ip| vec![ip]).ok_or(Dns::NoName)
    }
}

pub(crate) struct Run {
    pub(crate) actor: Handle,
    /// The relay as the actor names it, and the per-address table of the actor: a test fills the host ceiling.
    pub(crate) url: RelayUrl,
    pub(crate) table: Table,
    /// The byte permits of the actor. The history credit is the whole history pool.
    pub(crate) pool: Pool,
    pub(crate) reports: mpsc::Receiver<Report>,
    pub(crate) lookups: mpsc::UnboundedReceiver<Instant>,
    pub(crate) clock: Arc<Paused>,
    /// The counters of the actor's table: the connections and the requests the host budget let through.
    pub(crate) metrics: NetMetrics,
    /// The address that the name of the relay has: `None` makes each next dial fail at its lookup.
    pub(crate) address: Arc<Mutex<Option<IpAddr>>>,
    /// The bandwidth budget of the actor; an actor `beside` it takes from the same one.
    pub(crate) bandwidth: Option<Bandwidth>,
    /// The verify pool of the actor; an actor `beside` it checks on the same one.
    pub(crate) verify: Verify,
    /// The reports beyond the sessions that the actor gives; an actor `beside` it gives the same.
    asks: Asks,
    /// The sessions of the `Report::Asked`s so far: `next` does not give them.
    pub(crate) asked: Vec<bigbrotr_core::SessionId>,
}

/// The parts of `Shared` that most tests leave off: the reports beyond the sessions that an actor gives
/// (`Shared::samples`, `Shared::evidence`), the key that answers NIP-42 (`Shared::auth`), the room of the NIP-77 lists,
/// and the kinds that live lists (`Shared::live_lists`).
#[derive(Clone)]
struct Asks {
    samples: bool,
    evidence: bool,
    auth: Option<Identity>,
    lists: ListRoom,
    live: Option<watch::Receiver<Arc<LiveLists>>>,
}

impl Default for Asks {
    fn default() -> Self {
        Self {
            samples: false,
            evidence: false,
            auth: None,
            lists: ListRoom::new(POOL_BYTES),
            live: None,
        }
    }
}

/// A replay server of `config` on the paused clock.
pub(crate) async fn replay(config: Config) -> bigbrotr_replay::Handle {
    bigbrotr_replay::Server::spawn(config).await.unwrap()
}

/// `relays` normal relays with `corpus`, then the hostile ones.
pub(crate) fn config(
    corpus: Vec<bigbrotr_core::Event>,
    relays: usize,
    hostile: Vec<bigbrotr_replay::Hostile>,
) -> Config {
    Config {
        corpus,
        relays,
        rate: Rate::off(),
        hostile,
        classes: Vec::new(),
        served_log: None,
    }
}

/// The actor of relay `relay` of `net`; `None` dials a name with no address.
pub(crate) fn spawn(
    net: Option<(&bigbrotr_replay::Handle, usize)>,
    gap_from_ms: Option<i64>,
) -> Run {
    spawn_at(net.map(|(net, relay)| net.addr(relay)), gap_from_ms)
}

/// The actor of the relay at `at`; `None` dials a name with no address.
pub(crate) fn spawn_at(at: Option<SocketAddr>, gap_from_ms: Option<i64>) -> Run {
    spawn_limits(at, gap_from_ms, limits())
}

/// The actor of the relay at `at` with `limits`.
pub(crate) fn spawn_limits(
    at: Option<SocketAddr>,
    gap_from_ms: Option<i64>,
    limits: Limits,
) -> Run {
    spawn_url(
        at,
        Parts::Both(gap_from_ms),
        limits,
        "ws://replay.test",
        Guard::default(),
        roomy(),
        full(),
    )
}

/// The actor of the relay at `at` that admits each copy with `policy` and `fingerprints`, as collect gives them.
pub(crate) fn spawn_admitting(
    at: SocketAddr,
    policy: KindPolicy,
    fingerprints: Fingerprints,
) -> Run {
    spawn_url(
        Some(at),
        Parts::Both(None),
        limits(),
        "ws://replay.test",
        Guard::default(),
        roomy(),
        (Arc::new(policy), fingerprints),
    )
}

/// The history part alone of the actor of the relay at `at`, on `pool` with `limits`; `Run::beside_in` adds others there.
pub(crate) fn spawn_in(at: SocketAddr, pool: Pool, limits: Limits) -> Run {
    spawn_url(
        Some(at),
        Parts::Probe,
        limits,
        "ws://replay.test",
        Guard::default(),
        (pool, Arc::new(Counter::default()), None),
        full(),
    )
}

/// As `spawn_in`, on pools of its own, with the cut `page` that collect stored of the relay.
pub(crate) fn spawn_kept(at: SocketAddr, page: u32, limits: Limits) -> Run {
    spawn_url(
        Some(at),
        Parts::Kept(page),
        limits,
        "ws://replay.test",
        Guard::default(),
        roomy(),
        full(),
    )
}

/// The actor of a `wss` relay behind the TLS front at `front` (`common::tls`), with `limits`: its URL names
/// `relay.test`, the name of the front's certificate, and its guard trusts the test CA.
pub(crate) fn spawn_wss(front: SocketAddr, limits: Limits) -> Run {
    let guard = Guard::default().with_roots(crate::common::tls::roots());
    spawn_url(
        Some(front),
        Parts::Both(None),
        limits,
        "wss://relay.test",
        guard,
        roomy(),
        full(),
    )
}

/// The actor of the relay at `at`, with its byte permits from `pool` and its session ids from `ids`: a test that
/// makes the actor wait for room or for an id.
pub(crate) fn spawn_with(at: SocketAddr, pool: Pool, ids: Arc<dyn Ids>) -> Run {
    spawn_url(
        Some(at),
        Parts::Both(None),
        limits(),
        "ws://replay.test",
        Guard::default(),
        (pool, ids, None),
        full(),
    )
}

/// The pools of `POOL_BYTES` with the whole history pool as the credit, the ids 1, 2, 3, …, and no bandwidth budget.
pub(crate) fn roomy() -> (Pool, Arc<dyn Ids>, Option<Bandwidth>) {
    let pool = Pool::new(POOL_BYTES, POOL_BYTES, POOL_BYTES);
    pool.credit().set(POOL_BYTES);
    (pool, Arc::new(Counter::default()), None)
}

/// Every kind at `full` and no known id: every copy gets the full check, as before collect gives its map.
fn full() -> (Arc<KindPolicy>, Fingerprints) {
    (Arc::new(KindPolicy::all(Level::Full)), Arc::new(|_| None))
}

/// The state of a relay that an earlier probe found to answer a question that names no id.
pub(crate) fn answers() -> actor::Stored {
    actor::Stored {
        broad_filters_refused: Some(false),
        ..actor::Stored::default()
    }
}

/// Which parts of an actor run: both, with the start of the live gap (`actor::spawn`), or only the history part
/// (`actor::spawn_probe`), or that part with the stored cut of the relay.
#[derive(Clone, Copy)]
enum Parts {
    Both(Option<i64>),
    Probe,
    Kept(u32),
    /// Both, from what an actor before it left in the status row.
    Stored(actor::Stored),
}

impl Parts {
    fn spawn<R: bigbrotr_net::dial::Resolve + Send + Sync + 'static>(
        self,
        url: RelayUrl,
        relay: bigbrotr_core::RelayId,
        shared: Shared<R>,
        pool: Pool,
        sink: actor::Sink,
    ) -> Handle {
        match self {
            Self::Both(gap_from_ms) => {
                let stored = actor::Stored {
                    gap_from_ms,
                    ..answers()
                };
                let sinks = actor::Sinks {
                    live: sink.clone(),
                    history: sink,
                };
                actor::spawn(relay, url, stored, shared, pool, sinks)
            }
            Self::Stored(stored) => {
                let sinks = actor::Sinks {
                    live: sink.clone(),
                    history: sink,
                };
                actor::spawn(relay, url, stored, shared, pool, sinks)
            }
            Self::Probe => actor::spawn_probe(relay, url, answers(), shared, pool, sink),
            Self::Kept(page) => {
                let stored = actor::Stored {
                    page: Some(page),
                    ..answers()
                };
                actor::spawn_probe(relay, url, stored, shared, pool, sink)
            }
        }
    }
}

/// The actor of the relay at `at` under `bandwidth`, with `limits`: both parts with no live gap, or only the history
/// part. A copy whose id `known` knows gets the fingerprint check, as collect gives the map of the copies it has.
pub(crate) fn spawn_budget(
    at: SocketAddr,
    live: bool,
    limits: Limits,
    bandwidth: Option<Bandwidth>,
    known: Fingerprints,
) -> Run {
    spawn_url(
        Some(at),
        if live {
            Parts::Both(None)
        } else {
            Parts::Probe
        },
        limits,
        "ws://replay.test",
        Guard::default(),
        {
            let (pool, ids, _) = roomy();
            (pool, ids, bandwidth)
        },
        (Arc::new(KindPolicy::all(Level::Full)), known),
    )
}

/// The history part alone of the actor of the relay at `at` (`actor::spawn_probe`).
pub(crate) fn spawn_probe(at: SocketAddr) -> Run {
    spawn_url(
        Some(at),
        Parts::Probe,
        limits(),
        "ws://replay.test",
        Guard::default(),
        roomy(),
        full(),
    )
}

/// The actor of `origin` (scheme and host), on the port of `at`, whose NIP-77 sessions ask no samples.
fn spawn_url(
    at: Option<SocketAddr>,
    parts: Parts,
    limits: Limits,
    origin: &str,
    guard: Guard,
    rooms: (Pool, Arc<dyn Ids>, Option<Bandwidth>),
    admits: (Arc<KindPolicy>, Fingerprints),
) -> Run {
    spawn_shared(
        at,
        parts,
        limits,
        origin,
        guard,
        rooms,
        admits,
        Asks::default(),
    )
}

/// The actor of the relay at `at` with `limits`, whose NIP-77 sessions ask collect for their samples
/// (`Shared::samples`): the test answers each `Report::Samples`.
pub(crate) fn spawn_sampling(at: SocketAddr, limits: Limits) -> Run {
    spawn_shared(
        Some(at),
        Parts::Both(None),
        limits,
        "ws://replay.test",
        Guard::default(),
        roomy(),
        full(),
        Asks {
            samples: true,
            ..Asks::default()
        },
    )
}

/// `spawn_sampling`, with the start of the live gap and the levels of `policy`: an actor with every kind of session.
pub(crate) fn spawn_every_session(
    at: SocketAddr,
    gap_from_ms: Option<i64>,
    policy: KindPolicy,
) -> Run {
    spawn_shared(
        Some(at),
        Parts::Both(gap_from_ms),
        limits(),
        "ws://replay.test",
        Guard::default(),
        roomy(),
        (Arc::new(policy), Arc::new(|_| None)),
        Asks {
            samples: true,
            ..Asks::default()
        },
    )
}

/// The history part alone of the actor of the relay at `at` with `limits`, which takes its permits from `pool` and its
/// room for the NIP-77 lists from `lists`, as the actors of one process do; with `samples` as `spawn_sampling`.
pub(crate) fn spawn_rooms(
    at: SocketAddr,
    limits: Limits,
    (pool, lists): (Pool, ListRoom),
    samples: bool,
) -> Run {
    let (_, ids, bandwidth) = roomy();
    spawn_shared(
        Some(at),
        Parts::Probe,
        limits,
        "ws://replay.test",
        Guard::default(),
        (pool, ids, bandwidth),
        full(),
        Asks {
            samples,
            lists,
            ..Asks::default()
        },
    )
}

/// The actor of the relay at `at` (both parts, no live gap) that reports its dials, the first answer of each live
/// `REQ` and the deliveries of its sockets (`Shared::evidence`); so does each actor `beside` it.
pub(crate) fn spawn_evidence(at: SocketAddr) -> Run {
    spawn_evidence_parts(at, Parts::Both(None))
}

/// `spawn_evidence`, the history part alone: no report of a live socket shares the channel.
pub(crate) fn spawn_history_evidence(at: SocketAddr) -> Run {
    spawn_evidence_parts(at, Parts::Probe)
}

/// The actor of the relay at `at`, with the start of its live gap, whose sockets answer NIP-42 with `signer`
/// (`Shared::auth`); `None` never answers.
pub(crate) fn spawn_auth(at: SocketAddr, gap_from_ms: Option<i64>, signer: Option<Signer>) -> Run {
    spawn_auth_parts(
        at,
        Parts::Both(gap_from_ms),
        signer.map(|s| identity(s, None)),
    )
}

/// The key of an installation whose clock is off by `offset_s`.
pub(crate) fn identity(signer: Signer, offset_s: Option<i64>) -> Identity {
    Identity::new(Arc::new(signer), watch::channel(offset_s).1)
}

/// The actor of the relay at `at` (both parts) under the default policy of collect, from what is `stored` of the relay:
/// it lists the kinds of `live` in its live `REQ`, answers NIP-42 with `auth`, and reports its evidence. `at` with no
/// address: the name of the relay has none.
pub(crate) fn spawn_stored(
    at: Option<SocketAddr>,
    stored: actor::Stored,
    auth: Option<Identity>,
    live: Option<watch::Receiver<Arc<LiveLists>>>,
) -> Run {
    spawn_shared(
        at,
        Parts::Stored(stored),
        limits(),
        "ws://replay.test",
        Guard::default(),
        roomy(),
        (
            Arc::new(KindPolicy::new(&[], Level::Full).unwrap()),
            Arc::new(|_| None),
        ),
        Asks {
            auth,
            evidence: true,
            live,
            ..Asks::default()
        },
    )
}

/// `spawn_auth`, the history part alone.
pub(crate) fn spawn_history_auth(at: SocketAddr, signer: Option<Signer>) -> Run {
    spawn_history_identity(at, signer.map(|s| identity(s, None)))
}

pub(crate) fn spawn_history_identity(at: SocketAddr, auth: Option<Identity>) -> Run {
    spawn_auth_parts(at, Parts::Probe, auth)
}

fn spawn_auth_parts(at: SocketAddr, parts: Parts, auth: Option<Identity>) -> Run {
    spawn_shared(
        Some(at),
        parts,
        limits(),
        "ws://replay.test",
        Guard::default(),
        roomy(),
        full(),
        Asks {
            auth,
            ..Asks::default()
        },
    )
}

/// The actor of the relay at `at` (both parts) under the default policy of collect, that lists the kinds of `live` in
/// its live `REQ`, reports its evidence, and answers NIP-42 with `signer`.
pub(crate) fn spawn_listing(
    at: SocketAddr,
    signer: Option<Signer>,
    live: watch::Receiver<Arc<LiveLists>>,
) -> Run {
    spawn_shared(
        Some(at),
        Parts::Both(None),
        limits(),
        "ws://replay.test",
        Guard::default(),
        roomy(),
        (
            Arc::new(KindPolicy::new(&[], Level::Full).unwrap()),
            Arc::new(|_| None),
        ),
        Asks {
            auth: signer.map(|s| identity(s, None)),
            evidence: true,
            live: Some(live),
            ..Asks::default()
        },
    )
}

fn spawn_evidence_parts(at: SocketAddr, parts: Parts) -> Run {
    spawn_shared(
        Some(at),
        parts,
        limits(),
        "ws://replay.test",
        Guard::default(),
        roomy(),
        full(),
        Asks {
            evidence: true,
            ..Asks::default()
        },
    )
}

/// The actor of the Tor relay `ws://<onion>`, dialled by `guard`, which reports its evidence. The resolver answers the
/// name with the address of the relay itself, `at`: an actor that asks it connects, and `Run::lookups` shows the
/// lookup.
pub(crate) fn spawn_onion(onion: &str, guard: Guard, at: SocketAddr) -> Run {
    spawn_shared(
        Some(at),
        Parts::Both(None),
        limits(),
        &format!("ws://{onion}"),
        guard,
        roomy(),
        full(),
        Asks {
            evidence: true,
            ..Asks::default()
        },
    )
}

/// `spawn_url`, with the reports of `asks`.
#[allow(clippy::too_many_arguments)]
fn spawn_shared(
    at: Option<SocketAddr>,
    parts: Parts,
    limits: Limits,
    origin: &str,
    guard: Guard,
    (pool, ids, bandwidth): (Pool, Arc<dyn Ids>, Option<Bandwidth>),
    (policy, fingerprints): (Arc<KindPolicy>, Fingerprints),
    asks: Asks,
) -> Run {
    // Before the actor exists: a thread that is at a callsite of the actor while another thread installs the
    // subscriber can keep that callsite off for the whole process (`common::log`).
    crate::common::log::install();
    let clock = Arc::new(Paused::new());
    let (tx, lookups) = mpsc::unbounded_channel();
    let (port, ip) = at.map_or((7777, None), |at| (at.port(), Some(at.ip())));
    let address = Arc::new(Mutex::new(ip));
    let metrics = NetMetrics::default();
    let table = Table::new(clock.clone(), &metrics);
    let verify = new_pool();
    let shared = Shared {
        guard,
        resolver: Arc::new(Answer {
            ip: address.clone(),
            lookups: tx,
        }),
        table: table.clone(),
        clock: clock.clone(),
        ids,
        limits,
        lists: asks.lists.clone(),
        policy,
        live_lists: asks.live.clone(),
        fingerprints,
        verify: verify.clone(),
        bandwidth: bandwidth.clone(),
        samples: asks.samples,
        evidence: asks.evidence,
        asks: Default::default(),
        auth: asks.auth.clone(),
    };
    let url = canonical(&format!("{origin}:{port}")).unwrap();
    let (sink, reports) = mpsc::channel(64);
    let actor = parts.spawn(
        url.clone(),
        bigbrotr_core::RelayId(7),
        shared,
        pool.clone(),
        sink,
    );
    Run {
        actor,
        url,
        table,
        pool,
        reports,
        lookups,
        clock,
        metrics,
        address,
        bandwidth,
        verify,
        asks,
        asked: Vec::new(),
    }
}

impl Run {
    /// The room of the NIP-77 lists of the actor.
    pub(crate) fn lists(&self) -> &ListRoom {
        &self.asks.lists
    }

    /// The next report. A NIP-77 session goes on as with room for every id: the test takes each of its pieces, and passes
    /// its need sample.
    pub(crate) async fn next(&mut self) -> Report {
        let mut report = self.unjudged().await;
        if let Report::Checked { reply, .. } = &mut report
            && let Some(reply) = reply.take()
        {
            let _ = reply.send(actor::Judged::Passed);
        }
        report
    }

    /// `next`, with the reply of a `Report::Checked` left to the test.
    pub(crate) async fn unjudged(&mut self) -> Report {
        let mut report = loop {
            let report = tokio::time::timeout(LOST, self.reports.recv())
                .await
                .expect("no report from the actor")
                .expect("the actor ended");
            match report {
                Report::Asked { session } => self.asked.push(session),
                // No body of a piece is asked: the test plays a collect that got each one from another relay.
                Report::Bodies { reply, .. } => {
                    let _ = reply.send(actor::Next::Listed);
                }
                other => break other,
            }
        };
        if let Report::Need { ids, reply, .. } = &mut report {
            let reply = std::mem::replace(reply, tokio::sync::oneshot::channel().0);
            let _ = reply.send(actor::Took {
                taken: true,
                wanted: u64::try_from(ids.len()).unwrap(),
                room: u64::MAX,
                full: false,
            });
        }
        report
    }

    /// The next report, with the paused clock held: the actor reads each frame at the instant the test wrote it, and no
    /// timer of the actor fires before a frame that came earlier.
    pub(crate) async fn held(&mut self) -> Report {
        let _clock = hold_clock();
        self.next().await
    }

    pub(crate) async fn open(&mut self) -> SessionOpen {
        match self.next().await {
            Report::SessionOpen(o) => o,
            other => panic!("want a session open, got {other:?}"),
        }
    }

    pub(crate) async fn end(&mut self) -> SessionEnd {
        match self.next().await {
            Report::SessionEnd(e) => e,
            other => panic!("want a session end, got {other:?}"),
        }
    }

    /// The reports until the next session end, without it.
    pub(crate) async fn until_end(&mut self) -> (Vec<Report>, SessionEnd) {
        let mut before = Vec::new();
        loop {
            match self.next().await {
                Report::SessionEnd(e) => return (before, e),
                other => before.push(other),
            }
        }
    }

    /// `stop`; the reports it gives, up to the end of the actor.
    pub(crate) async fn stop(mut self, why: bigbrotr_net::actor::Stop) -> Vec<Report> {
        self.actor.stop(why);
        self.actor.join().await;
        let mut rest = Vec::new();
        while let Ok(r) = self.reports.try_recv() {
            if !matches!(r, Report::Asked { .. }) {
                rest.push(r);
            }
        }
        rest
    }
}

/// Unix seconds of Unix milliseconds, rounded down: the times of a NIP-01 filter.
pub(crate) fn unix_s(ms: i64) -> u64 {
    u64::try_from(ms.div_euclid(1000)).unwrap()
}

impl Run {
    /// A second actor beside this one, as in one collect process: the relay `relay` at `at`, under the same host
    /// name (`replay.test`), on the same per-address table and clock; its own resolver, session ids, pool and reports.
    pub(crate) fn beside(&self, at: SocketAddr, relay: bigbrotr_core::RelayId) -> Run {
        let parts = (roomy().0, limits());
        self.beside_parts(("replay.test", at), relay, Parts::Both(None), parts)
    }

    /// The history part alone of an actor of the relay `relay` at `at`, of another host, on the pool of this one.
    pub(crate) fn beside_in(
        &self,
        at: SocketAddr,
        relay: bigbrotr_core::RelayId,
        limits: Limits,
    ) -> Run {
        let host = format!("r{}.replay.test", relay.0);
        self.beside_parts(
            (&host, at),
            relay,
            Parts::Probe,
            (self.pool.clone(), limits),
        )
    }

    /// The history part alone of an actor of the relay at `at` beside this one, as `bigbrotr relay check` beside a
    /// running actor of the same relay: same table and clock.
    pub(crate) fn beside_probe(&self, at: SocketAddr) -> Run {
        let relay = bigbrotr_core::RelayId(8);
        let parts = (roomy().0, limits());
        self.beside_parts(("replay.test", at), relay, Parts::Probe, parts)
    }

    fn beside_parts(
        &self,
        (host, at): (&str, SocketAddr),
        relay: bigbrotr_core::RelayId,
        parts: Parts,
        (pool, limits): (Pool, Limits),
    ) -> Run {
        let url = canonical(&format!("ws://{host}:{}", at.port())).unwrap();
        let ids = Arc::new(Counter::default());
        let (policy, fingerprints) = full();
        let (tx, lookups) = mpsc::unbounded_channel();
        let address = Arc::new(Mutex::new(Some(at.ip())));
        let shared = Shared {
            guard: Guard::default(),
            resolver: Arc::new(Answer {
                ip: address.clone(),
                lookups: tx,
            }),
            table: self.table.clone(),
            clock: self.clock.clone(),
            ids,
            limits,
            lists: self.asks.lists.clone(),
            policy,
            live_lists: self.asks.live.clone(),
            fingerprints,
            verify: self.verify.clone(),
            bandwidth: self.bandwidth.clone(),
            samples: self.asks.samples,
            evidence: self.asks.evidence,
            asks: Default::default(),
            auth: self.asks.auth.clone(),
        };
        let (sink, reports) = mpsc::channel(64);
        let actor = parts.spawn(url.clone(), relay, shared, pool.clone(), sink);
        Run {
            actor,
            url,
            table: self.table.clone(),
            pool,
            reports,
            lookups,
            clock: self.clock.clone(),
            metrics: self.metrics.clone(),
            address,
            bandwidth: self.bandwidth.clone(),
            verify: self.verify.clone(),
            asks: self.asks.clone(),
            asked: Vec::new(),
        }
    }
}

/// The most of `times` in any 60 s: a sliding window, as the relay and the ceiling count.
pub(crate) fn most_in_a_minute(times: &[Instant]) -> usize {
    most_within(times, Duration::from_secs(60))
}

/// The most of `times` in any `span`: a sliding window, as the table counts.
pub(crate) fn most_within(times: &[Instant], span: Duration) -> usize {
    times
        .iter()
        .map(|t| {
            times
                .iter()
                .filter(|u| *t <= **u && **u < *t + span)
                .count()
        })
        .max()
        .unwrap_or(0)
}
