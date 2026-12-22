//! collect's evidence for the census (docs/spec/collect.md#backoff): the `checks` rows of the connections of the
//! actors, read by SQL after the clean stop wrote the last epoch, against what the replay relays and the listeners of
//! the test saw.

use bigbrotr_net::addr::CdnRanges;
use bigbrotr_replay::Header;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;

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
// row stops the chain.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn collect_rows_are_checks() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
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
    let role = Role::start(&db, Counter::from(0), calm(), Hot::Every).await;
    for (id, url, host) in &relays[..2] {
        role.spawn_on(*id, url, *host);
    }
    let (no_host, url, _) = &relays[2];
    role.spawn(*no_host, url);
    reached("every relay has its live subscription", || async {
        (0..3).all(|i| net.live_subscriptions(i) == 1)
    })
    .await;
    let (first, _, _) = relays[0];
    net.kill(0).await;
    reached("the actor of relay 0 waits after a failed dial", || async {
        role.status(first).socket == net_status::Socket::Backoff
            && role.status(first).failed_run > 0
    })
    .await;
    net.restart(0).await.unwrap();
    reached("relay 0 reconnected", || async {
        net.counters(0).upgrades.len() == 2 && net.live_subscriptions(0) == 1
    })
    .await;
    // The live `REQ` and the `REQ` of its gap each get an `EOSE`.
    reached("the first answer on the second live connection", || async {
        net.counters(0).eoses >= 2
    })
    .await;
    role.stop().await;

    for (i, (id, _, host)) in relays[..2].iter().enumerate() {
        let rows = rows_of(&db, *id).await;
        collect_rows(&rows, *id, *host);
        let opens = of_type(&rows, "open");
        let ok: Vec<_> = opens.iter().filter(|r| r["status"] == "ok").collect();
        let accepted = net.counters(i).upgrades.len();
        assert_eq!(ok.len(), accepted, "relay {i}: {rows:?}");
        let reads = of_type(&rows, "read");
        assert_eq!(
            reads.len(),
            accepted,
            "relay {i}: one per live connection: {rows:?}"
        );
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
            clock: Arc::new(store_chain::Wall),
            stage: Arc::new(store_chain::Wall),
            checks: false,
            table: Some(Table::with_cdn(clock, &NetMetrics::default(), cdn)),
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
    let role = Role::start(&db, Counter::from(0), calm(), Hot::Every).await;
    for (id, url, host) in &relays {
        role.spawn_on(*id, url, *host);
    }
    reached("every relay has its live subscription", || async {
        (0..3).all(|i| net.live_subscriptions(i) == 1)
    })
    .await;
    net.closed(
        1,
        "auth-required: sign in at https://login.example/x from 198.51.100.7:443",
    );
    reached("the live session of relay 1 ended", || async {
        net.live_subscriptions(1) == 0
    })
    .await;
    reached("relays 0 and 2 answered with EOSE", || async {
        net.counters(0).eoses == 1 && net.counters(2).eoses == 1
    })
    .await;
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
