//! A serve on a free port of 127.0.0.1 over a `TempDb`, and an HTTP client that sends the bytes it is given: a client
//! library would repair the requests these tests are about.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::Level;
use bigbrotr_core::doc::Source;
use bigbrotr_core::policy::KindPolicy;
use bigbrotr_query::{Collect, Query, Relays};
use bigbrotr_serve::access::Access;
use bigbrotr_serve::http::{self, App, Limits, Pages, Routes, Trust};
use bigbrotr_serve::tokens;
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
    App::public(access(), operator, visitor)
}

/// The query core as the ClickHouse user `user`, as serve opens it.
pub(crate) async fn query(db: &TempDb, user: &str) -> Query {
    let store = db.store_as(user).await;
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    let collect = Collect {
        runs: true,
        relays: Relays::Discovered,
    };
    let kinds = KindPolicy::all(Level::Full);
    let source = Source {
        name: None,
        npub: None,
    };
    Query::new(store, coordination, collect, kinds, source)
        .await
        .unwrap()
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

    pub(crate) fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("{e}: {:?}", self.text()))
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

pub(crate) async fn get(addr: SocketAddr, target: &str) -> Answer {
    send(addr, "GET", target, &[], "").await
}
