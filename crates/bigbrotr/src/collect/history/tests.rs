//! The history runner against replay relays and the engines of compose.yaml, wired as the role wires it: the actors,
//! the admission stage with its hub, the chain of the writer as the SQL user `collect`, and `Runner`. The clock of the
//! plan is the test's: each step reads it once and moves it on by `STEP_S`, so a window closes 10 min after its last
//! session at the next step, and the test counts the steps. The host table counts its requests on that clock too, and a
//! test can give it to the actors and the table as their wall clock, so a refusal pause ends after its time of plan
//! steps (`PlanNet`). The record is read with the SQL of this file.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, UNIX_EPOCH};

use bigbrotr_core::asks::Asks;
use bigbrotr_core::pace::OwnHosts;
use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::refusal::Pause;
use bigbrotr_core::url::{Network, RelayUrl, canonical};
use bigbrotr_core::verify;
use bigbrotr_core::{Event, EventId, KindPolicy, Level, Method, Received, RelayId, SessionId};
use bigbrotr_net::actor::{self, Ids, Limits, Report, Stop};
use bigbrotr_net::addr::{Clock as NetClock, Table, TokioClock};
use bigbrotr_net::dial::{Dns, Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_replay::fixtures::{synthetic, synthetic_at};
use bigbrotr_replay::tap::{Play, Tap, Up, lower_limit};
use bigbrotr_replay::{Class as ReplayClass, Config, Hostile, Nip77, Rate};
use bigbrotr_store::chain::{self, Item};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::dedupe::fallback;
use bigbrotr_store::governor::{self, Governor};
use bigbrotr_store::testkit::{self, Chains, TempDb};
use bigbrotr_store::writer::{Ack, ColdBytes, Epoch, Hot, Lanes, SessionMethod, SessionRow};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::registry::Registry;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

use super::super::StoreIds;
use super::super::admit::{self, Admission, Hub, Inbox, one_sink};
use super::super::flow::{self, Acting, Actors, Shares, Steer, changed};
use super::super::memory::{Account, Lists};
use super::super::metrics;
use super::super::relays::Sockets;
use super::super::rows::Rows;
use super::*;
use crate::config;
use crate::metrics::SpotLabel;

/// The UTC months of the test, from the calendar: 2023-10-01, 2023-11-01, 2023-12-01 at 00:00.
const OCT_1: u64 = 1_696_118_400;
const NOV_1: u64 = 1_698_796_800;
const DEC_1: u64 = 1_701_388_800;
/// 2023-10-15 00:00: the events of the older month start here; `synthetic` starts at 2023-11-14.
const OCT_15: u64 = 1_697_328_000;
/// The months of history of the plan at its first step, the newest first: the start of 2023-10 back to 2023-06, and
/// each as the chain names it.
const HISTORY: [u64; 5] = [
    OCT_1,
    1_693_526_400,
    1_690_848_000,
    1_688_169_600,
    1_685_577_600,
];
const MONTHS: [u32; 5] = [202_310, 202_309, 202_308, 202_307, 202_306];
/// The clock of the plan at its first step: 2023-12-05 00:00.
const START_S: u64 = DEC_1 + 4 * 86_400;
/// The top of the newest window of a NIP-77 relay at that clock (docs/spec/collect.md#settled-top).
const SETTLED: u64 = START_S - 600;
/// Each step moves the plan's clock on by this: one past the 10 min of `plan::CLOSE_AFTER_S`.
const STEP_S: u64 = 601;
/// A wait on the engines or the relays that passes this is a failure, never a pass.
const DEADLINE: Duration = Duration::from_secs(120);
/// The history credit of the harness: the whole pool, so it never stops history.
const CREDIT: u64 = 64 << 20;

/// The step of `OneStatement`: past the 1.5 s after which an epoch transaction sends no further `wanted` delete
/// statement (docs/spec/flow.md#wanted-delete).
const STATEMENT_MS: i64 = 2_000;

/// A chain clock on which each epoch transaction sends one `wanted` delete statement, of 500 keys, whatever the speed
/// of the engine: each read is `STATEMENT_MS` after the one before, on top of the wall clock, so the read before a
/// second statement is past its 1.5 s, and the keys of a large delete wait in the writer for later epochs. The epochs
/// still follow the wall clock: a deadline comes its length of wall time after the read that set it.
#[derive(Default)]
struct OneStatement {
    reads: std::sync::atomic::AtomicI64,
    last: std::sync::atomic::AtomicI64,
    /// The deadline of the last `until`, with its instant on the wall clock.
    due: Mutex<Option<(i64, tokio::time::Instant)>>,
}

impl chain::Clock for OneStatement {
    fn now_ms(&self) -> i64 {
        let n = self.reads.fetch_add(1, Ordering::SeqCst) + 1;
        let now = crate::date::now_ms() + n * STATEMENT_MS;
        self.last.store(now, Ordering::SeqCst);
        now
    }

    fn until(
        &self,
        at_ms: i64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        let mut due = self.due.lock().unwrap();
        let wall = match *due {
            Some((at, wall)) if at == at_ms => wall,
            _ => {
                let wait = u64::try_from(at_ms - self.last.load(Ordering::SeqCst)).unwrap_or(0);
                let wall = tokio::time::Instant::now() + Duration::from_millis(wait);
                *due = Some((at_ms, wall));
                wall
            }
        };
        Box::pin(tokio::time::sleep_until(wall))
    }
}

/// `Loopback` gives `r<i>.own.test` the address `own_address(i)`, so the socket caps of one address hold no relay back when
/// a test has many.
const OWN_ADDRESS: &str = ".own.test";

/// The port of a tap before `relay`: each text frame of the role goes through `up`.
async fn front(
    relay: std::net::SocketAddr,
    up: impl Fn(&str) -> Up + Send + Sync + 'static,
) -> u16 {
    let play = Play {
        up: Box::new(up),
        ..Play::pass()
    };
    Tap::play(relay, play).await.addr.port()
}

/// `text` is a request by id. Not every text with the hex of an id is one: a small `NEG-MSG` lists its ids.
fn by_id(text: &str) -> bool {
    text.starts_with(r#"["REQ""#) && text.contains(r#""ids":["#)
}

/// The `CLOSED` with `why` to the request `text`.
fn closed(text: &str, why: &str) -> Up {
    let sub = text.split('"').nth(3).unwrap();
    Up::Answer(format!(r#"["CLOSED","{sub}","{why}"]"#))
}

fn own_address(i: usize) -> Ipv4Addr {
    Ipv4Addr::new(127, 0, 2, u8::try_from(i + 1).unwrap())
}

/// Every name is the loopback address of the replay relays, but the names of `down`, which do not resolve, and those with
/// an address of their own (`OWN_ADDRESS`).
struct Loopback {
    down: BTreeSet<String>,
}

impl Resolve for Loopback {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        if self.down.contains(host) {
            return Err(Dns::NoName);
        }
        let own = host
            .strip_suffix(OWN_ADDRESS)
            .and_then(|h| h.strip_prefix('r'))
            .and_then(|i| i.parse().ok())
            .map(|i| IpAddr::V4(own_address(i)));
        Ok(vec![own.unwrap_or(LOOPBACK)])
    }
}

/// The net clock of the harness. The host table (`table`) counts on tokio's `now` moved on by each step of the plan: the
/// plan runs hours in a real second, so on the real clock alone a relay would be out of requests for a real minute
/// after the first 18 of them, and a host would be held back by requests that an hour of plan steps ago sent. The actors
/// have tokio's `now`, so no silence timer fires early. With `wall` false, `unix_ms` is the plan's clock, the clock of a
/// refusal pause (`Pause::until_ms`): a pause of 1 h ends after 1 h of plan steps.
#[derive(Clone)]
struct PlanNet {
    tokio: Arc<TokioClock>,
    steps: Arc<AtomicU64>,
    step_s: u64,
    table: bool,
    wall: bool,
}

/// How often a wait of the table looks at the plan's steps.
const LOOK: Duration = Duration::from_millis(20);

impl PlanNet {
    /// The plan's seconds since its first read.
    fn moved(&self) -> u64 {
        self.steps.load(Ordering::SeqCst).saturating_sub(1) * self.step_s
    }
}

impl NetClock for PlanNet {
    fn now(&self) -> Duration {
        let moved = if self.table { self.moved() } else { 0 };
        self.tokio.now() + Duration::from_secs(moved)
    }

    /// The plan's clock from the read of the step that runs (`Role::plan_s`), or the wall clock.
    fn unix_ms(&self) -> i64 {
        if self.wall {
            return self.tokio.unix_ms();
        }
        i64::try_from((START_S + self.moved()) * 1000).unwrap()
    }

    fn sleep(
        &self,
        wait: Duration,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        if !self.table {
            return self.tokio.sleep(wait);
        }
        let clock = self.clone();
        let end = clock.now() + wait;
        Box::pin(async move {
            while let Some(left) = end.checked_sub(clock.now()).filter(|l| !l.is_zero()) {
                clock.tokio.sleep(left.min(LOOK)).await;
            }
        })
    }
}

/// What a test changes in the wiring of `Role::start`.
struct Wiring {
    /// Each step moves the plan's clock on by this.
    step_s: u64,
    /// The real time between two steps.
    every: Duration,
    /// `Setup::visit` and `Setup::slow`, on the plan's clock. It runs far ahead of the relays, so by default neither
    /// ends anything.
    visit: Duration,
    slow: Duration,
    own_hosts: OwnHosts,
    /// The host names that do not resolve.
    down: BTreeSet<String>,
    /// `Tapped::hold_fetched` from before the runner starts.
    hold_fetched: Option<(EventId, usize)>,
    /// `Tapped::hold_from` from before the runner starts.
    hold_from: Vec<(RelayId, Trigger)>,
    /// A refusal pause ends on the plan's clock, and the rows of the actors have its times; else both are on the wall
    /// clock, as in the role (`PlanNet::wall`).
    plan_net: bool,
    /// The steps of the plan before this role: a role that starts after another goes on from its clock.
    first_step: u64,
    /// `Tapped::fail_first` from before the runner starts.
    fail_first: Vec<(RelayId, Status)>,
    /// `Tapped::fail_walk` from before the runner starts.
    fail_walk: Vec<(RelayId, Status)>,
    /// A governor with this bound on `wanted` (`Governor::with_wanted_max`) ticks at each `every` and gives the runner
    /// its `neg`, as the flow of the role does; else new NIP-77 sessions may always start.
    wanted_max: Option<u64>,
    /// The bounds of `wanted` that the stage and the plan take.
    wanted: WantedRows,
    /// At most this many `wanted` keys wait in the writer (`Writer::with_wanted_limit`), and its chain runs on
    /// `OneStatement`.
    wanted_limit: Option<usize>,
    /// The history credit from before the runner starts, in bytes (`Role::credit` changes it later).
    credit: u64,
    /// The history credit of each step of the plan, set at its read of the clock: a step reads the credit after that.
    credit_at: Option<fn(u64) -> u64>,
    /// The kind policy of the actors and the runner.
    policy: KindPolicy,
    /// What the lists of the sessions may hold (`config::Collect::lists`).
    room: u64,
    /// The live budget and the history pool.
    sockets: Sockets,
    /// The shares that the stage and the runner count.
    shares: flow::Shares,
    /// The runner starts every actor, as in the role; else the actors run before its first step, so the plan has them
    /// at once.
    runner_starts: bool,
    /// `relays = "discovered"`; else the list of the relays of the test.
    discovered: bool,
    /// The seed list, in its order.
    seeds: Vec<RelayUrl>,
    /// The PostgreSQL URL of the store of the runner, else that of the test: the stage has a store of its own.
    runner_pg: Option<String>,
    /// The hosts of these relays are paused for the whole test: the sweep leaves their `wanted` rows.
    paused: Vec<RelayUrl>,
    /// `Role::hold_chain` from before the first row.
    hold_chain: bool,
    /// `false`: `provenance = "off"`.
    provenance: bool,
}

/// More sockets than any test here has relays, but for the tests of the live budget.
const SOCKETS: Sockets = Sockets {
    live: 1_000,
    history: 1_000,
};
const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// The actor that the role starts for a relay (`collect::once`).
fn acting(
    relay: RelayId,
    url: RelayUrl,
    stored: actor::Stored,
    live: bool,
    shared: actor::Shared<Loopback>,
    pool: Pool,
    sink: mpsc::Sender<Report>,
) -> Acting {
    match live {
        true => Acting::with_live(actor::spawn(
            relay,
            url,
            stored,
            shared,
            pool,
            one_sink(sink),
        )),
        false => Acting::without_live(actor::spawn_probe(relay, url, stored, shared, pool, sink)),
    }
}

/// Room for every list that a test does not bound.
const ROOM: u64 = 1 << 30;

/// The first report of a relay from which the tap holds every report of that relay (`Tapped::hold_from`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Trigger {
    /// A need list of a NEG session.
    Need,
    /// A copy of this id.
    Copy(EventId),
    /// The spot check of a stretch of a walk that holds this second.
    Check(u64),
    /// The end of a body request.
    Fetched,
}

impl Default for Wiring {
    fn default() -> Self {
        Wiring {
            step_s: STEP_S,
            every: Duration::from_millis(200),
            visit: Duration::MAX,
            slow: Duration::MAX,
            own_hosts: OwnHosts::default(),
            down: BTreeSet::new(),
            hold_fetched: None,
            hold_from: Vec::new(),
            plan_net: false,
            first_step: 0,
            fail_first: Vec::new(),
            fail_walk: Vec::new(),
            wanted_max: None,
            wanted: WantedRows::of(u64::MAX),
            wanted_limit: None,
            credit: CREDIT,
            credit_at: None,
            policy: KindPolicy::all(Level::Full),
            room: ROOM,
            sockets: SOCKETS,
            shares: flow::Shares::default(),
            runner_starts: false,
            discovered: false,
            seeds: Vec::new(),
            runner_pg: None,
            paused: Vec::new(),
            hold_chain: false,
            provenance: true,
        }
    }
}

/// The relays of a replay server by names that the URL rules accept, one host each, with their registry ids.
async fn relays(db: &TempDb, net: &bigbrotr_replay::Handle) -> Vec<(RelayId, RelayUrl)> {
    let mut out = Vec::new();
    for i in 0..net.urls().len() {
        let url = canonical(&format!("ws://r{i}.replay.test:{}", net.addr(i).port())).unwrap();
        out.push((db.store().relay_id(&url, "operator").await.unwrap(), url));
    }
    out
}

/// One event in each month of `HISTORY`, in that order.
fn one_a_month() -> Vec<Event> {
    HISTORY
        .iter()
        .flat_map(|&start| synthetic_at(1, start + 14 * 86_400))
        .collect()
}

/// Probes the relays of `ids`, of `class`, and covers each down to the end of its own month of `HISTORY`, in their
/// order: the plan asks each the seconds of that month and below. Its rows take the epochs from 2 on.
async fn asks_one_month_each(db: &TempDb, ids: &[RelayId], class: Class) {
    let tops = std::iter::once(NOV_1).chain(HISTORY);
    for ((n, &relay), top) in (2..).zip(ids).zip(tops) {
        asks::write_class(db, relay, class).await;
        asks::covered_from(db, n, relay, top).await;
    }
}

/// What the tap between the actors and the stage saw, and the reports it holds back.
#[derive(Default)]
struct Tapped {
    /// The need ids of each session.
    need: HashMap<SessionId, Vec<EventId>>,
    /// The ids without a body that the stage took from each session (`actor::Took`).
    took: HashMap<SessionId, u64>,
    /// The ends of NEG sessions with a need list that the tap did not pass while `hold_neg_end` held, until the
    /// test releases their relay (`Role::release`).
    held: Vec<SessionEnd>,
    /// The tap holds the body fetch end (`Report::Fetched`) that misses this id for the n-th time, until the test
    /// releases its relay.
    hold_fetched: Option<(EventId, usize)>,
    /// The fetch ends seen so far that missed the id of `hold_fetched`.
    missed: usize,
    held_fetched: Vec<Report>,
    /// From the report that its trigger names on, the tap holds every report of the relay, in order, until the test
    /// releases it.
    hold_from: Vec<(RelayId, Trigger)>,
    /// The reports that `hold_from` holds, with their relay.
    held_from: Vec<(RelayId, Report)>,
    /// The relay of each session that the actors opened.
    relay_of: HashMap<SessionId, RelayId>,
    /// The history sessions (`req`, `neg`) that the actors opened, each with the plan step at which the tap passed it
    /// (`Role::steps`).
    opened: Vec<(RelayId, u64)>,
    /// The end of each walk (`req`) that the tap gives the stage: its relay and the window that it covers.
    walked: Vec<(RelayId, Window)>,
    /// The relay of each end of a NEG session that the tap gave the stage.
    compared: Vec<RelayId>,
    /// The final rows of the history sessions as the runner sent them, each with the plan step at that send: the step
    /// whose clock the runner gave the ladder for that end.
    ended: Vec<(RelayId, Status, u64)>,
    /// The first end of a NEG session with a need list of each of these relays reaches the stage with this status, as
    /// the end of a session that failed a check would, and is never held: the relay's samples passed, so a failed
    /// check comes only this way.
    fail_first: Vec<(RelayId, Status)>,
    /// The first end of a walk (`req`) of each of these relays reaches the stage with this status, in the same way.
    fail_walk: Vec<(RelayId, Status)>,
    /// Each change of the governor's `neg` (`Wiring::wanted_max`), with the plan step at which the runner got it.
    neg: Vec<(governor::Neg, u64)>,
    /// The relay of each body fetch end (`Report::Fetched`) that the tap passed, with the plan step then.
    fetched: Vec<(RelayId, u64)>,
    /// Each page of the sweep that the runner read (its event `sweep page`): the plan step, the rows read, the ids
    /// that it gave the fetch.
    pages: Vec<(u64, u64, u64)>,
    /// Each other log line of the runner: the plan step, its message and its number fields.
    log: Vec<(u64, String, BTreeMap<&'static str, u64>)>,
}

/// Counts the answer of the stage to a need list of `session` in `Tapped::took`, and gives it on.
fn count_took(
    session: SessionId,
    reply: &mut oneshot::Sender<actor::Took>,
    tapped: &Arc<Mutex<Tapped>>,
) {
    let (tx, rx) = oneshot::channel();
    let (reply, tapped) = (std::mem::replace(reply, tx), Arc::clone(tapped));
    tokio::spawn(async move {
        if let Ok(took) = rx.await {
            if took.taken {
                *tapped.lock().unwrap().took.entry(session).or_default() += took.wanted;
            }
            let _ = reply.send(took);
        }
    });
}

/// Gives `Tapped::pages` each `sweep page` event of the runner, with the plan step at that event, and `Tapped::log`
/// every other.
struct Pages {
    tapped: Arc<Mutex<Tapped>>,
    steps: Arc<AtomicU64>,
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Pages {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        /// The message and the number fields of an event.
        #[derive(Default)]
        struct Fields(String, BTreeMap<&'static str, u64>);
        impl tracing::field::Visit for Fields {
            fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
                self.1.insert(field.name(), value);
            }
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        let mut f = Fields::default();
        event.record(&mut f);
        let step = self.steps.load(Ordering::SeqCst);
        let mut tapped = self.tapped.lock().unwrap();
        if f.0 == "sweep page" {
            tapped.pages.push((step, f.1["rows"], f.1["given"]));
        } else {
            tapped.log.push((step, f.0, f.1));
        }
    }
}

impl Tapped {
    /// The relay of `r` when the tap holds it by `hold_from`: its trigger is this report or came before it, and the
    /// test has not released the relay. A `Samples` passes, ahead of the held reports: its actor waits on the reply,
    /// so a held one would stop the session before its end, which the tests wait for.
    fn holds(&self, r: &Report, free: &HashSet<RelayId>) -> Option<RelayId> {
        if matches!(r, Report::Samples { .. }) {
            return None;
        }
        let relay = relay_of(r, &self.relay_of)?;
        if free.contains(&relay) {
            return None;
        }
        if self.held_from.iter().any(|(of, _)| *of == relay) {
            return Some(relay);
        }
        let fires = self.hold_from.iter().any(|&(of, trigger)| {
            of == relay
                && match (trigger, r) {
                    (Trigger::Need, Report::Need { ids, .. }) => !ids.is_empty(),
                    (Trigger::Copy(id), Report::Copy { copy, .. }) => copy.event().id == id,
                    (Trigger::Check(at), Report::Checkpoint { stretch, .. }) => {
                        stretch.contains(at)
                    }
                    (Trigger::Fetched, Report::Fetched { .. }) => true,
                    _ => false,
                }
        });
        fires.then_some(relay)
    }
}

/// The relay of a report: named in it, or the relay of its session.
fn relay_of(r: &Report, sessions: &HashMap<SessionId, RelayId>) -> Option<RelayId> {
    match r {
        Report::Copy { copy, .. } => Some(copy.relay()),
        Report::Skipped(k) => Some(k.relay),
        Report::Fetched { relay, .. }
        | Report::Refused { relay, .. }
        | Report::Answered { relay, .. } => Some(*relay),
        Report::Dial(d) => Some(d.relay),
        Report::Delivered(d) => Some(d.relay),
        Report::SessionOpen(o) => Some(o.relay),
        Report::SessionEnd(e) => Some(e.relay),
        Report::Need { session, .. }
        | Report::Have { session, .. }
        | Report::Piece { session, .. }
        | Report::Asked { session }
        | Report::Checkpoint { session, .. }
        | Report::Checked { session, .. }
        | Report::Targets { session, .. }
        | Report::Samples { session, .. } => sessions.get(session).copied(),
        Report::Mark { .. } => None,
    }
}

/// The months of history that the runner gave the chain, one entry per change (`Role::hot_months`).
type SeenMonths = Arc<Mutex<Vec<BTreeSet<u32>>>>;

/// collect's history as the role wires it, on the plan clock of the test.
struct Role {
    /// The dedupe map of the stage.
    map: admit::SharedMap,
    account: Account,
    acks: Lanes<watch::Receiver<Option<Ack>>>,
    /// The `wanted` keys that wait in the writer (`Writer::wanted_keys`).
    keys: watch::Receiver<bigbrotr_store::writer::WantedKeys>,
    /// The hot months that the runner gives the chain: the months of its open windows.
    hot: watch::Receiver<Hot>,
    /// What the runner tells the stage summary.
    tally: crate::collect::stages::Tally,
    /// The verdicts of the stage (`bb_collect_admitted_total`), and its board with the reject counts of each relay's
    /// day.
    verdicts: metrics::AdmitMetrics,
    board: Board,
    spot_checks: Family<SpotLabel, Counter>,
    /// While true, no item reaches the chain: no epoch is acknowledged.
    hold_chain: watch::Sender<bool>,
    /// While true, nobody reads the rows that the stage sends to the chains: they pile up, and the stage takes no
    /// report of history.
    hold_items: watch::Sender<bool>,
    /// The rows that wait there.
    queued: watch::Receiver<usize>,
    /// The `wanted` keys to delete that the stage sent toward the chain, those that `hold_chain` holds too.
    deletes: Arc<std::sync::atomic::AtomicUsize>,
    /// While true, the tap keeps the end of each NEG session with a need list from the stage.
    hold_neg_end: watch::Sender<bool>,
    /// While true, no final row of the runner reaches the stage: each waits after its entry in `Tapped::ended`.
    hold_finals: watch::Sender<bool>,
    /// The tap gives the stage the held ends of this relay, and the later ones at once.
    release: mpsc::UnboundedSender<RelayId>,
    tapped: Arc<Mutex<Tapped>>,
    /// The steps of the plan so far: each read of its clock.
    steps: Arc<AtomicU64>,
    step_s: u64,
    /// The relays with an actor at the start of each step, by step: the state that the steps before it left.
    actors_at: Arc<Mutex<Vec<BTreeSet<RelayId>>>>,
    /// The relays whose host pause runs at each step, by step, on the clock of that step.
    paused_at: Arc<Mutex<Vec<BTreeSet<RelayId>>>>,
    actors: Actors,
    /// The table and the counts of the actors, the shares of the stage and the cold bytes of the chain, for `Rows`.
    table: Table,
    asks: Asks,
    shares: flow::Shares,
    cold: Lanes<watch::Receiver<ColdBytes>>,
    /// The permit pool of the actors.
    pool: Pool,
    /// The history credit of the pool: at 0 the plan starts no session.
    credit: bigbrotr_core::permit::Credit,
    /// What gives the runner its credit and its `neg` in the role, and wakes it; `Steer::wanted` is `Wiring::credit`.
    steer: Arc<Steer>,
    runner_stop: oneshot::Sender<()>,
    runner: JoinHandle<()>,
    stopping: oneshot::Sender<()>,
    tasks: Vec<JoinHandle<()>>,
    stage: JoinHandle<()>,
    chain: JoinHandle<Result<(), bigbrotr_store::Error>>,
}

impl Role {
    /// Starts the role on `relays`, after the start repair of `collect::repair`, with `since` and a credit that never
    /// stops history.
    async fn start(db: &TempDb, relays: &[(RelayId, RelayUrl)], since: u64) -> Role {
        Role::start_with(db, relays, since, Wiring::default()).await
    }

    async fn start_with(
        db: &TempDb,
        relays: &[(RelayId, RelayUrl)],
        since: u64,
        wiring: Wiring,
    ) -> Role {
        let mut writers = testkit::short(db.writers().await);
        super::super::repair(db.store(), &mut writers.live)
            .await
            .unwrap();
        let listed: Vec<RelayId> = relays.iter().map(|(id, _)| *id).collect();
        writers.live.live_gaps(&listed).await.unwrap();
        let flagged: BTreeSet<RelayId> = db
            .store()
            .probes(&listed)
            .await
            .unwrap()
            .into_iter()
            .filter(|p| p.probe.broad_filters_refused == Some(true))
            .map(|p| p.relay)
            .collect();
        if let Some(keys) = wiring.wanted_limit {
            writers.bulk = writers
                .bulk
                .with_wanted_limit(keys)
                .with_inputs(chain::Inputs {
                    clock: Arc::new(OneStatement::default()),
                    ..chain::Inputs::default()
                });
        }
        let keys = writers.bulk.wanted_keys();
        let waiting = keys.clone();
        let pg = wiring.runner_pg.unwrap_or_else(|| db.postgres_url());
        let store = Arc::new(db.store_on("collect", &pg).await);
        let (items, mut items_rx) = testkit::rows();
        let queued = items_rx.queued();
        let Chains {
            rows: to_chain,
            acks,
            cold,
            acked,
            run: chain,
        } = testkit::chains(writers);
        let (hold_chain, mut held) = watch::channel(wiring.hold_chain);
        let (hold_items, mut unread) = watch::channel(false);
        // The items wait here while the test holds the chain: the stage never waits on them.
        let deletes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let sent = Arc::clone(&deletes);
        let forward = tokio::spawn(async move {
            let mut queue = std::collections::VecDeque::new();
            let mut open = true;
            loop {
                if !*held.borrow() {
                    while let Some(i) = queue.pop_front() {
                        if to_chain.send(i).is_err() {
                            return;
                        }
                    }
                }
                if !open && queue.is_empty() {
                    return;
                }
                tokio::select! {
                    i = items_rx.recv(), if open && !*unread.borrow() => match i {
                        Some(i) => {
                            if let Item::Arrived(_, ids) = &i {
                                sent.fetch_add(ids.len(), Ordering::SeqCst);
                            }
                            queue.push_back(i);
                        }
                        None => open = false,
                    },
                    _ = held.changed() => {}
                    _ = unread.changed() => {}
                }
            }
        });
        let mut registry = Registry::default();
        let map = admit::SharedMap::default();
        let (hub, toward, checks) = Hub::new();
        let account = Account::new(wiring.room);
        let hub = hub.with_account(account.clone());
        let shares = wiring.shares.clone();
        let spot_checks = Family::<SpotLabel, Counter>::default();
        let (neg_tx, neg) = watch::channel(if wiring.wanted_max.is_some() {
            governor::State::START.neg
        } else {
            governor::Neg::MayStart
        });
        let (want, announcers) = admit::wanted_of(db.store_as("collect").await);
        let (read, listed) = admit::reads_at_start(db.store_as("collect").await);
        let admission = Admission {
            read,
            listed,
            want,
            announcers,
            bounds: admit::Bounds {
                rows: wiring.wanted,
                neg: neg.clone(),
            },
            metrics: metrics::register(&mut registry),
            queue_max: fallback::BATCH,
            map: Arc::clone(&map),
            shares: shares.clone(),
            hub: Some(hub.clone()),
            refused: None,
            board: Board::counting(spot_checks.clone()),
            tally: crate::collect::stages::Tally::default(),
            evidence: None,
            provenance: wiring.provenance,
            clock: Arc::new(chain::Wall),
            cold: cold.clone(),
        };
        let unserved = admission.metrics.unserved_ids.clone();
        let (verdicts, stage_board) = (admission.metrics.clone(), admission.board.clone());
        for (id, url) in relays {
            stage_board.add(*id, url.clone(), 0);
        }
        let (stage_tx, stage_rx) = mpsc::channel(512);
        let (stopping, stopping_rx) = oneshot::channel();
        let stage = tokio::spawn(admit::stage(
            Inbox::one(stage_rx, stage_tx.clone()),
            items,
            acks.clone(),
            admission,
            stopping_rx,
        ));
        let (sink, mut tap_rx) = mpsc::channel::<Report>(512);
        let tapped = Arc::new(Mutex::new(Tapped {
            hold_fetched: wiring.hold_fetched,
            hold_from: wiring.hold_from,
            fail_first: wiring.fail_first,
            fail_walk: wiring.fail_walk,
            ..Tapped::default()
        }));
        let (hold_neg_end, hold_end) = watch::channel(false);
        let (release, mut released) = mpsc::unbounded_channel::<RelayId>();
        let steps = Arc::new(AtomicU64::new(wiring.first_step));
        let tap = {
            let (tapped, stage_tx) = (Arc::clone(&tapped), stage_tx.clone());
            let steps = Arc::clone(&steps);
            tokio::spawn(async move {
                let mut free = HashSet::new();
                loop {
                    let r = tokio::select! {
                        r = tap_rx.recv() => match r {
                            Some(r) => r,
                            None => return,
                        },
                        Some(relay) = released.recv() => {
                            free.insert(relay);
                            let reports: Vec<Report> = {
                                let mut t = tapped.lock().unwrap();
                                let (go, stay) = std::mem::take(&mut t.held).into_iter().partition(|e| e.relay == relay);
                                t.held = stay;
                                let (fetched, stay) = std::mem::take(&mut t.held_fetched)
                                    .into_iter()
                                    .partition(|r| matches!(r, Report::Fetched { relay: of, .. } if *of == relay));
                                t.held_fetched = stay;
                                let (from, stay) = std::mem::take(&mut t.held_from)
                                    .into_iter()
                                    .partition::<Vec<_>, _>(|(of, _)| *of == relay);
                                t.held_from = stay;
                                go.into_iter()
                                    .map(Report::SessionEnd)
                                    .chain::<Vec<Report>>(fetched)
                                    .chain(from.into_iter().map(|(_, r)| r))
                                    .collect()
                            };
                            for r in reports {
                                if stage_tx.send(r).await.is_err() {
                                    return;
                                }
                            }
                            continue;
                        }
                    };
                    let step = steps.load(Ordering::SeqCst);
                    if let Report::SessionOpen(o) = &r {
                        let mut t = tapped.lock().unwrap();
                        t.relay_of.insert(o.session, o.relay);
                        if matches!(o.method, Method::Req | Method::Neg) {
                            t.opened.push((o.relay, step));
                        }
                    }
                    {
                        let mut t = tapped.lock().unwrap();
                        if let Some(relay) = t.holds(&r, &free) {
                            t.held_from.push((relay, r));
                            continue;
                        }
                    }
                    let mut r = match r {
                        Report::SessionEnd(mut e) if e.method == Method::Neg => {
                            let failed = {
                                let mut t = tapped.lock().unwrap();
                                let at = t.fail_first.iter().position(|(of, _)| *of == e.relay);
                                at.filter(|_| t.need.contains_key(&e.session))
                                    .map(|at| t.fail_first.remove(at).1)
                            };
                            if let Some(status) = failed {
                                e.status = status;
                                if stage_tx.send(Report::SessionEnd(e)).await.is_err() {
                                    return;
                                }
                                continue;
                            }
                            Report::SessionEnd(e)
                        }
                        Report::SessionEnd(mut e) if e.method == Method::Req => {
                            let mut t = tapped.lock().unwrap();
                            let at = t.fail_walk.iter().position(|(of, _)| *of == e.relay);
                            if let Some(at) = at {
                                e.status = t.fail_walk.remove(at).1;
                                e.window.t_from = e.window.t_to;
                            }
                            Report::SessionEnd(e)
                        }
                        r => r,
                    };
                    match &r {
                        Report::Fetched { missed, relay, .. } => {
                            let mut t = tapped.lock().unwrap();
                            t.fetched.push((*relay, step));
                            if let Some((id, n)) = t.hold_fetched
                                && missed.contains(&id)
                            {
                                t.missed += 1;
                                if t.missed == n {
                                    t.held_fetched.push(r);
                                    continue;
                                }
                            }
                        }
                        Report::SessionEnd(e) if e.method == Method::Req => {
                            tapped.lock().unwrap().walked.push((e.relay, e.window));
                        }
                        Report::Need { session, ids, .. } if !ids.is_empty() => {
                            let mut t = tapped.lock().unwrap();
                            t.need
                                .entry(*session)
                                .or_default()
                                .extend(ids.iter().copied());
                        }
                        Report::SessionEnd(e)
                            if e.method == Method::Neg
                                && *hold_end.borrow()
                                && !free.contains(&e.relay)
                                && tapped.lock().unwrap().need.contains_key(&e.session) =>
                        {
                            if let Report::SessionEnd(e) = r {
                                tapped.lock().unwrap().held.push(e);
                            }
                            continue;
                        }
                        Report::SessionEnd(e) if e.method == Method::Neg => {
                            tapped.lock().unwrap().compared.push(e.relay);
                        }
                        _ => {}
                    }
                    if let Report::Need { session, reply, .. } = &mut r {
                        count_took(*session, reply, &tapped);
                    }
                    if stage_tx.send(r).await.is_err() {
                        return;
                    }
                }
            })
        };
        let policy = super::super::admitting(&store, &wiring.policy)
            .await
            .unwrap();
        let writer_ids = db.writer().await;
        let ids: Arc<dyn Ids> = Arc::new(StoreIds {
            block: tokio::sync::Mutex::new(writer_ids.session_ids()),
        });
        let mut shared = super::super::shared(
            Arc::new(Loopback { down: wiring.down }),
            Guard::default(),
            Arc::clone(&ids),
            ((Limits::start(512 << 10), policy), None),
            admit::fingerprints(&map),
            (
                None,
                Duration::ZERO,
                true,
                bigbrotr_net::neg::ListRoom::of_rest(1 << 30),
            ),
            (Arc::new(TokioClock::default()), &NetMetrics::default()),
        );
        let clock = |table| PlanNet {
            tokio: Arc::default(),
            steps: Arc::clone(&steps),
            step_s: wiring.step_s,
            table,
            wall: !wiring.plan_net,
        };
        shared.table = Table::new(Arc::new(clock(true)), &NetMetrics::default());
        shared.table.own_hosts(wiring.own_hosts.clone());
        shared.clock = Arc::new(clock(false));
        for url in &wiring.paused {
            let pause = Pause {
                until_ms: crate::date::now_ms() + 10 * 365 * 86_400_000,
                wait_s: 3_600,
            };
            shared.table.pause(url, pause);
        }
        let pool = Pool::new(64 << 20, 64 << 20, 64 << 20);
        pool.credit().set(wiring.credit);
        let actors: Actors = Arc::new(RwLock::new(
            relays
                .iter()
                .filter(|_| !wiring.runner_starts)
                .map(|(id, url)| {
                    // What the role passes, but the gap start: these tests restart with no live recovery.
                    let stored = actor::Stored {
                        gap_from_ms: None,
                        broad_filters_refused: flagged.contains(id),
                        ..actor::Stored::default()
                    };
                    let a = actor::spawn(
                        *id,
                        url.clone(),
                        stored,
                        shared.clone(),
                        pool.clone(),
                        one_sink(sink.clone()),
                    );
                    (*id, Acting::with_live(a))
                })
                .collect(),
        ));
        let step_s = wiring.step_s;
        let actors_at = Arc::new(Mutex::new(Vec::new()));
        let paused_at = Arc::new(Mutex::new(Vec::new()));
        let plan_clock: super::Clock = {
            let (steps, actors_at, paused_at, actors) = (
                Arc::clone(&steps),
                Arc::clone(&actors_at),
                Arc::clone(&paused_at),
                Arc::clone(&actors),
            );
            let (table, urls) = (shared.table.clone(), relays.to_vec());
            let (credit, credit_at) = (pool.credit(), wiring.credit_at);
            // A step reads the clock first: the actors here are those that the steps before it left.
            Arc::new(move || {
                let running = actors.read().unwrap().keys().copied().collect();
                actors_at.lock().unwrap().push(running);
                let n = steps.fetch_add(1, Ordering::SeqCst);
                if let Some(at) = credit_at {
                    credit.set(at(n + 1));
                }
                // After the move: the table reads the clock of this step.
                let paused = urls
                    .iter()
                    .filter(|(_, url)| table.paused(url).is_some())
                    .map(|(relay, _)| *relay)
                    .collect();
                paused_at.lock().unwrap().push(paused);
                UNIX_EPOCH + Duration::from_secs(START_S + n * step_s)
            })
        };
        // The final rows of the runner pass here on their way to the stage, on a loaded host several steps after their
        // send. The runner logs each end in its own task before it sends the row, and reads the plan's clock only at a
        // step of that task: the step of that line is the step whose clock it gave the ladder for that end.
        let (finals, mut finals_rx) = mpsc::channel::<Report>(512);
        let (hold_finals, mut finals_held) = watch::channel(false);
        let (to_waits, mut waits) = mpsc::unbounded_channel();
        let finals_task = {
            let (tapped, steps) = (Arc::clone(&tapped), Arc::clone(&steps));
            let sink = sink.clone();
            tokio::spawn(async move {
                while let Some(r) = finals_rx.recv().await {
                    // The runner asks for the echo behind the last report of an actor (`Runner::end_actor`): it goes
                    // the way of those reports.
                    if matches!(r, Report::Samples { .. }) {
                        let _ = sink.send(r).await;
                        continue;
                    }
                    if let Report::SessionEnd(e) = &r {
                        let mut tapped = tapped.lock().unwrap();
                        let of_it = |f: &BTreeMap<_, u64>| f.get("session") == Some(&e.session.0);
                        let mut lines = tapped.log.iter().rev();
                        let line = lines.find(|(_, m, f)| m == "history session ends" && of_it(f));
                        let step = line.map_or_else(|| steps.load(Ordering::SeqCst), |l| l.0);
                        tapped.ended.push((e.relay, e.status, step));
                    }
                    if to_waits.send(r).is_err() {
                        return;
                    }
                }
            })
        };
        let held_finals_task = {
            let stage_tx = stage_tx.clone();
            tokio::spawn(async move {
                while let Some(r) = waits.recv().await {
                    // The role that ends drops the sender: nothing holds the row then.
                    let _ = finals_held.wait_for(|held| !held).await;
                    if stage_tx.send(r).await.is_err() {
                        return;
                    }
                }
            })
        };
        let wanted = Pool::new(0, CREDIT, 0).credit();
        wanted.set(wiring.credit);
        let steer = Arc::new(Steer::new(
            pool.credit(),
            wanted,
            neg_tx,
            Arc::clone(&actors),
            Shares::default(),
            config::COLD_PER_RELAY,
        ));
        let mut tasks = vec![forward, tap, finals_task, held_finals_task];
        if let Some(bound) = wiring.wanted_max {
            let mut governor = Governor::new(
                Pool::new(0, 1 << 20, 0).credit(),
                governor::Limits {
                    max: 1 << 20,
                    disk_free_min: bigbrotr_store::disk::DiskFreeMin::Bytes(0),
                    transfer_per_month: 0,
                },
                bigbrotr_store::transfer::Received::default(),
                watch::channel(governor::ChainTimes::default()).1,
                watch::channel(None).1,
                watch::channel(serde_json::Value::Null).1,
                bigbrotr_store::metrics::StoreMetrics::default(),
            )
            .with_wanted_max(bound);
            let store = db.store_as("collect").await;
            let (tapped, steps) = (Arc::clone(&tapped), Arc::clone(&steps));
            let (every, steer) = (wiring.every, Arc::clone(&steer));
            // As `flow::Flow::tick`: each tick sends the runner its `neg`. The loop ends with the runner.
            tasks.push(tokio::spawn(async move {
                let mut tick = tokio::time::interval(every);
                loop {
                    tokio::select! {
                        () = steer.neg.closed() => return,
                        _ = tick.tick() => {}
                    }
                    if let Ok(state) = governor.tick(&store, SystemTime::now()).await
                        && *steer.neg.borrow() != state.neg
                    {
                        let step = steps.load(Ordering::SeqCst);
                        tapped.lock().unwrap().neg.push((state.neg, step));
                        steer.credit(false, Some(state.neg));
                    }
                }
            }));
        }
        // The chain of the harness keeps every month hot; the test reads the months that the runner gives.
        let (hot_tx, hot) = watch::channel(Hot::History(BTreeSet::new()));
        let tally = crate::collect::stages::Tally::default();
        let runner = Runner::new(
            Parts {
                store: Arc::clone(&store),
                hub,
                toward,
                stage: finals,
                actors: Arc::clone(&actors),
                board: stage_board.clone(),
                spawn: {
                    let (shared, pool, sink) = (shared.clone(), pool.clone(), sink.clone());
                    Box::new(move |id, url, stored, live| {
                        let (shared, pool, sink) = (shared.clone(), pool.clone(), sink.clone());
                        acting(id, url, stored, live, shared, pool, sink)
                    })
                },
                lookup: Arc::new(|_| Box::pin(async { vec![LOOPBACK] })),
                shares: shares.clone(),
                ids,
                map: Arc::clone(&map),
                credit: pool.credit(),
                table: shared.table.clone(),
                unserved,
                hot: hot_tx,
                tally: tally.clone(),
                neg,
                keys,
                acked,
            },
            Setup {
                listed: (!wiring.discovered)
                    .then(|| relays.iter().map(|(_, u)| u.as_str().to_owned()).collect()),
                networks: vec![Network::Clearnet],
                seeds: Arc::new(
                    (1..)
                        .zip(&wiring.seeds)
                        .map(|(i, u)| (u.as_str().to_owned(), i))
                        .collect(),
                ),
                sockets: wiring.sockets,
                since: Some(since),
                provenance: wiring.provenance,
                kinds: bigbrotr_core::policy::Kinds::history(&wiring.policy).asked(),
                every: wiring.every,
                visit: wiring.visit,
                slow: wiring.slow,
                clock: plan_clock,
                wanted: wiring.wanted,
            },
        );
        drop(sink);
        let (runner_stop, runner_stopped) = oneshot::channel();
        let pages = tracing_subscriber::registry().with(Pages {
            tapped: Arc::clone(&tapped),
            steps: Arc::clone(&steps),
        });
        let runner = tokio::spawn(runner.run(runner_stopped, checks).with_subscriber(pages));
        Role {
            map,
            account,
            acks,
            keys: waiting,
            hot,
            tally,
            verdicts,
            board: stage_board,
            spot_checks,
            hold_chain,
            hold_items,
            queued,
            deletes,
            hold_neg_end,
            hold_finals,
            release,
            tapped,
            steps,
            step_s,
            actors_at,
            paused_at,
            actors,
            table: shared.table,
            asks: shared.asks,
            shares,
            cold,
            credit: pool.credit(),
            steer,
            pool,
            runner_stop,
            runner,
            stopping,
            tasks,
            stage,
            chain,
        }
    }

    /// Every change of the hot months from now on, in order, and the task that writes it.
    fn hot_months(&self) -> (SeenMonths, JoinHandle<()>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (mut hot, to) = (self.hot.clone(), Arc::clone(&seen));
        let watcher = tokio::spawn(async move {
            while hot.changed().await.is_ok() {
                if let Hot::History(months) = hot.borrow_and_update().clone() {
                    to.lock().unwrap().push(months);
                }
            }
        });
        (seen, watcher)
    }

    /// The held NEG ends and the held fetch end of `relay` go to the stage, and its later NEG ends pass.
    fn release(&self, relay: RelayId) {
        self.release.send(relay).unwrap();
    }

    fn steps(&self) -> u64 {
        self.steps.load(Ordering::SeqCst)
    }

    /// The spot checks of every relay that counted `result` for a claim of `kind`.
    fn spots(&self, kind: SpotKind, result: SpotResult) -> u64 {
        self.spot_checks
            .get_or_create(&SpotLabel { kind, result })
            .get()
    }

    /// The relay status rows of the role, which this harness does not tick.
    async fn rows(&self, db: &TempDb) -> Rows {
        let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
        Rows::start(
            coordination,
            (self.table.clone(), self.asks.clone()),
            self.board.clone(),
            Arc::clone(&self.actors),
            self.shares.clone(),
            self.cold.clone(),
        )
        .await
    }

    /// One tick of the relay status rows.
    async fn tick_rows(&self, db: &TempDb) {
        self.rows(db).await.tick(SystemTime::now()).await;
    }

    /// Moves the plan's clock on by `n` steps at once: the plan runs none of them, and its next step reads the clock
    /// after them.
    fn skip(&self, n: u64) {
        self.steps.fetch_add(n, Ordering::SeqCst);
    }

    /// Wakes one step of the plan, as a change of the governor does, and returns once it has read its clock: the step
    /// before has ended. With `every` of a day the runner takes no other step than these and its first.
    async fn step(&mut self) {
        let (steps, before) = (Arc::clone(&self.steps), self.steps());
        self.steer.neg.send_modify(|_| {});
        self.until("the next step of the plan", || async {
            steps.load(Ordering::SeqCst) > before
        })
        .await;
    }

    /// `step`, then the next epoch: time for the work that the step gave out.
    async fn step_and_epoch(&mut self) {
        self.step().await;
        let acks = self.acks.bulk.clone();
        let w = acks.borrow().map(|a| a.w_ms);
        self.until("an epoch", || async { acks.borrow().map(|a| a.w_ms) > w })
            .await;
    }

    /// `step`, once a message of each of `relays` came on its history socket after this call: the relays answer from the
    /// step before to this one.
    async fn step_with_bytes(&mut self, relays: &[RelayId]) {
        let actors = Arc::clone(&self.actors);
        let bytes = |relay: &RelayId| {
            let status = read_actors(&actors).get(relay).map(|a| a.status());
            status.map(|s| (s.day, s.served_today))
        };
        let before: Vec<_> = relays.iter().map(bytes).collect();
        self.until("a message of each relay", || async {
            relays.iter().zip(&before).all(|(r, b)| bytes(r) != *b)
        })
        .await;
        self.step().await;
    }

    /// The plan's clock, in Unix seconds, from the read of step `n` (1 is the first read) until the next read.
    fn plan_s(&self, n: u64) -> u64 {
        START_S + n.saturating_sub(1) * self.step_s
    }

    /// Waits over acknowledged epochs and plan steps until `probe` holds.
    async fn until<F, Fut>(&mut self, what: impl std::fmt::Display, mut probe: F)
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let waited = tokio::time::timeout(DEADLINE, async {
            while !probe().await {
                let _ =
                    tokio::time::timeout(Duration::from_millis(200), changed(&mut self.acks)).await;
            }
        })
        .await;
        if waited.is_err() {
            let log = &self.tapped.lock().unwrap().log;
            let last = &log[log.len().saturating_sub(20)..];
            panic!("not reached: {what}; the last lines of the runner, with their step: {last:#?}");
        }
    }

    /// The stop of a crash: every task of the role ends where it is, with no final row and no last epoch; the actors
    /// drop their sockets.
    async fn kill(self) {
        let Role {
            runner,
            actors,
            tasks,
            stage,
            chain,
            ..
        } = self;
        for t in tasks.iter().chain([&runner, &stage]) {
            t.abort();
        }
        chain.abort();
        let actors = std::mem::take(&mut *actors.write().unwrap());
        for a in actors.values() {
            a.stop(Stop::Removed);
        }
        for a in actors.into_values() {
            a.join().await;
        }
    }

    /// The clean stop of the role: the runner, then the actors, then the stage and the chain. Returns the last snapshot
    /// of each actor.
    async fn stop(self) -> Vec<(RelayId, actor::status::Status)> {
        let Role {
            runner_stop,
            runner,
            actors,
            stopping,
            tasks,
            stage,
            chain,
            hold_chain,
            ..
        } = self;
        hold_chain.send_replace(false);
        let _ = stopping.send(());
        let _ = runner_stop.send(());
        runner.await.unwrap();
        let actors = std::mem::take(&mut *actors.write().unwrap());
        for a in actors.values() {
            a.stop(Stop::Clean);
        }
        let mut last = Vec::new();
        for (relay, a) in actors {
            last.push((relay, a.join().await));
        }
        for t in tasks {
            t.await.unwrap();
        }
        stage.await.unwrap();
        chain.await.unwrap().unwrap();
        last
    }
}

/// The written windows of the closed history sessions of each relay, from `sessions FINAL`.
async fn written(db: &TempDb) -> BTreeMap<u32, Vec<(u64, u64)>> {
    let rows: Vec<(u32, u64, u64)> = db
        .clickhouse()
        .query(
            "SELECT relay, t_from, t_to FROM sessions FINAL WHERE method IN ('req', 'neg') AND status != 'open' \
             AND t_from < t_to AND toInt128(t_to) * 1000 <= toUnixTimestamp64Milli(started) ORDER BY relay, t_from",
        )
        .fetch_all()
        .await
        .unwrap();
    let mut out: BTreeMap<u32, Vec<(u64, u64)>> = BTreeMap::new();
    for (r, f, t) in rows {
        out.entry(r).or_default().push((f, t));
    }
    out
}

/// Every second of `[from, to)` is in one of `windows`.
fn holds(windows: &[(u64, u64)], from: u64, to: u64) -> bool {
    let mut at = from;
    while at < to {
        match windows
            .iter()
            .filter(|(f, t)| *f <= at && at < *t)
            .map(|(_, t)| *t)
            .max()
        {
            Some(end) => at = end,
            None => return false,
        }
    }
    true
}

fn hex_ids(events: &[Event]) -> BTreeSet<String> {
    events.iter().map(|e| hex::encode(e.id.0)).collect()
}

async fn sighted(db: &TempDb, relay: RelayId) -> BTreeSet<String> {
    db.clickhouse()
        .query("SELECT DISTINCT lower(hex(id)) FROM sightings WHERE relay = ?")
        .bind(relay.0)
        .fetch_all::<String>()
        .await
        .unwrap()
        .into_iter()
        .collect()
}

// scheduler::history_covers_replay. Property: the role's history covers every id of every relay, by its class. 3 paged
// and 2 NIP-77 replay relays hold the same 60 events in 2023-10 and 2023-11; `since` is 2023-10-01 and the plan's clock
// starts at 2023-12-05. Each relay is probed (its class from the replay, never from the test), then walked or
// reconciled month by month; the NIP-77 relays fetch their wanted bodies. The chain is held from the 2nd plan step to
// the 5th: no epoch is acknowledged while sessions end, so the plan reads their written windows from RAM, and no window
// is asked twice. Oracles, with SQL of this test: the written windows of `sessions FINAL` of each relay hold
// [2023-10-01, 2023-12-01) and every replay id, each relay has a sighting of each id (on a NIP-77 relay a `neg` one
// when a walk stored the body first, after the samples of its session pass), the written windows of the history of a
// relay never overlap; and the request log of each paged relay holds no walk twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn history_covers_replay() {
    let db = TempDb::new().await;
    let events: Vec<Event> = synthetic_at(30, OCT_15)
        .into_iter()
        .chain(synthetic(30))
        .collect();
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 5,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![
            ReplayClass::Paged,
            ReplayClass::Paged,
            ReplayClass::Paged,
            ReplayClass::Nip77(Nip77::default()),
            ReplayClass::Nip77(Nip77::default()),
        ],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let mut role = Role::start(&db, &relays, OCT_1).await;
    let mut held_from = None;
    let ids = hex_ids(&events);
    let want: Vec<u32> = relays.iter().map(|(r, _)| r.0).collect();
    let done = |w: &BTreeMap<u32, Vec<(u64, u64)>>| {
        want.iter()
            .all(|r| w.get(r).is_some_and(|ws| holds(ws, OCT_1, DEC_1)))
    };
    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        assert!(
            tokio::time::Instant::now() < deadline,
            "history did not cover every relay"
        );
        let steps = role.steps();
        if held_from.is_none() && steps >= 2 {
            role.hold_chain.send_replace(true);
            held_from = Some(steps);
        }
        if let Some(from) = held_from
            && steps >= from + 3
        {
            role.hold_chain.send_replace(false);
        }
        if done(&written(&db).await) && !*role.hold_chain.borrow() {
            break;
        }
        let _ = tokio::time::timeout(Duration::from_millis(200), changed(&mut role.acks)).await;
    }
    role.until(
        "a sighting of each id on each relay, and each body",
        || async {
            let mut all = true;
            for (r, _) in &relays {
                all &= sighted(&db, *r).await.is_superset(&ids);
            }
            let stored: BTreeSet<String> = db
                .clickhouse()
                .query("SELECT lower(hex(id)) FROM events FINAL")
                .fetch_all::<String>()
                .await
                .unwrap()
                .into_iter()
                .collect();
            all && stored == ids
        },
    )
    .await;
    let steps = role.steps();
    role.stop().await;
    assert!(steps >= held_from.unwrap() + 3);

    let windows = written(&db).await;
    for (r, _) in &relays {
        let ws = &windows[&r.0];
        for e in &events {
            assert!(
                ws.iter()
                    .any(|(f, t)| *f <= e.created_at && e.created_at < *t),
                "relay {}: {}",
                r.0,
                e.created_at
            );
        }
        // The revisits of a NIP-77 relay go up to a later clock than its first session, and ask 48 h again.
        let top = ws.iter().map(|w| w.1).filter(|t| *t > DEC_1).min().unwrap();
        let history: Vec<_> = ws.iter().filter(|w| w.1 <= top).collect();
        for pair in history.windows(2) {
            assert!(
                pair[0].1 <= pair[1].0,
                "relay {}: windows overlap: {pair:?}",
                r.0
            );
        }
    }
    for i in 0..3 {
        let mut walks = HashSet::new();
        for f in net.counters(i).reqs.into_iter().flat_map(|q| q.filters) {
            if let (Some(since), Some(until)) = (f.since, f.until)
                && f.ids.is_none()
            {
                // A walk's first page asks its whole window; a page after it asks a lower `until`.
                assert!(
                    walks.insert((since, until)),
                    "relay {i}: the request {since}..{until} went out twice"
                );
            }
        }
        assert!(!walks.is_empty(), "relay {i} was never walked");
    }
    let classes: Vec<(i32, String)> = db
        .postgres()
        .query(
            "SELECT relay, class::text FROM relay_status ORDER BY relay",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(
        classes.iter().map(|(_, c)| c.as_str()).collect::<Vec<_>>(),
        ["paged", "paged", "paged", "nip77", "nip77"]
    );
}

async fn pg_count(db: &TempDb, sql: &str, relay: RelayId) -> i64 {
    let relay = i32::try_from(relay.0).unwrap();
    db.postgres()
        .query_one(sql, &[&relay])
        .await
        .unwrap()
        .get(0)
}

/// The NEG sessions of `relay` as (status, t_from, t_to, filter), oldest first.
async fn neg_rows(db: &TempDb, relay: RelayId) -> Vec<(String, u64, u64)> {
    db.clickhouse()
        .query("SELECT toString(status), t_from, t_to FROM sessions FINAL WHERE relay = ? AND method = 'neg' ORDER BY id")
        .bind(relay.0)
        .fetch_all()
        .await
        .unwrap()
}

// scheduler::registry_change_interrupts. Property: a relay set to `blocked` loses its actor at the next read of the
// registry, and its open sessions end `interrupted`, at or after the instant of that read. A paged replay relay that
// writes 2,000 bytes a second (`Hostile::Slow`) walks 300 events of 2023-11, so its history session is open when the
// test blocks the relay by SQL. The test counts plan steps, never time: `t0` is taken before a step that begins after
// it, so every read of the registry that can see the block has its instant at or after `t0`; the step that begins
// after the `UPDATE` commits reads the block, so at the start of the step after it the actor is gone. Oracles: the
// actors of the role at the start of that step, read by the plan clock of the test; the final rows read with SQL (the
// history and the live session end `interrupted`, at or after `t0`); no session of the relay starts in 3 more reads.
// How long after the read the sessions end is not checked: no fact of the test bounds it, and the gate has no
// wall-clock assertion.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn registry_change_interrupts() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(300),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::Slow { bytes_per_s: 2_000 }],
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    let mut role = Role::start(&db, &relays, NOV_1).await;
    let open_req = || async {
        db.clickhouse()
            .query(
                "SELECT count() FROM sessions FINAL WHERE relay = ? AND method = 'req' AND status = 'open' \
                 AND JSONExtractUInt(filter, 'since') = ?",
            )
            .bind(relay.0)
            .bind(NOV_1)
            .fetch_one::<u64>()
            .await
            .unwrap()
    };
    role.until("the walk of 2023-11 runs", || async {
        open_req().await == 1
    })
    .await;
    // A step reads the clock, then takes the instant of its registry read: a step that begins after `t0` has that
    // instant at or after `t0`, and every step that reads the block begins after this one.
    let t0 = crate::date::now_ms();
    let counter = Arc::clone(&role.steps);
    let s = role.steps();
    role.until("a step that begins after t0", || async {
        counter.load(Ordering::SeqCst) > s
    })
    .await;
    db.postgres()
        .execute(
            "UPDATE relay SET state = 'blocked' WHERE id = $1",
            &[&i32::try_from(relay.0).unwrap()],
        )
        .await
        .unwrap();
    // Step `s` begins after the commit and reads the block: at the start of step `s + 1` its actor is gone.
    let s = role.steps();
    role.until("the step after the one that reads the block", || async {
        counter.load(Ordering::SeqCst) >= s + 2
    })
    .await;
    let after = role.actors_at.lock().unwrap()[usize::try_from(s + 1).unwrap()].clone();
    assert!(!after.contains(&relay), "step {}: {after:?}", s + 1);
    role.until("the walk and the live session closed", || async {
        let n: u64 = db
            .clickhouse()
            .query("SELECT count() FROM sessions FINAL WHERE relay = ? AND status = 'open'")
            .bind(relay.0)
            .fetch_one()
            .await
            .unwrap();
        n == 0
    })
    .await;
    let sessions_before: u64 = db
        .clickhouse()
        .query("SELECT count() FROM sessions FINAL WHERE relay = ?")
        .bind(relay.0)
        .fetch_one()
        .await
        .unwrap();
    let steps = role.steps();
    role.until("3 more reads", || async {
        counter.load(Ordering::SeqCst) >= steps + 3
    })
    .await;
    role.stop().await;
    let rows: Vec<(String, String, i64)> = db
        .clickhouse()
        .query(
            "SELECT toString(method), toString(status), toUnixTimestamp64Milli(ended) FROM sessions FINAL \
             WHERE relay = ? ORDER BY id",
        )
        .bind(relay.0)
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(
        u64::try_from(rows.len()).unwrap(),
        sessions_before,
        "a session after the block: {rows:?}"
    );
    for m in ["req", "live"] {
        let (_, status, ended) = rows.iter().rev().find(|(method, ..)| method == m).unwrap();
        assert_eq!(status, "interrupted", "{m}: {rows:?}");
        assert!(
            *ended >= t0,
            "{m} ended at {ended}, before the first read that could see the block, at {t0} or later"
        );
    }
}

/// Writes a `req` sighting of each event on its relay, `src` 0, through the writer: one acknowledged epoch.
pub(crate) async fn sightings_by_writer(db: &TempDb, copies: &[(&Event, RelayId)]) {
    sightings_by_writer_as(db, copies, Method::Req).await;
}

/// The copy of `e` that `relay` gave by `method` at `recv_ms`.
fn admitted(
    e: &Event,
    relay: RelayId,
    method: Method,
    recv_ms: i64,
) -> Result<verify::Admitted, verify::Reject> {
    let r = Received {
        relay,
        session: SessionId(1),
        method,
        raw: e.to_json().into(),
        recv_ms,
        permit: Pool::new(1, 0, 0).try_take(PoolKind::Live, 1).unwrap(),
    };
    verify::admit(&r, &KindPolicy::all(Level::Full), 512 << 10, |_| None)
}

/// `sightings_by_writer` with the method `method`: each relay gave its copy 10 min ago, so before a session that starts
/// now (docs/spec/collect.md#spot-checks, "Only settled ids").
async fn sightings_by_writer_as(db: &TempDb, copies: &[(&Event, RelayId)], method: Method) {
    let before = crate::date::now_ms() - 600_000;
    let copies: Vec<_> = copies.iter().map(|&(e, r)| (e, r, before)).collect();
    sightings_given(db, &copies, method).await;
}

/// `sightings_by_writer_as` with the instant at which each relay gave its copy, in Unix ms.
async fn sightings_given(db: &TempDb, copies: &[(&Event, RelayId, i64)], method: Method) {
    in_next_epoch(db, |epoch| {
        for (e, relay, recv_ms) in copies {
            epoch.push(admitted(e, *relay, method, *recv_ms).unwrap(), Seen::New);
        }
    })
    .await;
}

/// Commits what `fill` puts in the epoch after the last one, through the writer.
async fn in_next_epoch(db: &TempDb, fill: impl FnOnce(&mut Epoch)) {
    let mut writer = db.writer().await;
    let next = "SELECT coalesce(max(epoch), 0) + 1 FROM batch";
    let next: i64 = db.postgres().query_one(next, &[]).await.unwrap().get(0);
    let mut epoch = testkit::epoch(u64::try_from(next).unwrap());
    fill(&mut epoch);
    let now = crate::date::now_ms();
    testkit::seal(&mut epoch, now, now);
    writer.commit(&epoch).await.unwrap();
}

/// The probe fields of `relay`: class, and `probed_at` in Unix seconds.
async fn probe_row(db: &TempDb, relay: RelayId) -> Option<(Option<String>, Option<i64>)> {
    db.postgres()
        .query_opt(
            "SELECT class, extract(epoch FROM probed_at)::bigint FROM relay_status WHERE relay = $1",
            &[&i32::try_from(relay.0).unwrap()],
        )
        .await
        .unwrap()
        .map(|r| (r.get(0), r.get(1)))
}

// scheduler::probe_writes_class. Property: a relay with no class is probed at start, and a relay is probed again after
// 3 NIP-77 errors in a row. Relay A, a replay relay with NIP-77 off (`Class::Paged`: `NEG-ERR` to every `NEG-OPEN`,
// `CLOSED` to `COUNT`), has no row: it gets class `paged` and a `probed_at`. Relay B is the same relay type,
// but its row says class `nip77`, probed at the plan's first instant, as a relay that turned NIP-77 off since its
// probe: its history is never covered by NIP-77, so its NEG sessions end `interrupted` by the relay, and after the
// third in a row it is probed again: class `paged` and a later `probed_at`. B's row is written before the start, so the
// test waits only for facts of the runner (rows), never for a walk to be slower than a SQL write (run 50165156745: on
// a one-core runner A's walks covered 2023-11 before the test wrote `nip77` into A's row, so the plan had nothing to
// ask by NIP-77, no error came, and no probe). Restricted case: relay C answers a filter without `ids` with an empty
// `EOSE` and serves by id (`Hostile::EmptyAnswer`, as nostr-rs-relay with `limit_scrapers`) and has no known id here,
// so step 4 has no id to ask: its flag `broad_filters_refused` stays NULL, never a `false` that no step measured; A's
// step 3 passed, so its flag is `false`. Hostile case: relay D is a relay of the same kind with two sightings here, of
// two events of its store older than the probe's `now` − 1 h: step 4 asks it the newer one alone, it serves it, and its
// flag is `true` (docs/spec/collect.md#class, step 4: the newest known id of that relay). Oracles: the rows and
// `sessions FINAL`, read with SQL of this test; the requests by id of each replay relay; the class and the hostile
// mode of each replay relay; the newer event by its `created_at`, then its id, by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn probe_writes_class() {
    let db = TempDb::new().await;
    let corpus = synthetic(10);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: corpus.clone(),
        relays: 2,
        rate: Rate::off(),
        hostile: vec![Hostile::EmptyAnswer, Hostile::EmptyAnswer],
        classes: vec![ReplayClass::Paged, ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let [a, b, refusing, known] = [relays[0].0, relays[1].0, relays[2].0, relays[3].0];
    assert_eq!(probe_row(&db, a).await, None);
    // D's sightings: two events of the corpus, both of 2023-11, before the plan's first instant.
    let seen = [&corpus[0], &corpus[1]];
    sightings_by_writer(&db, &[(seen[0], known), (seen[1], known)]).await;
    let newest = seen.iter().max_by_key(|e| (e.created_at, e.id.0)).unwrap();
    assert!(newest.created_at + 3_600 <= START_S);
    let start = UNIX_EPOCH + Duration::from_secs(START_S);
    let nip77 = bigbrotr_store::pg::Probe {
        class: Some(bigbrotr_core::Class::Nip77),
        probed_at: Some(start),
        auth_required: Some(false),
        broad_filters_refused: Some(false),
    };
    db.store().write_probe(b, start, &nip77).await.unwrap();
    let start_s = i64::try_from(START_S).unwrap();

    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.until("the probe of a relay with no class", || async {
        matches!(probe_row(&db, a).await, Some((Some(_), Some(_))))
    })
    .await;
    let (class, first) = probe_row(&db, a).await.unwrap();
    assert_eq!(class.as_deref(), Some("paged"));
    assert!(first.is_some());
    role.until(
        "the probe of the relay that refuses broad filters",
        || async { matches!(probe_row(&db, refusing).await, Some((Some(_), Some(_)))) },
    )
    .await;
    let flag = |r: RelayId| {
        let db = &db;
        async move {
            db.postgres()
                .query_one(
                    "SELECT broad_filters_refused FROM relay_status WHERE relay = $1",
                    &[&i32::try_from(r.0).unwrap()],
                )
                .await
                .unwrap()
                .get::<_, Option<bool>>(0)
        }
    };
    assert_eq!((flag(a).await, flag(refusing).await), (Some(false), None));
    role.until("the probe of the relay with a known id", || async {
        matches!(probe_row(&db, known).await, Some((Some(_), Some(_))))
    })
    .await;
    assert_eq!(flag(known).await, Some(true));
    assert_eq!(
        asked_by_id(&net, 3).first(),
        Some(&BTreeSet::from([newest.id])),
        "step 4 of D"
    );

    role.until("B probed again: class paged, a later probed_at", || async {
        let (class, probed) = probe_row(&db, b).await.unwrap();
        class.as_deref() == Some("paged") && probed > Some(start_s)
    })
    .await;
    role.stop().await;
    let rows = neg_rows(&db, b).await;
    let failed = rows.iter().filter(|(s, ..)| s == "interrupted").count();
    assert!(failed >= 3, "{rows:?}");
    assert!(
        rows.iter().all(|(s, f, t)| s == "interrupted" && f == t),
        "{rows:?}"
    );
}

// neg::local_set_own_sightings_only. Property: the local set of a NIP-77 session holds the ids that its relay gave to
// this installation and no other: not a sighting of another relay. A NIP-77 replay relay A holds 3 events of
// 2023-11; the record holds a sighting of the first on A and of the second on another relay B, both `src` 0, written
// by the writer. A's NEG session of 2023-11 needs the second and the third, never the first. An imported sighting
// (`src` above 0) has no writer before the import of v0.4; `dedupe::Window::read` leaves it out by its `src`.
// Oracle: the need lists that the actor reported, taken by the tap before the stage.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_set_own_sightings_only() {
    let db = TempDb::new().await;
    let events = synthetic(3);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let a = relays[0].0;
    let b = db
        .store()
        .relay_id(&canonical("wss://b.example").unwrap(), "operator")
        .await
        .unwrap();
    sightings_by_writer(&db, &[(&events[0], a), (&events[1], b)]).await;
    let mut role = Role::start(&db, &relays, NOV_1).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("a need list of 2 ids", || async {
        tapped
            .lock()
            .unwrap()
            .need
            .values()
            .map(Vec::len)
            .sum::<usize>()
            >= 2
    })
    .await;
    role.until("2023-11 covered", || async {
        neg_rows(&db, a)
            .await
            .iter()
            .any(|(s, f, t)| s == "ok" && *f == NOV_1 && *t == DEC_1)
    })
    .await;
    role.stop().await;
    let need: BTreeSet<EventId> = tapped
        .lock()
        .unwrap()
        .need
        .values()
        .flatten()
        .copied()
        .collect();
    assert_eq!(need, BTreeSet::from([events[1].id, events[2].id]));
}

/// The ids that replay relay `i` was asked by id, one entry per request: the body requests of the fetch.
fn asked_by_id(net: &bigbrotr_replay::Handle, i: usize) -> Vec<BTreeSet<EventId>> {
    net.counters(i)
        .reqs
        .into_iter()
        .flat_map(|q| q.filters)
        .filter_map(|f| f.ids.map(|ids| ids.into_iter().collect()))
        .collect()
}

/// The relays and methods of the sightings of `id`, from `sightings`.
async fn sightings_of(db: &TempDb, id: &EventId) -> BTreeSet<(u32, String)> {
    db.clickhouse()
        .query("SELECT DISTINCT relay, toString(method) FROM sightings WHERE id = unhex(?)")
        .bind(hex::encode(id.0))
        .fetch_all::<(u32, String)>()
        .await
        .unwrap()
        .into_iter()
        .collect()
}

/// The NEG row of `relay` that covers 2023-11, as (status, found, missing, unserved ids in hex joined by commas), once
/// it is in.
async fn november_neg(db: &TempDb, relay: RelayId) -> Option<(String, u64, u64, String)> {
    db.clickhouse()
        .query(
            "SELECT toString(status), found, missing, arrayStringConcat(arrayMap(x -> lower(hex(x)), unserved), ',') FROM sessions FINAL \
             WHERE relay = ? AND method = 'neg' AND status != 'open' AND t_from = ? AND t_to = ?",
        )
        .bind(relay.0)
        .bind(NOV_1)
        .bind(DEC_1)
        .fetch_optional()
        .await
        .unwrap()
}

// neg::wanted_survives_crash. Property: the announcement of a body that no relay gave yet survives a crash of the role,
// and is fetched after the restart. One NIP-77 replay relay holds 20 events of 2023-11, none in the record. The tap
// holds the end of its NEG session, so its body fetch never starts: the role crashes when the 20 `wanted` rows and the
// `open` row of the session are on disk. The rows stay, all 20. The second role closes the open row of the first
// (`interrupted`, its start repair), asks the window again and fetches each body: each id has its `req` sighting on the
// relay, every `wanted` row is deleted, no row stays `open`, and a `neg` row ends `ok` with its window. Race: the crash
// comes while the session waits on its bodies. The SIGKILL of the process is `kill_9_then_restart`. Source of truth:
// the 20 ids of the corpus given to the replay relay; docs/spec/collect.md#nip77 ("After a crash the open NEG sessions
// close `interrupted`; their wanted rows stay and are still fetched"); the rows read with SQL of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wanted_survives_crash() {
    let db = TempDb::new().await;
    let events = synthetic(20);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let a = relays[0].0;
    let wanted = || pg_count(&db, "SELECT count(*) FROM wanted WHERE relay = $1", a);

    let mut first = Role::start(&db, &relays, NOV_1).await;
    first.hold_neg_end.send_replace(true);
    let tapped = Arc::clone(&first.tapped);
    first
        .until(
            "20 wanted rows, the NEG end held, its open row written",
            || async {
                wanted().await == 20
                    && tapped.lock().unwrap().held.len() == 1
                    && neg_rows(&db, a).await.iter().any(|(s, ..)| s == "open")
            },
        )
        .await;
    first.kill().await;
    let open: Vec<u64> = db
        .clickhouse()
        .query("SELECT id FROM sessions FINAL WHERE method = 'neg' AND status = 'open'")
        .fetch_all()
        .await
        .unwrap();
    assert!(!open.is_empty());
    assert_eq!(wanted().await, 20);

    let mut second = Role::start(&db, &relays, NOV_1).await;
    let ids = hex_ids(&events);
    let req_sighted = || async {
        db.clickhouse()
            .query(
                "SELECT DISTINCT lower(hex(id)) FROM sightings WHERE relay = ? AND method = 'req'",
            )
            .bind(a.0)
            .fetch_all::<String>()
            .await
            .unwrap()
            .into_iter()
            .collect::<BTreeSet<String>>()
    };
    second
        .until(
            "each body fetched, every wanted row deleted, a NEG session ok",
            || async {
                wanted().await == 0
                    && req_sighted().await == ids
                    && neg_rows(&db, a)
                        .await
                        .iter()
                        .any(|(s, f, t)| s == "ok" && f < t)
            },
        )
        .await;
    second.stop().await;
    let rows = neg_rows(&db, a).await;
    assert!(!rows.iter().any(|(s, ..)| s == "open"), "{rows:?}");
    for id in open {
        let status: String = db
            .clickhouse()
            .query("SELECT toString(status) FROM sessions FINAL WHERE id = ?")
            .bind(id)
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(status, "interrupted", "session {id}");
    }
}

// scheduler::body_fetch_order, with the rows of a body that came (docs/spec/collect.md#nip77, "Wanted rows and the
// body fetch", "Unserved ids"). Property: a body that its announcer does not serve comes from the holder with the
// fewest bytes served in the last 24 h; when it comes, the relay that served it has a `req` sighting and every other
// relay that announced it a `neg` sighting, and its wanted rows go, on a relay whose NEG session waits for its end
// only when that end passes its samples (docs/spec/collect.md#nip77, "Announced is not served"); an id that its sole
// announcer never serves is asked of it 3 times, then counts in `missing` and `unserved`, and no body counts in
// `found`.
// Four NIP-77 replay relays hold the 10 events of 2023-11 in their sets, none of them stored: A1 and A2 serve them, B
// (`Hostile::AdvertisePopular`) serves none, C serves them and also announces one made-up id that no `REQ` gets
// (`Hostile::Advertise`). A1 and A2 walk no history (`Class::Live`) and have the rows of an earlier session, as a
// relay in a session gets no request. A1 and C served 1 GiB in the last 24 h of the plan's clock (a session row of the
// test), A2 none, so the order by relay id alone would pick A1. The tap holds the end of the NEG sessions of B and C
// until every relay has its 10 `wanted` rows (C 11), then gives B's first: B's fetch asks B, then A2, while C keeps
// its sightings and rows until its end. Hostile: B announces what it never serves. Race: two sessions and the rows of
// two more relays hold the same ids, and one fetch serves all of them. Oracles: the request log of
// each replay relay, `sightings`, the `wanted` rows and `sessions FINAL`, read with SQL of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn body_fetch_order() {
    let db = TempDb::new().await;
    let events = synthetic(10);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 2,
        rate: Rate::off(),
        hostile: vec![
            Hostile::AdvertisePopular,
            Hostile::Advertise {
                ids: 1,
                serve: false,
            },
        ],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let [a1, a2, b, c] = [relays[0].0, relays[1].0, relays[2].0, relays[3].0];
    let start_ms = i64::try_from(START_S * 1000).unwrap();
    let mut writer = db.writer().await;
    let mut epoch = testkit::epoch(1);
    for (n, relay) in [(1, a1), (2, c)] {
        epoch.push_session(SessionRow {
            id: SessionId(n),
            relay,
            access: bigbrotr_core::Access::Anon,
            method: SessionMethod::Req,
            filter: "{}".into(),
            t_from: 0,
            t_to: 0,
            started_ms: start_ms - 1_000,
            ended_ms: start_ms,
            found: 0,
            missing: 0,
            remote_ids: 0,
            bytes: 1 << 30,
            messages: 0,
            pages: 0,
            rejected: Vec::new(),
            unserved: Vec::new(),
            tls: false,
            status: Status::Interrupted,
            compared: 0,
            missing_known: 0,
        });
    }
    testkit::seal(&mut epoch, start_ms, start_ms);
    writer.commit(&epoch).await.unwrap();
    drop(writer);

    for relay in [a1, a2] {
        asks::write_class(&db, relay, Class::Live).await;
    }
    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.hold_neg_end.send_replace(true);
    let tapped = Arc::clone(&role.tapped);
    let wanted = |relay: RelayId| {
        let db = &db;
        async move { pg_count(db, "SELECT count(*) FROM wanted WHERE relay = $1", relay).await }
    };
    role.until(
        "the wanted rows of B and C, their NEG ends held",
        || async {
            let held: BTreeSet<RelayId> = tapped
                .lock()
                .unwrap()
                .held
                .iter()
                .map(|e| e.relay)
                .collect();
            wanted(b).await == 10 && wanted(c).await == 11 && held.len() == 2
        },
    )
    .await;
    // Not before: the sweep leaves them to the sessions that name the same ids.
    for relay in [a1, a2] {
        sweep::want(&db, relay, &events).await;
    }
    let corpus: BTreeSet<EventId> = events.iter().map(|e| e.id).collect();
    let made_up = made_up(&tapped, &events);
    assert_eq!(made_up.len(), 1, "{made_up:?}");
    let made_up = *made_up.first().unwrap();

    role.release(b);
    role.until("B's session ends ok, each body came", || async {
        november_neg(&db, b).await.is_some_and(|(s, ..)| s == "ok")
            && wanted(a2).await == 0
            && wanted(b).await == 0
    })
    .await;
    // A2 served each body, A1 and B announced it; C waits for its end, with its rows.
    for id in &corpus {
        let want = BTreeSet::from([
            (a1.0, "neg".to_owned()),
            (a2.0, "req".to_owned()),
            (b.0, "neg".to_owned()),
        ]);
        assert_eq!(sightings_of(&db, id).await, want, "{}", hex::encode(id.0));
    }
    assert_eq!((wanted(a1).await, wanted(c).await), (0, 11));
    let (_, found, missing, _) = november_neg(&db, b).await.unwrap();
    assert_eq!((found, missing), (10, 0));
    // B was asked first, then A2: never A1, with more bytes served and the lower id, nor C.
    let corpus_asked = |i: usize| -> usize {
        asked_by_id(&net, i)
            .iter()
            .filter(|ids| !ids.is_disjoint(&corpus))
            .count()
    };
    assert_eq!(
        [0, 1, 2, 3].map(corpus_asked),
        [0, 1, 1, 0],
        "body requests with a corpus id, by relay A1, A2, B, C"
    );

    role.release(c);
    role.until("C's session ends", || async {
        november_neg(&db, c).await.is_some()
    })
    .await;
    let (status, found, missing, unserved) = november_neg(&db, c).await.unwrap();
    assert_eq!(
        (status.as_str(), found, missing, unserved),
        ("ok", 0, 1, hex::encode(made_up.0))
    );
    let made_up_asked: Vec<usize> = (0..4)
        .map(|i| {
            asked_by_id(&net, i)
                .iter()
                .filter(|ids| ids.contains(&made_up))
                .count()
        })
        .collect();
    assert_eq!(made_up_asked, [0, 0, 0, 3]);
    assert!(sightings_of(&db, &made_up).await.is_empty());

    role.stop().await;
    assert_eq!(
        pg_count(
            &db,
            "SELECT count(*) FROM wanted WHERE relay >= $1",
            RelayId(0)
        )
        .await,
        0
    );
    // Each announcer of each body has its sighting: A2 served it, A1, B and C announced it.
    for id in &corpus {
        let want = BTreeSet::from([
            (a1.0, "neg".to_owned()),
            (a2.0, "req".to_owned()),
            (b.0, "neg".to_owned()),
            (c.0, "neg".to_owned()),
        ]);
        assert_eq!(sightings_of(&db, id).await, want, "{}", hex::encode(id.0));
    }
}

// neg::no_wanted_left, the race of docs/spec/collect.md#nip77, "Wanted rows and the body fetch": when a body arrives,
// every other relay that announced it gets a `neg` sighting and its wanted rows go in the epoch transaction. Property:
// a relay whose announcement of an id is written after the runner took the holders of that id from the `wanted` rows,
// and whose session ends while the body request of that id is out, gets its `neg` sighting and keeps no `wanted` row.
// One normal NIP-77 replay relay A and one B (`Hostile::AdvertisePopular`: it announces the event of 2023-11 and serves
// none) hold one event. The tap holds the need list of B, whose actor waits for the answer, and every report of A from
// its copy of the body on: A's session ends, the runner reads the holders of the id (A only) and asks A for the body.
// Then the tap gives the stage the need list of B, and once B's session has ended the reports of A (the body, the end of
// its request).
// Hostile: B announces what it never serves. Race: B's row is written between the read of the holders and the body.
// Oracles: `sightings`, the `wanted` rows and `sessions FINAL`, read with SQL of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_wanted_left() {
    let db = TempDb::new().await;
    let events = synthetic(1);
    let id = events[0].id;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 1,
        rate: Rate::off(),
        hostile: vec![Hostile::AdvertisePopular],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let [a, b] = [relays[0].0, relays[1].0];
    let wiring = Wiring {
        hold_from: vec![(a, Trigger::Copy(id)), (b, Trigger::Need)],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    let held = |relay: RelayId, what: fn(&Report) -> bool| {
        tapped
            .lock()
            .unwrap()
            .held_from
            .iter()
            .any(|(of, r)| *of == relay && what(r))
    };
    role.until("A's body and B's need list held", || async {
        held(a, |r| matches!(r, Report::Copy { .. }))
            && held(b, |r| matches!(r, Report::Need { .. }))
    })
    .await;
    let rows = "SELECT count(*) FROM wanted WHERE relay = $1";
    assert_eq!(pg_count(&db, rows, a).await, 1);
    assert_eq!(pg_count(&db, rows, b).await, 0);
    assert!(november_neg(&db, a).await.is_none());

    // A session of B with an empty need list can have ended before. An id whose body comes while the session runs is
    // in its need sample: B does not serve it, so it would get no sighting (docs/spec/collect.md#spot-checks).
    let ends_of_b = || {
        let t = tapped.lock().unwrap();
        t.compared.iter().filter(|of| **of == b).count()
    };
    let before = ends_of_b();
    role.release(b);
    role.until("the end of B's session with the need list", || async {
        ends_of_b() > before
    })
    .await;
    role.release(a);
    role.until(
        "both sessions end, no wanted row, B's neg sighting",
        || async {
            november_neg(&db, a).await.is_some()
                && november_neg(&db, b).await.is_some()
                && pg_count(
                    &db,
                    "SELECT count(*) FROM wanted WHERE relay >= $1",
                    RelayId(0),
                )
                .await
                    == 0
                && sightings_of(&db, &id).await.len() == 2
        },
    )
    .await;
    role.stop().await;
    assert_eq!(
        sightings_of(&db, &id).await,
        BTreeSet::from([(a.0, "req".to_owned()), (b.0, "neg".to_owned())])
    );
    let (status, found, missing, _) = november_neg(&db, a).await.unwrap();
    assert_eq!((status.as_str(), found, missing), ("ok", 1, 0));
    let (status, _, missing, _) = november_neg(&db, b).await.unwrap();
    assert_eq!((status.as_str(), missing), ("ok", 0));
}

/// The made-up ids in the need lists that the tap saw: the ids that are not in `corpus`.
fn made_up(tapped: &Mutex<Tapped>, corpus: &[Event]) -> BTreeSet<EventId> {
    let corpus: BTreeSet<EventId> = corpus.iter().map(|e| e.id).collect();
    tapped
        .lock()
        .unwrap()
        .need
        .values()
        .flatten()
        .filter(|id| !corpus.contains(id))
        .copied()
        .collect()
}

/// How often `id` was in a body request to replay relay `i`.
fn times_asked(net: &bigbrotr_replay::Handle, i: usize, id: &EventId) -> usize {
    asked_by_id(net, i)
        .iter()
        .filter(|ids| ids.contains(id))
        .count()
}

// Race of docs/spec/collect.md#nip77, "Unserved ids": a body and the third failure of its id count from two facts, not
// from their order. Property: a live copy of a wanted id on the session's relay, acked before the final row, takes the
// id out of `missing`, also when the third body request of the id already failed. One NIP-77 replay relay announces 1
// event of 2023-11 and serves no `REQ` (`Hostile::AdvertisePopular`); its NEG session of 2023-11 wants the id and asks
// it 3 times. The tap holds the end of the third request (its `EOSE` came without the id). The test then publishes
// the event on the relay, its live subscription brings it, and once its sighting is in `sightings` the tap gives the
// stage that end. Oracles: the request log of the replay relay, `sightings` and `sessions FINAL`, read with SQL of
// this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_copy_after_third_failure() {
    let db = TempDb::new().await;
    let events = synthetic(1);
    let id = events[0].id;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::AdvertisePopular],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    let wiring = Wiring {
        hold_fetched: Some((id, 3)),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("the end of the third body request held", || async {
        !tapped.lock().unwrap().held_fetched.is_empty()
    })
    .await;
    assert_eq!(times_asked(&net, 0, &id), 3);
    assert!(sightings_of(&db, &id).await.is_empty());
    assert_eq!(november_neg(&db, relay).await, None);

    net.publish(0, events[0].clone());
    role.until("the sighting of the live copy", || async {
        sightings_of(&db, &id)
            .await
            .iter()
            .any(|(r, _)| *r == relay.0)
    })
    .await;
    role.release(relay);
    role.until("the final row of 2023-11", || async {
        november_neg(&db, relay).await.is_some()
    })
    .await;
    role.stop().await;
    let (status, found, missing, unserved) = november_neg(&db, relay).await.unwrap();
    assert_eq!(
        (status.as_str(), found, missing, unserved.as_str()),
        ("ok", 0, 0, "")
    );
    assert_eq!(times_asked(&net, 0, &id), 3);
}

// Hostile case of the body fetch (docs/spec/collect.md#nip77, "Wanted rows and the body fetch"): only an id asked and
// served is served. Property: a body request answered with a valid event of another id counts the asked id as not
// served: after 3 such answers the id is in `missing` and `unserved`. One NIP-77 replay relay announces one made-up
// id of 2023-11 and holds nothing else (`Hostile::Advertise`, no `serve`); from before its first connection it answers
// each `REQ` first with a signed event of another id (`Hostile::Huge`, a mode that the replay reads at each new
// connection), so each body request gets that event and then `EOSE`. Oracles: the request log of the replay relay and
// `sessions FINAL`, read with SQL of this test; the ids of the need list that the tap saw.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn other_id_not_served() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::Advertise {
            ids: 1,
            serve: false,
        }],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    net.set_hostile(0, Some(Hostile::Huge { bytes: 0 }))
        .unwrap();
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    // The live `REQ` gets the event of 2023-11 too: with its row in the record the session would ask that id as one that
    // the relay leaves out. So no row goes out before the session has named its ids.
    let wiring = Wiring {
        hold_chain: true,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("the need list of 2023-11", || async {
        !made_up(&tapped, &[]).is_empty()
    })
    .await;
    role.hold_chain.send_replace(false);
    role.until("the final row of 2023-11", || async {
        november_neg(&db, relay).await.is_some()
    })
    .await;
    let made_up = made_up(&role.tapped, &[]);
    role.stop().await;
    assert_eq!(made_up.len(), 1, "{made_up:?}");
    let made_up = *made_up.first().unwrap();
    let (status, found, missing, unserved) = november_neg(&db, relay).await.unwrap();
    assert_eq!(
        (status.as_str(), found, missing, unserved),
        ("ok", 0, 1, hex::encode(made_up.0))
    );
    assert_eq!(times_asked(&net, 0, &made_up), 3);
}

// scheduler::down_relay_waits (docs/spec/collect.md#history-wait). Property: a relay that fails or violates at each
// history session gets the sessions of its wait, not one at each step of the plan. Two paged relays, their class
// written by SQL: D, whose name does not resolve (each history session ends `interrupted` at its dial and covers
// nothing), and V, which ignores `until` and holds only events newer than the plan's clock, so each walk gets copies
// outside its filter and ends `violation` (docs/spec/collect.md#req-walk). The plan steps every 30 s of its clock,
// as `READ_EVERY` in the role, for 2 h. Expected, from the failure ladder and the violation wait of
// docs/spec/collect.md#backoff with the spread of ±20% and the 30 s of a step: D gets 2 to 16 sessions (241 at a
// session per step); V's second session starts 12 to 19 min after its first end, its third 24 to 37 min after its
// second. Oracles: the starts that the runner logged and the final rows that it sent, each at the plan step that it
// read; the table of the spec.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn down_relay_waits() {
    const STEP: u64 = 30;
    /// The step whose clock reads 2 h after the first.
    const LAST: u64 = 1 + 2 * 3600 / STEP;
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic_at(5, START_S + 86_400),
        relays: 1,
        rate: Rate::off(),
        hostile: vec![Hostile::IgnoreUntil],
        classes: vec![ReplayClass::Paged, ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let (down, violating) = (relays[0].0, relays[1].0);
    let probed = UNIX_EPOCH + Duration::from_secs(START_S);
    for (relay, _) in &relays {
        let probe = pg::Probe {
            class: Some(Class::Paged),
            probed_at: Some(probed),
            auth_required: Some(false),
            broad_filters_refused: Some(false),
        };
        db.store()
            .write_probe(*relay, probed, &probe)
            .await
            .unwrap();
    }
    let wiring = Wiring {
        step_s: STEP,
        every: Duration::from_millis(20),
        down: BTreeSet::from([relays[0].1.host().to_owned()]),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let steps = Arc::clone(&role.steps);
    role.until("2 h of the plan's clock", || async {
        steps.load(Ordering::SeqCst) > LAST
    })
    .await;
    let started = room::lines(&role, "history session starts");
    let ended = role.tapped.lock().unwrap().ended.clone();
    let plan_s = |step: u64| role.plan_s(step);
    let down_ends: Vec<(Status, u64)> = ended
        .iter()
        .filter(|(r, _, step)| *r == down && *step <= LAST)
        .map(|(_, s, step)| (*s, *step))
        .collect();
    assert!(
        (2..=16).contains(&down_ends.len()),
        "D: {} sessions in 2 h, at the steps {:?}",
        down_ends.len(),
        down_ends.iter().map(|(_, step)| step).collect::<Vec<_>>()
    );
    assert!(
        down_ends.iter().all(|(s, _)| *s == Status::Interrupted),
        "{down_ends:?}"
    );
    let starts: Vec<u64> = started
        .iter()
        .filter(|(_, f)| f["relay_id"] == u64::from(violating.0))
        .map(|(step, _)| plan_s(*step))
        .collect();
    let ends: Vec<(Status, u64)> = ended
        .iter()
        .filter(|(r, ..)| *r == violating)
        .map(|(_, s, step)| (*s, plan_s(*step)))
        .collect();
    assert!(
        starts.len() >= 3 && ends.len() >= 2,
        "V: {starts:?} {ends:?}"
    );
    assert!(
        ends.iter().all(|(s, _)| *s == Status::Violation),
        "{ends:?}"
    );
    for (n, (min, max)) in [(1, (12 * 60, 19 * 60)), (2, (24 * 60, 37 * 60))] {
        let wait = starts[n] - ends[n - 1].1;
        assert!(
            (min..=max).contains(&wait),
            "V: session {} starts {wait} s after the end of session {n}: {starts:?} {ends:?}",
            n + 1
        );
    }
    role.stop().await;
}

/// The `attempts` of the `wanted` rows of `relay`.
async fn attempts(db: &TempDb, relay: RelayId) -> Vec<i16> {
    db.postgres()
        .query(
            "SELECT attempts FROM wanted WHERE relay = $1",
            &[&i32::try_from(relay.0).unwrap()],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

// scheduler::rate_limited_fetch_ends (docs/spec/collect.md#backoff, rules 1, 3 and 4; #nip77, "Wanted rows and the
// body fetch"; #history-wait). Property: a body request refused with a host pause ends its NEG session `refused`, adds
// no attempt to the wanted row, and the pause, not the history wait, holds the relay back: no session of it starts
// while its pause runs, and its window closes, so another relay gets that month of the hot set. Five NIP-77 replay
// relays of one server hold one event in each month of `HISTORY`. Four answer every `REQ` with `ids` with `CLOSED
// rate-limited:` and 1 h as their own wait (`Refusal::RateLimitedIds`); the fifth serves. A session row of the test
// covers each relay down to its month (the four 2023-10 to 2023-07, the fifth 2023-06), so each is the sole announcer
// of the event of its month; the four have the lower registry ids, so the plan gives them the 4 months of history
// first, and the fifth waits for a window to close. Hostile: the refused fetch. Race: the refusals of the four in the
// same step. Oracles: the opens and final rows that the tap saw at their plan steps; the host pause of each relay at
// each step (`Table::paused` on the plan's clock); the hot months that the runner gives; the request log of each
// replay relay; the `wanted` rows by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rate_limited_fetch_ends() {
    /// The pauses of each of the four that the test runs through.
    const PAUSES: usize = 3;
    let db = TempDb::new().await;
    let corpus = one_a_month();
    let refuse = Hostile::Refuse(bigbrotr_replay::Refusal::RateLimitedIds {
        retry_ms: Some(3_600_000),
    });
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: corpus.clone(),
        relays: 1,
        rate: Rate::off(),
        hostile: vec![refuse; 4],
        classes: vec![ReplayClass::Nip77(Nip77::default()); 5],
        served_log: None,
    })
    .await
    .unwrap();
    // The replay relays that refuse, 1 to 4, first: the lower ids.
    let mut relays = Vec::new();
    for i in [1, 2, 3, 4, 0] {
        let url = canonical(&format!("ws://r{i}.replay.test:{}", net.addr(i).port())).unwrap();
        relays.push((db.store().relay_id(&url, "operator").await.unwrap(), url));
    }
    let ids: Vec<RelayId> = relays.iter().map(|(id, _)| *id).collect();
    let (four, fifth) = (&ids[..4], ids[4]);
    asks_one_month_each(&db, &ids, Class::Nip77).await;

    let wiring = Wiring {
        every: Duration::from_secs(86_400),
        plan_net: true,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, HISTORY[4], wiring).await;
    let (seen, watcher) = role.hot_months();
    let tapped = Arc::clone(&role.tapped);
    let refused = |relay: RelayId| {
        tapped
            .lock()
            .unwrap()
            .ended
            .iter()
            .filter(|(r, s, _)| *r == relay && *s == Status::Refused)
            .count()
    };
    let paused_at = Arc::clone(&role.paused_at);
    // The test makes each step once the sessions of the one before have their final rows, so the steps between two
    // rows say nothing of the speed of the host. The month of the fifth is hot by step 3.
    while four.iter().any(|&r| refused(r) < PAUSES) {
        let n = role.steps().max(1);
        let at = usize::try_from(n - 1).unwrap();
        role.until(format!("the final rows of step {n}"), || async {
            let Some(paused) = paused_at.lock().unwrap().get(at).cloned() else {
                return false;
            };
            let ended = tapped.lock().unwrap().ended.clone();
            four.iter().all(|r| {
                paused.contains(r) || ended.iter().any(|(of, _, step)| of == r && *step == n)
            }) && (n < 3 || ended.iter().any(|(of, ..)| *of == fifth))
        })
        .await;
        role.step().await;
    }
    // The step after the last end, whose pauses the test reads.
    role.step().await;
    let last = usize::try_from(role.steps()).unwrap();
    role.until("the pauses of the last step", || async {
        paused_at.lock().unwrap().len() >= last
    })
    .await;
    let (opened, ended) = {
        let t = tapped.lock().unwrap();
        (t.opened.clone(), t.ended.clone())
    };
    let paused_at = paused_at.lock().unwrap().clone();
    let paused =
        |relay: RelayId, step: u64| paused_at[usize::try_from(step - 1).unwrap()].contains(&relay);
    for ((&relay, i), event) in four.iter().zip(1..).zip(&corpus) {
        let starts: Vec<u64> = opened
            .iter()
            .filter(|(r, _)| *r == relay)
            .map(|(_, step)| *step)
            .collect();
        let ends: Vec<(Status, u64)> = ended
            .iter()
            .filter(|(r, ..)| *r == relay)
            .map(|(_, s, step)| (*s, *step))
            .collect();
        assert!(ends.len() >= PAUSES, "{relay:?}: {starts:?} {ends:?}");
        for n in 0..PAUSES {
            let (status, end) = ends[n];
            assert_eq!(status, Status::Refused, "{relay:?}: {ends:?}");
            assert_eq!(end, starts[n], "{relay:?}: {starts:?} {ends:?}");
            // None starts in a pause, and the next starts at the first step after it: the pause holds the relay back,
            // no history wait after it.
            assert!(
                !paused(relay, starts[n]),
                "{relay:?} starts at step {} in a pause",
                starts[n]
            );
            assert!(
                paused(relay, end + 1),
                "{relay:?}: no pause after its end, step {end}"
            );
            if let Some(&next) = starts.get(n + 1) {
                let free = (end + 1..next).find(|&s| !paused(relay, s)).unwrap_or(next);
                assert_eq!(next, free, "{relay:?}: the first step after its pause");
                // The pause runs from the refusal, which came between the start and the final row.
                assert!(
                    role.plan_s(next) - role.plan_s(starts[n]) >= 3_600,
                    "{relay:?}: {starts:?} {ends:?}"
                );
            }
        }
        // One body request of the event of its month per session, so one per pause (one may be out now), and none
        // counted.
        let asked = asked_by_id(&net, i);
        assert!(
            asked.len() == ends.len() || asked.len() == ends.len() + 1,
            "{relay:?}: {asked:?} {ends:?}"
        );
        assert!(
            asked.iter().all(|ids| *ids == BTreeSet::from([event.id])),
            "{relay:?}: {asked:?}"
        );
        assert_eq!(attempts(&db, relay).await, vec![0], "{relay:?}");
    }
    // The windows of the four close, then the month of the fifth is hot: never 5 months of history at once.
    let seen = seen.lock().unwrap().clone();
    let first_of_it = seen
        .iter()
        .position(|m| m.contains(&MONTHS[4]))
        .unwrap_or_else(|| panic!("2023-06 never hot: {seen:?}"));
    let of_the_four = BTreeSet::from_iter(MONTHS[..4].iter().copied());
    assert!(seen[..first_of_it].contains(&of_the_four), "{seen:?}");
    assert!(seen.iter().any(|m| m.is_disjoint(&of_the_four)), "{seen:?}");
    assert!(seen.iter().all(|m| m.len() <= 4), "{seen:?}");
    assert!(
        ended
            .iter()
            .any(|(r, s, _)| *r == fifth && *s == Status::Ok),
        "{ended:?}"
    );
    role.stop().await;
    watcher.abort();
}

/// The broad-filters flag of `relay` in its status row.
async fn broad_flag(db: &TempDb, relay: RelayId) -> Option<bool> {
    db.postgres()
        .query_opt(
            "SELECT broad_filters_refused FROM relay_status WHERE relay = $1",
            &[&i32::try_from(relay.0).unwrap()],
        )
        .await
        .unwrap()
        .and_then(|r| r.get(0))
}

// scheduler::broad_flag_after_restart (#2153). Property: a relay that its probe flagged `broad filters refused` gets no
// live subscription after a restart of collect, until a probe clears the flag (docs/spec/collect.md#class). F answers
// a filter without `ids` with an empty `EOSE` and serves by id (`Hostile::EmptyAnswer`); the record holds a sighting
// on F of one event of its store, older than the probe's `now` - 1 h, so step 4 asks it and F serves it: the first
// role flags F. Then F serves as a normal relay, and its row says that its last probe is more than 7 days old, so the
// second role probes F at its first step, and that probe clears the flag. Restricted: the relay is flagged. Oracle:
// the request log of F, in order: a live subscription (`live`, `gap`) of the second role comes only after the last
// request of its probe, step 3 (`until` and `limit` 1, no `ids`); and the status row of F.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn broad_flag_after_restart() {
    let db = TempDb::new().await;
    let events = synthetic(5);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::EmptyAnswer],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let f = relays[0].0;
    sightings_by_writer(&db, &[(&events[0], f)]).await;
    assert!(events[0].created_at + 3_600 <= START_S);
    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.until("F flagged by its probe", || async {
        broad_flag(&db, f).await == Some(true)
    })
    .await;
    role.stop().await;

    let before = net.counters(0).reqs.len();
    net.set_hostile(0, None).unwrap();
    db.postgres()
        .execute(
            "UPDATE relay_status SET probed_at = timestamptz '2023-11-01 00:00:00+00' WHERE relay = $1",
            &[&i32::try_from(f.0).unwrap()],
        )
        .await
        .unwrap();
    let mut role = Role::start(&db, &relays, NOV_1).await;
    let live = |q: &bigbrotr_replay::Req| q.sub.starts_with("live") || q.sub.starts_with("gap");
    role.until("the flag cleared, and a live subscription of F", || async {
        broad_flag(&db, f).await == Some(false) && net.counters(0).reqs[before..].iter().any(live)
    })
    .await;
    role.stop().await;

    let reqs = net.counters(0).reqs.split_off(before);
    let step_3 = reqs
        .iter()
        .rposition(|q| {
            q.filters.iter().any(|f| {
                f.ids.is_none() && f.since.is_none() && f.until.is_some() && f.limit == Some(1)
            })
        })
        .expect("the probe of the second role");
    let first_live = reqs.iter().position(live).unwrap();
    assert!(
        first_live > step_3,
        "a live subscription before the probe cleared the flag: {:?}",
        reqs.iter().map(|q| q.sub.as_str()).collect::<Vec<_>>()
    );
}

mod asks;
mod audit;
mod counts;
mod credit;
mod endpoints;
mod failed;
mod line;
mod months;
mod neg;
mod page;
mod presence;
mod probe;
mod refetch;
mod relays;
mod requests;
mod retry;
mod revisit;
mod room;
mod samples;
mod spot;
mod stages;
mod sweep;
