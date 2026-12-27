//! The endpoints of a role (docs/spec/deploy.md#monitoring): `/metrics`, `/healthz` and `/readyz` on a port of their
//! own, one small HTTP/1.1 server with one request per connection. It runs on a thread of its own beside the role, so
//! it answers during the start and the clean stop of the role: the census opens its port once it has its lock
//! (docs/spec/census.md#life-cycle). It never echoes a byte of a request.
//!
//! The listen address is `BIGBROTR_METRICS_LISTEN`, default `0.0.0.0:<port of the role>`: in Compose that is the
//! address of the container on its internal network, never published on the host.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::doc::ProblemType;
use bigbrotr_store::engines::LastLook;
use bigbrotr_store::governor::Every;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Request, StatusCode};
use prometheus_client::registry::Registry;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, oneshot};
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::cli::{Class, Failure, Out, Role};

use super::Handles;
use crate::waits;

/// The metrics ports of the roles (docs/spec/deploy.md, the table of services). Above 1023: a role binds them with no
/// capability.
pub(crate) const COLLECT_PORT: u16 = 9464;
pub(crate) const CENSUS_PORT: u16 = 9465;
pub(crate) const SERVE_PORT: u16 = 9466;
pub(crate) const MAINTAIN_PORT: u16 = 9467;
const LISTEN: &str = "BIGBROTR_METRICS_LISTEN";
/// A request head over this many bytes gets 431 and the connection ends.
const HEAD_MAX: usize = 8 * 1024;
/// After the answer, the bytes of a request that are read and dropped before the close.
const DRAIN_MAX: u64 = 64 * 1024;
/// A client that has not sent its whole head in this time, or does not take the answer, loses its connection.
const CLIENT_WAIT: Duration = Duration::from_secs(5);
/// Connections served at once; one more is closed at once, unanswered.
const CONNECTIONS: usize = 32;
/// The longest line of a role that `health` reads, and the characters of a reason that fit in it, of 4 bytes at most.
const LINE_MAX: usize = 4 * 1024;
const REASON_MAX: usize = 1_000;
/// The line of `/readyz` when the role is ready.
const READY: &str = "ready";
/// At the stop, the connections in flight get this long to end.
const STOP_WAIT: Duration = Duration::from_secs(2);

/// The port of the endpoints of a role, which nothing has bound yet.
pub(crate) struct Port {
    addr: SocketAddr,
    listener: oneshot::Sender<std::net::TcpListener>,
}

impl Port {
    /// Binds the port, and the endpoints answer from here on. One that cannot be bound is said on `out`: the role ends
    /// with this exit code.
    pub(crate) fn open(self, out: &Out) -> Result<(), u8> {
        let addr = self.addr;
        let listener = std::net::TcpListener::bind(addr).and_then(|l| {
            l.set_nonblocking(true)?;
            Ok(l)
        });
        let listener = listener.map_err(|e| {
            Failure::new(
                Class::Runtime,
                ProblemType::Internal,
                format!("the metrics port {addr} cannot be bound"),
                e.to_string(),
                vec![format!("set {LISTEN} to a free address and port")],
            )
            .print(out)
        })?;
        if let Ok(local) = listener.local_addr() {
            tracing::info!(addr = %local, "metrics endpoints listen");
        }
        // With no thread to take it the role runs without its endpoints: the log has the reason.
        let _ = self.listener.send(listener);
        Ok(())
    }
}

/// Runs `run`, the role `role`, with the endpoints on the port of the role beside it, and stops them after it. The
/// role gets the handles of the registry that `/metrics` serves, and `/readyz` gives its last look at its engines.
/// A listen address that cannot be read exits 2 and one that cannot be bound exits 1, before the role starts: a scrape
/// during the start is answered.
pub(crate) fn serving(role: Role, out: &Out, run: impl FnOnce(Handles) -> u8) -> u8 {
    with_port(role, out, |handles, port| match port.open(out) {
        Ok(()) => run(handles),
        Err(code) => code,
    })
}

/// `serving` for a role that opens its port itself, once it holds what a second process of the role must not touch. Its
/// waits for ClickHouse are told from the start.
pub(crate) fn with_port(role: Role, out: &Out, run: impl FnOnce(Handles, Port) -> u8) -> u8 {
    match listen_addr(std::env::var(LISTEN).ok().as_deref(), port(role)) {
        Some(addr) => beside(role, addr, run),
        None => no_address(role).print(out),
    }
}

/// `run` with the thread of the endpoints of `role` beside it: it tells the waits of the role from the start, and
/// answers on the listener that the role gives it with its `Port` at `addr`.
fn beside(role: Role, addr: SocketAddr, run: impl FnOnce(Handles, Port) -> u8) -> u8 {
    let (registry, handles) = super::registry();
    let state = State {
        registry,
        role,
        engines: handles.store.engines.clone(),
    };
    let (stop, mut stopped) = oneshot::channel();
    let (listener, opened) = oneshot::channel();
    // A role with no login says so itself.
    let (postgres, refusals) = (crate::postgres_url().ok(), handles.store.refusals.clone());
    let server = std::thread::Builder::new()
        .name("endpoints".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            match runtime {
                Ok(rt) => rt.block_on(async move {
                    if let Some(postgres) = postgres {
                        tokio::spawn(async move {
                            waits::tell(role.name(), refusals, &postgres, Every::new()).await;
                        });
                    }
                    let listener = tokio::select! {
                        Ok(listener) = opened => listener,
                        _ = &mut stopped => return,
                    };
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
    let code = run(handles, Port { addr, listener });
    let _ = stop.send(());
    if let Some(thread) = server {
        let _ = thread.join();
    }
    code
}

/// `bigbrotr health <role>`: exit 0 when the role says on its port that it is ready; 1 with one line on stderr when it
/// says why it is not, or when no role answers there. One try, with no login and no engine: Compose runs it again.
pub(crate) fn health(role: Role, out: &Out) -> u8 {
    let Some(addr) = listen_addr(std::env::var(LISTEN).ok().as_deref(), port(role)) else {
        return no_address(role).print(out);
    };
    let at = role_at(role, addr, crate::caller::is_wrapper());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let said = match runtime {
        Ok(runtime) => runtime.block_on(asked(role, &at)),
        Err(e) => Err(e.to_string()),
    };
    match said {
        Ok(()) => 0,
        Err(line) => {
            out.line(&line);
            1
        }
    }
}

/// Where `role` listens for a process beside it, which `addr` tells; the wrapper runs this command in another
/// container, where the role has the name of its service.
fn role_at(role: Role, addr: SocketAddr, of_wrapper: bool) -> String {
    let (ip, port) = (addr.ip(), addr.port());
    match ip {
        _ if of_wrapper => format!("{}:{port}", role.name()),
        IpAddr::V4(ip) if ip.is_unspecified() => format!("{}:{port}", Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => format!("[{}]:{port}", Ipv6Addr::LOCALHOST),
        _ => addr.to_string(),
    }
}

/// The line of `/readyz` when `role` is not ready.
fn not_ready(role: Role, why: &str) -> String {
    format!("{} is not ready: {why}", role.name())
}

/// The answer of `/readyz` at `at`: ready, or the line that says why not.
async fn asked(role: Role, at: &str) -> Result<(), String> {
    let not = |why: &str| Err(not_ready(role, why));
    let ask = async {
        let request = Request::get(format!("http://{at}/readyz")).body(Full::default());
        let client = crate::https::client().map_err(Some)?;
        let answer = client.request(request.map_err(|e| Some(e.to_string()))?);
        let answer = answer.await.map_err(|_| None)?;
        let status = answer.status();
        let body = Limited::new(answer.into_body(), LINE_MAX).collect().await;
        let body = body.map_err(|_| None)?.to_bytes();
        let body = String::from_utf8_lossy(&body);
        let line = body.lines().next().unwrap_or_default();
        // Another program on the port can answer 200 to every path, and its text is not for this terminal.
        match status {
            StatusCode::OK if line == READY => Ok::<_, Option<String>>(Ok(())),
            StatusCode::SERVICE_UNAVAILABLE if line.starts_with(&not_ready(role, "")) => {
                Ok(Err(line.to_owned()))
            }
            _ => Err(None),
        }
    };
    match timeout(CLIENT_WAIT, ask).await {
        Ok(Ok(said)) => said,
        Ok(Err(Some(why))) => not(&why),
        Ok(Err(None)) | Err(_) => not(&format!("no role answers at {at}")),
    }
}

fn no_address(role: Role) -> Failure {
    Failure::usage(
        format!("{LISTEN} is not an address and port"),
        format!("{LISTEN} takes the form 0.0.0.0:{}", port(role)),
        vec![format!("unset {LISTEN}")],
    )
}

/// The metrics port of a role.
fn port(role: Role) -> u16 {
    match role {
        Role::Collect => COLLECT_PORT,
        Role::Census => CENSUS_PORT,
        Role::Maintain => MAINTAIN_PORT,
        Role::Serve => SERVE_PORT,
    }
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
    role: Role,
    engines: LastLook,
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
        Ok(Ok(head)) => route(&head, state),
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

fn route(head: &Head, state: &State) -> Answer {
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
        "/readyz" => match state.engines.answer() {
            Ok(()) => Answer::text(200, READY),
            Err(why) => {
                let why: String = why.chars().take(REASON_MAX).collect();
                Answer::text(503, &not_ready(state.role, &why))
            }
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

#[cfg(test)]
#[path = "../../tests/metrics/serve.rs"]
mod tests;
