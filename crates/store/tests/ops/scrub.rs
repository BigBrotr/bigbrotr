//! `scrub` (docs/spec/cli.md#short-commands): the id and the signature of each stored event, checked again.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bigbrotr_core::policy::Selector;
use bigbrotr_core::{Event, Kind, KindPolicy, Level};
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::Store;
use bigbrotr_store::chain::Item;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::ops::scrub::{self, ScrubDoc};
use bigbrotr_store::ops::{OpsCmd, OpsReport};
use bigbrotr_store::testkit::{self, TempDb};
use serde_json::json;

use super::{json, received, relays};

async fn scrub(db: &TempDb, sample: Option<u64>) -> (OpsReport, ScrubDoc) {
    scrub_as(db.store(), sample).await
}

/// The report and the document of a scrub of `store`.
async fn scrub_as(store: &Store, sample: Option<u64>) -> (OpsReport, ScrubDoc) {
    let report = OpsCmd::Scrub { sample }.run(store).await.unwrap();
    let doc = match &report {
        OpsReport::Scrub(s) => s.clone(),
        other => panic!("not a scrub document: {other:?}"),
    };
    (report, doc)
}

/// `events` written by the chain of the live lane, served by one relay, every kind `full`.
async fn through_chain(db: &TempDb, events: &[Event]) {
    through_chain_at(db, events, None).await;
}

/// The levels of the synthetic kinds in the tests of `lean` and `meta` rows: 1 `full`, 6 `meta`, 7 and 1111 `lean`.
fn mixed() -> KindPolicy {
    KindPolicy::new(
        &[
            (Selector::Kind(Kind(6)), Level::Meta),
            (Selector::Kind(Kind(7)), Level::Lean),
            (Selector::Kind(Kind(1111)), Level::Lean),
        ],
        Level::Full,
    )
    .unwrap()
}

/// `events` written by the chain of the live lane, served by one relay, at the levels of `policy` (`None`: every kind
/// `full`).
async fn through_chain_at(db: &TempDb, events: &[Event], policy: Option<&KindPolicy>) {
    let relay = relays(db, 1).await[0];
    let (tx, rx) = tokio::sync::mpsc::channel(1024);
    let (acks, _ack) = tokio::sync::watch::channel(None);
    let chain = tokio::spawn(testkit::one_lane(rx, db.writer().await, acks));
    for e in events {
        let (admitted, permit) = received(
            e,
            relay,
            1_796_860_000_000,
            policy.unwrap_or(super::policy()),
        );
        tx.send(Item::Copy(admitted, Seen::New, permit))
            .await
            .unwrap();
    }
    drop(tx);
    chain.await.unwrap().unwrap();
}

#[derive(clickhouse::Row, serde::Deserialize)]
struct StoredEvent {
    id: String,
    pubkey: String,
    created_at: u64,
    kind: u16,
    tags_text: Vec<Vec<String>>,
    content_text: String,
    sig: String,
    full: bool,
    utf8: bool,
}

/// The ids of the stored events that the `nostr` crate rejects: an implementation of NIP-01 that is not core's.
async fn nostr_rejects(db: &TempDb) -> BTreeSet<String> {
    let (bad_id, bad_sig) = nostr_verdicts(db).await;
    bad_id.union(&bad_sig).cloned().collect()
}

/// The bad ids and the bad signatures of the `full` and `lean` rows of `events FINAL` by the `nostr` crate: the id
/// and the signature of a `full` row, the signature on the stored id of a `lean` row. A `full` row whose text is not
/// UTF-8 is a bad id: no NIP-01 event has such text.
async fn nostr_verdicts(db: &TempDb) -> (BTreeSet<String>, BTreeSet<String>) {
    let rows: Vec<StoredEvent> = db
        .clickhouse()
        .query(
            "SELECT lower(hex(id)) AS id, lower(hex(pubkey)) AS pubkey, created_at, kind, \
             if(utf8, tags, []) AS tags_text, if(utf8, content, '') AS content_text, lower(hex(sig)) AS sig, \
             toBool(level = 'full') AS full, \
             toBool(isValidUTF8(content) AND arrayAll(t -> arrayAll(s -> isValidUTF8(s), t), tags)) AS utf8 \
             FROM events FINAL WHERE level IN ('full', 'lean')",
        )
        .fetch_all()
        .await
        .unwrap();
    let (mut bad_id, mut bad_sig) = (BTreeSet::new(), BTreeSet::new());
    for e in rows {
        let text =
            json!({"id": e.id, "pubkey": e.pubkey, "created_at": e.created_at, "kind": e.kind,
                          "tags": e.tags_text, "content": e.content_text, "sig": e.sig})
            .to_string();
        let event = serde_json::from_str::<nostr::prelude::Event>(&text).unwrap();
        if e.full && (!e.utf8 || !event.verify_id()) {
            bad_id.insert(e.id);
        } else if !event.verify_signature() {
            bad_sig.insert(e.id);
        }
    }
    (bad_id, bad_sig)
}

// Property: a flipped byte in one stored `sig` is a bad signature and one in one stored `content` a bad id; scrub
// checks every row, names both ids and exits 3 with `ok` false, and a record with no flip exits 0 with `ok` true. The
// binary renders the text from `ok` (crates/bigbrotr/src/render/ops.rs, `scrub_in_a_pipe`). Source of truth:
// the two rows the test changed, and the `nostr` crate's verification of every stored row.
#[tokio::test]
async fn finds_flipped_byte() {
    let events = synthetic(1_000);
    let db = TempDb::new().await;
    through_chain(&db, &events).await;
    let (report, doc) = scrub(&db, None).await;
    assert_eq!((doc.checked, doc.bad), (1_000, 0));
    assert_eq!((report.exit_code(), doc.ok), (0, true));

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
    assert!(!doc.ok);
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

// Property: maintain's sample (`scrub::sample`, `scrub --sample N` with no bar, docs/spec/code.md#roles) counts in `bad`
// the one stored row whose signature does not verify, and names it, when the sample holds every row; a sample of N
// below the rows checks N. Source of truth: the row the test changed, and the `nostr` crate's verification of every
// stored row.
#[tokio::test]
async fn sample_counts_a_damaged_row() {
    let events = synthetic(300);
    let db = TempDb::new().await;
    through_chain(&db, &events).await;
    let bad = &events[7];
    flip_sig(&db, bad, 5, 0x01).await;
    let all = NonZeroU64::new(1_000).unwrap();
    let doc = scrub::sample(db.store(), all).await.unwrap();
    assert_eq!(
        (doc.checked, doc.bad, doc.bad_sig, doc.ok),
        (300, 1, 1, false)
    );
    assert_eq!(doc.bad_ids, vec![hex::encode(bad.id.0)]);
    assert_eq!(
        nostr_rejects(&db).await,
        BTreeSet::from([hex::encode(bad.id.0)])
    );
    let part = scrub::sample(db.store(), NonZeroU64::new(40).unwrap())
        .await
        .unwrap();
    assert_eq!(part.checked, 40);
    assert!(part.bad <= 1, "{part:?}");
}

// Property: a sample reads the granules of its places and nothing else, so its cost does not grow with the record: 20
// rows of 200,000 in 2 parts are 20 places, so at most 20 granules, where a read of all the ids is 782. The rows of two
// samples are not the same ones. Source of truth: the rows that ClickHouse read (`system.query_log`), with the granule
// of 256 rows of the DDL of `events`; the rows that this test wrote, each a bad id, so `bad_ids` names the sample.
#[tokio::test]
async fn sample_reads_its_places_only() {
    let db = TempDb::new().await;
    db.clickhouse()
        .query("SYSTEM STOP MERGES events")
        .execute()
        .await
        .unwrap();
    let good = "'full'";
    // In one month: a part holds one partition.
    for from in [100_000, 200_000] {
        db.clickhouse()
            .query(
                &insert_sql(from, 100_000, 10, good)
                    .replace("max_block_size = 16", "max_block_size = 100000"),
            )
            .execute()
            .await
            .unwrap();
    }
    assert_eq!(active_parts(&db).await.len(), 2);
    let n = NonZeroU64::new(20).unwrap();
    let mut samples = Vec::new();
    for _ in 0..2 {
        let doc = scrub::sample(db.store(), n).await.unwrap();
        assert_eq!((doc.checked, doc.bad_id), (20, 20));
        let ids: BTreeSet<String> = doc.bad_ids.into_iter().collect();
        assert_eq!(ids.len(), 20, "a row twice in one sample");
        samples.push(ids);
    }
    assert_ne!(samples[0], samples[1]);
    let of_places: Vec<u64> = db
        .query_log(
            "SELECT read_rows FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
             AND position(query, 'intDiv(_part_offset') > 0",
            4,
        )
        .await;
    assert_eq!(of_places.len(), 4, "one read for each part");
    let read: u64 = of_places.iter().sum();
    assert!(
        read <= 2 * 20 * 256,
        "two samples of 20 rows read {read} rows"
    );
}

// Property: a sample of a record whose rows are nearly all `meta` (`init --store meta`), which have no signature, reads
// as many places as it needs to check its rows, and all of them when there are too few: 100,000 `meta` rows with 10
// `full` ones among them, each a bad id. Source of truth: the rows that this test wrote. Hostile: the numbers of the
// places alone are more text than the 262,144 bytes that the engine takes (`max_query_size`).
#[tokio::test]
async fn sample_of_a_record_of_meta_rows() {
    let db = TempDb::new().await;
    let sql = insert_sql(
        100_000,
        100_000,
        0,
        "if(number % 10000 = 7, 'full', 'meta')",
    );
    let sql = sql.replace("max_block_size = 16", "max_block_size = 100000");
    db.clickhouse().query(&sql).execute().await.unwrap();
    for (n, checked) in [(10, 10), (11, 10)] {
        let doc = scrub::sample(db.store(), NonZeroU64::new(n).unwrap());
        let doc = doc.await.unwrap();
        assert_eq!((doc.checked, doc.bad_id), (checked, checked), "{doc:?}");
    }
}

// Property: a row of a sample is bad only when it is the copy that `FINAL` keeps: of 300 events, each with a `lean`
// copy under a wrong signature that its good `full` row replaces, no sample has a bad row, and each event is checked at
// most once; once the only copy of each event is bad, every row of a sample is. Source of truth: the rows planted here,
// the order of the levels in docs/spec/config.md#levels, and the `nostr` crate on the rows of `events FINAL`.
#[tokio::test]
async fn sample_judges_the_kept_copy() {
    let events = synthetic(300);
    let db = TempDb::new().await;
    db.clickhouse()
        .query("SYSTEM STOP MERGES events")
        .execute()
        .await
        .unwrap();
    through_chain(&db, &events).await;
    let copy = "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                SELECT kind, pubkey, created_at, id, toFixedString(repeat('\\0', 64), 64), [], '', content_len, 'lean', ins \
                FROM events FINAL";
    db.clickhouse().query(copy).execute().await.unwrap();
    assert_eq!(nostr_rejects(&db).await, BTreeSet::new());
    let n = NonZeroU64::new(300).unwrap();
    let doc = scrub::sample(db.store(), n).await.unwrap();
    assert_eq!((doc.checked, doc.bad), (300, 0), "{doc:?}");

    // No merge ran, so the good rows are alone in their parts.
    let good: Vec<String> = db
        .clickhouse()
        .query("SELECT DISTINCT _part FROM events WHERE level = 'full'")
        .fetch_all()
        .await
        .unwrap();
    for part in good {
        db.clickhouse()
            .query(&format!("ALTER TABLE events DROP PART '{part}'"))
            .execute()
            .await
            .unwrap();
    }
    assert_eq!(nostr_rejects(&db).await.len(), 300);
    let doc = scrub::sample(db.store(), NonZeroU64::new(40).unwrap())
        .await
        .unwrap();
    assert_eq!((doc.checked, doc.bad_sig), (40, 40), "{doc:?}");
}

/// The count of the last frame that `bar` drew: the number after the cells of the bar.
fn last_count(drawn: &[u8]) -> u64 {
    let text = String::from_utf8(drawn.to_vec()).unwrap();
    let last = text.rsplit('\r').next().unwrap();
    assert!(
        last.ends_with("\x1b[K\n\x1b[K"),
        "the last frame ends its line and leaves the one under it empty: {last:?}"
    );
    let after = last.trim_start_matches(|c: char| c != '█' && c != '▁');
    let count = after
        .trim_start_matches(['█', '▁', ' '])
        .split(' ')
        .next()
        .unwrap();
    count.replace(',', "").parse().unwrap()
}

// Property: on a record with `full`, `lean` and `meta` rows, the bar counts each row scrub checks, of the rows of
// `events FINAL` at level `full` or `lean` or of N with `--sample N`, and its last frame shows `checked`. Source of
// truth: the count of those rows by SQL written here.
#[tokio::test]
async fn bar_ends_at_checked() {
    let events = synthetic(2_345);
    let db = TempDb::new().await;
    through_chain_at(&db, &events, Some(&mixed())).await;
    let at = levels(&db).await;
    assert!(at.full > 0 && at.lean > 0 && at.meta > 0, "{at:?}");
    let signed = at.full + at.lean;
    for (sample, want) in [(None, signed), (Some(7), 7), (Some(5_000), signed)] {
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

/// The memory that ClickHouse counted and the rows that it read, for each read of scrub in `db`, of keys, of bodies or
/// of a sample: at least `reads` of them.
async fn reads_of_scrub(db: &TempDb, reads: usize) -> Vec<(u64, u64)> {
    db.query_log(
        "SELECT memory_usage, read_rows FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
         AND startsWith(query, 'SELECT kind, pubkey, created_at, id, ')",
        reads,
    )
    .await
}

/// The events of `kind` 30023 with the ids `SHA256(toString(n))`, `n` in `from..from + count`, in one part each call:
/// not signed, so each `full` row is a bad id, each `lean` row a bad signature, and a row checked all the same.
/// `level` is a ClickHouse expression of `number`.
async fn insert(db: &TempDb, from: u64, count: u64, content: u64, level: &str) {
    db.clickhouse()
        .query(&insert_sql(from, count, content, level))
        .execute()
        .await
        .unwrap();
}

/// The statement of `insert`, with its values in the text.
fn insert_sql(from: u64, count: u64, content: u64, level: &str) -> String {
    format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
         SELECT 30023, SHA256(toString(number % 8)), 1796000000 + number, SHA256(toString(number)), \
         toFixedString(repeat('\\0', 64), 64), [], repeat('x', {content}), {content}, {level}, 0 \
         FROM numbers({from}, {count}) SETTINGS max_block_size = 16"
    )
}

/// The rows that `FINAL` keeps at each level. A whole scrub checks those at `full` and `lean`.
#[derive(Debug, clickhouse::Row, serde::Deserialize)]
struct Levels {
    full: u64,
    lean: u64,
    meta: u64,
}

async fn levels(db: &TempDb) -> Levels {
    db.clickhouse()
        .query(
            "SELECT countIf(level = 'full') AS full, countIf(level = 'lean') AS lean, \
             countIf(level = 'meta') AS meta FROM events FINAL",
        )
        .fetch_one()
        .await
        .unwrap()
}

// Property: the memory of a scrub read does not grow with the active parts of a partition, nor with the rows of one
// kind. One partition of 50 parts (merges stopped), each of 10 rows of 256 KiB in one kind; the last 2 rows of a part
// are also in the next part, some as `lean`. The whole read checks each row that `FINAL` keeps once, a `full` row as a
// bad id and a `lean` row as a bad signature, twice with the same bad ids, and `--sample` checks 10; the engine's peak
// memory of each read stays under 64 MiB. Measured: 22 MiB with 40 parts and 29 with 150; a read of the bodies of all
// parts side by side, in the smallest blocks, 2.6 MiB more for each part. Source of truth: the rows the test wrote,
// `events FINAL`, and the memory that ClickHouse counted (`system.query_log`).
#[tokio::test]
async fn reads_in_bounded_memory() {
    let db = TempDb::new().await;
    db.clickhouse()
        .query("SYSTEM STOP MERGES events")
        .execute()
        .await
        .unwrap();
    for part in 0..50 {
        let level = format!("if((number + {part}) % 7 = 0, 'lean', 'full')");
        insert(&db, part * 8, 10, 262_144, &level).await;
    }
    let parts: u64 = db
        .clickhouse()
        .query("SELECT count() FROM system.parts WHERE active AND database = currentDatabase() AND table = 'events'")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(parts, 50);
    let at = levels(&db).await;
    assert!(at.full > 300 && at.lean > 0, "{at:?}");
    let (_, doc) = scrub(&db, None).await;
    assert_eq!(
        (doc.checked, doc.bad_id, doc.bad_sig),
        (at.full + at.lean, at.full, at.lean)
    );
    let (_, again) = scrub(&db, None).await;
    assert_eq!(again.bad_ids, doc.bad_ids);
    // Few: each row of the sample is bad, and so its key is looked up in all the parts.
    let (_, doc) = scrub(&db, Some(10)).await;
    assert_eq!((doc.checked, doc.bad), (10, 10));
    // Each whole read is one page of keys and its bodies; the sample is a read of a part and the page of its bad rows,
    // in at least one part.
    let peak = reads_of_scrub(&db, 7).await.iter().map(|r| r.0).max();
    let peak = peak.unwrap();
    assert!(peak < 64 << 20, "a scrub read used {peak} B");
}

// Property: a scrub of more rows than one page of keys (65,536) checks each `full` and `lean` row that `FINAL` keeps
// once, across 3 parts that share keys, and names the first 100 bad ids in key order. Source of truth: `events
// FINAL`, ordered by the sort key of the events DDL.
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
    let at = levels(&db).await;
    assert!(at.full + at.lean > 65_536 && at.lean > 0, "{at:?}");
    let (_, doc) = scrub(&db, None).await;
    assert_eq!(
        (doc.checked, doc.bad_id, doc.bad_sig),
        (at.full + at.lean, at.full, at.lean)
    );
    let first: Vec<String> = db
        .clickhouse()
        .query(
            "SELECT lower(hex(id)) FROM events FINAL WHERE level IN ('full', 'lean') \
             ORDER BY kind, pubkey, created_at, id LIMIT 100",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(doc.bad_ids, first);
}

/// The text that only the body read of scrub sends: the key read and the other reads name `events FINAL`.
const BODY_READ: &[u8] = b"FROM events WHERE";

/// A TCP relay to ClickHouse that runs `statement` in `database`, as the admin user, before it passes on the first
/// body read of scrub: a merge or an insert that ends between the key read and the body read of a page. It returns
/// its port and the count of body reads that passed.
fn before_first_body_read(
    engine: &str,
    database: &str,
    statement: &str,
) -> (u16, Arc<AtomicUsize>) {
    let (credentials, address) = engine.trim_end_matches('/').rsplit_once('@').unwrap();
    let (user, password) = credentials
        .trim_start_matches("http://")
        .split_once(':')
        .unwrap();
    let target: SocketAddr = address.parse().unwrap();
    let optimize = format!(
        "POST /?database={database} HTTP/1.1\r\nHost: {address}\r\nX-ClickHouse-User: {user}\r\n\
         X-ClickHouse-Key: {password}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{statement}",
        statement.len()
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

/// A store of `db` as the SQL user `collect` (the user of scrub at v0.1, compose.yaml) whose ClickHouse reads pass
/// through `port`, the relay of `before_first_body_read`.
async fn collect_through(db: &TempDb, port: u16) -> Store {
    let pg = std::env::var("BB_TEST_POSTGRES")
        .unwrap_or_else(|_| "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres".to_owned());
    Store::connect(
        &format!(
            "http://{}:{}@127.0.0.1:{port}/{}",
            db.user("collect"),
            db.clickhouse_password(),
            db.name()
        ),
        &format!("{}/{}", pg.rsplit_once('/').unwrap().0, db.name()),
    )
    .await
    .unwrap()
}

fn engine() -> String {
    std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned())
}

// Property: a merge that ends between the key read and the body read of a page replaces the parts that the keys
// name; scrub reads the page again and checks each row that `FINAL` keeps once, a `lean` row on its stored id. It
// runs as the SQL user `collect` (the user of scrub at v0.1, compose.yaml), with its own grants: the list of
// partitions reads `system.parts`. Source of truth: the rows the test wrote in 2 parts that share 5 keys, the first
// part `lean` and the second `full`, `events FINAL` in key order, the parts that `system.parts` shows before and
// after, and the reads that reached ClickHouse.
#[tokio::test]
async fn reads_a_page_again_after_a_merge() {
    let db = TempDb::new().await;
    insert(&db, 0, 10, 10, "'lean'").await;
    insert(&db, 5, 10, 10, "'full'").await;
    let before = active_parts(&db).await;
    let (port, bodies) =
        before_first_body_read(&engine(), db.name(), "OPTIMIZE TABLE events FINAL");
    let collect = collect_through(&db, port).await;

    let (_, doc) = scrub_as(&collect, None).await;
    assert_eq!(
        bodies.load(Ordering::SeqCst),
        2,
        "one body read, and one after the merge"
    );
    let after = active_parts(&db).await;
    assert!(before.is_disjoint(&after), "{before:?} {after:?}");
    let at = levels(&db).await;
    assert_eq!((at.full, at.lean), (10, 5));
    assert_eq!((doc.checked, doc.bad_id, doc.bad_sig), (15, 10, 5));
    let first: Vec<String> = db
        .clickhouse()
        .query(
            "SELECT lower(hex(id)) FROM events FINAL WHERE level IN ('full', 'lean') \
             ORDER BY kind, pubkey, created_at, id",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(doc.bad_ids, first);
}

// Property: rows that the writer inserts between the key read and the body read of a page, a `full` copy of a
// `lean` key and new keys, do not change that scrub: it checks the rows its key read chose, once, and the next run
// checks the `full` copies and the new keys. Merges are stopped, so no part of the page goes. As the SQL user
// `collect`. Source of truth: the rows the test wrote: 10 `lean` keys, then `full` copies of 5 of them and 5 new
// `lean` keys, and the reads that reached ClickHouse.
#[tokio::test]
async fn checks_its_key_read_while_the_writer_inserts() {
    let db = TempDb::new().await;
    db.clickhouse()
        .query("SYSTEM STOP MERGES events")
        .execute()
        .await
        .unwrap();
    insert(&db, 0, 10, 10, "'lean'").await;
    let race = insert_sql(0, 15, 10, "if(number < 5, 'full', 'lean')").replace(
        "FROM numbers(0, 15)",
        "FROM numbers(0, 15) WHERE number < 5 OR number >= 10",
    );
    let (port, bodies) = before_first_body_read(&engine(), db.name(), &race);
    let collect = collect_through(&db, port).await;

    let (_, doc) = scrub_as(&collect, None).await;
    assert_eq!(bodies.load(Ordering::SeqCst), 1, "no part of the page went");
    assert_eq!((doc.checked, doc.bad_id, doc.bad_sig), (10, 0, 10));
    let at = levels(&db).await;
    assert_eq!((at.full, at.lean), (5, 10));
    let (_, doc) = scrub_as(&collect, None).await;
    assert_eq!((doc.checked, doc.bad_id, doc.bad_sig), (15, 5, 10));
}

/// Flips the bits `mask` of byte `at` of the stored `sig` of `e`.
async fn flip_sig(db: &TempDb, e: &Event, at: usize, mask: u8) {
    let mut sig = e.sig;
    sig[at] ^= mask;
    db.clickhouse()
        .query(
            "ALTER TABLE events UPDATE sig = toFixedString(unhex(?), 64) WHERE id = unhex(?) \
             SETTINGS mutations_sync = 1",
        )
        .bind(hex::encode(sig))
        .bind(hex::encode(e.id.0))
        .execute()
        .await
        .unwrap();
}

// Property: each `full` and `lean` row of a record written by the chain is checked: a flipped byte in the `sig` of a
// `lean` row is one bad signature and no bad id, the document of `--json` names its id, and the exit is 3; a clean
// record exits 0. Scrub runs as the SQL user `collect`, with its own grants. Source of truth: the count of `full` and
// `lean` rows of `events FINAL` by SQL written here, and the Schnorr check of the `nostr` crate on the stored ids.
#[tokio::test]
async fn checks_lean_rows() {
    let events = synthetic(1_000);
    let db = TempDb::new().await;
    through_chain_at(&db, &events, Some(&mixed())).await;
    let at = levels(&db).await;
    assert!(at.full > 0 && at.lean > 0, "{at:?}");
    let collect = db.store_as("collect").await;
    let (report, doc) = scrub_as(&collect, None).await;
    assert_eq!((doc.checked, doc.bad), (at.full + at.lean, 0));
    assert_eq!(report.exit_code(), 0);

    let lean = events.iter().find(|e| e.kind == Kind(7)).unwrap();
    flip_sig(&db, lean, 40, 0x01).await;
    let (report, _) = scrub_as(&collect, None).await;
    assert_eq!(report.exit_code(), 3);
    let printed: serde_json::Value = serde_json::from_str(&json(&report)).unwrap();
    assert_eq!(printed["format"], "bigbrotr.scrub/1");
    assert_eq!(printed["checked"], at.full + at.lean);
    assert_eq!(
        (&printed["bad"], &printed["bad_sig"], &printed["bad_id"]),
        (&json!(1), &json!(1), &json!(0))
    );
    let id = hex::encode(lean.id.0);
    assert_eq!(printed["bad_ids"], json!([id]));
    assert_eq!(
        nostr_verdicts(&db).await,
        (BTreeSet::new(), BTreeSet::from([id]))
    );
}

// Property: a `meta` row has no signature and is never checked: `checked` is the count of `full` and `lean` rows of
// `events FINAL`, also with `--sample` above that count, and the zeros of a `meta` signature are no bad row. An
// event stored first as `meta` and then as `full` is checked once, at `full`. Source of truth: the counts of
// `events FINAL` by SQL written here.
#[tokio::test]
async fn meta_rows_are_skipped() {
    let events = synthetic(600);
    let db = TempDb::new().await;
    through_chain_at(&db, &events, Some(&mixed())).await;
    let at = levels(&db).await;
    assert!(at.meta > 0 && at.lean > 0, "{at:?}");
    let signed: u64 = db
        .clickhouse()
        .query("SELECT count() FROM events FINAL WHERE level IN ('full', 'lean')")
        .fetch_one()
        .await
        .unwrap();
    for sample in [None, Some(signed), Some(signed + 1_000)] {
        let (report, doc) = scrub(&db, sample).await;
        assert_eq!((doc.checked, doc.bad), (signed, 0), "{sample:?}");
        assert_eq!(report.exit_code(), 0);
    }

    let meta: Vec<Event> = events
        .iter()
        .filter(|e| e.kind == Kind(6))
        .cloned()
        .collect();
    through_chain(&db, &meta).await;
    let all: u64 = db
        .clickhouse()
        .query("SELECT count() FROM events FINAL WHERE level IN ('full', 'lean')")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(all, 600);
    let (_, doc) = scrub(&db, None).await;
    assert_eq!((doc.checked, doc.bad), (600, 0));
}

/// `INSERT` of a copy of the row `id` of `events FINAL` with the columns of `set` changed, as the admin user.
async fn plant(db: &TempDb, id: &[u8; 32], set: &[(&str, &str)]) {
    let columns = [
        "kind",
        "pubkey",
        "created_at",
        "id",
        "sig",
        "tags",
        "content",
        "content_len",
        "level",
        "ins",
    ];
    let values: Vec<String> = columns
        .iter()
        .map(|c| {
            set.iter()
                .find(|(name, _)| name == c)
                .map_or_else(|| (*c).to_owned(), |(_, v)| (*v).to_owned())
        })
        .collect();
    db.clickhouse()
        .query(&format!(
            "INSERT INTO events ({}) SELECT {} FROM events FINAL WHERE id = unhex(?)",
            columns.join(", "),
            values.join(", ")
        ))
        .bind(hex::encode(id))
        .execute()
        .await
        .unwrap();
}

// Property: a `lean` row is checked on its stored id alone, and a `full` row on its id and its signature. A `lean`
// row with a wrong id or with the key of another author is a bad signature; a `lean` row that carries a content is
// checked as any `lean` row; a `full` row with text that is not UTF-8 is a bad id, and one with a zero signature a
// bad signature. Source of truth: the rows the test planted, and the `nostr` crate on every stored row.
#[tokio::test]
async fn hostile_rows() {
    let events = synthetic(300);
    let db = TempDb::new().await;
    through_chain_at(&db, &events, Some(&mixed())).await;
    let lean: Vec<&Event> = events.iter().filter(|e| e.kind == Kind(7)).collect();
    let full: Vec<&Event> = events.iter().filter(|e| e.kind == Kind(1)).collect();
    let other = events.iter().find(|e| e.pubkey != lean[1].pubkey).unwrap();
    let forged = [0x42u8; 32];
    plant(
        &db,
        &lean[0].id.0,
        &[("id", &format!("unhex('{}')", hex::encode(forged)))],
    )
    .await;
    plant(
        &db,
        &lean[1].id.0,
        &[(
            "pubkey",
            &format!("unhex('{}')", hex::encode(other.pubkey.0)),
        )],
    )
    .await;
    for (id, set) in [
        (lean[2].id.0, "content = 'a content a lean row never has'"),
        (full[0].id.0, "content = unhex('ff')"),
        (full[1].id.0, "sig = toFixedString(repeat('\\0', 64), 64)"),
    ] {
        db.clickhouse()
            .query(&format!(
                "ALTER TABLE events UPDATE {set} WHERE id = unhex(?) SETTINGS mutations_sync = 1"
            ))
            .bind(hex::encode(id))
            .execute()
            .await
            .unwrap();
    }
    let (report, doc) = scrub(&db, None).await;
    let at = levels(&db).await;
    assert_eq!(doc.checked, at.full + at.lean);
    let want_id = BTreeSet::from([hex::encode(full[0].id.0)]);
    let want_sig = BTreeSet::from([
        hex::encode(forged),
        hex::encode(lean[1].id.0),
        hex::encode(full[1].id.0),
    ]);
    assert_eq!(nostr_verdicts(&db).await, (want_id, want_sig));
    assert_eq!((doc.bad_id, doc.bad_sig, doc.bad), (1, 3, 4));
    let named: BTreeSet<String> = doc.bad_ids.iter().cloned().collect();
    assert_eq!(named, nostr_rejects(&db).await);
    assert_eq!(report.exit_code(), 3);
}

/// A bar output that stops the task that draws its first frame: a scrub cancelled after its first row.
struct Cancel;

impl std::io::Write for Cancel {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        panic!("cancel the scrub");
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// Property: a scrub stopped in the middle of a read, its HTTP stream dropped, leaves nothing that changes the next
// run on the same store: it checks every `full` and `lean` row and names the one bad row. As the SQL user `collect`.
// Source of truth: the count of `full` and `lean` rows by SQL, and the `nostr` crate on every stored row.
#[tokio::test]
async fn a_cancelled_scrub_changes_nothing() {
    let events = synthetic(2_000);
    let db = TempDb::new().await;
    through_chain_at(&db, &events, Some(&mixed())).await;
    let bad = events.iter().find(|e| e.kind == Kind(1111)).unwrap();
    flip_sig(&db, bad, 3, 0x80).await;
    let collect = Arc::new(db.store_as("collect").await);
    let store = collect.clone();
    let stopped =
        tokio::spawn(
            async move { scrub::check(&store, None, Some(scrub::bar(Cancel, 2_000))).await },
        )
        .await;
    assert!(stopped.unwrap_err().is_panic());

    let (_, doc) = scrub_as(&collect, None).await;
    let at = levels(&db).await;
    assert_eq!(
        (doc.checked, doc.bad_sig, doc.bad_id),
        (at.full + at.lean, 1, 0)
    );
    assert_eq!(doc.bad_ids, vec![hex::encode(bad.id.0)]);
    assert_eq!(
        nostr_rejects(&db).await,
        BTreeSet::from([hex::encode(bad.id.0)])
    );
}
