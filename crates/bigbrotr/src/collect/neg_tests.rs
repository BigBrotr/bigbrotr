//! The NIP-77 history of collect end to end, as tests: the plan picks a window, the actor reconciles it with a replay
//! relay and fetches the wanted bodies, the `Tally` ends the session, and the admission stage and the chain write it
//! with the grants of the SQL user `collect`. The role wires these steps with its runner; here `Harness` wires them,
//! and only the parts that a test names; the tests of `scheduler` use it too. Not here: the `wanted` rows and the
//! local set of each window.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use std::time::SystemTime;

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::session::Status;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::verify::admit;
use bigbrotr_core::{
    Class, Event, EventId, KindPolicy, Level, Method, Received, RelayId, SessionId,
};
use bigbrotr_net::actor::{self, Ids, Limits, Report, SessionEnd, Shared, Stop};
use bigbrotr_net::addr::{Clock, Table, TokioClock};
use bigbrotr_net::dial::{Dns, Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_replay::fixtures::{SYNTHETIC_BASE, synthetic, synthetic_at};
use bigbrotr_replay::{Config, Hostile, Rate};
use bigbrotr_store::Store;
use bigbrotr_store::chain;
use bigbrotr_store::coverage::Held;
use bigbrotr_store::dedupe::fallback;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::writer::Ack;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::registry::Registry;
use tokio::sync::{Mutex, mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use super::StoreIds;
use super::admit::{self, Admission, Inbox, one_sink};
use super::metrics;
use super::rows::Board;
use super::scheduler::fetch::{self, Fetch, Wanted};
use super::scheduler::plan::{self, Assign, Inputs};
use super::scheduler::samples;
use super::scheduler::unserved::Tally;
use super::scheduler::ways::Ways;
use crate::date::now_ms;

/// The UTC months of the test, from the calendar: 2023-10-01, 2023-11-01 and 2023-12-01 at 00:00.
const OCT_1: u64 = 1_696_118_400;
const NOV_1: u64 = 1_698_796_800;
const DEC_1: u64 = 1_701_388_800;
/// The events of the older month start on 2023-10-15.
const OCT_15: u64 = 1_697_328_000;
/// A wait on the engines or the relay that passes this is a failure, never a pass.
const DEADLINE: Duration = Duration::from_secs(60);
/// The free connections of the body fetch (docs/spec/collect.md#nip77).
const FETCH_SLOTS: usize = 16;

/// Every name is the loopback address of the replay relay.
struct Loopback;

impl Resolve for Loopback {
    async fn lookup(&self, _host: &str) -> Result<Vec<IpAddr>, Dns> {
        Ok(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)])
    }
}

/// The reports of the actors, taken in order; each that the test does not keep goes to the admission stage, as the
/// role sends it.
struct Flow {
    reports: mpsc::Receiver<Report>,
    stage: mpsc::Sender<Report>,
}

impl Flow {
    async fn next(&mut self) -> Report {
        tokio::time::timeout(DEADLINE, self.reports.recv())
            .await
            .expect("no report from the actor")
            .expect("the actor ended")
    }

    async fn pass(&self, r: Report) {
        self.stage.send(r).await.unwrap();
    }
}

/// Waits over acknowledged epochs until `probe` holds.
async fn until<F, Fut>(acks: &mut watch::Receiver<Option<Ack>>, what: &str, mut probe: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let waited = tokio::time::timeout(DEADLINE, async {
        while !probe().await {
            acks.changed().await.unwrap();
        }
    })
    .await;
    assert!(waited.is_ok(), "not reached: {what}");
}

/// Hex ids as event ids.
pub(super) fn ids_of(rows: Vec<String>) -> HashSet<EventId> {
    rows.into_iter()
        .map(|h| EventId(hex::decode(h).unwrap().try_into().unwrap()))
        .collect()
}

/// A copy of `e` as an actor admits it, with a permit of `pool`.
fn copy(e: &Event, relay: RelayId, session: SessionId, pool: &Pool) -> Report {
    let r = Received {
        relay,
        session,
        method: Method::Req,
        raw: e.to_json().into(),
        recv_ms: now_ms(),
        permit: pool.try_take(PoolKind::Live, 1).unwrap(),
    };
    let copy = admit(&r, &KindPolicy::all(Level::Full), 512 << 10, |_| None).unwrap();
    Report::Copy {
        copy,
        permit: r.permit,
    }
}

/// The wall clock, on which an epoch ends after 500 ms and not after the 2 s of `EPOCH_MIN`: a test that takes each step
/// after the rows of the one before waits for tens of them. 500 ms is the pace of W (`admit::WATERMARK_EVERY`), so
/// each epoch still has a W of its own, and the plan takes a step or two while an epoch is open.
pub(super) struct Brisk;

impl chain::Clock for Brisk {
    fn now_ms(&self) -> i64 {
        chain::Wall.now_ms()
    }

    fn until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        chain::Wall.until(at_ms - 1_500)
    }
}

/// The history of collect as the role wires it, with the steps that the test names: the chain of the writer, the
/// admission stage and its metrics as the SQL user `collect`, the actors of the test on one report channel, and the
/// body fetch of the NIP-77 sessions.
pub(super) struct Harness<'a> {
    db: &'a TempDb,
    ids: Arc<StoreIds>,
    acks: watch::Receiver<Option<Ack>>,
    stage_tx: mpsc::Sender<Report>,
    /// The store as the user `collect`: the reads of the role.
    store: Arc<Store>,
    registry: Registry,
    unserved_ids: Counter,
    flow: Flow,
    sink: mpsc::Sender<Report>,
    actors: BTreeSet<RelayId>,
    /// The dedupe map of the stage, whose fingerprints the actors read.
    map: admit::SharedMap,
    fetch: Fetch,
    stopping: oneshot::Sender<()>,
    stage: JoinHandle<()>,
    chain: JoinHandle<Result<(), bigbrotr_store::Error>>,
}

impl<'a> Harness<'a> {
    pub(super) async fn new(db: &'a TempDb) -> Harness<'a> {
        let writer = db.writer().await.with_inputs(chain::Inputs {
            clock: Arc::new(Brisk),
            ..chain::Inputs::default()
        });
        let ids = Arc::new(StoreIds {
            block: Mutex::new(writer.session_ids()),
        });
        let (items, items_rx) = mpsc::channel(512);
        let (acks_tx, acks) = watch::channel(None);
        let cold = writer.cold();
        let chain = tokio::spawn(chain::run(
            items_rx,
            writer,
            acks_tx,
            tokio::sync::mpsc::unbounded_channel().0,
        ));
        let mut registry = Registry::default();
        let store = Arc::new(db.store_as("collect").await);
        let map = admit::SharedMap::default();
        let (want, announcers) = admit::wanted_of(db.store_as("collect").await);
        let (read, listed) = admit::reads_at_start(db.store_as("collect").await);
        let admission = Admission {
            read,
            listed,
            want,
            announcers,
            bounds: admit::Bounds::default(),
            metrics: metrics::register(&mut registry),
            queue_max: fallback::BATCH,
            map: Arc::clone(&map),
            shares: super::flow::Shares::default(),
            hub: None,
            refused: None,
            board: Board::default(),
            tally: super::stages::Tally::default(),
            evidence: None,
            provenance: true,
            clock: Arc::new(chain::Wall),
            cold,
        };
        let unserved_ids = admission.metrics.unserved_ids.clone();
        let (stage_tx, stage_rx) = mpsc::channel(512);
        let (stopping, stopping_rx) = oneshot::channel();
        let stage = tokio::spawn(admit::stage(
            Inbox::one(stage_rx, stage_tx.clone()),
            items,
            acks.clone(),
            admission,
            stopping_rx,
        ));
        let (sink, reports) = mpsc::channel(512);
        Harness {
            db,
            ids,
            acks,
            stage_tx: stage_tx.clone(),
            store,
            registry,
            unserved_ids,
            flow: Flow {
                reports,
                stage: stage_tx,
            },
            sink,
            actors: BTreeSet::new(),
            map,
            fetch: Fetch::default(),
            stopping,
            stage,
            chain,
        }
    }

    pub(super) async fn session_id(&self) -> SessionId {
        self.ids.next().await
    }

    /// The actor of `relay` at `url`, whose names all resolve to loopback.
    pub(super) fn actor(&mut self, relay: RelayId, url: RelayUrl) -> actor::Handle {
        let clock: Arc<dyn Clock> = Arc::new(TokioClock::default());
        let pool = Pool::new(64 << 20, 64 << 20, 64 << 20);
        pool.credit().set(64 << 20);
        self.actors.insert(relay);
        actor::spawn(
            relay,
            url,
            actor::Stored::default(),
            Shared {
                guard: Guard::default(),
                resolver: Arc::new(Loopback),
                table: Table::new(Arc::clone(&clock), &NetMetrics::default()),
                clock,
                ids: self.ids.clone(),
                limits: Limits::start(512 << 10),
                lists: bigbrotr_net::neg::ListRoom::of_rest(1 << 30),
                policy: Arc::new(KindPolicy::all(Level::Full)),
                live_lists: None,
                fingerprints: admit::fingerprints(&self.map),
                verify: bigbrotr_net::verify::Verify::per_core(),
                bandwidth: None,
                samples: false,
                evidence: false,
                asks: Default::default(),
                auth: None,
            },
            pool,
            one_sink(self.sink.clone()),
        )
    }

    /// The written windows of the closed history sessions of `relay`, as the role reads them.
    pub(super) async fn covered(&self, relay: RelayId) -> Vec<bigbrotr_core::Window> {
        let coverage = self.store.coverage(SystemTime::now()).await.unwrap();
        coverage.of(relay, []).covered
    }

    /// One NIP-77 session of `relay` on `window`, to its final row: the reconciliation, the fetch of each need id
    /// that has no body (`fetch::Fetch`), and its end by the `Tally`. Returns its status and its need ids.
    pub(super) async fn nip77(
        &mut self,
        handle: &actor::Handle,
        relay: RelayId,
        window: bigbrotr_core::Window,
    ) -> (Status, Vec<EventId>) {
        let session = self.session_id().await;
        handle.history(window, Class::Nip77, session, None);
        let mut tally = Tally::default();
        let mut need = Vec::new();
        let reconciled = loop {
            match self.flow.next().await {
                Report::Need {
                    session: s,
                    remote_ids,
                    ids,
                    reply,
                    ..
                } if s == session => {
                    tally.remote(remote_ids);
                    let _ = reply.send(actor::Took {
                        taken: true,
                        wanted: u64::try_from(ids.len()).unwrap(),
                        room: u64::MAX,
                    });
                    need.extend(ids);
                }
                Report::SessionEnd(e) if e.session == session => break e,
                other => self.flow.pass(other).await,
            }
        };
        assert_eq!(reconciled.status, Status::Ok);

        // A need id without a body is wanted; the body store says which have one.
        let stored = ids_of(
            self.db
                .clickhouse_as("collect")
                .query("SELECT lower(hex(id)) FROM events WHERE created_at >= ? AND created_at < ?")
                .bind(window.t_from)
                .bind(window.t_to)
                .fetch_all()
                .await
                .unwrap(),
        );
        let wanted: Vec<Wanted> = need
            .iter()
            .filter(|id| !stored.contains(id))
            .map(|id| Wanted {
                id: *id,
                holders: vec![relay],
                attempts: 0,
            })
            .collect();
        for w in &wanted {
            tally.wanted(w.id);
        }
        self.fetch.add(session, relay, &wanted);

        let mut fetched = HashSet::new();
        let ended = loop {
            let mut ways = Ways::open(FETCH_SLOTS, self.actors.iter().copied());
            let step = self.fetch.step(&BTreeMap::new(), &mut ways, FETCH_SLOTS);
            for (s, id) in step.failed {
                if s == session {
                    tally.failed(id);
                }
            }
            if let Some((_, end)) = step.ended.iter().find(|(s, _)| *s == session) {
                break *end;
            }
            let [request] = step.requests.as_slice() else {
                panic!("want one request to the one relay: {:?}", step.requests);
            };
            handle.fetch(request.ids.clone(), session);
            loop {
                match self.flow.next().await {
                    Report::Copy { copy, permit } if copy.session() == session => {
                        fetched.insert(copy.event().id);
                        self.flow.pass(Report::Copy { copy, permit }).await;
                    }
                    Report::Fetched {
                        session: s,
                        missed,
                        unsent,
                        ..
                    } if s == session => {
                        let why = fetch::End::Interrupted;
                        self.fetch.report(request.no, &missed, &unsent, why);
                        break;
                    }
                    other => self.flow.pass(other).await,
                }
            }
        };
        assert_eq!(ended, fetch::End::Done);

        // Each body that came has its sighting on the relay in an acknowledged epoch.
        let ch = self.db.clickhouse_as("collect");
        let sightings = || async {
            ids_of(
                ch.query("SELECT lower(hex(id)) FROM sightings WHERE relay = ?")
                    .bind(relay.0)
                    .fetch_all()
                    .await
                    .unwrap(),
            )
        };
        until(
            &mut self.acks,
            "the sightings of the fetched bodies",
            || async {
                let sighted = sightings().await;
                fetched.iter().all(|id| sighted.contains(id))
            },
        )
        .await;
        for id in sightings().await {
            tally.sighted(id);
        }

        let end = tally.end(
            reconciled.status,
            reconciled.window,
            window.t_from,
            &self.unserved_ids,
        );
        let status = end.status;
        self.end(SessionEnd {
            status: end.status,
            window: end.window,
            missing: end.missing,
            unserved: end.unserved,
            found: reconciled.found + u64::try_from(fetched.len()).unwrap(),
            ended_ms: now_ms(),
            ..reconciled
        })
        .await;
        (status, need)
    }

    /// One paged `REQ` walk of `relay` on `window`, to its final row. Each spot check asks the ids of `held` (the
    /// archive's ids from other relays) in its stretch that the walk did not page (docs/spec/collect.md#spot-checks).
    /// Returns its status.
    pub(super) async fn paged(
        &mut self,
        handle: &actor::Handle,
        window: bigbrotr_core::Window,
        held: &[Held],
    ) -> Status {
        let session = self.session_id().await;
        handle.history(window, Class::Paged, session, None);
        let mut paged = HashSet::new();
        let end = loop {
            match self.flow.next().await {
                Report::Copy { copy, permit } if copy.session() == session => {
                    paged.insert(copy.event().id);
                    self.flow.pass(Report::Copy { copy, permit }).await;
                }
                Report::Checkpoint {
                    session: s,
                    stretch,
                    ..
                } if s == session => {
                    let missing: Vec<Held> = held
                        .iter()
                        .filter(|h| !paged.contains(&h.id))
                        .copied()
                        .collect();
                    let ids = samples::elsewhere(&missing, stretch, 1480);
                    handle.check(session, ids.iter().map(|k| k.id).collect());
                }
                Report::SessionEnd(e) if e.session == session => break e,
                other => self.flow.pass(other).await,
            }
        };
        let status = end.status;
        self.end(end).await;
        status
    }

    /// Sends the end of a session to the stage and waits until its final row is in an acknowledged epoch.
    async fn end(&mut self, end: SessionEnd) {
        let session = end.session;
        self.flow.pass(Report::SessionEnd(end)).await;
        let ch = self.db.clickhouse_as("collect");
        until(&mut self.acks, "the final row of the session", || async {
            let n: u64 = ch
                .query("SELECT count() FROM sessions FINAL WHERE id = ? AND status != 'open'")
                .bind(session.0)
                .fetch_one()
                .await
                .unwrap();
            n == 1
        })
        .await;
    }

    /// Stops the actors with a clean stop, passes their last reports, and ends the stage and the chain. Returns the
    /// metrics registry.
    pub(super) async fn finish(self, handles: Vec<actor::Handle>) -> Registry {
        let Harness {
            stage_tx,
            mut flow,
            sink,
            stopping,
            stage,
            chain,
            registry,
            ..
        } = self;
        for h in &handles {
            h.stop(Stop::Clean);
        }
        drop(sink);
        while let Some(r) = flow.reports.recv().await {
            flow.pass(r).await;
        }
        for h in handles {
            h.join().await;
        }
        drop(flow);
        drop(stage_tx);
        stopping.send(()).unwrap();
        stage.await.unwrap();
        chain.await.unwrap().unwrap();
        registry
    }
}

// Property: an id that a NIP-77 relay announces and never serves no longer stops its history. The relay
// (`Hostile::Advertise`) announces 1 id of the 10,000 of its newest month (2023-11) that it never serves, and holds an
// older month (2023-10). Through `plan::next`, `Handle::history`, `Handle::fetch` with `fetch::Fetch`, the `Tally`
// and the store writer, as the SQL user `collect` with its grants: the first session covers 2023-11 `ok` with
// `missing` 1 and that id in `unserved`, the second covers 2023-10 `ok` with `missing` 0, and then the plan asks no
// more history of the relay; `bb_collect_unserved_ids_total` reads 1. The bodies of the 9,999 served ids of the newest
// month are stored before, from another relay, so only the unserved id is wanted there; every id of the older month
// is wanted and served.
// The clock of the plan is 10 minutes past the end of 2023-11, the first second at which a NIP-77 session asks that
// month whole (docs/spec/collect.md#settled-top).
// Source of truth: the calendar months written out above; the unserved id is the one need id that is not in the
// corpus given to the replay relay; the record read as the admin user, with SQL of this test; the text exposition of
// the registry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unserved_id_covers_window() {
    let db = TempDb::new().await;
    let newest = synthetic(9_999);
    let older = synthetic_at(20, OCT_15);
    assert!(
        newest
            .iter()
            .all(|e| (NOV_1..DEC_1).contains(&e.created_at))
    );
    assert!((NOV_1..DEC_1).contains(&(SYNTHETIC_BASE - 1)));
    let corpus: Vec<Event> = newest.iter().chain(&older).cloned().collect();
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: corpus.clone(),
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
    let url = canonical(&format!("ws://replay.test:{}", net.addr(0).port())).unwrap();
    let relay = db.store().relay_id(&url, "operator").await.unwrap();
    let seed = db
        .store()
        .relay_id(&canonical("wss://seed.example").unwrap(), "operator")
        .await
        .unwrap();
    let mut run = Harness::new(&db).await;

    // The served bodies of the newest month, from another relay.
    let pool = Pool::new(1 << 30, 1 << 30, 1 << 30);
    let s = run.session_id().await;
    run.stage_tx
        .send(Report::SessionOpen(actor::SessionOpen {
            session: s,
            relay: seed,
            access: bigbrotr_core::Access::Anon,
            method: Method::Req,
            filter: "{}".into(),
            started_ms: now_ms(),
            retries: None,
            asked: true,
        }))
        .await
        .unwrap();
    for e in &newest {
        run.stage_tx.send(copy(e, seed, s, &pool)).await.unwrap();
    }
    let ch = db.clickhouse_as("collect");
    until(&mut run.acks, "the bodies of the newest month", || async {
        let n: u64 = ch
            .query("SELECT count() FROM events FINAL")
            .fetch_one()
            .await
            .unwrap();
        n == 9_999
    })
    .await;

    let handle = run.actor(relay, url);
    let inputs = |covered| Inputs {
        clock: DEC_1 + 600,
        since: OCT_1,
        relays: vec![plan::Relay {
            id: relay,
            class: Class::Nip77,
            top: None,
            served: 0,
            room: true,
            depth_limit: None,
            covered,
            revisited: None,
            broad_filters: false,
            probed_at: None,
            refused: Vec::new(),
            recovered: Vec::new(),
            walks_history: true,
        }],
        open: Vec::new(),
        credit: 1,
        ways: Ways::free(1),
        nip77: true,
    };

    // The need ids of each session, in order.
    let mut needs: Vec<Vec<EventId>> = Vec::new();
    for _ in 0..2 {
        let Some((window, class)) = plan::next(&inputs(run.covered(relay).await))
            .into_iter()
            .find_map(|a| match a {
                Assign::History {
                    relay: r,
                    window,
                    class,
                } if r == relay => Some((window, class)),
                _ => None,
            })
        else {
            panic!("the plan asks no history of the relay");
        };
        assert_eq!(class, Class::Nip77);
        let (status, need) = run.nip77(&handle, relay, window).await;
        assert_eq!(status, Status::Ok);
        needs.push(need);
    }
    assert!(
        !plan::next(&inputs(run.covered(relay).await))
            .iter()
            .any(|a| matches!(a, Assign::History { .. })),
        "both months covered: no more history"
    );
    let registry = run.finish(vec![handle]).await;

    let held: HashSet<EventId> = corpus.iter().map(|e| e.id).collect();
    let never: Vec<EventId> = needs[0]
        .iter()
        .filter(|id| !held.contains(id))
        .copied()
        .collect();
    assert_eq!(needs[0].len(), 10_000);
    assert_eq!(never.len(), 1);
    // It failed by its 3 attempts, each a request by id that the relay answered without it.
    let asked = net
        .counters(0)
        .reqs
        .iter()
        .filter(|r| {
            r.filters
                .iter()
                .any(|f| f.ids.as_ref().is_some_and(|ids| ids.contains(&never[0])))
        })
        .count();
    assert_eq!(asked, 3);
    let rows: Vec<(u64, u64, String, u64, String)> = db
        .clickhouse()
        .query(
            "SELECT t_from, t_to, toString(status), missing, \
               arrayStringConcat(arrayMap(x -> lower(hex(x)), unserved), ',') \
             FROM sessions FINAL WHERE relay = ? AND method = 'neg' ORDER BY t_to DESC",
        )
        .bind(relay.0)
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(
        rows,
        [
            (NOV_1, DEC_1, "ok".into(), 1, hex::encode(never[0].0)),
            (OCT_1, NOV_1, "ok".into(), 0, String::new()),
        ]
    );
    // Every body of the older month came by the fetch.
    let older_stored: u64 = db
        .clickhouse()
        .query("SELECT count() FROM events FINAL WHERE created_at >= ? AND created_at < ?")
        .bind(OCT_1)
        .bind(NOV_1)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(older_stored, 20);
    let mut text = String::new();
    prometheus_client::encoding::text::encode(&mut text, &registry).unwrap();
    assert!(
        text.lines().any(|l| l == "bb_collect_unserved_ids_total 1"),
        "{text}"
    );
}
