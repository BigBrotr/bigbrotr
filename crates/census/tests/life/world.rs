//! What a test of the judgement stands on: the database, the clock of the rounds, the replay relays by name, the
//! census run and the stand-in for collect.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bigbrotr_census::Error;
use bigbrotr_census::canary::Canary;
use bigbrotr_census::checks::{Checks, Net};
use bigbrotr_census::cycle::{self, EVIDENCE_WAIT_MS, SLICE_MS};
use bigbrotr_census::epochs::Epochs;
use bigbrotr_census::installation::Installation;
use bigbrotr_census::metrics::CensusMetrics;
use bigbrotr_census::monitor::{Check, Open, Read, ReadEnd, Subject};
use bigbrotr_census::nip66::Publish;
use bigbrotr_census::own::Monitor;
use bigbrotr_census::places::{Places, Vantage};
use bigbrotr_census::validate;
use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{CheckStatus, Refused};
use bigbrotr_core::pace::OPEN_READ_MS;
use bigbrotr_core::path::Opens;
use bigbrotr_core::relay_lines::{self, Form};
use bigbrotr_core::sign::Signer;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_net::addr::{Clock, Kind, Table};
use bigbrotr_net::dial::{self, Dns, Guard, Resolve, Socket};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_net::msg::RelayMsg;
use bigbrotr_net::validate::READ_TIMEOUT;
use bigbrotr_store::chain::{self, Inputs};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::lookup;
use bigbrotr_store::pg::rows::relay_status::HostStatus;
use bigbrotr_store::testkit::{Manual, TempDb, epoch, seal};
use bigbrotr_store::writer::{CheckKind, CheckRow, Writer};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

use crate::clock::{STILL, Virtual, each_check};
use crate::common::Canaries;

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
    pub(crate) fn of(names: HashMap<String, Vec<IpAddr>>) -> Hosts {
        Hosts(Arc::new(Mutex::new(names)))
    }

    pub(crate) fn set(&self, host: &str, ips: Vec<IpAddr>) {
        self.0.lock().unwrap().insert(host.to_owned(), ips);
    }
}

impl Resolve for Hosts {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        self.0.lock().unwrap().get(host).cloned().ok_or(Dns::NoName)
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
    pub(crate) canaries: Canaries,
    /// The canary of the next census that starts; `None`: `canaries` as `[census] canary`.
    pub(crate) canary: Option<Canary<Hosts>>,
    /// The key and the settings of the publication of the next census that starts, and the key of its write probe.
    pub(crate) publish: Option<(u8, Publish)>,
    pub(crate) probe: Option<u8>,
    /// The key under which the next census that starts learns the pace of the installation.
    pub(crate) learns: Option<u32>,
    /// The installation of the next census that starts.
    pub(crate) of: Installation,
    /// The dial guard of the next census that starts.
    pub(crate) guard: Guard,
    net: Virtual,
    census: Option<Census>,
    /// The dialer of the last census that began.
    dials: Option<Arc<Net<Hosts>>>,
    /// The table of that dialer.
    table: Mutex<Option<Table>>,
    /// The counts of the dials of collect (`dialled`).
    opens: Opens,
    /// The last id that `relay_of` gave for an offset and its period.
    given: Mutex<BTreeMap<(i64, i64), i32>>,
}

impl World {
    /// A database with no relay, at `T0`, and no census yet.
    pub(crate) async fn new() -> World {
        let db = TempDb::without_fsync().await;
        let clock = Manual::new(T0);
        let hosts = Hosts::default();
        // The stand-in for collect makes more connections than the budget has, so it waits for the next.
        let net = Virtual::new(&clock);
        let collect = Collect {
            writer: db.writer().await,
            epochs: 0,
            guard: Guard::default(),
            hosts: hosts.clone(),
            table: Table::new(Arc::new(net.clone()), &NetMetrics::default()),
            sockets: BTreeMap::new(),
        };
        World {
            db,
            clock,
            hosts,
            collect,
            metrics: CensusMetrics::default(),
            canaries: Canaries::spawn().await,
            canary: None,
            publish: None,
            probe: None,
            learns: None,
            of: STILL,
            guard: Guard::default(),
            net,
            census: None,
            dials: None,
            table: Mutex::default(),
            opens: Opens::default(),
            given: Mutex::default(),
        }
    }

    /// Lets the relay map load in this database: the dictionary `relay_of_url_now` logs in as `canon_loader`
    /// (docs/spec/security.md#secrets), made here by SQL, which reads the map table alone.
    pub(crate) async fn load_map(&self) {
        for sql in [
            "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
            format!("GRANT SELECT ON {}.relay_of_url TO canon_loader", self.db.name()),
        ] {
            let ch = self.db.clickhouse();
            ch.query_raw(&sql).execute().await.unwrap();
        }
    }

    /// Registers `url` as `active` at `at_ms`, as a passed validation writes it (docs/spec/census.md#validation): health
    /// `unknown` and a `validated` row of the state log. Its check points are the start of slice `slot` (0 to 5) of
    /// each 30 min (docs/spec/census.md#pace, rule 1), and beside a live socket the first of them in each 2 h: the id is
    /// the first free one with that offset.
    pub(crate) async fn relay(&self, url: &str, slot: i64, at_ms: i64) -> Relay {
        self.relay_of(url, (slot * SLICE_MS, 4 * OPEN_READ_MS), at_ms)
            .await
    }

    /// As `relay`, with the first free id that has the offset `of` in the period `each`, both in ms. One id in `each` has
    /// it, about 7 million for a period of 2 h, so the search goes on after the last id that it gave.
    pub(crate) async fn relay_of(&self, url: &str, (of, each): (i64, i64), at_ms: i64) -> Relay {
        let canonical = canonical(url).unwrap();
        let (host, network) = (canonical.host().to_owned(), canonical.network().as_str());
        if url.contains(".test") {
            self.hosts.set(&host, vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
        }
        let pg = self.db.postgres();
        let taken: Vec<i32> = pg
            .query("SELECT id FROM relay_url", &[])
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        let last = self.given.lock().unwrap().get(&(of, each)).copied();
        let id = (last.map_or(1, |id| id + 1)..)
            .find(|id: &i32| {
                STILL.offset(RelayId(id.cast_unsigned()), each) == of && !taken.contains(id)
            })
            .unwrap();
        self.given.lock().unwrap().insert((of, each), id);
        pg.execute(
            "INSERT INTO host (name, network) VALUES ($1, $2) ON CONFLICT (name) DO NOTHING",
            &[&host, &network],
        )
        .await
        .unwrap();
        let host: i32 = pg
            .query_one(
                "INSERT INTO relay_url (id, url, norm_version, host, network, state, health, state_at, discovered_at, \
                   discovered_source) OVERRIDING SYSTEM VALUE \
                 VALUES ($1, $2, 1, (SELECT id FROM host WHERE name = $3), $5, 'active', 'unknown', $4, $4, \
                   'seed') RETURNING host",
                &[&id, &url, &host, &at(at_ms), &network],
            )
            .await
            .unwrap()
            .get(0);
        pg.execute(
            "INSERT INTO relay_state_log (relay_url_id, at, to_state, health, reason) \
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

    /// The dialer of a census, paced at the census gap of the default key: 200 ms (docs/spec/census.md#pace, rule 6).
    pub(crate) async fn dialer(&self) -> Net<Hosts> {
        let clock: Arc<dyn Clock> = Arc::new(self.net.a_minute_at_most());
        let table = Table::new(Arc::clone(&clock), &NetMetrics::default());
        *self.table.lock().unwrap() = Some(table.clone());
        Net::new(
            self.guard.clone(),
            self.hosts.clone(),
            table,
            clock,
            Coordination::connect(&self.db.postgres_url())
                .await
                .unwrap(),
            Duration::from_millis(200),
        )
    }

    /// The writer of a census chain on the clock `Quick`.
    pub(crate) async fn writer(&self) -> Writer {
        self.db.census_writer().await.with_inputs(Inputs {
            clock: Arc::new(Quick),
            ..Inputs::default()
        })
    }

    /// An attempt on `url` with the dialer of the census that runs, so on its table.
    pub(crate) async fn attempt(&self, url: &RelayUrl) -> validate::Outcome {
        let net = self.dials.as_ref().unwrap();
        Box::pin(validate::attempt(net, url, self.clock.now())).await
    }

    /// Starts a census at the time of the clock, and returns once its first round is open with its checks ended.
    pub(crate) async fn start(&mut self) {
        self.begin().await;
        self.opened(cycle::slice_end(self.clock.now())).await;
    }

    /// Starts a census at the time of the clock.
    pub(crate) async fn begin(&mut self) {
        let store = self.db.store_as("census").await;
        let of = self.of;
        let held = cycle::start(&store, &self.clock, of).await.unwrap();
        let signer = |key: u8| Signer::from_secret([key; 32]).unwrap();
        let publish = self.publish.clone();
        let publishes = publish.is_some();
        let monitor = publish.map(|(key, publish)| Monitor::new(signer(key), publish));
        let net = self.dialer().await.with_publication(monitor);
        let mut net = net.with_probe(self.probe.map(signer));
        if let Some(key) = self.learns {
            net = net.in_role(true).with_learned_pace(key);
        }
        net.learned(&self.clock).await.unwrap();
        let net = Arc::new(net);
        self.dials = Some(Arc::clone(&net));
        let writer = self.writer().await;
        let (rows, taken) = mpsc::channel(1);
        let (acks, acked) = watch::channel(None);
        let chain = tokio::spawn(chain::census::run(taken, writer, acks));
        let mut epochs = Epochs::new(rows, acked, held.first());
        let mut canary = self
            .canary
            .take()
            .unwrap_or_else(|| self.canaries.clone().canary(Hosts::of));
        let (stop, stopped) = oneshot::channel::<()>();
        let (clock, metrics) = (self.clock.clone(), self.metrics.clone());
        let task = tokio::spawn(async move {
            let place = match publishes {
                true => Vantage::Cell("u0".to_owned()),
                false => Vantage::Off,
            };
            let mut checks =
                Checks::new(&net, of, None).with_places(Places::new(None, None, place));
            Box::pin(cycle::rounds(
                &store,
                &held,
                &mut checks,
                &mut canary,
                &mut epochs,
                &clock,
                &metrics,
                async {
                    let _ = stopped.await;
                },
            ))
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

    /// Waits until the round that ends at `end` is open and its checks have ended. The clock goes on to a check that
    /// starts later in it: a `dormant` relay is due some hours after the row that made it so.
    pub(crate) async fn opened(&mut self, end: i64) {
        let open = each_check(&self.clock, end);
        let task = &mut self.census.as_mut().unwrap().task;
        tokio::select! {
            open = tokio::time::timeout(DEADLINE, open) => {
                assert!(open.is_ok(), "no round that ends at {end} opened");
            }
            ended = task => panic!("the loop ended: {ended:?}"),
        }
    }

    /// Ends the open round and has it judged, with the clock at `next`: the next round starts there, or at the end of
    /// this one when `next` is that end. Returns once the next round is open with its checks ended.
    pub(crate) async fn judge(&mut self, next: i64) {
        self.close(next);
        self.opened(cycle::slice_end(next)).await;
    }

    /// `judge` when the next round checks `silent`, a relay that never answers: the timeouts of the check (10 s of the
    /// tokio clock) pass at once, from the first dial to it on that the budget counts, its check or a probe before it.
    /// Only for a next round that checks no other relay: the check of a relay that answers could time out too.
    pub(crate) async fn judge_silent(&mut self, next: i64, silent: &Relay) {
        let before = self.counted(silent).await;
        self.close(next);
        let end = Some(cycle::slice_end(next));
        let first = Instant::now();
        while self.counted(silent).await == before {
            assert!(
                first.elapsed() < DEADLINE,
                "the check at {next} does not start"
            );
        }
        let asked = self.clock.deadline();
        while *asked.borrow() != end {
            assert!(
                first.elapsed() < DEADLINE,
                "no round that ends at {end:?} opened"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
            tokio::time::pause();
            tokio::time::advance(READ_TIMEOUT).await;
            tokio::time::resume();
        }
    }

    /// The budget row of `r`: when all its connections are back, and those of the day. Each connection changes it.
    async fn counted(&self, r: &Relay) -> Option<(Option<SystemTime>, i32)> {
        self.db
            .postgres()
            .query_opt(
                "SELECT conns_full, conns_day FROM relay_status WHERE relay_url_id = $1",
                &[&r.id.0.cast_signed()],
            )
            .await
            .unwrap()
            .map(|row| (row.get(0), row.get(1)))
    }

    /// The `live` rows of the sockets of collect to `relays` in the slice from `from`, which has ended.
    pub(crate) async fn deliveries(&mut self, relays: &[&Relay], from: i64) {
        let mut rows = Vec::new();
        for r in relays {
            rows.extend(self.collect.live(r, from).await);
        }
        self.collect.write(rows, from + SLICE_MS + 5_000).await;
    }

    /// Ends the open round and has it judged, with the clock at `next`, and waits for nothing.
    pub(crate) fn close(&self, next: i64) {
        let end = self.clock.deadline().borrow().unwrap();
        self.clock.set(next.max(end + EVIDENCE_WAIT_MS));
    }

    /// What the 10 s tick of the role does for the day counters: the rounds here run without it.
    pub(crate) async fn tick(&self) {
        self.dials.as_ref().unwrap().write_asks().await;
    }

    /// The wait of a second open after a first one, to two addresses: the gap of the pace of the census.
    pub(crate) fn gap(&self) -> Duration {
        let table = self.table.lock().unwrap().clone().unwrap();
        let ip = |n| IpAddr::V4(Ipv4Addr::new(198, 51, 100, n));
        while table.try_open(ip(1)).is_err() {
            // The clock of the dials goes on with each wait.
            self.net.pass(Duration::from_secs(1));
        }
        table.try_open(ip(2)).unwrap_err()
    }

    /// A tick of collect that puts the counts `opens` of its dials into its row, then one of the census, `n` times:
    /// each time as many dials more.
    pub(crate) async fn dialled(&mut self, n: usize, opens: Opens) {
        for _ in 0..n {
            self.opens = self.opens.plus(opens);
            self.opens.live = opens.live;
            let stages = serde_json::json!({"collect": {"opens": self.opens}}).to_string();
            let sql = "INSERT INTO governor VALUES (1, now(), 0, 0, 'reading', 'may_start', 'none', 0, 0, 0, 0, 0, 0, \
                         0, '', $1::text::jsonb) ON CONFLICT (id) DO UPDATE SET stages = excluded.stages";
            let pg = self.db.postgres();
            pg.execute(sql, &[&stages]).await.unwrap();
            let net = self.dials.as_ref().unwrap();
            net.count_dials(&self.clock).await;
        }
    }

    /// The state and health of `r` in the registry.
    pub(crate) async fn health(&self, r: &Relay) -> (String, String) {
        let row = self
            .db
            .postgres()
            .query_one(
                "SELECT state, health FROM relay_url WHERE id = $1",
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
                 FROM relay_state_log WHERE relay_url_id = $1 AND round IS NOT NULL ORDER BY at",
                &[&r.id.0.cast_signed()],
            )
            .await
            .unwrap()
            .iter()
            .map(|l| (l.get(0), l.get(1), l.get(2), l.get(3), l.get(4)))
            .collect()
    }

    /// `refused_since` of `r` in ms: the start of its run of refusals.
    pub(crate) async fn refused_since(&self, r: &Relay) -> Option<i64> {
        let row = self
            .db
            .postgres()
            .query_opt(
                "SELECT floor(extract(epoch FROM refused_since) * 1000)::bigint FROM relay_status WHERE relay_url_id = $1",
                &[&r.id.0.cast_signed()],
            )
            .await
            .unwrap();
        row.and_then(|row| row.get(0))
    }

    /// The pause and the counts of the host of `r` now, as both roles read them before each new connection.
    pub(crate) async fn host(&self, r: &Relay) -> HostStatus {
        let coordination = Coordination::connect(&self.db.postgres_url())
            .await
            .unwrap();
        let now = at(self.clock.now());
        coordination.host(r.host, now).await.unwrap()
    }

    /// The refusal line that `relay show` prints for `r` now, with each time in ms: the document of the relay, in the
    /// words of the census. After `load_map`.
    pub(crate) async fn refusal_line(&self, r: &Relay) -> Option<String> {
        let form = Form {
            day: |ms| ms.to_string(),
            clock: |ms| ms.to_string(),
            count: |n| n.to_string(),
            window: str::to_owned,
            inert: str::to_owned,
        };
        relay_lines::refused(&self.refused(r).await, &form)
    }

    /// The refusals of `r` in the document of the relay, now. After `load_map`.
    pub(crate) async fn refused(&self, r: &Relay) -> Refused {
        let collect = lookup::Collect {
            runs: true,
            networks: bigbrotr_core::url::Network::ALL.to_vec(),
            own_hosts: Default::default(),
            relays: lookup::Relays::Discovered,
        };
        let url = canonical(&r.url).unwrap();
        let store = self.db.store_as(&self.db.reader().await).await;
        let doc = lookup::relay(&store, &url, &collect, self.clock.now()).await;
        doc.unwrap().refused
    }

    /// The socket state of `r` as the tick of collect writes it.
    pub(crate) async fn socket(&self, r: &Relay, state: &str) {
        self.db
            .postgres()
            .execute(
                "INSERT INTO relay_status (relay_url_id, at, socket, attempts) VALUES ($1, $2, $3, 0) \
                 ON CONFLICT (relay_url_id) DO UPDATE SET socket = excluded.socket",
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
    pub(crate) guard: Guard,
    hosts: Hosts,
    table: Table,
    sockets: BTreeMap<u32, Vec<Socket>>,
}

impl Collect {
    /// A new live connection to `r` at `at_ms`: its `open` row, and the `read` row of the first answer to its live
    /// `REQ` when it opened: with kinds, the filter that every relay which serves this installation answers. The socket
    /// stays open.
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
                    .send(Message::text(r#"["REQ","live",{"kinds":[1],"limit":0}]"#))
                    .await
                    .unwrap();
                let answer = tokio::time::timeout(DEADLINE, socket.ws.next()).await;
                assert!(
                    matches!(&answer, Ok(Some(Ok(Message::Text(t)))) if t.starts_with(r#"["EOSE""#)),
                    "{answer:?}"
                );
                self.sockets.entry(r.id.0).or_default().push(socket);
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

    /// The `live` row of `r` in the slice `[from, from + 5 min)`: from the first pong of its sockets to the last. `None`
    /// when no socket to it is open: a socket that ended gives no pong and is dropped.
    pub(crate) async fn live(&mut self, r: &Relay, from: i64) -> Option<CheckRow> {
        let mut open = Vec::new();
        for mut socket in self.sockets.remove(&r.id.0).unwrap_or_default() {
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
            if tokio::time::timeout(DEADLINE, ponged)
                .await
                .unwrap()
                .is_some()
            {
                open.push(socket);
            }
        }
        if open.is_empty() {
            return None;
        }
        self.sockets.insert(r.id.0, open);
        let mut row = CheckRow::new(
            CheckKind::Live,
            r.host,
            r.id.0,
            from + 20_000,
            CheckStatus::Ok,
        );
        row.method = COLLECT;
        row.last_at_ms = Some(from + SLICE_MS - 20_000);
        row.events = Some(0);
        Some(row)
    }

    /// The sockets to `r` that are open, as the last `live` found them.
    pub(crate) fn holds(&self, r: &Relay) -> usize {
        self.sockets.get(&r.id.0).map_or(0, Vec::len)
    }

    /// The next `EVENT` on a socket to `r`: its id.
    pub(crate) async fn event(&mut self, r: &Relay) -> String {
        let socket = &mut self.sockets.get_mut(&r.id.0).unwrap()[0];
        let event = async {
            loop {
                if let Message::Text(text) = socket.ws.next().await.unwrap().unwrap()
                    && let Ok(RelayMsg::Event { event, .. }) = RelayMsg::parse(text.as_bytes())
                {
                    return serde_json::from_slice::<serde_json::Value>(event).unwrap()["id"]
                        .as_str()
                        .unwrap()
                        .to_owned();
                }
            }
        };
        tokio::time::timeout(DEADLINE, event).await.unwrap()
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
