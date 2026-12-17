//! `doctor` (docs/spec/cli.md#doctor): the six invariants of docs/spec/data.md#write-chain, the document and its
//! committed schema.

use bigbrotr_core::Event;
use bigbrotr_core::RelayId;
use bigbrotr_core::url::canonical;
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::dedupe::Seen;
use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use bigbrotr_store::Store;
use bigbrotr_store::ops::doctor::{DoctorDoc, Invariants, RECONCILE, Severity, run_waiting};
use bigbrotr_store::ops::{Marks, OpsCmd, OpsReport};
use bigbrotr_store::pg::SessionIds;
use bigbrotr_store::pg::rows::epoch_journal::{self, Entry};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::writer::{Epoch, SessionMethod, SessionRow, Writer};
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
            let id = ids.next().await.unwrap();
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
            let id = ids.next().await.unwrap();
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
    waiting_n(db, 1).await;
}

/// Returns when `n` backends of this database other than the test's own wait on a lock.
async fn waiting_n(db: &TempDb, n: i64) {
    loop {
        let waiters: i64 = db
            .postgres()
            .query_one(
                "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
                 AND wait_event_type = 'Lock' AND pid <> pg_backend_pid()",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        if waiters >= n {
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
    let mut ids = writer.session_ids();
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
        ..session(ids.next().await.unwrap(), relay, SessionMethod::Req)
    });
    epoch.push_session(SessionRow {
        ended_ms: W_MS + 1_000,
        ..session(ids.next().await.unwrap(), relays[0], SessionMethod::Live)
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

/// Epoch 2 of `events`, served by `relay`, whose `events` step is committed and whose `sightings` step is not: a
/// constraint that no sighting meets fails the sightings insert, as the writer is between the two steps. Its
/// `epoch_journal` row stays. The constraint goes with `release`; the same epoch can then be sent again.
async fn half_written(db: &TempDb, writer: &mut Writer, events: &[Event], relay: RelayId) -> Epoch {
    half_written_at(db, writer, events, relay, 2).await
}

/// `half_written` with the epoch number `number`.
async fn half_written_at(
    db: &TempDb,
    writer: &mut Writer,
    events: &[Event],
    relay: RelayId,
    number: u64,
) -> Epoch {
    let mut epoch = bigbrotr_store::testkit::epoch(number);
    for (i, e) in events.iter().enumerate() {
        epoch.push(
            copy(e, relay, W_MS + 500 + i64::try_from(i).unwrap()),
            Seen::New,
        );
    }
    bigbrotr_store::testkit::seal(&mut epoch, super::SEAL_MS + 2_000, W_MS + 2_000);
    db.clickhouse()
        .query("ALTER TABLE sightings ADD CONSTRAINT held CHECK relay = 0")
        .execute()
        .await
        .unwrap();
    writer.commit(&epoch).await.unwrap_err();
    epoch
}

async fn release(db: &TempDb) {
    db.clickhouse()
        .query("ALTER TABLE sightings DROP CONSTRAINT held")
        .execute()
        .await
        .unwrap();
}

/// No bound on doctor's wait for the epoch in flight: it ends only by its two events, a `batch` row or the lock
/// gone, so a slow disk makes a test slow and never red. The bound is tested with a wait of 0
/// (`epoch_in_flight_past_the_wait_is_exit_1`).
const NO_BOUND: Duration = Duration::MAX;

/// The end of each wait of a test for doctor or for the lock. A doctor that misses one of the two events waits for
/// ever under `NO_BOUND`; without this end the regression hangs `cargo test` and never turns the gate red. The seven
/// tests of doctor take 14 s together and the worst stall of the dev disk seen is 120 s; this is far above both.
const TEST_WAIT_MAX: Duration = Duration::from_secs(1_800);

/// The output of `wait`, or a panic that says `what` did not happen when `TEST_WAIT_MAX` ends first.
pub(crate) async fn within<T>(what: &str, wait: impl Future<Output = T>) -> T {
    tokio::time::timeout(TEST_WAIT_MAX, wait)
        .await
        .unwrap_or_else(|_| panic!("{what}: not in {TEST_WAIT_MAX:?}"))
}

type Run = tokio::task::JoinHandle<Result<OpsReport, bigbrotr_store::Error>>;

/// Doctor with `wait` for the epoch in flight, in a task of its own, stopped at its first read of `batch`, which
/// comes after its first read of the record: the test's connection holds the table until the test sends `COMMIT`.
async fn doctor_at_batch(db: &TempDb, wait: Duration) -> Run {
    doctor_at_batch_as(db, another_store(db).await, wait).await
}

/// `doctor_at_batch` with `store`, whose ClickHouse user can be another one.
async fn doctor_at_batch_as(db: &TempDb, store: Store, wait: Duration) -> Run {
    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE batch IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let mut run = tokio::spawn(async move {
        run_waiting(&store, wait)
            .await
            .map(|d| OpsReport::Doctor(Box::new(d)))
    });
    tokio::select! {
        () = within("doctor reads batch", waiting(db)) => {}
        r = &mut run => panic!("doctor ended before it read batch: {r:?}"),
    }
    run
}

fn counts(report: &OpsReport) -> Vec<(&'static str, u64)> {
    let OpsReport::Doctor(doc) = report else {
        panic!("not a doctor document: {report:?}")
    };
    doc.invariants.unwrap().list().to_vec()
}

/// The six keys with `key` at `n` and the others at 0.
fn only(key: &str, n: u64) -> Vec<(&'static str, u64)> {
    Invariants::default()
        .list()
        .iter()
        .map(|(k, _)| (*k, if *k == key { n } else { 0 }))
        .collect()
}

/// Collect lives on until doctor ends: it acknowledges one epoch with no row after the other, from `next`, as it
/// seals one at each epoch length. So doctor's wait ends whichever epoch was the newest at its `batch` read, and no
/// order of the two tasks leaves doctor waiting. Returns doctor's report and the next epoch number.
async fn collect_lives_until(run: Run, writer: &mut Writer, mut next: u64) -> (OpsReport, u64) {
    let report = within(
        "doctor ends beside a collect that acknowledges one epoch after the other",
        async {
            while !run.is_finished() {
                let mut epoch = bigbrotr_store::testkit::epoch(next);
                bigbrotr_store::testkit::seal(&mut epoch, super::SEAL_MS + 4_000, W_MS + 4_000);
                writer.commit(&epoch).await.unwrap();
                next += 1;
            }
            run.await.unwrap().unwrap()
        },
    )
    .await;
    (report, next)
}

/// Returns when no session holds the collect lock of this database (`0x6262636f6c6c6563`,
/// docs/spec/data.md#postgresql), read from the lock itself: the test's session takes it and gives it back in one
/// statement.
async fn collect_gone(db: &TempDb) {
    within("the dropped store gives the collect lock back", async {
        loop {
            let free: bool = db
                .postgres()
                .query_one(
                    "SELECT CASE WHEN pg_try_advisory_lock(k) THEN pg_advisory_unlock(k) ELSE false END \
                     FROM (SELECT x'6262636f6c6c6563'::bigint AS k) AS lock",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            if free {
                return;
            }
        }
    })
    .await;
}

// Property: beside a live collect, an epoch whose events step is committed and whose sightings step is not is no
// fault: doctor reads the bodies of the epoch without sightings, waits until the epoch is acknowledged, and counts
// 0; a sighting whose body is committed after doctor's first read counts 0 too. A real fault beside the same live
// collect is not hidden: an event planted with no sighting counts 1 once collect acknowledges its next epoch, and
// still 1 after collect stops. Source of truth: the write order of docs/spec/data.md#write-chain (a body and its
// first sighting are in one epoch, acknowledged by its `batch` row), the epoch held here between its two steps, and
// the rows planted here with SQL.
#[tokio::test]
async fn epoch_between_its_steps_is_no_fault() {
    let events = synthetic(25);
    let db = TempDb::new().await;
    let (relays, _) = record(&db, &events[..20]).await;
    let collect = another_store(&db).await;
    let collect = collect.collect_lock().await.unwrap();
    plant(
        &db,
        "sighting with no event",
        &relays,
        &mut db.writer().await.session_ids(),
    )
    .await;
    let mut writer = db.writer().await;
    let epoch = half_written(&db, &mut writer, &events[20..], relays[0]).await;
    let (bodies, sightings) = data_counts(&db).await;
    assert_eq!((bodies, sightings), (25, 41));

    let run = doctor_at_batch(&db, NO_BOUND).await;
    // The body of the planted sighting, as a writer whose events step ends while doctor reads.
    db.clickhouse()
        .query(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             VALUES (1, unhex(repeat('01', 32)), 1700000000, unhex(repeat('ab', 32)), unhex(repeat('00', 64)), \
             [], '', 0, 'meta', 20797)",
        )
        .execute()
        .await
        .unwrap();
    release(&db).await;
    db.postgres().batch_execute("COMMIT").await.unwrap();
    writer.commit(&epoch).await.unwrap();
    let (report, next) = collect_lives_until(run, &mut writer, 3).await;
    assert_eq!(counts(&report), Invariants::default().list().to_vec());
    assert_eq!(report.exit_code(), 0);

    // Collect lives on. Doctor finds the planted body, cannot tell it from an epoch in flight, and waits for the
    // next epoch of collect.
    plant(
        &db,
        "event with no sighting",
        &relays,
        &mut writer.session_ids(),
    )
    .await;
    let run = doctor_at_batch(&db, NO_BOUND).await;
    db.postgres().batch_execute("COMMIT").await.unwrap();
    let (report, _) = collect_lives_until(run, &mut writer, next).await;
    assert_eq!(counts(&report), only("events_without_sighting", 1));
    assert_eq!(report.exit_code(), 3);

    // Collect stops: with no session on its lock, nothing is in flight and doctor waits for no epoch.
    drop(collect);
    let (report, _) = doctor(&db).await;
    assert_eq!(counts(&report), only("events_without_sighting", 1));
    assert_eq!(report.exit_code(), 3);
}

// Property: a collect that dies between the events and the sightings step of an epoch (signal 9 closes its session,
// and with it the collect lock) leaves its bodies to the journal row of the epoch, and a body that no journal row
// holds beside them is a fault that doctor reports, also when doctor was waiting for that epoch: the wait ends when
// the writer has stopped, with one count for that body and one `epoch-cut` warning for the 5 journaled bodies. The
// document holds counts only, no byte of an event. Source of truth: the 5 events of the epoch held here, never
// acknowledged, the body planted here with SQL, `truth` (SQL over events, sightings and epoch_journal), and the ids
// and pubkeys written here in hex.
#[tokio::test]
async fn collect_killed_mid_epoch_leaves_a_fault() {
    let events = synthetic(25);
    let db = TempDb::new().await;
    let (relays, mut ids) = record(&db, &events[..20]).await;
    let collect = another_store(&db).await;
    let collect = collect.collect_lock().await.unwrap();
    let mut writer = db.writer().await;
    half_written(&db, &mut writer, &events[20..], relays[0]).await;
    plant(&db, "event with no sighting", &relays, &mut ids).await;

    let run = doctor_at_batch(&db, NO_BOUND).await;
    db.postgres().batch_execute("COMMIT").await.unwrap();
    drop((collect, writer));
    let report = within("doctor ends after the session of collect is gone", run)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(counts(&report), only("events_without_sighting", 1));
    assert_eq!(cut_warnings(&report), truth(&db).await.1);
    assert_eq!(cut_warnings(&report), [cut_text(2, 5)]);
    assert_eq!(report.exit_code(), 3);

    let (text, doc) = (report.text(), json(&report));
    for e in &events {
        for bytes in [e.id.0, e.pubkey.0] {
            let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            assert!(!text.contains(&hex) && !doc.contains(&hex), "{hex}");
        }
    }
}

// Property: an epoch that is still in flight when the wait ends gives no document, so no invariant is printed as a 0
// that was not checked: doctor fails with `EpochInFlight`, exit 1, and the message names the newest acknowledged
// epoch. A real fault beside a live collect gives the same error at the bound, never a 0. The bound decides nothing
// else: with the same wait of 0, an acknowledged epoch counts 0, and a collect that is gone (no session on the lock)
// leaves a count, not an error. Source of truth: docs/spec/cli.md#exit-codes (1: a retry later can succeed) and
// #output (not measured is never 0), the epoch held here between its steps while a store holds the collect lock, and
// the row planted here with SQL.
#[tokio::test]
async fn epoch_in_flight_past_the_wait_is_exit_1() {
    let in_flight = |e: &bigbrotr_store::Error| match e {
        bigbrotr_store::Error::EpochInFlight { after, waited_s: 0 } => *after,
        other => panic!("{other:?}"),
    };
    let events = synthetic(25);
    let db = TempDb::new().await;
    let (relays, _) = record(&db, &events[..20]).await;
    let collect = another_store(&db).await;
    let collect = collect.collect_lock().await.unwrap();
    let mut writer = db.writer().await;
    let epoch = half_written(&db, &mut writer, &events[20..], relays[0]).await;
    let newest: i64 = db
        .postgres()
        .query_one("SELECT max(epoch) FROM batch WHERE writer = 'collect'", &[])
        .await
        .unwrap()
        .get(0);

    let e = run_waiting(db.store(), Duration::ZERO).await.unwrap_err();
    assert_eq!(in_flight(&e), newest);
    assert_eq!(e.exit_code(), 1);
    assert!(
        e.to_string()
            .contains(&format!("after epoch {newest} in 0 s")),
        "{e}"
    );

    release(&db).await;
    writer.commit(&epoch).await.unwrap();
    let after = run_waiting(db.store(), Duration::ZERO).await.unwrap();
    assert_eq!(after.invariants.unwrap(), Invariants::default());

    plant(
        &db,
        "event with no sighting",
        &relays,
        &mut writer.session_ids(),
    )
    .await;
    let e = run_waiting(db.store(), Duration::ZERO).await.unwrap_err();
    assert_eq!(in_flight(&e), newest + 1);

    // Collect is gone: the bound is not reached, and the planted body is a fault with its count.
    drop(collect);
    collect_gone(&db).await;
    let report = OpsReport::Doctor(Box::new(
        run_waiting(db.store(), Duration::ZERO).await.unwrap(),
    ));
    assert_eq!(counts(&report), only("events_without_sighting", 1));
    assert_eq!(report.exit_code(), 3);
}

/// The rows of `events` and `sightings`, before any merge.
async fn data_counts(db: &TempDb) -> (u64, u64) {
    db.clickhouse()
        .query("SELECT assumeNotNull((SELECT count() FROM events)), assumeNotNull((SELECT count() FROM sightings))")
        .fetch_one()
        .await
        .unwrap()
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

/// The `epoch-cut` text of docs/spec/cli.md#doctor for epoch `epoch` and `k` sightings.
fn cut_text(epoch: i64, k: u64) -> String {
    format!(
        "collect stopped in epoch {epoch} after its bodies; its next start writes their {k} sightings"
    )
}

/// The details of the `epoch-cut` warnings of a doctor report, in their order.
fn cut_warnings(report: &OpsReport) -> Vec<String> {
    let OpsReport::Doctor(doc) = report else {
        panic!("not a doctor document: {report:?}")
    };
    doc.findings
        .iter()
        .filter(|f| f.severity == Severity::Warning)
        .map(|f| {
            assert_eq!(f.key, "invariants.events_without_sighting", "{f:?}");
            assert_eq!(f.fix, ["docker compose start collect"], "{f:?}");
            f.detail.clone()
        })
        .collect()
}

/// The source of truth of the journal exception, by SQL written here: the bodies with no sighting whose id no
/// `epoch_journal` row holds, and per row, by epoch, the `epoch-cut` text with the distinct (id, relay, method) of
/// its entries whose body has no sighting; a row with none gives no text. The entries are cut out of `rows` with the
/// 87-byte layout of docs/spec/data.md#postgresql (id at byte 42, relay at 74 little-endian, method at 78).
async fn truth(db: &TempDb) -> (u64, Vec<String>) {
    let unsighted: HashSet<String> = db
        .clickhouse()
        .query(
            "SELECT DISTINCT lower(hex(id)) FROM events \
             WHERE (created_at, id) NOT IN (SELECT created_at, id FROM sightings)",
        )
        .fetch_all::<String>()
        .await
        .unwrap()
        .into_iter()
        .collect();
    let entries = db
        .postgres()
        .query(
            "SELECT j.epoch, encode(substring(j.rows FROM 87 * i + 43 FOR 32), 'hex'), \
             get_byte(j.rows, 87 * i + 74)::bigint + (get_byte(j.rows, 87 * i + 75)::bigint << 8) \
             + (get_byte(j.rows, 87 * i + 76)::bigint << 16) + (get_byte(j.rows, 87 * i + 77)::bigint << 24), \
             get_byte(j.rows, 87 * i + 78) \
             FROM epoch_journal j CROSS JOIN LATERAL generate_series(0, j.n - 1) AS i ORDER BY j.epoch",
            &[],
        )
        .await
        .unwrap();
    let mut journaled = HashSet::new();
    let mut per_epoch: BTreeMap<i64, HashSet<(String, i64, i32)>> = BTreeMap::new();
    for r in &entries {
        let (epoch, id, relay, method): (i64, String, i64, i32) =
            (r.get(0), r.get(1), r.get(2), r.get(3));
        journaled.insert(id.clone());
        if unsighted.contains(&id) {
            per_epoch
                .entry(epoch)
                .or_default()
                .insert((id, relay, method));
        }
    }
    let faults = unsighted
        .iter()
        .filter(|id| !journaled.contains(*id))
        .count();
    let cuts = per_epoch
        .into_iter()
        .map(|(epoch, s)| cut_text(epoch, u64::try_from(s.len()).unwrap()))
        .collect();
    (u64::try_from(faults).unwrap(), cuts)
}

/// Every `epoch_journal` row, as SQL reads it: doctor must leave them as they are.
async fn journal_rows(db: &TempDb) -> Vec<(i64, i32, i32, Vec<u8>)> {
    db.postgres()
        .query(
            "SELECT epoch, ins, n, rows FROM epoch_journal ORDER BY epoch",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect()
}

/// Doctor as the ClickHouse user `user`, with no bound on its wait.
async fn doctor_as(db: &TempDb, user: &str) -> Result<OpsReport, bigbrotr_store::Error> {
    let store = db.store_as(user).await;
    run_waiting(&store, NO_BOUND)
        .await
        .map(|d| OpsReport::Doctor(Box::new(d)))
}

// Property: while collect is stopped, the bodies of a cut epoch that its `epoch_journal` row holds are no fault:
// doctor as `collect` (the user of `docker compose run --rm collect doctor`), with the lock free, counts 0, gives one
// `warning` per row that names the epoch and the k sightings, and exits 0; a second row gives a second warning. The
// document validates against the committed schema with the severity `warning`. Doctor writes nothing: the journal
// rows and the rows of `events` and `sightings` are the same after it. Source of truth: the epochs held here between
// their two steps, `truth` (SQL over events, sightings and epoch_journal), and crates/store/schemas/doctor-1.json.
#[tokio::test]
async fn journaled_cut_epoch_is_no_fault() {
    let events = synthetic(28);
    let db = TempDb::new().await;
    let (relays, _) = record(&db, &events[..20]).await;
    let mut writer = db.writer().await;
    half_written(&db, &mut writer, &events[20..25], relays[0]).await;
    release(&db).await;
    let (rows, data) = (journal_rows(&db).await, data_counts(&db).await);
    assert_eq!(rows.len(), 1);

    let report = doctor_as(&db, "collect").await.unwrap();
    assert_eq!(counts(&report), Invariants::default().list().to_vec());
    assert_eq!(truth(&db).await, (0, vec![cut_text(2, 5)]));
    assert_eq!(cut_warnings(&report), [cut_text(2, 5)]);
    assert_eq!(report.exit_code(), 0);
    let OpsReport::Doctor(doc) = &report else {
        unreachable!()
    };
    assert!(doc.ok);
    assert_eq!((doc.summary.warn, doc.summary.fail), (1, 0));
    assert!(
        report.text().contains(&format!(
            "warning: invariants.events_without_sighting: {}\n  docker compose start collect\n",
            cut_text(2, 5)
        )),
        "{}",
        report.text()
    );
    let schema = committed_schema();
    let value: Value = serde_json::from_str(&json(&report)).unwrap();
    assert_eq!(
        schema_errors(&schema, &schema, &value, "doctor"),
        Vec::<String>::new()
    );
    assert_eq!(value["findings"][0]["severity"], "warning");
    assert_eq!(
        (journal_rows(&db).await, data_counts(&db).await),
        (rows, data)
    );

    // A second cut epoch of another writer: two rows, two warnings, by epoch.
    let mut second = db.writer().await;
    half_written_at(&db, &mut second, &events[25..], relays[1], 3).await;
    release(&db).await;
    let report = doctor_as(&db, "collect").await.unwrap();
    assert_eq!(counts(&report), Invariants::default().list().to_vec());
    let want = vec![cut_text(2, 5), cut_text(3, 3)];
    assert_eq!(truth(&db).await, (0, want.clone()));
    assert_eq!(cut_warnings(&report), want);
    assert_eq!(report.exit_code(), 0);
}

/// A body with no sighting, at `created_at` 1700000000, whose id is 32 times the byte `b`.
async fn body(db: &TempDb, b: u8) {
    db.clickhouse()
        .query(&format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             VALUES (1, unhex(repeat('01', 32)), 1700000000, unhex(repeat('{b:02x}', 32)), unhex(repeat('00', 64)), \
             [], '', 0, 'meta', 20797)"
        ))
        .execute()
        .await
        .unwrap();
}

/// A journal entry of the body of `id` at `created_at`, served by `relay`.
fn entry(created_at: u64, id: [u8; 32], relay: RelayId, first_seen: i64) -> Entry {
    Entry {
        kind: 1,
        pubkey: [1; 32],
        created_at,
        id,
        relay: relay.0,
        method: 1,
        first_seen,
    }
}

// Property: a journal row hides only the bodies that it holds and that have no sighting, and its warning counts
// only their sightings, one per id, relay and method. A hostile row, written by hand with the number of an epoch that
// `batch` already acknowledged, that holds 3 bodies with no sighting (one of them twice with the same relay and
// method, then with a second relay; one with a second method), a body that has its sightings and a body that `events`
// does not hold, gives one warning of 5, which is 3 if the count were one per id; a body with no sighting beside it that
// no row holds still counts 1, exit 3. A torn row (its `n` disagrees with its bytes) hides nothing: doctor gives no
// document and its error names the epoch of the row. Source of truth: the rows planted here with SQL, and `truth`.
#[tokio::test]
async fn journal_row_hides_only_its_cut_bodies() {
    let events = synthetic(5);
    let db = TempDb::new().await;
    let (relays, mut ids) = record(&db, &events).await;
    plant(&db, "event with no sighting", &relays, &mut ids).await;
    for b in [0xe1, 0xe2, 0xe3] {
        body(&db, b).await;
    }
    let sighted = &events[0];
    let entries = [
        entry(1_700_000_000, [0xe1; 32], relays[0], W_MS),
        entry(1_700_000_000, [0xe1; 32], relays[0], W_MS + 1),
        entry(1_700_000_000, [0xe1; 32], relays[1], W_MS),
        entry(1_700_000_000, [0xe2; 32], relays[0], W_MS),
        Entry {
            method: 2,
            ..entry(1_700_000_000, [0xe2; 32], relays[0], W_MS)
        },
        entry(1_700_000_000, [0xe3; 32], relays[1], W_MS),
        entry(sighted.created_at, sighted.id.0, relays[0], W_MS),
        entry(1_700_000_000, [0xf0; 32], relays[0], W_MS),
    ];
    let acknowledged: i64 = db
        .postgres()
        .query_one("SELECT max(epoch) FROM batch", &[])
        .await
        .unwrap()
        .get(0);
    assert!(
        epoch_journal::write(
            db.postgres(),
            u64::try_from(acknowledged).unwrap(),
            20_797,
            &entries
        )
        .await
        .unwrap()
    );

    let (report, _) = doctor(&db).await;
    assert_eq!(truth(&db).await, (1, vec![cut_text(acknowledged, 5)]));
    assert_eq!(counts(&report), only("events_without_sighting", 1));
    assert_eq!(cut_warnings(&report), [cut_text(acknowledged, 5)]);
    assert_eq!(report.exit_code(), 3);

    db.postgres()
        .execute("UPDATE epoch_journal SET n = n + 1", &[])
        .await
        .unwrap();
    let e = OpsCmd::Doctor.run(db.store()).await.unwrap_err();
    assert!(
        e.to_string()
            .contains(&format!("read the journal row of epoch {acknowledged}")),
        "{e}"
    );
}

// Property: a start of collect that completes a journal row while doctor reads makes doctor count no body twice and
// report no cut that the start has closed: doctor reads the journal before its second read of the record, so a row
// gone by its journal read has its sightings in the record by its second read. The test plays the start between the
// two reads of doctor: it holds `epoch_journal` with ACCESS EXCLUSIVE from before doctor's wait ends, and once doctor
// waits on that table, writes the sightings of the row and deletes it in the same transaction, then commits. In this
// order: 0, no warning, exit 0. With the second read before the journal read, doctor would count the 5 bodies at that
// read, find no row, and exit 3. Source of truth: the epoch held here between its two steps, `pg_locks`, and `truth`.
#[tokio::test]
async fn start_between_the_reads_is_no_fault() {
    let events = synthetic(25);
    let db = TempDb::new().await;
    let (relays, _) = record(&db, &events[..20]).await;
    let mut writer = db.writer().await;
    half_written(&db, &mut writer, &events[20..], relays[0]).await;
    release(&db).await;
    assert_eq!(truth(&db).await, (0, vec![cut_text(2, 5)]));

    let run = doctor_at_batch(&db, NO_BOUND).await;
    // The start's connection: it holds every read and write of epoch_journal until it commits.
    let (start, connection) = tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    start
        .batch_execute("BEGIN; LOCK TABLE epoch_journal IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    db.postgres().batch_execute("COMMIT").await.unwrap();
    within("doctor waits on epoch_journal", async {
        loop {
            let waiting: i64 = db
                .postgres()
                .query_one(
                    "SELECT count(*) FROM pg_locks WHERE NOT granted AND locktype = 'relation' \
                     AND relation = 'epoch_journal'::regclass \
                     AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            if waiting > 0 {
                return;
            }
        }
    })
    .await;
    assert!(!run.is_finished());

    // As the start completes the row: its sightings, then the delete of the row (docs/spec/data.md#write-chain).
    let rows = epoch_journal::read(&start).await.unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    for e in &row.entries {
        db.clickhouse()
            .query(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                 VALUES (?, unhex(?), ?, ?, 0, fromUnixTimestamp64Milli(?), ?, ?)",
            )
            .bind(e.created_at)
            .bind(hex::encode(e.id))
            .bind(e.relay)
            .bind(e.method)
            .bind(e.first_seen)
            .bind(row.ins)
            .bind(e.kind)
            .execute()
            .await
            .unwrap();
    }
    assert!(
        epoch_journal::delete(&start, row.epoch, row.ins, &row.entries)
            .await
            .unwrap()
    );
    start.batch_execute("COMMIT").await.unwrap();

    let report = within("doctor ends beside the start", run)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(truth(&db).await, (0, Vec::new()));
    assert_eq!(counts(&report), Invariants::default().list().to_vec());
    assert_eq!(cut_warnings(&report), Vec::<String>::new());
    assert_eq!(report.exit_code(), 0);
    assert_eq!(journal_rows(&db).await, Vec::new());
}

/// The token of `chain_token`, read here with SQL.
async fn token(db: &TempDb) -> String {
    db.postgres()
        .query_one("SELECT token::text FROM chain_token", &[])
        .await
        .unwrap()
        .get(0)
}

/// The chain id of `table`, in the form of docs/spec/data.md#writer-stopped, built here.
fn chain_id(db: &TempDb, table: &str, token: &str) -> String {
    format!("chain:{}:{table}:{token}", db.name())
}

/// The queries with the id `id` that run, as the admin user reads `system.processes`.
async fn running(db: &TempDb, id: &str) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM system.processes WHERE query_id = ?")
        .bind(id)
        .fetch_one()
        .await
        .unwrap()
}

/// Returns when a query with the id `id` runs: the server lists a query some time after its client sent it.
async fn until_running(db: &TempDb, id: &str) {
    within("the held query runs", async {
        while running(db, id).await == 0 {}
    })
    .await;
}

/// The reads of `system.processes` that doctor as `collect` has made in this database, as the admin user reads
/// `system.query_log` after it flushed the logs.
async fn processes_reads(db: &TempDb) -> u64 {
    db.clickhouse()
        .query("SYSTEM FLUSH LOGS query_log")
        .execute()
        .await
        .unwrap();
    db.clickhouse()
        .query(
            "SELECT count() FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
             AND user = 'collect' AND startsWith(query, 'SELECT count() FROM system.processes')",
        )
        .bind(db.name())
        .fetch_one()
        .await
        .unwrap()
}

/// Stops the query `id` that this test started, as the admin user, and waits for it to end.
async fn kill(db: &TempDb, id: &str) {
    db.clickhouse()
        .query("KILL QUERY WHERE query_id = ? SYNC")
        .bind(id)
        .execute()
        .await
        .unwrap();
    assert_eq!(running(db, id).await, 0);
}

/// A read of `ch` with the id `id` that runs until the test stops it: 1,200 blocks of 100 rows, each block 0.1 s of
/// engine time, so the read of a failed test ends.
fn hold(
    ch: clickhouse::Client,
    id: &str,
) -> tokio::task::JoinHandle<Result<(), clickhouse::error::Error>> {
    let id = id.to_owned();
    tokio::spawn(async move {
        ch.query(
            "SELECT count() FROM numbers(120000) WHERE sleepEachRow(0.001) = 0 SETTINGS max_block_size = 100",
        )
        .with_setting("query_id", id)
        .execute()
        .await
    })
}

// Property: with the collect lock free, an `events` INSERT with the chain id that still runs (the last insert of a
// killed collect) holds doctor's count: with a bound of 0 doctor gives `EpochInFlight`, no document; with no bound
// it still waits after it has read the processes at a poll while the insert runs, and it counts after the insert
// ended, and its count is that of the ended insert. Source of truth: the insert sent here as `collect` with the id
// built from the token read by SQL, `system.processes` and `system.query_log` as the admin user, and `truth` after it
// ended. The insert reads blocks of 5 rows in one thread and keeps rows only in the first two: the engine writes a
// block when the next block with rows comes, so the first 5 rows land at once, the next 5 wait, and the empty blocks
// keep the insert running (0.05 s of engine time each, 120 s in all, so a failed test ends) until the test stops it,
// which drops the waiting 5.
#[tokio::test]
async fn waits_for_a_running_chain_insert() {
    let db = TempDb::new().await;
    let id = chain_id(&db, "events", &token(&db).await);
    let ch = db.clickhouse_as("collect");
    let insert = tokio::spawn({
        let id = id.clone();
        async move {
            ch.query(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 SELECT 1, SHA256('author'), 1700000000 + number, SHA256(toString(number)), \
                 toFixedString('', 64), [], '', 0, 'meta', 20796 FROM numbers(12000) \
                 WHERE number < 10 OR sleepEachRow(0.01) != 0",
            )
            .with_setting("query_id", id)
            .with_setting("max_threads", "1")
            .with_setting("max_block_size", "5")
            .with_setting("min_insert_block_size_rows", "1")
            .with_setting("min_insert_block_size_bytes", "1")
            .execute()
            .await
        }
    });
    until_running(&db, &id).await;
    within("the first block of the insert lands", async {
        while data_counts(&db).await.0 < 5 {}
    })
    .await;

    let collect = db.store_as("collect").await;
    let e = run_waiting(&collect, Duration::ZERO).await.unwrap_err();
    assert!(
        matches!(
            e,
            bigbrotr_store::Error::EpochInFlight {
                after: 0,
                waited_s: 0
            }
        ),
        "{e:?}"
    );
    // Doctor reads the processes at the call and at each poll. Two reads by this run, both while the insert runs,
    // and the run still going: the wait has seen the insert at a poll and goes on.
    let before = processes_reads(&db).await;
    let mut run = tokio::spawn(async move {
        run_waiting(&collect, NO_BOUND)
            .await
            .map(|d| OpsReport::Doctor(Box::new(d)))
    });
    tokio::select! {
        () = within("doctor polls the processes", async {
            while processes_reads(&db).await < before + 2 {}
        }) => {}
        r = &mut run => panic!("doctor ended while the chain insert ran: {r:?}"),
    }
    assert_eq!(running(&db, &id).await, 1);
    assert!(!run.is_finished());
    kill(&db, &id).await;
    assert!(insert.await.unwrap().is_err());
    let report = within("doctor ends after the insert", run)
        .await
        .unwrap()
        .unwrap();
    let (faults, cuts) = truth(&db).await;
    assert_eq!((faults, cuts), (5, Vec::new()));
    assert_eq!(counts(&report), only("events_without_sighting", faults));
    assert_eq!(report.exit_code(), 3);
}

// Property: a query of `reader` with the public start of a chain id (`chain:<database>:events`), or with the id of a
// wrong token, is no insert of the chain: with the lock free and a body with no sighting, doctor as `collect` returns
// its document with that body counted while both queries still run. Source of truth:
// docs/spec/security.md#hostile-reader, the ids built here, `system.processes` as the admin user, and `truth`.
#[tokio::test]
async fn foreign_query_is_no_chain_insert() {
    let db = TempDb::new().await;
    let (relays, mut ids) = record(&db, &synthetic(5)).await;
    plant(&db, "event with no sighting", &relays, &mut ids).await;
    let public = format!("chain:{}:events", db.name());
    let wrong: String = db
        .postgres()
        .query_one("SELECT gen_random_uuid()::text", &[])
        .await
        .unwrap()
        .get(0);
    let wrong = chain_id(&db, "events", &wrong);
    let held = [
        hold(db.clickhouse_as("reader"), &public),
        hold(db.clickhouse_as("reader"), &wrong),
    ];
    until_running(&db, &public).await;
    until_running(&db, &wrong).await;

    let report = within(
        "doctor ends beside the queries of reader",
        doctor_as(&db, "collect"),
    )
    .await
    .unwrap();
    assert_eq!(truth(&db).await, (1, Vec::new()));
    assert_eq!(counts(&report), only("events_without_sighting", 1));
    assert_eq!(report.exit_code(), 3);
    assert_eq!(
        (running(&db, &public).await, running(&db, &wrong).await),
        (1, 1)
    );
    kill(&db, &public).await;
    kill(&db, &wrong).await;
    for h in held {
        assert!(h.await.unwrap().is_err());
    }
}

// Property: a user that cannot read `system.processes` never takes the writer as stopped: with the lock free and a
// body with no sighting, doctor as `census` gives no document and the engine's ACCESS_DENIED error, which names
// `system.processes`. While collect holds the lock, doctor waits for its next epoch and reads no process: `census`
// gets past the invariants, and its first refused read is `system.disks`, which no migration grants to `census`
// either (migrations/clickhouse/0004_disk_reads.sql grants it to `collect` only). `census` is never a user of doctor
// (cli.md#doctor), so "census gets its report" reads as: it passes the wait with no read of `system.processes`, and
// its first error names `system.disks` and not `system.processes`. Source of truth: the grants of
// migrations/clickhouse, and the body planted here with SQL.
#[tokio::test]
async fn no_processes_read_is_an_error() {
    let db = TempDb::new().await;
    let (relays, mut ids) = record(&db, &synthetic(5)).await;
    plant(&db, "event with no sighting", &relays, &mut ids).await;
    let denied = |e: &bigbrotr_store::Error, table: &str| {
        matches!(e, bigbrotr_store::Error::ClickHouse { source, .. }
            if source.to_string().contains("(ACCESS_DENIED)") && source.to_string().contains(table))
    };

    let e = doctor_as(&db, "census").await.unwrap_err();
    assert!(denied(&e, "system.processes"), "{e}");

    let collect = another_store(&db).await;
    let collect = collect.collect_lock().await.unwrap();
    let mut writer = db.writer().await;
    let run = doctor_at_batch_as(&db, db.store_as("census").await, NO_BOUND).await;
    db.postgres().batch_execute("COMMIT").await.unwrap();
    let e = within(
        "doctor ends beside a collect that acknowledges one epoch after the other",
        async {
            let mut next = 2;
            while !run.is_finished() {
                let mut epoch = bigbrotr_store::testkit::epoch(next);
                bigbrotr_store::testkit::seal(&mut epoch, super::SEAL_MS + 4_000, W_MS + 4_000);
                writer.commit(&epoch).await.unwrap();
                next += 1;
            }
            run.await.unwrap().unwrap_err()
        },
    )
    .await;
    assert!(denied(&e, "system.disks"), "{e}");
    assert!(!format!("{e:?}").contains("system.processes"), "{e:?}");
    drop(collect);
}
