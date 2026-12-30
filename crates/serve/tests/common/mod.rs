//! A serve on a free port of 127.0.0.1 over a `TempDb`, and an HTTP client that sends the bytes it is given: a client
//! library would repair the requests these tests are about.

#[path = "../../../bigbrotr/tests/common/schema.rs"]
pub(crate) mod schema;

use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use bigbrotr_core::Level;
use bigbrotr_core::doc::{AccessMode, Software, Source, StatusDoc};
use bigbrotr_core::policy::KindPolicy;
use bigbrotr_query::config::{
    CollectPlan, DiskPlan, FilterPlan, KeyValue, Loaded, MemoryPart, MemorySplit, Threshold,
    TrafficPlan,
};
use bigbrotr_query::meta::About;
use bigbrotr_query::status::{self, ScreenLine};
use bigbrotr_query::{Budget, Collect, Frame, Installation, Query, Relays, Shown};
use bigbrotr_serve::access::Access;
use bigbrotr_serve::http::{self, App, Limits, Pages, Routes, Trust};
use bigbrotr_serve::tokens;
use bigbrotr_store::Store;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::governor::{Bulk, Governor, Guard, Live};
use bigbrotr_store::testkit::TempDb;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::task::JoinSet;

/// The secrets of the two tokens of `access`, one for each scope.
pub(crate) const OPS: &str = "bbt_0b5";
pub(crate) const READ: &str = "bbt_4ead";
/// `[identity] name` of the serve of a test.
const NAME: Option<&str> = Some("Example Observatory");
/// The hash of the configuration that the serve of a test loaded.
pub(crate) const CONFIG_HASH: &str =
    "3c1f9a02b4d6e8f03c1f9a02b4d6e8f03c1f9a02b4d6e8f03c1f9a02b4d6e8f0";
pub(crate) const COOKIE_KEY: [u8; 32] = [7; 32];

pub(crate) fn access() -> Access {
    let file = format!("ops {OPS} unlimited ops\nagent {READ} 200M read\n");
    Access::new(tokens::parse(&file).unwrap(), COOKIE_KEY)
}

/// A serve in `public` mode over `db`, for a test that is not about access: a request needs no token, and it reads as
/// `reader`, so the test chooses its budget.
pub(crate) async fn app(db: &TempDb) -> Arc<App> {
    let reader = db.reader().await;
    Arc::new(open_to_all(db, &reader).await)
}

/// `app` of an installation with `[rank] seeds`.
#[allow(dead_code)]
pub(crate) async fn seeded(db: &TempDb) -> Arc<App> {
    let reader = db.reader().await;
    Arc::new(open(db, &reader, true).await)
}

/// `app` with the memory of an installed serve, which looks at the state of the tables again after `look`.
#[allow(dead_code)]
pub(crate) async fn keeping(db: &TempDb, look: Duration) -> Arc<App> {
    let reader = db.reader().await;
    let core = async || Box::pin(query(db, &reader)).await.keeping(look);
    let (operator, visitor) = (core().await, core().await);
    let mut installation = Box::pin(installation(&db.postgres_url())).await;
    installation.about.access_mode = AccessMode::Public;
    let app = App::public(access(), operator, visitor, installation);
    Arc::new(app.limited(HOUR))
}

/// `app` on an empty pair of databases, for a test whose routes read no table.
pub(crate) async fn bare(db: &TempDb) -> Arc<App> {
    Arc::new(open_to_all(db, "bigbrotr").await)
}

/// The limits of the specification for an hour in place of a minute, and with the time of `ANSWER` for a request: a stall
/// of the shared engines ends neither in the middle of a test.
pub(crate) const HOUR: Limits = Limits {
    window: Duration::from_secs(3_600),
    operator_budget: ANSWER,
    anonymous_budget: Budget {
        max_time: ANSWER.max_time,
        ..Budget::ANONYMOUS
    },
    ..Limits::START
};

/// `bare` with these limits, and with the proxies of `trust`.
pub(crate) async fn limited(db: &TempDb, limits: Limits, trust: Trust) -> Arc<App> {
    let app = open_to_all(db, "bigbrotr").await;
    Arc::new(app.limited(limits).trusting(trust))
}

async fn open_to_all(db: &TempDb, user: &str) -> App {
    open(db, user, false).await
}

async fn open(db: &TempDb, user: &str, ranks: bool) -> App {
    // each on the heap: together they are more than a future of a test may hold
    let operator = Box::pin(query(db, user)).await.ranking(ranks);
    let visitor = Box::pin(query(db, user)).await.ranking(ranks);
    let mut installation = Box::pin(installation(&db.postgres_url())).await;
    installation.about.access_mode = AccessMode::Public;
    App::public(access(), operator, visitor, installation).limited(HOUR)
}

/// A serve in `public` mode as an installation runs it: `reader` for a token, `reader_public` for a request without one.
pub(crate) async fn public(db: &TempDb) -> App {
    let operator = Box::pin(query(db, &db.reader().await)).await;
    let anonymous = Box::pin(query(db, &visitor(db).await)).await;
    public_over(db, operator, anonymous).await
}

/// The same with the two queries given.
pub(crate) async fn public_over(db: &TempDb, operator: Query, anonymous: Query) -> App {
    let mut installation = Box::pin(installation(&db.postgres_url())).await;
    installation.about.access_mode = AccessMode::Public;
    App::public(access(), operator, anonymous, installation).limited(HOUR)
}

/// The user of the requests without a token, `reader_public`, with its whole profile but for the time: that of a statement
/// on the shared server is no property of an answer.
pub(crate) async fn visitor(db: &TempDb) -> String {
    let visitor = db.reader_public().await;
    let time =
        format!("ALTER USER {visitor} SETTINGS PROFILE 'bb_public', max_execution_time = 3600");
    db.clickhouse().query(&time).execute().await.unwrap();
    visitor
}

/// A serve in `private` mode whose `operator` reads.
pub(crate) async fn private(db: &TempDb, operator: Query) -> Arc<App> {
    let installation = Box::pin(installation(&db.postgres_url())).await;
    Arc::new(App::private(access(), operator, installation).limited(HOUR))
}

/// The query core as the ClickHouse user `user`, as serve opens it.
pub(crate) async fn query(db: &TempDb, user: &str) -> Query {
    query_over(db, db.store_as(user).await).await
}

/// The query core over `store`.
pub(crate) async fn query_over(db: &TempDb, store: Store) -> Query {
    query_storing(db, store, KindPolicy::all(Level::Full)).await
}

/// `query_over` of an installation with these levels of the kinds. It collects while one of them is kept.
pub(crate) async fn query_storing(db: &TempDb, store: Store, kinds: KindPolicy) -> Query {
    query_of(db, store, kinds, Source::default()).await
}

/// `query_storing` of the installation `source`.
pub(crate) async fn query_of(
    db: &TempDb,
    store: Store,
    kinds: KindPolicy,
    source: Source,
) -> Query {
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    let collect = Collect {
        runs: kinds != KindPolicy::all(Level::Skip),
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: Relays::Discovered,
    };
    Query::new(store, coordination, collect, kinds, source)
        .await
        .unwrap()
}

/// What a serve says of itself, over a connection of its own to PostgreSQL at `url`.
pub(crate) async fn installation(url: &str) -> Installation {
    named(url, NAME).await
}

/// `installation` with the `identity.name` `name`.
pub(crate) async fn named(url: &str, name: Option<&str>) -> Installation {
    let coordination = Coordination::connect(url).await.unwrap();
    let frame = Frame {
        name: name.map(str::to_owned),
        config_hash: CONFIG_HASH.to_owned(),
        user_agent: AGENT.to_owned(),
        screen,
    };
    Installation::new(coordination, shown(), about(), frame)
}

/// What the file of the installation gives the documents.
pub(crate) fn shown() -> Shown {
    let limits = status::Limits {
        bandwidth: None,
        transfer_per_month: None,
        new_connections_per_second: 20,
        collect_memory: 2_000_000_000,
        clickhouse_memory: 5_000_000_000,
        postgres_memory: 300_000_000,
        collects: true,
        runs_census: true,
        asks_history: true,
        records_relays: true,
        rules: &[],
        disk: || None,
        relays: Relays::Discovered,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
    };
    let loaded = loaded();
    Shown { limits, loaded }
}

/// What relays read of the installation of `about`.
pub(crate) const AGENT: &str =
    "bigbrotr/0.6.0 (+https://bigbrotr.com/operators; mailto:ops@example.org)";

/// The build and the file of a private serve with both surfaces.
fn about() -> About {
    About {
        software: Software {
            version: "0.6.0".to_owned(),
            commit: None,
        },
        access_mode: AccessMode::Private,
        contact: Some("mailto:ops@example.org".to_owned()),
        api: true,
        web: true,
        relay: false,
        geo: false,
        nip66: false,
        nip85: false,
        nip85_served: false,
        nip85_relays: false,
    }
}

/// Two lines in the place of the first screen of `bigbrotr status`, whose words are of the binary and tested there.
fn screen(doc: &StatusDoc) -> Vec<ScreenLine> {
    let state = serde_json::to_value(doc.verdict.state).unwrap();
    let line = |label: &str, fact: &str| ScreenLine {
        label: label.to_owned(),
        groups: vec![vec![fact.to_owned()]],
        ..ScreenLine::default()
    };
    vec![
        line("verdict", state.as_str().unwrap()),
        line("more", "bigbrotr status collect"),
    ]
}

/// A loaded file with one key.
fn loaded() -> Loaded {
    let threshold = Threshold::Bytes(10_000_000_000);
    Loaded {
        values: vec![KeyValue {
            key: "collect.since".to_owned(),
            value: "all".into(),
        }],
        memory: MemorySplit {
            memory_bytes: 11_000_000_000,
            parts: [
                ("clickhouse", 7_000_000_000, "what is left"),
                ("collect", 3_000_000_000, "its sockets"),
                ("postgres", 300_000_000, "its connections"),
            ]
            .map(|(service, bytes, why)| MemoryPart {
                service: service.to_owned(),
                bytes,
                why: why.to_owned(),
            })
            .to_vec(),
            rank_bytes: 0,
        },
        collect: Some(CollectPlan {
            discovered: true,
            relays: 20,
            need_bytes: 10_000_000_000,
            seeds_date: Some("2026-12-01".to_owned()),
            sockets: 40,
            live: 20,
            history_pool: 20,
            socket_room: 800,
            history_floor: 20,
            socket_bytes: 589_824,
            message_pool_bytes: 67_108_864,
            live_month_bytes: 1_000_000_000,
            dedupe_map_bytes: 380_000_000,
            working_memory_bytes: 500_000_000,
            pool_floor_bytes: 200_000_000,
            live_pool_bytes: 16_000_000,
            history_cap_bytes: 100_000_000,
            cold_total_bytes: 100_000_000,
            cold_per_relay_bytes: 12_500_000,
            max_event_size_bytes: 262_144,
            message_limit_bytes: 263_168,
        }),
        disk: DiskPlan {
            refuse: threshold,
            collection_stop: threshold,
            history_stop: threshold,
            alert: threshold,
        },
        traffic: TrafficPlan {
            bandwidth_bytes_per_s: None,
            transfer_per_month_bytes: None,
            live_relays: None,
        },
        filters: FilterPlan {
            live_kinds: None,
            live_known: true,
            history_kinds: None,
            live_only: Vec::new(),
            live: "the kinds that a NIP names and those of the record; all kinds on a relay that takes no list"
                .to_owned(),
            history: "all kinds".to_owned(),
        },
        history_from: "all".to_owned(),
    }
}

/// A row of the governor of a collect that reads: with it an installation has a status.
pub(crate) fn tick() -> Governor {
    Governor {
        at: SystemTime::now(),
        credit: 1 << 29,
        cap: 1 << 30,
        live: Live::Reading,
        bulk: Bulk::MayStart,
        guard: Guard::None,
        p: Some(7.0),
        m: None,
        l: None,
        delayed: 0,
        rejected: 0,
        disk_free: 212_118_002_176,
        wanted: 0,
        reason: "calm: credit up".to_owned(),
        stages: json!({ "store": { "tables_bytes": 312_004_118u64, "volume_bytes": 500_000_000_000u64,
                                   "disk_free_min_bytes": 10_000_000_000u64 } }),
    }
}

/// A way to the ClickHouse of `db` that ends with the tasks it gives: from then on its port refuses every connection.
pub(crate) async fn with_proxy(db: &TempDb) -> (SocketAddr, JoinSet<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = listener.local_addr().unwrap();
    let target = db.clickhouse_addr().to_owned();
    // Its connections are its own tasks: the end of the proxy ends them, and closes its port.
    let mut clickhouse = JoinSet::new();
    clickhouse.spawn(async move {
        let mut links = JoinSet::new();
        while let Ok((mut from, _)) = listener.accept().await {
            let target = target.clone();
            links.spawn(async move {
                let mut to = TcpStream::connect(target).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut from, &mut to).await;
            });
        }
    });
    (proxy, clickhouse)
}

/// The budget of a test whose property is an answer: the rows of the operator, and the longest time that `reader` may set
/// for a statement (`max_execution_time`, migrations/clickhouse/views.sql). While a disk sync stalls, the whole
/// shared server waits, and `Budget::OPERATOR` gives a request 10 s.
pub(crate) const ANSWER: Budget = Budget {
    max_time: Duration::from_secs(3_600),
    ..Budget::OPERATOR
};

/// Takes PostgreSQL away from every process that reads `db`, as while its container restarts.
pub(crate) async fn without_postgres(db: &TempDb) {
    let name = db.name();
    let gone = format!(
        "UPDATE pg_database SET datallowconn = false WHERE datname = '{name}'; \
         SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{name}' AND pid != pg_backend_pid()"
    );
    db.postgres().batch_execute(&gone).await.unwrap();
}

/// Serves `api` and `web` until the runtime of the test ends.
pub(crate) async fn start(app: Arc<App>, api: Routes, web: Pages) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = http::router(app, Some(api), web);
    tokio::spawn(http::serve(listener, router, std::future::pending()));
    addr
}

/// One answer as it came over the wire.
#[derive(Clone, Debug)]
pub(crate) struct Answer {
    pub(crate) status: u16,
    /// Names in lower case.
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl Answer {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        let mut found = self.headers.iter().filter(|(n, _)| n == name);
        let value = found.next().map(|(_, v)| v.as_str());
        assert!(found.next().is_none(), "{name} twice: {:?}", self.headers);
        value
    }

    pub(crate) fn text(&self) -> &str {
        std::str::from_utf8(&self.body).unwrap()
    }

    /// The JSON of the body. A problem is one that `/openapi.json` describes.
    pub(crate) fn json(&self) -> serde_json::Value {
        static OPENAPI: LazyLock<serde_json::Value> =
            LazyLock::new(|| serde_json::from_str(&http::api().openapi()).unwrap());
        let body =
            serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("{e}: {:?}", self.text()));
        if self.header("content-type") == Some("application/problem+json") {
            let problem = &OPENAPI["components"]["schemas"]["problem"];
            let mut errors = Vec::new();
            schema::validate(&OPENAPI, problem, &body, "problem", &mut errors);
            assert!(errors.is_empty(), "{errors:?}: {body}");
        }
        body
    }

    /// The document of an answer that has to be `200`.
    pub(crate) fn ok(&self) -> serde_json::Value {
        assert_eq!(self.status, 200, "{}", self.text());
        self.json()
    }

    /// Reads the bytes of one connection that the server closed.
    pub(crate) fn parse(bytes: &[u8]) -> Answer {
        let head = bytes
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .unwrap_or_else(|| panic!("no answer: {:?}", String::from_utf8_lossy(bytes)));
        let text = std::str::from_utf8(&bytes[..head]).unwrap();
        let mut lines = text.split("\r\n");
        let status = lines.next().unwrap().split(' ').nth(1).unwrap();
        Answer {
            status: status.parse().unwrap(),
            headers: lines
                .map(|l| {
                    let (name, value) = l.split_once(':').unwrap();
                    (name.to_ascii_lowercase(), value.trim().to_owned())
                })
                .collect(),
            body: bytes[head + 4..].to_vec(),
        }
    }
}

/// `method` on `target` with the lines `headers`, on a connection of its own.
pub(crate) async fn send(
    addr: SocketAddr,
    method: &str,
    target: &str,
    headers: &[&str],
    body: &str,
) -> Answer {
    let from = IpAddr::V4(Ipv4Addr::LOCALHOST);
    send_from(from, addr, method, target, headers, body).await
}

/// `send` from the address `from` of this computer: every address of 127.0.0.0/8 is one.
pub(crate) async fn send_from(
    from: IpAddr,
    addr: SocketAddr,
    method: &str,
    target: &str,
    headers: &[&str],
    body: &str,
) -> Answer {
    let mut request = format!("{method} {target} HTTP/1.1\r\nhost: serve\r\nconnection: close\r\n");
    for line in headers {
        request.push_str(line);
        request.push_str("\r\n");
    }
    if !body.is_empty() {
        request.push_str(&format!("content-length: {}\r\n", body.len()));
    }
    request.push_str("\r\n");
    request.push_str(body);
    // A server on an address that is not loopback has a client on the same one.
    let mut stream = if addr.ip().is_loopback() && addr.is_ipv4() {
        let socket = TcpSocket::new_v4().unwrap();
        socket.bind(SocketAddr::new(from, 0)).unwrap();
        socket.connect(addr).await.unwrap()
    } else {
        tokio::net::TcpStream::connect(addr).await.unwrap()
    };
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.unwrap();
    let answer = Answer::parse(&answer);
    if (answer.header("content-type")).is_some_and(|kind| kind.starts_with("text/html")) {
        keep_page(target, answer.status, &answer.body);
    }
    answer
}

/// Writes a page and its address into the folder that `BB_PAGES` names, for a person who looks at the pages of the tests:
/// `web.the_home_page.003.200.html` is the fourth page of a test, answered with 200. Without `BB_PAGES`, nothing.
pub(crate) fn keep_page(url: &str, status: u16, html: &[u8]) {
    static PAGES: AtomicUsize = AtomicUsize::new(0);
    let Some(folder) = std::env::var_os("BB_PAGES") else {
        return;
    };
    let thread = std::thread::current();
    let test = thread.name().unwrap_or("test").replace("::", ".");
    let n = PAGES.fetch_add(1, Ordering::Relaxed);
    let path = |end| Path::new(&folder).join(format!("{test}.{n:03}.{status}.{end}"));
    std::fs::write(path("html"), html).unwrap();
    std::fs::write(path("url"), url).unwrap();
}

/// `get` with the token of `secret`.
pub(crate) async fn asked(addr: SocketAddr, target: &str, secret: &str) -> Answer {
    let bearer = format!("authorization: Bearer {secret}");
    send(addr, "GET", target, &[&bearer], "").await
}

pub(crate) async fn get(addr: SocketAddr, target: &str) -> Answer {
    send(addr, "GET", target, &[], "").await
}

/// Every log line of the process as JSON text, at every level: one subscriber for the binary, because tracing asks
/// each callsite once which subscriber wants it.
#[allow(dead_code)]
pub(crate) fn log() -> Arc<Mutex<Vec<u8>>> {
    #[derive(Clone)]
    struct Lines(Arc<Mutex<Vec<u8>>>);
    impl Write for Lines {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    static LOG: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    Arc::clone(LOG.get_or_init(|| {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let writer = Lines(Arc::clone(&lines));
        tracing_subscriber::fmt()
            .json()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .init();
        lines
    }))
}
