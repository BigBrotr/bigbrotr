//! `scrub` (docs/spec/cli.md#short-commands): the id and the signature of each stored event, checked again.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bigbrotr_core::Event;
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::Store;
use bigbrotr_store::chain::{Item, run};
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::ops::scrub::{self, ScrubDoc};
use bigbrotr_store::ops::{Marks, OpsCmd, OpsReport};
use bigbrotr_store::testkit::TempDb;
use serde_json::json;

use super::{copy, relays};

/// The marks of a terminal (docs/spec/cli.md#output).
const TERMINAL: Marks = Marks {
    ok: "✓",
    error: "✗",
};

async fn scrub(db: &TempDb, sample: Option<u64>) -> (OpsReport, ScrubDoc) {
    let report = OpsCmd::Scrub { sample }.run(db.store()).await.unwrap();
    let doc = match &report {
        OpsReport::Scrub(s) => s.clone(),
        other => panic!("not a scrub document: {other:?}"),
    };
    (report, doc)
}

/// `events` written by `chain::run`, served by one relay.
async fn through_chain(db: &TempDb, events: &[Event]) {
    let relay = relays(db, 1).await[0];
    let (tx, rx) = tokio::sync::mpsc::channel(1024);
    let (acks, _ack) = tokio::sync::watch::channel(None);
    let chain = tokio::spawn(run(rx, db.writer().await, acks));
    for e in events {
        tx.send(Item::Copy(copy(e, relay, 1_796_860_000_000), Seen::New))
            .await
            .unwrap();
    }
    drop(tx);
    chain.await.unwrap();
}

#[derive(clickhouse::Row, serde::Deserialize)]
struct StoredEvent {
    id: String,
    pubkey: String,
    created_at: u64,
    kind: u16,
    tags: Vec<Vec<String>>,
    content: String,
    sig: String,
}

/// The ids of the stored events that the `nostr` crate rejects: an implementation of NIP-01 that is not core's.
async fn nostr_rejects(db: &TempDb) -> BTreeSet<String> {
    let rows: Vec<StoredEvent> = db
        .clickhouse()
        .query(
            "SELECT lower(hex(id)) AS id, lower(hex(pubkey)) AS pubkey, created_at, kind, tags, content, \
             lower(hex(sig)) AS sig FROM events FINAL",
        )
        .fetch_all()
        .await
        .unwrap();
    rows.into_iter()
        .filter(|e| {
            let text =
                json!({"id": e.id, "pubkey": e.pubkey, "created_at": e.created_at, "kind": e.kind,
                              "tags": e.tags, "content": e.content, "sig": e.sig})
                .to_string();
            serde_json::from_str::<nostr::prelude::Event>(&text)
                .unwrap()
                .verify()
                .is_err()
        })
        .map(|e| e.id)
        .collect()
}

// Property: a flipped byte in one stored `sig` is a bad signature and one in one stored `content` a bad id; scrub
// checks every row, names both ids and exits 3, and a record with no flip exits 0. Its text leads with `✓` or `✗` on
// a terminal, `ok` or `error:` in a pipe (docs/spec/cli.md#output). Source of truth: the two rows the test changed,
// and the `nostr` crate's verification of every stored row.
#[tokio::test]
async fn finds_flipped_byte() {
    let events = synthetic(1_000);
    let db = TempDb::new().await;
    through_chain(&db, &events).await;
    let (report, doc) = scrub(&db, None).await;
    assert_eq!((doc.checked, doc.bad), (1_000, 0));
    assert_eq!(report.exit_code(), 0);
    assert_eq!(report.text(), report.render(Marks::PIPE));
    assert!(report.text().starts_with("ok checked 1,000 · "));
    assert!(report.render(TERMINAL).starts_with("✓ checked 1,000 · "));

    let (bad_sig, bad_id) = (&events[10], &events[20]);
    let mut sig = bad_sig.sig;
    sig[17] ^= 0x01;
    db.clickhouse()
        .query("ALTER TABLE events UPDATE sig = toFixedString(unhex(?), 64) WHERE id = unhex(?) SETTINGS mutations_sync = 1")
        .bind(hex::encode(sig))
        .bind(hex::encode(bad_sig.id.0))
        .execute()
        .await
        .unwrap();
    let mut content = bad_id.content.clone().into_bytes();
    content[0] ^= 0x01;
    db.clickhouse()
        .query(
            "ALTER TABLE events UPDATE content = ? WHERE id = unhex(?) SETTINGS mutations_sync = 1",
        )
        .bind(String::from_utf8(content).unwrap())
        .bind(hex::encode(bad_id.id.0))
        .execute()
        .await
        .unwrap();

    let (report, doc) = scrub(&db, None).await;
    assert_eq!(
        (doc.checked, doc.bad_sig, doc.bad_id, doc.bad),
        (1_000, 1, 1, 2)
    );
    assert_eq!(report.exit_code(), 3);
    let named: BTreeSet<String> = doc.bad_ids.iter().cloned().collect();
    let want: BTreeSet<String> = [hex::encode(bad_sig.id.0), hex::encode(bad_id.id.0)].into();
    assert_eq!(named, want);
    assert_eq!(nostr_rejects(&db).await, want);
    let (pipe, terminal) = (report.render(Marks::PIPE), report.render(TERMINAL));
    assert!(pipe.starts_with("error: checked 1,000 · "), "{pipe}");
    assert_eq!(terminal, pipe.replacen("error:", "✗", 1));
    let text = serde_json::to_string(&report).unwrap();
    assert!(
        text.starts_with("{\"format\":\"bigbrotr.scrub/1\",\"ok\":false,"),
        "{text}"
    );
}

// Property: scrub counts each of 10,050 stored rows once; `--sample N` checks N rows. Source of truth: the number of events the test wrote.
#[tokio::test]
async fn reads_every_row() {
    let events = synthetic(10_050);
    let db = TempDb::new().await;
    through_chain(&db, &events).await;
    let (_, doc) = scrub(&db, None).await;
    assert_eq!((doc.checked, doc.bad), (10_050, 0));
    let (_, doc) = scrub(&db, Some(7)).await;
    assert_eq!((doc.checked, doc.bad), (7, 0));
}

/// The count of the last frame that `bar` drew: the number after the cells of the bar.
fn last_count(drawn: &[u8]) -> u64 {
    let text = String::from_utf8(drawn.to_vec()).unwrap();
    let last = text.rsplit('\r').next().unwrap();
    assert!(
        last.ends_with('\n'),
        "the last frame ends the line: {last:?}"
    );
    let after = last.trim_start_matches(|c: char| c != '█' && c != '░');
    let count = after
        .trim_start_matches(['█', '░', ' '])
        .split(' ')
        .next()
        .unwrap();
    count.replace(',', "").parse().unwrap()
}

// Property: the bar counts each row scrub checks, of the rows of `events FINAL` at level `full` or of N with
// `--sample N`, and its last frame shows `checked`. Source of truth: the number of events the test wrote.
#[tokio::test]
async fn bar_ends_at_checked() {
    let events = synthetic(2_345);
    let db = TempDb::new().await;
    through_chain(&db, &events).await;
    for (sample, want) in [(None, 2_345), (Some(7), 7), (Some(5_000), 2_345)] {
        let total = scrub::total(db.store(), sample).await.unwrap();
        assert_eq!(total, want);
        let mut drawn = Vec::new();
        let doc = scrub::check(db.store(), sample, Some(scrub::bar(&mut drawn, total)))
            .await
            .unwrap();
        assert_eq!(doc.checked, want);
        assert_eq!(last_count(&drawn), doc.checked);
    }
}

/// The largest memory that ClickHouse counted for a read of scrub in `db`: the cut of a sample, a read of keys or
/// of bodies.
async fn read_peak(db: &TempDb) -> u64 {
    db.clickhouse()
        .query("SYSTEM FLUSH LOGS")
        .execute()
        .await
        .unwrap();
    let (reads, peak): (u64, u64) = db
        .clickhouse()
        .query(
            "SELECT count(), max(memory_usage) FROM system.query_log WHERE current_database = ? \
             AND type = 'QueryFinish' \
             AND (startsWith(query, 'SELECT kind, pubkey, created_at, id, ') OR startsWith(query, 'SELECT max(h)'))",
        )
        .bind(db.name())
        .fetch_one()
        .await
        .unwrap();
    assert!(reads > 0, "no scrub read in the query log");
    peak
}

/// The events of `kind` 30023 with the ids `SHA256(toString(n))`, `n` in `from..from + count`, in one part each call:
/// not signed, so each row is a bad id and a row checked all the same. `level` is a ClickHouse expression of `number`.
async fn insert(db: &TempDb, from: u64, count: u64, content: u64, level: &str) {
    db.clickhouse()
        .query(&format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT 30023, SHA256(toString(number % 8)), 1796000000 + number, SHA256(toString(number)), \
             toFixedString(repeat('\\0', 64), 64), [], repeat('x', ?), ?, {level}, 0 \
             FROM numbers(?, ?) SETTINGS max_block_size = 16"
        ))
        .bind(content)
        .bind(content)
        .bind(from)
        .bind(count)
        .execute()
        .await
        .unwrap();
}

/// The rows that `FINAL` keeps at level `full`: the rows a whole scrub checks.
async fn full_rows(db: &TempDb) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM events FINAL WHERE level = 'full'")
        .fetch_one()
        .await
        .unwrap()
}

// Property: the memory of a scrub read does not grow with the active parts of a partition, nor with the rows of one
// kind. One partition of 150 parts (merges stopped, the first threshold of the governor), each of 10 rows of 256 KiB
// in one kind; the last 2 rows of a part are also in the next part, some as `lean`. The whole read checks each row
// that `FINAL` keeps once, twice with the same bad ids, and `--sample` checks 150; the engine's peak memory of each
// read stays under 64 MiB (#1226: a read of each part's bodies side by side held 22 MiB per part). Source of truth:
// the rows the test wrote, `events FINAL`, and the memory that ClickHouse counted (`system.query_log`).
#[tokio::test]
async fn reads_in_bounded_memory() {
    let db = TempDb::new().await;
    db.clickhouse()
        .query("SYSTEM STOP MERGES events")
        .execute()
        .await
        .unwrap();
    for part in 0..150 {
        let level = format!("if((number + {part}) % 7 = 0, 'lean', 'full')");
        insert(&db, part * 8, 10, 262_144, &level).await;
    }
    let parts: u64 = db
        .clickhouse()
        .query("SELECT count() FROM system.parts WHERE active AND database = currentDatabase() AND table = 'events'")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(parts, 150);
    let full = full_rows(&db).await;
    assert!(full > 1_000, "{full}");
    let (_, doc) = scrub(&db, None).await;
    assert_eq!((doc.checked, doc.bad_id), (full, full));
    let (_, again) = scrub(&db, None).await;
    assert_eq!(again.bad_ids, doc.bad_ids);
    let (_, doc) = scrub(&db, Some(150)).await;
    assert_eq!((doc.checked, doc.bad_id), (150, 150));
    let peak = read_peak(&db).await;
    assert!(peak < 64 << 20, "a scrub read used {peak} B");
}

// Property: a scrub of more rows than one page of keys (65,536) checks each row that `FINAL` keeps once, across 3
// parts that share keys, and names the first 100 bad ids in key order. Source of truth: `events FINAL`, ordered by
// the sort key of the events DDL.
#[tokio::test]
async fn reads_past_a_page() {
    let db = TempDb::new().await;
    db.clickhouse()
        .query("SYSTEM STOP MERGES events")
        .execute()
        .await
        .unwrap();
    insert(&db, 0, 40_000, 10, "'full'").await;
    insert(
        &db,
        30_000,
        40_000,
        10,
        "if(number % 3 = 0, 'lean', 'full')",
    )
    .await;
    insert(&db, 60_000, 20_000, 10, "'full'").await;
    let full = full_rows(&db).await;
    assert!(full > 65_536, "{full}");
    let (_, doc) = scrub(&db, None).await;
    assert_eq!((doc.checked, doc.bad_id), (full, full));
    let first: Vec<String> = db
        .clickhouse()
        .query(
            "SELECT lower(hex(id)) FROM events FINAL WHERE level = 'full' \
             ORDER BY kind, pubkey, created_at, id LIMIT 100",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(doc.bad_ids, first);
}

/// The text that only the body read of scrub sends: the key read and the other reads name `events FINAL`.
const BODY_READ: &[u8] = b"FROM events WHERE";

/// A TCP relay to ClickHouse that runs `OPTIMIZE TABLE events FINAL` in `database`, as the admin user, before it
/// passes on the first body read of scrub: a merge that ends between the key read and the body read of a page. It
/// returns its port and the count of body reads that passed.
fn merge_before_first_body_read(engine: &str, database: &str) -> (u16, Arc<AtomicUsize>) {
    let (credentials, address) = engine.trim_end_matches('/').rsplit_once('@').unwrap();
    let (user, password) = credentials
        .trim_start_matches("http://")
        .split_once(':')
        .unwrap();
    let target: SocketAddr = address.parse().unwrap();
    let optimize = format!(
        "POST /?database={database} HTTP/1.1\r\nHost: {address}\r\nX-ClickHouse-User: {user}\r\n\
         X-ClickHouse-Key: {password}\r\nContent-Length: 27\r\nConnection: close\r\n\r\nOPTIMIZE TABLE events FINAL"
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let bodies = Arc::new(AtomicUsize::new(0));
    let seen = bodies.clone();
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let client = client.unwrap();
            let engine = TcpStream::connect(target).unwrap();
            let (mut from, mut to) = (client.try_clone().unwrap(), engine.try_clone().unwrap());
            let (seen, optimize) = (seen.clone(), optimize.clone());
            std::thread::spawn(move || {
                // The end of the last chunk: a marker cut between two chunks is found once.
                let mut tail: Vec<u8> = Vec::new();
                let mut buf = [0u8; 16_384];
                while let Ok(n) = from.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let mut window = std::mem::take(&mut tail);
                    window.extend_from_slice(&buf[..n]);
                    for _ in window.windows(BODY_READ.len()).filter(|w| *w == BODY_READ) {
                        if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                            let mut admin = TcpStream::connect(target).unwrap();
                            admin.write_all(optimize.as_bytes()).unwrap();
                            let mut answer = String::new();
                            admin.read_to_string(&mut answer).unwrap();
                            assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
                        }
                    }
                    tail = window[window.len().saturating_sub(BODY_READ.len() - 1)..].to_vec();
                    if to.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
                let _ = to.shutdown(Shutdown::Both);
            });
            let (mut from, mut to) = (engine, client);
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut from, &mut to);
                let _ = to.shutdown(Shutdown::Both);
            });
        }
    });
    (port, bodies)
}

/// The active parts of `events` in `db`.
async fn active_parts(db: &TempDb) -> BTreeSet<String> {
    db.clickhouse()
        .query("SELECT name FROM system.parts WHERE active AND database = currentDatabase() AND table = 'events'")
        .fetch_all::<String>()
        .await
        .unwrap()
        .into_iter()
        .collect()
}

// Property: a merge that ends between the key read and the body read of a page replaces the parts that the keys
// name; scrub reads the page again and checks each row that `FINAL` keeps once. It runs as the SQL user `collect`
// (the user of scrub at v0.1, compose.yaml), with its own grants: the list of partitions reads `system.parts`. Source
// of truth: the rows the test wrote in 2 parts that share 5 keys, `events FINAL` in key order, the parts that
// `system.parts` shows before and after, and the reads that reached ClickHouse.
#[tokio::test]
async fn reads_a_page_again_after_a_merge() {
    let db = TempDb::new().await;
    insert(&db, 0, 10, 10, "'full'").await;
    insert(&db, 5, 10, 10, "'full'").await;
    let before = active_parts(&db).await;
    let ch = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
    let pg = std::env::var("BB_TEST_POSTGRES")
        .unwrap_or_else(|_| "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres".to_owned());
    let (port, bodies) = merge_before_first_body_read(&ch, db.name());
    let collect = Store::connect(
        &format!(
            "http://collect:{}@127.0.0.1:{port}/{}",
            db.clickhouse_password(),
            db.name()
        ),
        &format!("{}/{}", pg.rsplit_once('/').unwrap().0, db.name()),
    )
    .await
    .unwrap();

    let OpsReport::Scrub(doc) = OpsCmd::Scrub { sample: None }.run(&collect).await.unwrap() else {
        panic!("not a scrub document");
    };
    assert_eq!(
        bodies.load(Ordering::SeqCst),
        2,
        "one body read, and one after the merge"
    );
    let after = active_parts(&db).await;
    assert!(before.is_disjoint(&after), "{before:?} {after:?}");
    assert_eq!(full_rows(&db).await, 15);
    assert_eq!((doc.checked, doc.bad_id), (15, 15));
    let first: Vec<String> = db
        .clickhouse()
        .query(
            "SELECT lower(hex(id)) FROM events FINAL WHERE level = 'full' \
             ORDER BY kind, pubkey, created_at, id",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(doc.bad_ids, first);
}
