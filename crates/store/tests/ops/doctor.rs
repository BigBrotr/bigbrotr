//! `doctor` (docs/spec/cli.md#doctor): the six invariants of docs/spec/data.md#write-chain, the document and its
//! committed schema.

use bigbrotr_core::RelayId;
use bigbrotr_core::url::canonical;
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::ops::doctor::{DoctorDoc, RECONCILE};
use bigbrotr_store::ops::{Marks, OpsCmd, OpsReport};
use bigbrotr_store::pg::SessionIds;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::writer::{SessionMethod, SessionRow};
use serde_json::Value;

use super::{W_MS, another_store, copy, json, record, schema_errors, session};

async fn doctor(db: &TempDb) -> (OpsReport, DoctorDoc) {
    let report = OpsCmd::Doctor.run(db.store()).await.unwrap();
    let doc = match &report {
        OpsReport::Doctor(d) => (**d).clone(),
        other => panic!("not a doctor document: {other:?}"),
    };
    (report, doc)
}

/// The faults, one per invariant, and the key each one must raise. The cursor invariant has two: a live cursor
/// after W, and a history cursor below every session of its relay.
const FAULTS: [(&str, &str); 7] = [
    ("sighting with no event", "sightings_without_event"),
    ("event with no sighting", "events_without_sighting"),
    ("session past W", "sessions_beyond_data"),
    ("live cursor past W", "cursors_beyond_acknowledged"),
    (
        "history cursor past its sessions",
        "cursors_beyond_acknowledged",
    ),
    ("relay only in PostgreSQL", "relays_missing_in_clickhouse"),
    (
        "sequence below the maximum id",
        "identity_sequences_behind_data",
    ),
];

/// The three keys that `reconcile` repairs: docs/spec/cli.md#doctor.
const RECONCILE_KEYS: [&str; 3] = [
    "cursors_beyond_acknowledged",
    "relays_missing_in_clickhouse",
    "identity_sequences_behind_data",
];

async fn plant(db: &TempDb, fault: &str, relays: &[RelayId], ids: &mut SessionIds) {
    let ch = db.clickhouse();
    let pg = db.postgres();
    let relay = relays[0].0;
    match fault {
        "sighting with no event" => ch
            .query(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                 VALUES (1700000000, unhex(repeat('ab', 32)), ?, 'req', 0, now64(3), 20797, 1)",
            )
            .bind(relay)
            .execute()
            .await
            .unwrap(),
        "event with no sighting" => ch
            .query(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 VALUES (1, unhex(repeat('01', 32)), 1700000000, unhex(repeat('cd', 32)), unhex(repeat('00', 64)), \
                 [], '', 0, 'meta', 20797)",
            )
            .execute()
            .await
            .unwrap(),
        "session past W" => {
            let id = ids.next(db.store()).await.unwrap();
            let mut epoch = bigbrotr_store::testkit::epoch(2);
            epoch.push_session(bigbrotr_store::writer::SessionRow {
                ended_ms: W_MS + 1_000,
                ..session(id, relays[0], SessionMethod::Live)
            });
            bigbrotr_store::testkit::seal(&mut epoch, super::SEAL_MS + 2_000, W_MS);
            db.writer().await.commit(&epoch).await.unwrap();
        }
        "live cursor past W" => {
            pg.execute(
                "INSERT INTO cursor (relay, stream, pos) VALUES ($1, 'live', $2)",
                &[&i32::try_from(relay).unwrap(), &(W_MS + 1_000)],
            )
            .await
            .unwrap();
        }
        "history cursor past its sessions" => {
            pg.execute(
                "UPDATE cursor SET pos = pos - 1 WHERE relay = $1 AND stream = 'history'",
                &[&i32::try_from(relay).unwrap()],
            )
            .await
            .unwrap();
        }
        "relay only in PostgreSQL" => {
            let url = canonical("wss://only-in-postgres.example.com").unwrap();
            let only = db.store().relay_id(&url, "operator").await.unwrap();
            let id = ids.next(db.store()).await.unwrap();
            ch.query(
                "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, found, \
                 missing, remote_ids, bytes, messages, pages, rejected, unserved, tls, status) \
                 VALUES (?, ?, 'anon', 'live', '{}', 0, 0, now64(3), 0, 0, 0, 0, 0, 0, 0, map(), [], 'verified', 'open')",
            )
            .bind(id.0)
            .bind(only.0)
            .execute()
            .await
            .unwrap();
        }
        "sequence below the maximum id" => {
            pg.execute("SELECT setval('relay_id_seq', 1, false)", &[])
                .await
                .unwrap();
        }
        other => panic!("no fault {other}"),
    }
}

// Property: each planted fault raises exactly its invariant to 1 and leaves the other five at 0; doctor exits 3, and
// the three invariants that reconcile repairs print it as their repair. The record with no fault has every invariant
// at 0 and exits 0. Source of truth: the faults planted here with SQL, one rule of docs/spec/data.md#write-chain
// each, on a record written by the writer.
#[tokio::test]
async fn finds_seeded_faults() {
    let events = synthetic(20);
    let db = TempDb::new().await;
    record(&db, &events).await;
    let (report, clean) = doctor(&db).await;
    let invariants = clean.invariants.unwrap();
    assert!(
        invariants.list().iter().all(|(_, n)| *n == 0),
        "{invariants:?}"
    );
    assert_eq!(report.exit_code(), 0);
    let data = clean.data.unwrap();
    assert_eq!(
        (data.events, data.sightings, data.relays_with_sightings),
        (20, 40, 2)
    );
    assert_eq!(data.span_s, Some(0));

    for (fault, key) in FAULTS {
        let db = TempDb::new().await;
        let (relays, mut ids) = record(&db, &events).await;
        plant(&db, fault, &relays, &mut ids).await;
        let (report, doc) = doctor(&db).await;
        let found: Vec<(&str, u64)> = doc.invariants.unwrap().list().to_vec();
        let want: Vec<(&str, u64)> = found
            .iter()
            .map(|(k, _)| (*k, u64::from(*k == key)))
            .collect();
        assert_eq!(found, want, "{fault}");
        assert_eq!(report.exit_code(), 3, "{fault}");
        assert!(!doc.ok, "{fault}");
        assert_eq!(doc.summary.fail, 1, "{fault}");
        assert_eq!(doc.findings.len(), 1, "{fault}");
        let finding = &doc.findings[0];
        assert_eq!(finding.key, format!("invariants.{key}"), "{fault}");
        let reconcile = finding.fix.iter().any(|f| f == RECONCILE);
        assert_eq!(reconcile, RECONCILE_KEYS.contains(&key), "{fault}");
        assert_eq!(
            report.text().contains("  bigbrotr reconcile: "),
            RECONCILE_KEYS.contains(&key),
            "{fault}: {}",
            report.text()
        );
    }
}

// Property: one document renders on a terminal as in a pipe, with `✓` for each `ok` mark and `✗` for each `error:`
// (docs/spec/cli.md#output), and nothing else changes. Source of truth: the one fault planted here, so 10 checks pass
// (2 engines, 3 schema, 5 invariants) and 3 marks fail (its invariant, the summary, its finding).
#[tokio::test]
async fn marks_on_a_terminal() {
    let db = TempDb::new().await;
    let (relays, mut ids) = record(&db, &synthetic(5)).await;
    plant(&db, "relay only in PostgreSQL", &relays, &mut ids).await;
    let (report, _) = doctor(&db).await;
    let pipe = report.render(Marks::PIPE);
    let terminal = report.render(Marks {
        ok: "✓",
        error: "✗",
    });
    assert_eq!(report.text(), pipe);
    assert!(!pipe.contains(['✓', '✗']), "{pipe}");
    let (pipe_lines, terminal_lines): (Vec<&str>, Vec<&str>) =
        (pipe.lines().collect(), terminal.lines().collect());
    assert_eq!(pipe_lines.len(), terminal_lines.len(), "{terminal}");
    for (p, t) in pipe_lines.iter().zip(&terminal_lines) {
        let (p, t): (Vec<&str>, Vec<&str>) = (p.split(' ').collect(), t.split(' ').collect());
        assert_eq!(p.len(), t.len(), "{t:?}");
        for pair in p.into_iter().zip(t).filter(|(p, t)| p != t) {
            assert!(matches!(pair, ("ok", "✓") | ("error:", "✗")), "{pair:?}");
        }
    }
    assert_eq!(
        (terminal.matches('✓').count(), terminal.matches('✗').count()),
        (10, 3),
        "{terminal}"
    );
}

/// Returns when a backend of this database other than the test's own waits on a lock.
async fn waiting(db: &TempDb) {
    loop {
        let n: i64 = db
            .postgres()
            .query_one(
                "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
                 AND wait_event_type = 'Lock' AND pid <> pg_backend_pid()",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        if n > 0 {
            return;
        }
    }
}

// Property: an epoch that a writer commits while doctor reads is no fault. The epoch takes a relay id and a block
// of session ids, writes their rows, moves W and then a live and a history cursor, all after doctor has read
// ClickHouse and before it reads the cursors. Source of truth: the same record read by doctor with no writer, which
// has every invariant at 0, and the write order of docs/spec/data.md#write-chain.
#[tokio::test]
async fn epoch_during_the_run_is_no_fault() {
    let events = synthetic(25);
    let db = TempDb::new().await;
    let (relays, _) = record(&db, &events[..20]).await;
    let mut writer = db.writer().await;
    let (doctor_store, registry) = (another_store(&db).await, another_store(&db).await);

    // The test's connection holds the cursor table: doctor stops at its read of the cursors, and the epoch commits
    // meanwhile. The writer's own transaction would wait on the lock too, so this connection moves the cursors.
    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE cursor IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let mut run = tokio::spawn(async move { OpsCmd::Doctor.run(&doctor_store).await });
    tokio::select! {
        () = waiting(&db) => {}
        r = &mut run => panic!("doctor ended before it read the cursors: {r:?}"),
    }

    let url = canonical("wss://relay-of-the-epoch.example.com").unwrap();
    let relay = registry.relay_id(&url, "operator").await.unwrap();
    let mut ids = SessionIds::default();
    let mut epoch = bigbrotr_store::testkit::epoch(2);
    for (i, e) in events[20..].iter().enumerate() {
        epoch.push(
            copy(e, relay, W_MS + 500 + i64::try_from(i).unwrap()),
            Seen::New,
        );
    }
    let t_from = events[20..].iter().map(|e| e.created_at).min().unwrap();
    let w_ms = W_MS + 2_000;
    epoch.push_session(SessionRow {
        t_from,
        t_to: events[20..].iter().map(|e| e.created_at).max().unwrap() + 1,
        ended_ms: W_MS + 1_000,
        ..session(
            ids.next(&registry).await.unwrap(),
            relay,
            SessionMethod::Req,
        )
    });
    epoch.push_session(SessionRow {
        ended_ms: W_MS + 1_000,
        ..session(
            ids.next(&registry).await.unwrap(),
            relays[0],
            SessionMethod::Live,
        )
    });
    bigbrotr_store::testkit::seal(&mut epoch, super::SEAL_MS + 2_000, w_ms);
    writer.commit(&epoch).await.unwrap();
    db.postgres()
        .execute(
            "INSERT INTO cursor (relay, stream, pos) VALUES ($1, 'history', $2), ($3, 'live', $4)",
            &[
                &i32::try_from(relay.0).unwrap(),
                &i64::try_from(t_from).unwrap(),
                &i32::try_from(relays[0].0).unwrap(),
                &(W_MS + 1_000),
            ],
        )
        .await
        .unwrap();
    db.postgres().batch_execute("COMMIT").await.unwrap();

    let report = run.await.unwrap().unwrap();
    let OpsReport::Doctor(doc) = &report else {
        panic!("not a doctor document: {report:?}")
    };
    let during = doc.invariants.unwrap();
    assert!(during.list().iter().all(|(_, n)| *n == 0), "{during:?}");
    assert_eq!(report.exit_code(), 0);

    let (report, after) = doctor(&db).await;
    let invariants = after.invariants.unwrap();
    assert!(
        invariants.list().iter().all(|(_, n)| *n == 0),
        "{invariants:?}"
    );
    assert_eq!(report.exit_code(), 0);
    assert_eq!(after.data.unwrap().events, 25);
}

fn committed_schema() -> Value {
    let path = format!("{}/schemas/doctor-1.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

// Property: the document validates against the committed schema with no key beyond it, starts with "format" then
// "ok", and a clean, migrated TempDb exits 0; the same holds for a document with a finding and for one whose
// schema is behind (`data` and `invariants` null, exit 3). Source of truth: crates/store/schemas/doctor-1.json,
// read as JSON Schema by `schema_errors`, and docs/spec/cli.md#json-contract.
#[tokio::test]
async fn json_matches_schema() {
    let schema = committed_schema();
    let check = |report: &OpsReport| {
        let text = json(report);
        assert!(
            text.starts_with("{\"format\":\"bigbrotr.doctor/1\",\"ok\":"),
            "{text}"
        );
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            schema_errors(&schema, &schema, &value, "doctor"),
            Vec::<String>::new()
        );
        value
    };

    let clean = TempDb::new().await;
    let (report, _) = doctor(&clean).await;
    let value = check(&report);
    assert_eq!(report.exit_code(), 0);
    assert_eq!(value["ok"], true);
    assert_eq!(value["data"]["first_seen_min"], Value::Null);
    assert_eq!(value["findings"], serde_json::json!([]));
    assert_eq!(
        value["summary"],
        serde_json::json!({"ok": 10, "warn": 0, "fail": 0})
    );

    let faulty = TempDb::new().await;
    let (relays, mut ids) = record(&faulty, &synthetic(5)).await;
    plant(&faulty, "relay only in PostgreSQL", &relays, &mut ids).await;
    let (report, _) = doctor(&faulty).await;
    let value = check(&report);
    assert_eq!(report.exit_code(), 3);
    assert_eq!(value["findings"][0]["severity"], "problem");

    let behind = TempDb::unmigrated().await;
    let (report, _) = doctor(&behind).await;
    let value = check(&report);
    assert_eq!(report.exit_code(), 3);
    assert_eq!(value["data"], Value::Null);
    assert_eq!(value["invariants"], Value::Null);
    assert_eq!(value["schema"]["clickhouse"]["applied"], 0);
    assert_eq!(
        value["findings"][0]["fix"],
        serde_json::json!(["bigbrotr migrate"])
    );
}
