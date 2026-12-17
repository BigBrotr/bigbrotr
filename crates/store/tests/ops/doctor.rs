//! `doctor` (docs/spec/cli.md#doctor): the six invariants of docs/spec/data.md#write-chain, the document and its
//! committed schema.

use bigbrotr_core::Event;
use bigbrotr_core::RelayId;
use bigbrotr_core::url::canonical;
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::dedupe::Seen;
use std::time::{Duration, SystemTime};

use bigbrotr_store::ops::doctor::{
    Day, DoctorDoc, Invariants, RECONCILE, check_day, closed_days, run_at, run_waiting,
};
use bigbrotr_store::ops::prune::{self, History};
use bigbrotr_store::ops::{Marks, OpsCmd, OpsReport};
use bigbrotr_store::pg::SessionIds;
use bigbrotr_store::pg::rows::invariant_day::{self, Check, Invariant};
use bigbrotr_store::pg::rows::part_snapshot::{self, Part};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::writer::{Epoch, SessionMethod, SessionRow, Writer};
use serde_json::Value;

use super::{W_MS, another_store, copy, json, record, schema_errors, session};

async fn doctor(db: &TempDb) -> (OpsReport, DoctorDoc) {
    let report = OpsCmd::Doctor { full: false }
        .run(db.store())
        .await
        .unwrap();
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
// (docs/spec/cli.md#output), and nothing else changes. Source of truth: the one fault planted here, so 11 checks pass
// (2 engines, 3 schema, 5 invariants, the detached parts) and 3 marks fail (its invariant, the summary, its finding).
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
        (11, 3),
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
    let mut run =
        tokio::spawn(async move { OpsCmd::Doctor { full: false }.run(&doctor_store).await });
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

/// An epoch of `events`, served by `relay`, whose `events` step is committed and whose `sightings` step is not: a
/// constraint that no sighting meets fails the sightings insert, as the writer is between the two steps. The
/// constraint goes with `release`; the same epoch can then be sent again.
async fn half_written(db: &TempDb, writer: &mut Writer, events: &[Event], relay: RelayId) -> Epoch {
    let mut epoch = bigbrotr_store::testkit::epoch(2);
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
    let store = another_store(db).await;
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
// and with it the collect lock) leaves a fault that doctor reports, also when doctor was waiting for that epoch: the
// wait ends when no session holds the lock, with one count per body of the epoch. The document holds counts only,
// no byte of an event. Source of truth: the 5 events of the epoch held here, never acknowledged, and their ids and
// pubkeys written here in hex.
#[tokio::test]
async fn collect_killed_mid_epoch_leaves_a_fault() {
    let events = synthetic(25);
    let db = TempDb::new().await;
    let (relays, _) = record(&db, &events[..20]).await;
    let collect = another_store(&db).await;
    let collect = collect.collect_lock().await.unwrap();
    let mut writer = db.writer().await;
    half_written(&db, &mut writer, &events[20..], relays[0]).await;

    let run = doctor_at_batch(&db, NO_BOUND).await;
    db.postgres().batch_execute("COMMIT").await.unwrap();
    drop((collect, writer));
    let report = within("doctor ends after the session of collect is gone", run)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(counts(&report), only("events_without_sighting", 5));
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
// "ok", and a clean, migrated TempDb (a fresh install) exits 0 with every invariant and `detached_parts` 0 and no key
// of a stored day or a snapshot; the same holds for a document with a finding, for one with every v0.3 key (a
// stored day and a part snapshot), and for one whose schema is behind (`data` and `invariants` null, the v0.3 keys
// absent, exit 3). Source of truth: crates/store/schemas/doctor-1.json, read as JSON Schema by `schema_errors`, and
// docs/spec/cli.md#json-contract.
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
    assert!(
        value["invariants"]
            .as_object()
            .unwrap()
            .values()
            .all(|n| n == 0)
    );
    assert_eq!(value["detached_parts"], 0);
    for absent in ["invariants_checked_to", "parts", "prune"] {
        assert!(value.get(absent).is_none(), "{absent}");
    }
    assert_eq!(
        value["summary"],
        serde_json::json!({"ok": 11, "warn": 0, "fail": 0})
    );

    let stored = TempDb::new().await;
    record(&stored, &synthetic(3)).await;
    check_closed(&stored, D + 2).await;
    snapshot(&stored).await;
    let report = OpsReport::Doctor(Box::new(doctor_on(&stored, D + 2, false).await.1));
    let value = check(&report);
    assert_eq!(report.exit_code(), 0);
    assert_eq!(value["invariants_checked_to"], "2026-12-10");
    assert_eq!(value["parts"]["uncovered"], 0);
    assert_eq!(
        value["summary"],
        serde_json::json!({"ok": 12, "warn": 0, "fail": 0})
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
    for absent in ["invariants_checked_to", "detached_parts", "parts"] {
        assert!(value.get(absent).is_none(), "{absent}");
    }
    assert_eq!(value["schema"]["clickhouse"]["applied"], 0);
    assert_eq!(
        value["findings"][0]["fix"],
        serde_json::json!(["bigbrotr migrate"])
    );
}

/// The insert day of the epoch of `record`: 2026-12-09.
const D: Day = 20_796;
/// One UTC day in milliseconds.
const DAY_MS: i64 = 86_400_000;

/// `doctor` on the insert day `today` with no bound on the wait, as `--full` when `full`; its exit code and document.
async fn doctor_on(db: &TempDb, today: Day, full: bool) -> (u8, DoctorDoc) {
    let doc = run_at(db.store(), NO_BOUND, today, full).await.unwrap();
    (OpsReport::Doctor(Box::new(doc.clone())).exit_code(), doc)
}

/// A sighting of the key `(1700000000, byte × 32)` with no body, on the insert day `ins`.
async fn lone_sighting(db: &TempDb, ins: Day, byte: u8) {
    db.clickhouse()
        .query(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             VALUES (1700000000, unhex(repeat(?, 32)), 1, 'req', 0, now64(3), ?, 1)",
        )
        .bind(format!("{byte:02x}"))
        .bind(ins)
        .execute()
        .await
        .unwrap();
}

/// A body of the key `(1700000000, byte × 32)` on the insert day `ins`.
async fn body(db: &TempDb, ins: Day, byte: u8) {
    db.clickhouse()
        .query(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             VALUES (1, unhex(repeat('01', 32)), 1700000000, unhex(repeat(?, 32)), unhex(repeat('00', 64)), \
             [], '', 0, 'meta', ?)",
        )
        .bind(format!("{byte:02x}"))
        .bind(ins)
        .execute()
        .await
        .unwrap();
}

/// The rows of `invariant_day`: `(ins, name, value)`, in order.
async fn stored_rows(db: &TempDb) -> Vec<(Day, String, i64)> {
    db.postgres()
        .query(
            "SELECT ins, name, value FROM invariant_day ORDER BY ins, name",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

/// Checks every day that `closed_days` gives at `today`, as maintain does; returns those days.
async fn check_closed(db: &TempDb, today: Day) -> Vec<Day> {
    let days = closed_days(db.store(), today).await.unwrap();
    for d in &days {
        let checks = check_day(db.store(), *d, SystemTime::now()).await.unwrap();
        assert!(checks.is_some(), "no prune runs: day {d} is checked");
    }
    days
}

/// An empty epoch of collect sealed on the insert day `ins`: its `batch` row.
async fn batch_on(writer: &mut Writer, number: u64, ins: Day) {
    let mut epoch = bigbrotr_store::testkit::epoch(number);
    let at = i64::from(ins) * DAY_MS + 1_000;
    bigbrotr_store::testkit::seal(&mut epoch, at, at - 1_000);
    writer.commit(&epoch).await.unwrap();
}

// Property: day d stays open while collect holds its lock and has no `batch` row with `ins` > d, also when it holds
// the lock with no `batch` row at all; it closes at such a row, or when the lock is free; a day that has not ended is
// never closed. A running import holds its own job lock and keeps the day open the same way. The days come oldest
// first, from the first insert day of the record, and a checked day is not given again. Source of truth: the rule of
// docs/spec/statistics.md#day-job ("When a day is closed", the batch row and the lock as the issue gives them), the
// `batch` rows and the locks taken here, and the insert day of the record (`D`).
#[tokio::test]
async fn day_closure() {
    let db = TempDb::new().await;
    assert_eq!(
        closed_days(db.store(), D + 5).await.unwrap(),
        Vec::<Day>::new()
    );
    let collect = another_store(&db).await;
    let lock = collect.collect_lock().await.unwrap();
    // The lock held with no batch row: nothing is closed, though the record has rows of day D.
    body(&db, D, 0x0a).await;
    assert_eq!(
        closed_days(db.store(), D + 2).await.unwrap(),
        Vec::<Day>::new()
    );

    record(&db, &synthetic(3)).await;
    let mut writer = db.writer().await;
    assert_eq!(
        closed_days(db.store(), D + 2).await.unwrap(),
        Vec::<Day>::new()
    );
    batch_on(&mut writer, 2, D + 1).await;
    assert_eq!(closed_days(db.store(), D + 2).await.unwrap(), vec![D]);
    // D + 1 has ended, and collect has no batch after it.
    assert_eq!(closed_days(db.store(), D + 3).await.unwrap(), vec![D]);
    // Day D + 2 has not ended at D + 2.
    batch_on(&mut writer, 3, D + 2).await;
    assert_eq!(
        closed_days(db.store(), D + 2).await.unwrap(),
        vec![D, D + 1]
    );

    drop(lock);
    collect_gone(&db).await;
    assert_eq!(
        closed_days(db.store(), D + 4).await.unwrap(),
        vec![D, D + 1, D + 2, D + 3]
    );

    // A running import with its job lock and a batch row of D + 2: D + 2 stays open while it holds the lock.
    let import = pg_session(&db).await;
    db.postgres()
        .batch_execute(
            "INSERT INTO job (name, state) VALUES ('import:7', 'running'); \
             INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) VALUES (100, 'import:7', now(), 20798, 1, 1)",
        )
        .await
        .unwrap();
    let held: bool = import
        .query_one("SELECT pg_try_advisory_lock(hashtext('import:7'))", &[])
        .await
        .unwrap()
        .get(0);
    assert!(held);
    assert_eq!(
        closed_days(db.store(), D + 4).await.unwrap(),
        vec![D, D + 1]
    );
    drop(import);
    within("the import lock is free", async {
        while closed_days(db.store(), D + 4).await.unwrap().len() < 4 {}
    })
    .await;

    // Day D checked: the next call starts after it.
    assert!(
        check_day(db.store(), D, SystemTime::now())
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        closed_days(db.store(), D + 4).await.unwrap(),
        vec![D + 1, D + 2, D + 3]
    );
}

/// A PostgreSQL session of its own on the database of `db`; dropping it ends the session.
async fn pg_session(db: &TempDb) -> tokio_postgres::Client {
    let (client, connection) = tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
}

/// The two invariants that read the record, from a document.
fn record_checks(doc: &DoctorDoc) -> (u64, u64) {
    let inv = doc.invariants.unwrap();
    (inv.sightings_without_event, inv.events_without_sighting)
}

// Property: the two checks of a closed day are stored once in `invariant_day` with their values, and doctor reads the
// stored rows: a sighting without event and a body without sighting seeded on closed day D give values 1 and doctor
// exit 3, with the stored day named in the finding and `invariants_checked_to` the last closed day; `--full` gives the
// same values. The same faults on the open day are found directly, with no row stored for that day. A stored row is
// what doctor reads: after the body of the stored fault arrives, doctor still counts it and `--full` does not, and
// nothing writes the new value (docs/spec/collect.md#prune-pause). A row of a day that is not closed is not read.
// Source of truth: the faults seeded here with SQL on chosen insert days, the rule of docs/spec/data.md#write-chain
// ("What each check costs"), and the closure at `today` with no collect lock.
#[tokio::test]
async fn stored_invariants() {
    let db = TempDb::new().await;
    record(&db, &synthetic(5)).await;
    lone_sighting(&db, D, 0xa1).await;
    body(&db, D, 0xb1).await;
    let today = D + 2;
    assert_eq!(check_closed(&db, today).await, vec![D, D + 1]);
    assert_eq!(
        stored_rows(&db).await,
        vec![
            (D, "events_without_sighting".to_owned(), 1),
            (D, "sightings_without_event".to_owned(), 1),
            (D + 1, "events_without_sighting".to_owned(), 0),
            (D + 1, "sightings_without_event".to_owned(), 0),
        ]
    );
    assert!(closed_days(db.store(), today).await.unwrap().is_empty());

    let (exit, doc) = doctor_on(&db, today, false).await;
    assert_eq!((exit, record_checks(&doc)), (3, (1, 1)));
    assert_eq!(doc.invariants_checked_to.as_deref(), Some("2026-12-10"));
    assert!(
        doc.findings
            .iter()
            .all(|f| f.detail.ends_with("stored for insert days 2026-12-09")),
        "{:?}",
        doc.findings
    );
    let (exit, full) = doctor_on(&db, today, true).await;
    assert_eq!((exit, record_checks(&full)), (3, (1, 1)));
    assert_eq!(full.invariants, doc.invariants);
    assert_eq!(full.invariants_checked_to, None);

    // The same faults on the open day: found directly, and no row is stored for it.
    lone_sighting(&db, today, 0xa2).await;
    body(&db, today, 0xb2).await;
    let (exit, doc) = doctor_on(&db, today, false).await;
    assert_eq!((exit, record_checks(&doc)), (3, (2, 2)));
    assert_eq!(record_checks(&doctor_on(&db, today, true).await.1), (2, 2));
    assert_eq!(stored_rows(&db).await.len(), 4);

    // A row of the open day, written by hand with 0, is not read: the open day is still read on the record.
    for name in [
        Invariant::SightingsWithoutEvent,
        Invariant::EventsWithoutSighting,
    ] {
        invariant_day::put(
            db.postgres(),
            &Check {
                ins: today,
                name,
                value: 0,
                checked_at: SystemTime::now(),
                ms: 0,
            },
        )
        .await
        .unwrap();
    }
    let (_, doc) = doctor_on(&db, today, false).await;
    assert_eq!(record_checks(&doc), (2, 2));
    assert_eq!(doc.invariants_checked_to.as_deref(), Some("2026-12-10"));

    // The stale stored row: the body of the stored sighting and a sighting of the stored body arrive on day D. Doctor
    // reads the stored values; `--full` reads the record.
    body(&db, D, 0xa1).await;
    lone_sighting(&db, D, 0xb1).await;
    assert_eq!(record_checks(&doctor_on(&db, today, false).await.1), (2, 2));
    assert_eq!(record_checks(&doctor_on(&db, today, true).await.1), (1, 1));
}

/// Breaks the first active part of `table` on disk and loads the table again, as a server start after a lost write
/// does: the engine sets the part aside in `detached/` with the reason `broken-on-start`. The part is a file of the
/// engine's own disk, so the test cuts it inside the ClickHouse container of compose.yaml, which its host name
/// names. Returns the reason that `system.detached_parts` gives.
async fn break_a_part(db: &TempDb, table: &str) -> String {
    let ch = db.clickhouse();
    let (host, path): (String, String) = ch
        .query(
            "SELECT hostName(), path FROM system.parts \
             WHERE database = currentDatabase() AND table = ? AND active ORDER BY name LIMIT 1",
        )
        .bind(table)
        .fetch_one()
        .await
        .unwrap();
    let cut = std::process::Command::new("docker")
        .args(["exec", &host, "sh", "-c"])
        .arg(format!(
            "f=$(ls {path}*.bin | head -n 1) && truncate -s 3 \"$f\""
        ))
        .status()
        .unwrap();
    assert!(cut.success(), "docker exec {host}");
    for sql in [
        format!("DETACH TABLE {table}"),
        format!("ATTACH TABLE {table}"),
    ] {
        ch.query(&sql).execute().await.unwrap();
    }
    ch.query("SELECT assumeNotNull(reason) FROM system.detached_parts WHERE database = currentDatabase() AND table = ?")
        .bind(table)
        .fetch_one()
        .await
        .unwrap()
}

// Property: a broken part of `events` set aside by the engine makes `detached_parts` 1, a problem with its finding,
// and exit 3; a broken part of `tags`, a locator rebuilt from the record, and a part that a user detached do not
// count. Source of truth: the part cut here on the engine's disk, and the reason the engine gives for it in
// `system.detached_parts`, read as the admin user.
#[tokio::test]
async fn detached_record_part() {
    let db = TempDb::new().await;
    record(&db, &synthetic(5)).await;
    let (report, doc) = doctor(&db).await;
    assert_eq!((report.exit_code(), doc.detached_parts), (0, Some(0)));

    // A part of a record table that a user detached has no reason: it is no damage.
    let ch = db.clickhouse();
    ch.query(
        "INSERT INTO samples (relay, session, id, created_at, kind, claim, outcome, asked_at, ins) \
         SELECT 1, 1, unhex(repeat('aa', 32)), 1700000000, 1, 'known', 'served', now64(3), 20796",
    )
    .execute()
    .await
    .unwrap();
    let part: String = ch
        .query(
            "SELECT name FROM system.parts WHERE database = currentDatabase() AND table = 'samples' AND active LIMIT 1",
        )
        .fetch_one()
        .await
        .unwrap();
    ch.query(&format!("ALTER TABLE samples DETACH PART '{part}'"))
        .execute()
        .await
        .unwrap();
    assert_eq!(doctor(&db).await.1.detached_parts, Some(0));

    ch.query("INSERT INTO tags (name, value, created_at, kind, pk4, id4, ins) VALUES ('t', 'x', 1, 1, 'abcd', 'abcd', 20796)")
        .execute()
        .await
        .unwrap();
    assert!(break_a_part(&db, "tags").await.starts_with("broken"));
    let (report, doc) = doctor(&db).await;
    assert_eq!((report.exit_code(), doc.detached_parts), (0, Some(0)));

    assert!(break_a_part(&db, "events").await.starts_with("broken"));
    let (report, doc) = doctor(&db).await;
    assert_eq!((report.exit_code(), doc.detached_parts), (3, Some(1)));
    let keys: Vec<&str> = doc.findings.iter().map(|f| f.key.as_str()).collect();
    assert!(keys.contains(&"detached_parts"), "{keys:?}");
    assert!(
        report
            .text()
            .contains("detached    broken or unexpected parts of record tables 1 error:"),
        "{}",
        report.text()
    );
}

/// Records the active parts of the record tables in `part_snapshot`, as maintain's daily snapshot does.
async fn snapshot(db: &TempDb) {
    let parts: Vec<(String, String, i64, i64, u64)> = db
        .clickhouse()
        .query(
            "SELECT table, partition_id, min_block_number, max_block_number, rows FROM system.parts \
             WHERE active AND database = currentDatabase() AND table IN (SELECT name FROM system.tables \
               WHERE database = currentDatabase() AND storage_policy = 'record')",
        )
        .fetch_all()
        .await
        .unwrap();
    let parts: Vec<Part> = parts
        .into_iter()
        .map(|(tbl, partition, min_block, max_block, rows)| Part {
            tbl,
            partition,
            min_block,
            max_block,
            rows: i64::try_from(rows).unwrap(),
        })
        .collect();
    assert!(!parts.is_empty());
    part_snapshot::replace(db.postgres(), SystemTime::now(), &parts)
        .await
        .unwrap();
}

/// One `samples` row asked at `asked_s`: one insert, so one part of the month of `asked_s`.
async fn sample(db: &TempDb, asked_s: u64) {
    db.clickhouse()
        .query(
            "INSERT INTO samples (relay, session, id, created_at, kind, claim, outcome, asked_at, ins) \
             SELECT 1, 1, unhex(repeat('aa', 32)), 1700000000, 1, 'known', 'served', toDateTime64(?, 3), 20796",
        )
        .bind(asked_s)
        .execute()
        .await
        .unwrap();
}

/// The active parts of `samples` in `partition`, oldest block first.
async fn parts_of(db: &TempDb, partition: &str) -> Vec<String> {
    db.clickhouse()
        .query(
            "SELECT name FROM system.parts WHERE database = currentDatabase() AND table = 'samples' AND active \
             AND partition_id = ? ORDER BY min_block_number",
        )
        .bind(partition)
        .fetch_all()
        .await
        .unwrap()
}

fn uncovered(doc: &DoctorDoc) -> u64 {
    doc.parts.as_ref().map(|p| p.uncovered).unwrap()
}

// Property: each block range of the part snapshot that no active part of its partition holds is a problem (exit 3,
// the finding `parts.uncovered`); a range that a merge joined into a larger part stays covered; a partition that a
// prune dropped since the snapshot is none, and a prune before the snapshot excuses no later loss of the same month.
// With no snapshot the key is absent. Source of truth: the parts of `system.parts` recorded here as maintain records
// them, the parts dropped here by hand, and the `prune_log` rows of the real prune.
#[tokio::test]
async fn uncovered_part_range() {
    let (db, _, _) = super::prune::setup().await;
    let ch = db.clickhouse();
    assert_eq!(doctor(&db).await.1.parts, None);
    snapshot(&db).await;
    let (report, doc) = doctor(&db).await;
    assert_eq!((report.exit_code(), uncovered(&doc)), (0, 0));

    // Three parts of one month of samples in the snapshot, then merged into one: every range is covered.
    let feb = super::prune::month("2025-02").start_s();
    for s in [10, 20, 30] {
        sample(&db, feb + s).await;
    }
    snapshot(&db).await;
    for table in ["events", "sightings", "samples"] {
        ch.query(&format!("OPTIMIZE TABLE {table} FINAL"))
            .execute()
            .await
            .unwrap();
    }
    assert_eq!(parts_of(&db, "202502").await.len(), 1);
    assert_eq!(uncovered(&doctor(&db).await.1), 0);

    // The prune drops the months before M from three tables after the snapshot: none is uncovered.
    super::prune::prune_m(db.store()).await.unwrap();
    let (report, doc) = doctor(&db).await;
    assert_eq!((report.exit_code(), uncovered(&doc)), (0, 0));

    // A hole: three parts of one month, the middle one lost.
    let mar = super::prune::month("2025-03").start_s();
    for s in [10, 20, 30] {
        sample(&db, mar + s).await;
    }
    snapshot(&db).await;
    let middle = parts_of(&db, "202503").await.remove(1);
    ch.query(&format!("ALTER TABLE samples DROP PART '{middle}'"))
        .execute()
        .await
        .unwrap();
    let (report, doc) = doctor(&db).await;
    assert_eq!((report.exit_code(), uncovered(&doc)), (3, 1));
    assert!(
        doc.findings.iter().any(|f| f.key == "parts.uncovered"),
        "{:?}",
        doc.findings
    );
    assert!(report.text().contains(" · uncovered block ranges 1 error:"));

    // A month that comes back after the prune and is then lost: the prune came before this snapshot, so it counts.
    let nov = super::prune::month("2024-11").start_s();
    sample(&db, nov + 10).await;
    snapshot(&db).await;
    ch.query("ALTER TABLE samples DROP PARTITION ID '202411'")
        .execute()
        .await
        .unwrap();
    let (report, doc) = doctor(&db).await;
    assert_eq!((report.exit_code(), uncovered(&doc)), (3, 1));
}

// Property (race): a merge or a prune while doctor reads leaves no range uncovered. Merges run in a loop beside 20
// runs of doctor; a prune stopped after its step 2 (sightings and samples dropped, events not yet) is read by doctor
// with the prune warning and no uncovered range. Source of truth: the snapshot taken before both, and the rule that a
// merge only joins ranges (docs/spec/cli.md#doctor, `parts`).
#[tokio::test]
async fn parts_read_beside_merges_and_a_prune() {
    let (db, _, _) = super::prune::setup().await;
    let jan = super::prune::month("2025-01").start_s();
    for s in 0..6 {
        sample(&db, jan + s).await;
    }
    snapshot(&db).await;
    let merger = another_store(&db).await;
    let ch = db.clickhouse().clone();
    let merges = tokio::spawn(async move {
        for s in 6..26 {
            ch.query(
                "INSERT INTO samples (relay, session, id, created_at, kind, claim, outcome, asked_at, ins) \
                 SELECT 1, 1, unhex(repeat('aa', 32)), 1700000000, 1, 'known', 'served', toDateTime64(?, 3), 20796",
            )
            .bind(jan + s)
            .execute()
            .await
            .unwrap();
            ch.query("OPTIMIZE TABLE samples FINAL")
                .execute()
                .await
                .unwrap();
        }
        drop(merger);
    });
    for _ in 0..20 {
        assert_eq!(uncovered(&doctor(&db).await.1), 0);
    }
    merges.await.unwrap();

    let store = another_store(&db).await;
    let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
    let during = seen.clone();
    let reader = another_store(&db).await;
    prune::before_awaiting_after(
        &store,
        super::prune::month(super::prune::M),
        History::LiveOnly,
        2,
        async move {
            let doc = run_waiting(&reader, Duration::ZERO).await.unwrap();
            *during.lock().unwrap() = Some(doc);
        },
    )
    .await
    .unwrap();
    let doc = seen.lock().unwrap().take().unwrap();
    assert_eq!(uncovered(&doc), 0);
    assert!(doc.prune.is_some());
    assert!(doc.ok, "{:?}", doc.findings);
}

// Property (restricted): a ClickHouse user that may not read `system.detached_parts` gets no document and the
// engine's ACCESS_DENIED that names the table, never a 0 for a check it could not do. Source of truth: the grants of
// the user `census` in the migrations, which name no system table.
#[tokio::test]
async fn detached_read_denied_is_an_error() {
    let db = TempDb::new().await;
    record(&db, &synthetic(3)).await;
    let census = db.store_as("census").await;
    let e = run_waiting(&census, NO_BOUND).await.unwrap_err();
    let text = e.to_string();
    assert!(
        text.contains("ACCESS_DENIED") && text.contains("system.detached_parts"),
        "{text}"
    );
    assert_eq!(e.exit_code(), 1);
}

// Property (race): while a prune action is `running` in `prune_log` (here one killed after its step 2: the sightings
// of the months before M dropped, their events not yet), `check_day` stores no row, since its counts hold what the
// action removed in part; after the action is finished, the same day is stored with 0. Source of truth: the `running`
// row of the real prune, the record of `setup` (every body with its sightings, insert day D), and
// docs/spec/data.md#prune-restart.
#[tokio::test]
async fn check_day_waits_for_a_running_prune() {
    let (db, _, _) = super::prune::setup().await;
    let m = super::prune::month(super::prune::M);
    prune::before_killed_after(&another_store(&db).await, m, History::LiveOnly, 2)
        .await
        .unwrap();
    assert_eq!(closed_days(db.store(), D + 1).await.unwrap(), vec![D]);
    assert_eq!(
        check_day(db.store(), D, SystemTime::now()).await.unwrap(),
        None
    );
    assert_eq!(stored_rows(&db).await, Vec::new());

    prune::finish_running(db.store()).await.unwrap();
    assert_eq!(check_closed(&db, D + 1).await, vec![D]);
    assert!(stored_rows(&db).await.iter().all(|(_, _, v)| *v == 0));
}
