//! A serve on a free port of 127.0.0.1 over a `TempDb`, and an HTTP client that sends the bytes it is given: a client
//! library would repair the requests these tests are about.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use bigbrotr_core::Level;
use bigbrotr_core::doc::Source;
use bigbrotr_core::policy::KindPolicy;
use bigbrotr_query::{Collect, Query, Relays};
use bigbrotr_serve::http::{self, App, Routes};
use bigbrotr_store::Store;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::testkit::TempDb;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// The query core as the reader of `db`, as serve opens it.
pub(crate) async fn app(db: &TempDb) -> Arc<App> {
    let reader = db.reader().await;
    query(db, db.store_as(&reader).await, db.clickhouse_as(&reader)).await
}

/// The query core of an empty pair of databases, for a test whose routes read no table.
pub(crate) async fn bare(db: &TempDb) -> Arc<App> {
    query(db, db.store_as("bigbrotr").await, db.clickhouse().clone()).await
}

async fn query(db: &TempDb, store: Store, reader: clickhouse::Client) -> Arc<App> {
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
    let query = Query::new(store, reader, coordination, collect, kinds, source)
        .await
        .unwrap();
    Arc::new(App { query })
}

/// Serves `api` and `web` until the runtime of the test ends.
pub(crate) async fn start(app: Arc<App>, api: Routes, web: Router<Arc<App>>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = http::router(app, api, web);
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
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.unwrap();
    Answer::parse(&answer)
}

pub(crate) async fn get(addr: SocketAddr, target: &str) -> Answer {
    send(addr, "GET", target, &[], "").await
}
