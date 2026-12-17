//! The endpoints of a role (docs/spec/deploy.md#monitoring): `/metrics`, `/healthz` and `/readyz` on a port of their
//! own, one small HTTP/1.1 server with one request per connection. It runs on a thread of its own beside the role, so
//! it answers during the start and the clean stop of the role. It never echoes a byte of a request.
//!
//! The listen address is `BIGBROTR_METRICS_LISTEN`, default `0.0.0.0:<port of the role>`: in Compose that is the
//! address of the container on its internal network, never published on the host.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::ProblemDoc;
use bigbrotr_store::Store;
use prometheus_client::registry::Registry;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, Semaphore, oneshot};
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::cli::Out;
use crate::render::thousands;

use super::Handles;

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

/// Runs `role` with the endpoints on `port` beside it, and stops them after it. The role gets the handles of the
/// registry that `/metrics` serves. A listen address that cannot be read exits 2 and one that cannot be bound exits 1,
/// before the role starts.
pub(crate) fn serving(port: u16, out: &Out, role: impl FnOnce(Handles) -> u8) -> u8 {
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
    beside(listener, Readiness::from_env(), role)
}

/// Serves the endpoints on `listener` on a thread of their own while `role` runs, with the handles of the served
/// registry. The port is bound before the role starts, so a scrape during the start waits in the listen queue and
/// is answered.
fn beside(
    listener: std::net::TcpListener,
    ready: Readiness,
    role: impl FnOnce(Handles) -> u8,
) -> u8 {
    let (registry, handles) = super::registry();
    let state = State { registry, ready };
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
    let code = role(handles);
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
#[path = "../../tests/metrics/serve.rs"]
mod tests;
