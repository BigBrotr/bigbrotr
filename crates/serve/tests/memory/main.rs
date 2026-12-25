//! The memory of serve under clients of the archive relay that do not read (docs/spec/api.md#archive-relay, "A slow
//! client"). A binary of its own: it reads the memory of the whole process.

#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "../common/mod.rs"]
#[allow(dead_code)]
mod common;
#[path = "../../../query/tests/common/mod.rs"]
mod record;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_serve::http::{self, Trust};
use bigbrotr_serve::relay::{Limits, Settings};
use bigbrotr_serve::settings::Surface;
use futures_util::{SinkExt, StreamExt};
use record::{A1, INS, T0, acknowledge, arrive, database, run};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{WebSocketStream, client_async};

/// The bytes of memory that this process has now.
fn resident() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|l| l.strip_prefix("VmRSS:"));
    let kib = line.unwrap().trim().strip_suffix(" kB").unwrap();
    kib.parse::<usize>().unwrap() << 10
}

/// The longest wait for a message that has to come.
const COMES: Duration = Duration::from_secs(120);

type Client = WebSocketStream<TcpStream>;

/// A client whose system takes few bytes that it does not read.
async fn open(addr: SocketAddr) -> Client {
    let socket = TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(8 * 1024).unwrap();
    let stream = socket.connect(addr).await.unwrap();
    let opened = client_async(format!("ws://{addr}/relay"), stream).await;
    let mut client = opened.unwrap().0;
    assert_eq!(next(&mut client).await[0], "AUTH");
    client
}

/// `n` subscriptions to all that arrives.
async fn subscribe(client: &mut Client, n: usize) {
    for n in 0..n {
        let ask = json!(["REQ", n.to_string(), { "limit": 0 }]);
        client.send(Message::text(ask.to_string())).await.unwrap();
        assert_eq!(next(client).await[0], "EOSE");
    }
}

async fn next(client: &mut Client) -> Value {
    loop {
        let message = tokio::time::timeout(COMES, client.next()).await;
        let message = message.unwrap_or_else(|_| panic!("no message came"));
        if let Message::Text(text) = message.unwrap().unwrap() {
            return serde_json::from_str(&text).unwrap();
        }
    }
}

// Property: serve holds each live event once, and at most 16 MiB of them as JSON, for all its clients together, whatever
// each of them has read. A copy for each subscription is about 4 MB for a client, 300 MB here. Source of truth:
// docs/spec/api.md#archive-relay ("A slow client"), the memory that the system gives this process, and the 240 events of
// 100 kB of this test, for 60 clients with 20 subscriptions each that read nothing, from 12 places of the tail on.
#[tokio::test(flavor = "multi_thread")]
async fn slow_clients_hold_one_tail() {
    const EPOCHS: usize = 12;
    const CLIENTS: usize = 5;
    const EVENTS: u64 = 20;
    let db = database().await;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let base = u64::try_from(now.as_millis()).unwrap();
    acknowledge(&db, &[base]).await;
    let trust = Trust {
        edge: None,
        proxies: Vec::new(),
    };
    let app = common::limited(&db, common::HOUR, trust).await;
    let limits = Limits {
        per_address: 100,
        ..Limits::START
    };
    let app = Arc::into_inner(app).unwrap();
    let app = Arc::new(app.relaying(Settings::default(), limits));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = bigbrotr_serve::router(app, &[Surface::Relay]);
    tokio::spawn(http::serve(listener, router, std::future::pending()));

    let mut reads = open(addr).await;
    subscribe(&mut reads, 1).await;
    let mut slow = Vec::new();
    for _ in 0..EPOCHS * CLIENTS {
        slow.push(open(addr).await);
    }
    let before = resident();
    for (n, epoch) in (1..).enumerate().take(EPOCHS) {
        for client in &mut slow[n * CLIENTS..][..CLIENTS] {
            subscribe(client, 20).await;
        }
        for client in &mut slow {
            // each of them is there: one that says nothing is closed as silent
            let word = json!(["CLOSE", "none"]).to_string();
            client.send(Message::text(word)).await.unwrap();
        }
        run(
            &db,
            &format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 SELECT 1, unhex('{A1}'), {T0} + {epoch}, SHA256(toString(number)), unhex(repeat('00', 64)), [], \
                 repeat('x', 100000), 100000, 'full', {INS} FROM numbers({epoch} * {EVENTS}, {EVENTS})"
            ),
        )
        .await;
        let of = format!("created_at = {T0} + {epoch}");
        arrive(&db, &(base + epoch * 10).to_string(), &of).await;
        for _ in 0..EVENTS {
            assert_eq!(next(&mut reads).await[0], "EVENT");
        }
    }
    let held = resident().saturating_sub(before);
    // the events and their JSON, for each client the messages in line for its socket, and what the allocator keeps
    let most = 160 << 20;
    assert!(held < most, "{held} bytes, at most {most}");
}
