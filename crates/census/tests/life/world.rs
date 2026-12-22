//! What a test of the judgement stands on: the database, the clock of the rounds, the replay relays by name, the
//! census run and the stand-in for collect.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bigbrotr_census::Error;
use bigbrotr_census::checks::{Checks, Net, OPEN_READ_MS, offset};
use bigbrotr_census::cycle::{self, EVIDENCE_WAIT_MS, SLICE_MS};
use bigbrotr_census::epochs::Epochs;
use bigbrotr_census::metrics::CensusMetrics;
use bigbrotr_census::monitor::{Check, Open, Read, ReadEnd, Subject};
use bigbrotr_core::RelayId;
use bigbrotr_core::doc::CheckStatus;
use bigbrotr_core::url::canonical;
use bigbrotr_net::addr::{Clock, Kind, Table};
use bigbrotr_net::dial::{self, Dns, Guard, Resolve, Socket};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_store::chain::{self, Inputs};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::testkit::{Manual, TempDb, epoch, seal};
use bigbrotr_store::writer::{CheckKind, CheckRow, Writer};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

/// 2026-12-09 00:00:00 UTC: a day, an hour and a slice boundary.
pub(crate) const T0: i64 = 1_796_774_400_000;
pub(crate) const MIN: i64 = 60_000;
pub(crate) const HOUR: i64 = 60 * MIN;
pub(crate) const DAY: i64 = 24 * HOUR;
/// A wait on an event that never comes fails the test here: a hang guard, never a measure.
pub(crate) const DEADLINE: Duration = Duration::from_secs(180);
/// The `method` of collect's rows, `collect-v1` (docs/spec/data.md#census-tables, `checks.method`).
const COLLECT: u8 = 128;

pub(crate) fn at(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap())
}

/// The resolver of the test: each host name to its addresses, which the test can change.
#[derive(Clone, Default)]
pub(crate) struct Hosts(Arc<Mutex<HashMap<String, Vec<IpAddr>>>>);

impl Hosts {
    pub(crate) fn set(&self, host: &str, ips: Vec<IpAddr>) {
        self.0.lock().unwrap().insert(host.to_owned(), ips);
    }
}

impl Resolve for Hosts {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        self.0.lock().unwrap().get(host).cloned().ok_or(Dns::NoName)
    }
}

/// The clock of the dialers: the time of the rounds plus each wait of the table and of the checks, which ends at once.
struct Virtual {
    rounds: Manual,
    waited_ms: AtomicU64,
}

impl Clock for Virtual {
    fn now(&self) -> Duration {
        let ms = u64::try_from(self.rounds.now() - T0).unwrap();
        Duration::from_millis(ms + self.waited_ms.load(Ordering::SeqCst))
    }

    fn unix_ms(&self) -> i64 {
        self.rounds.now() + i64::try_from(self.waited_ms.load(Ordering::SeqCst)).unwrap()
    }

    fn sleep(&self, wait: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let ms = u64::try_from(wait.as_millis()).unwrap().max(1);
        self.waited_ms.fetch_add(ms, Ordering::SeqCst);
        Box::pin(async {})
    }
}

/// The clock of the census chain: an epoch is due 5 ms after it opens, not 10 s.
struct Quick;

impl chain::Clock for Quick {
    fn now_ms(&self) -> i64 {
        T0
    }

    fn until(&self, _at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(tokio::time::sleep(Duration::from_millis(5)))
    }
}

/// A relay of the registry.
#[derive(Clone, Debug)]
pub(crate) struct Relay {
    pub(crate) id: RelayId,
    pub(crate) host: u32,
    pub(crate) url: String,
}

/// The census run: the loop of rounds and its chain.
struct Census {
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<(), Error>>,
    chain: JoinHandle<()>,
}

pub(crate) struct World {
    pub(crate) db: TempDb,
    pub(crate) clock: Manual,
    pub(crate) hosts: Hosts,
    pub(crate) collect: Collect,
    pub(crate) metrics: CensusMetrics,
    net: Arc<dyn Clock>,
    census: Option<Census>,
}

impl World {
    /// A database with no relay, at `T0`, and no census yet.
    pub(crate) async fn new() -> World {
        let db = TempDb::without_fsync().await;
        let clock = Manual::new(T0);
        let hosts = Hosts::default();
        let net: Arc<dyn Clock> = Arc::new(Virtual {
            rounds: clock.clone(),
            waited_ms: AtomicU64::new(0),
        });
        let collect = Collect {
            writer: db.writer().await,
            epochs: 0,
            guard: Guard::default(),
            hosts: hosts.clone(),
            table: Table::new(Arc::clone(&net), &NetMetrics::default()),
            sockets: BTreeMap::new(),
        };
        World {
            db,
            clock,
            hosts,
            collect,
            metrics: CensusMetrics::default(),
            net,
            census: None,
        }
    }

    /// Registers `url` as `active` at `at_ms`, as a passed validation writes it (docs/spec/census.md#validation): health
    /// `unknown` and a `validated` row of the state log. Its check points fall in slice `slot` (0 to 5) of each 30 min
    /// (docs/spec/census.md#pace, rule 1): the id is the first free one whose fixed offset is in it.
    pub(crate) async fn relay(&self, url: &str, slot: i64, at_ms: i64) -> Relay {
        let host = canonical(url).unwrap().host().to_owned();
        if url.contains(".test") {
            self.hosts.set(&host, vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
        }
        let pg = self.db.postgres();
        let taken: Vec<i32> = pg
            .query("SELECT id FROM relay", &[])
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        let id = (1..)
            .find(|id: &i32| {
                let of = offset(RelayId(id.cast_unsigned()), OPEN_READ_MS);
                !taken.contains(id) && of.div_euclid(SLICE_MS) == slot
            })
            .unwrap();
        pg.execute(
            "INSERT INTO host (name, network) VALUES ($1, 'clearnet') ON CONFLICT (name) DO NOTHING",
            &[&host],
        )
        .await
        .unwrap();
        let host: i32 = pg
            .query_one(
                "INSERT INTO relay (id, url, norm_version, host, network, state, health, state_at, discovered_at, \
                   discovered_source) OVERRIDING SYSTEM VALUE \
                 VALUES ($1, $2, 1, (SELECT id FROM host WHERE name = $3), 'clearnet', 'active', 'unknown', $4, $4, \
                   'seed') RETURNING host",
                &[&id, &url, &host, &at(at_ms)],
            )
            .await
            .unwrap()
            .get(0);
        pg.execute(
            "INSERT INTO relay_state_log (relay, at, to_state, health, reason) \
             VALUES ($1, $2, 'active', 'unknown', 'validated')",
            &[&id, &at(at_ms)],
        )
        .await
        .unwrap();
        Relay {
            id: RelayId(id.cast_unsigned()),
            host: host.cast_unsigned(),
            url: url.to_owned(),
        }
    }

    /// Starts a census at the time of the clock, and returns once its first round is open with its checks ended.
    pub(crate) async fn start(&mut self) {
        self.begin().await;
        self.opened(cycle::slice_end(self.clock.now())).await;
    }

    /// Starts a census at the time of the clock.
    pub(crate) async fn begin(&mut self) {
        let store = self.db.store_as("census").await;
        let held = cycle::start(&store, &self.clock).await.unwrap();
        // Paced at the census gap of the default key: 200 ms (docs/spec/census.md#pace, rule 6).
        let net = Net::new(
            Guard::default(),
            self.hosts.clone(),
            Table::new(Arc::clone(&self.net), &NetMetrics::default()),
            Arc::clone(&self.net),
            Coordination::connect(&self.db.postgres_url()).await.unwrap(),
            Duration::from_millis(200),
        );
        let writer = self.db.census_writer().await.with_inputs(Inputs {
            clock: Arc::new(Quick),
            ..Inputs::default()
        });
        let (rows, taken) = mpsc::channel(1);
        let (acks, acked) = watch::channel(None);
        let chain = tokio::spawn(chain::census::run(taken, writer, acks));
        let mut epochs = Epochs::new(rows, acked, held.first());
        let (stop, stopped) = oneshot::channel::<()>();
        let (clock, metrics) = (self.clock.clone(), self.metrics.clone());
        let task = tokio::spawn(async move {
            let mut checks = Checks::new(&net, None);
            cycle::rounds(
                &store,
                &held,
                &mut checks,
                &mut epochs,
                &clock,
                &metrics,
                async {
                    let _ = stopped.await;
                },
            )
            .await
        });
        self.census = Some(Census { stop, task, chain });
    }

    /// Stops the census: the open round is not stored, and each round before it is. Returns once another census can
    /// take the lock.
    pub(crate) async fn stop(&mut self) {
        let c = self.census.take().unwrap();
        c.stop.send(()).unwrap();
        c.task.await.unwrap().unwrap();
        c.chain.await.unwrap();
        let free = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
            AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
            AND mode = 'ExclusiveLock'";
        let first = Instant::now();
        while self
            .db
            .postgres()
            .query_one(free, &[])
            .await
            .unwrap()
            .get::<_, i64>(0)
            != 0
        {
            assert!(first.elapsed() < DEADLINE, "the census key stays held");
        }
    }

    /// Waits until the round that ends at `end` is open and its checks have ended.
    pub(crate) async fn opened(&mut self, end: i64) {
        let mut asked = self.clock.deadline();
        let task = &mut self.census.as_mut().unwrap().task;
        tokio::select! {
            open = tokio::time::timeout(DEADLINE, asked.wait_for(|d| *d == Some(end))) => {
                assert!(open.is_ok(), "no round that ends at {end} opened");
            }
            ended = task => panic!("the loop ended: {ended:?}"),
        }
    }

    /// Ends the open round and has it judged, with the clock at `next`: the next round starts there, or at the end of
    /// this one when `next` is that end. Returns once the next round is open with its checks ended.
    pub(crate) async fn judge(&mut self, next: i64) {
        self.judge_and_check(next).await;
        self.opened(cycle::slice_end(next)).await;
    }

    /// `judge` without the wait for the checks of the next round.
    pub(crate) async fn judge_and_check(&mut self, next: i64) {
        let end = self.clock.deadline().borrow().unwrap();
        self.clock.set(next.max(end + EVIDENCE_WAIT_MS));
    }

    /// Runs `rounds` whole rounds in a row from the open one, with no row of collect.
    pub(crate) async fn run(&mut self, rounds: usize) {
        for _ in 0..rounds {
            let end = self.clock.deadline().borrow().unwrap();
            self.judge(end).await;
        }
    }

    /// The state and health of `r` in the registry.
    pub(crate) async fn health(&self, r: &Relay) -> (String, String) {
        let row = self
            .db
            .postgres()
            .query_one(
                "SELECT state, health FROM relay WHERE id = $1",
                &[&r.id.0.cast_signed()],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    }

    /// The rows of the PostgreSQL state log of `r` that a round wrote, oldest first: (at, state, health, outcome,
    /// reason).
    pub(crate) async fn log(&self, r: &Relay) -> Vec<(i64, String, String, String, String)> {
        self.db
            .postgres()
            .query(
                "SELECT floor(extract(epoch FROM at) * 1000)::bigint, to_state, health, round_outcome, reason \
                 FROM relay_state_log WHERE relay = $1 AND round IS NOT NULL ORDER BY at",
                &[&r.id.0.cast_signed()],
            )
            .await
            .unwrap()
            .iter()
            .map(|l| (l.get(0), l.get(1), l.get(2), l.get(3), l.get(4)))
            .collect()
    }

    /// The socket state of `r` as the tick of collect writes it.
    pub(crate) async fn socket(&self, r: &Relay, state: &str) {
        self.db
            .postgres()
            .execute(
                "INSERT INTO relay_status (relay, at, socket, attempts) VALUES ($1, $2, $3, 0) \
                 ON CONFLICT (relay) DO UPDATE SET socket = excluded.socket",
                &[&r.id.0.cast_signed(), &at(self.clock.now()), &state],
            )
            .await
            .unwrap();
    }
}

/// A stand-in for collect: sockets of its own to the relays, through the one dial of the product, and the rows of its
/// connections and deliveries (docs/spec/collect.md#backoff) as the ClickHouse user `collect`.
pub(crate) struct Collect {
    writer: Writer,
    epochs: u64,
    guard: Guard,
    hosts: Hosts,
    table: Table,
    sockets: BTreeMap<u32, Socket>,
}

impl Collect {
    /// A new live connection to `r` at `at_ms`: its `open` row, and the `read` row of the first answer to its live
    /// `REQ` when it opened. The socket stays open.
    pub(crate) async fn connect(&mut self, r: &Relay, at_ms: i64) -> Vec<CheckRow> {
        let url = canonical(&r.url).unwrap();
        let subject = Subject {
            relay: r.id,
            host: r.host,
            at_ms,
        };
        let dialed = dial::dial(
            &url,
            &self.guard,
            &self.hosts,
            &self.table,
            Kind::Live,
            1 << 20,
        )
        .await;
        let mut rows = match dialed {
            Err(failed) => vec![
                Check::Open(Open {
                    failure: Some(failed.reason),
                    phases: failed.phases,
                    kept: failed.kept.clone(),
                    ..Open::default()
                })
                .row(subject),
            ],
            Ok(dialed) => {
                let mut socket = dialed.socket;
                socket
                    .ws
                    .send(Message::text(r#"["REQ","live",{"limit":0}]"#))
                    .await
                    .unwrap();
                let answer = tokio::time::timeout(DEADLINE, socket.ws.next()).await;
                assert!(
                    matches!(&answer, Ok(Some(Ok(Message::Text(t)))) if t.starts_with(r#"["EOSE""#)),
                    "{answer:?}"
                );
                self.sockets.insert(r.id.0, socket);
                let read = Read {
                    end: ReadEnd::Eose,
                    ms: Some(1),
                    events: 0,
                    auth_challenge: false,
                };
                vec![
                    Check::Open(Open::default()).row(subject),
                    Check::Read(Some(read)).row(subject),
                ]
            }
        };
        for row in &mut rows {
            row.method = COLLECT;
        }
        rows
    }

    /// The `live` row of `r` in the slice `[from, from + 5 min)`: from the first pong of its socket to the last. `None`
    /// when no socket to it is open: a socket that ended gives no pong and is dropped.
    pub(crate) async fn live(&mut self, r: &Relay, from: i64) -> Option<CheckRow> {
        let socket = self.sockets.get_mut(&r.id.0)?;
        let ponged = async {
            socket.ws.send(Message::Ping("a".into())).await.ok()?;
            loop {
                match socket.ws.next().await {
                    Some(Ok(Message::Pong(_))) => return Some(()),
                    Some(Ok(_)) => {}
                    _ => return None,
                }
            }
        };
        let ponged = tokio::time::timeout(DEADLINE, ponged).await.unwrap();
        if ponged.is_none() {
            self.sockets.remove(&r.id.0);
            return None;
        }
        let mut row = CheckRow::new(CheckKind::Live, r.host, r.id.0, from + 20_000, CheckStatus::Ok);
        row.method = COLLECT;
        row.last_at_ms = Some(from + SLICE_MS - 20_000);
        row.events = Some(0);
        Some(row)
    }

    /// Whether the socket to `r` is open.
    pub(crate) fn holds(&self, r: &Relay) -> bool {
        self.sockets.contains_key(&r.id.0)
    }

    /// Writes `rows` in one epoch of collect, sealed at `at_ms`.
    pub(crate) async fn write(&mut self, rows: Vec<CheckRow>, at_ms: i64) {
        if rows.is_empty() {
            return;
        }
        self.epochs += 1;
        let mut e = epoch(self.epochs);
        for row in rows {
            e.push_check(row).unwrap();
        }
        seal(&mut e, at_ms, at_ms);
        self.writer.commit(&e).await.unwrap();
    }
}
