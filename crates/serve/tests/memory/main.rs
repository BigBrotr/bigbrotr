//! The memory of serve under clients of the archive relay that do not read (docs/spec/api.md#archive-relay, "A slow
//! client") and under those that ask for the largest sets (docs/spec/config.md#shares). A binary of its own: it reads the
//! memory of the whole process.

#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "../common/mod.rs"]
#[allow(dead_code)]
mod common;
#[path = "../../../query/tests/common/mod.rs"]
mod record;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_serve::http::{self, App, Trust};
use bigbrotr_serve::relay::{Limits, Settings};
use bigbrotr_serve::settings::Surface;
use bigbrotr_store::pg::rows::own_events::Publication;
use bigbrotr_store::testkit::TempDb;
use futures_util::future::join_all;
use futures_util::{SinkExt, StreamExt};
use record::{A1, ALL, INS, T0, acknowledge, arrive, database, rebuild, run};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{WebSocketStream, client_async};

/// The bytes of memory that this process has now.
fn resident() -> usize {
    memory("VmRSS:")
}

/// The most that it had since `forget_peak`.
fn peak() -> usize {
    memory("VmHWM:")
}

fn forget_peak() {
    std::fs::write("/proc/self/clear_refs", "5").unwrap();
}

fn memory(name: &str) -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|l| l.strip_prefix(name));
    let kib = line.unwrap().trim().strip_suffix(" kB").unwrap();
    kib.parse::<usize>().unwrap() << 10
}

/// The longest wait for a message that has to come.
const COMES: Duration = Duration::from_secs(120);

type Client = WebSocketStream<TcpStream>;

/// A client whose system takes few bytes that it does not read.
async fn open(addr: SocketAddr) -> Client {
    open_from(1, addr).await
}

/// The same with the address 127.0.0.`host`.
async fn open_from(host: u8, addr: SocketAddr) -> Client {
    let socket = TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(8 * 1024).unwrap();
    socket
        .bind(SocketAddr::from(([127, 0, 0, host], 0)))
        .unwrap();
    let stream = socket.connect(addr).await.unwrap();
    let opened = client_async(format!("ws://{addr}/relay"), stream).await;
    let mut client = opened.unwrap().0;
    assert_eq!(next(&mut client).await[0], "AUTH");
    client
}

/// Serves the relay alone until the runtime of the test ends.
async fn serve(app: Arc<App>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = bigbrotr_serve::router(app, &[Surface::Relay]);
    tokio::spawn(http::serve(listener, router, std::future::pending()));
    addr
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
    let addr = serve(app).await;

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

/// The service key of the floor set, and the subjects of it: as many as the test corpus gives with 10 seeds.
const SERVICE: &str = "8585858585858585858585858585858585858585858585858585858585858585";
const SUBJECTS: usize = 82_000;

/// `SUBJECTS` assertions in `own_events`, and a copy of each in the record, as an installation has them that collects from
/// the relays to which it pushes.
async fn floor_set() -> TempDb {
    let db = database().await;
    let rows = format!(
        "INSERT INTO own_events (publication, pubkey, addr, id, kind, created_at, event) \
         SELECT 'nip85', decode('{SERVICE}', 'hex'), '30382:' || d, decode(id, 'hex'), 30382, {T0}, \
           convert_to('{{\"id\":\"' || id || '\",\"pubkey\":\"{SERVICE}\",\"created_at\":{T0},\"kind\":30382,\"tags\":[[\"d\",\"' \
             || d || '\"],[\"rank\",\"7\"]],\"content\":\"\",\"sig\":\"' || repeat('00', 64) || '\"}}', 'UTF8') \
         FROM (SELECT md5('d' || n) || md5('e' || n) AS d, md5('i' || n) || md5('j' || n) AS id \
               FROM generate_series(1, {SUBJECTS}) AS n) AS subject"
    );
    db.postgres().batch_execute(&rows).await.unwrap();
    db.postgres()
        .batch_execute("ANALYZE own_events")
        .await
        .unwrap();
    let copies = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
         SELECT 30382, unhex('{SERVICE}'), {T0}, concat(MD5(concat('i', n)), MD5(concat('j', n))), unhex(repeat('00', 64)), \
           [['d', lower(hex(concat(MD5(concat('d', n)), MD5(concat('e', n)))))], ['rank', '7']], '', 0, 'full', {INS} \
         FROM (SELECT toString(number + 1) AS n FROM numbers({SUBJECTS}))"
    );
    run(&db, &copies).await;
    let winners = "INSERT INTO current SELECT kind, pubkey, tags[1][2], (created_at, bitNot(id)), 2 FROM events";
    run(&db, winners).await;
    rebuild(&db, &ALL).await;
    db
}

/// Reads the answer of `sub` to its end and returns the number of its events.
async fn read(client: &mut Client, sub: &str) -> usize {
    let mut n = 0;
    loop {
        let message = tokio::time::timeout(COMES, client.next()).await;
        let message = message.unwrap_or_else(|_| panic!("no message came"));
        let Message::Text(text) = message.unwrap().unwrap() else {
            continue;
        };
        if text.starts_with(r#"["EVENT""#) {
            n += 1;
        } else {
            let end = json!(["EOSE", sub, ["finish"]]);
            assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), end);
            return n;
        }
    }
}

// Property: serve holds no floor set in memory for a reader. A subscription that got the whole set and stays open takes
// less than 2 MiB more, where the ids alone are 3. With 6 of them open, both places of the answers taken by clients that do
// not read, every session of NIP-77 on the set and a `COUNT` of it on each of 12 more connections at once, 4 of them with a
// filter beside it, serve grows by less than 160 MiB. Each answer has the whole set. Source of truth:
// docs/spec/config.md#shares (serve has 256 MiB), the memory that the system gives this process, and the 82,000
// assertions of this test with their copies in the record.
#[tokio::test(flavor = "multi_thread")]
async fn a_floor_set_is_in_no_memory() {
    let db = floor_set().await;
    let core = async |user: String| {
        let core = common::query(&db, &user).await;
        core.with_own_events(&[Publication::Nip85])
    };
    let operator = Box::pin(core(db.reader().await)).await;
    let visitor = Box::pin(core(common::visitor(&db).await)).await;
    let installation = Box::pin(common::installation(&db.postgres_url())).await;
    let app = App::public(common::access(), operator, visitor, installation);
    let limits = Limits::with_sessions_in(128 << 20);
    let app = app
        .relaying(Settings::default(), limits)
        .limited(common::HOUR);
    let addr = serve(Arc::new(app)).await;
    let set = json!({ "authors": [SERVICE], "kinds": [30382] });
    let ask = async |client: &mut Client, words: Value| {
        client.send(Message::text(words.to_string())).await.unwrap();
    };

    let mut reads = open(addr).await;
    ask(&mut reads, json!(["COUNT", "n", set])).await;
    assert_eq!(next(&mut reads).await[2]["count"], SUBJECTS);
    forget_peak();
    let before = resident();
    let mut readers = [open_from(2, addr).await, open_from(3, addr).await];
    // the memory once the first sets are read, and after two more for each reader
    let mut after = Vec::new();
    for sub in ["a", "b", "c"] {
        let words = &json!(["REQ", sub, set]);
        let reads = readers.iter_mut().map(|client| async move {
            client.send(Message::text(words.to_string())).await.unwrap();
            assert_eq!(read(client, sub).await, SUBJECTS);
        });
        join_all(reads).await;
        after.push(resident());
    }
    let of_open = after[2].saturating_sub(after[0]);

    let mut slow = Vec::new();
    for host in [4, 5] {
        let mut client = open_from(host, addr).await;
        ask(&mut client, json!(["REQ", "s", set])).await;
        assert_eq!(next(&mut client).await[0], "EVENT");
        slow.push(client);
    }
    // four at a time: one that opens holds half of the free memory until its set is read
    let sessions = [6, 7, 8, 9].map(|host| async move {
        let mut clients = Vec::new();
        for _ in 0..2 {
            let mut client = open_from(host, addr).await;
            for sub in ["m", "n"] {
                let set = json!({ "authors": [SERVICE], "kinds": [30382] });
                let words = json!(["NEG-OPEN", sub, set, "6100000200"]);
                client.send(Message::text(words.to_string())).await.unwrap();
                assert_eq!(next(&mut client).await[0], "NEG-MSG");
            }
            clients.push(client);
        }
        clients
    });
    let sessions = join_all(sessions).await;
    let mut counts = Vec::new();
    for (n, host) in (0..12).zip([10, 11, 12].into_iter().cycle()) {
        let mut client = open_from(host, addr).await;
        let mut words = json!(["COUNT", "s", set]);
        if n % 3 == 0 {
            let beside = json!({ "authors": [SERVICE], "kinds": [5] });
            words.as_array_mut().unwrap().push(beside);
        }
        ask(&mut client, words).await;
        counts.push(client);
    }
    for client in &mut counts {
        assert_eq!(
            next(client).await,
            json!(["COUNT", "s", { "count": SUBJECTS }])
        );
    }
    let grown = peak().saturating_sub(before);
    println!("{of_open} bytes for 4 open sets, {grown} bytes at the peak");
    let (of_sets, most) = (8 << 20, 160 << 20);
    assert!(of_open < of_sets, "{of_open} bytes, at most {of_sets}");
    assert!(grown < most, "{grown} bytes, at most {most}");
    drop((readers, slow, sessions));
}
