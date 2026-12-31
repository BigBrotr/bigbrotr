//! The one way from the product to its engines in a world. It knows each statement, the role that sent it, and whether the
//! engine answered it: one HTTP request to ClickHouse, one `Execute` or one `Query` to PostgreSQL.

use std::collections::{BTreeSet, HashMap};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::client::conn::http1::SendRequest;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};

type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Engine {
    ClickHouse,
    Postgres,
}

#[derive(Clone, Debug)]
pub(crate) struct Statement {
    pub(crate) role: &'static str,
    pub(crate) engine: Engine,
    pub(crate) text: String,
    pub(crate) sent: Instant,
    /// Until the head of the answer; `None` for PostgreSQL, whose answers are not read, and where none came.
    pub(crate) took: Option<Duration>,
}

impl Statement {
    fn new(role: &'static str, engine: Engine, text: String) -> Statement {
        Statement {
            role,
            engine,
            text,
            sent: Instant::now(),
            took: None,
        }
    }
}

/// What went through the proxies of a world.
#[derive(Default)]
pub(crate) struct Seen {
    pub(crate) statements: Vec<Statement>,
    /// How many times the id of an event of the script is in the rows of the sightings that ClickHouse has taken.
    pub(crate) sighted: HashMap<[u8; 32], usize>,
    pub(crate) cuts: Cuts,
}

/// The statements at which maintain is killed: when the engine has done one, and before maintain knows it.
#[derive(Default)]
pub(crate) struct Cuts {
    /// Each `INSERT` and `DELETE` of ClickHouse that has one of these words, once. A kill at a read leaves what the kill at the
    /// write before it left.
    pub(crate) at: &'static [&'static str],
    /// Those that maintain was killed at, without their digits.
    pub(crate) done: BTreeSet<String>,
    /// Maintain waits for an answer that never comes.
    pub(crate) now: bool,
}

impl Cuts {
    fn falls(&mut self, role: &str, text: &str) -> bool {
        let writes = ["INSERT", "DELETE"]
            .iter()
            .any(|verb| text.starts_with(verb));
        let is_one = writes && role == "maintain" && self.at.iter().any(|word| text.contains(word));
        // Two of one process at once: the kill ends both.
        if !is_one || self.now {
            return false;
        }
        self.now = self
            .done
            .insert(text.replace(|c: char| c.is_ascii_digit(), ""));
        self.now
    }
}

impl Seen {
    /// Writes one JSON line for each statement into `file`: when it was sent, who sent it, and what it took.
    pub(crate) fn write(&self, file: &std::path::Path) -> std::io::Result<()> {
        let first = self.statements.first().map(|s| s.sent);
        let ms = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        let line = |s: &Statement| {
            let words: Vec<&str> = s.text.split_whitespace().collect();
            let line = serde_json::json!({
                "at_ms": first.map(|first| ms(s.sent - first)), "role": s.role,
                "engine": format!("{:?}", s.engine), "ms": s.took.map(ms), "statement": words.join(" "),
            });
            format!("{line}\n")
        };
        std::fs::write(file, self.statements.iter().map(line).collect::<String>())
    }
}

pub(crate) type Shared = Arc<Mutex<Seen>>;

pub(crate) fn lock<T>(of: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A port of 127.0.0.1 for the statements of `role` to the engine at `to`.
pub(crate) async fn open(
    engine: Engine,
    to: &str,
    role: &'static str,
    seen: &Shared,
) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await;
    let listener = listener.unwrap_or_else(|e| panic!("a port for the statements of {role}: {e}"));
    let at = listener
        .local_addr()
        .unwrap_or_else(|e| panic!("the port of {role}: {e}"));
    let (to, seen) = (to.to_owned(), Arc::clone(seen));
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let (to, seen) = (to.clone(), Arc::clone(&seen));
            // A connection that breaks ends both of its halves: the product sees what it would see with no proxy.
            tokio::spawn(async move {
                let server = TcpStream::connect(&to).await?;
                match engine {
                    Engine::ClickHouse => clickhouse(client, server, role, &seen).await,
                    Engine::Postgres => postgres(client, server, role, &seen).await,
                }
            });
        }
    });
    at
}

async fn clickhouse(
    client: TcpStream,
    server: TcpStream,
    role: &'static str,
    seen: &Shared,
) -> Result<(), Error> {
    let (send, answers) = hyper::client::conn::http1::handshake(TokioIo::new(server)).await?;
    let send = tokio::sync::Mutex::new(send);
    let one = service_fn(|request| forward(request, &send, role, seen));
    let requests =
        hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(client), one);
    tokio::select! {
        ended = requests => ended?,
        ended = answers => ended?,
    }
    Ok(())
}

async fn forward(
    request: Request<Incoming>,
    send: &tokio::sync::Mutex<SendRequest<Full<Bytes>>>,
    role: &'static str,
    seen: &Shared,
) -> Result<Response<Incoming>, Error> {
    let (head, body) = request.into_parts();
    let body = body.collect().await?.to_bytes();
    let text = statement(head.uri.query().unwrap_or_default(), &body);
    let sights = text.contains("INSERT INTO") && text.contains("sightings");
    let statement = Statement::new(role, Engine::ClickHouse, text.clone());
    let sent = statement.sent;
    let n = {
        let mut seen = lock(seen);
        seen.statements.push(statement);
        seen.statements.len() - 1
    };
    let answer = send
        .lock()
        .await
        .send_request(Request::from_parts(head, Full::new(body.clone())))
        .await?;
    lock(seen).statements[n].took = Some(sent.elapsed());
    let falls = lock(seen).cuts.falls(role, &text);
    if falls {
        return std::future::pending().await;
    }
    // An insert has no rows to answer: its head comes once the rows are in.
    if sights && answer.status().is_success() {
        let mut seen = lock(seen);
        for at in body.windows(32) {
            if let Some(times) = <&[u8; 32]>::try_from(at)
                .ok()
                .and_then(|id| seen.sighted.get_mut(id))
            {
                *times += 1;
            }
        }
    }
    Ok(answer)
}

/// The SQL of a request: in its URL, in the field `query` of a form, or as its body.
fn statement(url: &str, body: &[u8]) -> String {
    if let Some(sql) = url
        .split('&')
        .find_map(|field| field.strip_prefix("query="))
    {
        return decoded(sql);
    }
    let body = String::from_utf8_lossy(body);
    let form = body
        .split_once("name=\"query\"")
        .and_then(|(_, rest)| rest.split_once("\r\n\r\n"));
    let sql = form.map(|(_, sql)| sql.split("\r\n--").next().unwrap_or(sql));
    sql.unwrap_or(&body).to_owned()
}

/// `text` of a URL without its `%xx` and `+`.
fn decoded(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.bytes();
    while let Some(byte) = rest.next() {
        bytes.push(match byte {
            b'+' => b' ',
            b'%' => {
                let hex: String = rest.by_ref().take(2).map(char::from).collect();
                u8::from_str_radix(&hex, 16).unwrap_or(b'%')
            }
            byte => byte,
        });
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

async fn postgres(
    client: TcpStream,
    server: TcpStream,
    role: &'static str,
    seen: &Shared,
) -> Result<(), Error> {
    let ((from, mut to), (mut answers, server)) = (client.into_split(), server.into_split());
    tokio::select! {
        ended = asked(from, server, role, seen) => ended?,
        ended = tokio::io::copy(&mut answers, &mut to) => drop(ended?),
    }
    Ok(())
}

/// Hands on what the product sends, message by message: the first has no type byte.
async fn asked(
    mut from: OwnedReadHalf,
    mut to: OwnedWriteHalf,
    role: &'static str,
    seen: &Shared,
) -> Result<Infallible, Error> {
    let (mut prepared, mut bound) = (HashMap::new(), HashMap::new());
    let mut first = true;
    loop {
        let kind = if first { 0 } else { from.read_u8().await? };
        let length = from.read_u32().await?;
        let mut body = vec![0; usize::try_from(length)?.saturating_sub(4)];
        from.read_exact(&mut body).await?;
        let mut words = body
            .split(|byte| *byte == 0)
            .map(|word| String::from_utf8_lossy(word).into_owned());
        let (one, two) = (
            words.next().unwrap_or_default(),
            words.next().unwrap_or_default(),
        );
        let text = match kind {
            b'Q' => Some(one),
            b'P' => {
                prepared.insert(one, two);
                None
            }
            b'B' => {
                bound.insert(one, two);
                None
            }
            b'E' => bound.get(&one).and_then(|name| prepared.get(name)).cloned(),
            _ => None,
        };
        if let Some(text) = text {
            let statement = Statement::new(role, Engine::Postgres, text);
            lock(seen).statements.push(statement);
        }
        let mut message = Vec::with_capacity(body.len() + 5);
        if !std::mem::take(&mut first) {
            message.push(kind);
        }
        message.extend(length.to_be_bytes());
        message.extend(body);
        to.write_all(&message).await?;
    }
}
