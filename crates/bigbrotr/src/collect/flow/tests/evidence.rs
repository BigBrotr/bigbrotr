//! collect's evidence for the census (docs/spec/collect.md#backoff): the `checks` rows of the connections of the
//! actors, read by SQL after the clean stop wrote the last epoch, against what the replay relays and the listeners of
//! the test saw.

use bigbrotr_core::Class;
use bigbrotr_net::addr::{CdnRanges, Clock};
use bigbrotr_replay::{Header, Over};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;

/// The span of the bucket of a `live` row (docs/spec/collect.md#backoff).
const BUCKET_MS: i64 = 300_000;

/// The `live` rows of `relay`: `(at, last_at, events)` in the order of `at`. Each is collect's (`method` 128, `round`
/// 0), `ok`, on the host `host`.
async fn live_rows(db: &TempDb, relay: RelayId, host: u32) -> Vec<(i64, i64, u32)> {
    let rows: Vec<(i64, i64, u32, u32, u8, u32, String)> = db
        .clickhouse()
        .query(
            "SELECT toUnixTimestamp64Milli(at), toUnixTimestamp64Milli(assumeNotNull(last_at)), \
               assumeNotNull(events), host, method, round, toString(status) \
             FROM checks WHERE type = 'live' AND relay = ? ORDER BY at",
        )
        .bind(relay.0)
        .fetch_all()
        .await
        .unwrap();
    rows.into_iter()
        .map(|(at, last_at, events, h, method, round, status)| {
            assert_eq!(
                (h, method, round, status.as_str()),
                (host, 128, 0, "ok"),
                "relay {relay:?}"
            );
            (at, last_at, events)
        })
        .collect()
}

/// The bucket of each row: `at` and `last_at` lie in it, `at` first, and no two rows share one.
fn one_per_bucket(rows: &[(i64, i64, u32)]) -> Vec<i64> {
    let buckets: Vec<i64> = rows
        .iter()
        .map(|&(at, last_at, _)| {
            let bucket = at - at.rem_euclid(BUCKET_MS);
            assert!(at <= last_at && last_at < bucket + BUCKET_MS, "{rows:?}");
            bucket
        })
        .collect();
    let unique: BTreeSet<i64> = buckets.iter().copied().collect();
    assert_eq!(
        unique.len(),
        buckets.len(),
        "two rows of one bucket: {rows:?}"
    );
    buckets
}

/// Waits until each of `relays` opens its live session: its actor read the `EOSE` of the live `REQ`. A replay relay
/// counts an `EOSE` when it queues it, so a counted one can still be on its way: a clock that the test moves then ends
/// the 30 s of the answer (a `read` row `fail` `timeout`) or puts it in a later bucket, and a stop leaves it unread.
async fn live_opened(role: &mut Role, relays: &[RelayId]) {
    let mut left: BTreeSet<RelayId> = relays.iter().copied().collect();
    while !left.is_empty() {
        let s = next(&mut role.saw).await;
        if s.method == Method::Live && s.status == Status::Open {
            left.remove(&s.relay);
        }
    }
}

/// The limits of the governor under which one calm tick gives a credit that holds the reservation of a page of a walk
/// (500 events of 2,500 B): 5% of 64 MiB.
fn wide() -> governor::Limits {
    governor::Limits {
        max: 64 << 20,
        ..calm()
    }
}

/// A clock that runs as tokio's, from `base_ms` on, and that the test moves forward: `now` and `unix_ms` jump by the
/// move, and each sleep that the move passes ends at once. While halted it runs only by the moves of the test, so a
/// check holds at a fixed time of the actors.
#[derive(Clone)]
struct Moved(Arc<Moving>);

struct Moving {
    start: tokio::time::Instant,
    base_ms: i64,
    moved: watch::Sender<Duration>,
    halted: std::sync::Mutex<Halted>,
}

/// The tokio time at which the clock halted, if it is halted, and the tokio time of the halts before, which the
/// clock does not count.
#[derive(Default)]
struct Halted {
    since: Option<Duration>,
    before: Duration,
}

impl Moved {
    fn new(base_ms: i64) -> Moved {
        Moved(Arc::new(Moving {
            start: tokio::time::Instant::now(),
            base_ms,
            moved: watch::channel(Duration::ZERO).0,
            halted: std::sync::Mutex::default(),
        }))
    }

    fn forward(&self, by: Duration) {
        self.0.moved.send_modify(|m| *m += by);
    }

    /// Moves the clock to `unix_ms`, which is ahead of it.
    fn forward_to(&self, unix_ms: i64) {
        let by = u64::try_from(unix_ms - self.unix_ms()).unwrap();
        self.forward(Duration::from_millis(by));
    }

    fn halt(&self) {
        let mut h = self.0.halted.lock().unwrap();
        h.since.get_or_insert(self.0.start.elapsed());
    }

    /// The clock runs again from the time at which it halted.
    fn resume(&self) {
        let mut h = self.0.halted.lock().unwrap();
        if let Some(since) = h.since.take() {
            h.before += self.0.start.elapsed() - since;
        }
    }

    /// The table of the actors on this clock, and the clock.
    fn wiring(&self) -> Option<(Table, Arc<dyn Clock>)> {
        let clock: Arc<dyn Clock> = Arc::new(self.clone());
        Some((
            Table::new(Arc::clone(&clock), &NetMetrics::default()),
            clock,
        ))
    }
}

impl Clock for Moved {
    fn now(&self) -> Duration {
        let h = self.0.halted.lock().unwrap();
        let ran = h.since.unwrap_or_else(|| self.0.start.elapsed()) - h.before;
        ran + *self.0.moved.borrow()
    }

    fn unix_ms(&self) -> i64 {
        self.0.base_ms + i64::try_from(self.now().as_millis()).unwrap()
    }

    fn sleep(&self, wait: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let (clock, until) = (self.clone(), self.now() + wait);
        Box::pin(async move {
            let mut moved = clock.0.moved.subscribe();
            loop {
                let now = clock.now();
                if now >= until {
                    return;
                }
                tokio::select! {
                    () = tokio::time::sleep(until - now) => {}
                    _ = moved.changed() => {}
                }
            }
        })
    }
}

/// A start 10 s into a bucket three buckets before the wall clock: the record keeps every time of the test below the
/// wall clock, as the watermark of the stage reads it.
fn past_bucket() -> i64 {
    let wall = now_ms();
    wall - wall.rem_euclid(BUCKET_MS) - 3 * BUCKET_MS
}

/// The role with the actors, the table and the `live` rows on `clock`.
async fn role_on(db: &TempDb, clock: &Moved, limits: governor::Limits) -> Role {
    let wiring = Wiring {
        hot: Hot::Every,
        cold_quota: store_chain::COLD_QUOTA_MAX,
        cold_per_relay: config::COLD_PER_RELAY,
        clock: Arc::new(store_chain::Wall),
        stage: Arc::new(store_chain::Wall),
        checks: false,
        table: clock.wiring(),
    };
    Role::start_with(db, Counter::from(0), limits, wiring).await
}

/// Moves `clock` forward by `by_ms`, then waits until the relays `pinged` got one ping more: the live part pings 60 s
/// after its last ping, so a move of 60 s or more asks one.
async fn moved(clock: &Moved, net: &bigbrotr_replay::Handle, pinged: &[usize], by_ms: i64) {
    let before: Vec<u64> = pinged.iter().map(|&i| net.counters(i).pings).collect();
    clock.forward(Duration::from_millis(u64::try_from(by_ms).unwrap()));
    reached("a ping on each live socket after the move", || async {
        pinged
            .iter()
            .zip(&before)
            .all(|(&i, b)| net.counters(i).pings > *b)
    })
    .await;
}

/// Moves `clock` into the next bucket, then 60 s further (`moved`): the pong of the first ping comes before the second
/// ping goes out, so the new bucket holds a pong.
async fn next_bucket(clock: &Moved, net: &bigbrotr_replay::Handle, pinged: &[usize]) {
    moved(clock, net, pinged, BUCKET_MS).await;
    moved(clock, net, pinged, 60_000).await;
}

/// The `checks` rows of `relay`, each as an object of its columns, in the order of `at` (an `open` row before the
/// `read` row of its connection).
async fn rows_of(db: &TempDb, relay: RelayId) -> Vec<Value> {
    let lines: Vec<String> = db
        .clickhouse()
        .query(
            "SELECT formatRowNoNewline('JSONEachRow', type, host, relay, at, round, method, status, reason, \
             reason_text, http_status, ms, dns_ms, tcp_ms, tls_ms, upgrade_ms, family, ip, tcp_v4, tcp_v6, cdn, \
             host_sockets, retry_after, server, cf_mitigated, via, auth_challenge, events) \
             FROM checks WHERE relay = ? ORDER BY at, type",
        )
        .bind(relay.0)
        .fetch_all()
        .await
        .unwrap();
    lines
        .iter()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// The rows of `rows` of type `kind`.
fn of_type<'a>(rows: &'a [Value], kind: &str) -> Vec<&'a Value> {
    rows.iter().filter(|r| r["type"] == kind).collect()
}

/// Every row is collect's (`method` 128, `round` 0), of `relay` on its registry host `host`, with no TCP outcome of a
/// family: collect records only the family that won (docs/spec/collect.md#backoff, #639).
fn collect_rows(rows: &[Value], relay: RelayId, host: u32) {
    for r in rows {
        assert_eq!(
            (&r["method"], &r["round"], &r["relay"], &r["host"]),
            (
                &Value::from(128),
                &Value::from(0),
                &Value::from(relay.0),
                &Value::from(host)
            ),
            "{r}"
        );
        assert_eq!(
            (&r["tcp_v4"], &r["tcp_v6"]),
            (&Value::from(""), &Value::from("")),
            "{r}"
        );
    }
}

/// A relay in the registry: its id, URL and registry host.
async fn registered(db: &TempDb, url: &str) -> (RelayId, RelayUrl, u32) {
    let url = canonical(url).unwrap();
    let (id, host) = db.store().relay_host(&url, "operator").await.unwrap();
    assert_ne!(host, 0);
    (id, url, host)
}

/// A listener on `ip` that answers the `ClientHello` of each connection with an HTTP answer, bytes that are no TLS
/// record (RFC 8446, section 5.1: 0x48 `H` is no content type), and holds the socket until the client ends it.
async fn no_tls(ip: Ipv4Addr) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind((ip, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut hello = [0; 512];
                let _ = socket.read(&mut hello).await;
                let _ = socket
                    .write_all(b"HTTP/1.1 400 Bad Request\r\ncontent-length: 0\r\n\r\n")
                    .await;
                let mut rest = Vec::new();
                let _ = socket.read_to_end(&mut rest).await;
            });
        }
    });
    (port, task)
}

// evidence::collect_rows_are_checks. Property: each connection that a replay relay accepted from collect has one `open`
// row `ok`, each new live connection one `read` row at the `at` of its `open` row, and each dial that the relay never
// saw an `open` row `fail`; every row has `method` 128 (`collect-v1`), `round` 0 and the registry host of its relay.
// Source of truth: the upgrades that each replay relay counted (`Counters::upgrades`), the live subscriptions it held;
// docs/spec/collect.md#backoff ("collect's evidence for the census"). Race: relay 0 stops while its live session runs
// and starts again, so its actor dials while nothing listens and then reconnects: a second live connection, whose
// `read` row is its own. Restricted: a relay row with no host (`Board::add` with host 0) gives no row, and no refused
// row stops the chain. The live part, on a clock of the actors that the test moves: each relay with a host has its
// `live` rows, one per 5-min bucket, each inside its bucket and the time of the run, and the `EVENT` messages of its
// sockets are their `events`: none on the live sockets, whose `REQ` asks only new events, and each event of the corpus
// at least once on the history socket of relay 1, whose walk asks them all. Source of truth: the corpus that the relay
// holds; docs/spec/collect.md#backoff (one `live` row per relay and 5-min bucket in which a socket of collect
// delivered, live or history).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn collect_rows_are_checks() {
    const HISTORY_EVENTS: usize = 40;
    let db = TempDb::new().await;
    let clock = Moved::new(past_bucket() + 10_000);
    let started_ms = clock.unix_ms();
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(HISTORY_EVENTS),
        relays: 3,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let mut relays = Vec::new();
    for i in 0..3 {
        relays.push(
            registered(
                &db,
                &format!("ws://r{i}.replay.test:{}", net.addr(i).port()),
            )
            .await,
        );
    }
    // The tap answers the spot check that ends the walk.
    let wiring = Wiring {
        hot: Hot::Every,
        cold_quota: store_chain::COLD_QUOTA_MAX,
        cold_per_relay: config::COLD_PER_RELAY,
        clock: Arc::new(store_chain::Wall),
        stage: Arc::new(store_chain::Wall),
        checks: true,
        table: clock.wiring(),
    };
    let mut role = Role::start_with(&db, Counter::from(0), wide(), wiring).await;
    for (id, url, host) in &relays[..2] {
        role.spawn_on(*id, url, *host);
    }
    let (no_host, url, _) = &relays[2];
    role.spawn(*no_host, url);
    let (first, _, _) = relays[0];
    live_opened(&mut role, &[first, relays[1].0, *no_host]).await;
    net.kill(0).await;
    reached("the actor of relay 0 waits after a failed dial", || async {
        role.status(first).socket == net_status::Socket::Backoff
            && role.status(first).failed_run > 0
    })
    .await;
    net.restart(0).await.unwrap();
    live_opened(&mut role, &[first]).await;
    assert_eq!(net.counters(0).upgrades.len(), 2, "relay 0 reconnected");
    // The history socket of relay 1 walks the corpus. The clock of the actors halts 10 s into a bucket and stands
    // there to the stop: the walk and its report fall in that bucket, whose row the stop writes, so no bucket ends
    // between the tick of the stage and a report of the walk. `live_row_of_a_waiting_walk` has the other case.
    // The credit of the walk, set here: no governor tick runs in the test, so the load of the engine cannot halve it.
    role.pool.credit().set(64 << 20);
    clock.halt();
    let now = clock.unix_ms();
    clock.forward_to(now - now.rem_euclid(BUCKET_MS) + BUCKET_MS + 10_000);
    let (walker, _, _) = relays[1];
    let corpus = bigbrotr_core::Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + u64::try_from(HISTORY_EVENTS).unwrap(),
    };
    read_actors(&role.actors)[&walker].history(corpus, Class::Paged, SessionId(1_000_000), None);
    until(
        &mut role.saw,
        "the walk of relay 1 ends ok",
        |s| s.relay == walker && s.method == Method::Req && s.status == Status::Ok,
        |s| {
            s.relay == walker
                && s.method == Method::Req
                && !matches!(s.status, Status::Open | Status::Ok)
        },
    )
    .await;
    role.stop().await;
    let stopped_ms = clock.unix_ms();
    let req: u64 = db
        .clickhouse()
        .query("SELECT count() FROM sightings FINAL WHERE relay = ? AND method = 'req'")
        .bind(walker.0)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(req, u64::try_from(HISTORY_EVENTS).unwrap());

    for (i, (id, _, host)) in relays[..2].iter().enumerate() {
        let rows = rows_of(&db, *id).await;
        let live = live_rows(&db, *id, *host).await;
        let rows: Vec<Value> = rows.into_iter().filter(|r| r["type"] != "live").collect();
        collect_rows(&rows, *id, *host);
        let opens = of_type(&rows, "open");
        let ok: Vec<_> = opens.iter().filter(|r| r["status"] == "ok").collect();
        let accepted = net.counters(i).upgrades.len();
        assert_eq!(ok.len(), accepted, "relay {i}: {rows:?}");
        // Relay 1 has a history socket beside its live one.
        let reads = of_type(&rows, "read");
        assert_eq!(
            reads.len(),
            accepted - usize::from(i == 1),
            "relay {i}: one per live connection: {rows:?}"
        );
        assert!(!live.is_empty(), "relay {i}");
        for b in one_per_bucket(&live) {
            assert!(
                b + BUCKET_MS > started_ms && b <= stopped_ms,
                "relay {i}: {live:?}"
            );
        }
        // A walk that pages back asks the second of its oldest event again, so an event can come twice.
        let events = usize::try_from(live.iter().map(|r| r.2).sum::<u32>()).unwrap();
        if i == 1 {
            assert!(events >= HISTORY_EVENTS, "relay {i}: {live:?}");
        } else {
            assert_eq!(events, 0, "relay {i}: {live:?}");
        }
        for (open, read) in ok.iter().zip(&reads) {
            assert_eq!(read["at"], open["at"], "{rows:?}");
            assert_eq!(
                (&read["status"], &read["events"]),
                (&Value::from("ok"), &Value::from(0))
            );
        }
        let failed: Vec<_> = opens.iter().filter(|r| r["status"] != "ok").collect();
        if i == 0 {
            assert!(!failed.is_empty(), "{rows:?}");
        }
        for r in failed {
            assert_eq!(
                (&r["status"], &r["reason"]),
                (&Value::from("fail"), &Value::from("port-closed")),
                "{r}"
            );
        }
    }
    assert_eq!(rows_of(&db, *no_host).await, Vec::<Value>::new());
}

// evidence::open_row_fields. Property: the `open` row of each dial outcome holds the fields that
// docs/spec/census.md#check-result names for it: `ok` with the phases, the address and its family, and `cdn` for an
// address inside a range of the CDN list; `fail` `timeout` when the upgrade gets no answer, with its TCP phase; `tls`
// when the answer to the `ClientHello` is no TLS; `port-closed`; `dns` for a name that does not exist; `http` 503 with
// no `Retry-After`; `http` 429 with `retry_after` kept; `http` 403 with `cf_mitigated`, `server` and `via` kept; the
// address, family and `cdn` also on a `fail` after TCP connected, none on `port-closed` and `dns`; `host_sockets` the
// sockets of collect to the host when the dial started. Source of truth: the case table (each listener and mode made
// here, the CDN ranges of the fixture); docs/spec/collect.md#backoff. Hostile: the refusals, the silent listener, the
// HTTP answer to TLS. Race: the second relay of host h0 dials once the first holds its live socket.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn open_row_fields() {
    let db = TempDb::new().await;
    let refuse = |status, retry_after_s, headers| {
        Hostile::Refuse(Refusal::Upgrade {
            status,
            retry_after_s,
            headers,
        })
    };
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
        relays: 3,
        rate: Rate::off(),
        hostile: vec![
            refuse(429, Some(600), Vec::new()),
            refuse(
                403,
                None,
                vec![
                    (Header::CfMitigated, "challenge".into()),
                    (Header::Server, "cloudflare".into()),
                    (Header::Via, "1.1 front".into()),
                ],
            ),
        ],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    net.stop_backend(1);
    let cdn_net = bigbrotr_replay::Server::spawn_on(
        relay_ip(0),
        Config {
            corpus: Vec::new(),
            relays: 1,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        },
    )
    .await
    .unwrap();
    let silent = std::net::TcpListener::bind((relay_ip(1), 0)).unwrap();
    let closed = std::net::TcpListener::bind((relay_ip(2), 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (tls, tls_task) = no_tls(relay_ip(3)).await;
    let port = |i| net.addr(i).port();
    let cases = [
        format!("ws://h0.replay.test:{}", port(0)),
        format!("ws://h1.replay.test:{}", port(1)),
        format!("ws://h2.replay.test:{}", port(3)),
        format!("ws://h3.replay.test:{}", port(4)),
        format!("ws://r0{OWN_ADDRESS}:{}", cdn_net.addr(0).port()),
        format!(
            "ws://r1{OWN_ADDRESS}:{}",
            silent.local_addr().unwrap().port()
        ),
        format!("ws://r2{OWN_ADDRESS}:{closed}"),
        format!("wss://r3{OWN_ADDRESS}:{tls}"),
        format!("ws://r4{NO_NAME}"),
        // A second relay of host h0.
        format!("ws://h0.replay.test:{}", port(2)),
    ];
    let mut relays = Vec::new();
    for url in &cases {
        relays.push(registered(&db, url).await);
    }
    let cdn = CdnRanges::parse(&format!(
        "{}/32 testcdn https://cdn.example/ranges\n{}/32 testcdn https://cdn.example/ranges\n",
        relay_ip(0),
        relay_ip(3)
    ))
    .unwrap();
    let clock: Arc<dyn bigbrotr_net::addr::Clock> =
        Arc::new(bigbrotr_net::addr::TokioClock::default());
    let role = Role::start_with(
        &db,
        Counter::from(0),
        calm(),
        Wiring {
            hot: Hot::Every,
            cold_quota: store_chain::COLD_QUOTA_MAX,
            cold_per_relay: config::COLD_PER_RELAY,
            clock: Arc::new(store_chain::Wall),
            stage: Arc::new(store_chain::Wall),
            checks: false,
            table: Some((
                Table::with_cdn(Arc::clone(&clock), &NetMetrics::default(), cdn),
                clock,
            )),
        },
    )
    .await;
    for (id, url, host) in &relays[..9] {
        role.spawn_on(*id, url, *host);
    }
    let socket = |k: usize| role.status(relays[k].0).socket;
    use net_status::Socket::{Backoff, Connected, Refused};
    let want = [
        Connected, Backoff, Refused, Refused, Connected, Backoff, Backoff, Backoff, Backoff,
    ];
    reached("each dial of the case table has its outcome", || async {
        (0..9).all(|k| socket(k) == want[k])
    })
    .await;
    let (second, url, host) = &relays[9];
    role.spawn_on(*second, url, *host);
    reached("the second relay of host h0 is live", || async {
        role.status(*second).socket == Connected
    })
    .await;
    role.stop().await;
    tls_task.abort();
    drop(silent);

    let mut first = Vec::new();
    for (id, _, host) in &relays {
        let rows = rows_of(&db, *id).await;
        collect_rows(&rows, *id, *host);
        first.push(
            of_type(&rows, "open")
                .first()
                .copied()
                .cloned()
                .unwrap_or_else(|| panic!("{rows:?}")),
        );
    }
    let field = |k: usize, f: &str| first[k][f].clone();
    let v = |s: &str| Value::from(s);
    // ok: the phases of a ws:// dial (no TLS) and the address used; cdn only inside the fixture ranges.
    for (k, ip, cdn) in [
        (0, "::ffff:127.0.0.1", ""),
        (4, "::ffff:127.0.1.1", "testcdn"),
    ] {
        let r = &first[k];
        assert_eq!((&r["status"], &r["reason"]), (&v("ok"), &v("")), "{r}");
        assert_eq!(
            (&r["family"], &r["ip"], &r["cdn"]),
            (&v("v4"), &v(ip), &v(cdn)),
            "{r}"
        );
        for phase in ["ms", "tcp_ms", "upgrade_ms"] {
            assert!(r[phase].is_u64(), "{phase}: {r}");
        }
        assert_eq!(r["tls_ms"], Value::Null, "{r}");
        assert_eq!(r["host_sockets"], Value::from(0), "{r}");
    }
    // fail: the reason of the closed list, the address when TCP connected, and the kept answer of an HTTP status other
    // than 101.
    let shared = Some("::ffff:127.0.0.1");
    let failures = [
        (1, "http", Some(503), [None; 4], shared, ""),
        (
            2,
            "http",
            Some(429),
            [Some("600"), None, None, None],
            shared,
            "",
        ),
        (
            3,
            "http",
            Some(403),
            [
                None,
                Some("challenge"),
                Some("cloudflare"),
                Some("1.1 front"),
            ],
            shared,
            "",
        ),
        (5, "timeout", None, [None; 4], Some("::ffff:127.0.1.2"), ""),
        (6, "port-closed", None, [None; 4], None, ""),
        (
            7,
            "tls",
            None,
            [None; 4],
            Some("::ffff:127.0.1.4"),
            "testcdn",
        ),
        (8, "dns", None, [None; 4], None, ""),
    ];
    for (k, reason, status, kept, ip, cdn) in failures {
        let r = &first[k];
        assert_eq!(
            (&r["status"], &r["reason"]),
            (&v("fail"), &v(reason)),
            "{r}"
        );
        assert_eq!(
            r["http_status"],
            status.map_or(Value::Null, Value::from),
            "{r}"
        );
        let got: Vec<Value> = ["retry_after", "cf_mitigated", "server", "via"]
            .iter()
            .map(|h| r[*h].clone())
            .collect();
        let want: Vec<Value> = kept.iter().map(|h| h.map_or(Value::Null, v)).collect();
        assert_eq!(got, want, "{r}");
        assert_eq!(
            (&r["family"], &r["ip"], &r["cdn"]),
            (
                &ip.map_or(Value::Null, |_| v("v4")),
                &ip.map_or(Value::Null, v),
                &v(cdn)
            ),
            "{r}"
        );
    }
    // The timeout reached TCP, so its row has the TCP phase inside its whole time; TLS failed after TCP. The whole time
    // is not compared with the open limit: the deadline of the dial counts from before the name lookup, so a slow
    // lookup leaves `ms` under the limit (a clock verdict, docs/spec/code.md#tests).
    let (tcp, whole) = (field(5, "tcp_ms").as_u64(), field(5, "ms").as_u64());
    assert!(tcp.is_some() && whole >= tcp, "{}", first[5]);
    assert!(
        field(7, "tcp_ms").is_u64() && field(7, "tls_ms").is_u64(),
        "{}",
        first[7]
    );
    assert_eq!(field(9, "host_sockets"), Value::from(1), "{}", first[9]);
}

// evidence::read_row_answers. Property: the `read` row of a new live connection holds the first answer to its live
// `REQ`: `ok` with `ms` on `EOSE`; `fail` `auth-required` on `CLOSED auth-required:`, with the text of the relay
// cleaned of its URL and address, and no `ms` (a failure is never 0 ms); `ok` with `auth_challenge` 1 on an `AUTH`
// challenge. The relay text reaches `reason_text` only. Source of truth: docs/spec/collect.md#backoff,
// docs/spec/census.md#check-result and #checks; the texts and modes made here. Hostile: the `CLOSED` text holds a URL
// and an address. Race: the `AUTH` challenge leaves the relay with the upgrade, before the live `REQ`; the actor sends
// a request that has its slot before it reads a frame, so the challenge answers the `REQ`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_row_answers() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
        relays: 1,
        rate: Rate::off(),
        hostile: vec![Hostile::NoEose, Hostile::AuthorOnly],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let mut relays = Vec::new();
    for i in 0..3 {
        relays.push(
            registered(
                &db,
                &format!("ws://r{i}.replay.test:{}", net.addr(i).port()),
            )
            .await,
        );
    }
    let mut role = Role::start(&db, Counter::from(0), calm(), Hot::Every).await;
    for (id, url, host) in &relays {
        role.spawn_on(*id, url, *host);
    }
    live_opened(&mut role, &[relays[0].0, relays[2].0]).await;
    reached("relay 1 has its live subscription", || async {
        net.live_subscriptions(1) == 1
    })
    .await;
    net.closed(
        1,
        "auth-required: sign in at https://login.example/x from 198.51.100.7:443",
    );
    role.live(relays[1].0, Status::RefusedAuth).await;
    role.stop().await;

    let mut read = Vec::new();
    for (id, _, host) in &relays {
        let rows = rows_of(&db, *id).await;
        collect_rows(&rows, *id, *host);
        let reads = of_type(&rows, "read");
        assert_eq!(reads.len(), 1, "{rows:?}");
        read.push(reads[0].clone());
    }
    let v = |s: &str| Value::from(s);
    let got = |k: usize| {
        let r = &read[k];
        (
            r["status"].clone(),
            r["reason"].clone(),
            r["reason_text"].clone(),
            r["ms"].is_u64(),
            r["auth_challenge"].clone(),
        )
    };
    assert_eq!(
        got(0),
        (v("ok"), v(""), v(""), true, Value::from(0)),
        "{}",
        read[0]
    );
    assert_eq!(
        got(1),
        (
            v("fail"),
            v("auth-required"),
            v("auth-required: sign in at <url> from <address>"),
            false,
            Value::from(0)
        ),
        "{}",
        read[1]
    );
    assert_eq!(
        got(2),
        (v("ok"), v(""), v(""), true, Value::from(1)),
        "{}",
        read[2]
    );
}

// evidence::live_row_per_bucket. Property: a relay whose live socket delivers events in buckets 1 and 3 and only pongs
// in bucket 2 has three `live` rows, `events` 2, 0 and 1; a relay in replay mode `NoPong` with no events has the row of
// the bucket of its `EOSE` and none of the bucket after its last answer, which held only its unanswered pings; never
// two rows for one relay and bucket. The clock of the actors moves by the test, so the buckets pass with no wait.
// Source of truth: the events published in each bucket by the test, the pings that each replay relay counted;
// docs/spec/collect.md#backoff ("written when the bucket ends": the row of bucket 1 is in the record while the clock of
// the actors stands 10 s after the end of the bucket; the stage tick wrote it, not the stop),
// docs/spec/census.md#check-result (`at`, `last_at`, `events` of a `live` row). Hostile: a relay that never answers a
// ping. Race: the bucket of the pong ends while its row waits for the clean stop.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_row_per_bucket() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
        relays: 1,
        rate: Rate::off(),
        hostile: vec![Hostile::NoPong],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let mut relays = Vec::new();
    for i in 0..2 {
        let url = format!("ws://r{i}.replay.test:{}", net.addr(i).port());
        relays.push(registered(&db, &url).await);
    }
    let b1 = past_bucket();
    let clock = Moved::new(b1 + 10_000);
    let mut role = role_on(&db, &clock, calm()).await;
    for (id, url, host) in &relays {
        role.spawn_on(*id, url, *host);
    }
    live_opened(&mut role, &[relays[0].0, relays[1].0]).await;
    let (relay, _, host) = relays[0];
    let events = synthetic_at(3, wall_s());
    let stored = |n: u64| {
        let db = &db;
        async move {
            db.clickhouse()
                .query("SELECT count() FROM sightings FINAL WHERE relay = ? AND method = 'live'")
                .bind(relay.0)
                .fetch_one::<u64>()
                .await
                .unwrap()
                == n
        }
    };
    for e in &events[..2] {
        net.publish(0, e.clone());
    }
    reached("the events of bucket 1 are stored", || stored(2)).await;
    // The clock of the actors halts 10 s after the end of bucket 1: the row of bucket 1 is in the record at that time,
    // so the stage wrote it when the bucket ended, with the role running.
    clock.halt();
    let pings = net.counters(0).pings;
    clock.forward_to(b1 + BUCKET_MS + 10_000);
    reached("a ping on the live socket after the move", || async {
        net.counters(0).pings > pings
    })
    .await;
    reached("the row of bucket 1 at 10 s after its end", || async {
        live_rows(&db, relay, host)
            .await
            .iter()
            .any(|r| r.0 - r.0.rem_euclid(BUCKET_MS) == b1)
    })
    .await;
    clock.resume();
    moved(&clock, &net, &[0], 60_000).await;
    next_bucket(&clock, &net, &[0]).await;
    net.publish(0, events[2].clone());
    reached("the event of bucket 3 is stored", || stored(3)).await;
    role.stop().await;

    let rows = live_rows(&db, relay, host).await;
    let buckets = one_per_bucket(&rows);
    assert_eq!(
        buckets,
        vec![b1, b1 + BUCKET_MS, b1 + 2 * BUCKET_MS],
        "{rows:?}"
    );
    let events: Vec<u32> = rows.iter().map(|r| r.2).collect();
    assert_eq!(events, vec![2, 0, 1], "{rows:?}");
    // The silent relay: the row of its `EOSE`, none in bucket 2, which held only its unanswered pings; two missed
    // pongs end its socket in bucket 3, where the `EOSE` of a new socket may come before the stop.
    let (silent, _, host) = relays[1];
    assert!(net.counters(1).pings >= 2);
    let rows = live_rows(&db, silent, host).await;
    let buckets = one_per_bucket(&rows);
    assert_eq!(buckets[0], b1, "{rows:?}");
    assert!(
        buckets[1..].iter().all(|&b| b == b1 + 2 * BUCKET_MS),
        "{rows:?}"
    );
    assert!(rows.iter().all(|r| r.2 == 0), "{rows:?}");
}

// evidence::live_rows_beside_limits. Property: a relay behind a proxy in replay mode `LimitConn` that answers each
// fresh connection past the open live socket with HTTP 503 has its `fail` `open` row of the refused history dial, and
// keeps one `live` row per bucket from its open live socket: three buckets, three rows. Source of truth: the upgrades
// that the proxy counted, the buckets that the test moves through; docs/spec/collect.md#backoff, docs/spec/census.md#
// health-evidence ("Live evidence"). Restricted: one connection per address.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_rows_beside_limits() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(10),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::LimitConn {
            per_address: 1,
            over: Over::Http503,
        }],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let (relay, url, host) =
        registered(&db, &format!("ws://r0.replay.test:{}", net.addr(0).port())).await;
    let b1 = past_bucket();
    let clock = Moved::new(b1 + 10_000);
    let mut role = role_on(&db, &clock, wide()).await;
    role.spawn_on(relay, &url, host);
    live_opened(&mut role, &[relay]).await;
    // The credit of the history dial, set here: no governor tick runs in the test, so the load of the engine cannot
    // halve it.
    role.pool.credit().set(64 << 20);
    let window = bigbrotr_core::Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + 10,
    };
    read_actors(&role.actors)[&relay].history(window, Class::Paged, SessionId(1_000_000), None);
    // The proxy counts an upgrade before it answers it: the clock moves once the actor read the 503.
    reached("the history dial failed", || async {
        role.status(relay).failed_run == 1
    })
    .await;
    assert_eq!(net.counters(0).upgrades.len(), 2);
    next_bucket(&clock, &net, &[0]).await;
    next_bucket(&clock, &net, &[0]).await;
    role.stop().await;

    let rows = rows_of(&db, relay).await;
    let refused: Vec<_> = of_type(&rows, "open")
        .into_iter()
        .filter(|r| r["status"] == "fail")
        .collect();
    assert_eq!(refused.len(), 1, "{rows:?}");
    assert_eq!(
        (&refused[0]["reason"], &refused[0]["http_status"]),
        (&Value::from("http"), &Value::from(503))
    );
    let live = live_rows(&db, relay, host).await;
    assert_eq!(
        one_per_bucket(&live),
        vec![b1, b1 + BUCKET_MS, b1 + 2 * BUCKET_MS],
        "{live:?}"
    );
}

// evidence::live_row_of_a_waiting_walk. Property: a walk that waits for credit across the end of a bucket has its
// `EVENT` messages and its last message in the `live` row of that bucket, which is in the record while the walk still
// waits; what the walk receives later changes no row of that bucket and gives it no second one. Source of truth: the
// corpus of the relay, and the clock of the actors, which the test halts at the walk and then moves to the bucket end;
// docs/spec/collect.md#backoff ("written when the bucket ends", live and history sockets). Restricted: the credit is
// one page, and the test keeps the copies of the first page, so the second gets no permit. Race: the test holds the
// places of both reports on the channel of the stage, so no tick comes between the bucket end and a report.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_row_of_a_waiting_walk() {
    const EVENTS: usize = 10;
    // The reservation of a page (docs/spec/flow.md#permits, item 3): 500 events of 2,500 B.
    const PAGE: u64 = 1_250_000;
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(EVENTS),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let (relay, url, host) =
        registered(&db, &format!("ws://r0.replay.test:{}", net.addr(0).port())).await;
    let b1 = past_bucket();
    let clock = Moved::new(b1 + 10_000);
    let mut role = role_on(&db, &clock, wide()).await;
    // The reports of the actor go to the test, which passes them on.
    let (sink, mut reports) = mpsc::channel(512);
    let tap = std::mem::replace(&mut role.tap, sink);
    role.spawn_on(relay, &url, host);
    // The live session opens before the clock moves (`live_opened`).
    let mut kept = Vec::new();
    while !matches!(kept.last(), Some(Report::SessionOpen(o)) if o.method == Method::Live) {
        let r = tokio::time::timeout(DEADLINE, reports.recv()).await;
        kept.push(r.expect("the live session did not open in time").unwrap());
    }

    let walked_ms = b1 + BUCKET_MS - 10_000;
    clock.halt();
    clock.forward_to(walked_ms);
    role.pool.credit().set(PAGE);
    let eoses = net.counters(0).eoses;
    let window = bigbrotr_core::Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + u64::try_from(EVENTS).unwrap(),
    };
    let walk = SessionId(1_000_000);
    read_actors(&role.actors)[&relay].history(window, Class::Paged, walk, None);
    reached("the walk read its first page and waits", || async {
        net.counters(0).eoses > eoses && role.pool.in_use(PoolKind::History) < PAGE
    })
    .await;

    {
        let stage = role.stage_in.upgrade().unwrap();
        let places = stage.reserve_many(2).await.unwrap();
        clock.forward_to(b1 + BUCKET_MS);
        for place in places {
            loop {
                let r = tokio::time::timeout(DEADLINE, reports.recv())
                    .await
                    .expect("no report of a part at the end of the bucket")
                    .unwrap();
                if matches!(r, Report::Delivered(_)) {
                    place.send(r);
                    break;
                }
                kept.push(r);
            }
        }
    }
    reached("the row of the bucket while the walk waits", || async {
        !live_rows(&db, relay, host).await.is_empty()
    })
    .await;
    let rows = live_rows(&db, relay, host).await;
    let &[(at, last_at, events)] = rows.as_slice() else {
        panic!("{rows:?}");
    };
    assert!((b1 + 10_000..walked_ms).contains(&at), "{rows:?}");
    assert_eq!((last_at, events), (walked_ms, 10), "{rows:?}");
    let ended = |r: &Report| matches!(r, Report::SessionEnd(e) if e.session == walk);
    assert!(reports.is_empty() && !kept.iter().any(ended), "{kept:?}");

    // The copies go on, their permits come back, and the walk reads its next page.
    let asked = net.counters(0).requests.len();
    let pass = tokio::spawn(async move {
        for r in kept {
            tap.send(r).await.unwrap();
        }
        while let Some(r) = reports.recv().await {
            tap.send(r).await.unwrap();
        }
    });
    reached("the walk goes on", || async {
        net.counters(0).requests.len() > asked
    })
    .await;
    role.stop().await;
    pass.await.unwrap();
    let all = live_rows(&db, relay, host).await;
    one_per_bucket(&all);
    assert_eq!(all[0], rows[0], "{all:?}");
}
