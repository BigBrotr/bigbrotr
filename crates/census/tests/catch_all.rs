//! The made-up path of the alias test by the census (docs/spec/census.md#alias-test, #alias-retest; docs/spec/collect.md#one-walk)
//! on replay relays and the engines of compose.yaml: one database per test, the census user, the relays on loopback
//! reached by names of a fixed resolver, the time of the census on a clock that the test moves. The checks are SQL on
//! `endpoint` and `relay_status` and replay counters read here, never values read from the census.
#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "common/clock.rs"]
mod clock;

use std::collections::HashMap;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bigbrotr_census::alias::Tester;
use bigbrotr_census::canary::Canary;
use bigbrotr_census::checks::Net;
use bigbrotr_census::cycle;
use bigbrotr_census::discover;
use bigbrotr_census::metrics::CensusMetrics;
use bigbrotr_census::places::Places;
use bigbrotr_core::RelayId;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_net::addr::{Clock, Table};
use bigbrotr_net::dial::{Dns, Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_replay::{At, Config, Handle, Hostile, Rate, Refusal, Server, fixtures};
use bigbrotr_store::census::CensusLock;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::migrations::{self, CLICKHOUSE, Files, Migration, Options, SchemaLock};
use bigbrotr_store::testkit::{Manual, TempDb};
use clock::{STILL, Virtual};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::accept_hdr;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

/// 2026-12-09 22:00:00 UTC: an hour boundary.
const T0: i64 = 1_796_853_600_000;
const MIN: i64 = 60_000;
const DAY: i64 = 86_400_000;
/// A wait on an event that never comes fails the test here: a hang guard, never a measure.
const DEADLINE: Duration = Duration::from_secs(120);

/// The resolver of the test: each host name to its loopback addresses.
#[derive(Default)]
struct Fixed(HashMap<String, Vec<IpAddr>>);

impl Resolve for Fixed {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        self.0.get(host).cloned().ok_or(Dns::NoName)
    }
}

impl Fixed {
    fn name(&mut self, name: &str) {
        self.0
            .insert(name.to_owned(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    }
}

/// The canary of a run whose rounds are not read: it has no relay.
fn no_canary() -> Canary<Fixed> {
    Canary::new(&[], &[], Box::new(|| Ok(Fixed::default())))
}

/// The dialer of a census on `db` at the clock `census`, with `hosts` as its resolver, paced at the census gap of the
/// default key (200 ms, docs/spec/census.md#pace, rule 6).
async fn dialer(db: &TempDb, census: &Manual, hosts: Fixed) -> Net<Fixed> {
    let clock: Arc<dyn Clock> = Arc::new(Virtual::new(census));
    Net::new(
        Guard::default(),
        hosts,
        Table::new(Arc::clone(&clock), &NetMetrics::default()),
        clock,
        Coordination::connect(&db.postgres_url()).await.unwrap(),
        Duration::from_millis(200),
    )
}

/// One pass of `tester` at `ms`, as the user `census`.
async fn pass_at(
    tester: &Tester<'_, Net<Fixed>>,
    (store, lock): (&bigbrotr_store::Store, &CensusLock),
    clock: &Manual,
    ms: i64,
) {
    clock.set(ms);
    tester.pass(store, lock, clock).await.unwrap();
}

fn config(relays: usize, hostile: Vec<Hostile>) -> Config {
    Config {
        corpus: Vec::new(),
        relays,
        rate: Rate::off(),
        hostile,
        classes: Vec::new(),
        served_log: None,
    }
}

fn upgrade(status: u16, retry_after_s: Option<u32>) -> Hostile {
    Hostile::Refuse(Refusal::Upgrade {
        status,
        retry_after_s,
        headers: Vec::new(),
    })
}

fn at(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap())
}

/// Registers `url` as a relay of its host in `state`; returns its id.
async fn relay(db: &TempDb, url: &str, state: &str) -> RelayId {
    let host = canonical(url).unwrap().host().to_owned();
    let pg = db.postgres();
    pg.execute(
        "INSERT INTO host (name, network) VALUES ($1, 'clearnet') ON CONFLICT (name) DO NOTHING",
        &[&host],
    )
    .await
    .unwrap();
    let id: i32 = pg
        .query_one(
            "INSERT INTO relay (url, norm_version, host, network, state, health, state_at, discovered_at, \
               discovered_source) \
             VALUES ($1, 1, (SELECT id FROM host WHERE name = $2), 'clearnet', $3, 'up', now(), now(), 'seed') \
             RETURNING id",
            &[&url, &host, &state],
        )
        .await
        .unwrap()
        .get(0);
    RelayId(u32::try_from(id).unwrap())
}

/// The two `active` relays `/a` and `/b` of the root of `ws://<name>:<port>`.
async fn pair(db: &TempDb, name: &str, port: u16) -> [RelayId; 2] {
    [
        relay(db, &format!("ws://{name}:{port}/a"), "active").await,
        relay(db, &format!("ws://{name}:{port}/b"), "active").await,
    ]
}

/// The next test of each relay's own address is a month away: the made-up paths that a pass asks are of the endpoints.
async fn addresses_are_tested(db: &TempDb) {
    db.postgres()
        .execute(
            "UPDATE relay SET alias_at = $1, recheck_at = $2 WHERE state = 'active'",
            &[&at(T0), &at(T0 + 30 * DAY)],
        )
        .await
        .unwrap();
}

/// The columns of an `endpoint` row after its key: `catch_all`, `catch_all_at` in Unix ms, `random_access`,
/// `random_event`, the bytes of `random_doc_norm`.
type Row = (
    Option<bool>,
    Option<i64>,
    Option<String>,
    Option<bool>,
    Option<i32>,
);

/// The `endpoint` row of the host `name`, scheme `ws`, `port` and `parent`, as SQL reads it.
async fn endpoint(db: &TempDb, name: &str, port: u16, parent: &str) -> Option<Row> {
    db.postgres()
        .query_opt(
            "SELECT e.catch_all, (extract(epoch FROM e.catch_all_at) * 1000)::bigint, e.random_access, \
               e.random_event, octet_length(e.random_doc_norm) \
             FROM endpoint e JOIN host h ON h.id = e.host \
             WHERE h.name = $1 AND e.scheme = 'ws' AND e.port = $2 AND e.parent = $3",
            &[&name, &i32::from(port), &parent],
        )
        .await
        .unwrap()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
}

/// Writes the `endpoint` row of the root of `ws://<name>:<port>`: `catch_all` and its time.
async fn put_endpoint(
    db: &TempDb,
    name: &str,
    port: u16,
    catch_all: Option<bool>,
    at_ms: Option<i64>,
) {
    let (access, event) = match catch_all {
        Some(true) => (Some(""), Some(false)),
        _ => (None, None),
    };
    db.postgres()
        .execute(
            "INSERT INTO endpoint (host, scheme, port, parent, catch_all, catch_all_at, random_access, random_event) \
             VALUES ((SELECT id FROM host WHERE name = $1), 'ws', $2, '', $3, $4, $5, $6)",
            &[&name, &i32::from(port), &catch_all, &at_ms.map(at), &access, &event],
        )
        .await
        .unwrap();
}

/// The new connections to the relays of the host `name` on their last day with one, by their `relay_status` rows, and
/// that day, in days since 1970.
async fn host_conns(db: &TempDb, name: &str) -> (i64, Option<i32>) {
    let row = db
        .postgres()
        .query_one(
            "SELECT coalesce(sum(s.conns_day), 0)::bigint, max(s.day) - DATE '1970-01-01' FROM relay_status s \
               JOIN relay r ON r.id = s.relay JOIN host h ON h.id = r.host WHERE h.name = $1",
            &[&name],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1))
}

/// `refused_until` of the `relay_status` row of `relay` in Unix ms, as SQL reads it.
async fn refused_until(db: &TempDb, relay: RelayId) -> Option<i64> {
    db.postgres()
        .query_opt(
            "SELECT (extract(epoch FROM refused_until) * 1000)::bigint FROM relay_status WHERE relay = $1",
            &[&i32::try_from(relay.0).unwrap()],
        )
        .await
        .unwrap()
        .and_then(|r| r.get(0))
}

/// A host of `step1_reading`: the replay relay that serves it, if one does, its name and its port.
type Named<'a> = (Option<(&'a Handle, usize)>, &'a str, u16);

/// The path of each HTTP request that relay `i` of `net` received, the upgrades too.
fn paths(net: &Handle, i: usize) -> Vec<String> {
    net.counters(i).http.into_iter().map(|r| r.path).collect()
}

/// The random paths that relay `i` of `net` was asked for, each once: a test asks its random path again for the
/// document and for step 3.
fn probes(net: &Handle, i: usize) -> Vec<String> {
    let mut probes = paths(net, i);
    probes.retain(|p| p.contains("/bb-"));
    probes.sort();
    probes.dedup();
    probes
}

/// Whether `path` is `<parent>/bb-` and 16 lower-case hex digits.
fn random_below(path: &str, parent: &str) -> bool {
    path.strip_prefix(parent)
        .and_then(|p| p.strip_prefix("/bb-"))
        .is_some_and(|hex| {
            hex.len() == 16 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
}

// Property: each endpoint is asked for one made-up path `/bb-<16 hex>`: a replay `CatchAll` relay that
// answers `EOSE` with an event gives `catch_all = true` with access `""` and an event; an `AUTH` challenge and `EOSE`
// gives access `auth`, with the `doc_norm` of the document it gives there, and a challenge with `CLOSED
// auth-required:` the access `auth-required`; HTTP 404 (a listener that
// routes by path) and HTTP 403 give `false`; HTTP 429, HTTP 502, `CLOSED rate-limited:`, a silent upgrade and a failed
// connection (no address) give no row. Each refused answer (403, 429, rate-limited) pauses its host in PostgreSQL, the
// 429 for at least its 120 s. A test with no result is made again 1 day later, not a minute before; a result is not.
// Source of truth: "The made-up path" of docs/spec/census.md#alias-test, the 1 day of docs/spec/census.md#alias-retest,
// the columns of `endpoint` in docs/spec/data.md#postgresql, docs/spec/collect.md#backoff; the rows read with SQL and
// the requests that the replay relays counted.
#[tokio::test]
async fn step1_reading() {
    let db = TempDb::new().await;
    let answers = Server::spawn(Config {
        corpus: fixtures::synthetic(3),
        ..config(
            0,
            vec![
                Hostile::CatchAll {
                    nip11_root_only: false,
                    volatile_limit: false,
                },
                Hostile::WriteAuth { challenge: true },
                Hostile::AuthRead,
            ],
        )
    })
    .await
    .unwrap();
    let refusals = Server::spawn(config(
        0,
        vec![
            upgrade(403, None),
            upgrade(429, Some(120)),
            upgrade(502, None),
            Hostile::NoEose,
            Hostile::Refuse(Refusal::RateLimited { per_minute: 0 }),
        ],
    ))
    .await
    .unwrap();
    let routed = vec![(At::Exact("/a".into()), 0), (At::Exact("/b".into()), 1)];
    let by_path = Server::spawn_with_paths(config(2, Vec::new()), vec![routed])
        .await
        .unwrap();
    let mut hosts = Fixed::default();
    // Each host: its replay relay (`None` for the shared listener), its name, its port; `gone.test` has no address.
    let mut named: Vec<Named> = Vec::new();
    for (i, name) in ["catch.test", "auth.test", "members.test"]
        .into_iter()
        .enumerate()
    {
        named.push((Some((&answers, i)), name, answers.addr(i).port()));
    }
    for (i, name) in [
        "forbidden.test",
        "busy.test",
        "broken.test",
        "silent.test",
        "limited.test",
    ]
    .into_iter()
    .enumerate()
    {
        named.push((Some((&refusals, i)), name, refusals.addr(i).port()));
    }
    named.push((None, "path.test", by_path.addr(0).port()));
    let mut ids = HashMap::new();
    for (_, name, port) in &named {
        hosts.name(name);
        ids.insert(*name, pair(&db, name, *port).await);
    }
    ids.insert("gone.test", pair(&db, "gone.test", 7).await);
    addresses_are_tested(&db).await;
    let clock = Manual::new(T0);
    let net = dialer(&db, &clock, hosts).await;
    let tester = Tester::new(&net);
    let store = db.store_as("census").await;
    let lock = store.census_lock().await.unwrap();
    let requests = || -> Vec<(String, Vec<String>)> {
        named
            .iter()
            .filter_map(|(relay, name, _)| relay.map(|(n, i)| ((*name).to_owned(), probes(n, i))))
            .collect()
    };

    pass_at(&tester, (&store, &lock), &clock, T0).await;
    let first = requests();
    for (name, p) in &first {
        assert!(p.len() == 1 && random_below(&p[0], ""), "{name}: {p:?}");
    }
    // The relays of the shared listener: the random path reached neither.
    assert_eq!(
        (paths(&by_path, 0), paths(&by_path, 1)),
        (Vec::new(), Vec::new())
    );
    let row = |catch_all, access: Option<&str>, event| {
        // The one replay relay here that gives a document on every path.
        let doc_norm = (access == Some("auth")).then_some(32);
        Some((
            Some(catch_all),
            Some(T0),
            access.map(str::to_owned),
            event,
            doc_norm,
        ))
    };
    let port = |name: &str| named.iter().find(|n| n.1 == name).map_or(7, |n| n.2);
    for (name, want) in [
        ("catch.test", row(true, Some(""), Some(true))),
        ("auth.test", row(true, Some("auth"), Some(false))),
        (
            "members.test",
            row(true, Some("auth-required"), Some(false)),
        ),
        ("path.test", row(false, None, None)),
        ("forbidden.test", row(false, None, None)),
        ("busy.test", None),
        ("broken.test", None),
        ("silent.test", None),
        ("limited.test", None),
        ("gone.test", None),
    ] {
        assert_eq!(endpoint(&db, name, port(name), "").await, want, "{name}");
    }
    // The pause of each refused answer, in the rows of its host; none for the others.
    for name in ["forbidden.test", "busy.test", "limited.test"] {
        let [a, b] = ids[name];
        let until = refused_until(&db, a).await;
        assert!(until.is_some_and(|u| u > T0), "{name}: {until:?}");
        assert_eq!(refused_until(&db, b).await, until, "{name}");
    }
    let busy = refused_until(&db, ids["busy.test"][0]).await.unwrap();
    assert!(busy >= T0 + 120_000, "{busy}");
    for name in ["catch.test", "broken.test", "silent.test", "gone.test"] {
        assert_eq!(refused_until(&db, ids[name][0]).await, None, "{name}");
    }
    // The failed connection is counted.
    let day = i32::try_from(T0 / DAY).unwrap();
    assert_eq!(host_conns(&db, "gone.test").await, (1, Some(day)));

    // A minute before the day ends: nothing is tested again.
    pass_at(&tester, (&store, &lock), &clock, T0 + DAY - MIN).await;
    assert_eq!(requests(), first);
    assert_eq!(host_conns(&db, "gone.test").await, (1, Some(day)));

    // At the day: each endpoint with no result, once more; still no row.
    pass_at(&tester, (&store, &lock), &clock, T0 + DAY).await;
    let again = ["busy.test", "broken.test", "silent.test", "limited.test"];
    for (name, p) in requests() {
        let want = if again.contains(&name.as_str()) { 2 } else { 1 };
        assert_eq!(p.len(), want, "{name}: {p:?}");
        assert!(p.iter().all(|p| random_below(p, "")), "{name}: {p:?}");
    }
    let busy_paths = probes(&refusals, 1);
    assert_ne!(busy_paths[0], busy_paths[1], "a new random path");
    assert_eq!(host_conns(&db, "gone.test").await, (1, Some(day + 1)));
    for name in again.into_iter().chain(["gone.test"]) {
        assert_eq!(endpoint(&db, name, port(name), "").await, None, "{name}");
    }
}

// Property: an endpoint is tested when one relay on it is `active`: a host with `active` relays at the root, in `/v1`
// and in `/w` gets one test in each, at `/bb-…`, `/v1/bb-…` and `/w/bb-…`, and none on its `wss` endpoint, whose one
// relay is `dormant`; a parent path whose random path the URL rules refuse gets no connection and no row, and the root
// above it its test; a row with `catch_all` NULL is tested; a row 31 days old is tested again and one 29 days old is
// not, until it is 31 days old two days later; and an endpoint whose relays became `dormant` before that pass gets no
// test. Source of truth: the endpoint test of docs/spec/census.md#alias-retest, the reference and the parent path of
// #alias-test, the endpoint of #scheme-pair, R1 of #url-rules; the rows read with SQL and the requests that the replay
// relays counted.
#[tokio::test]
async fn round_scope() {
    let db = TempDb::new().await;
    // With events of its own a relay shows at once that a made-up path reaches it: a test costs two connections.
    let net = Server::spawn(Config {
        corpus: fixtures::synthetic(100),
        ..config(6, Vec::new())
    })
    .await
    .unwrap();
    let names = [
        "one.test",
        "two.test",
        "old.test",
        "fresh.test",
        "shrink.test",
        "null.test",
    ];
    let mut hosts = Fixed::default();
    for name in names {
        hosts.name(name);
    }
    let port = |i: usize| net.addr(i).port();
    relay(&db, &format!("ws://one.test:{}/a", port(0)), "active").await;
    relay(&db, &format!("ws://one.test:{}/b", port(0)), "dormant").await;
    for path in ["/a", "/b", "/v1/x", "/v1/y", "/w/z"] {
        relay(&db, &format!("ws://two.test:{}{path}", port(1)), "active").await;
    }
    relay(&db, "wss://two.test/c", "dormant").await;
    // A parent path that leaves a relay URL inside the 2,048 characters of R1, but not its random path.
    let long = format!("/{}", "p".repeat(2_019));
    hosts.name("long.test");
    for last in ["x", "y"] {
        relay(
            &db,
            &format!("ws://long.test:{}{long}/{last}", port(0)),
            "active",
        )
        .await;
    }
    for (i, name) in names.into_iter().enumerate().skip(2) {
        pair(&db, name, port(i)).await;
    }
    addresses_are_tested(&db).await;
    put_endpoint(&db, "old.test", port(2), Some(false), Some(T0 - 31 * DAY)).await;
    put_endpoint(&db, "fresh.test", port(3), Some(true), Some(T0 - 29 * DAY)).await;
    put_endpoint(&db, "shrink.test", port(4), Some(true), Some(T0 - 29 * DAY)).await;
    put_endpoint(&db, "null.test", port(5), None, None).await;
    let clock = Manual::new(T0);
    let dialer = dialer(&db, &clock, hosts).await;
    let tester = Tester::new(&dialer);
    let store = db.store_as("census").await;
    let lock = store.census_lock().await.unwrap();
    let counts = || (0..6).map(|i| probes(&net, i).len()).collect::<Vec<_>>();

    pass_at(&tester, (&store, &lock), &clock, T0).await;
    assert_eq!(counts(), [2, 1, 1, 0, 0, 1]);
    // The next made-up path of a host waits until its relay has the whole budget again.
    let [second, third] = [15, 30].map(|minutes| T0 + minutes * MIN);
    pass_at(&tester, (&store, &lock), &clock, second).await;
    assert_eq!(counts(), [2, 2, 1, 0, 0, 1]);
    pass_at(&tester, (&store, &lock), &clock, third).await;
    assert_eq!(counts(), [2, 3, 1, 0, 0, 1]);
    let two = probes(&net, 1);
    assert!(two.iter().any(|p| random_below(p, "")), "{two:?}");
    assert!(two.iter().any(|p| random_below(p, "/v1")), "{two:?}");
    assert!(two.iter().any(|p| random_below(p, "/w")), "{two:?}");
    let tested_at = |at: i64| Some((Some(true), Some(at), Some(String::new()), Some(true), None));
    let tested = tested_at(T0);
    assert_eq!(endpoint(&db, "two.test", port(1), "").await, tested);
    assert_eq!(
        endpoint(&db, "two.test", port(1), "/v1").await,
        tested_at(second)
    );
    assert_eq!(
        endpoint(&db, "two.test", port(1), "/w").await,
        tested_at(third)
    );
    assert_eq!(endpoint(&db, "one.test", port(0), "").await, tested);
    assert_eq!(endpoint(&db, "long.test", port(0), "").await, tested);
    assert_eq!(endpoint(&db, "long.test", port(0), &long).await, None);
    assert_eq!(endpoint(&db, "old.test", port(2), "").await, tested);
    assert_eq!(endpoint(&db, "null.test", port(5), "").await, tested);
    let untouched = Some((
        Some(true),
        Some(T0 - 29 * DAY),
        Some(String::new()),
        Some(false),
        None,
    ));
    assert_eq!(endpoint(&db, "fresh.test", port(3), "").await, untouched);
    let wss: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM endpoint WHERE scheme = 'wss'", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(wss, 0);

    // Two days later both 29-day rows are 31 days old; `shrink.test` has no `active` relay left.
    db.postgres()
        .execute(
            "UPDATE relay SET state = 'dormant' WHERE url LIKE 'ws://shrink.test:%'",
            &[],
        )
        .await
        .unwrap();
    pass_at(&tester, (&store, &lock), &clock, T0 + 2 * DAY).await;
    assert_eq!(counts(), [2, 3, 1, 1, 0, 1]);
    let again = tested_at(T0 + 2 * DAY);
    assert_eq!(endpoint(&db, "fresh.test", port(3), "").await, again);
    assert_eq!(endpoint(&db, "shrink.test", port(4), "").await, untouched);
}

// Property: each connection of a test counts in the rows of the relays of its host, and a host whose pause runs (written
// as collect writes it) or whose 60 connections are taken gets no connection and no row; each is tested once its pause
// has ended, or an hour later. Source of truth: docs/spec/collect.md#limits (the budget of a host, shared by both roles)
// and #backoff ("collect and census both obey"); the counts read with SQL and the requests that the replay relays
// counted.
#[tokio::test]
async fn in_budget() {
    let db = TempDb::new().await;
    let net = Server::spawn(config(3, Vec::new())).await.unwrap();
    let names = ["count.test", "paused.test", "full.test"];
    let mut hosts = Fixed::default();
    let mut ids = Vec::new();
    for (i, name) in names.into_iter().enumerate() {
        hosts.name(name);
        ids.push(pair(&db, name, net.addr(i).port()).await);
    }
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    coordination
        .pause_host(ids[1][0], at(T0), at(T0 + 10 * MIN), 600)
        .await
        .unwrap();
    for _ in 0..60 {
        coordination
            .count_connection(ids[2][1], at(T0))
            .await
            .unwrap();
    }
    let clock = Manual::new(T0);
    let dialer = dialer(&db, &clock, hosts).await;
    let tester = Tester::new(&dialer);
    let store = db.store_as("census").await;
    let lock = store.census_lock().await.unwrap();
    let counts = || (0..3).map(|i| probes(&net, i).len()).collect::<Vec<_>>();
    let connections = |i: usize| i64::try_from(paths(&net, i).len()).unwrap();
    let row = |i: usize| endpoint(&db, names[i], net.addr(i).port(), "");

    pass_at(&tester, (&store, &lock), &clock, T0).await;
    assert_eq!(counts(), [1, 0, 0]);
    assert_eq!(host_conns(&db, "count.test").await.0, connections(0));
    assert_eq!(host_conns(&db, "paused.test").await.0, 0);
    assert_eq!(host_conns(&db, "full.test").await.0, 60);
    assert!(row(0).await.is_some());
    assert_eq!((row(1).await, row(2).await), (None, None));

    // The pause has ended.
    pass_at(&tester, (&store, &lock), &clock, T0 + 10 * MIN).await;
    assert_eq!(counts(), [1, 1, 0]);
    assert_eq!(host_conns(&db, "paused.test").await.0, connections(1));
    assert_eq!(row(2).await, None);

    pass_at(&tester, (&store, &lock), &clock, T0 + 60 * MIN).await;
    assert_eq!(counts(), [1, 1, 1]);
    assert_eq!(host_conns(&db, "full.test").await.0, 60 + connections(2));
    assert_eq!(host_conns(&db, "count.test").await.0, connections(0));
}

// Property: a pass whose write of a result PostgreSQL refuses ends with an error and no row of the endpoint: the next
// pass, an hour later, tests the endpoint again and writes its row. Source of truth: docs/spec/census.md#alias-test
// (no row, so the endpoint is due); the trigger of `TempDb::refuse_insert_postgres`, the row read with SQL and the
// requests that the replay relay counted.
#[tokio::test]
async fn a_refused_write_is_tested_again() {
    let db = TempDb::new().await;
    let net = Server::spawn(config(1, Vec::new())).await.unwrap();
    let port = net.addr(0).port();
    let mut hosts = Fixed::default();
    hosts.name("write.test");
    pair(&db, "write.test", port).await;
    let clock = Manual::new(T0);
    let dialer = dialer(&db, &clock, hosts).await;
    let tester = Tester::new(&dialer);
    let store = db.store_as("census").await;
    let lock = store.census_lock().await.unwrap();

    db.refuse_insert_postgres("endpoint").await;
    assert!(tester.pass(&store, &lock, &clock).await.is_err());
    assert_eq!(probes(&net, 0).len(), 1);
    assert_eq!(endpoint(&db, "write.test", port, "").await, None);

    db.allow_insert_postgres("endpoint").await;
    pass_at(&tester, (&store, &lock), &clock, T0 + 60 * MIN).await;
    assert_eq!(probes(&net, 0).len(), 2);
    assert_eq!(
        endpoint(&db, "write.test", port, "").await,
        Some((
            Some(true),
            Some(T0 + 60 * MIN),
            Some(String::new()),
            Some(false),
            None
        ))
    );
}

// Property: a census run with `relays = "discovered"` tests an endpoint with an `active` relay from its start, and a
// run with a list of relays tests none: a random path is no listed relay. Source of truth: docs/spec/census.md#scope
// (with a list the census measures only the listed relays), docs/spec/collect.md#one-walk (the census runs step 1);
// the rows read with SQL and the requests that the replay relay counted.
#[tokio::test]
async fn in_the_run() {
    for listed in [false, true] {
        let db = TempDb::new().await;
        let net = Server::spawn(config(1, Vec::new())).await.unwrap();
        let port = net.addr(0).port();
        let mut hosts = Fixed::default();
        hosts.name("run.test");
        pair(&db, "run.test", port).await;
        let list: Vec<RelayUrl> = ["a", "b"]
            .iter()
            .map(|p| canonical(&format!("ws://run.test:{port}/{p}")).unwrap())
            .collect();
        let clock = Manual::new(T0);
        let dialer = dialer(&db, &clock, hosts).await;
        let store = db.store_as("census").await;
        let held = cycle::start(&store, &clock, STILL).await.unwrap();
        let (stop, stopped) = oneshot::channel::<()>();
        let run = {
            let clock = clock.clone();
            tokio::spawn(async move {
                let metrics = CensusMetrics::default();
                let listed = listed.then_some(&list[..]);
                // No governor tick: the run reads no announcement of a migration.
                let (_ticks, ticked) = mpsc::channel::<SystemTime>(1);
                let stop = async {
                    let _ = stopped.await;
                };
                cycle::run(
                    &store,
                    held,
                    &dialer,
                    listed,
                    Places::default(),
                    discover::Options::default(),
                    no_canary(),
                    &clock,
                    &metrics,
                    ticked,
                    stop,
                )
                .await
            })
        };
        let first = Instant::now();
        if listed {
            // The checks of the first round have ended once its deadline is set; a run with a list starts no pass of
            // step 1 at all.
            while clock.deadline().borrow().is_none() {
                assert!(first.elapsed() < DEADLINE, "the first round did not end");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        } else {
            while endpoint(&db, "run.test", port, "").await.is_none() {
                assert!(first.elapsed() < DEADLINE, "no endpoint row");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        stop.send(()).unwrap();
        run.await.unwrap().unwrap();
        assert_eq!(probes(&net, 0).len(), usize::from(!listed), "{listed}");
        assert_eq!(endpoint(&db, "run.test", port, "").await.is_some(), !listed);
    }
}

/// A host that answers each WebSocket upgrade and then nothing, so a census connection stays open until its read
/// timeout (10 s) ends it: one that never answers the upgrade would hold the turn of the host for its whole open, and no
/// second connection would start beside it. It counts the connections open at once, and keeps the request path of each
/// closed one.
#[derive(Default)]
struct Silent {
    open: AtomicUsize,
    most: AtomicUsize,
    closed: Mutex<Vec<String>>,
}

impl Silent {
    /// Listens on a port of 127.0.0.1, one thread per connection.
    fn spawn() -> (SocketAddr, Arc<Silent>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let silent = Arc::new(Silent::default());
        let of = Arc::clone(&silent);
        std::thread::spawn(move || {
            for tcp in listener.incoming() {
                let Ok(tcp) = tcp else { return };
                let of = Arc::clone(&of);
                std::thread::spawn(move || of.hold(tcp));
            }
        });
        (addr, silent)
    }

    /// One connection, from its accept to the end that the census gives it.
    fn hold(&self, tcp: TcpStream) {
        let now = self.open.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(now, Ordering::SeqCst);
        // Read past the handshake on the socket itself: a WebSocket reader would answer the close frame.
        let mut raw = tcp.try_clone().unwrap();
        let mut path = String::new();
        let up = accept_hdr(tcp, |req: &Request, answer: Response| {
            path = req.uri().path().to_owned();
            Ok(answer)
        });
        let mut buf = [0u8; 4096];
        while let Ok(1..) = raw.read(&mut buf) {}
        drop(up);
        self.open.fetch_sub(1, Ordering::SeqCst);
        self.closed.lock().unwrap().push(path);
    }

    fn closed(&self) -> Vec<String> {
        self.closed.lock().unwrap().clone()
    }
}

// Property: a census run with `relays = "discovered"` keeps at most 2 connections to one host at a time, when a round
// checks a new relay of the host, two candidates of the host are due, and step 1 is due on its endpoint, each connection
// held open by a host that never answers its `REQ`; and it does hold 2 at once, the check of the round beside one of the
// others, so a third would show: the candidates and step 1 have one connection for all of them. Source
// of truth: docs/spec/census.md#pace, rule 2 ("at most 2 connections to one host at the same time"); the connections
// counted by the listener of the test.
#[tokio::test]
async fn two_connections_per_host_at_most() {
    let db = TempDb::new().await;
    let (addr, silent) = Silent::spawn();
    let port = addr.port();
    let mut hosts = Fixed::default();
    hosts.name("held.test");
    // `/a` and `/b` make step 1 due; `/d` is new, so due in the first round; `/c` and `/e` are due candidates.
    pair(&db, "held.test", port).await;
    let new = relay(&db, &format!("ws://held.test:{port}/d"), "active").await;
    let sql = "UPDATE relay SET health = 'unknown' WHERE id = $1";
    let id = new.0.cast_signed();
    db.postgres().execute(sql, &[&id]).await.unwrap();
    let clock = Manual::new(T0);
    let dialer = dialer(&db, &clock, hosts).await;
    let store = db.store_as("census").await;
    let held = cycle::start(&store, &clock, STILL).await.unwrap();
    let candidates = ["/c", "/e"].map(|p| canonical(&format!("ws://held.test:{port}{p}")).unwrap());
    assert_eq!(held.seed(&candidates, "test", T0).await.unwrap(), 2);
    let (stop, stopped) = oneshot::channel::<()>();
    let run = {
        let clock = clock.clone();
        tokio::spawn(async move {
            let metrics = CensusMetrics::default();
            // No governor tick: the run reads no announcement of a migration.
            let (_ticks, ticked) = mpsc::channel::<SystemTime>(1);
            let stop = async {
                let _ = stopped.await;
            };
            cycle::run(
                &store,
                held,
                &dialer,
                None,
                Places::default(),
                discover::Options::default(),
                no_canary(),
                &clock,
                &metrics,
                ticked,
                stop,
            )
            .await
        })
    };
    let first = Instant::now();
    loop {
        let closed = silent.closed();
        if closed.iter().any(|p| random_below(p, ""))
            && ["/c", "/d", "/e"]
                .iter()
                .all(|p| closed.iter().any(|c| c == p))
        {
            break;
        }
        assert!(first.elapsed() < DEADLINE, "{closed:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    stop.send(()).unwrap();
    run.await.unwrap().unwrap();
    assert_eq!(silent.most.load(Ordering::SeqCst), 2);
}

/// The sessions of this database that hold an advisory lock in shared mode on a named connection, by name, sorted:
/// the schema lock of each role (docs/spec/deploy.md#upgrade).
async fn holders(db: &TempDb) -> Vec<String> {
    db.postgres()
        .query(
            "SELECT a.application_name FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
             WHERE l.locktype = 'advisory' AND l.mode = 'ShareLock' AND l.granted AND a.application_name <> '' \
             AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
             ORDER BY a.application_name",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

/// Waits until the schema lock holders of `db` are `names`.
async fn holders_are(db: &TempDb, names: &[&str]) {
    let first = Instant::now();
    while holders(db).await != names {
        assert!(first.elapsed() < DEADLINE, "{:?}", holders(db).await);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// Property: the wait of a key whose step 1 had no result lasts over a pause for a migration, as it lasts in the
// process: the first pass after the pause does not test that key again, and tests a key that became due during the
// pause. Source of truth: docs/spec/census.md#alias-test ("No result: tried again after 1 day", in the memory of the
// run) and docs/spec/deploy.md#upgrade (a pause keeps the process: the run goes on at the end of the announcement);
// the upgrades that the replay relay received. The order of the keys of one host (`""` before `/x` before `/y`) is
// the sync point: a random path below `/y` comes after the test of `""` ended, one below `/x` after the next pass
// passed `""`. Each waits until the relay has its whole budget back, which its check used too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_result_waits_over_a_pause() {
    let db = TempDb::new().await;
    let net = Server::spawn(config(0, vec![upgrade(502, None)]))
        .await
        .unwrap();
    let port = net.addr(0).port();
    let mut hosts = Fixed::default();
    hosts.name("pause.test");
    pair(&db, "pause.test", port).await;
    for p in ["/y/a", "/y/b"] {
        relay(&db, &format!("ws://pause.test:{port}{p}"), "active").await;
    }
    let clock = Manual::new(T0);
    let dialer = dialer(&db, &clock, hosts).await;
    let store = db.store_as("census").await;
    let held = cycle::start(&store, &clock, STILL).await.unwrap();
    let (ticks, ticked) = mpsc::channel::<SystemTime>(1);
    let (stop, stopped) = oneshot::channel::<()>();
    let run = {
        let clock = clock.clone();
        tokio::spawn(async move {
            let metrics = CensusMetrics::default();
            let stop = async {
                let _ = stopped.await;
            };
            cycle::run(
                &store,
                held,
                &dialer,
                None,
                Places::default(),
                discover::Options::default(),
                no_canary(),
                &clock,
                &metrics,
                ticked,
                stop,
            )
            .await
        })
    };
    let below = |parent: &str| {
        paths(&net, 0)
            .iter()
            .filter(|p| random_below(p, parent))
            .count()
    };
    let first = Instant::now();
    for (parent, then) in [("", T0 + 30 * MIN), ("/y", T0 + 60 * MIN)] {
        while below(parent) == 0 {
            assert!(first.elapsed() < DEADLINE, "no test of {parent:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        clock.set(then);
    }

    // A `migrate` with one file more, which gives up: another role holds the schema lock to its end.
    let other = SchemaLock::read(db.store(), "maintain").await.unwrap();
    let next = Migration {
        version: CLICKHOUSE.last().map_or(0, |m| m.version) + 1,
        name: "catch_all_pause_probe",
        sql: "-- online\nCREATE TABLE IF NOT EXISTS catch_all_pause_probe (x UInt64 CODEC(LZ4)) ENGINE = MergeTree \
              ORDER BY x",
    };
    let files: Vec<Migration> = CLICKHOUSE.iter().copied().chain([next]).collect();
    let migrate_clock = Manual::new(0);
    let o = Options {
        files: Files {
            clickhouse: &files,
            ..Files::BINARY
        },
        clock: &migrate_clock,
        ..Options::new()
    };
    let mut gives_up = std::pin::pin!(migrations::run(db.store(), &o));
    tokio::select! {
        r = &mut gives_up => panic!("migrate ended with the lock held: {r:?}"),
        () = async {
            let mut asked = migrate_clock.deadline();
            let announced = tokio::time::timeout(DEADLINE, asked.wait_for(Option::is_some)).await;
            assert!(announced.is_ok(), "migrate wrote no announcement");
            ticks.send(SystemTime::now()).await.unwrap();
            holders_are(&db, &["bigbrotr maintain"]).await;
        } => {}
    }
    // Paused: a key that becomes due now is tested only after the pause.
    for p in ["/x/a", "/x/b"] {
        relay(&db, &format!("ws://pause.test:{port}{p}"), "active").await;
    }
    migrate_clock.set(300_000);
    let e = tokio::time::timeout(DEADLINE, gives_up)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(e.exit_code(), 1, "{e}");
    clock.set(T0 + 90 * MIN);
    while below("/x") == 0 {
        assert!(first.elapsed() < DEADLINE, "no test of /x after the pause");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    holders_are(&db, &["bigbrotr census", "bigbrotr maintain"]).await;
    stop.send(()).unwrap();
    run.await.unwrap().unwrap();
    other.release().await.unwrap();
    assert_eq!(below(""), 1);
}
