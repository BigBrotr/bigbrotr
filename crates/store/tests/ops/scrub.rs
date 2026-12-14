//! `scrub` (docs/spec/cli.md#short-commands): the id and the signature of each stored event, checked again.

use std::collections::BTreeSet;

use bigbrotr_core::Event;
use bigbrotr_replay::fixtures::synthetic;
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

/// The largest memory that ClickHouse counted for a scrub read of the rows in `db`.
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
             AND type = 'QueryFinish' AND startsWith(query, 'SELECT kind, pubkey, created_at, id, lower(hex(sig))')",
        )
        .bind(db.name())
        .fetch_one()
        .await
        .unwrap();
    assert!(reads > 0, "no scrub read in the query log");
    peak
}

// Property: the memory of a scrub read does not grow with the rows of one kind: 1,000 rows of 256 KiB (250 MiB),
// side by side in one kind and one partition of 2 parts, are read whole and by `--sample`, and the engine's peak memory
// of each read stays under 192 MiB (#1226: a read held a block of 65,409 rows). The first 100 bad ids are the same on
// a second run. Source of truth: the rows the test wrote, and the memory that ClickHouse counted
// (`system.query_log`).
#[tokio::test]
async fn reads_in_bounded_memory() {
    let db = TempDb::new().await;
    for part in 0..2 {
        // Not signed: each row is a bad id, and a row checked all the same.
        db.clickhouse()
            .query(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 SELECT 30023, SHA256(toString(number % 8)), 1796000000 + number, SHA256(toString(number)), \
                 toFixedString(repeat('\\0', 64), 64), [], repeat('x', 262144), 262144, 'full', 0 \
                 FROM numbers(?, 500) SETTINGS max_block_size = 16",
            )
            .bind(part * 500)
            .execute()
            .await
            .unwrap();
    }
    let (_, doc) = scrub(&db, None).await;
    assert_eq!((doc.checked, doc.bad_id), (1_000, 1_000));
    let (_, again) = scrub(&db, None).await;
    assert_eq!(again.bad_ids, doc.bad_ids);
    let (_, doc) = scrub(&db, Some(150)).await;
    assert_eq!((doc.checked, doc.bad_id), (150, 150));
    let peak = read_peak(&db).await;
    assert!(peak < 192 << 20, "a scrub read used {peak} B");
}
