//! The kit of the actor tests: actors against replay relays on real loopback sockets, on a paused tokio clock. The clock
//! moves only when the runtime has nothing else to do, so every wait is on an event and no test waits on the wall clock.
//! The Unix time of an actor is the same clock from `BASE_MS`, so the times of the replay counters convert to those that
//! the actor writes. Copies are checked on threads of a verify pool, in real time: tokio holds the paused clock while a
//! check runs, and a test that holds the clock itself counts its turns with `turn`, which waits for the checks.

// Test code: clippy.toml allows these in #[test] functions only.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bigbrotr_core::permit::Pool;
use bigbrotr_core::policy::LiveLists;
use bigbrotr_core::sign::Signer;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::verify::Admitted;
use bigbrotr_core::{EventId, KindPolicy, Level, RelayId, Window};
use bigbrotr_net::actor::{
    self, Began, By, Ended, Fingerprints, Handle, Limits, Order, Part, Report, Shared, Sinks, Stop,
    Verdict,
};
use bigbrotr_net::addr::{Clock, Table};
use bigbrotr_net::auth::Identity;
use bigbrotr_net::bandwidth::Bandwidth;
use bigbrotr_net::dial::{Dns, Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_net::neg::ListRoom;
use bigbrotr_net::reading::Settled;
use bigbrotr_net::verify::Verify;
use bigbrotr_replay::{Config, Rate};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

/// Room for every message of a test: no test waits for a permit unless it says so.
pub(crate) const POOL_BYTES: u64 = 64 << 20;
/// The Unix time of the paused clock at its start: one minute after the `created_at` of the generated events
/// (`fixtures::SYNTHETIC_BASE`).
pub(crate) const BASE_MS: i64 = (1_700_000_000 + 60) * 1_000;
/// A test that waits longer than this on the paused clock for a report has lost its actor.
const LOST: Duration = Duration::from_secs(48 * 3_600);

thread_local! {
    /// The verify pools of the actors of the test that runs on this thread (`turn`).
    static POOLS: RefCell<Vec<Verify>> = const { RefCell::new(Vec::new()) };
}

/// One turn of the runtime with the clock held, then more until no check runs on a verify pool of this test.
pub(crate) async fn turn() {
    tokio::task::yield_now().await;
    while POOLS.with(|pools| pools.borrow().iter().any(|v| !v.idle())) {
        tokio::task::yield_now().await;
    }
}

/// Holds the paused clock until it drops: only `tokio::time::advance` moves it. When every task waits, tokio moves a
/// paused clock to the next timer, also while bytes of a socket are on their way, so in some µs of real time it can pass
/// two pings. It moves no clock while a blocking task runs, and this one runs until the guard drops. With the clock held
/// no timeout ends a wait: a test whose report never comes ends at the time limit of the gate.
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

/// Answers each lookup with the address of the moment, if any, and sends the time of each lookup: one a dial.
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

/// The start values, at the start value of `max_event_size`.
pub(crate) fn limits() -> Limits {
    Limits::start(512 * 1024)
}

/// The key of an installation whose clock is off by `offset_s`.
pub(crate) fn identity(signer: Signer, offset_s: Option<i64>) -> Identity {
    Identity::new(Arc::new(signer), watch::channel(offset_s).1)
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

/// An actor to start. As `Spawn::of` gives it: both parts, every kind at `full`, no copy known, room for all, no evidence,
/// no key, no bandwidth budget. A test changes only the fields that it is about.
pub(crate) struct Spawn {
    /// `None`: the name of the relay has no address.
    pub(crate) at: Option<SocketAddr>,
    pub(crate) relay: RelayId,
    /// The scheme and the host of its URL.
    pub(crate) origin: String,
    /// The live part runs beside the one of history.
    pub(crate) live: bool,
    pub(crate) stored: actor::Stored,
    pub(crate) guard: Guard,
    pub(crate) limits: Limits,
    pub(crate) policy: KindPolicy,
    /// The copies that the installation has.
    pub(crate) known: Fingerprints,
    pub(crate) pool: Pool,
    pub(crate) lists: ListRoom,
    pub(crate) bandwidth: Option<Bandwidth>,
    pub(crate) evidence: bool,
    pub(crate) auth: Option<Identity>,
    pub(crate) live_lists: Option<watch::Receiver<Arc<LiveLists>>>,
    /// Where the reports of history go; `None`: to `Run::reports`, with those of live.
    pub(crate) past: Option<actor::Sink>,
}

impl Spawn {
    /// Relay `relay` of `net`.
    pub(crate) fn of(net: &bigbrotr_replay::Handle, relay: usize) -> Spawn {
        Spawn::at(net.addr(relay))
    }

    pub(crate) fn at(at: SocketAddr) -> Spawn {
        let pool = Pool::new(POOL_BYTES, POOL_BYTES, POOL_BYTES);
        pool.let_history(true);
        Spawn {
            at: Some(at),
            relay: RelayId(7),
            origin: "ws://replay.test".to_owned(),
            live: true,
            stored: actor::Stored::default(),
            guard: Guard::default(),
            limits: limits(),
            policy: KindPolicy::all(Level::Full),
            known: Arc::new(|_| None),
            pool,
            lists: ListRoom::new(POOL_BYTES),
            bandwidth: None,
            evidence: false,
            auth: None,
            live_lists: None,
            past: None,
        }
    }

    /// The part of history alone: no report of a live socket comes between.
    pub(crate) fn history(self) -> Spawn {
        Spawn {
            live: false,
            ..self
        }
    }

    pub(crate) fn start(self) -> Run {
        let clock = Arc::new(Paused::new());
        let metrics = NetMetrics::default();
        let table = Table::new(clock.clone(), &metrics);
        let verify = Verify::per_core();
        POOLS.with(|pools| pools.borrow_mut().push(verify.clone()));
        self.on(clock, table, metrics, verify)
    }

    /// As one more actor of the process of `run`: on its clock, its table and its verify pool.
    pub(crate) fn beside(self, run: &Run) -> Run {
        let (clock, table) = (run.clock.clone(), run.table.clone());
        self.on(clock, table, run.metrics.clone(), run.verify.clone())
    }

    fn on(self, clock: Arc<Paused>, table: Table, metrics: NetMetrics, verify: Verify) -> Run {
        // Before the actor exists: a thread that is at a callsite of the actor while another one installs the subscriber can
        // keep that callsite off for the whole process.
        crate::common::log::install();
        let (tx, lookups) = mpsc::unbounded_channel();
        let port = self.at.map_or(7777, |at| at.port());
        let address = Arc::new(Mutex::new(self.at.map(|at| at.ip())));
        let shared = Shared {
            guard: self.guard,
            resolver: Arc::new(Answer {
                ip: address.clone(),
                lookups: tx,
            }),
            table: table.clone(),
            clock: clock.clone(),
            limits: self.limits,
            lists: self.lists.clone(),
            policy: Arc::new(self.policy),
            live_lists: self.live_lists,
            fingerprints: self.known,
            verify: verify.clone(),
            bandwidth: self.bandwidth,
            evidence: self.evidence,
            asks: Default::default(),
            auth: self.auth,
        };
        let url = canonical(&format!("{}:{port}", self.origin)).unwrap();
        let (live, reports) = mpsc::channel(64);
        let (of, stored, pool) = (self.relay, self.stored, self.pool.clone());
        let actor = match self.live {
            true => {
                let sinks = Sinks {
                    history: self.past.unwrap_or_else(|| live.clone()),
                    live,
                };
                actor::spawn(of, url.clone(), stored, shared, pool, sinks)
            }
            false => actor::spawn_probe(of, url.clone(), stored, shared, pool, live),
        };
        Run {
            actor,
            url,
            table,
            pool: self.pool,
            lists: self.lists,
            reports,
            lookups,
            clock,
            metrics,
            address,
            verify,
        }
    }
}

/// A running actor with all that a test looks at.
pub(crate) struct Run {
    pub(crate) actor: Handle,
    /// The relay as the actor names it.
    pub(crate) url: RelayUrl,
    pub(crate) table: Table,
    pub(crate) pool: Pool,
    pub(crate) lists: ListRoom,
    pub(crate) reports: mpsc::Receiver<Report>,
    pub(crate) lookups: mpsc::UnboundedReceiver<Instant>,
    pub(crate) clock: Arc<Paused>,
    /// The counters of the table.
    pub(crate) metrics: NetMetrics,
    /// The address that the name of the relay has: `None` makes each next dial fail at its lookup.
    pub(crate) address: Arc<Mutex<Option<IpAddr>>>,
    verify: Verify,
}

impl Run {
    pub(crate) async fn next(&mut self) -> Report {
        tokio::time::timeout(LOST, self.reports.recv())
            .await
            .expect("no report from the actor")
            .expect("the actor ended")
    }

    /// `next` with the paused clock held: the actor reads each frame at the instant the test wrote it, and no timer of the
    /// actor fires before a frame that came earlier.
    pub(crate) async fn held(&mut self) -> Report {
        let _clock = hold_clock();
        self.next().await
    }

    /// The next report that is not how far the live reading got.
    pub(crate) async fn news(&mut self) -> Report {
        loop {
            match self.next().await {
                Report::SoFar(_) => {}
                other => return other,
            }
        }
    }

    pub(crate) async fn began(&mut self) -> Began {
        match self.news().await {
            Report::Began(began) => began,
            other => panic!("want the begin of a reading, got {other:?}"),
        }
    }

    pub(crate) async fn ended(&mut self) -> Ended {
        match self.news().await {
            Report::Ended(ended) => ended,
            other => panic!("want the end of a reading, got {other:?}"),
        }
    }

    pub(crate) async fn copy(&mut self) -> Admitted {
        match self.news().await {
            Report::Copy { copy, .. } => copy,
            other => panic!("want a copy, got {other:?}"),
        }
    }

    /// The Unix milliseconds of the clock now.
    pub(crate) fn now_ms(&self) -> i64 {
        self.clock.unix_ms()
    }

    /// `stop`, and the reports that it gives to the end of the actor.
    pub(crate) async fn stop(mut self, why: Stop) -> Vec<Report> {
        self.actor.stop(why);
        self.actor.join().await;
        let mut rest = Vec::new();
        while let Ok(report) = self.reports.try_recv() {
            rest.push(report);
        }
        rest
    }

    /// One reading of the past to its end, answered as collect answers it from what `record` knows of the relay.
    pub(crate) async fn read(&mut self, order: Order, record: &mut Record) -> Read {
        self.read_while(order, record, |_, _| ()).await
    }

    /// `read`, and `on` sees each report before it is answered.
    pub(crate) async fn read_while(
        &mut self,
        order: Order,
        record: &mut Record,
        on: impl FnMut(&Handle, &Report),
    ) -> Read {
        self.actor.read(order);
        self.reading(record, on).await
    }

    /// The reading that begins next, as `read_while` answers it.
    pub(crate) async fn reading(
        &mut self,
        record: &mut Record,
        mut on: impl FnMut(&Handle, &Report),
    ) -> Read {
        let mut read = Read {
            began: self.began().await,
            copies: Vec::new(),
            settled: Vec::new(),
            so_far: Vec::new(),
            came: HashSet::new(),
            ended: None,
        };
        let mut judged = read.began.window.t_to;
        let mut asked = Vec::new();
        let mut judged_by_id = HashSet::new();
        // An id whose body the relay does not serve is there all the same.
        let mut announced = HashSet::new();
        loop {
            let report = self.next().await;
            on(&self.actor, &report);
            match report {
                Report::Copy { copy, .. } => {
                    read.came.insert(copy.event().id);
                    read.copies.push(copy);
                }
                Report::Settled { settled, .. } => read.settled.push(settled),
                Report::Announced {
                    window,
                    ids,
                    gone,
                    reply,
                    ..
                } => {
                    let gone: HashSet<EventId> = gone.into_iter().collect();
                    record.gone.retain(|id| !ids.contains(id));
                    announced.extend(ids.iter().copied());
                    let there = record.there(window).filter(|id| !gone.contains(id));
                    read.came.extend(there);
                    let lacks = ids.into_iter().filter(|id| !record.bodies.contains(id));
                    let _ = reply.send(lacks.collect());
                }
                Report::Judge {
                    from,
                    not_given,
                    so_far,
                    reply,
                    ..
                } => {
                    read.so_far.push((so_far, read.came.clone()));
                    if let Some(not_given) = not_given {
                        // Of the others the relay said nothing, but of those that came.
                        judged_by_id.extend(asked.drain(..));
                        record.gone.extend(not_given);
                    }
                    let window = Window {
                        t_from: from,
                        t_to: judged,
                    };
                    let missing = |id: &EventId| {
                        !read.came.contains(id)
                            && !announced.contains(id)
                            && !judged_by_id.contains(id)
                    };
                    asked = record.there(window).filter(missing).take(500).collect();
                    if asked.is_empty() {
                        judged = from;
                    }
                    let verdict = Verdict {
                        ask: asked.clone(),
                        judged,
                    };
                    let _ = reply.send(verdict);
                }
                Report::Ended(ended) => {
                    for copy in &read.copies {
                        record.bodies.insert(copy.event().id);
                        let at = (copy.event().created_at, copy.event().id);
                        record.known.insert(at);
                        record.gone.remove(&copy.event().id);
                    }
                    read.ended = Some(ended);
                    return read;
                }
                // Those of the live part, and evidence.
                _ => {}
            }
        }
    }
}

/// What an installation knows of the one relay of a test.
#[derive(Clone, Debug, Default)]
pub(crate) struct Record {
    /// The copies that the relay gave or announced, by their second.
    pub(crate) known: BTreeSet<(u64, EventId)>,
    /// Those of them that vanished.
    pub(crate) gone: HashSet<EventId>,
    /// The stored events, of any relay.
    pub(crate) bodies: HashSet<EventId>,
}

impl Record {
    /// Every event of `events` was read from the relay before.
    pub(crate) fn of(events: &[bigbrotr_core::Event]) -> Record {
        Record {
            known: events.iter().map(|e| (e.created_at, e.id)).collect(),
            gone: HashSet::new(),
            bodies: events.iter().map(|e| e.id).collect(),
        }
    }

    /// The copies that are on the relay in `window`.
    pub(crate) fn there(&self, window: Window) -> impl Iterator<Item = EventId> + '_ {
        let of = self
            .known
            .iter()
            .filter(move |(at, _)| window.contains(*at));
        let ids = of.map(|(_, id)| *id);
        ids.filter(|id| !self.gone.contains(id))
    }

    /// An order of `window`, 500 events a question; `lists`: against the known copies, as for a relay with NIP-77.
    pub(crate) fn order(&self, window: Window, lists: bool) -> Order {
        let there: HashSet<EventId> = self.there(window).collect();
        let known = self.known.iter().filter(|(_, id)| there.contains(id));
        Order {
            window,
            part: Part::All,
            events: 500,
            by: match lists {
                true => By::Lists(known.copied().collect::<Vec<_>>().into()),
                false => By::Pages,
            },
            turn: Some(Duration::from_secs(900)),
        }
    }
}

/// One reading of the past, as its reports told it.
#[derive(Debug)]
pub(crate) struct Read {
    pub(crate) began: Began,
    pub(crate) copies: Vec<Admitted>,
    pub(crate) settled: Vec<Settled>,
    /// The events that came, and the known ones that the relay announced.
    pub(crate) came: HashSet<EventId>,
    /// What each judged stretch said of the reading, with `came` at that moment.
    pub(crate) so_far: Vec<(Ended, HashSet<EventId>)>,
    ended: Option<Ended>,
}

impl Read {
    pub(crate) fn ended(&self) -> &Ended {
        self.ended.as_ref().unwrap()
    }

    /// The ids that came, each with how often.
    pub(crate) fn ids(&self) -> BTreeMap<EventId, usize> {
        let mut ids = BTreeMap::new();
        for copy in &self.copies {
            *ids.entry(copy.event().id).or_default() += 1;
        }
        ids
    }

    /// The time that counts as read.
    pub(crate) fn read(&self) -> Window {
        self.ended().end.read(self.began.window)
    }
}

/// Unix seconds of Unix milliseconds, rounded down: the times of a NIP-01 filter.
pub(crate) fn unix_s(ms: i64) -> u64 {
    u64::try_from(ms.div_euclid(1000)).unwrap()
}

/// The most of `times` in any `span`: a sliding window, as the table counts.
pub(crate) fn most_within(times: &[Instant], span: Duration) -> usize {
    let from = |t: &Instant| times.iter().filter(|u| t <= *u && **u < *t + span).count();
    times.iter().map(from).max().unwrap_or(0)
}
