//! `doctor` (docs/spec/cli.md#doctor): the six invariants of docs/spec/data.md#write-chain, the document and its
//! committed schema.

use bigbrotr_core::url::canonical;
use bigbrotr_core::{Access, Event, Level, Method, RelayId, SessionId};
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::dedupe::Seen;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bigbrotr_store::Store;
use bigbrotr_store::chain::{self, Inputs};
use bigbrotr_store::ops::doctor::{
    Args, Day, DoctorDoc, Finding, Invariants, RECONCILE, Severity, broken_parts, closed_days,
    is_closed, off_days, put_checks, run_with,
};
use bigbrotr_store::ops::prune::{self, History};
use bigbrotr_store::ops::{Hooks, OpsCmd, OpsReport, compact};
use bigbrotr_store::pg::SessionIds;
use bigbrotr_store::pg::rows::epoch_journal::{self, Entry, Journal, PART};
use bigbrotr_store::pg::rows::invariant_day::{self, Check, Invariant};
use bigbrotr_store::pg::rows::part_snapshot::{self, Part};
use bigbrotr_store::testkit::{Manual, TempDb};
use bigbrotr_store::writer::{
    Block, Checkpoint, Epoch, ImportSighting, Lanes, SessionMethod, SessionRow, Writer,
};
use serde_json::Value;

use super::{
    SHARE_6GB, SHARE_8GB, SHARE_32GB, W_MS, another_store, copy, json, record, schema_errors,
    session,
};

/// `doctor --full`: no day job runs in these tests, so no closed day has a stored check, and a plain run does not count it.
async fn doctor(db: &TempDb) -> (OpsReport, DoctorDoc) {
    let report = OpsCmd::Doctor {
        full: true,
        strict: false,
        report: false,
        probe: false,
        facts: Default::default(),
    }
    .run(db.store())
    .await
    .unwrap();
    let doc = match &report {
        OpsReport::Doctor(d) => (**d).clone(),
        other => panic!("not a doctor document: {other:?}"),
    };
    (report, doc)
}

/// The faults, one per invariant, and the key each one must raise.
const FAULTS: [(&str, &str); 7] = [
    ("sighting with no event", "sightings_without_event"),
    ("event with no sighting", "events_without_sighting"),
    ("session past W", "sessions_beyond_data"),
    (
        "history session past the W of history",
        "sessions_beyond_data",
    ),
    ("cursor past W", "cursors_beyond_acknowledged"),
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
        // Before the W of the live lane, which says nothing of the rows of history.
        "history session past the W of history" => {
            let id = ids.next().await.unwrap();
            let mut epoch = bigbrotr_store::testkit::epoch(2);
            epoch.push_session(bigbrotr_store::writer::SessionRow {
                ended_ms: W_MS - 1_000,
                ..session(id, relays[0], SessionMethod::Neg)
            });
            bigbrotr_store::testkit::seal(&mut epoch, super::SEAL_MS + 2_000, W_MS - 2_000);
            db.writers().await.bulk.commit(&epoch).await.unwrap();
        }
        "cursor past W" => {
            pg.execute(
                "UPDATE cursor SET pos = $2 WHERE relay = $1",
                &[&i32::try_from(relay).unwrap(), &(W_MS + 1_000)],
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
// at 0 and exits 0; a sighting of an import is counted, and its placeholder relay is no relay with sightings
// (docs/spec/cli.md#import). Source of truth: the faults planted here with SQL, one rule of
// docs/spec/data.md#write-chain each, on a record written by the writer.
#[tokio::test]
async fn finds_seeded_faults() {
    let events = synthetic(20);
    let db = TempDb::with_views().await;
    record(&db, &events).await;
    let sql = "INSERT INTO relay (url, norm_version, network, state, state_at, discovered_at, discovered_source) \
               VALUES ('import:x', 1, 'import', 'dormant', now(), now(), 'import:1') \
               RETURNING id, nextval('import_id')";
    let placeholder = db.postgres().query_one(sql, &[]).await.unwrap();
    let run = u16::try_from(placeholder.get::<_, i64>(1)).unwrap();
    let first = Checkpoint::new();
    let import = db.store().import(run.try_into().unwrap(), &first);
    let mut import = import.await.unwrap();
    let mut block = Block::default();
    block.push_sighting(ImportSighting {
        id: events[0].id,
        created_at: events[0].created_at,
        kind: events[0].kind,
        relay: RelayId(u32::try_from(placeholder.get::<_, i32>(0)).unwrap()),
        method: Method::Import,
        access: Access::Anon,
        first_seen_ms: W_MS - 1_000,
    });
    import.block(block, |_| Checkpoint::new()).await.unwrap();
    import.finish().await.unwrap();
    let (report, clean) = doctor(&db).await;
    let invariants = clean.invariants.unwrap();
    assert!(
        invariants.list().iter().all(|(_, n)| *n == 0),
        "{invariants:?}"
    );
    assert_eq!(report.exit_code(), 0);
    let data = clean.data.unwrap();
    assert_eq!((data.exact, data.events), (true, 20));

    for (fault, key) in FAULTS {
        let db = TempDb::with_views().await;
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
    }
}

/// Returns when a backend of this database other than the test's own waits on a lock.
pub(crate) async fn waiting(db: &TempDb) {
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
// of session ids, writes their rows, moves W and then two cursors, all after doctor has read
// ClickHouse and before it reads the cursors. Source of truth: the same record read by doctor with no writer, which
// has every invariant at 0, and the write order of docs/spec/data.md#write-chain.
#[tokio::test]
async fn epoch_during_the_run_is_no_fault() {
    let events = synthetic(25);
    let db = TempDb::with_views().await;
    let (relays, _) = record(&db, &events[..20]).await;
    let mut writer = db.writer().await;
    let (doctor_store, registry) = (another_store(&db).await, another_store(&db).await);

    // The test's connection holds the cursor table: doctor stops at its read of the cursors, and the epoch commits
    // meanwhile. The writer's own transaction would wait on the lock too, so this connection moves the cursors.
    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE cursor IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let mut run = tokio::spawn(async move {
        OpsCmd::Doctor {
            full: true,
            strict: false,
            report: false,
            probe: false,
            facts: Default::default(),
        }
        .run(&doctor_store)
        .await
    });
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
            "INSERT INTO cursor (relay, pos) VALUES ($1, $3), ($2, $3) \
             ON CONFLICT (relay) DO UPDATE SET pos = EXCLUDED.pos",
            &[
                &i32::try_from(relay.0).unwrap(),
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
    // Its chain took the number before its first row.
    let open = "INSERT INTO open_epoch (epoch, writer) VALUES ($1, 'live')";
    db.postgres()
        .execute(open, &[&i64::try_from(number).unwrap()])
        .await
        .unwrap();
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

/// No bound on doctor's wait for the epoch in flight: it ends only by its two events, the epoch acknowledged or
/// the lock gone, so a slow disk makes a test slow and never red. The bound is tested with a wait of 0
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

/// `doctor --full` with `wait` for the epoch in flight, in a task of its own, stopped at its read of `open_epoch`, which
/// comes after its first read of the record: the test's connection holds the table until the test sends `COMMIT`. Without
/// `--full` the closure of the days reads `open_epoch` before the record, and the hold would come too early for the race.
async fn doctor_at_epochs(db: &TempDb, wait: Duration) -> Run {
    let args = Args {
        full: true,
        ..Args::waiting(wait)
    };
    doctor_at_epochs_as(db, another_store(db).await, args).await
}

/// `doctor_at_epochs` with `args` and with `store`, whose ClickHouse user can be another one.
async fn doctor_at_epochs_as(db: &TempDb, store: Store, args: Args) -> Run {
    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE open_epoch IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let mut run = tokio::spawn(async move {
        run_with(&store, args)
            .await
            .map(|d| OpsReport::Doctor(Box::new(d)))
    });
    tokio::select! {
        () = within("doctor reads open_epoch", waiting(db)) => {}
        r = &mut run => panic!("doctor ended before it read open_epoch: {r:?}"),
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
/// seals one at each epoch length. So doctor's wait ends whichever epoch was open at its first read, and no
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
    let db = TempDb::with_views().await;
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

    let run = doctor_at_epochs(&db, NO_BOUND).await;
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
    let run = doctor_at_epochs(&db, NO_BOUND).await;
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

/// One closed live session of `relay` that ended at `ended_ms`, as the `sessions` step of an epoch writes it.
async fn session_row(db: &TempDb, id: SessionId, relay: RelayId, ended_ms: i64) {
    let sql = "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, found, missing, \
               remote_ids, bytes, messages, pages, rejected, unserved, tls, status) \
               SELECT ?, ?, 'anon', 'live', '{}', 0, 0, fromUnixTimestamp64Milli(?), fromUnixTimestamp64Milli(?), 0, 0, 0, \
                 0, 0, 0, map(), [], 'verified', 'ok'";
    let row = db.clickhouse().query(sql).bind(id.0).bind(relay.0);
    row.bind(W_MS).bind(ended_ms).execute().await.unwrap();
}

// Property (docs/spec/cli.md#doctor): a session after W is no fault while its epoch is in flight. Its row is in
// ClickHouse and its epoch is not acknowledged when doctor reads W; doctor waits for that epoch and counts 0. A session
// after W that stays there counts 1, also beside a collect that lives. Source of truth: the write order of
// docs/spec/data.md#write-chain, and the W that each epoch here moves.
#[tokio::test]
async fn a_session_of_the_epoch_in_flight_is_no_fault() {
    let db = TempDb::with_views().await;
    let (relays, _) = record(&db, &synthetic(5)).await;
    let collect = another_store(&db).await;
    let _collect = collect.collect_lock().await.unwrap();
    let mut writer = db.writer().await;
    let mut ids = writer.session_ids();
    session_row(&db, ids.next().await.unwrap(), relays[0], W_MS + 1_000).await;
    let open = "INSERT INTO open_epoch (epoch, writer) VALUES (2, 'live')";
    db.postgres().execute(open, &[]).await.unwrap();
    let run = doctor_at_epochs(&db, NO_BOUND).await;
    db.postgres().batch_execute("COMMIT").await.unwrap();
    let mut epoch = bigbrotr_store::testkit::epoch(2);
    bigbrotr_store::testkit::seal(&mut epoch, super::SEAL_MS + 2_000, W_MS + 2_000);
    writer.commit(&epoch).await.unwrap();
    let (report, next) = collect_lives_until(run, &mut writer, 3).await;
    assert_eq!(counts(&report), Invariants::default().list().to_vec());
    assert_eq!(report.exit_code(), 0);

    session_row(&db, ids.next().await.unwrap(), relays[0], W_MS + 60_000).await;
    let run = doctor_at_epochs(&db, NO_BOUND).await;
    db.postgres().batch_execute("COMMIT").await.unwrap();
    let (report, _) = collect_lives_until(run, &mut writer, next).await;
    assert_eq!(counts(&report), only("sessions_beyond_data", 1));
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
    let db = TempDb::with_views().await;
    let (relays, mut ids) = record(&db, &events[..20]).await;
    let collect = another_store(&db).await;
    let collect = collect.collect_lock().await.unwrap();
    let mut writer = db.writer().await;
    half_written(&db, &mut writer, &events[20..], relays[0]).await;
    plant(&db, "event with no sighting", &relays, &mut ids).await;

    let run = doctor_at_epochs(&db, NO_BOUND).await;
    db.postgres().batch_execute("COMMIT").await.unwrap();
    drop((collect, writer));
    let report = within("doctor ends after the session of collect is gone", run)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(counts(&report), only("events_without_sighting", 1));
    assert_eq!(cut_warnings(&report), truth(&db).await.1);
    assert_eq!(cut_warnings(&report), [cut_text(2, 5)]);
    // The kill was no clean stop: the day of its last batch stays open.
    assert_eq!(
        unclean_warnings(&report),
        [unclean_text("2026-12-09", "2026-12-09 23:54:59")]
    );
    assert_eq!(report.exit_code(), 3);

    let doc = json(&report);
    for e in &events {
        for bytes in [e.id.0, e.pubkey.0] {
            let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            assert!(!doc.contains(&hex), "{hex}");
        }
    }
}

// Property: an epoch that is still in flight when the wait ends gives no document, so no invariant is printed as a 0
// that was not checked: doctor fails with `EpochInFlight`, exit 1, and the message names the epoch in
// flight, so a second run shows whether it is the same one. A real fault beside an epoch of either lane in flight gives the same error at the bound, never a 0; beside a
// live collect with none in flight it is counted at once. The bound decides nothing else: with the same wait of 0, an
// acknowledged epoch counts 0, and a collect that is gone (no session on the lock) leaves a count, not an error. Source
// of truth: docs/spec/cli.md#exit-codes (1: a retry later can succeed) and
// #output (not measured is never 0), the epoch held here between its steps while a store holds the collect lock, and
// the row planted here with SQL.
#[tokio::test]
async fn epoch_in_flight_past_the_wait_is_exit_1() {
    let in_flight = |e: &bigbrotr_store::Error| match e {
        bigbrotr_store::Error::EpochInFlight { epoch, waited_s: 0 } => *epoch,
        other => panic!("{other:?}"),
    };
    let events = synthetic(25);
    let db = TempDb::with_views().await;
    let (relays, _) = record(&db, &events[..20]).await;
    let collect = another_store(&db).await;
    let collect = collect.collect_lock().await.unwrap();
    let mut writer = db.writer().await;
    let epoch = half_written(&db, &mut writer, &events[20..], relays[0]).await;
    let newest: i64 = db
        .postgres()
        .query_one("SELECT max(epoch) FROM batch WHERE writer = 'live'", &[])
        .await
        .unwrap()
        .get(0);

    let e = run_with(db.store(), Args::waiting(Duration::ZERO))
        .await
        .unwrap_err();
    assert_eq!(in_flight(&e), Some(newest + 1));
    assert_eq!(e.exit_code(), 1);
    assert!(
        e.to_string().starts_with(&format!(
            "epoch {} of collect is still in flight after 0 s",
            newest + 1
        )),
        "{e}"
    );

    release(&db).await;
    writer.commit(&epoch).await.unwrap();
    let after = run_with(db.store(), Args::waiting(Duration::ZERO))
        .await
        .unwrap();
    assert_eq!(after.invariants.unwrap(), Invariants::default());

    plant(
        &db,
        "event with no sighting",
        &relays,
        &mut writer.session_ids(),
    )
    .await;
    let report = OpsReport::Doctor(Box::new(
        run_with(db.store(), Args::waiting(Duration::ZERO))
            .await
            .unwrap(),
    ));
    assert_eq!(counts(&report), only("events_without_sighting", 1));
    // With an epoch of history in flight, the body can be one of it.
    db.postgres()
        .execute(
            "INSERT INTO open_epoch (epoch, writer) VALUES ($1, 'bulk')",
            &[&(newest + 2)],
        )
        .await
        .unwrap();
    let e = run_with(db.store(), Args::waiting(Duration::ZERO))
        .await
        .unwrap_err();
    assert_eq!(in_flight(&e), Some(newest + 2));

    // Collect is gone: the bound is not reached, and the planted body is a fault with its count.
    drop(collect);
    collect_gone(&db).await;
    let report = OpsReport::Doctor(Box::new(
        run_with(db.store(), Args::waiting(Duration::ZERO))
            .await
            .unwrap(),
    ));
    assert_eq!(counts(&report), only("events_without_sighting", 1));
    assert_eq!(report.exit_code(), 3);
}

/// The rows of `events` and `sightings`, each once: a start leaves a second copy until a merge (docs/spec/flow.md#doubt).
async fn data_counts(db: &TempDb) -> (u64, u64) {
    db.clickhouse()
        .query("SELECT assumeNotNull((SELECT count() FROM events FINAL)), assumeNotNull((SELECT count() FROM sightings FINAL))")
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

    let clean = TempDb::with_views().await;
    let (report, _) = doctor(&clean).await;
    let value = check(&report);
    assert_eq!(report.exit_code(), 0);
    assert_eq!(value["ok"], true);
    assert_eq!(value["data"]["events"], 0);
    assert_eq!(value["findings"], serde_json::json!([]));
    assert!(
        value["invariants"]
            .as_object()
            .unwrap()
            .values()
            .all(|n| n == 0)
    );
    assert_eq!(value["detached_parts"], 0);
    for absent in [
        "events_kept_by_prune",
        "invariants_checked_to",
        "parts",
        "prune",
    ] {
        assert!(value.get(absent).is_none(), "{absent}");
    }
    assert_eq!(
        value["summary"],
        serde_json::json!({"ok": 11, "warn": 0, "fail": 0})
    );

    let stored = TempDb::with_views().await;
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

    let faulty = TempDb::with_views().await;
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
pub(super) const DAY_MS: i64 = 86_400_000;

/// `doctor` on the insert day `today` with no bound on the wait, as `--full` when `full`; its exit code and document.
pub(super) async fn doctor_on(db: &TempDb, today: Day, full: bool) -> (u8, DoctorDoc) {
    let doc = run_with(
        db.store(),
        Args {
            today,
            full,
            ..Args::waiting(NO_BOUND)
        },
    )
    .await
    .unwrap();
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

/// Stores the checks of the insert day `day` by a count of the tests, in the place of the day job.
async fn check(db: &TempDb, day: Day) {
    let of_day = u16::try_from(day).unwrap();
    let off = off_days(db.store(), (of_day, of_day)).await.unwrap() == [of_day];
    let mut found = Vec::new();
    for (name, faults) in [
        (
            Invariant::SightingsWithoutEvent,
            format!(
                "SELECT count() FROM (SELECT created_at, id FROM sightings GROUP BY created_at, id HAVING min(ins) = {day}) \
                 WHERE (created_at, id) NOT IN (SELECT created_at, id FROM events)"
            ),
        ),
        (
            Invariant::EventsWithoutSighting,
            format!(
                "SELECT uniqExact(created_at, id) FROM events WHERE ins = {day} AND NOT {off} \
                   AND (created_at, id) NOT IN (SELECT created_at, id FROM sightings) \
                   AND (ins, created_at, id) NOT IN (SELECT ins, created_at, id FROM prune_kept) \
                   AND _partition_id NOT IN (SELECT toString(arrayJoin(JSONExtract(arg, 'Array(UInt32)'))) \
                                             FROM prune_log FINAL WHERE what = 'provenance')"
            ),
        ),
    ] {
        let n: u64 = db.clickhouse().query(&faults).fetch_one().await.unwrap();
        found.push((day, name, n));
    }
    put_checks(
        db.store(),
        day..=day,
        &found,
        SystemTime::now(),
        Duration::ZERO,
    )
    .await
    .unwrap();
}

/// Checks every day that `closed_days` gives at `today`; returns those days.
pub(super) async fn check_closed(db: &TempDb, today: Day) -> Vec<Day> {
    let days = closed_days(db.store(), today).await.unwrap();
    for &day in &days {
        check(db, day).await;
    }
    days
}

/// An empty epoch of each lane of collect sealed on the insert day `ins`: their `batch` rows, `2 n` and `2 n + 1`.
async fn batches_on(writers: &mut Lanes<Writer>, n: u64, ins: Day) {
    batch_on(&mut writers.live, 2 * n, ins).await;
    batch_on(&mut writers.bulk, 2 * n + 1, ins).await;
}

/// An empty epoch of a lane of collect sealed on the insert day `ins`: its `batch` row.
async fn batch_on(writer: &mut Writer, number: u64, ins: Day) {
    let mut epoch = bigbrotr_store::testkit::epoch(number);
    let at = i64::from(ins) * DAY_MS + 1_000;
    bigbrotr_store::testkit::seal(&mut epoch, at, at - 1_000);
    writer.commit(&epoch).await.unwrap();
}

/// Runs both chains of collect on new writers of `store` whose input is closed at once, with their clock at second 1 of
/// the insert day `ins`: each seals one empty epoch on `ins`, acknowledges it and ends normally, which sets the
/// clean-stop mark.
async fn clean_end_on(store: &Store, ins: Day) {
    let lock = store.collect_lock().await.unwrap();
    let clock = Arc::new(Manual::new(i64::from(ins) * DAY_MS + 1_000));
    let inputs = || Inputs {
        clock: clock.clone(),
        ..Inputs::default()
    };
    let mut writers = store.collect_writers(lock).await.unwrap();
    writers.live = writers.live.with_inputs(inputs());
    writers.bulk = writers.bulk.with_inputs(inputs());
    let (rows, items) = chain::queues(&writers);
    drop(rows);
    let acks = Lanes::each(|_| tokio::sync::watch::Sender::new(None));
    let closed = tokio::sync::mpsc::unbounded_channel().0;
    within("the chains end", chain::run(items, writers, acks, closed))
        .await
        .unwrap();
}

// Property: for collect, day d closes only at a `batch` row of each lane with `ins` > d or while the clean-stop mark is
// set. Where collect never ran the mark is set, so the days of a finished import close as they end, and d is closed at
// d + 1. With the mark false, d stays open while collect has no such row, with the collect lock held and with it free
// (a writer dropped without its clean end), also with no `batch` row of collect at all; it closes at such a row, and a
// day that no row closes closes once a chain ends normally; the next take of the lock clears the mark, and the day is
// open again. A day that has not ended is never closed. A running import keeps the day open the same way while it holds
// its own job lock, and with that lock free while its number is open, which no release takes before the engine has ended
// the insert of the dead process; with neither, a run that nobody ended closes the day. The days come oldest
// first, from the first insert day of the record, and a checked day is not given again; the check of a day that has not
// ended goes. Source of truth: the rule of
// docs/spec/statistics.md#day-job and #clean-stop, the `batch` rows written here on chosen insert days, the mark read
// with `Store::collect_clean`, and the locks taken here.
#[tokio::test]
async fn day_closure() {
    let db = TempDb::new().await;
    assert_eq!(
        closed_days(db.store(), D + 5).await.unwrap(),
        Vec::<Day>::new()
    );
    // Collect never ran: the rows of day D are of an import that is done, and D closes when it has ended.
    body(&db, D, 0x0a).await;
    db.postgres()
        .batch_execute(
            "INSERT INTO job (name, state) VALUES ('import:1', 'done'); \
             INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) VALUES (1, 'import:1', now(), 20796, 1, 1)",
        )
        .await
        .unwrap();
    assert!(db.store().collect_clean().await.unwrap());
    assert_eq!(closed_days(db.store(), D).await.unwrap(), Vec::<Day>::new());
    assert_eq!(closed_days(db.store(), D + 1).await.unwrap(), vec![D]);
    // The first collect took its lock and went with no clean end and no batch row: the mark is false, the lock free,
    // and nothing is closed.
    let collect = another_store(&db).await;
    drop(collect.collect_lock().await.unwrap());
    collect_gone(&db).await;
    assert!(!db.store().collect_clean().await.unwrap());
    assert_eq!(
        closed_days(db.store(), D + 2).await.unwrap(),
        Vec::<Day>::new()
    );
    let mut writers = collect
        .collect_writers(collect.collect_lock().await.unwrap())
        .await
        .unwrap();
    assert_eq!(
        closed_days(db.store(), D + 2).await.unwrap(),
        Vec::<Day>::new()
    );
    // One lane says nothing of the epoch of the other, which can still have rows of D.
    batch_on(&mut writers.live, 4, D + 1).await;
    assert_eq!(
        closed_days(db.store(), D + 2).await.unwrap(),
        Vec::<Day>::new()
    );
    batch_on(&mut writers.bulk, 5, D + 1).await;
    assert_eq!(closed_days(db.store(), D + 2).await.unwrap(), vec![D]);
    // D + 1 has ended, and collect has no batch after it.
    assert_eq!(closed_days(db.store(), D + 3).await.unwrap(), vec![D]);
    // Day D + 2 has not ended at D + 2.
    batches_on(&mut writers, 3, D + 2).await;
    assert_eq!(
        closed_days(db.store(), D + 2).await.unwrap(),
        vec![D, D + 1]
    );

    // The writer goes with no clean end: the lock is free and the mark false, so D + 2 and D + 3 stay open.
    drop(writers);
    collect_gone(&db).await;
    assert!(!db.store().collect_clean().await.unwrap());
    assert_eq!(
        closed_days(db.store(), D + 4).await.unwrap(),
        vec![D, D + 1]
    );
    // A chain that ends normally after a batch of D + 3: its row closes D + 2, the mark closes D + 3.
    Box::pin(clean_end_on(&collect, D + 3)).await;
    collect_gone(&db).await;
    assert!(db.store().collect_clean().await.unwrap());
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
    // Its process dies in an insert under the number 101: the lock is free, and D + 2 stays open until the engine has
    // ended the insert and the number is released.
    db.postgres()
        .batch_execute("INSERT INTO open_epoch (epoch, writer) VALUES (101, 'import:7')")
        .await
        .unwrap();
    let id = import_id(&db, 7, &token(&db).await);
    insert_of_a_dead_client(&db, db.clickhouse().clone(), &id, 1_800_000_000).await;
    drop(import);
    within("the import lock is free", async {
        let held = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND database = \
                    (SELECT oid FROM pg_database WHERE datname = current_database())";
        while db
            .postgres()
            .query_one(held, &[])
            .await
            .unwrap()
            .get::<_, i64>(0)
            > 0
        {}
    })
    .await;
    assert_eq!(
        closed_days(db.store(), D + 4).await.unwrap(),
        vec![D, D + 1]
    );
    let released = async || {
        let freed = db.store().free_stopped_writers(SystemTime::now()).await;
        let numbers = freed.unwrap().into_iter().map(|(_, n)| n.unwrap());
        numbers.sum::<u64>()
    };
    assert_eq!(released().await, 0);
    kill(&db, &id).await;
    assert_eq!(
        closed_days(db.store(), D + 4).await.unwrap(),
        vec![D, D + 1]
    );
    assert_eq!(released().await, 1);
    assert_eq!(
        closed_days(db.store(), D + 4).await.unwrap(),
        vec![D, D + 1, D + 2, D + 3]
    );

    // The next take clears the mark: D + 3 is open again, and its first batch of a later day closes it.
    let lock = collect.collect_lock().await.unwrap();
    assert_eq!(
        closed_days(db.store(), D + 4).await.unwrap(),
        vec![D, D + 1, D + 2]
    );
    let mut writers = collect.collect_writers(lock).await.unwrap();
    batches_on(&mut writers, 101, D + 4).await;
    assert_eq!(
        closed_days(db.store(), D + 5).await.unwrap(),
        vec![D, D + 1, D + 2, D + 3]
    );

    // Day D checked: the next call starts after it. So it does after a clock that was ahead, whose check says nothing.
    check(&db, D).await;
    check(&db, D + 400).await;
    assert!(!is_closed(db.store(), D + 4, D + 5).await.unwrap());
    assert_eq!(
        closed_days(db.store(), D + 5).await.unwrap(),
        vec![D + 1, D + 2, D + 3]
    );
    assert!(stored_rows(&db).await.iter().all(|row| row.0 == D));
}

/// Epoch `number` with a copy of each of `events` from `relay`, sealed at second 1 of the insert day `ins`.
fn epoch_on(number: u64, events: &[Event], relay: RelayId, ins: Day) -> Epoch {
    let mut epoch = bigbrotr_store::testkit::epoch(number);
    let at = i64::from(ins) * DAY_MS + 1_000;
    for (i, e) in events.iter().enumerate() {
        epoch.push(
            copy(e, relay, at - 500 + i64::try_from(i).unwrap()),
            Seen::New,
        );
    }
    bigbrotr_store::testkit::seal(&mut epoch, at, at - 1_000);
    epoch
}

/// The pids of the sessions that hold the collect lock: one for each lane.
async fn collect_holders(db: &TempDb) -> Vec<i32> {
    db.postgres()
        .query(
            "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
             AND classid = x'6262636f'::bigint::oid AND objid = x'6c6c6563'::bigint::oid",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

// Property (fault injection): a live collect without its lock sessions keeps the day of its sealed epoch open. The
// live writer acknowledged an epoch of day D; it seals one more on D; the backends of both lanes end and PostgreSQL
// refuses their connections, so that epoch fails and the lock is free: D stays open. Connections allowed again, the
// same writer takes the lock again and writes that epoch with `ins` D, then one of D + 1: D closes, its check is
// stored, and the stored check equals `doctor --full`. Under the rule of a free lock D would close before the epoch
// landed. Source of truth: docs/spec/statistics.md#clean-stop, `pg_terminate_backend` and `ALLOW_CONNECTIONS` set here,
// the rows counted with SQL.
#[tokio::test]
async fn lost_session_keeps_day_open() {
    let db = TempDb::with_views().await;
    let relay = super::relays(&db, 1).await[0];
    let events = synthetic(10);
    let collect = another_store(&db).await;
    let mut writers = collect
        .collect_writers(collect.collect_lock().await.unwrap())
        .await
        .unwrap();
    writers
        .live
        .commit(&epoch_on(1, &events[..5], relay, D))
        .await
        .unwrap();
    let sealed = epoch_on(2, &events[5..], relay, D);

    db.allow_connections(false).await;
    let pids = collect_holders(&db).await;
    assert_eq!(pids.len(), 2, "one session for each lane");
    db.postgres()
        .execute(
            "SELECT pg_terminate_backend(pid) FROM unnest($1::integer[]) AS of (pid)",
            &[&pids],
        )
        .await
        .unwrap();
    within("the collect lock is free", async {
        while !collect_holders(&db).await.is_empty() {}
    })
    .await;
    // The retry of the chain: no new connection, so no lock and no row of the epoch.
    for _ in 0..2 {
        assert!(matches!(
            writers.live.commit(&sealed).await,
            Err(bigbrotr_store::Error::Postgres { .. } | bigbrotr_store::Error::Timeout { .. })
        ));
    }
    assert_eq!(data_counts(&db).await, (5, 5));
    assert!(collect_holders(&db).await.is_empty());
    assert!(!db.store().collect_clean().await.unwrap());
    assert_eq!(
        closed_days(db.store(), D + 1).await.unwrap(),
        Vec::<Day>::new()
    );
    assert_eq!(
        closed_days(db.store(), D + 3).await.unwrap(),
        Vec::<Day>::new()
    );

    db.allow_connections(true).await;
    writers.live.commit(&sealed).await.unwrap();
    assert_eq!(data_counts(&db).await, (10, 10));
    assert!(!collect_holders(&db).await.is_empty());
    batches_on(&mut writers, 3, D + 1).await;
    assert_eq!(check_closed(&db, D + 3).await, vec![D]);
    assert_eq!(
        stored_rows(&db).await,
        vec![
            (D, "events_without_sighting".to_owned(), 0),
            (D, "sightings_without_event".to_owned(), 0),
        ]
    );
    let (exit, stored) = doctor_on(&db, D + 3, false).await;
    assert_eq!(stored.invariants_checked_to.as_deref(), Some("2026-12-09"));
    let (full_exit, full) = doctor_on(&db, D + 3, true).await;
    assert_eq!((exit, full_exit), (0, 0));
    assert_eq!(stored.invariants, full.invariants);
}

// Property: a cut epoch keeps its day open. A writer of collect wrote the `events` step of an epoch of D and was
// dropped before its `sightings` step (a constraint refuses them): its journal row stays, the lock is free and D stays
// open. A new writer completes the journal and commits a batch of D + 1: D closes, and its stored check has
// `events_without_sighting` 0. Source of truth: docs/spec/statistics.md#clean-stop ("after an unclean stop the first
// batch of the next start, which first writes the journaled sightings"), the `epoch_journal` rows and the record
// counted with SQL.
#[tokio::test]
async fn journal_keeps_day_open() {
    let db = TempDb::new().await;
    let relay = super::relays(&db, 1).await[0];
    let events = synthetic(5);
    let collect = another_store(&db).await;
    let mut writers = collect
        .collect_writers(collect.collect_lock().await.unwrap())
        .await
        .unwrap();
    batches_on(&mut writers, 1, D).await;
    db.clickhouse()
        .query("ALTER TABLE sightings ADD CONSTRAINT held CHECK relay = 0")
        .execute()
        .await
        .unwrap();
    writers
        .live
        .commit(&epoch_on(4, &events, relay, D))
        .await
        .unwrap_err();
    drop(writers);
    collect_gone(&db).await;
    release(&db).await;
    assert_eq!(journal_rows(&db).await.len(), 1);
    assert_eq!(data_counts(&db).await, (5, 0));
    assert_eq!(
        closed_days(db.store(), D + 2).await.unwrap(),
        Vec::<Day>::new()
    );

    let mut writers = collect
        .collect_writers(collect.collect_lock().await.unwrap())
        .await
        .unwrap();
    assert_eq!(writers.live.complete_journal().await.unwrap().len(), 1);
    assert!(journal_rows(&db).await.is_empty());
    assert_eq!(
        closed_days(db.store(), D + 2).await.unwrap(),
        Vec::<Day>::new()
    );
    batches_on(&mut writers, 3, D + 1).await;
    assert_eq!(check_closed(&db, D + 2).await, vec![D]);
    assert_eq!(data_counts(&db).await, (5, 5));
    assert_eq!(
        stored_rows(&db).await,
        vec![
            (D, "events_without_sighting".to_owned(), 0),
            (D, "sightings_without_event".to_owned(), 0),
        ]
    );
}

/// A collect that took its lock, so the clean-stop mark is false, and went with no clean end. The rows of
/// `TempDb::writer` can follow: that writer takes no lock and leaves the mark as it is.
async fn collect_ran(db: &TempDb) {
    drop(db.store().collect_lock().await.unwrap());
    collect_gone(db).await;
}

// Property: doctor checks every open day on the record, not only today. With D - 1 and D open (collect stopped with
// no clean end after a batch of D - 1) and a sighting with no event seeded on D - 1, doctor on day D finds it by the
// direct check: exit 3, `sightings_without_event` 1, no stored check and no stored day in the finding. Source of truth:
// docs/spec/statistics.md#clean-stop ("`doctor` checks them directly"), the fault seeded here with SQL on D - 1.
#[tokio::test]
async fn open_days_checked() {
    let db = TempDb::with_views().await;
    collect_ran(&db).await;
    batches_on(&mut db.writers().await, 1, D - 1).await;
    lone_sighting(&db, D - 1, 0xa3).await;
    assert_eq!(closed_days(db.store(), D).await.unwrap(), Vec::<Day>::new());
    let (exit, doc) = doctor_on(&db, D, false).await;
    assert_eq!((exit, record_checks(&doc)), (3, (1, 0)));
    assert_eq!(doc.invariants_checked_to, None);
    assert!(stored_rows(&db).await.is_empty());
    let finding = doc
        .findings
        .iter()
        .find(|f| f.key == "invariants.sightings_without_event")
        .unwrap();
    assert!(!finding.detail.contains("stored"), "{finding:?}");
}

// Property (restricted): the day closure reads no system table of ClickHouse. As the user `census`, which has no grant
// on `system.processes` (its read is ACCESS_DENIED), `closed_days` closes D and D + 1 where collect never ran, no day
// after a collect that went with no clean end, and both again after a clean stop. Source of truth: the grants of
// migrations/clickhouse, the lock taken and the mark set by a chain that ends normally here.
#[tokio::test]
async fn closure_as_census() {
    let db = TempDb::new().await;
    let census = db.store_as("census").await;
    let e = census.chain_inserts_running().await.unwrap_err();
    assert!(e.to_string().contains("ACCESS_DENIED"), "{e}");
    body(&db, D, 0x0b).await;
    assert_eq!(closed_days(&census, D + 2).await.unwrap(), vec![D, D + 1]);
    collect_ran(&db).await;
    assert_eq!(
        closed_days(&census, D + 2).await.unwrap(),
        Vec::<Day>::new()
    );
    Box::pin(clean_end_on(db.store(), D + 1)).await;
    assert_eq!(closed_days(&census, D + 2).await.unwrap(), vec![D, D + 1]);
}

/// The key of the warning `collect-unclean-stop`: the open days start after `invariants_checked_to`.
const UNCLEAN_KEY: &str = "invariants_checked_to";

/// The `collect-unclean-stop` text of docs/spec/cli.md#doctor: the first open day and the time of the last batch.
fn unclean_text(day: &str, batch_at: &str) -> String {
    format!(
        "insert days from {day} are open: collect stopped without a clean stop after its batch of {batch_at} UTC and \
         has not started since; its next start closes them"
    )
}

/// The details of the `collect-unclean-stop` warnings of a doctor report.
fn unclean_warnings(report: &OpsReport) -> Vec<String> {
    let OpsReport::Doctor(doc) = report else {
        panic!("not a doctor document: {report:?}")
    };
    doc.findings
        .iter()
        .filter(|f| f.key == UNCLEAN_KEY)
        .map(|f| {
            assert_eq!(f.severity, Severity::Warning, "{f:?}");
            assert_eq!(
                f.fix,
                ["docker compose up -d --no-recreate collect"],
                "{f:?}"
            );
            f.detail.clone()
        })
        .collect()
}

// Property: doctor names an unclean stop. The mark false, the collect lock free and the last batch of collect on
// D - 1 (W at 00:00:00 of D - 1): one warning that names D - 1, the time of that batch and the fix `docker compose
// start collect`, exit 0, and D - 1 is open. With the lock held, or with the mark set, no such warning; nor with the
// last batch of today, nor with no batch row of collect (docs/spec/cli.md#doctor). Source of truth: docs/spec/cli.md#doctor (`collect-unclean-stop`), the `batch` rows written
// here, the lock and the mark set here.
#[tokio::test]
async fn unclean_stop_named() {
    let db = TempDb::with_views().await;
    let doctor_at = async |today: Day| {
        let doc = run_with(
            db.store(),
            Args {
                today,
                full: false,
                ..Args::waiting(NO_BOUND)
            },
        )
        .await
        .unwrap();
        OpsReport::Doctor(Box::new(doc))
    };
    collect_ran(&db).await;
    // No batch row of collect: nothing to name.
    assert!(unclean_warnings(&doctor_at(D).await).is_empty());
    batches_on(&mut db.writers().await, 1, D - 2).await;
    batches_on(&mut db.writers().await, 2, D - 1).await;
    let report = doctor_at(D).await;
    assert_eq!(
        unclean_warnings(&report),
        [unclean_text("2026-12-08", "2026-12-08 00:00:00")]
    );
    assert_eq!(report.exit_code(), 0);
    assert_eq!(closed_days(db.store(), D).await.unwrap(), Vec::<Day>::new());

    let collect = another_store(&db).await;
    let lock = collect.collect_lock().await.unwrap();
    assert!(unclean_warnings(&doctor_at(D).await).is_empty());
    drop(lock);
    collect_gone(&db).await;
    assert_eq!(unclean_warnings(&doctor_at(D).await).len(), 1);
    // The last batch of today: no day before today waits for collect.
    assert!(unclean_warnings(&doctor_at(D - 1).await).is_empty());

    super::clean_stop(&db).await;
    let report = doctor_at(D).await;
    assert!(unclean_warnings(&report).is_empty());
    assert_eq!(report.exit_code(), 0);
}

// Property: an import whose process ended with open blocks is a warning that names the run, how many and since when, and
// exit 0; an import that runs, and an open number of collect, are none. Source of truth: the rows and the lock of this
// test, docs/spec/cli.md#doctor.
#[tokio::test]
async fn an_import_that_left_blocks_open_is_named() {
    let db = TempDb::with_views().await;
    collect_ran(&db).await;
    let warnings = |doc: &DoctorDoc| -> Vec<String> {
        let of = doc.findings.iter().filter(|f| f.key == "imports");
        of.map(|f| {
            assert_eq!(f.severity, Severity::Warning);
            f.detail.clone()
        })
        .collect()
    };
    let open = format!(
        "INSERT INTO open_epoch VALUES ({W_MS}, 'live'), ({W_MS} + 1000, 'import:7'), ({W_MS} + 2000, 'import:7'), \
                                       ({W_MS} + 3000, 'import:8')"
    );
    db.postgres().batch_execute(&open).await.unwrap();
    let runs = pg_session(&db).await;
    let lock = "SELECT pg_advisory_lock(hashtext('import:8')::bigint)";
    runs.batch_execute(lock).await.unwrap();
    let (report, doc) = doctor(&db).await;
    let named = warnings(&doc);
    assert_eq!(named.len(), 1, "{named:?}");
    let begins =
        "import:7 ended in the middle of a write: 2 of its blocks are open, the first since ";
    assert!(named[0].starts_with(begins), "{named:?}");
    assert_eq!(report.exit_code(), 0);
    drop(runs);
    let closed = "DELETE FROM open_epoch WHERE writer = 'import:7'";
    db.postgres().batch_execute(closed).await.unwrap();
    while warnings(&doctor(&db).await.1).is_empty() {}
}

// Property: a collect that starts in the pause of a prune is no unclean stop. Collect stopped cleanly after a batch of
// D - 1; a session holds `prune_pause`; a start of collect takes the collect lock, which clears the clean-stop mark,
// and frees it to wait for the end of the pause: doctor on D gives no `collect-unclean-stop`, and exit 0. Restricted:
// with the pause over and collect not back, the same state is the warning again. Source of truth:
// docs/spec/collect.md#prune-pause (step 4), docs/spec/cli.md#doctor, the locks and the `batch` row of this test, and
// the mark read with SQL.
#[tokio::test]
async fn no_unclean_stop_in_a_prune_pause() {
    let db = TempDb::with_views().await;
    let unclean = async || {
        let (exit, doc) = doctor_on(&db, D, false).await;
        assert_eq!(exit, 0, "{doc:?}");
        unclean_warnings(&OpsReport::Doctor(Box::new(doc)))
    };
    batches_on(&mut db.writers().await, 1, D - 1).await;
    super::clean_stop(&db).await;
    assert_eq!(unclean().await, Vec::<String>::new());

    let pause = pg_session(&db).await;
    pause
        .batch_execute("SELECT pg_advisory_lock(hashtext('prune_pause'))")
        .await
        .unwrap();
    let collect = another_store(&db).await;
    drop(collect.collect_lock().await.unwrap());
    collect_gone(&db).await;
    let clean: bool = db
        .postgres()
        .query_one("SELECT clean FROM collect_stop", &[])
        .await
        .unwrap()
        .get(0);
    assert!(!clean, "the take of the lock clears the mark");
    assert_eq!(unclean().await, Vec::<String>::new());

    pause
        .batch_execute("SELECT pg_advisory_unlock(hashtext('prune_pause'))")
        .await
        .unwrap();
    assert_eq!(
        unclean().await,
        [unclean_text("2026-12-08", "2026-12-08 00:00:00")]
    );
}

/// A PostgreSQL session of its own on the database of `db`; dropping it ends the session.
pub(super) async fn pg_session(db: &TempDb) -> tokio_postgres::Client {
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
    let db = TempDb::with_views().await;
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

// Property: a closed day that no pass has checked is said and not read: a fault on it is in no count, the document
// names the days, and from the second one on a warning does too, since one waits some minutes each night; `--full`
// reads the days itself. Source of truth: docs/spec/cli.md#doctor, the fault seeded here with SQL.
#[tokio::test]
async fn closed_days_not_checked_are_said() {
    let db = TempDb::with_views().await;
    record(&db, &synthetic(5)).await;
    lone_sighting(&db, D, 0xa1).await;
    let left = |doc: &DoctorDoc| {
        let days = doc.invariants_not_checked.as_ref();
        days.map(|days| format!("{} {}", days.from, days.to))
    };
    let said = |doc: &DoctorDoc| -> Vec<bool> {
        let of = doc.findings.iter();
        of.filter(|f| f.key == "invariants_not_checked")
            .map(|f| f.severity == Severity::Warning)
            .collect()
    };
    let (exit, doc) = doctor_on(&db, D + 1, false).await;
    assert_eq!((exit, record_checks(&doc)), (0, (0, 0)));
    assert_eq!(left(&doc).as_deref(), Some("2026-12-09 2026-12-09"));
    assert_eq!(said(&doc), Vec::<bool>::new());
    let (exit, doc) = doctor_on(&db, D + 2, false).await;
    assert_eq!((exit, record_checks(&doc)), (0, (0, 0)));
    assert_eq!(left(&doc).as_deref(), Some("2026-12-09 2026-12-10"));
    assert_eq!(said(&doc), [true]);
    let (exit, full) = doctor_on(&db, D + 2, true).await;
    assert_eq!((exit, record_checks(&full), left(&full)), (3, (1, 0), None));
    check_closed(&db, D + 2).await;
    let (exit, doc) = doctor_on(&db, D + 2, false).await;
    assert_eq!((exit, record_checks(&doc), left(&doc)), (3, (1, 0), None));
}

// Property: an event with no sighting is a fault, but not from the day on which the import of a folder started that has
// not ended, on an open day and in `--full`: `doctor` names the import and exits 0. An event of the day before is one still,
// and that of the import once the import has ended with no sighting of it. A file of events, whose blocks have both, holds
// no day back. Source of truth: docs/spec/data.md#write-chain, the bodies seeded here with SQL.
#[tokio::test]
async fn an_import_of_a_folder_that_did_not_end() {
    let db = TempDb::with_views().await;
    let import = |source: &str, state: &str| {
        format!(
            "DELETE FROM job; INSERT INTO job (name, state, started, checkpoint) \
             VALUES ('import:3', '{state}', to_timestamp({}), '{{\"source\": {{\"name\": \"{source}\"}}}}')",
            i64::from(D + 1) * 86_400 + 5
        )
    };
    body(&db, D + 1, 0xb1).await;
    for (source, state, full, exit) in [
        ("export:other", "running", false, 0),
        ("export:other", "running", true, 0),
        ("export:other", "failed", true, 0),
        ("export:other", "done", true, 3),
        ("jsonl:file", "running", false, 3),
    ] {
        let job = import(source, state);
        db.postgres().batch_execute(&job).await.unwrap();
        let (code, doc) = doctor_on(&db, D + 1, full).await;
        let case = format!("{source} {state} {full}: {:?}", doc.findings);
        assert_eq!(
            (code, record_checks(&doc).1),
            (exit, u64::from(exit > 0)),
            "{case}"
        );
        let named = |f: &Finding| f.detail.starts_with("import:3 has not ended");
        assert_eq!(doc.findings.iter().any(named), exit == 0, "{case}");
    }
    let job = import("export:other", "running");
    db.postgres().batch_execute(&job).await.unwrap();
    body(&db, D, 0xb2).await;
    let (code, doc) = doctor_on(&db, D + 1, true).await;
    assert_eq!((code, record_checks(&doc)), (3, (0, 1)));
}

/// The `config_log` row of a start of collect at `at_ms` with `provenance` (`all` or `off`).
pub(super) async fn config_start(db: &TempDb, at_ms: i64, provenance: &str) {
    db.clickhouse()
        .query(
            "INSERT INTO config_log (at, config_hash, provenance, levels) \
             VALUES (fromUnixTimestamp64Milli(?), '', ?, '{}')",
        )
        .bind(at_ms)
        .bind(provenance)
        .execute()
        .await
        .unwrap();
}

// Property (#2161; docs/spec/data.md#write-chain: `events_without_sighting` is checked outside `off` periods): a body
// with no sighting on an insert day that had provenance `off` for any part of it is no fault; one on a day of
// provenance `all` is. The periods: `all` from D 00:00, `off` from D + 1 01:00, `all` from D + 2 00:00, `off` from
// D + 3 01:00 with no end; so D + 1 and D + 3 are `off`, and D + 2, whose day starts as the `off` period ends, is
// `all`. One body with no sighting on each of D to D + 3: with D + 2 and D + 3 open doctor counts the one of D + 2, and
// with `--full` the two of D and D + 2; the stored checks of the closed days hold 1, 0 and 1; doctor then counts 2 from
// them and the open day D + 3. Before the fix every path counted 4. Source of truth: the periods and the bodies written here with SQL,
// and the rule of the spec (provenance `all` on day d). A row of `prune_kept` (docs/spec/data.md#prune-kept)
// takes its own body out of the count and names it: the body of D with the insert day D, and nothing with another day.
#[tokio::test]
async fn provenance_off_days_left_out() {
    let db = TempDb::with_views().await;
    record(&db, &synthetic(5)).await;
    let hour = 3_600_000;
    for (day, after, provenance) in [
        (D, 0, "all"),
        (D + 1, hour, "off"),
        (D + 2, 0, "all"),
        (D + 3, hour, "off"),
    ] {
        config_start(&db, i64::from(day) * DAY_MS + after, provenance).await;
    }
    for (byte, day) in (0xc0..).zip(D..=D + 3) {
        body(&db, day, byte).await;
    }
    let today = D + 3;
    for (today, full, faults) in [(D + 2, false, 1), (today, true, 2)] {
        let (exit, doc) = doctor_on(&db, today, full).await;
        assert_eq!(
            (exit, record_checks(&doc)),
            (3, (0, faults)),
            "--full {full}"
        );
    }
    assert_eq!(check_closed(&db, today).await, vec![D, D + 1, D + 2]);
    let stored: Vec<(Day, i64)> = stored_rows(&db)
        .await
        .into_iter()
        .filter(|(_, name, _)| name == "events_without_sighting")
        .map(|(ins, _, value)| (ins, value))
        .collect();
    assert_eq!(stored, vec![(D, 1), (D + 1, 0), (D + 2, 1)]);
    let (exit, doc) = doctor_on(&db, today, false).await;
    assert_eq!((exit, record_checks(&doc)), (3, (0, 2)));
    assert_eq!(doc.invariants_checked_to.as_deref(), Some("2026-12-11"));

    for (day, faults, kept) in [(D + 2, 2, 1), (D, 1, 2)] {
        let row =
            format!("INSERT INTO prune_kept SELECT {day}, 1700000000, unhex(repeat('c0', 32))");
        db.clickhouse().query(&row).execute().await.unwrap();
        let (exit, doc) = doctor_on(&db, today, true).await;
        assert_eq!((exit, record_checks(&doc)), (3, (0, faults)), "{day}");
        assert_eq!(doc.events_kept_by_prune, Some(kept));
    }
    // Doctor is no job: its reads of `prune_kept` are in the CPU share of the reads too (docs/spec/flow.md#jobs-limits).
    let shares: Vec<String> = db
        .query_log(
            "SELECT DISTINCT Settings['workload'] FROM system.query_log \
             WHERE current_database = ? AND type = 'QueryFinish' AND query_kind = 'Select' \
               AND has(tables, concat(current_database, '.prune_kept')) AND query LIKE '%FROM prune_kept FINAL%'",
            1,
        )
        .await;
    assert_eq!(shares, ["reads_operator"]);
}

/// Breaks the first active part of `table` on disk and loads the table again, as a server start after a lost write
/// does: the engine sets the part aside in `detached/` with the reason `broken-on-start`. The part is a file of the
/// engine's own disk, so the test cuts it inside the ClickHouse container of compose.yaml, which its host name
/// names. Returns the reason that `system.detached_parts` gives.
pub(crate) async fn break_a_part(db: &TempDb, table: &str) -> String {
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
    // SYNC: the DETACH returns only when no query holds the table. A read of `system.detached_parts`, as the doctor
    // or the repair of a parallel test makes, holds every MergeTree table of the server until it ends, whatever its
    // WHERE; an ATTACH in that time fails with code 57, "detached but still used by some query" (#1858).
    for sql in [
        format!("DETACH TABLE {table} SYNC"),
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

// Property: a broken part of a record table set aside by the engine counts in `detached_parts`, a problem with its
// finding, and exit 3; a broken part of `tags`, a locator rebuilt from the record, and a part that a user detached do
// not count. maintain's door to `RecordPartBroken`, `doctor::broken_parts`, gives the same count: 1 for a broken part
// of a `sightings` partition, 2 with one of `events` beside it; a user without the grant on `system.detached_parts`
// gets the engine's `ACCESS_DENIED`, never 0. Source of truth: the parts cut here on the engine's disk, and the reason
// the engine gives for each in `system.detached_parts`, read as the admin user.
#[tokio::test]
async fn detached_record_part() {
    let db = TempDb::with_views().await;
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

    ch.query("INSERT INTO tags (name, value, created_at, kind, pk4, id4) VALUES ('t', 'x', 1, 1, 'abcd', 'abcd')")
        .execute()
        .await
        .unwrap();
    assert!(break_a_part(&db, "tags").await.starts_with("broken"));
    let (report, doc) = doctor(&db).await;
    assert_eq!((report.exit_code(), doc.detached_parts), (0, Some(0)));
    assert_eq!(broken_parts(db.store()).await.unwrap(), 0);

    assert!(break_a_part(&db, "sightings").await.starts_with("broken"));
    assert_eq!(broken_parts(db.store()).await.unwrap(), 1);
    let (report, doc) = doctor(&db).await;
    assert_eq!((report.exit_code(), doc.detached_parts), (3, Some(1)));

    assert!(break_a_part(&db, "events").await.starts_with("broken"));
    let (report, doc) = doctor(&db).await;
    assert_eq!((report.exit_code(), doc.detached_parts), (3, Some(2)));
    let keys: Vec<&str> = doc.findings.iter().map(|f| f.key.as_str()).collect();
    assert!(keys.contains(&"detached_parts"), "{keys:?}");
    assert_eq!(broken_parts(db.store()).await.unwrap(), 2);
    let census = db.store_as("census").await;
    let refused = broken_parts(&census).await.unwrap_err().to_string();
    assert!(refused.contains("ACCESS_DENIED"), "{refused}");
}

// Property: `break_a_part` breaks a part while a read of `system.detached_parts` in another database runs, as the
// doctor or the repair of a parallel test makes it: the read holds every MergeTree table of the server, the DETACH
// waits until the read ends, and the ATTACH after it passes (#1858). Source of truth: `system.processes` as the admin
// user (the read has read rows, the DETACH still runs), and the reason the engine gives for the part cut here. The read
// runs until the test stops it: 1,200 blocks of 100 rows, each block 0.1 s of engine time, so the read of a failed
// test ends.
#[tokio::test]
async fn break_a_part_waits_for_a_detached_parts_read() {
    let db = TempDb::new().await;
    db.clickhouse()
        .query("INSERT INTO tags (name, value, created_at, kind, pk4, id4) VALUES ('t', 'x', 1, 1, 'abcd', 'abcd')")
        .execute()
        .await
        .unwrap();
    let other = TempDb::unmigrated().await;
    let id = format!("{}-detached-parts", other.name());
    let read = tokio::spawn({
        let ch = other.clickhouse().clone();
        let id = id.clone();
        async move {
            ch.query(
                "SELECT count() FROM (SELECT 1 FROM system.detached_parts WHERE database = currentDatabase() \
                 UNION ALL SELECT 1 FROM numbers(120000) WHERE sleepEachRow(0.001) = 0) SETTINGS max_block_size = 100",
            )
            .with_setting("query_id", id)
            // as `hold`: a failed test leaves no read behind
            .with_setting("readonly", "2")
            .with_setting("cancel_http_readonly_queries_on_client_close", "1")
            .execute()
            .await
        }
    });
    // The engine builds the whole pipeline of a read before it runs it, and the source of `system.detached_parts`
    // takes the tables when it is built (ClickHouse 26.8, `ReadFromSystemDetachedParts::initializePipeline`, with no
    // filter on the database): once the read has read rows, it holds them.
    within("the read of system.detached_parts runs", async {
        loop {
            let rows: u64 = db
                .clickhouse()
                .query("SELECT sum(read_rows) FROM system.processes WHERE query_id = ?")
                .bind(&id)
                .fetch_one()
                .await
                .unwrap();
            if rows > 0 {
                break;
            }
        }
    })
    .await;

    let mut broken = std::pin::pin!(break_a_part(&db, "tags"));
    within("the DETACH waits for the read", async {
        loop {
            tokio::select! {
                reason = &mut broken => panic!("break_a_part ended while the read ran: {reason}"),
                waits = db
                    .clickhouse()
                    .query(
                        "SELECT count() FROM system.processes \
                         WHERE current_database = ? AND startsWith(query, 'DETACH TABLE tags')",
                    )
                    .bind(db.name())
                    .fetch_one::<u64>() => if waits.unwrap() > 0 { break },
            }
        }
    })
    .await;
    kill(&db, &id).await;
    let reason = within("break_a_part after the read", broken).await;
    assert!(reason.starts_with("broken"), "{reason}");
    assert!(
        read.await.unwrap().is_err(),
        "the read ended before it was stopped"
    );
}

/// Records the active parts of the record tables in `part_snapshot`, as maintain's daily snapshot does.
pub(crate) async fn snapshot(db: &TempDb) {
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
// prune or `keep` dropped since the snapshot is none, and one before the snapshot excuses no later loss of the same
// month.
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

    // `keep`, then a prune, drop a month and the months before M from three tables after the snapshot: none is
    // uncovered.
    let nov = super::prune::month("2024-11");
    let kept = prune::keep(db.store(), nov).await.unwrap();
    assert!(kept.rows > 0);
    let (report, doc) = doctor(&db).await;
    assert_eq!((report.exit_code(), uncovered(&doc)), (0, 0));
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
    assert_eq!(uncovered(&doc), 1);

    // A month that comes back after the prune and is then lost: the prune came before this snapshot, so it counts.
    sample(&db, nov.start_s() + 10).await;
    snapshot(&db).await;
    ch.query("ALTER TABLE samples DROP PARTITION ID '202411'")
        .execute()
        .await
        .unwrap();
    let (report, doc) = doctor(&db).await;
    assert_eq!((report.exit_code(), uncovered(&doc)), (3, 1));
}

// Property: a prune by kind empties each part of the record that held only that kind, and the merge then drops it: no
// range is uncovered, with a daily snapshot from before the prune and with one from between the prune and the merge.
// The other partitions keep their ranges, so a part lost there is still a problem (exit 3). Source of truth: the
// `system.parts` rows after the merge (none of `events`, `sightings` and `transitions`), the samples part dropped here
// by hand, and docs/spec/data.md#postgresql (`part_snapshot`).
#[tokio::test]
async fn an_emptied_part_is_not_lost() {
    for again in [false, true] {
        let db = TempDb::with_views().await;
        let events = synthetic(6);
        let (relays, _) = record(&db, &events).await;
        let gone: Vec<(&Event, u64)> = events.iter().map(|e| (e, 1)).collect();
        super::prune::audited(&db, relays[0], &gone).await;
        let feb = super::prune::month("2025-02").start_s();
        sample(&db, feb + 10).await;
        compact::snapshot(db.store()).await.unwrap();
        prune::apply(
            db.store(),
            super::prune::kinds("0-65535", None, None, Level::Skip),
            Some("0-65535"),
            false,
        )
        .await
        .unwrap();
        if again {
            compact::snapshot(db.store()).await.unwrap();
        }
        let sql = "SELECT count(*) FROM part_snapshot WHERE tbl IN ('events', 'sightings', 'transitions')";
        let named: i64 = db.postgres().query_one(sql, &[]).await.unwrap().get(0);
        assert_eq!(named, 0, "{again}");
        for table in ["events", "sightings", "transitions"] {
            db.clickhouse()
                .query(&format!("OPTIMIZE TABLE {table} FINAL"))
                .execute()
                .await
                .unwrap();
        }
        let left: u64 = db
            .clickhouse()
            .query(
                "SELECT count() FROM system.parts WHERE database = currentDatabase() AND active AND rows > 0 \
                 AND table IN ('events', 'sightings', 'transitions')",
            )
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(left, 0);
        let (report, doc) = doctor(&db).await;
        assert_eq!((report.exit_code(), uncovered(&doc)), (0, 0), "{again}");

        db.clickhouse()
            .query("ALTER TABLE samples DROP PARTITION ID '202502'")
            .execute()
            .await
            .unwrap();
        let (report, doc) = doctor(&db).await;
        assert_eq!((report.exit_code(), uncovered(&doc)), (3, 1), "{again}");
    }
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
    prune::before_with(
        &store,
        super::prune::month(super::prune::M),
        History::LiveOnly,
        Hooks::awaiting(2, async move {
            let doc = run_with(&reader, Args::waiting(Duration::ZERO))
                .await
                .unwrap();
            *during.lock().unwrap() = Some(doc);
        }),
    )
    .await
    .unwrap();
    let doc = seen.lock().unwrap().take().unwrap();
    assert_eq!(uncovered(&doc), 0);
    assert!(doc.prune.is_some());
    assert!(doc.ok, "{:?}", doc.findings);
}

// Property (restricted): a ClickHouse user that may not read `system.detached_parts` gets no document and the
// engine's ACCESS_DENIED that names the table, never a 0 for a check it could not do, and exit 2: a retry fails again.
// Source of truth: the grants of the user `census` in the migrations, which name no system table;
// docs/spec/cli.md#exit-codes.
#[tokio::test]
async fn detached_read_denied_is_an_error() {
    let db = TempDb::with_views().await;
    record(&db, &synthetic(3)).await;
    let census = db.store_as("census").await;
    let e = run_with(&census, Args::waiting(NO_BOUND))
        .await
        .unwrap_err();
    let text = e.to_string();
    assert!(
        text.contains("ACCESS_DENIED") && text.contains("system.detached_parts"),
        "{text}"
    );
    assert_eq!(e.exit_code(), 2);
}

/// The memory limit of each read of a record check in the query log of `db`, in the order the reads started:
/// `("parts", limit)` for the count of the rows of its parts, `("doctor", limit)` for one of the faults, the limit ""
/// for a read that set none; once there are `n`.
async fn check_limits(db: &TempDb, n: usize) -> Vec<(String, String)> {
    db.query_log(
        &format!(
            "SELECT {READ_KIND}, Settings['max_memory_usage'] FROM system.query_log \
             WHERE current_database = ? AND type = 'QueryFinish' AND {CHECK_READ} \
             ORDER BY query_start_time_microseconds"
        ),
        n,
    )
    .await
}

/// A read of a record check in `system.query_log`: the count of the rows of its parts, or a read of the faults.
const CHECK_READ: &str = "(startsWith(query, 'SELECT toUInt16(bitAnd(') \
     OR startsWith(query, 'SELECT created_at, id FROM sightings WHERE') \
     OR startsWith(query, 'SELECT DISTINCT created_at, id FROM events WHERE'))";
/// The kind of a `CHECK_READ`: "parts" or "doctor".
const READ_KIND: &str = "if(startsWith(query, 'SELECT toUInt16'), 'parts', 'doctor')";

// Property: each read of the two record checks by doctor on the open days, the count of the rows of its parts included,
// carries the memory limit min(8 GB, ClickHouse share / 2) in its own settings: half the share at `memory = "6GB"`
// (1.75 GB), 8 GB at `"32GB"`, and 8 GB for a doctor with no checked configuration file. Source of truth: ClickHouse's
// own `system.query_log` (`Settings`), the shares of docs/spec/config.md#shares (3.50 GB and 21.44 GB) and
// the rule of docs/spec/data.md#write-chain.
#[tokio::test]
async fn check_memory_follows_the_share() {
    assert_eq!(
        (
            (SHARE_6GB + 5_000_000) / 10_000_000,
            (SHARE_32GB + 5_000_000) / 10_000_000
        ),
        (350, 2144)
    );
    let db = TempDb::with_views().await;
    // A fault of each check on D, so doctor makes both reads of each check.
    lone_sighting(&db, D, 0xa1).await;
    body(&db, D, 0xb1).await;
    let mut want = Vec::new();
    for (share, limit) in [
        (Some(SHARE_6GB), SHARE_6GB / 2),
        (Some(SHARE_32GB), 8_000_000_000),
        (None, 8_000_000_000),
    ] {
        let limit = limit.to_string();
        // Today is D: day D is open, so doctor reads it on the record.
        let doc = run_with(
            db.store(),
            Args {
                today: D,
                clickhouse_share: share,
                ..Args::waiting(NO_BOUND)
            },
        )
        .await
        .unwrap();
        assert_eq!(record_checks(&doc), (1, 1));
        want.extend(
            ["parts", "doctor", "parts", "doctor", "doctor", "doctor"]
                .map(|r| (r.to_owned(), limit.clone())),
        );
    }
    assert_eq!(check_limits(&db, want.len()).await, want);
}

// Property (restricted, hostile input): a check that needs more memory than its limit fails as its own query, with a
// line that names the limit. The share 0, whose half ClickHouse would read as no limit, gives the least limit, 1 B,
// over which every read goes. Source of truth: the engine's own error (`MEMORY_LIMIT_EXCEEDED`, code 241), the fault
// seeded here with SQL on D, and docs/spec/data.md#write-chain.
#[tokio::test]
async fn check_over_its_memory_fails_alone() {
    let db = TempDb::with_views().await;
    lone_sighting(&db, D, 0xa1).await;
    let e = run_with(
        db.store(),
        Args {
            today: D,
            clickhouse_share: Some(0),
            ..Args::waiting(NO_BOUND)
        },
    )
    .await
    .unwrap_err();
    let text = e.to_string();
    assert!(
        text.contains("count the events") && text.contains("maximum: 1.00 B"),
        "{text}"
    );
}

/// The keys `k` from 0 to `n`, on D at `created_at` 1700000000 + k / `per_s`, with the id SHA-256(`tag` k) whose first
/// bytes are `first` (hex): a sighting from each of `relays` for k < `n`, a body for k > 0. So key 0 is a sighting
/// without event and key `n` an event without sighting, and the other keys are no fault.
async fn keyed(db: &TempDb, n: u64, relays: &[RelayId], (per_s, first): (u64, &str), tag: &str) {
    // `h`: the SHA-256 of key `k`.
    let id = format!(
        "toFixedString(concat(unhex('{first}'), substring(h, {})), 32)",
        first.len() / 2 + 1
    );
    let h = format!("SHA256(concat('{tag}', toString(k))) AS h");
    let per = relays.len();
    let relays = relays
        .iter()
        .map(|r| r.0.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let ch = db.clickhouse();
    ch.query(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
         SELECT 1, unhex(repeat('01', 32)), 1700000000 + intDiv(k, {per_s}), {id}, unhex(repeat('00', 64)), [], '', \
         0, 'meta', {D} FROM (SELECT number AS k, {h} FROM numbers(1, {n}))"
    ))
    .execute()
    .await
    .unwrap();
    ch.query(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT 1700000000 + intDiv(k, {per_s}), {id}, [{relays}][number % {per} + 1], 'req', 0, now64(3), {D}, 1 \
         FROM (SELECT number, intDiv(number, {per}) AS k, {h} FROM numbers({n} * {per}))"
    ))
    .execute()
    .await
    .unwrap();
}

/// Doctor on D, with every day open, at the ClickHouse share `share`.
async fn doctor_at_share(store: &Store, share: u64) -> Result<DoctorDoc, bigbrotr_store::Error> {
    run_with(
        store,
        Args {
            today: D,
            clickhouse_share: Some(share),
            ..Args::waiting(NO_BOUND)
        },
    )
    .await
}

/// The reads of the record checks in the query log of `db`, once there are `n`: per read its kind (`READ_KIND`), the
/// memory it used and its memory limit.
async fn check_memory(db: &TempDb, n: usize) -> Vec<(String, u64, String)> {
    db.query_log(
        &format!(
            "SELECT {READ_KIND}, memory_usage, Settings['max_memory_usage'] FROM system.query_log \
             WHERE current_database = ? AND type = 'QueryFinish' AND {CHECK_READ} \
             ORDER BY query_start_time_microseconds"
        ),
        n,
    )
    .await
}

// Property (hostile input, #2027): two sightings of each key, all on open days with no stored check, as on a v0.2
// installation where no role stores a day: doctor answers `doctor/1` with both record invariants, and each read of the
// checks stays under its limit min(8 GB, share / 2): the checks read the keys in parts, at least 5 of
// `sightings_without_event` and 3 of `events_without_sighting`. One read of all the keys needs more, so the old one
// read failed here. The case is 10 M sightings of 5 M keys at the share of `"8GB"` (a limit of 2.44 GB, 2.44 M rows a
// part), rows and share divided by `SCALE`. Source of truth: ClickHouse's own `system.query_log` (`memory_usage`,
// `Settings`), the one fault of each check seeded here with SQL, the rule of docs/spec/data.md#write-chain and the
// share of docs/spec/config.md#shares.
#[tokio::test]
async fn open_days_read_in_parts() {
    /// A power of two: the hash tables of the engine double at powers of two of the keys, so a part of 2.44 M / 16 rows
    /// is as far above one as a part of 2.44 M rows, and takes the same share of its limit.
    const SCALE: u64 = 16;
    let db = TempDb::with_views().await;
    let (relays, _) = record(&db, &synthetic(1)).await;
    let share = SHARE_8GB / SCALE;
    keyed(&db, 5_000_000 / SCALE, &relays, (100, ""), "open").await;
    let doc = doctor_at_share(db.store(), share).await.unwrap();
    let text = json(&OpsReport::Doctor(Box::new(doc.clone())));
    assert!(
        text.starts_with("{\"format\":\"bigbrotr.doctor/1\","),
        "{text}"
    );
    assert_eq!(record_checks(&doc), (1, 1));

    assert_eq!(SHARE_8GB / 2, 2_442_149_904);
    let limit = share / 2;
    // The counts of each check (3,125 s of keys: one bucket down to the seconds), its parts, and the second read of the
    // part of each fault.
    let reads = check_memory(&db, 2 * 4 + 5 + 3 + 2).await;
    for (kind, memory, setting) in &reads {
        assert!(*memory < limit, "{kind}: {memory} B");
        assert_eq!(*setting, limit.to_string(), "{kind}");
    }
    let doctor = reads.iter().filter(|r| r.0 == "doctor").count();
    assert!(doctor >= 5 + 3 + 2, "{reads:?}");
}

// Property (race): collect writes epochs while doctor reads the open days in parts, and no key that it writes then is
// a fault or is lost: beside 800 k sightings of 400 k keys, read in parts at a share of 400 MB (at most 200 k rows a
// part), epochs of collect commit between the first and the last read of the parts, and doctor counts the one fault
// of each check that is seeded, no more. A body without sighting found beside the live collect counts once collect
// has acknowledged a later epoch. Source of truth: the faults seeded here with SQL, the write order of
// docs/spec/data.md#write-chain, and ClickHouse's own `system.query_log`, which shows the inserts of the writer
// between the reads.
#[tokio::test]
async fn epochs_between_the_parts_are_no_fault() {
    let events = synthetic(50);
    let db = TempDb::with_views().await;
    let (relays, _) = record(&db, &events[..1]).await;
    keyed(&db, 400_000, &relays, (100, ""), "race").await;
    let collect = another_store(&db).await;
    let collect = collect.collect_lock().await.unwrap();
    let store = another_store(&db).await;
    let run = tokio::spawn(async move { doctor_at_share(&store, 400_000_000).await });
    let mut writer = db.writer().await;
    // Collect seals one epoch after the other: one with the next new event while a read of a check runs, else an
    // empty one, which writes no ClickHouse row. So its events land during the reads, and their parts stay few.
    let (doc, sent) = within("doctor ends beside a collect that writes epochs", async {
        let (mut next, mut sent) = (2, 1);
        while !run.is_finished() {
            let reading: u64 = db
                .clickhouse()
                .query(&format!(
                    "SELECT count() FROM system.processes \
                     WHERE current_database = currentDatabase() AND {CHECK_READ}"
                ))
                .fetch_one()
                .await
                .unwrap();
            let new = if reading > 0 && sent < events.len() {
                sent += 1;
                &events[sent - 1..sent]
            } else {
                &[]
            };
            writer
                .commit(&epoch_on(next, new, relays[0], D))
                .await
                .unwrap();
            next += 1;
        }
        (run.await.unwrap().unwrap(), sent)
    })
    .await;
    drop(collect);
    assert_eq!(record_checks(&doc), (1, 1));
    assert!(sent > 1, "no epoch with an event during a read");

    // Each insert of the writer into sightings, and each read of the checks: (insert, start, end) in microseconds.
    let log: Vec<(bool, i64, i64)> = db
        .query_log(
            &format!(
                "SELECT query_kind = 'Insert', toUnixTimestamp64Micro(query_start_time_microseconds), \
                 toUnixTimestamp64Micro(event_time_microseconds) FROM system.query_log \
                 WHERE current_database = ? AND type = 'QueryFinish' \
                   AND (has(tables, concat(current_database, '.sightings')) AND query_kind = 'Insert' OR {CHECK_READ})"
            ),
            // The counts of the two checks, 4 parts of sightings and 2 of events, the second reads of the faults.
            2 * 4 + 4 + 2 + 2,
        )
        .await;
    let reads = log.iter().filter(|r| !r.0);
    let first = reads.clone().map(|r| r.1).min().unwrap();
    let last = reads.map(|r| r.2).max().unwrap();
    let between = log
        .iter()
        .filter(|r| r.0 && r.1 > first && r.2 < last)
        .count();
    assert!(between > 0, "{log:?}");
}

// Property (hostile input, restricted): a relay gives many events of one second, whose time says nothing of the split,
// and ids that share their first bytes, which no real event id does (it is a SHA-256): they are split by smaller
// buckets of the ids. 300 k keys of one second that share 2 bytes are read in parts at a share of 400 MB, with the one
// fault of each check counted once and each read under its limit. 500 k keys of one second that share their first 8
// bytes are one bucket that no smaller bucket splits: at a share of 100 MB their read needs more than its limit of
// 50 MB (173 MB measured) and fails as its own query (`MEMORY_LIMIT_EXCEEDED`, code 241) with a line that names the
// check and the limit. Source of truth: the faults seeded here with SQL, the engine's own error and
// `system.query_log`, and docs/spec/data.md#write-chain.
#[tokio::test]
async fn one_second_split_by_ids() {
    let db = TempDb::with_views().await;
    let (relays, _) = record(&db, &synthetic(1)).await;
    keyed(&db, 300_000, &relays, (1_000_000, "abcd"), "two").await;
    let share = 400_000_000;
    let doc = doctor_at_share(db.store(), share).await.unwrap();
    assert_eq!(record_checks(&doc), (1, 1));
    // Per check: 4 counts down to the second, 2 down to the bytes after the shared ones, at least 2 parts (sightings:
    // 600 k rows), and the second read of the fault.
    let reads = check_memory(&db, 2 * (4 + 2 + 2 + 1)).await;
    for (kind, memory, setting) in &reads {
        assert!(*memory < share / 2, "{kind}: {memory} B");
        assert_eq!(*setting, (share / 2).to_string(), "{kind}");
    }
    assert!(
        reads.iter().filter(|r| r.0 == "parts").count() >= 12,
        "{reads:?}"
    );

    keyed(
        &db,
        500_000,
        &relays[..1],
        (1_000_000, "0123456789abcdef"),
        "eight",
    )
    .await;
    let e = doctor_at_share(db.store(), 100_000_000).await.unwrap_err();
    let text = e.to_string();
    assert!(
        text.contains("read the sightings without event with a memory limit of 50000000 B")
            && text.contains("MEMORY_LIMIT_EXCEEDED"),
        "{text}"
    );
}

/// A record of D written by collect with no closed day stored: `epochs` acknowledged epochs 2 s apart, each with `per`
/// events of 1,000 authors, the half of them of the minute before the epoch and the half of three years of history, and
/// one sighting of each.
/// Event k (from 0) is of epoch k / `per`; the id is SHA-256("open" k).
async fn open_day(db: &TempDb, epochs: u64, per: u64) {
    let rows = format!(
        "SELECT number AS k, SHA256(concat('open', toString(k))) AS id, \
           SHA256(concat('author', toString(k % 1000))) AS pubkey, {} + 2000 * intDiv(k, {per}) AS epoch, \
           toUInt64({} + 2 * intDiv(k, {per}) - if(k % 2 = 0, k % 60, (k * 7919) % 94608000)) AS created_at \
         FROM numbers({})",
        epoch_at(0),
        epoch_at(0) / 1000,
        epochs * per
    );
    for sql in [
        format!(
            "INSERT INTO by_arrival SELECT epoch, left(id, 8), 1, created_at, left(pubkey, 4) FROM ({rows})"
        ),
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT 1, pubkey, created_at, id, unhex(repeat('00', 64)), [], '', 0, 'meta', {D} FROM ({rows})"
        ),
        format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT created_at, id, 1, 'req', 0, fromUnixTimestamp64Milli(epoch), {D}, 1 FROM ({rows})"
        ),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    db.postgres()
        .execute(
            "INSERT INTO batch SELECT $1 + 2000 * i, 'live', now(), $2, $3, 1 \
             FROM generate_series(0, $4::bigint - 1) AS i",
            &[
                &epoch_at(0),
                &D,
                &i64::try_from(2 * per).unwrap(),
                &i64::try_from(epochs).unwrap(),
            ],
        )
        .await
        .unwrap();
}

/// The number of epoch `i` of `open_day`.
fn epoch_at(i: i64) -> i64 {
    i64::from(D) * DAY_MS + 2_000 * i
}

/// Doctor on D with the bound `rows` on a read of the record.
async fn bounded(db: &TempDb, rows: u64, full: bool) -> DoctorDoc {
    run_with(
        db.store(),
        Args {
            today: D,
            full,
            rows,
            ..Args::waiting(NO_BOUND)
        },
    )
    .await
    .unwrap()
}

/// Takes event `k` of `open_day` out of `table`, as a lost part does.
async fn lose(db: &TempDb, table: &str, k: u64) {
    db.clickhouse()
        .query(&format!(
            "DELETE FROM {table} WHERE id = SHA256(concat('open', '{k}'))"
        ))
        .with_setting("lightweight_deletes_sync", "2")
        .execute()
        .await
        .unwrap();
}

/// The rows of `events`, `sightings` and `by_arrival` that the statements of doctor read in `db` since the last call:
/// their sum, and whether each one ran in the CPU share of the reads with a bound of its own.
async fn rows_read(db: &TempDb, since: &mut i64) -> (u64, bool) {
    let log: Vec<(i64, u64, u8)> = db
        .query_log(
            &format!(
                "SELECT toUnixTimestamp64Micro(event_time_microseconds), read_rows, \
                   Settings['workload'] = 'reads_operator' AND Settings['max_rows_to_read'] != '' FROM system.query_log \
                 WHERE current_database = ? AND type != 'QueryStart' AND query_kind = 'Select' \
                   AND hasAny(tables, arrayMap(t -> concat(current_database, '.', t), ['events', 'sightings', 'by_arrival'])) \
                   AND toUnixTimestamp64Micro(event_time_microseconds) > {since} ORDER BY 1"
            ),
            3 * 16,
        )
        .await;
    *since = log.iter().map(|r| r.0).max().unwrap_or(*since);
    (log.iter().map(|r| r.1).sum(), log.iter().all(|r| r.2 == 1))
}

// Property: on an open day with more rows than its bound, doctor reads a bounded number of rows and says which part it
// checked: 16 epochs of the day and 32 events of each, the newest epoch always one of them. A day of four times the
// rows costs at most the same again, and the counts of the record are then the rows of its parts. Each read has a
// bound and is in the CPU share of the reads. A body that a checked epoch lost and a sighting that one lost count.
// Source of truth: ClickHouse's own `system.query_log` (`read_rows`, `Settings`), the epochs and the two losses made
// here with SQL, and docs/spec/cli.md#doctor-bound. The bound is 20,000 rows here, for days of 60,000 and 240,000
// events.
#[tokio::test]
async fn open_day_is_bounded() {
    const ROWS: u64 = 20_000;
    let mut read = Vec::new();
    for epochs in [1_000, 4_000] {
        let db = TempDb::with_views().await;
        open_day(&db, epochs, 60).await;
        let mut since = 0;
        let doc = bounded(&db, ROWS, false).await;
        assert_eq!(record_checks(&doc), (0, 0));
        let part = doc.invariants_part.unwrap();
        assert_eq!(
            (part.epochs, part.epochs_checked, part.events_checked),
            (epochs, 16, 16 * 32)
        );
        let data = doc.data.unwrap();
        assert_eq!((data.exact, data.events), (false, epochs * 60));
        let (rows, each) = rows_read(&db, &mut since).await;
        assert!(
            each,
            "a read with no bound or out of the share of the reads"
        );
        read.push(rows);

        // Both are in the middle of the newest epoch by `created_at`, which the sample checks: 32 of its 60 events.
        let newest: Vec<u64> = db
            .clickhouse()
            .query(&format!(
                "SELECT number FROM numbers({}, 60) \
                 ORDER BY {} - if(number % 2 = 0, number % 60, (number * 7919) % 94608000) LIMIT 2 OFFSET 29",
                (epochs - 1) * 60,
                epoch_at(0) / 1000 + i64::try_from(2 * (epochs - 1)).unwrap(),
            ))
            .fetch_all()
            .await
            .unwrap();
        lose(&db, "events", newest[0]).await;
        lose(&db, "sightings", newest[1]).await;
        let doc = bounded(&db, ROWS, false).await;
        assert_eq!(record_checks(&doc), (1, 1));
        assert!(!doc.ok);
    }
    // `max_rows_to_read` is 4 M for each of the 16 × 3 reads of a sample; what they take is far below.
    assert!(read[1] < 2 * read[0] && read[1] < 4_000_000, "{read:?}");
}

// Property: a fault that the part of a run does not hold is no fault of that run, and `--full` finds it: the sighting of
// one event of the second newest of 1,000 epochs is lost, and the steps of the sample leave that epoch out. A run
// within its bound checks every event, so it finds the fault too and names no part. Source of truth: the loss made
// here with SQL, and docs/spec/cli.md#doctor-bound.
#[tokio::test]
async fn finds_a_missing_sighting_with_full() {
    let db = TempDb::with_views().await;
    open_day(&db, 1_000, 60).await;
    lose(&db, "sightings", 998 * 60 + 7).await;
    let doc = bounded(&db, 20_000, false).await;
    assert_eq!(record_checks(&doc), (0, 0));
    assert_eq!(doc.invariants_part.map(|p| p.epochs), Some(1_000));
    for (rows, full) in [(20_000, true), (4_000_000, false)] {
        let doc = bounded(&db, rows, full).await;
        assert_eq!(record_checks(&doc), (0, 1), "--full {full}");
        assert_eq!(doc.invariants_part, None, "--full {full}");
        let data = doc.data.unwrap();
        assert_eq!((data.exact, data.events), (true, 60_000));
    }
}

// Property: a sample counts only what the rule of the two checks counts. A body with no sighting is no fault on a day of
// provenance `off`, nor when `prune_kept` names it; the epoch that a stopped collect cut after its bodies is a warning,
// with the most sightings that its next start writes, and beside a live collect it is the epoch in flight, which is
// nothing. Source of truth: the rows written here with SQL and docs/spec/data.md#write-chain.
#[tokio::test]
async fn a_sample_keeps_the_rule_of_the_checks() {
    let db = TempDb::with_views().await;
    open_day(&db, 1_000, 30).await;
    let newest = 999 * 30;
    lose(&db, "sightings", newest).await;
    assert_eq!(record_checks(&bounded(&db, 20_000, false).await), (0, 1));
    db.clickhouse()
        .query(&format!(
            "INSERT INTO prune_kept SELECT ins, created_at, id FROM events WHERE id = SHA256(concat('open', '{newest}'))"
        ))
        .execute()
        .await
        .unwrap();
    assert_eq!(record_checks(&bounded(&db, 20_000, false).await), (0, 0));
    lose(&db, "sightings", newest + 1).await;
    assert_eq!(record_checks(&bounded(&db, 20_000, false).await), (0, 1));
    config_start(&db, i64::from(D) * DAY_MS, "off").await;
    assert_eq!(record_checks(&bounded(&db, 20_000, false).await), (0, 0));

    // The epoch after the newest: its bodies are the two that lost their sightings, and its row names 2 relays of each.
    let db = TempDb::with_views().await;
    open_day(&db, 1_000, 30).await;
    let mut entries = Vec::new();
    for k in [newest, newest + 1] {
        lose(&db, "sightings", k).await;
        let (created_at, keys): (u64, String) = db
            .clickhouse()
            .query(&format!(
                "SELECT created_at, hex(id) || hex(pubkey) FROM events WHERE id = SHA256(concat('open', '{k}'))"
            ))
            .fetch_one()
            .await
            .unwrap();
        let mut key = [[0; 32]; 2];
        hex::decode_to_slice(&keys, key.as_flattened_mut()).unwrap();
        entries.extend([1, 2].map(|relay| Entry {
            pubkey: key[1],
            ..entry(created_at, key[0], RelayId(relay), epoch_at(1_000))
        }));
    }
    db.clickhouse()
        .query(&format!(
            "ALTER TABLE by_arrival DELETE WHERE epoch = {} AND id8 IN \
               (left(SHA256(concat('open', '{newest}')), 8), left(SHA256(concat('open', '{}')), 8))",
            epoch_at(999),
            newest + 1
        ))
        .with_setting("mutations_sync", "2")
        .execute()
        .await
        .unwrap();
    put_journal(&db, epoch_at(1_000), u16::try_from(D).unwrap(), &entries).await;
    let doc = bounded(&db, 20_000, false).await;
    assert_eq!((doc.ok, record_checks(&doc)), (true, (0, 0)));
    assert_eq!(
        cut_warnings(&OpsReport::Doctor(Box::new(doc))),
        [format!(
            "collect stopped in the middle of the write {}; its next start writes the at most 4 sightings that are missing",
            epoch_at(1_000)
        )]
    );
    let collect = another_store(&db).await;
    let _live = collect.collect_lock().await.unwrap();
    let doc = bounded(&db, 20_000, false).await;
    assert_eq!(record_checks(&doc), (0, 0));
    assert_eq!(
        cut_warnings(&OpsReport::Doctor(Box::new(doc))),
        Vec::<String>::new()
    );
}

// Property: `--full` reads the keys of a part only while the governor of a live collect leaves room for bulk work:
// beside a fresh `pause` it counts its parts and waits, and it reads them once the row says `may_start`. Source of
// truth: the engine's clock at the change of the row, and `system.query_log`.
#[tokio::test]
async fn full_reads_in_the_room_of_the_governor() {
    let db = TempDb::with_views().await;
    record(&db, &synthetic(5)).await;
    let collect = another_store(&db).await;
    let _live = collect.collect_lock().await.unwrap();
    let row = |bulk: &'static str| {
        let sql = "INSERT INTO governor VALUES (1, now(), 0, 0, 'reading', $1, 'none', 0, 0, 0, 0, 0, 0, 0, '', \
                     '{}') \
                   ON CONFLICT (id) DO UPDATE SET at = excluded.at, bulk = excluded.bulk";
        let pg = db.postgres();
        async move { pg.execute(sql, &[&bulk]).await.unwrap() }
    };
    row("pause").await;
    let store = another_store(&db).await;
    let run = tokio::spawn(async move {
        run_with(
            &store,
            Args {
                today: D,
                full: true,
                ..Args::waiting(NO_BOUND)
            },
        )
        .await
    });
    check_limits(&db, 1).await;
    row("may_start").await;
    let opened: i64 = db
        .clickhouse()
        .query("SELECT toUnixTimestamp64Micro(now64(6))")
        .fetch_one()
        .await
        .unwrap();
    let doc = within("doctor --full ends", run).await.unwrap().unwrap();
    assert_eq!(record_checks(&doc), (0, 0));
    let first: Vec<(i64, String)> = db
        .query_log(
            &format!(
                "SELECT toUnixTimestamp64Micro(query_start_time_microseconds), {READ_KIND} AS kind FROM system.query_log \
                 WHERE current_database = ? AND type = 'QueryFinish' AND {CHECK_READ} AND kind = 'doctor' ORDER BY 1"
            ),
            2,
        )
        .await;
    assert!(first[0].0 >= opened - 1_000_000, "{first:?} {opened}");
}

/// The `epoch-cut` text of docs/spec/cli.md#doctor for epoch `epoch` and `k` sightings.
fn cut_text(epoch: i64, k: u64) -> String {
    format!(
        "collect stopped in the middle of the write {epoch}; its next start writes the {k} sightings that are missing"
    )
}

/// The details of the `epoch-cut` warnings of a doctor report, in their order: every warning but
/// `collect-unclean-stop`.
fn cut_warnings(report: &OpsReport) -> Vec<String> {
    let OpsReport::Doctor(doc) = report else {
        panic!("not a doctor document: {report:?}")
    };
    doc.findings
        .iter()
        .filter(|f| f.severity == Severity::Warning && f.key != UNCLEAN_KEY)
        .map(|f| {
            assert_eq!(f.key, "invariants.events_without_sighting", "{f:?}");
            assert_eq!(
                f.fix,
                ["docker compose up -d --no-recreate collect"],
                "{f:?}"
            );
            f.detail.clone()
        })
        .collect()
}

/// The source of truth of the journal exception, by SQL written here: the bodies with no sighting whose id no
/// `epoch_journal` row holds, and per row, by epoch, the `epoch-cut` text with the distinct (id, relay, method) of
/// its entries whose body has no sighting; a row with none gives no text. The entries are cut out of `rows` with the
/// 88-byte layout of docs/spec/data.md#postgresql (id at byte 42, relay at 74 little-endian, method at 78).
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
            "SELECT j.epoch, encode(substring(j.rows FROM 88 * i + 43 FOR 32), 'hex'), \
             get_byte(j.rows, 88 * i + 74)::bigint + (get_byte(j.rows, 88 * i + 75)::bigint << 8) \
             + (get_byte(j.rows, 88 * i + 76)::bigint << 16) + (get_byte(j.rows, 88 * i + 77)::bigint << 24), \
             get_byte(j.rows, 88 * i + 78) \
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
/// Doctor as the ClickHouse user `user`, on the insert day `today`.
async fn doctor_as(
    db: &TempDb,
    user: &str,
    today: Day,
) -> Result<OpsReport, bigbrotr_store::Error> {
    let store = db.store_as(user).await;
    let args = Args {
        today,
        ..Args::waiting(NO_BOUND)
    };
    run_with(&store, args)
        .await
        .map(|d| OpsReport::Doctor(Box::new(d)))
}

// Property: while collect is stopped, the bodies of a cut epoch that its `epoch_journal` row holds are no fault. The
// writer of collect, which took the collect lock and so cleared the clean-stop mark, stops between the two steps of an
// epoch: doctor as `collect` (the user of `docker compose run --rm collect doctor`), with the lock free, counts 0,
// gives one `warning` per row that names the epoch and the k sightings, one of the unclean stop, no problem, and exits
// 0; a second row gives a second warning. The document validates against the committed schema with the severity
// `warning`. Doctor writes nothing: the journal rows and the rows of `events` and `sightings` are the same after it.
// Source of truth: the epochs held here between their two steps, `truth` (SQL over events, sightings and
// epoch_journal), and crates/store/schemas/doctor-1.json.
#[tokio::test]
async fn journaled_cut_epoch_is_no_fault() {
    let events = synthetic(28);
    let db = TempDb::with_views().await;
    let (relays, _) = record(&db, &events[..20]).await;
    let collect = another_store(&db).await;
    let lock = collect.collect_lock().await.unwrap();
    let mut writer = collect.collect_writers(lock).await.unwrap().live;
    half_written(&db, &mut writer, &events[20..25], relays[0]).await;
    drop((writer, collect));
    collect_gone(&db).await;
    release(&db).await;
    let (rows, data) = (journal_rows(&db).await, data_counts(&db).await);
    assert_eq!(rows.len(), 1);

    let report = doctor_as(&db, "collect", D + 1).await.unwrap();
    assert_eq!(counts(&report), Invariants::default().list().to_vec());
    assert_eq!(truth(&db).await, (0, vec![cut_text(2, 5)]));
    assert_eq!(cut_warnings(&report), [cut_text(2, 5)]);
    let unclean = [unclean_text("2026-12-09", "2026-12-09 23:54:59")];
    assert_eq!(unclean_warnings(&report), unclean);
    assert_eq!(report.exit_code(), 0);
    let OpsReport::Doctor(doc) = &report else {
        unreachable!()
    };
    assert!(doc.ok);
    assert_eq!((doc.summary.warn, doc.summary.fail), (2, 0));
    let schema = committed_schema();
    let value: Value = serde_json::from_str(&json(&report)).unwrap();
    assert_eq!(
        schema_errors(&schema, &schema, &value, "doctor"),
        Vec::<String>::new()
    );
    let severities: Vec<&Value> = value["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| &f["severity"])
        .collect();
    assert_eq!(severities, ["warning", "warning"]);
    assert_eq!(
        (journal_rows(&db).await, data_counts(&db).await),
        (rows, data)
    );

    // A second cut epoch of another writer: two rows, two warnings, by epoch.
    let mut second = db.writer().await;
    half_written_at(&db, &mut second, &events[25..], relays[1], 3).await;
    release(&db).await;
    let report = doctor_as(&db, "collect", D + 1).await.unwrap();
    assert_eq!(counts(&report), Invariants::default().list().to_vec());
    let want = vec![cut_text(2, 5), cut_text(3, 3)];
    assert_eq!(truth(&db).await, (0, want.clone()));
    assert_eq!(cut_warnings(&report), want);
    assert_eq!(unclean_warnings(&report), unclean);
    assert_eq!(report.exit_code(), 0);
}

// Property: what a power cut took of the epochs that live has acknowledged is no fault while collect is stopped, as its
// next start sends them again: an epoch without its bodies gives nothing, and one without its sightings the warning of a
// cut epoch, with their count. Without the journal both are faults. Source of truth: the rows removed here.
#[tokio::test]
async fn what_live_sends_again_is_no_fault() {
    let events = synthetic(28);
    let mut db = TempDb::with_views().await;
    db.sync_with(|| Ok(()));
    let (relays, _) = record(&db, &events[..20]).await;
    let mut writer = db.writer().await;
    let mut last = 0;
    for part in [&events[20..25], &events[25..]] {
        let mut epoch = bigbrotr_store::testkit::epoch(0);
        for (i, e) in (0..).zip(part) {
            epoch.push(copy(e, relays[0], W_MS + 500 + i), Seen::New);
        }
        bigbrotr_store::testkit::seal(&mut epoch, super::SEAL_MS + 2_000, W_MS + 2_000);
        let ack = bigbrotr_store::testkit::commit(&mut writer, &mut epoch).await;
        last = i64::try_from(ack.unwrap().epoch).unwrap();
    }
    drop(writer);
    let gone = async |table: &str, events: &[Event]| {
        let ids: Vec<String> = events
            .iter()
            .map(|e| format!("unhex('{}')", hex::encode(e.id.0)))
            .collect();
        let sql = format!("DELETE FROM {table} WHERE id IN ({})", ids.join(", "));
        db.clickhouse().query(&sql).execute().await.unwrap();
    };
    gone("events", &events[20..25]).await;
    gone("sightings", &events[25..]).await;

    let (report, _) = doctor(&db).await;
    assert_eq!(counts(&report), Invariants::default().list().to_vec());
    assert_eq!(cut_warnings(&report), [cut_text(last, 3)]);
    db.postgres()
        .batch_execute("DELETE FROM live_journal")
        .await
        .unwrap();
    let (report, _) = doctor(&db).await;
    let faults: u64 = counts(&report).iter().map(|(_, n)| n).sum();
    assert_eq!(faults, 5 + 3);
}

/// A journal entry of the body of `id` at `created_at`, served by `relay`.
/// The journal of `epoch` with `entries`, as its writer writes it.
async fn put_journal(db: &TempDb, epoch: i64, ins: u16, entries: &[Entry]) {
    let mut client = pg_session(db).await;
    let journal = Journal {
        epoch: u64::try_from(epoch).unwrap(),
        ins,
        entries: entries.to_vec(),
        samples: Vec::new(),
    };
    let held = epoch_journal::write(&mut client, &journal).await.unwrap();
    assert!(held.is_some());
}

fn entry(created_at: u64, id: [u8; 32], relay: RelayId, first_seen: i64) -> Entry {
    Entry {
        kind: 1,
        pubkey: [1; 32],
        created_at,
        id,
        relay: relay.0,
        method: 1,
        first_seen,
        level: 30,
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
    let db = TempDb::with_views().await;
    let (relays, mut ids) = record(&db, &events).await;
    plant(&db, "event with no sighting", &relays, &mut ids).await;
    for b in [0xe1, 0xe2, 0xe3] {
        body(&db, D + 1, b).await;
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
    put_journal(&db, acknowledged, 20_797, &entries).await;

    let (report, _) = doctor(&db).await;
    assert_eq!(truth(&db).await, (1, vec![cut_text(acknowledged, 5)]));
    assert_eq!(counts(&report), only("events_without_sighting", 1));
    assert_eq!(cut_warnings(&report), [cut_text(acknowledged, 5)]);
    assert_eq!(report.exit_code(), 3);

    db.postgres()
        .execute("UPDATE epoch_journal SET n = n + 1", &[])
        .await
        .unwrap();
    let e = OpsCmd::Doctor {
        full: true,
        strict: false,
        report: false,
        probe: false,
        facts: Default::default(),
    }
    .run(db.store())
    .await
    .unwrap_err();
    assert!(
        e.to_string()
            .contains(&format!("read the journal row of epoch {acknowledged}")),
        "{e}"
    );
}

// Property: doctor reads a cut epoch of several journal rows as one: `--full` gives it one warning, with the sightings
// of the bodies that have none, in whichever row they are, and no fault; the bounded read gives one warning too, with
// the entries of every row as the most that the start writes. Source of truth: the 5 bodies whose sightings were
// refused, 3 of them in the first row and 2 in the second, and the number of entries written here.
#[tokio::test]
async fn cut_epoch_of_many_rows() {
    let events = synthetic(25);
    let db = TempDb::with_views().await;
    let (relays, _) = record(&db, &events[..20]).await;
    let mut writer = db.writer().await;
    half_written(&db, &mut writer, &events[20..], relays[0]).await;
    release(&db).await;
    let mut entries: Vec<Entry> = events[20..]
        .iter()
        .map(|e| entry(e.created_at, e.id.0, relays[0], W_MS))
        .collect();
    let not_stored = (0..PART).map(|i| {
        let mut id = [0xe5; 32];
        id[..8].copy_from_slice(&i.to_be_bytes());
        entry(1_700_000_000, id, relays[0], W_MS)
    });
    entries.splice(3..3, not_stored);
    db.postgres()
        .execute("DELETE FROM epoch_journal", &[])
        .await
        .unwrap();
    put_journal(&db, 2, 20_797, &entries).await;
    assert_eq!(journal_rows(&db).await.len(), 2);

    let (report, _) = doctor(&db).await;
    assert_eq!(counts(&report), Invariants::default().list().to_vec());
    assert_eq!(cut_warnings(&report), [cut_text(2, 5)]);
    assert_eq!(report.exit_code(), 0);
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
    let db = TempDb::with_views().await;
    let (relays, _) = record(&db, &events[..20]).await;
    let mut writer = db.writer().await;
    half_written(&db, &mut writer, &events[20..], relays[0]).await;
    release(&db).await;
    assert_eq!(truth(&db).await, (0, vec![cut_text(2, 5)]));

    let run = doctor_at_epochs(&db, NO_BOUND).await;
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
    let mut rows = Vec::new();
    let held = epoch_journal::each(&start, |row| rows.push(row)).await;
    let held = held.unwrap();
    assert_eq!((held.len(), rows.len()), (1, 1));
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
    assert!(epoch_journal::delete(&start, &held[0]).await.unwrap());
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
pub(crate) async fn token(db: &TempDb) -> String {
    db.postgres()
        .query_one("SELECT token::text FROM chain_token", &[])
        .await
        .unwrap()
        .get(0)
}

/// The chain id of `table`, in the form of docs/spec/data.md#writer-stopped, built here.
pub(crate) fn chain_id(db: &TempDb, table: &str, token: &str) -> String {
    format!("chain:{}:{table}:live:{token}", db.name())
}

/// The id of an insert of the import run `run`, in the form of docs/spec/data.md#writer-stopped, built here.
pub(crate) fn import_id(db: &TempDb, run: u16, token: &str) -> String {
    format!("import:{}:{run}:1:{token}", db.name())
}

/// An insert of `ch` into `sightings` with the query id `id` whose client died: the engine goes on with it
/// (docs/spec/data.md#writer-stopped). 5 rows of the relay 99 from the second `created_at` on land at once, then empty
/// blocks keep it running for 1,800 s, as long as `within` waits, so only the test ends it.
pub(crate) async fn insert_of_a_dead_client(
    db: &TempDb,
    ch: clickhouse::Client,
    id: &str,
    created_at: u64,
) {
    let insert = tokio::spawn({
        let id = id.to_owned();
        async move {
            ch.query(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                 SELECT ? + number, SHA256(toString(number)), 99, 'req', 0, now64(3), 20797, 1 FROM numbers(180000) \
                 WHERE number < 10 OR sleepEachRow(0.01) != 0",
            )
            .bind(created_at)
            .with_setting("query_id", id)
            .with_setting("max_threads", "1")
            .with_setting("max_block_size", "5")
            .with_setting("min_insert_block_size_rows", "1")
            .with_setting("min_insert_block_size_bytes", "1")
            .execute()
            .await
        }
    });
    until_running(db, id).await;
    within("the first block of the insert lands", async {
        while db
            .clickhouse()
            .query("SELECT count() FROM sightings WHERE relay = 99")
            .fetch_one::<u64>()
            .await
            .unwrap()
            < 5
        {}
    })
    .await;
    insert.abort();
    assert!(insert.await.unwrap_err().is_cancelled());
    assert_eq!(running(db, id).await, 1);
}

/// The queries with the id `id` that run, as the admin user reads `system.processes`.
pub(crate) async fn running(db: &TempDb, id: &str) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM system.processes WHERE query_id = ?")
        .bind(id)
        .fetch_one()
        .await
        .unwrap()
}

/// Returns when a query with the id `id` runs: the server lists a query some time after its client sent it.
pub(crate) async fn until_running(db: &TempDb, id: &str) {
    within("the held query runs", async {
        while running(db, id).await == 0 {}
    })
    .await;
}

/// The reads of the chain inserts in `system.processes` that `user` has made in this database (doctor as `collect`,
/// the prune as the admin user), as the admin user reads `system.query_log` after it flushed the logs.
pub(crate) async fn processes_reads(db: &TempDb, user: &str) -> u64 {
    db.clickhouse()
        .query("SYSTEM FLUSH LOGS query_log")
        .execute()
        .await
        .unwrap();
    db.clickhouse()
        .query(
            "SELECT count() FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
             AND user = ? AND startsWith(query, 'SELECT count() FROM system.processes WHERE startsWith(query_id')",
        )
        .bind(db.name())
        .bind(db.user(user))
        .fetch_one()
        .await
        .unwrap()
}

/// Stops the query `id` that this test started, as the admin user, and waits for it to end.
pub(crate) async fn kill(db: &TempDb, id: &str) {
    db.clickhouse()
        .query("KILL QUERY WHERE query_id = ? SYNC")
        .bind(id)
        .execute()
        .await
        .unwrap();
    assert_eq!(running(db, id).await, 0);
}

/// A read of `ch` with the id `id` that runs until the test stops it: 1,200 blocks of 100 rows, each block 0.1 s of
/// engine time. It ends with its client, so a failed test leaves none: two of them hold every thread that the server of a
/// hosted run has for reads, and a read of `doctor` in the next test ends at its bound. The engine ends such a read only
/// under `readonly`, which `reader` has.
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
        .with_setting("cancel_http_readonly_queries_on_client_close", "1")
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
// keep the insert running (0.05 s of engine time each, 1,800 s in all, as long as `within` waits, so only the test ends
// it) until the test stops it, which drops the waiting 5.
#[tokio::test]
async fn waits_for_a_running_chain_insert() {
    let db = TempDb::with_views().await;
    let id = chain_id(&db, "events", &token(&db).await);
    let ch = db.clickhouse_as("collect");
    let insert = tokio::spawn({
        let id = id.clone();
        async move {
            ch.query(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 SELECT 1, SHA256('author'), 1700000000 + number, SHA256(toString(number)), \
                 toFixedString('', 64), [], '', 0, 'meta', 20796 FROM numbers(180000) \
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
    // The insert day of these bodies is open, so doctor reads it.
    let on_the_day = |wait| Args {
        today: D,
        ..Args::waiting(wait)
    };
    let e = run_with(&collect, on_the_day(Duration::ZERO))
        .await
        .unwrap_err();
    assert!(
        matches!(
            e,
            bigbrotr_store::Error::EpochInFlight {
                epoch: None,
                waited_s: 0
            }
        ),
        "{e:?}"
    );
    // Doctor reads the processes at the call and at each poll. Two reads by this run, both while the insert runs,
    // and the run still going: the wait has seen the insert at a poll and goes on.
    let before = processes_reads(&db, "collect").await;
    let mut run = tokio::spawn(async move {
        run_with(&collect, on_the_day(NO_BOUND))
            .await
            .map(|d| OpsReport::Doctor(Box::new(d)))
    });
    tokio::select! {
        () = within("doctor polls the processes", async {
            while processes_reads(&db, "collect").await < before + 2 {}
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
// its document with that body counted while both queries still run. The queries run as the reader of the test
// (`TempDb::reader`: the grants of `reader`, and query slots of its own). Source of truth:
// docs/spec/security.md#hostile-reader, the ids built here, `system.processes` as the admin user, and `truth`.
#[tokio::test]
async fn foreign_query_is_no_chain_insert() {
    let db = TempDb::with_views().await;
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
    let reader = db.reader().await;
    let held = [
        hold(db.clickhouse_as(&reader), &public),
        hold(db.clickhouse_as(&reader), &wrong),
    ];
    until_running(&db, &public).await;
    until_running(&db, &wrong).await;

    let report = within(
        "doctor ends beside the queries of reader",
        Box::pin(doctor_as(&db, "collect", D)),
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
    // as at the end of a failed test: the client goes, and nobody stops the query
    for h in held {
        h.abort();
        assert!(h.await.unwrap_err().is_cancelled());
    }
    within("the queries of reader end with their client", async {
        while running(&db, &public).await + running(&db, &wrong).await > 0 {}
    })
    .await;
}

// Property: a user that cannot read `system.processes` never takes the writer as stopped: with the lock free and a
// body with no sighting, doctor as `census` gives no document and the engine's ACCESS_DENIED error, which names
// `system.processes`. While collect holds the lock, doctor waits for its next epoch and reads no process: `census`
// gets past the invariants, and its first refused read is `system.detached_parts`, which no migration grants to
// `census` either (migrations/clickhouse/views.sql grants it to `collect` only). `census` is never a user of doctor
// (cli.md#doctor), so "census gets its report" reads as: it passes the wait with no read of `system.processes`, and
// its first error names `system.detached_parts` and not `system.processes`. Source of truth: the grants of
// migrations/clickhouse, and the body planted here with SQL.
#[tokio::test]
async fn no_processes_read_is_an_error() {
    let db = TempDb::with_views().await;
    let (relays, mut ids) = record(&db, &synthetic(5)).await;
    plant(&db, "event with no sighting", &relays, &mut ids).await;
    let denied = |e: &bigbrotr_store::Error, table: &str| {
        matches!(e, bigbrotr_store::Error::ClickHouse { source, .. }
            if source.to_string().contains("(ACCESS_DENIED)") && source.to_string().contains(table))
    };

    let e = doctor_as(&db, "census", D).await.unwrap_err();
    assert!(denied(&e, "system.processes"), "{e}");

    let collect = another_store(&db).await;
    let collect = collect.collect_lock().await.unwrap();
    let mut writer = db.writer().await;
    let census = db.store_as("census").await;
    let run = doctor_at_epochs_as(&db, census, Args::waiting(NO_BOUND)).await;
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
    assert!(denied(&e, "system.detached_parts"), "{e}");
    assert!(!format!("{e:?}").contains("system.processes"), "{e:?}");
    drop(collect);
}

// Property (#1530, docs/spec/flow.md#disk): `disk` of doctor gives the three guards of `disk_free_min`: inserts
// refused at the value, collection stopped at 4/3 of it, history at 5/3; with `"auto"` on a new install the value is
// the floor of 10 GB; the document validates against the committed schema and has no `backup` section with no
// target; with no value from the app the three keys are absent, never guessed. Source of
// truth: the ratios of docs/spec/flow.md#disk, computed here by hand.
#[tokio::test]
async fn disk_guards() {
    use bigbrotr_store::disk::DiskFreeMin;
    let db = TempDb::with_views().await;
    for (min, refuse, collection, history) in [
        (
            DiskFreeMin::Bytes(30_000_000_000),
            30_000_000_000,
            40_000_000_000,
            50_000_000_000,
        ),
        (
            DiskFreeMin::Auto,
            10_000_000_000,
            13_333_333_333,
            16_666_666_666,
        ),
    ] {
        let doc = run_with(
            db.store(),
            Args {
                disk_free_min: Some(min),
                target: None,
                ..Args::waiting(Duration::ZERO)
            },
        )
        .await
        .unwrap();
        let d = &doc.disk;
        assert_eq!(
            (
                d.refuse_bytes,
                d.collection_guard_bytes,
                d.history_guard_bytes
            ),
            (Some(refuse), Some(collection), Some(history)),
            "{min:?}"
        );
        assert!(doc.backup.is_none());
        let report = OpsReport::Doctor(Box::new(doc));
        let value: Value = serde_json::from_str(&json(&report)).unwrap();
        let schema = committed_schema();
        assert_eq!(
            schema_errors(&schema, &schema, &value, "doctor"),
            Vec::<String>::new()
        );
        assert!(value.get("backup").is_none());
    }

    // No value from the app (a configuration file that was not read): no guard is guessed. The three keys are absent,
    // the document still validates and exits 0.
    let doc = run_with(
        db.store(),
        Args {
            disk_free_min: None,
            target: None,
            ..Args::waiting(Duration::ZERO)
        },
    )
    .await
    .unwrap();
    let report = OpsReport::Doctor(Box::new(doc));
    let value: Value = serde_json::from_str(&json(&report)).unwrap();
    let schema = committed_schema();
    assert_eq!(
        schema_errors(&schema, &schema, &value, "doctor"),
        Vec::<String>::new()
    );
    let disk = value["disk"].as_object().unwrap();
    assert_eq!(
        disk.keys().map(String::as_str).collect::<Vec<_>>(),
        ["epoch_sync", "free_bytes", "free_ratio"]
    );
    assert_eq!(report.exit_code(), 0);
}

// Property (test `doctor::strict_counts_warnings`): with collect stopped and no clean stop, `doctor` finds one warning
// and no problem: it exits 0 with `ok` true, and `doctor --strict` exits 3 with `ok` false and the same findings. With
// the clean stop in place both exit 0. Source of truth: docs/spec/cli.md#exit-codes, the `batch` row and the mark
// written here.
#[tokio::test]
async fn strict_counts_warnings() {
    let db = TempDb::with_views().await;
    let doctor = async |strict: bool| {
        let report = OpsCmd::Doctor {
            full: false,
            strict,
            report: false,
            probe: false,
            facts: Default::default(),
        }
        .run(db.store())
        .await
        .unwrap();
        let code = report.exit_code();
        let OpsReport::Doctor(doc) = report else {
            panic!("not a doctor document")
        };
        (code, doc)
    };
    collect_ran(&db).await;
    batches_on(&mut db.writers().await, 1, D).await;
    let (code, doc) = doctor(false).await;
    assert_eq!((code, doc.ok), (0, true), "{:?}", doc.findings);
    assert_eq!((doc.summary.warn, doc.summary.fail), (1, 0));
    let (code, strict) = doctor(true).await;
    assert_eq!((code, strict.ok), (3, false));
    assert_eq!(strict.findings, doc.findings);

    super::clean_stop(&db).await;
    for strict in [false, true] {
        assert_eq!(doctor(strict).await.0, 0, "strict {strict}");
    }
}
