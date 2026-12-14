//! The endpoints of a role (docs/spec/deploy.md#monitoring): `/metrics`, `/healthz` and `/readyz` on a port of their
//! own, one small HTTP/1.1 server with one request per connection. It runs on a thread of its own beside the role, so
//! it answers during the start and the clean stop of the role. It never echoes a byte of a request.
//!
//! The listen address is `BIGBROTR_METRICS_LISTEN`, default `0.0.0.0:<port of the role>`: in Compose that is the
//! address of the container on its internal network, never published on the host.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_store::Store;
use prometheus_client::registry::Registry;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, Semaphore, oneshot};
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::cli::Out;
use crate::doc::ProblemDoc;
use crate::render::thousands;

/// The metrics port of collect (docs/spec/deploy.md, the table of services). Above 1023: a role binds it with no
/// capability.
pub(crate) const COLLECT_PORT: u16 = 9464;
const LISTEN: &str = "BIGBROTR_METRICS_LISTEN";
/// A request head over this many bytes gets 431 and the connection ends.
const HEAD_MAX: usize = 8 * 1024;
/// After the answer, the bytes of a request that are read and dropped before the close.
const DRAIN_MAX: u64 = 64 * 1024;
/// A client that has not sent its whole head in this time, or does not take the answer, loses its connection.
const CLIENT_WAIT: Duration = Duration::from_secs(5);
/// Connections served at once; one more is closed at once, unanswered.
const CONNECTIONS: usize = 32;
/// A readiness check that waits on an engine longer than this is "not ready".
const CHECK_WAIT: Duration = Duration::from_secs(5);
/// At the stop, the connections in flight get this long to end.
const STOP_WAIT: Duration = Duration::from_secs(2);
/// The oldest W that is still ready, as an age in milliseconds (docs/spec/collect.md#start-stop-crash).
const READY_MS: i64 = 30_000;

/// Runs `role` with the endpoints on `port` beside it, and stops them after it. A listen address that cannot be read
/// exits 2 and one that cannot be bound exits 1, before the role starts.
pub(crate) fn serving(port: u16, out: &Out, role: impl FnOnce() -> u8) -> u8 {
    let text = std::env::var(LISTEN).ok();
    let Some(addr) = listen_addr(text.as_deref(), port) else {
        return out.problem(
            &ProblemDoc::new(
                "usage",
                format!("{LISTEN} is not an address and port"),
                400,
                format!("{LISTEN} takes the form 0.0.0.0:{port}"),
                vec![format!("unset {LISTEN}")],
            ),
            2,
        );
    };
    let listener = match std::net::TcpListener::bind(addr).and_then(|l| {
        l.set_nonblocking(true)?;
        Ok(l)
    }) {
        Ok(l) => l,
        Err(e) => {
            return out.problem(
                &ProblemDoc::new(
                    "internal",
                    format!("the metrics port {addr} cannot be bound"),
                    500,
                    e.to_string(),
                    vec![format!("set {LISTEN} to a free address and port")],
                ),
                1,
            );
        }
    };
    if let Ok(local) = listener.local_addr() {
        tracing::info!(addr = %local, "metrics endpoints listen");
    }
    let state = State {
        registry: super::registry().0,
        ready: Readiness::from_env(),
    };
    let (stop, stopped) = oneshot::channel();
    let server = std::thread::Builder::new()
        .name("endpoints".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            match runtime {
                Ok(rt) => rt.block_on(async move {
                    match TcpListener::from_std(listener) {
                        Ok(l) => serve(l, state, stopped).await,
                        Err(e) => tracing::error!(error = %e, "the metrics endpoints do not start"),
                    }
                }),
                Err(e) => tracing::error!(error = %e, "the metrics endpoints do not start"),
            }
        });
    let server = server
        .inspect_err(|e| tracing::error!(error = %e, "the metrics endpoints do not start"))
        .ok();
    let code = role();
    let _ = stop.send(());
    if let Some(thread) = server {
        let _ = thread.join();
    }
    code
}

/// The address of `BIGBROTR_METRICS_LISTEN`, or every address of the container on `port`.
fn listen_addr(text: Option<&str>, port: u16) -> Option<SocketAddr> {
    match text {
        None => Some(SocketAddr::from(([0, 0, 0, 0], port))),
        Some(t) => t.parse().ok(),
    }
}

/// What the endpoints read.
struct State {
    registry: Registry,
    ready: Readiness,
}

/// Serves until `stop`, then closes the port and gives each connection in flight `STOP_WAIT` to end.
async fn serve(listener: TcpListener, state: State, mut stop: oneshot::Receiver<()>) {
    let state = Arc::new(state);
    let slots = Arc::new(Semaphore::new(CONNECTIONS));
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            _ = &mut stop => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => match Arc::clone(&slots).try_acquire_owned() {
                    Ok(slot) => {
                        let state = Arc::clone(&state);
                        tasks.spawn(async move {
                            connection(stream, &state).await;
                            drop(slot);
                        });
                    }
                    // Over the cap: closed unanswered, so a flood holds no more than `CONNECTIONS` tasks.
                    Err(_) => drop(stream),
                },
                // Out of file descriptors, for one: the next accept may work once a connection ends.
                Err(e) => {
                    tracing::warn!(error = %e, "the metrics port does not accept");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            },
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
        }
    }
    drop(listener);
    let _ = timeout(STOP_WAIT, async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
}

/// One request, one answer, then the connection ends.
async fn connection(mut stream: TcpStream, state: &State) {
    let answer = match timeout(CLIENT_WAIT, head(&mut stream)).await {
        Ok(Ok(head)) => route(&head, state).await,
        Ok(Err(Bad::TooLarge)) => Answer::text(431, "request head over 8 KiB"),
        Ok(Err(Bad::Form)) => Answer::text(400, "not an HTTP/1 request"),
        // The client went away, or is too slow: no answer.
        Ok(Err(Bad::Closed)) | Err(_) => return,
    };
    let _ = timeout(CLIENT_WAIT, async {
        stream.write_all(&answer.bytes()).await?;
        stream.shutdown().await?;
        // A close with unread bytes sends a reset, which can make the client drop the answer (a head over 8 KiB
        // still on its way): read the rest, at most `DRAIN_MAX` bytes, until the client closes.
        let mut rest = (&mut stream).take(DRAIN_MAX);
        tokio::io::copy(&mut rest, &mut tokio::io::sink()).await
    })
    .await;
}

#[derive(Debug, PartialEq, Eq)]
enum Bad {
    TooLarge,
    Form,
    Closed,
}

/// The request line of a request, read up to the blank line that ends the head.
#[derive(Debug, PartialEq, Eq)]
struct Head {
    method: String,
    path: String,
}

async fn head(stream: &mut TcpStream) -> Result<Head, Bad> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 1024];
    loop {
        let n = stream.read(&mut chunk).await.map_err(|_| Bad::Closed)?;
        if n == 0 {
            return Err(Bad::Closed);
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            return parse(&buf[..end]);
        }
        if buf.len() > HEAD_MAX {
            return Err(Bad::TooLarge);
        }
    }
}

fn parse(head: &[u8]) -> Result<Head, Bad> {
    let line = head.split(|&b| b == b'\n').next().unwrap_or_default();
    let line = std::str::from_utf8(line).map_err(|_| Bad::Form)?.trim_end();
    let mut words = line.split(' ');
    match (words.next(), words.next(), words.next(), words.next()) {
        (Some(method), Some(target), Some(version), None) if version.starts_with("HTTP/1.") => {
            Ok(Head {
                method: method.to_owned(),
                path: target.split('?').next().unwrap_or_default().to_owned(),
            })
        }
        _ => Err(Bad::Form),
    }
}

async fn route(head: &Head, state: &State) -> Answer {
    if head.method != "GET" {
        return Answer::text(405, "only GET");
    }
    match head.path.as_str() {
        "/metrics" => {
            let mut body = String::new();
            match prometheus_client::encoding::text::encode(&mut body, &state.registry) {
                Ok(()) => Answer {
                    status: 200,
                    kind: "application/openmetrics-text; version=1.0.0; charset=utf-8",
                    body,
                },
                Err(_) => Answer::text(500, "the metrics cannot be written"),
            }
        }
        "/healthz" => Answer::text(200, "alive"),
        "/readyz" => match state.ready.check().await {
            Ok(()) => Answer::text(200, "ready"),
            Err(why) => Answer::text(503, &why),
        },
        _ => Answer::text(404, "the paths: /metrics, /healthz, /readyz"),
    }
}

struct Answer {
    status: u16,
    kind: &'static str,
    body: String,
}

impl Answer {
    fn text(status: u16, line: &str) -> Answer {
        Answer {
            status,
            kind: "text/plain; charset=utf-8",
            body: format!("{line}\n"),
        }
    }

    fn bytes(&self) -> Vec<u8> {
        let reason = match self.status {
            200 => "OK",
            400 => "Bad Request",
            404 => "Not Found",
            405 => "Method Not Allowed",
            431 => "Request Header Fields Too Large",
            503 => "Service Unavailable",
            _ => "Internal Server Error",
        };
        format!(
            "HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            self.status,
            self.kind,
            self.body.len(),
            self.body
        )
        .into_bytes()
    }
}

/// The readiness of collect: both engines answer and W, the time up to which the last acknowledged epoch holds every
/// live row, is at most 30 s old (docs/spec/collect.md#start-stop-crash, "Ready"). W is a time of the clock of this
/// process: the admission stage moves it every 500 ms, also with no event.
struct Readiness {
    /// The engine URLs, or the line that says which is not set.
    urls: Result<(String, String), String>,
    /// One check at a time: a flood of requests opens no more than one pair of engine connections.
    one: Mutex<()>,
}

impl Readiness {
    fn from_env() -> Readiness {
        let get = |name: &str| std::env::var(name).map_err(|_| format!("{name} not set"));
        Readiness::new(
            get("BIGBROTR_CLICKHOUSE_URL").and_then(|ch| Ok((ch, get("BIGBROTR_POSTGRES_URL")?))),
        )
    }

    fn new(urls: Result<(String, String), String>) -> Readiness {
        Readiness {
            urls,
            one: Mutex::new(()),
        }
    }

    /// Each check connects anew: an engine that went away and came back is seen at the next check.
    async fn check(&self) -> Result<(), String> {
        let (ch, pg) = self.urls.as_ref().map_err(Clone::clone)?;
        let _one = self.one.lock().await;
        let checked = timeout(CHECK_WAIT, async {
            let store = Store::connect(ch, pg).await.map_err(|e| {
                format!(
                    "collect is not reachable: {}: {e}",
                    crate::store_problem(&e).title
                )
            })?;
            let w_ms = store
                .w_ms()
                .await
                .map_err(|e| format!("collect is not ready: {e}"))?;
            ready(w_ms, now_ms()).map_err(|why| format!("collect is not ready: {why}"))
        })
        .await;
        checked.unwrap_or_else(|_| {
            Err(format!(
                "collect is not ready: an engine does not answer within {} s",
                CHECK_WAIT.as_secs()
            ))
        })
    }
}

/// The rule: ready when W is at most `READY_MS` before `now_ms`, a time of the same clock. `health collect` has the
/// same rule in its own file (lane collect) until it calls this one (#1286).
fn ready(w_ms: Option<i64>, now_ms: i64) -> Result<(), String> {
    let Some(w_ms) = w_ms else {
        return Err("no epoch of collect is acknowledged yet".into());
    };
    let age = now_ms.saturating_sub(w_ms);
    if age <= READY_MS {
        return Ok(());
    }
    Err(format!(
        "W is {} ms old, over {} ms",
        thousands(age.unsigned_abs()),
        thousands(READY_MS.unsigned_abs())
    ))
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use std::sync::atomic::{AtomicBool, Ordering};

    use bigbrotr_store::testkit::TempDb;
    use tokio::task::JoinHandle;

    use super::*;

    /// A server on a port of its own on 127.0.0.1, with the registry of the binary and `ready`.
    async fn server(ready: Readiness) -> (SocketAddr, oneshot::Sender<()>, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = State {
            registry: super::super::registry().0,
            ready,
        };
        let (stop, stopped) = oneshot::channel();
        (addr, stop, tokio::spawn(serve(listener, state, stopped)))
    }

    fn unset() -> Readiness {
        Readiness::new(Err("BIGBROTR_POSTGRES_URL not set".into()))
    }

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

    // Property: `/metrics` gives the OpenMetrics text of the registry with every `bb_bigbrotr_spot_checks_total`
    // series, `/healthz` 200, `/readyz` 503 with the reason, any other path 404 and any other method 405, a query
    // string is no part of the path, and a line that is not HTTP/1 gets 400; each body has exactly `Content-Length`
    // bytes.
    // Source of truth: docs/spec/deploy.md#monitoring (the endpoint table); RFC 9112 (request line, Content-Length);
    // the OpenMetrics text format (ends with `# EOF`).
    #[tokio::test]
    async fn endpoints_answer() {
        let (addr, _stop, _task) = server(unset()).await;
        let (status, body) = get(addr, "/metrics?x=1").await;
        assert_eq!(status, 200);
        for kind in ["need", "have", "walk", "elsewhere", "probe"] {
            for result in ["passed", "failed", "not_checkable"] {
                assert!(
                    body.contains(&format!(
                        "bb_bigbrotr_spot_checks_total{{kind=\"{kind}\",result=\"{result}\"}} 0\n"
                    )),
                    "{body}"
                );
            }
        }
        assert!(body.ends_with("# EOF\n"), "{body}");
        assert_eq!(get(addr, "/healthz").await, (200, "alive\n".into()));
        assert_eq!(
            get(addr, "/readyz").await,
            (503, "BIGBROTR_POSTGRES_URL not set\n".into())
        );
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
        let (addr, _stop, _task) = server(unset()).await;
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
        let (addr, _stop, _task) = server(unset()).await;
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
        let (addr, _stop, _task) = server(unset()).await;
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
        let (addr, _stop, _task) = server(unset()).await;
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
        let (addr, stop, task) = server(unset()).await;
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
    // Source of truth: docs/spec/deploy.md (collect: metrics 9464); Linux binds a port below 1024 only with
    // CAP_NET_BIND_SERVICE, which every role drops (`cap_drop: [ALL]`).
    #[test]
    fn listen_address() {
        assert_eq!(
            listen_addr(None, COLLECT_PORT),
            Some(SocketAddr::from(([0, 0, 0, 0], 9464)))
        );
        assert_eq!(
            listen_addr(Some("127.0.0.1:19464"), COLLECT_PORT),
            Some(SocketAddr::from(([127, 0, 0, 1], 19464)))
        );
        assert_eq!(listen_addr(Some("collect:9464"), COLLECT_PORT), None);
        const { assert!(COLLECT_PORT > 1023) };
    }

    // Property: W 30,000 ms before the clock value is ready, 30,001 ms is not, and the line gives the age; no W is
    // not ready.
    // Source of truth: docs/spec/collect.md#start-stop-crash ("acknowledged in the last 30 s").
    #[test]
    fn old_w_is_not_ready() {
        let now = 1_800_000_000_000;
        assert_eq!(ready(Some(now - 30_000), now), Ok(()));
        assert_eq!(
            ready(Some(now - 30_001), now),
            Err("W is 30,001 ms old, over 30,000 ms".into())
        );
        assert!(ready(None, now).is_err());
    }

    /// A TCP proxy to PostgreSQL that the test turns off (every connection cut, every new one closed) and on.
    struct Proxy {
        addr: SocketAddr,
        up: Arc<AtomicBool>,
        links: Arc<std::sync::Mutex<Vec<JoinHandle<()>>>>,
    }

    impl Proxy {
        async fn to(target: String) -> Proxy {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let up = Arc::new(AtomicBool::new(true));
            let links = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (on, all) = (Arc::clone(&up), Arc::clone(&links));
            tokio::spawn(async move {
                while let Ok((mut client, _)) = listener.accept().await {
                    if !on.load(Ordering::SeqCst) {
                        continue;
                    }
                    let target = target.clone();
                    all.lock().unwrap().push(tokio::spawn(async move {
                        if let Ok(mut server) = TcpStream::connect(target).await {
                            let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                        }
                    }));
                }
            });
            Proxy { addr, up, links }
        }

        fn set(&self, up: bool) {
            self.up.store(up, Ordering::SeqCst);
            if !up {
                for link in self.links.lock().unwrap().drain(..) {
                    link.abort();
                }
            }
        }
    }

    // Property: `/readyz` follows the engine: ready with a W of now; not ready, naming PostgreSQL, while PostgreSQL
    // does not answer; ready again when it is back; not ready with the age when the `batch` row is 31 s old.
    // Source of truth: docs/spec/deploy.md#monitoring (`/readyz`: engines reachable and an epoch acknowledged in the
    // last 30 s; else 503 with the reason); `batch` rows written by this SQL with the clock of PostgreSQL, the clock
    // of this host.
    #[tokio::test]
    async fn readyz_follows_the_engine() {
        let db = TempDb::new().await;
        let ch = std::env::var("BB_TEST_CLICKHOUSE")
            .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".into());
        let pg = std::env::var("BB_TEST_POSTGRES")
            .unwrap_or_else(|_| "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres".into());
        let (login, rest) = pg.split_once('@').unwrap();
        let target = rest.split_once('/').unwrap().0.to_owned();
        let proxy = Proxy::to(target).await;
        let ready = Readiness::new(Ok((
            format!("{}/{}", ch.trim_end_matches('/'), db.name()),
            format!("{login}@{}/{}", proxy.addr, db.name()),
        )));
        let (addr, _stop, _task) = server(ready).await;
        db.postgres()
            .execute(
                "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) VALUES (1, 'collect', now(), 0, 0, 0)",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(get(addr, "/readyz").await, (200, "ready\n".into()));

        proxy.set(false);
        let (status, body) = get(addr, "/readyz").await;
        assert_eq!(status, 503);
        assert!(body.contains("PostgreSQL"), "{body}");
        assert!(!body.contains("bigbrotr:bigbrotr"), "{body}");
        proxy.set(true);
        assert_eq!(get(addr, "/readyz").await, (200, "ready\n".into()));

        db.postgres()
            .execute("UPDATE batch SET w = now() - interval '31 s'", &[])
            .await
            .unwrap();
        let (status, body) = get(addr, "/readyz").await;
        assert_eq!(status, 503);
        assert!(body.starts_with("collect is not ready: W is 31,"), "{body}");
    }
}
