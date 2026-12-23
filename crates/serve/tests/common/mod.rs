//! A serve on a free port of 127.0.0.1 over a `TempDb`, and an HTTP client that sends the bytes it is given: a client
//! library would repair the requests these tests are about.

#[path = "../../../bigbrotr/tests/common/schema.rs"]
pub(crate) mod schema;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use bigbrotr_core::Level;
use bigbrotr_core::doc::{AccessMode, Software, Source};
use bigbrotr_core::policy::KindPolicy;
use bigbrotr_query::config::{
    CollectPlan, DiskPlan, FilterPlan, KeyValue, Loaded, MemorySplit, Threshold, TrafficPlan,
};
use bigbrotr_query::meta::About;
use bigbrotr_query::status;
use bigbrotr_query::{Budget, Collect, Installation, Query, Relays};
use bigbrotr_serve::access::Access;
use bigbrotr_serve::http::{self, App, Limits, Pages, Routes, Trust};
use bigbrotr_serve::tokens;
use bigbrotr_store::Store;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::testkit::TempDb;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket};

/// The secrets of the two tokens of `access`, one for each scope.
pub(crate) const OPS: &str = "bbt_0b5";
pub(crate) const READ: &str = "bbt_4ead";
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

/// `app` on an empty pair of databases, for a test whose routes read no table.
pub(crate) async fn bare(db: &TempDb) -> Arc<App> {
    Arc::new(open_to_all(db, "bigbrotr").await)
}

/// The limits of the specification for an hour in place of a minute: a stall of the shared engines ends no window in
/// the middle of a test.
pub(crate) const HOUR: Limits = Limits {
    window: Duration::from_secs(3_600),
    ..Limits::START
};

/// `bare` with these limits, and with the proxies of `trust`.
pub(crate) async fn limited(db: &TempDb, limits: Limits, trust: Trust) -> Arc<App> {
    let app = open_to_all(db, "bigbrotr").await;
    Arc::new(app.limited(limits).trusting(trust))
}

async fn open_to_all(db: &TempDb, user: &str) -> App {
    let (operator, visitor) = (query(db, user).await, query(db, user).await);
    let installation = installation(&db.postgres_url()).await;
    App::public(access(), operator, visitor, installation)
}

/// A serve in `private` mode whose `operator` reads.
pub(crate) async fn private(db: &TempDb, operator: Query) -> Arc<App> {
    let installation = installation(&db.postgres_url()).await;
    Arc::new(App::private(access(), operator, installation))
}

/// The query core as the ClickHouse user `user`, as serve opens it.
pub(crate) async fn query(db: &TempDb, user: &str) -> Query {
    query_over(db, db.store_as(user).await).await
}

/// The query core over `store`.
pub(crate) async fn query_over(db: &TempDb, store: Store) -> Query {
    query_storing(db, store, KindPolicy::all(Level::Full)).await
}

/// `query_over` of an installation with these levels of the kinds.
pub(crate) async fn query_storing(db: &TempDb, store: Store, kinds: KindPolicy) -> Query {
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    let collect = Collect {
        runs: true,
        relays: Relays::Discovered,
    };
    let source = Source {
        name: None,
        npub: None,
    };
    Query::new(store, coordination, collect, kinds, source)
        .await
        .unwrap()
}

/// What a serve says of itself, over a connection of its own to PostgreSQL at `url`.
pub(crate) async fn installation(url: &str) -> Installation {
    let limits = status::Limits {
        bandwidth: None,
        live_pool: 16_000_000,
        cold_quota: 200_000_000,
        transfer_per_month: None,
        new_connections_per_second: 20,
        collect_memory: 2_000_000_000,
        clickhouse_memory: 5_000_000_000,
        postgres_memory: 300_000_000,
        collects: true,
        rules: &[],
    };
    let coordination = Coordination::connect(url).await.unwrap();
    Installation::new(coordination, limits, loaded(), about())
}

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
        geo: false,
        nip66: false,
        has_seeds: false,
    }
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
            fixed_bytes: 2_147_483_648,
            tor_bytes: 0,
            rank_bytes: 0,
            clickhouse_bytes: 5_000_000_000,
            collect_bytes: 2_000_000_000,
            serve_bytes: 600_000_000,
            postgres_bytes: 300_000_000,
        },
        collect: CollectPlan {
            discovered: true,
            relays: 20,
            need_bytes: 10_000_000_000,
            seeds_date: "2026-12-01".to_owned(),
            sockets: 40,
            live: 20,
            history_pool: 20,
            socket_room: 800,
            history_floor: 20,
            socket_bytes: 589_824,
            message_pool_bytes: 67_108_864,
            events_per_day: 1_000_000,
            dedupe_map_bytes: 380_000_000,
            working_memory_bytes: 500_000_000,
            pool_floor_bytes: 200_000_000,
            live_pool_bytes: 16_000_000,
            history_cap_bytes: 100_000_000,
            cold_total_bytes: 100_000_000,
            cold_per_relay_bytes: 12_500_000,
            max_event_size_bytes: 262_144,
            message_limit_bytes: 263_168,
        },
        disk: DiskPlan {
            refuse: threshold,
            collection_stop: threshold,
            history_stop: threshold,
            alert: threshold,
        },
        traffic: TrafficPlan {
            bandwidth_bytes_per_s: None,
            transfer_per_month_bytes: None,
            live_month_bytes: 1_000_000_000,
        },
        filters: FilterPlan {
            live_kinds: None,
            live_known: false,
            history_kinds: None,
            live_only: Vec::new(),
            live: "all kinds".to_owned(),
            history: "all kinds".to_owned(),
        },
        history_from: "all".to_owned(),
    }
}

/// The budget of a test whose property is an answer: the rows of the operator, and the longest time that `reader` may set
/// for a statement (`max_execution_time`, migrations/clickhouse/0001_record.sql). While a disk sync stalls, the whole
/// shared server waits, and `Budget::OPERATOR` gives a request 10 s.
pub(crate) const ANSWER: Budget = Budget {
    max_time: Duration::from_secs(3_600),
    ..Budget::OPERATOR
};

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
    Answer::parse(&answer)
}

/// `get` with the token of `secret`.
pub(crate) async fn asked(addr: SocketAddr, target: &str, secret: &str) -> Answer {
    let bearer = format!("authorization: Bearer {secret}");
    send(addr, "GET", target, &[&bearer], "").await
}

pub(crate) async fn get(addr: SocketAddr, target: &str) -> Answer {
    send(addr, "GET", target, &[], "").await
}
