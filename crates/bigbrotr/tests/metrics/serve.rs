//! The unit tests of the endpoint server, the module `tests` of `crates/bigbrotr/src/metrics/serve.rs`. They are a
//! file of `tests/` because their clients open sockets, and under `src` only `net::dial` opens one
//! (docs/spec/census.md#dial-guard, `dial::only_dial_opens_sockets`).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::sync::atomic::{AtomicBool, Ordering};

use tokio::task::JoinHandle;

use super::*;

/// The server of collect on a port of its own on 127.0.0.1, with the registry of the binary and the looks of `engines`.
async fn server(engines: LastLook) -> (SocketAddr, oneshot::Sender<()>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = State {
        registry: super::super::registry().0,
        role: Role::Collect,
        engines,
    };
    let (stop, stopped) = oneshot::channel();
    (addr, stop, tokio::spawn(serve(listener, state, stopped)))
}

/// The answer of a role that has not looked at its engines.
const NO_LOOK: &str = "collect is not ready: it starts, and has not looked at its engines yet";

/// Sends `request` whole and reads until the server closes.
async fn send(addr: SocketAddr, request: &[u8]) -> Vec<u8> {
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(request).await.unwrap();
    read_all(&mut s).await
}

/// Everything until the end of the stream; a reset counts as the end.
async fn read_all(s: &mut TcpStream) -> Vec<u8> {
    let mut got = Vec::new();
    let _ = s.read_to_end(&mut got).await;
    got
}

/// The status and the body of an answer, after the check that the body has exactly `Content-Length` bytes.
fn answer(raw: &[u8]) -> (u16, String) {
    let text = String::from_utf8(raw.to_vec()).unwrap();
    let (head, body) = text
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("{text}"));
    let status = head[9..12].parse().unwrap();
    let length: usize = head
        .lines()
        .find_map(|l| l.strip_prefix("Content-Length: "))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(body.len(), length, "{text}");
    (status, body.to_owned())
}

async fn get(addr: SocketAddr, path: &str) -> (u16, String) {
    answer(
        &send(
            addr,
            format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes(),
        )
        .await,
    )
}

// Property: `/metrics` gives the OpenMetrics text of the registry with every `bb_collect_spot_checks_total`
// series, `/healthz` 200, `/readyz` 503 with the reason, any other path 404 and any other method 405, a query
// string is no part of the path, and a line that is not HTTP/1 gets 400; each body has exactly `Content-Length`
// bytes.
// Source of truth: docs/spec/deploy.md#monitoring (the endpoint table); RFC 9112 (request line, Content-Length);
// the OpenMetrics text format (ends with `# EOF`).
#[tokio::test]
async fn endpoints_answer() {
    let (addr, _stop, _task) = server(LastLook::default()).await;
    let (status, body) = get(addr, "/metrics?x=1").await;
    assert_eq!(status, 200);
    for kind in ["need", "have", "walk", "elsewhere", "probe"] {
        for result in ["passed", "failed", "not_checkable"] {
            assert!(
                body.contains(&format!(
                    "bb_collect_spot_checks_total{{kind=\"{kind}\",result=\"{result}\"}} 0\n"
                )),
                "{body}"
            );
        }
    }
    assert!(body.ends_with("# EOF\n"), "{body}");
    assert_eq!(get(addr, "/healthz").await, (200, "alive\n".into()));
    assert_eq!(get(addr, "/readyz").await, (503, format!("{NO_LOOK}\n")));
    assert_eq!(get(addr, "/metricsx").await.0, 404);
    let post = send(addr, b"POST /metrics HTTP/1.1\r\n\r\n").await;
    assert_eq!(answer(&post).0, 405);
    assert_eq!(answer(&send(addr, b"hello\r\n\r\n").await).0, 400);
    assert_eq!(answer(&send(addr, b"GET / HTTP/2\r\n\r\n").await).0, 400);
}

// Property: a request head over 8 KiB, by a long path or by many header lines, gets 431 and never an echo of a
// byte it sent; the server serves the next request.
// Source of truth: RFC 6585 section 5 (431); `HEAD_MAX`; the marker bytes written here.
#[tokio::test]
async fn huge_head_gets_431() {
    let (addr, _stop, _task) = server(LastLook::default()).await;
    let path = format!("GET /{} HTTP/1.1\r\n\r\n", "relay".repeat(4_000));
    let headers = format!(
        "GET /metrics HTTP/1.1\r\n{}",
        "X-Relay: relay\r\n".repeat(1_000)
    );
    for request in [path, headers] {
        let raw = send(addr, request.as_bytes()).await;
        let (status, body) = answer(&raw);
        assert_eq!(status, 431);
        assert!(!String::from_utf8(raw).unwrap().contains("relay"), "{body}");
    }
    assert_eq!(get(addr, "/healthz").await.0, 200);
}

// Property: a client that never ends its head loses its connection after `CLIENT_WAIT` with no answer, and a
// scrape meanwhile is answered.
// Source of truth: `CLIENT_WAIT`; the paused tokio clock, which moves only when every task waits.
#[tokio::test(start_paused = true)]
async fn slow_client_is_dropped() {
    let (addr, _stop, _task) = server(LastLook::default()).await;
    let mut slow = TcpStream::connect(addr).await.unwrap();
    slow.write_all(b"GET /metr").await.unwrap();
    assert_eq!(get(addr, "/healthz").await.0, 200);
    let first = tokio::time::Instant::now();
    assert!(read_all(&mut slow).await.is_empty());
    assert!(first.elapsed() >= CLIENT_WAIT);
}

// Property: with `CONNECTIONS` clients that send nothing, one more connection is closed unanswered at once; once
// they go, a scrape is answered.
// Source of truth: `CONNECTIONS`; accept order is the order of the connects (the listen queue is first in, first
// out).
#[tokio::test]
async fn many_connections_are_capped() {
    let (addr, _stop, _task) = server(LastLook::default()).await;
    let mut idle = Vec::new();
    for _ in 0..CONNECTIONS {
        idle.push(TcpStream::connect(addr).await.unwrap());
    }
    let mut over = TcpStream::connect(addr).await.unwrap();
    assert!(read_all(&mut over).await.is_empty());
    drop(idle);
    // Each idle task ends at the end of its stream; a scrape before that is closed unanswered, as above.
    let mut answered = None;
    for _ in 0..10_000 {
        let raw = send(addr, b"GET /healthz HTTP/1.1\r\n\r\n").await;
        if !raw.is_empty() {
            answered = Some(answer(&raw));
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(answered, Some((200, "alive\n".into())));
}

// Property: a client that announces a large body and sends it slowly gets its whole answer, never an echo of
// its body, and holds its slot no longer than `CLIENT_WAIT` after the answer: `CONNECTIONS` such clients fill
// the cap, and once that time is past a scrape is answered.
// Source of truth: `CLIENT_WAIT`, `CONNECTIONS`; RFC 9112 (Content-Length); the paused tokio clock, which moves
// only when every task waits; the marker bytes written here.
#[tokio::test(start_paused = true)]
async fn slow_body_is_bounded() {
    let (addr, _stop, _task) = server(LastLook::default()).await;
    let mut slow = Vec::new();
    for _ in 0..CONNECTIONS {
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(b"GET /healthz HTTP/1.1\r\nContent-Length: 1000000\r\n\r\nrelay")
            .await
            .unwrap();
        let raw = read_all(&mut s).await;
        assert!(!String::from_utf8(raw.clone()).unwrap().contains("relay"));
        assert_eq!(answer(&raw), (200, "alive\n".into()));
        // The body goes on, slowly: the server reads it and drops it.
        s.write_all(b"relay").await.unwrap();
        slow.push(s);
    }
    let mut over = TcpStream::connect(addr).await.unwrap();
    assert!(read_all(&mut over).await.is_empty());
    tokio::time::sleep(CLIENT_WAIT + Duration::from_millis(1)).await;
    assert_eq!(get(addr, "/healthz").await, (200, "alive\n".into()));
    drop(slow);
}

// Property: a stop during a request lets that request end with a whole answer, then the port is closed.
// Source of truth: `STOP_WAIT`; the kernel answers a connect to a closed port with a refusal.
#[tokio::test]
async fn scrape_during_stop_ends_whole() {
    let (addr, stop, task) = server(LastLook::default()).await;
    let mut during = TcpStream::connect(addr).await.unwrap();
    during
        .write_all(b"GET /metrics HTTP/1.1\r\n")
        .await
        .unwrap();
    // Accepted in connect order: once this one is answered, `during` is accepted too.
    assert_eq!(get(addr, "/healthz").await.0, 200);
    stop.send(()).unwrap();
    during.write_all(b"\r\n").await.unwrap();
    let (status, body) = answer(&read_all(&mut during).await);
    assert_eq!(status, 200);
    assert!(body.ends_with("# EOF\n"));
    drop(during);
    task.await.unwrap();
    assert!(TcpStream::connect(addr).await.is_err());
}

// Property: the default address is every address of the container on the port of the role, a port that needs no
// capability; `BIGBROTR_METRICS_LISTEN` sets another, and text that is no address is refused.
// Source of truth: docs/spec/deploy.md (collect: metrics 9464; census: 9465; serve: 9466; maintain: 9467); Linux
// binds a port below 1024 only with CAP_NET_BIND_SERVICE, which every role drops (`cap_drop: [ALL]`).
#[test]
fn listen_address() {
    assert_eq!(
        listen_addr(None, port(Role::Collect)),
        Some(SocketAddr::from(([0, 0, 0, 0], 9464)))
    );
    assert_eq!(
        listen_addr(None, port(Role::Census)),
        Some(SocketAddr::from(([0, 0, 0, 0], 9465)))
    );
    assert_eq!(
        listen_addr(None, port(Role::Maintain)),
        Some(SocketAddr::from(([0, 0, 0, 0], 9467)))
    );
    assert_eq!(
        listen_addr(None, port(Role::Serve)),
        Some(SocketAddr::from(([0, 0, 0, 0], 9466)))
    );
    const { assert!(CENSUS_PORT > 1023) };
    assert_eq!(
        listen_addr(Some("127.0.0.1:19464"), COLLECT_PORT),
        Some(SocketAddr::from(([127, 0, 0, 1], 19464)))
    );
    assert_eq!(listen_addr(Some("collect:9464"), COLLECT_PORT), None);
    const { assert!(COLLECT_PORT > 1023) };
}

// Property: `/readyz` and `bigbrotr health <role>` give the last look of the role at its engines, the second one with the
// line of the first: not ready before a look, ready after a good one, and not ready with its reason, the first 1,000
// characters of a longer one, after one that an engine did not answer. `health` is not ready, and says where it asked, when nothing listens on the port, another program
// answers there, or no answer comes. Source of truth: docs/spec/deploy.md#ready; the looks of this test.
#[tokio::test]
async fn health_gives_the_last_look() {
    let engines = LastLook::default();
    let (addr, _stop, _task) = server(engines.clone()).await;
    let at = addr.to_string();
    assert_eq!(asked(Role::Collect, &at).await, Err(NO_LOOK.to_owned()));
    engines.looked(Ok(()));
    assert_eq!(get(addr, "/readyz").await, (200, "ready\n".into()));
    assert_eq!(asked(Role::Collect, &at).await, Ok(()));
    engines.looked(Err::<(), _>("PostgreSQL does not answer: refused".into()));
    let line = "collect is not ready: PostgreSQL does not answer: refused";
    assert_eq!(get(addr, "/readyz").await, (503, format!("{line}\n")));
    assert_eq!(asked(Role::Collect, &at).await, Err(line.to_owned()));
    engines.looked(Err::<(), _>("\u{1f980}".repeat(5_000)));
    let cut = format!("collect is not ready: {}", "\u{1f980}".repeat(1_000));
    assert_eq!(asked(Role::Collect, &at).await, Err(cut));

    // At port 0 no socket can listen: the connection is refused, also while other tests take ports.
    let no_role = |at: &str| Err(format!("census is not ready: no role answers at {at}"));
    let closed = "127.0.0.1:0";
    assert_eq!(asked(Role::Census, closed).await, no_role(closed));
    let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = other.local_addr().unwrap().to_string();
    for says in [
        Some("SSH-2.0-other\r\n"),
        Some("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n"),
        Some("HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nHello\n"),
        Some("HTTP/1.1 503 Service Unavailable\r\nContent-Length: 5\r\n\r\nBusy\n"),
        None,
    ] {
        let program = async {
            let (mut client, _) = other.accept().await.unwrap();
            head(&mut client).await.unwrap();
            match says {
                Some(says) => client.write_all(says.as_bytes()).await.unwrap(),
                // Only the wait for an answer is left: the clock goes on to its end at once.
                None => tokio::time::pause(),
            }
            std::future::pending::<()>().await
        };
        let said = tokio::select! {
            said = asked(Role::Census, &at) => said,
            () = program => unreachable!("it never ends"),
        };
        assert_eq!(said, no_role(&at), "{says:?}");
    }
}

// Property: a process beside the role asks at the address where it listens, by the loopback address when that is every
// address; the wrapper, whose commands run in another container, asks at the name of the service. Source of truth:
// docs/spec/deploy.md#ready; the ports of its table of services.
#[test]
fn where_health_asks() {
    let at = |text: &str, of_wrapper| {
        let addr = listen_addr(Some(text), CENSUS_PORT).unwrap();
        role_at(Role::Census, addr, of_wrapper)
    };
    assert_eq!(at("0.0.0.0:9465", false), "127.0.0.1:9465");
    assert_eq!(at("[::]:9465", false), "[::1]:9465");
    assert_eq!(at("127.0.0.2:19465", false), "127.0.0.2:19465");
    assert_eq!(at("0.0.0.0:9465", true), "census:9465");
}

/// A listener on a port of its own on 127.0.0.1, for `beside`.
fn loopback() -> (std::net::TcpListener, SocketAddr) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    (listener, addr)
}

/// `run` as a role whose port is open from its start, on `listener`.
fn beside(listener: std::net::TcpListener, role: Role, run: impl FnOnce(Handles) -> u8) -> u8 {
    let addr = listener.local_addr().unwrap();
    super::beside(role, addr, |handles, port| {
        port.listener.send(listener).unwrap();
        run(handles)
    })
}

/// A scrape from the thread of the role, which has no runtime: the body of a 200 answer.
fn scrape(addr: SocketAddr) -> String {
    let (status, body) = ask(addr, "/metrics");
    assert_eq!(status, 200, "{body}");
    body
}

/// `get` from a thread with no runtime.
fn ask(addr: SocketAddr, path: &str) -> (u16, String) {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(addr).unwrap();
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
        .unwrap();
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw);
    answer(&raw)
}

/// The value of the sample `name` (with its labels) in a scrape: an `f64`, or a `u64` for a count compared exactly.
fn sample<T>(body: &str, name: &str) -> Option<T>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Debug,
{
    body.lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(' '))
        .map(|v| v.parse().unwrap())
}

// Property: a count into each handle that `serving` passes to the role shows in a scrape of `/metrics` of the same
// process, with the value the role wrote, and its look at the engines in `/readyz`. The handles are taken apart with no `..`, so a new handle that this test
// does not count into stops the build of the test.
// Source of truth: the values written here by hand; the OpenMetrics text format (a counter is sampled as `_total`, a
// histogram as `_count` and `_sum`); the names of docs/spec/flow.md#metrics.
#[test]
fn handles_reach_the_role() {
    use bigbrotr_census::metrics::{CensusMetrics, RelaysLabel};
    use bigbrotr_core::Method;
    use bigbrotr_core::doc::{Health, RelayState, VerdictState};
    use bigbrotr_core::permit::{Pool, PoolKind};
    use bigbrotr_net::metrics::{AnswerLabel, MethodLabel, NetMetrics, StateLabel};
    use bigbrotr_store::metrics::{LaneLabel, StepLabel, StoreMetrics, TableLabel};
    use bigbrotr_store::writer::Lane;

    use crate::alerts::metrics::AlertMetrics;
    use crate::collect::metrics::AdmitMetrics;
    use crate::metrics::{
        CollectMetrics, Handles, OutOfLive, OutOfLiveLabel, SpotKind, SpotLabel, SpotResult,
    };

    let (listener, addr) = loopback();
    let code = beside(listener, Role::Collect, move |handles: Handles| {
        let Handles {
            core,
            net,
            store,
            collect,
            admission,
            census,
            serve,
            alerts,
            lag,
        } = handles;
        // The core handle is set by a pool only.
        let pool = Pool::with_metrics(41, 42, 43, &core);
        let _held = pool.try_take(PoolKind::Message, 40).unwrap();
        let NetMetrics {
            requests,
            connections_opened,
            refused,
            hosts_paused,
            read_pause_seconds,
            live_pause_ends,
            received,
            sockets,
        } = net;
        requests.inc_by(11);
        connections_opened.inc_by(12);
        refused
            .get_or_create(&AnswerLabel {
                answer: "429".into(),
            })
            .inc_by(13);
        hosts_paused.set(14);
        read_pause_seconds.inc_by(1.25);
        live_pause_ends.inc_by(15);
        received
            .get_or_create(&MethodLabel::of(Method::Neg))
            .inc_by(16);
        sockets
            .get_or_create(&StateLabel {
                state: "connected".into(),
            })
            .set(17);
        let StoreMetrics {
            chain_seconds,
            epoch_rows_total,
            governor_credit_ratio,
            parts_max,
            merge_pool_ratio,
            inserts_delayed_total,
            inserts_rejected_total,
            wanted_ids,
            days_marked,
            cold_bytes,
            disk_free_ratio,
            disk_free_min_bytes,
            epoch_commit_limit_seconds,
            unsynced_bytes,
            dedupe_entries,
            refusals: _, // the client of the store is its one writer
            engines,
        } = store;
        let events = TableLabel {
            table: "events".into(),
        };
        chain_seconds
            .get_or_create(&StepLabel {
                lane: "live".into(),
                step: "events".into(),
            })
            .observe(0.25);
        epoch_rows_total.get_or_create(&events).inc_by(21);
        governor_credit_ratio.set(0.5);
        parts_max.get_or_create(&events).set(23);
        merge_pool_ratio.set(0.125);
        inserts_delayed_total.inc_by(24);
        inserts_rejected_total.inc_by(25);
        wanted_ids.set(26);
        days_marked.set(27);
        cold_bytes.set(28);
        disk_free_ratio.set(0.75);
        disk_free_min_bytes.set(29);
        epoch_commit_limit_seconds
            .get_or_create(&LaneLabel::of(Lane::Bulk))
            .set(7.5);
        unsynced_bytes.set(47);
        dedupe_entries.set(30);
        let CollectMetrics {
            live_lag_seconds,
            relays_without_live,
            dedupe_hit_ratio,
            spot_checks,
        } = collect;
        live_lag_seconds.set(1.5);
        spot_checks
            .get_or_create(&SpotLabel {
                kind: SpotKind::Walk,
                result: SpotResult::Failed,
            })
            .inc_by(31);
        let of = OutOfLiveLabel {
            reason: OutOfLive::Blocked,
        };
        relays_without_live.get_or_create(&of).set(32);
        dedupe_hit_ratio.set(0.375);
        let AdmitMetrics {
            admitted: _, // `count` below is its one writer
            known_queue,
            unserved_ids,
            repeated_bytes,
        } = admission.clone();
        admission.count("bad_sig", 35);
        known_queue.set(36);
        unserved_ids.inc_by(37);
        repeated_bytes.inc_by(46);
        let CensusMetrics {
            relays,
            last_round_timestamp_seconds,
            clock_offset_seconds,
            canary_ok,
            discover_capped,
            discover_host_capped,
            discover_waits,
        } = census;
        let AlertMetrics {
            verdict,
            last_backup,
            firing,
            notify_failed,
            heartbeat_sent,
        } = alerts;
        verdict.set(VerdictState::Fail);
        last_backup.set(1_815_000_000);
        firing.set(&["RoleDown"]);
        notify_failed.inc_by(38);
        heartbeat_sent.inc_by(39);
        lag.set(crate::maintain::lag::STATS, Some(40_500));
        serve.tail_lag(Lane::Bulk, 45.25);
        relays
            .get_or_create(&RelaysLabel::new(RelayState::Active, Health::Down))
            .set(33);
        last_round_timestamp_seconds.set(34);
        clock_offset_seconds.get_or_create(&[]).set(-44);
        canary_ok.set(1);
        discover_capped.inc_by(41);
        discover_host_capped.inc_by(43);
        discover_waits.inc_by(49);
        engines.looked(Ok(()));
        assert_eq!(ask(addr, "/readyz"), (200, "ready\n".to_owned()));
        let body = scrape(addr);
        for (name, value) in [
            ("bb_permits_bytes{pool=\"message\"}", 40.0),
            ("bb_permits_capacity_bytes{pool=\"history\"}", 42.0),
            ("bb_net_requests_total", 11.0),
            ("bb_net_connections_opened_total", 12.0),
            ("bb_net_refused_total{answer=\"429\"}", 13.0),
            ("bb_net_hosts_paused", 14.0),
            ("bb_net_read_pause_seconds_total", 1.25),
            ("bb_net_live_pause_ends_total", 15.0),
            ("bb_net_received_bytes_total{method=\"neg\"}", 16.0),
            ("bb_net_sockets{state=\"connected\"}", 17.0),
            ("bb_store_epoch_commit_limit_seconds{lane=\"bulk\"}", 7.5),
            ("bb_store_unsynced_bytes", 47.0),
            ("bb_store_dedupe_entries", 30.0),
            ("bb_store_statements_refused_total", 0.0),
            (
                "bb_store_chain_seconds_count{lane=\"live\",step=\"events\"}",
                1.0,
            ),
            (
                "bb_store_chain_seconds_sum{lane=\"live\",step=\"events\"}",
                0.25,
            ),
            ("bb_store_epoch_rows_total{table=\"events\"}", 21.0),
            ("bb_store_governor_credit_ratio", 0.5),
            ("bb_store_parts_max{table=\"events\"}", 23.0),
            ("bb_store_merge_pool_ratio", 0.125),
            ("bb_store_inserts_delayed_total", 24.0),
            ("bb_store_inserts_rejected_total", 25.0),
            ("bb_store_wanted_ids", 26.0),
            ("bb_store_days_marked", 27.0),
            ("bb_store_cold_bytes", 28.0),
            ("bb_store_disk_free_ratio", 0.75),
            ("bb_store_disk_free_min_bytes", 29.0),
            ("bb_collect_live_lag_seconds", 1.5),
            (
                "bb_collect_spot_checks_total{kind=\"walk\",result=\"failed\"}",
                31.0,
            ),
            ("bb_collect_relays_without_live{reason=\"blocked\"}", 32.0),
            ("bb_collect_dedupe_hit_ratio", 0.375),
            ("bb_collect_admitted_total{result=\"bad_sig\"}", 35.0),
            ("bb_collect_known_queue", 36.0),
            ("bb_collect_unserved_ids_total", 37.0),
            ("bb_collect_repeated_body_bytes_total", 46.0),
            ("bb_census_relays{state=\"active\",health=\"down\"}", 33.0),
            ("bb_census_last_round_timestamp_seconds", 34.0),
            ("bb_census_canary_ok", 1.0),
            ("bb_census_clock_offset_seconds", -44.0),
            ("bb_census_discover_capped_total", 41.0),
            ("bb_census_discover_host_capped_total", 43.0),
            ("bb_census_discover_waits_total", 49.0),
            ("bb_jobs_alerts_firing{alert=\"RoleDown\"}", 1.0),
            ("bb_jobs_alerts_firing{alert=\"BackupLate\"}", 0.0),
            ("bb_verdict{state=\"fail\"}", 1.0),
            ("bb_verdict{state=\"ok\"}", 0.0),
            ("bb_verdict{state=\"warn\"}", 0.0),
            ("bb_verdict{state=\"starting\"}", 0.0),
            ("bb_verdict{state=\"unknown\"}", 0.0),
            (
                "bb_jobs_backup_last_success_timestamp_seconds",
                1_815_000_000.0,
            ),
            ("bb_jobs_notify_failed_total", 38.0),
            ("bb_jobs_heartbeat_sent_total", 39.0),
            ("bb_jobs_lag_seconds{job=\"stats\"}", 40.5),
            ("bb_serve_tail_lag_seconds{lane=\"bulk\"}", 45.25),
        ] {
            assert_eq!(sample(&body, name), Some(value), "{name}: {body}");
        }
        7
    });
    assert_eq!(code, 7);
    // The endpoints stop with the role: the port is closed.
    assert!(std::net::TcpStream::connect(addr).is_err());
}

// Property: a pool built with the `core` handle that `serving` passes to the role shows on `/metrics`: no pool before
// it is built, then the capacity of each pool as given to the constructor (history: its cap), the bytes of a live
// take of 1,000 while the permit is held, and 0 for every pool after the drop. The scrape is the one way the
// load test reads the pools (docs/spec/flow.md#idle-pools); a pool label is one of three fixed words.
// Source of truth: the sizes and the take written here by hand; docs/spec/flow.md#metrics (row "permits").
#[test]
fn permit_gauges_served() {
    use bigbrotr_core::permit::{Pool, PoolKind};

    const POOLS: [(&str, u64); 3] = [("live", 4_096), ("history", 8_192), ("message", 2_048)];
    let bytes = |pool: &str| format!("bb_permits_bytes{{pool=\"{pool}\"}}");
    let capacity = |pool: &str| format!("bb_permits_capacity_bytes{{pool=\"{pool}\"}}");
    let (listener, addr) = loopback();
    let code = beside(listener, Role::Collect, move |handles| {
        let before = scrape(addr);
        assert!(!before.contains("bb_permits_bytes{"), "{before}");
        let pool = Pool::with_metrics(4_096, 8_192, 2_048, &handles.core);
        let permit = pool.try_take(PoolKind::Live, 1_000).unwrap();
        let body = scrape(addr);
        for (name, size) in POOLS {
            assert_eq!(sample(&body, &capacity(name)), Some(size), "{body}");
            let held = if name == "live" { 1_000 } else { 0 };
            assert_eq!(sample(&body, &bytes(name)), Some(held), "{body}");
        }
        assert!(
            body.contains("\nbb_permits_bytes{pool=\"live\"} 1000\n"),
            "{body}"
        );
        let pools = body
            .lines()
            .filter(|l| l.starts_with("bb_permits_"))
            .count();
        assert_eq!(pools, 6, "{body}");
        drop(permit);
        let body = scrape(addr);
        for (name, size) in POOLS {
            assert_eq!(sample(&body, &bytes(name)), Some(0_u64), "{body}");
            assert_eq!(sample(&body, &capacity(name)), Some(size), "{body}");
        }
        0
    });
    assert_eq!(code, 0);
}

// Property: a scrape at the first instant of the role, before the thread of the endpoints may run, is answered; a
// scrape that starts while four threads are in their counting loops is answered and reads every count made before
// it starts; the scrape after the counts reads every count.
// Source of truth: the counts written here by hand (4 x 250,000 before a barrier, one more by each thread after it,
// then the counts each thread returns). The role scrapes only after every thread reports its count after the
// barrier, and from there a thread only counts until the stop flag, which the role raises after the answer.
// Whether a count falls inside the encoding itself is up to the scheduler, and no assertion depends on it. The port
// is bound before the role starts, so a connect waits in the listen queue of the kernel.
#[test]
fn scrape_during_start() {
    use std::sync::Barrier;
    use std::sync::atomic::AtomicUsize;

    /// Raises the stop flag when dropped, so a scrape that panics does not leave the counters in their loops.
    struct Stop(Arc<AtomicBool>);
    impl Drop for Stop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    const NAME: &str = "bb_net_requests_total";
    let (listener, addr) = loopback();
    let code = beside(listener, Role::Collect, move |handles| {
        assert_eq!(sample(&scrape(addr), NAME), Some(0_u64));
        let counted = Arc::new(Barrier::new(5));
        let inside = Arc::new(AtomicUsize::new(0));
        let stop = Stop(Arc::new(AtomicBool::new(false)));
        let counters: Vec<_> = (0..4)
            .map(|_| {
                let requests = handles.net.requests.clone();
                let (counted, inside, stop) = (
                    Arc::clone(&counted),
                    Arc::clone(&inside),
                    Arc::clone(&stop.0),
                );
                std::thread::spawn(move || {
                    for _ in 0..250_000 {
                        requests.inc();
                    }
                    counted.wait();
                    requests.inc();
                    inside.fetch_add(1, Ordering::SeqCst);
                    let mut more = 1_u64;
                    while !stop.load(Ordering::SeqCst) {
                        requests.inc();
                        more += 1;
                    }
                    more
                })
            })
            .collect();
        counted.wait();
        while inside.load(Ordering::SeqCst) < 4 {
            std::thread::yield_now();
        }
        let during: u64 = sample(&scrape(addr), NAME).unwrap();
        drop(stop);
        let more: u64 = counters.into_iter().map(|c| c.join().unwrap()).sum();
        let total = 1_000_000 + more;
        assert!((1_000_004..=total).contains(&during), "{during} of {total}");
        assert_eq!(sample(&scrape(addr), NAME), Some(total));
        0
    });
    assert_eq!(code, 0);
}

// Property: a role sees only its own registry: two roles in one process, each with its endpoints, count apart, and
// handles from a registry that no endpoint serves show in neither scrape.
// Source of truth: the counts written here by hand; docs/spec/code.md#metrics ("No global state; parallel tests do
// not mix metrics").
#[test]
fn roles_do_not_mix() {
    let (outer, outer_addr) = loopback();
    let (inner, inner_addr) = loopback();
    let code = beside(outer, Role::Collect, move |outer_handles| {
        outer_handles.net.requests.inc_by(1);
        let (_, stray) = crate::metrics::registry();
        stray.net.requests.inc_by(100);
        stray.store.wanted_ids.set(100);
        beside(inner, Role::Collect, move |inner_handles| {
            inner_handles.net.requests.inc_by(2);
            for (addr, requests) in [(outer_addr, 1.0), (inner_addr, 2.0)] {
                let body = scrape(addr);
                assert_eq!(sample(&body, "bb_net_requests_total"), Some(requests));
                assert_eq!(sample(&body, "bb_store_wanted_ids"), Some(0.0));
            }
            0
        })
    });
    assert_eq!(code, 0);
}
