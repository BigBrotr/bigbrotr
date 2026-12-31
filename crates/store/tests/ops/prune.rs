//! `prune` (docs/spec/cli.md#prune, docs/spec/data.md#prune): the months `--before` drops, the refusals, the restart
//! after a kill, the `removed` marker as `bb.presence` reads it, a second prune and collect beside it, and the SQL
//! users that may not drop; then the forms of v0.5 (`--provenance`, `--kinds [--to]`, `--author`, `--id`). The record
//! is planted through the writer and with SQL written here; the checks read the engine (`system.parts`, the tables,
//! `prune_log`, `job`) with SQL written here.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU16;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::Provenance;
use bigbrotr_core::url::canonical;
use bigbrotr_core::verify::Admitted;
use bigbrotr_core::{Access, Event, KindPolicy, Level, Method, RelayId};
use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_store::dedupe::fallback::{Key, resolve};
use bigbrotr_store::dedupe::{Recent, Seen};
use bigbrotr_store::locator::Locator;
use bigbrotr_store::migrations::Target;
use bigbrotr_store::ops::backup::run;
use bigbrotr_store::ops::backup::verify::{self, Scope};
use bigbrotr_store::ops::doctor::{self, DoctorDoc, Severity};
use bigbrotr_store::ops::prune::{
    self, Action, Args, HeldDoc, History, KindList, Month, Poorer, PruneDoc,
};
use bigbrotr_store::ops::{Hooks, LOCATORS, OpsCmd, OpsReport, compact, rebuild};
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::{
    Block, BlockAck, Checkpoint, Claim, Epoch, ImportSighting, ImportWriter, SampleOutcome,
    SampleRow, SessionMethod, SessionRow, Writer,
};
use bigbrotr_store::{Error, Store};

mod marked;
mod present;
mod statistics;

use super::doctor::{DAY_MS, within};
use super::{SEAL_MS, W_MS, another_store, copy, end_session, random_rows, record, session};

/// The month of `--before` in these tests.
pub(crate) const M: &str = "2025-01";

pub(crate) fn month(text: &str) -> Month {
    Month::parse(text).unwrap()
}

/// The first second of `M`.
fn m_start() -> u64 {
    month(M).start_s()
}

/// Five events at second 1,000 of each month of 2024-11 to 2025-02, and one at each side of the start of `M`: the last
/// second of 2024-12 and the first of 2025-01.
pub(crate) fn events() -> Vec<Event> {
    let mut out = Vec::new();
    for m in MONTHS {
        out.extend(synthetic_at(5, month(m).start_s() + 1_000));
    }
    out.extend(synthetic_at(1, m_start() - 1));
    out.extend(synthetic_at(1, m_start()));
    out
}

/// The months of the records of this module.
const MONTHS: [&str; 4] = ["2024-11", "2024-12", "2025-01", "2025-02"];

/// `n` transitions of each event on `relay`, as the audits of collect write them: `gone` first, then `back` and `gone`
/// by turns, one per day from the day after `created_at`.
pub(crate) async fn audited(db: &TempDb, relay: RelayId, transitions: &[(&Event, u64)]) {
    let mut rows = Vec::new();
    for (e, n) in transitions {
        for i in 0..*n {
            rows.push(format!(
                "({}, unhex('{}'), {}, fromUnixTimestamp64Milli({}), '{}', {})",
                e.created_at,
                hex::encode(e.id.0),
                relay.0,
                (e.created_at + 86_400 * (i + 1)) * 1_000,
                if i % 2 == 0 { "gone" } else { "back" },
                i + 1
            ));
        }
    }
    db.clickhouse()
        .query(&format!(
            "INSERT INTO transitions (created_at, id, relay, at, state, session) VALUES {}",
            rows.join(", ")
        ))
        .execute()
        .await
        .unwrap();
}

/// Transitions on the first relay in each month of `MONTHS`: one of its first event in `events`, three of its last one,
/// none of the others.
async fn audit_months(db: &TempDb, events: &[Event], relays: &[RelayId]) {
    let starts = MONTHS.map(|m| month(m).start_s());
    let mut transitions = Vec::new();
    for start in starts {
        let of_month = of(events, |e| {
            starts.iter().filter(|s| **s <= e.created_at).max() == Some(&start)
        });
        transitions.push((of_month[0], 1));
        transitions.push((of_month[of_month.len() - 1], 3));
    }
    audited(db, relays[0], &transitions).await;
}

/// A record of `events()` as collect writes it, the transitions of `audit_months`, and two `samples` rows asked in each
/// month of `MONTHS`.
pub(crate) async fn setup() -> (TempDb, Vec<Event>, Vec<RelayId>) {
    setup_in(TempDb::with_views().await).await
}

/// The record of `setup` in the migrated pair `db`.
pub(crate) async fn setup_in(db: TempDb) -> (TempDb, Vec<Event>, Vec<RelayId>) {
    let events = events();
    let (relays, _) = record(&db, &events).await;
    audit_months(&db, &events, &relays).await;
    for (i, m) in MONTHS.iter().enumerate() {
        let asked_ms = (month(m).start_s() + 3_600) * 1_000;
        for j in 0..2u64 {
            let e = &events[i * 5];
            db.clickhouse()
                .query(
                    "INSERT INTO samples (relay, session, id, created_at, kind, claim, outcome, asked_at, ins) \
                     SELECT 1, ?, unhex(?), ?, ?, 'known', 'served', fromUnixTimestamp64Milli(?), 20797",
                )
                .bind(j + 1)
                .bind(hex::encode(e.id.0))
                .bind(e.created_at)
                .bind(e.kind.0)
                .bind(i64::try_from(asked_ms).unwrap() + i64::try_from(j).unwrap())
                .execute()
                .await
                .unwrap();
        }
    }
    (db, events, relays)
}

/// The active partitions `(table, partition id)` of the four tables that `--before` drops from.
pub(crate) async fn partitions(db: &TempDb) -> BTreeSet<(String, String)> {
    db.clickhouse()
        .query(
            "SELECT DISTINCT table, partition_id FROM system.parts WHERE active AND database = currentDatabase() \
             AND table IN ('events', 'sightings', 'transitions', 'samples')",
        )
        .fetch_all::<(String, String)>()
        .await
        .unwrap()
        .into_iter()
        .collect()
}

/// Each table with each partition of `ids`.
fn expect(ids: &[&str]) -> BTreeSet<(String, String)> {
    ["events", "sightings", "transitions", "samples"]
        .iter()
        .flat_map(|t| ids.iter().map(|p| ((*t).to_owned(), (*p).to_owned())))
        .collect()
}

/// The rows of the four tables before the start of `M`, before any merge: what the drop removes.
async fn rows_before_m(db: &TempDb) -> u64 {
    db.clickhouse()
        .query(
            "SELECT assumeNotNull((SELECT count() FROM events WHERE created_at < ?) + (SELECT count() FROM sightings \
             WHERE created_at < ?) + (SELECT count() FROM transitions WHERE created_at < ?) \
             + (SELECT count() FROM samples WHERE asked_at < toDateTime64(?, 3)))",
        )
        .bind(m_start())
        .bind(m_start())
        .bind(m_start())
        .bind(m_start())
        .fetch_one()
        .await
        .unwrap()
}

/// `prune_log` after the merge: id, arg, tables joined by a comma, state, step, rows.
type LogRow = (u64, String, String, String, u8, u64);

pub(crate) async fn log(db: &TempDb) -> Vec<LogRow> {
    db.clickhouse()
        .query("SELECT id, arg, arrayStringConcat(tables, ','), toString(state), step, rows FROM prune_log FINAL ORDER BY id")
        .fetch_all()
        .await
        .unwrap()
}

async fn jobs(db: &TempDb) -> Vec<(String, String, String)> {
    db.postgres()
        .query("SELECT name, state, args::text FROM job ORDER BY name", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

/// Every row of the four tables, as text, sorted: equal records give equal lists.
async fn record_rows(db: &TempDb) -> Vec<String> {
    db.clickhouse()
        .query(
            "SELECT r FROM (SELECT concat('events ', toString(created_at), ' ', hex(id), ' ', toString(ins)) AS r FROM events \
             UNION ALL SELECT concat('sightings ', toString(created_at), ' ', hex(id), ' ', toString(relay), ' ', \
             toString(method)) FROM sightings \
             UNION ALL SELECT concat('transitions ', toString(created_at), ' ', hex(id), ' ', toString(relay), ' ', \
             toString(toUnixTimestamp64Milli(at)), ' ', toString(state)) FROM transitions \
             UNION ALL SELECT concat('samples ', toString(session), ' ', hex(id), ' ', toString(asked_at)) FROM samples) \
             ORDER BY r",
        )
        .fetch_all()
        .await
        .unwrap()
}

/// The prune of the tests: `--before M --confirm=M` with live only.
pub(crate) async fn prune_m(store: &Store) -> Result<PruneDoc, Error> {
    prune::before(store, month(M), History::LiveOnly, Some(M), false).await
}

/// `doctor --full`: no day job runs in these tests, so no closed day has a stored check, and a plain run does not count it.
async fn doctor(db: &TempDb) -> (u8, DoctorDoc) {
    let args = doctor::Args {
        full: true,
        ..doctor::Args::waiting(Duration::ZERO)
    };
    let doc = doctor::run_with(db.store(), args).await.unwrap();
    (OpsReport::Doctor(Box::new(doc.clone())).exit_code(), doc)
}

// Property: `prune --before 2025-01 --confirm=2025-01` leaves exactly the partitions of 2025 in `events`, `sightings`,
// `transitions` and `samples`, one `prune_log` row `done` at step 3 with the months 2024-11 and 2024-12 and the rows of
// the dropped partitions, and one queued `rebuild:<locator>` job per locator; the event of the last second of 2024-12
// goes and the one of the first second of 2025-01 stays; `--dry-run` gives the same plan and changes nothing. Source of
// truth: docs/spec/config.md#prune (whole `created_at` months, `samples` by `asked_at`), docs/spec/data.md#prune (the
// marker, the locator rebuild), the rows counted here with SQL before the prune, and the planted events.
#[tokio::test]
async fn before_drops_months() {
    let (db, events, _) = setup().await;
    let all = partitions(&db).await;
    assert_eq!(all, expect(&["202411", "202412", "202501", "202502"]));
    let want_rows = rows_before_m(&db).await;
    let before_rows = record_rows(&db).await;

    let plan = prune::before(db.store(), month(M), History::LiveOnly, None, true)
        .await
        .unwrap();
    assert_eq!(plan.months, vec![202_411, 202_412]);
    assert_eq!(plan.samples_months, vec![202_411, 202_412]);
    assert_eq!(plan.rows, want_rows);
    assert!(plan.bytes > 0);
    assert_eq!((plan.id, plan.dry_run, plan.free_bytes), (None, true, None));
    assert_eq!(partitions(&db).await, all);
    assert_eq!(record_rows(&db).await, before_rows);
    assert!(log(&db).await.is_empty());
    assert!(jobs(&db).await.is_empty());

    let since_m = History::From(m_start());
    let doc = prune::before(db.store(), month(M), since_m, Some(M), false)
        .await
        .unwrap();
    assert_eq!(partitions(&db).await, expect(&["202501", "202502"]));
    assert_eq!(doc.id, Some(1));
    assert_eq!(doc.rows, want_rows);
    assert_eq!(
        log(&db).await,
        vec![(
            1,
            "[202411,202412]".to_owned(),
            "sightings,transitions,samples,events".to_owned(),
            "done".to_owned(),
            3,
            want_rows
        )]
    );
    // jsonb writes the shorter key first.
    let args = r#"{"prune": 1, "months": [202411, 202412]}"#.to_owned();
    assert_eq!(
        jobs(&db).await,
        ["by_author", "by_time", "id_index", "tags"]
            .iter()
            .map(|l| (format!("rebuild:{l}"), "queued".to_owned(), args.clone()))
            .collect::<Vec<_>>()
    );
    let kept: BTreeSet<String> = events
        .iter()
        .filter(|e| e.created_at >= m_start())
        .map(|e| hex::encode_upper(e.id.0))
        .collect();
    let stored: BTreeSet<String> = db
        .clickhouse()
        .query("SELECT hex(id) FROM events")
        .fetch_all::<String>()
        .await
        .unwrap()
        .into_iter()
        .collect();
    assert_eq!(stored, kept);
    assert_eq!(kept.len(), 11);

    // A second run finds nothing before the month: no new row, no new job.
    let again = prune_m(db.store()).await.unwrap();
    assert_eq!((again.months.len(), again.id), (0, None));
    assert_eq!(log(&db).await.len(), 1);
    assert_eq!(jobs(&db).await.len(), 4);
    db.known_by_the_rule().await;
}

// Property (docs/spec/cli.md#prune): the plan of a prune names the newest complete backup, which holds what goes, until
// when it stays at least, 35 days after its start, how many of its partitions passed no proof and how many of its parts
// failed their last one, also when an older backup of them passed; with no backup it names none. The run itself says the same. Source of truth: the manifest at the target, and the partitions proven here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plan_names_the_backup() {
    let (db, _, _) = setup().await;
    let target = super::backup::target(&db).await;
    let held = async |dry_run: bool| {
        let since_m = History::From(m_start());
        let confirm = (!dry_run).then_some(M);
        let doc = prune::before(db.store(), month(M), since_m, confirm, dry_run).await;
        doc.unwrap().held
    };
    assert_eq!(held(true).await, None);

    let collect = db.store().collect_lock().await.unwrap();
    let at = super::backup::start();
    let backup = async |at: i64| {
        let of = super::backup::plan(at);
        let id = run(db.store(), &target, of).await.unwrap().id;
        let m = super::backup::manifest(&target, &id).await;
        let partitions = u64::try_from(m.tables.len()).unwrap();
        let held = HeldDoc {
            id,
            kept_days: 35,
            until_ms: (at - at % 60 + 35 * 86_400) * 1000,
            partitions,
            unproven: partitions,
            damaged: 0,
        };
        (m, held)
    };
    let v = super::verify::v();
    let passes = async |id: &str| {
        let all = verify::run(db.store(), &target, Some(id), Scope::All, &v);
        let all = super::governor::with_go_ahead(&db, &collect, all).await;
        all.unwrap().into_doc().unwrap().ok
    };
    let (_, first) = backup(at).await;
    assert_eq!(held(true).await, Some(first.clone()));
    assert!(passes(&first.id).await);
    let proven = HeldDoc {
        unproven: 0,
        ..first
    };
    assert_eq!(held(true).await, Some(proven));

    // The new rows of a month that passed on the first backup are damaged in the second.
    super::backup::insert(&db, super::backup::DEC, 2, 9_000).await;
    let (m, second) = backup(at + 60).await;
    let piece = &super::backup::entry(&m, "events", "202412").piece;
    let file = super::verify::data_file(&target, piece).await;
    super::verify::damage(&target, &file, |b| b.truncate(b.len() - 9)).await;
    assert!(!passes(&second.id).await);
    drop(collect);
    let damaged = HeldDoc {
        unproven: 0,
        damaged: 1,
        ..second
    };
    for dry_run in [true, false] {
        assert_eq!(held(dry_run).await, Some(damaged.clone()));
    }
    super::backup::clean(&target).await;
}

// Property: with `since = "all"`, with a `since` before the month, without `--confirm` outside a dry run, with a
// `--confirm` that is not the month, before 2020-01, after 2040-01, and from the command tree without the `since` of
// the file, `prune` is exit 2 and changes nothing. Source of truth: docs/spec/config.md#prune (the stop while `since`
// asks history for months before M), docs/spec/cli.md#exit-codes (2: `prune` refused, `--confirm` missing), and the
// partitions of docs/spec/data.md#partitions.
#[tokio::test]
async fn refuses_while_since_asks() {
    let (db, _, _) = setup().await;
    let all = partitions(&db).await;
    let rows = record_rows(&db).await;
    let cases: [(&str, History, Option<&str>); 6] = [
        (M, History::All, Some(M)),
        (M, History::From(m_start() - 86_400), Some(M)),
        (M, History::LiveOnly, None),
        (M, History::LiveOnly, Some("2024-12")),
        ("2019-12", History::LiveOnly, Some("2019-12")),
        ("2040-02", History::LiveOnly, Some("2040-02")),
    ];
    for (m, since, confirm) in cases {
        let e = prune::before(db.store(), month(m), since, confirm, false)
            .await
            .unwrap_err();
        assert!(matches!(e, Error::PruneRefused { .. }), "{e}");
        assert_eq!(e.exit_code(), 2, "{e}");
    }
    let Error::PruneRefused { reason, fix } =
        prune::before(db.store(), month(M), History::All, Some(M), false)
            .await
            .unwrap_err()
    else {
        panic!("not a refusal")
    };
    assert!(
        reason.contains("since = \"all\" asks history for months before 2025-01"),
        "{reason}"
    );
    // The example of docs/spec/cli.md#prune, word for word.
    assert_eq!(
        fix,
        "since = \"2025-01-01\"\nthen: bigbrotr config env && docker compose up -d"
    );

    let cmd = OpsCmd::Prune(Args {
        before: Some(month(M)),
        import: None,
        provenance: false,
        kinds: None,
        marked: false,
        to: None,
        author: None,
        id: None,
        dry_run: false,
        confirm: Some(M.to_owned()),
        since: None,
        sightings: None,
        stores: None,
    });
    assert_eq!(cmd.run(db.store()).await.unwrap_err().exit_code(), 2);

    assert_eq!(partitions(&db).await, all);
    assert_eq!(record_rows(&db).await, rows);
    assert!(log(&db).await.is_empty());
    assert!(jobs(&db).await.is_empty());
}

// Property: a `prune --before` killed after step 0, 2 or 3 leaves a `running` row; `doctor` then exits 0 with the
// warning `prune in progress: months 2024-11 → 2024-12, step <n> of 3` and does not count the two invariants of the
// write chain (after step 2 the events of the months have no sighting); maintain's start (`finish_running`) runs the
// next steps, also on a store whose PostgreSQL session ended meanwhile (#1574); after it the row is `done`, both
// invariants are 0, `prune_keys` holds no row of the run, and the record and the row equal those of the same prune
// without a kill on a twin record. `--kinds`: `restart_after_crash_kind`, a test of its own so that each stays under
// the hard limit of one test (docs/spec/code.md#test-budget). Source of truth: docs/spec/data.md#prune-restart (the
// test `prune::restart_after_crash`), the twin record pruned here without a kill.
#[tokio::test]
async fn restart_after_crash() {
    let (twin, _, _) = setup().await;
    prune_m(twin.store()).await.unwrap();
    let want = record_rows(&twin).await;
    let want_log = log(&twin).await;

    for stop in [0u8, 2, 3] {
        let (db, _, _) = setup().await;
        prune::before_with(db.store(), month(M), History::LiveOnly, Hooks::killed(stop))
            .await
            .unwrap();
        let (code, doc) = doctor(&db).await;
        assert_eq!(code, 0, "step {stop}: {doc:?}");
        let warning: Vec<_> = doc
            .findings
            .iter()
            .filter(|f| f.severity == Severity::Warning)
            .map(|f| f.detail.clone())
            .collect();
        assert_eq!(
            warning,
            vec![format!(
                "prune in progress: months 2024-11 → 2024-12, step {stop} of 3"
            )]
        );
        let raised = doc.invariants.unwrap().events_without_sighting;
        assert_eq!(
            raised > 0,
            stop == 2,
            "step {stop}: events without sighting {raised}"
        );
        assert!(doc.findings.iter().all(|f| f.severity == Severity::Warning));
        assert_eq!(doc.prune.as_ref().map(|p| p.step), Some(stop));

        end_session(&db).await;
        assert_eq!(prune::finish_running(db.store()).await.unwrap(), vec![1]);
        let (code, doc) = doctor(&db).await;
        assert_eq!(code, 0);
        assert!(doc.findings.is_empty(), "{:?}", doc.findings);
        assert!(doc.prune.is_none());
        let inv = doc.invariants.unwrap();
        assert_eq!(
            (inv.sightings_without_event, inv.events_without_sighting),
            (0, 0)
        );
        let keys: u64 = db
            .clickhouse()
            .query("SELECT count() FROM prune_keys WHERE run = 1")
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(keys, 0);
        assert_eq!(record_rows(&db).await, want, "step {stop}");
        assert_eq!(log(&db).await, want_log, "step {stop}");
        assert_eq!(jobs(&db).await.len(), 4);
        // Nothing is left to finish.
        assert!(prune::finish_running(db.store()).await.unwrap().is_empty());
        db.known_by_the_rule().await;
    }
}

/// The user `canon_loader` that the dictionary `canon` of `bb.presence` logs in as, with its one grant on the map of
/// this database: an installation defines it in `deploy/clickhouse/users.d`, the shared test engine by SQL here.
pub(crate) async fn canon_loader(db: &TempDb) {
    for sql in [
        "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
        format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name()),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
}

/// The URL and the answer of every relay that collect read up to `at` ms, from `bb.presence_of`, as the reader of the
/// test (`TempDb::reader`: the grants of `reader`, and query slots of its own).
async fn presence(db: &TempDb, e: &Event, at_ms: i64) -> Vec<(String, String, String)> {
    presence_as(&db.clickhouse_as(&db.reader().await), db, e, at_ms).await
}

/// `presence`, as the user of `ch`.
pub(crate) async fn presence_as(
    ch: &clickhouse::Client,
    db: &TempDb,
    e: &Event,
    at_ms: i64,
) -> Vec<(String, String, String)> {
    let target = Target {
        database: db.name().to_owned(),
    };
    ch.query(&target.statement(&format!(
            "SELECT relay, presence, ifNull(reason, '') FROM bb.presence_of(id = '{}', at = {at_ms}) ORDER BY relay",
            hex::encode(e.id.0)
        )))
        .fetch_all()
        .await
        .unwrap()
}

fn answers(rows: &[(&str, &str, &str)]) -> Vec<(String, String, String)> {
    rows.iter()
        .map(|(u, p, r)| ((*u).to_owned(), (*p).to_owned(), (*r).to_owned()))
        .collect()
}

/// The tables that a prune or `keep` changes: the record of the events, the row of the action and its keys, and the
/// locators, which maintain rebuilds after it (docs/spec/data.md#prune).
const PRUNED: [&str; 10] = [
    "events",
    "sightings",
    "transitions",
    "samples",
    "prune_log",
    "prune_keys",
    "id_index",
    "tags",
    "by_time",
    "by_author",
];

/// The rows and the sum of the row hashes of every other table of the record.
async fn kept_tables(db: &TempDb) -> BTreeMap<String, (u64, u64)> {
    let ch = db.clickhouse();
    let tables: Vec<String> = ch
        .query(
            "SELECT name FROM system.tables WHERE database = currentDatabase() AND engine LIKE '%MergeTree' \
             AND NOT has(?, name)",
        )
        .bind(&PRUNED[..])
        .fetch_all()
        .await
        .unwrap();
    let mut out = BTreeMap::new();
    for table in tables {
        let rows = ch
            .query(&format!(
                "SELECT count(), sum(cityHash64(toString(tuple(*)))) FROM `{table}`"
            ))
            .fetch_one()
            .await
            .unwrap();
        out.insert(table, rows);
    }
    out
}

// Property: after `keep` of 2024-11, `prune --before 2025-01` and a `prune --kinds` before 2025-02, every statistics
// table (3 random rows in each) and every other table that a removal does not name equals its value before. For an
// event of each removed window `bb.presence` answers `unknown` with the reason `removed`, on a relay that served it and
// on a relay whose closed `req` session covered its second without it (`absent` before); a sighting of the event
// written after the removals, with an insert day after the day of the `prune_log` row, answers `served` on its relay,
// and the other relay stays `unknown`, `removed`. Source of truth: docs/spec/config.md#prune ("every statistics table
// equals its value before"), docs/spec/data.md#presence (removed data, a sighting written after the prune wins over the
// marker), the tables that `system.tables` lists, and the sessions and sightings planted here.
#[tokio::test]
async fn prune_keeps_statistics() {
    let (db, events, relays) = setup().await;
    canon_loader(&db).await;
    // One event of each window: the month of `keep`, the last month before `M`, and the month `M`, by its kind.
    let gone = [&events[0], &events[5], &events[10]];
    assert!(gone[0].created_at < month("2024-12").start_s());
    assert!((month("2024-12").start_s()..m_start()).contains(&gone[1].created_at));
    assert!((m_start()..month("2025-02").start_s()).contains(&gone[2].created_at));
    let e = gone[0];
    let url = canonical("wss://relay-quiet.example.com").unwrap();
    let quiet = db.store().relay_id(&url, "operator").await.unwrap();
    let mut writer = db.writer().await;
    let mut ids = writer.session_ids();
    let mut epoch = testkit::epoch(2);
    for e in gone {
        epoch.push_session(SessionRow {
            t_from: e.created_at - 10,
            t_to: e.created_at + 10,
            ..session(ids.next().await.unwrap(), quiet, SessionMethod::Req)
        });
    }
    testkit::seal(&mut epoch, SEAL_MS + 1_000, W_MS + 1_000);
    writer.commit(&epoch).await.unwrap();

    // 2100-01-01: an instant after every row of the test.
    let at = 4_102_444_800_000;
    let r0 = "wss://relay0.example.com";
    let r1 = "wss://relay1.example.com";
    let rq = "wss://relay-quiet.example.com";
    for e in gone {
        assert_eq!(
            presence(&db, e, at).await,
            answers(&[(rq, "absent", ""), (r0, "served", ""), (r1, "served", "")])
        );
    }
    let empty: Vec<String> = kept_tables(&db)
        .await
        .into_iter()
        .filter(|(_, (rows, _))| *rows == 0)
        .map(|(table, _)| table)
        .collect();
    for table in &empty {
        random_rows(&db, table).await;
    }
    let before = kept_tables(&db).await;
    assert!(before.contains_key("relay_day") && before.values().all(|(rows, _)| *rows > 0));

    let kept = prune::keep(db.store(), month("2024-11")).await.unwrap();
    assert_eq!(kept.id, Some(1));
    prune_m(db.store()).await.unwrap();
    let of_kind = kinds(
        &gone[2].kind.0.to_string(),
        None,
        Some(month("2025-02")),
        Level::Skip,
    );
    assert_eq!(confirmed(db.store(), of_kind).await.kinds[0].id, Some(3));
    assert_eq!(kept_tables(&db).await, before);
    for e in gone {
        assert_eq!(
            presence(&db, e, at).await,
            answers(&[
                (rq, "unknown", "removed"),
                (r0, "unknown", "removed"),
                (r1, "unknown", "removed")
            ])
        );
    }

    // The event arrives again on relay 0 the day after the prune: a new body and a sighting with that insert day.
    let pruned_ms: i64 = db
        .clickhouse()
        .query("SELECT toUnixTimestamp64Milli(max(at)) FROM prune_log FINAL")
        .fetch_one()
        .await
        .unwrap();
    let mut again = testkit::epoch(3);
    again.push(copy(e, relays[0], pruned_ms + 86_400_000), Seen::New);
    testkit::seal(&mut again, pruned_ms + 86_400_000, pruned_ms + 86_400_000);
    writer.commit(&again).await.unwrap();
    assert_eq!(
        presence(&db, e, at).await,
        answers(&[
            (rq, "unknown", "removed"),
            (r0, "served", ""),
            (r1, "unknown", "removed")
        ])
    );
}

// Property: `keep` of 2024-11, the oldest of the four months of the record, removes that month from `events`,
// `sightings`, `transitions` and `samples` and nothing else: every row left is one of before, none is of 2024-11, and
// each other month has its rows of before. It writes one `prune_log` row `keep` with that month, `done` at step 3, with
// the rows counted here; each locator is queued for rebuild; `doctor` exits 0. The same call again finds nothing and
// writes no row. One that stopped after step 2 is finished by `finish_running` (maintain's start) to the same record.
// Two at once give one row. The SQL user `collect` is refused and changes nothing. Source of truth:
// docs/spec/config.md#keep (what a month removal takes), docs/spec/data.md#small-record (`what`, `arg`), and the rows
// read here with SQL.
#[tokio::test]
async fn keep_form() {
    let old = month("2024-11");
    let (db, _, _) = setup().await;
    let before = record_rows(&db).await;
    let e = prune::keep(&db.store_as("collect").await, old)
        .await
        .unwrap_err();
    assert_may_not_drop(&e, &db.user("collect"));
    assert_eq!(record_rows(&db).await, before);
    assert!(log(&db).await.is_empty());

    let in_old = "FROM {} WHERE {} >= toDateTime('2024-11-01 00:00:00', 'UTC') AND {} < toDateTime('2024-12-01 00:00:00', 'UTC')";
    let of_old = async |db: &TempDb| {
        let mut rows = 0;
        for (table, time) in [
            ("events", "toDateTime(created_at)"),
            ("sightings", "toDateTime(created_at)"),
            ("transitions", "toDateTime(created_at)"),
            ("samples", "asked_at"),
        ] {
            let window = in_old.replacen("{}", table, 1).replace("{}", time);
            rows += db
                .clickhouse()
                .query(&format!("SELECT count() {window}"))
                .fetch_one::<u64>()
                .await
                .unwrap();
        }
        rows
    };
    let gone = of_old(&db).await;
    assert!(gone > 0);
    let kept = prune::keep(db.store(), old).await.unwrap();
    assert_eq!((kept.id, kept.rows, kept.finished), (Some(1), gone, vec![]));
    assert_eq!(of_old(&db).await, 0);
    let after = record_rows(&db).await;
    assert!(after.iter().all(|r| before.contains(r)));
    assert_eq!(u64::try_from(before.len() - after.len()).unwrap(), gone);
    assert_eq!(
        partitions(&db).await,
        expect(&["202412", "202501", "202502"])
    );
    assert_eq!(
        forms_logged(&db).await,
        vec![(
            "keep".to_owned(),
            "[202411]".to_owned(),
            "sightings,transitions,samples,events".to_owned(),
            "done".to_owned(),
            3
        )]
    );
    assert_eq!(jobs(&db).await.len(), 4);
    doctor_clean(&db).await;

    let again = prune::keep(db.store(), old).await.unwrap();
    assert_eq!((again.id, again.rows), (None, 0));
    assert_eq!(log(&db).await.len(), 1);

    let (db, _, _) = setup().await;
    prune::keep_with(db.store(), old, Hooks::killed(2))
        .await
        .unwrap();
    let (code, doc) = doctor(&db).await;
    assert_eq!(code, 0, "{doc:?}");
    assert_eq!(
        doc.findings
            .iter()
            .map(|f| f.detail.as_str())
            .collect::<Vec<_>>(),
        ["prune in progress: keep 2024-11, step 2 of 3"]
    );
    assert_eq!(prune::finish_running(db.store()).await.unwrap(), vec![1]);
    assert_eq!(record_rows(&db).await, after);
    doctor_clean(&db).await;

    let (db, _, _) = setup().await;
    let (a, b) = (another_store(&db).await, another_store(&db).await);
    let (a, b) = tokio::join!(prune::keep(&a, old), prune::keep(&b, old));
    for ran in [a, b] {
        assert!(
            matches!(ran, Ok(_) | Err(Error::PruneRunning { .. })),
            "{ran:?}"
        );
    }
    assert_eq!(log(&db).await.len(), 1);
    assert_eq!(record_rows(&db).await, after);
}

// Property: `keep` of each of the 3 newest months of the record, of the running month, of a month of the future, and of
// a month inside an overflow partition is refused with exit 2: no `prune_log` row, no job, nothing removed. Source of
// truth: docs/spec/config.md#keep ("the 3 newest months are never removed", "the two overflow partitions … are never
// touched") and the four months of the record.
#[tokio::test]
async fn keep_refuses_new_months() {
    let (db, _, _) = setup().await;
    let before = record_rows(&db).await;
    let today: String = db
        .clickhouse()
        .query("SELECT formatDateTime(now('UTC'), '%Y-%m')")
        .fetch_one()
        .await
        .unwrap();
    for new in [
        "2024-12", "2025-01", "2025-02", &today, "2039-12", "2040-01", "2019-12",
    ] {
        let e = prune::keep(db.store(), month(new)).await.unwrap_err();
        assert!(matches!(e, Error::PruneRefused { .. }), "{new}: {e}");
        assert_eq!(e.exit_code(), 2, "{new}");
        assert!(
            e.to_string()
                .contains(&format!("keep does not remove {new}")),
            "{e}"
        );
    }
    assert_eq!(record_rows(&db).await, before);
    assert!(log(&db).await.is_empty());
    assert!(jobs(&db).await.is_empty());
}

// Property: one action at a time. While another session holds the lock `prune`, `prune` exits 1 and changes nothing,
// and with a `running` row it names that row; two prunes started together give one action: one `prune_log` row and
// the record of one prune. Source of truth: docs/spec/data.md#prune-restart (the advisory lock `prune`; "prune exits
// 1 and names it"), the lock taken here on a session of the test.
#[tokio::test]
async fn second_prune_at_the_same_time() {
    let (db, _, _) = setup().await;
    let all = partitions(&db).await;
    let take = "SELECT pg_advisory_lock(hashtext('prune'))";
    let free = "SELECT pg_advisory_unlock(hashtext('prune'))";
    db.postgres().query_one(take, &[]).await.unwrap();
    let e = prune_m(db.store()).await.unwrap_err();
    assert!(matches!(e, Error::PruneRunning { .. }), "{e}");
    assert_eq!(e.exit_code(), 1);
    assert_eq!(partitions(&db).await, all);
    assert!(log(&db).await.is_empty());
    db.postgres().query_one(free, &[]).await.unwrap();

    prune::before_with(db.store(), month(M), History::LiveOnly, Hooks::killed(2))
        .await
        .unwrap();
    db.postgres().query_one(take, &[]).await.unwrap();
    for e in [
        prune::finish_running(db.store()).await.unwrap_err(),
        prune_m(db.store()).await.unwrap_err(),
    ] {
        assert_eq!(e.exit_code(), 1);
        assert!(
            e.to_string().contains(
                "prune in progress: months 2024-11 → 2024-12, step 2 of 3, in another process"
            ),
            "{e}"
        );
    }
    db.postgres().query_one(free, &[]).await.unwrap();

    let (twin, _, _) = setup().await;
    let (a, b) = (another_store(&twin).await, another_store(&twin).await);
    let (ra, rb) = tokio::join!(prune_m(&a), prune_m(&b));
    let ran: Vec<u64> = [ra, rb]
        .into_iter()
        .filter_map(|r| match r {
            Ok(doc) => doc.id,
            Err(Error::PruneRunning { .. }) => None,
            Err(e) => panic!("{e}"),
        })
        .collect();
    assert_eq!(ran, vec![1]);
    assert_eq!(log(&twin).await.len(), 1);
    assert_eq!(partitions(&twin).await, expect(&["202501", "202502"]));
}

/// The pid of the backend that holds the lock `prune` of the test database, if one does: a key of one `bigint` is in
/// `pg_locks` as `classid`, its high half, and `objid`, its low half, with `objsubid` 1 (PostgreSQL manual, "Advisory
/// Locks"); `hashtext` gives an `int4`, which the lock widens with its sign.
async fn prune_holder(db: &TempDb) -> Option<i32> {
    db.postgres()
        .query_opt(
            "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
             AND classid = ((hashtext('prune')::bigint >> 32) & 4294967295)::oid \
             AND objid = (hashtext('prune')::bigint & 4294967295)::oid",
            &[],
        )
        .await
        .unwrap()
        .map(|r| r.get(0))
}

/// Ends the backend that holds the lock `prune`, as a PostgreSQL restart or an operator would.
async fn end_prune_holder(db: &TempDb) {
    // A session holds the lock while the run waits at its step.
    let pid = prune_holder(db).await.unwrap();
    let ended: bool = db
        .postgres()
        .query_one("SELECT pg_terminate_backend($1)", &[&pid])
        .await
        .unwrap()
        .get(0);
    assert!(ended);
    within("the lock prune is free", async {
        while prune_holder(db).await.is_some() {}
    })
    .await;
}

/// The newest version of the `prune_log` row `id`, before any merge: a merge removes old versions, never the newest.
async fn last_version(db: &TempDb, id: u64) -> i64 {
    db.clickhouse()
        .query("SELECT toUnixTimestamp64Milli(max(updated)) FROM prune_log WHERE id = ?")
        .bind(id)
        .fetch_one()
        .await
        .unwrap()
}

// Property: a prune whose lock session ends while it runs (a PostgreSQL restart, a terminated backend) changes nothing
// more and exits 1, and the row stays as logged. Hostile: the backend of the lock ends after step 2; the run stops
// before step 3: the events of 2024-11 and 2024-12 are still there, the row is `running` at step 2, `doctor` warns, and
// maintain's start finishes it to the record of a prune without the loss. Race: a second action takes the free lock
// and waits for the pause, which the first run still holds; the first run resumes, exits 1 at its next proof and frees
// the pause with its session; the second finishes the run to `done`, and collect then writes a body of 2024-12 again
// with its sighting (a re-added row of a removed month), which stays. Restricted:
// another session of the same PostgreSQL user can neither free the lock (`pg_advisory_unlock` answers false) nor start
// a second prune beside it, and the run ends `done`. Source of truth: docs/spec/data.md#prune-restart (one action at a
// time; "the action proves its lock"), docs/spec/data.md#prune ("Re-added rows of a removed month"), `pg_locks` and
// `pg_terminate_backend` read and called here.
#[tokio::test]
async fn lock_session_lost() {
    let (twin, _, _) = setup().await;
    prune_m(twin.store()).await.unwrap();
    let want = record_rows(&twin).await;

    let (db, _, _) = setup().await;
    let e = prune::before_with(
        db.store(),
        month(M),
        History::LiveOnly,
        Hooks::awaiting(2, async {
            end_prune_holder(&db).await;
        }),
    )
    .await
    .unwrap_err();
    assert_lock_lost(&e);
    let row = &log(&db).await[0];
    assert_eq!((row.3.as_str(), row.4), ("running", 2));
    assert_eq!(before_m(&db).await, (11, 0, 0));
    let (code, doc) = doctor(&db).await;
    assert_eq!(code, 0, "{doc:?}");
    assert_eq!(doc.prune.as_ref().map(|p| p.step), Some(2));
    assert_eq!(prune::finish_running(db.store()).await.unwrap(), vec![1]);
    assert_eq!(record_rows(&db).await, want);

    let (db, _, relays) = setup().await;
    let new = &synthetic_at(1, month("2024-12").start_s() + 50_000)[0];
    let second = another_store(&db).await;
    let mut finish = None;
    let e = prune::before_with(
        db.store(),
        month(M),
        History::LiveOnly,
        Hooks::awaiting(2, async {
            end_prune_holder(&db).await;
            finish = Some(tokio::spawn(
                async move { prune::finish_running(&second).await },
            ));
            within("the second action takes the lock prune", async {
                while prune_holder(&db).await.is_none() {}
            })
            .await;
            assert!(prune::pause_held(db.store()).await.unwrap());
        }),
    )
    .await
    .unwrap_err();
    assert_lock_lost(&e);
    let finished = within("the second action finishes the run", finish.unwrap()).await;
    assert_eq!(finished.unwrap().unwrap(), vec![1]);
    let done_at = last_version(&db, 1).await;
    let mut writer = db.writer().await;
    commit(&mut writer, 2, &[(new, relays[0], Seen::New)]).await;
    assert_eq!(before_m(&db).await, (1, 1, 0));
    assert_eq!(last_version(&db, 1).await, done_at);
    let row = &log(&db).await[0];
    assert_eq!((row.3.as_str(), row.4), ("done", 3));
    let (code, doc) = doctor(&db).await;
    assert_eq!(code, 0, "{doc:?}");
    let inv = doc.invariants.unwrap();
    assert_eq!(
        (inv.sightings_without_event, inv.events_without_sighting),
        (0, 0)
    );

    let (db, _, _) = setup().await;
    let other = another_store(&db).await;
    let doc = prune::before_with(
        db.store(),
        month(M),
        History::LiveOnly,
        Hooks::awaiting(0, async {
            let freed: bool = db
                .postgres()
                .query_one("SELECT pg_advisory_unlock(hashtext('prune'))", &[])
                .await
                .unwrap()
                .get(0);
            assert!(!freed);
            assert!(prune_holder(&db).await.is_some());
            let e = prune_m(&other).await.unwrap_err();
            assert!(matches!(e, Error::PruneRunning { .. }), "{e}");
        }),
    )
    .await
    .unwrap();
    assert_eq!(doc.id, Some(1));
    assert_eq!(record_rows(&db).await, want);
    assert_eq!(log(&db).await[0].3, "done");
}

/// The error of a run that found its lock session ended: exit 1, and it names the proof.
fn assert_lock_lost(e: &Error) {
    assert!(matches!(e, Error::Postgres { .. }), "{e}");
    assert_eq!(e.exit_code(), 1, "{e}");
    assert!(e.to_string().contains("prove the prune lock"), "{e}");
}

// Property: a prune with only `samples` months proves its lock before its one drop. Hostile: the store holds a sample
// of 2024-11 and no event before 2025-01; the backend of the lock ends after the plan and before the drop, and another
// session takes the free lock as a second prune would: the prune exits 1, the `samples` partition is still there and no
// row is written; with the lock free again the next prune drops it. Source of truth:
// docs/spec/data.md#prune-restart ("the action proves its lock": before each statement that changes the record),
// `pg_terminate_backend` called here, the partitions read from `system.parts`.
#[tokio::test]
async fn lock_lost_before_samples_drop() {
    let db = TempDb::with_views().await;
    sample(&db, month("2024-11").start_s() + 3_600).await;
    record(&db, &synthetic_at(1, m_start() + 1_000)).await;
    let all = partitions(&db).await;
    assert!(all.contains(&("samples".to_owned(), "202411".to_owned())));
    let e = prune::before_with(
        db.store(),
        month(M),
        History::LiveOnly,
        Hooks::awaiting(0, async {
            end_prune_holder(&db).await;
            let take = "SELECT pg_advisory_lock(hashtext('prune'))";
            db.postgres().query_one(take, &[]).await.unwrap();
        }),
    )
    .await
    .unwrap_err();
    assert_lock_lost(&e);
    assert_eq!(partitions(&db).await, all);
    assert!(log(&db).await.is_empty());
    let free = "SELECT pg_advisory_unlock(hashtext('prune'))";
    db.postgres().query_one(free, &[]).await.unwrap();

    let doc = prune_m(db.store()).await.unwrap();
    assert_eq!((doc.samples_months, doc.id), (vec![202_411], None));
    assert!(!partitions(&db).await.iter().any(|(t, _)| t == "samples"));
}

/// Returns when a session waits for a lock on the table `job`: read from `pg_locks`, which a transaction does not
/// freeze as it does `pg_stat_activity`.
async fn waits_on_job(db: &TempDb) {
    loop {
        let n: i64 = db
            .postgres()
            .query_one(
                "SELECT count(*) FROM pg_locks WHERE NOT granted AND locktype = 'relation' \
                 AND relation = 'job'::regclass \
                 AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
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

// Property: each statement of the end has its own proof of the lock. The backend of the lock ends once step 3 is
// logged. With a sighting whose body step 3 dropped, the run exits 1 before the delete: the sighting stays. With
// none, it exits 1 before the rebuild jobs: no job. When the backend ends while the statement that queues the jobs
// waits for the table `job`, that statement ends (4 jobs) and the run exits 1 before `done`. In all three the row
// stays `running` at step 3 with no later version, and maintain's start finishes it: `done`, no row before the month,
// 4 jobs. Source of truth: docs/spec/data.md#prune-restart ("the action proves its lock": "with no answer the action
// exits 1 and changes nothing more"), `pg_terminate_backend` and `LOCK TABLE` called here, the rows read with SQL.
#[tokio::test]
async fn lock_lost_at_the_end() {
    for torn in [true, false] {
        let (db, events, relays) = setup().await;
        let mut at_step_3 = 0;
        let e = prune::before_with(
            db.store(),
            month(M),
            History::LiveOnly,
            Hooks::awaiting(3, async {
                if torn {
                    let mut writer = db.writer().await;
                    let known = Seen::Known { sig8: None };
                    commit(&mut writer, 2, &[(&events[0], relays[1], known)]).await;
                }
                at_step_3 = last_version(&db, 1).await;
                end_prune_holder(&db).await;
            }),
        )
        .await
        .unwrap_err();
        assert_lock_lost(&e);
        assert_eq!(before_m(&db).await, (0, u64::from(torn), 0), "torn {torn}");
        assert!(jobs(&db).await.is_empty(), "torn {torn}");
        let row = &log(&db).await[0];
        assert_eq!((row.3.as_str(), row.4), ("running", 3), "torn {torn}");
        assert_eq!(last_version(&db, 1).await, at_step_3, "torn {torn}");

        assert_eq!(prune::finish_running(db.store()).await.unwrap(), vec![1]);
        assert_eq!(before_m(&db).await, (0, 0, 0), "torn {torn}");
        assert_eq!(log(&db).await[0].3, "done", "torn {torn}");
        assert_eq!(jobs(&db).await.len(), 4, "torn {torn}");
    }

    let (db, _, _) = setup().await;
    prune::before_with(db.store(), month(M), History::LiveOnly, Hooks::killed(3))
        .await
        .unwrap();
    let at_step_3 = last_version(&db, 1).await;
    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE job IN SHARE MODE")
        .await
        .unwrap();
    let store = another_store(&db).await;
    let mut run = tokio::spawn(async move { prune::finish_running(&store).await });
    tokio::select! {
        () = within("the run queues its rebuild jobs", waits_on_job(&db)) => {}
        r = &mut run => panic!("the run ended before it queued its jobs: {r:?}"),
    }
    end_prune_holder(&db).await;
    db.postgres().batch_execute("COMMIT").await.unwrap();
    assert_lock_lost(&run.await.unwrap().unwrap_err());
    assert_eq!(jobs(&db).await.len(), 4);
    let row = &log(&db).await[0];
    assert_eq!((row.3.as_str(), row.4), ("running", 3));
    assert_eq!(last_version(&db, 1).await, at_step_3);

    // The jobs are still queued, so the finish queues no second set.
    assert_eq!(prune::finish_running(db.store()).await.unwrap(), vec![1]);
    assert_eq!(log(&db).await[0].3, "done");
    assert_eq!(jobs(&db).await.len(), 4);
}

/// The epoch `number` with the copies `(event, relay, seen)`, sealed after the record.
fn epoch(number: u64, copies: &[(&Event, RelayId, Seen)]) -> Epoch {
    let mut epoch = testkit::epoch(number);
    for (e, relay, seen) in copies {
        epoch.push(copy(e, *relay, W_MS + 2_000), *seen);
    }
    let n = i64::try_from(number).unwrap();
    testkit::seal(&mut epoch, SEAL_MS + 1_000 * n, W_MS + 1_000 * n);
    epoch
}

/// Commits the epoch `number` of `writer` with the copies `(event, relay, seen)`.
async fn commit(writer: &mut Writer, number: u64, copies: &[(&Event, RelayId, Seen)]) {
    writer.commit(&epoch(number, copies)).await.unwrap();
}

/// The rows of `events`, `sightings` and `transitions` with a `created_at` before `M`.
async fn before_m(db: &TempDb) -> (u64, u64, u64) {
    db.clickhouse()
        .query(
            "SELECT assumeNotNull((SELECT count() FROM events WHERE created_at < ?)), \
             assumeNotNull((SELECT count() FROM sightings WHERE created_at < ?)), \
             assumeNotNull((SELECT count() FROM transitions WHERE created_at < ?))",
        )
        .bind(m_start())
        .bind(m_start())
        .bind(m_start())
        .fetch_one()
        .await
        .unwrap()
}

// Property: collect writes into the months being dropped. Between steps 2 and 3 it writes a new body of 2024-12 with
// its sighting, a sighting of a stored body of 2024-11 (a known id), and a transition of each: step 3 drops both
// bodies, and the run ends with no sighting and no transition without its event and both invariants 0. Source of truth:
// "no sighting before its body" of docs/spec/data.md#prune-restart and docs/spec/collect.md#nip77, the epoch committed
// here between the steps.
#[tokio::test]
async fn collect_writes_between_steps() {
    let (db, events, relays) = setup().await;
    prune::before_with(db.store(), month(M), History::LiveOnly, Hooks::killed(2))
        .await
        .unwrap();
    let new = &synthetic_at(1, month("2024-12").start_s() + 50_000)[0];
    let old = &events[0];
    let mut writer = db.writer().await;
    commit(
        &mut writer,
        2,
        &[
            (new, relays[0], Seen::New),
            (old, relays[1], Seen::Known { sig8: None }),
        ],
    )
    .await;
    audited(&db, relays[0], &[(new, 1), (old, 1)]).await;
    // The 11 bodies of 2024-11 and 2024-12 that step 3 has not dropped yet, and the new one.
    assert_eq!(before_m(&db).await, (12, 2, 2));

    assert_eq!(prune::finish_running(db.store()).await.unwrap(), vec![1]);
    assert_eq!(before_m(&db).await, (0, 0, 0));
    // The lightweight delete marks its partitions for maintain's compaction (docs/spec/data.md#prune).
    assert_eq!(
        marked(&db).await,
        marks(&["sightings", "transitions"], &[202_411, 202_412])
    );
    let (code, doc) = doctor(&db).await;
    assert_eq!(code, 0);
    let inv = doc.invariants.unwrap();
    assert_eq!(
        (inv.sightings_without_event, inv.events_without_sighting),
        (0, 0)
    );
    db.known_by_the_rule().await;
}

// Property: a restart drops again only the partitions of a step whose log the kill came before. Killed between the drop
// of the events and the log of step 3, the restart drops them again: the new body of 2024-12 that collect wrote in
// between goes with them. Killed after that log, the restart keeps that body, its sighting and its transition. Either
// way the sighting and the transition of a dropped body go, the row ends `done` and both invariants are 0. Source of
// truth: "each step is idempotent" of docs/spec/data.md#prune-restart, the partitions dropped here by hand as step 3
// drops them, the epoch committed here after the kill.
#[tokio::test]
async fn killed_between_drop_and_log() {
    for (stop, by_hand, left) in [(2u8, true, (0, 0, 0)), (3, false, (1, 1, 1))] {
        let (db, events, relays) = setup().await;
        prune::before_with(db.store(), month(M), History::LiveOnly, Hooks::killed(stop))
            .await
            .unwrap();
        if by_hand {
            db.clickhouse()
                .query("ALTER TABLE events DROP PARTITION ID '202411', DROP PARTITION ID '202412'")
                .execute()
                .await
                .unwrap();
        }
        assert_eq!(before_m(&db).await, (0, 0, 0), "step {stop}");
        let new = &synthetic_at(1, month("2024-12").start_s() + 50_000)[0];
        let mut writer = db.writer().await;
        commit(
            &mut writer,
            2,
            &[
                (new, relays[0], Seen::New),
                (&events[0], relays[1], Seen::Known { sig8: None }),
            ],
        )
        .await;
        audited(&db, relays[0], &[(new, 1), (&events[0], 1)]).await;
        assert_eq!(before_m(&db).await, (1, 2, 2), "step {stop}");

        assert_eq!(prune::finish_running(db.store()).await.unwrap(), vec![1]);
        assert_eq!(before_m(&db).await, left, "step {stop}");
        let row = &log(&db).await[0];
        assert_eq!((row.3.as_str(), row.4), ("done", 3), "step {stop}");
        let (code, doc) = doctor(&db).await;
        assert_eq!(code, 0, "step {stop}: {doc:?}");
        let inv = doc.invariants.unwrap();
        assert_eq!(
            (inv.sightings_without_event, inv.events_without_sighting),
            (0, 0),
            "step {stop}"
        );
        db.known_by_the_rule().await;
    }
}

/// The sightings before `M`: every stored row, and the keys.
async fn sightings_before_m(db: &TempDb) -> (u64, u64) {
    db.clickhouse()
        .query("SELECT count(), uniqExact(created_at, id, relay, method, src) FROM sightings WHERE created_at < ?")
        .bind(m_start())
        .fetch_one()
        .await
        .unwrap()
}

/// One more stored copy of every sighting before `M`, in a part of its own.
async fn copy_sightings_before_m(ch: &clickhouse::Client) -> Result<(), clickhouse::error::Error> {
    ch.query("INSERT INTO sightings SELECT * FROM sightings WHERE created_at < ?")
        .bind(m_start())
        .execute()
        .await
}

// Property: `rows` takes from the delete of the end the sightings it removed, each key once, and the delete removes
// every stored copy. Hostile: the one sighting of a dropped body is stored 3 times in unmerged parts (merges are
// stopped until the count is read back), so a plain count gives 3. Restricted: as `collect` or
// `census` the end is refused (exit 2: the user may not drop), the row stays `running` and every copy stays. Source of
// truth: the exact forms of docs/spec/data.md#exact-counts, the one key written here, the plain and exact counts
// written in the test, the grants of the migrations.
#[tokio::test]
async fn end_counts_each_sighting_once() {
    let (db, events, relays) = setup().await;
    prune::before_with(db.store(), month(M), History::LiveOnly, Hooks::killed(3))
        .await
        .unwrap();
    let dropped = log(&db).await[0].5;
    assert_eq!(
        dropped, 45,
        "the 22 sightings, 8 transitions, 4 samples and 11 events of the two months"
    );
    db.clickhouse()
        .query("SYSTEM STOP MERGES sightings")
        .execute()
        .await
        .unwrap();
    let mut writer = db.writer().await;
    commit(
        &mut writer,
        2,
        &[(&events[0], relays[1], Seen::Known { sig8: None })],
    )
    .await;
    for _ in 0..2 {
        copy_sightings_before_m(db.clickhouse()).await.unwrap();
    }
    assert_eq!(sightings_before_m(&db).await, (3, 1));

    for user in ["collect", "census"] {
        let store = db.store_as(user).await;
        let e = prune::finish_running(&store).await.unwrap_err();
        assert_may_not_drop(&e, &db.user(user));
    }
    assert_eq!(sightings_before_m(&db).await, (3, 1));
    assert_eq!(log(&db).await[0].3, "running");

    // The lightweight delete is a mutation: it needs the merges that the count above did not.
    db.clickhouse()
        .query("SYSTEM START MERGES sightings")
        .execute()
        .await
        .unwrap();
    assert_eq!(prune::finish_running(db.store()).await.unwrap(), vec![1]);
    let row = &log(&db).await[0];
    assert_eq!((row.3.as_str(), row.4, row.5), ("done", 3, dropped + 1));
    assert_eq!(sightings_before_m(&db).await, (0, 0));
}

/// A `samples` row of relay 1 asked at `asked_s`.
async fn sample(db: &TempDb, asked_s: u64) {
    db.clickhouse()
        .query(
            "INSERT INTO samples (relay, session, id, created_at, kind, claim, outcome, asked_at, ins) \
             SELECT 1, 1, unhex(repeat('ab', 32)), ?, 1, 'known', 'served', fromUnixTimestamp64Milli(?), 20797",
        )
        .bind(asked_s)
        .bind(i64::try_from(asked_s * 1_000).unwrap())
        .execute()
        .await
        .unwrap();
}

// Property: the marker starts at the oldest removed partition of `events` or `sightings`, never of `samples`. With a
// sample of 2024-11 and no event before 2025-01 the prune drops the sample and writes no row; with an event of
// 2024-12 beside it the marker is 2024-12 alone and the sample goes too. Source of truth: docs/spec/data.md#prune
// ("a `samples` month ... needs no marker"), the rows planted here.
#[tokio::test]
async fn samples_need_no_marker() {
    let db = TempDb::with_views().await;
    sample(&db, month("2024-11").start_s() + 3_600).await;
    record(&db, &synthetic_at(1, m_start() + 1_000)).await;
    let doc = prune_m(db.store()).await.unwrap();
    assert_eq!(
        (
            doc.months.clone(),
            doc.samples_months.clone(),
            doc.id,
            doc.rows
        ),
        (vec![], vec![202_411], None, 1)
    );
    assert!(log(&db).await.is_empty());
    assert_eq!(
        partitions(&db).await,
        BTreeSet::from([
            ("events".to_owned(), "202501".to_owned()),
            ("sightings".to_owned(), "202501".to_owned()),
        ])
    );

    let db = TempDb::with_views().await;
    sample(&db, month("2024-11").start_s() + 3_600).await;
    record(&db, &synthetic_at(1, month("2024-12").start_s() + 1_000)).await;
    let doc = prune_m(db.store()).await.unwrap();
    assert_eq!(
        (doc.months, doc.samples_months),
        (vec![202_412], vec![202_411])
    );
    assert_eq!(log(&db).await[0].1, "[202412]");
    assert!(partitions(&db).await.is_empty());
}

// Property: the SQL users `collect` and `census` may not drop: the engine refuses their `DROP PARTITION` (code 497,
// ACCESS_DENIED), `prune` as either is exit 2 before it writes a `prune_log` row, and a `running` row that maintain's
// start would finish as either stays `running`; the record is unchanged. Restricted: both exits come before the take
// of `prune_pause`, which the test's session holds meanwhile (a take would wait for it), and before the token of the
// collect fence, which stays. Source of truth: the grants of the
// migrations (`SELECT, INSERT` for collect; `SELECT` and a few `INSERT` for census), docs/spec/code.md#isolation,
// read from the engine's own refusal.
#[tokio::test]
async fn restricted_users_cannot_drop() {
    let (db, _, _) = setup().await;
    let all = partitions(&db).await;
    let token = fence_token(&db).await;
    // A prune that took the pause would wait here for the test's session, which holds it.
    db.postgres().query_one(PAUSE, &[]).await.unwrap();
    for user in ["collect", "census"] {
        let refused = db
            .clickhouse_as(user)
            .query("ALTER TABLE events DROP PARTITION ID '202411'")
            .execute()
            .await
            .unwrap_err()
            .to_string();
        assert!(refused.contains("ACCESS_DENIED"), "{user}: {refused}");
        let store = db.store_as(user).await;
        let e = within("a restricted prune exits", prune_m(&store))
            .await
            .unwrap_err();
        assert_may_not_drop(&e, &db.user(user));
    }
    assert_eq!(partitions(&db).await, all);
    assert!(log(&db).await.is_empty());
    assert_eq!(fence_token(&db).await, token);
    db.postgres().query_one(PAUSE_FREE, &[]).await.unwrap();

    prune::before_with(db.store(), month(M), History::LiveOnly, Hooks::killed(2))
        .await
        .unwrap();
    let token = fence_token(&db).await;
    db.postgres().query_one(PAUSE, &[]).await.unwrap();
    for user in ["collect", "census"] {
        let store = db.store_as(user).await;
        let e = within("a restricted finish exits", prune::finish_running(&store))
            .await
            .unwrap_err();
        assert_may_not_drop(&e, &db.user(user));
    }
    assert_eq!(fence_token(&db).await, token);
    db.postgres().query_one(PAUSE_FREE, &[]).await.unwrap();
    assert_eq!(log(&db).await[0].3, "running");
    assert_eq!(log(&db).await[0].4, 2);
    assert!(
        partitions(&db)
            .await
            .contains(&("events".to_owned(), "202411".to_owned()))
    );
}

// Property: with `max_partition_size_to_drop` and `max_table_size_to_drop` at 1 byte in the profile of the user,
// the engine refuses that user's own `DROP PARTITION` (code 359), and `prune --before` as that user drops the months.
// Source of truth: docs/spec/data.md#drop-limits (the test `prune::drops_pass_engine_limits`, its prune part), the
// engine's refusal read here.
#[tokio::test]
async fn drops_pass_engine_limits() {
    let (db, _, _) = setup().await;
    let name = db.own("limits");
    let ch = db.clickhouse();
    for sql in [
        format!(
            "CREATE SETTINGS PROFILE {name} SETTINGS max_partition_size_to_drop = 1, max_table_size_to_drop = 1"
        ),
        format!(
            "CREATE USER {name} IDENTIFIED WITH sha256_password BY '{}' SETTINGS PROFILE {name}",
            db.clickhouse_password()
        ),
        format!("GRANT ALL ON {}.* TO {name}", db.name()),
        format!("GRANT SELECT ON system.parts TO {name}"),
        format!("GRANT SELECT ON system.disks TO {name}"),
        format!("GRANT SELECT ON system.storage_policies TO {name}"),
        // The wait of step 3 reads whether a chain insert runs, as `doctor` does (docs/spec/data.md#writer-stopped).
        format!("GRANT SELECT(query_id) ON system.processes TO {name}"),
        // Without them the user is one of another build (docs/spec/data.md#access-file).
        format!(
            "GRANT SELECT ON system.macros, SELECT(name, type) ON system.user_directories TO {name}"
        ),
    ] {
        ch.query(&sql).execute().await.unwrap();
    }
    let base = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
    let host = base
        .rsplit_once('@')
        .map_or(base.as_str(), |(_, h)| h)
        .trim_end_matches('/');
    let pg = std::env::var("BB_TEST_POSTGRES")
        .unwrap_or_else(|_| "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres".to_owned());
    let store = Store::connect(
        &format!(
            "http://{name}:{}@{host}/{}",
            db.clickhouse_password(),
            db.name()
        ),
        &format!("{}/{}", pg.rsplit_once('/').unwrap().0, db.name()),
    )
    .await
    .unwrap();
    let own = db
        .clickhouse_as(&name)
        .query("ALTER TABLE events DROP PARTITION ID '202411'")
        .execute()
        .await;
    let result = prune_m(&store).await;
    let parts = partitions(&db).await;
    for sql in [
        format!("DROP USER {name}"),
        format!("DROP SETTINGS PROFILE {name}"),
    ] {
        ch.query(&sql).execute().await.unwrap();
    }
    let own = own.unwrap_err().to_string();
    assert!(
        own.contains("TABLE_SIZE_EXCEEDS_MAX_DROP_SIZE_LIMIT"),
        "{own}"
    );
    assert_eq!(result.unwrap().id, Some(1));
    assert_eq!(parts, expect(&["202501", "202502"]));
}

// Property: the partitions of the overflow: every `created_at` before 2020 is the partition 0, dropped by
// `--before 2025-01` and named 0 in the marker, whose months then run without a hole from 2020-01 to 2024-12; from 2040
// it is the partition 1, never dropped. With nothing before the month a prune writes no row. Source of truth: the
// partition expression of docs/spec/data.md#partitions, the marker of docs/spec/data.md#presence, the events planted
// here.
#[tokio::test]
async fn overflow_partitions() {
    let db = TempDb::with_views().await;
    let empty = prune_m(db.store()).await.unwrap();
    assert_eq!((empty.months.len(), empty.id), (0, None));
    assert!(log(&db).await.is_empty());

    let mut events = synthetic_at(1, 1_500_000_000);
    events.extend(synthetic_at(1, 2_300_000_000));
    events.extend(synthetic_at(1, month("2024-11").start_s()));
    record(&db, &events).await;
    let doc = prune_m(db.store()).await.unwrap();
    let mut want = vec![0];
    want.extend((2020..=2024).flat_map(|y| (1..=12).map(move |m| y * 100 + m)));
    assert_eq!(doc.months, want);
    let kept: Vec<String> = partitions(&db)
        .await
        .into_iter()
        .map(|(t, p)| format!("{t} {p}"))
        .collect();
    assert_eq!(kept, vec!["events 1".to_owned(), "sightings 1".to_owned()]);
    let marker = &log(&db).await[0].1;
    assert!(marker.starts_with("[0,202001,202002,"), "{marker}");
    assert!(marker.ends_with(",202412]"), "{marker}");
}

/// The lock `prune_pause` of docs/spec/collect.md#prune-pause, taken and freed by a session of the test.
const PAUSE: &str = "SELECT pg_advisory_lock(hashtext('prune_pause'))";
const PAUSE_FREE: &str = "SELECT pg_advisory_unlock(hashtext('prune_pause'))";
/// The key of the collect lock, "bbcollec", as docs/spec/collect.md#role writes it.
const COLLECT_KEY: i64 = 0x6262_636f_6c6c_6563;

/// The token of the collect fence now.
async fn fence_token(db: &TempDb) -> String {
    db.postgres()
        .query_one("SELECT token::text FROM collect_fence", &[])
        .await
        .unwrap()
        .get(0)
}

/// The refusal of a user that may not drop: exit 2, and it names the user.
fn assert_may_not_drop(e: &Error, user: &str) {
    assert_eq!(e.exit_code(), 2, "{user}: {e}");
    assert!(
        e.to_string()
            .contains(&format!("the ClickHouse user {user} may not drop")),
        "{e}"
    );
}

/// The give-up after 0 s of the wait for the writers: exit 1, and the text of `e` names `still`, what of collect still
/// ran.
fn assert_collect_not_stopped(e: &Error, still: &str) {
    assert_not_stopped(e, "collect", still);
}

/// `assert_collect_not_stopped` for the writer that the text names `writer`.
fn assert_not_stopped(e: &Error, writer: &str, still: &str) {
    assert!(matches!(e, Error::CollectNotStopped { .. }), "{e}");
    assert_eq!(e.exit_code(), 1);
    assert_eq!(
        e.to_string(),
        format!("{writer} did not stop in 0 s: {still}; the prune removed nothing more")
    );
}

/// What `assert_collect_not_stopped` names beside a session on the collect lock.
const LOCK_HELD: &str = "it still holds its lock";

/// Returns once the prune holds `prune_pause` and has written a new token of the collect fence over `token`: from
/// then on it reads the collect lock.
async fn until_paused(db: &TempDb, token: &str) {
    within("the prune holds prune_pause and wrote a new token", async {
        while !(prune::pause_held(db.store()).await.unwrap() && fence_token(db).await != token) {}
    })
    .await;
}

/// Ends the backend that holds the collect lock, as a PostgreSQL restart or an operator would, and returns once the
/// lock is free: a key of one `bigint` is `classid`, its high half, and `objid`, its low half, with `objsubid` 1.
async fn end_collect_holder(db: &TempDb) {
    let held = "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
                AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
                AND classid = ($1::bigint >> 32)::oid AND objid = ($1::bigint & 4294967295)::oid";
    let pid: i32 = db
        .postgres()
        .query_one(held, &[&COLLECT_KEY])
        .await
        .unwrap()
        .get(0);
    db.postgres()
        .execute("SELECT pg_terminate_backend($1)", &[&pid])
        .await
        .unwrap();
    within("the collect lock is free", async {
        while db
            .postgres()
            .query_opt(held, &[&COLLECT_KEY])
            .await
            .unwrap()
            .is_some()
        {}
    })
    .await;
}

/// The result of `w.commit(epoch)` after the backend of the writer ended: the first try can still go to the ended
/// connection (a PostgreSQL error, as the chain sees it); the second opens a new one.
async fn commit_after_end(w: &mut Writer, epoch: &Epoch) -> Result<(), Error> {
    match w.commit(epoch).await {
        Err(Error::Postgres { .. }) => w.commit(epoch).await.map(drop),
        r => r.map(drop),
    }
}

/// The sightings of `relay`, every month.
async fn sightings_of(db: &TempDb, relay: RelayId) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM sightings WHERE relay = ?")
        .bind(relay.0)
        .fetch_one()
        .await
        .unwrap()
}

/// The `batch` rows of collect.
async fn batches(db: &TempDb) -> i64 {
    db.postgres()
        .query_one("SELECT count(*) FROM batch WHERE writer = 'live'", &[])
        .await
        .unwrap()
        .get(0)
}

// Property: a prune pauses collect before it changes anything. A writer of collect holds its lock and an epoch that it
// has not acknowledged, with a `Known` copy of an id of 2024-11 from a third relay: `prune --before 2025-01` holds
// `prune_pause`, writes a new token of the collect fence, and while the lock is held writes no `prune_log` row and
// drops no partition, also after the writer acknowledged the epoch. Once the writer frees the lock the prune ends
// `done`: the sighting that the epoch wrote went with its month, `doctor` exits 0 with both invariants 0, and
// `prune_pause` is free. Source of truth: docs/spec/collect.md#prune-pause (steps 1 and 3), `system.parts`,
// `prune_log`, `collect_fence` and `pg_locks` read with SQL here.
#[tokio::test]
async fn pauses_collect() {
    let (db, events, _) = setup().await;
    let third = super::relays(&db, 3).await[2];
    let all = partitions(&db).await;
    let token = fence_token(&db).await;
    let collect = another_store(&db).await;
    let lock = collect.collect_lock().await.unwrap();
    let mut writer = collect.collect_writers(lock).await.unwrap().live;
    let token = {
        // The take of the writer wrote a token of its own.
        let taken = fence_token(&db).await;
        assert_ne!(taken, token);
        taken
    };

    let store = another_store(&db).await;
    let mut run = tokio::spawn(async move { prune_m(&store).await });
    tokio::select! {
        () = until_paused(&db, &token) => {}
        r = &mut run => panic!("the prune ended beside a writer that holds its lock: {r:?}"),
    }
    assert!(log(&db).await.is_empty());
    assert_eq!(partitions(&db).await, all);
    let known = Seen::Known { sig8: None };
    commit(&mut writer, 2, &[(&events[0], third, known)]).await;
    assert_eq!(sightings_of(&db, third).await, 1);
    assert!(log(&db).await.is_empty());
    assert_eq!(partitions(&db).await, all);
    assert!(!run.is_finished());

    drop(writer);
    let doc = within("the prune ends once the writer freed its lock", run)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(doc.id, Some(1));
    assert_eq!(partitions(&db).await, expect(&["202501", "202502"]));
    assert_eq!(sightings_of(&db, third).await, 0);
    let row = &log(&db).await[0];
    assert_eq!((row.3.as_str(), row.4), ("done", 3));
    assert!(!prune::pause_held(db.store()).await.unwrap());
    let (code, doc) = doctor(&db).await;
    assert_eq!(code, 0, "{doc:?}");
    let inv = doc.invariants.unwrap();
    assert_eq!(
        (inv.sightings_without_event, inv.events_without_sighting),
        (0, 0)
    );
}

// Property: what a prune waited for before it has collect wait is no silence of the pause: with a day of the statistics that
// held it, `PruneStands` counts from the end of that wait. Source of truth: the clock of PostgreSQL before the day ends here,
// and the time that `role_status` gives of the prune.
#[tokio::test]
async fn a_wait_before_the_pause_is_no_silence() {
    let (db, _, _) = setup().await;
    let pg = db.postgres();
    let collect = another_store(&db).await;
    let writes = collect.collect_lock().await.unwrap();
    let day = "SELECT pg_advisory_lock(hashtext('day_pass'))";
    pg.execute(day, &[]).await.unwrap();
    let token = fence_token(&db).await;
    let store = another_store(&db).await;
    let run = tokio::spawn(async move { prune_m(&store).await });
    let waits = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted AND objsubid = 1 \
                 AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
    within("the prune waits for the day", async {
        while pg.query_one(waits, &[]).await.unwrap().get::<_, i64>(0) == 0 {}
    })
    .await;
    let now: SystemTime = {
        let row = pg.query_one("SELECT clock_timestamp()", &[]).await;
        row.unwrap().get(0)
    };
    let ends = "SELECT pg_advisory_unlock(hashtext('day_pass'))";
    pg.execute(ends, &[]).await.unwrap();
    until_paused(&db, &token).await;
    let (_, sessions) = db.store().roles_alive().await.unwrap();
    let moved = sessions.live["prune_pause"].unwrap();
    assert!(moved > now, "{moved:?} is before {now:?}");
    drop(writes);
    run.await.unwrap().unwrap();
}

// Property (race): with the collect lock free, a `sightings` INSERT of 2024-11 with the chain id that still runs after
// its client died (the last insert of a killed collect) holds the prune before its row. With a bound of 0 s the prune
// exits 1 with an error that names the insert and the free lock. Without that bound the prune reads the processes at
// least twice while the insert runs and writes no row and drops nothing; the engine ends the insert before the prune's
// first drop of `sightings` starts, and the rows that the insert wrote go with their month. Source of truth:
// docs/spec/data.md#writer-stopped, the insert sent here as `collect` with the id built from the token read by SQL,
// and `system.processes` and `system.query_log` (the engine's own times) read as the admin user.
#[tokio::test]
async fn waits_for_a_killed_insert() {
    use super::doctor::{chain_id, insert_of_a_dead_client, kill, processes_reads, running, token};

    let (db, _, _) = setup().await;
    let all = partitions(&db).await;
    let id = chain_id(&db, "sightings", &token(&db).await);
    let nov = month("2024-11").start_s() + 100_000;
    insert_of_a_dead_client(&db, db.clickhouse_as("collect"), &id, nov).await;

    // At its bound the prune gives up and names the insert: no session holds the lock.
    let e = prune::before_with(
        db.store(),
        month(M),
        History::LiveOnly,
        Hooks::bounded(Duration::ZERO),
    )
    .await
    .unwrap_err();
    assert_collect_not_stopped(
        &e,
        "its lock is free and 1 of its inserts still run in ClickHouse",
    );
    assert!(!prune::pause_held(db.store()).await.unwrap());

    let admin = "bigbrotr";
    let before = processes_reads(&db, admin).await;
    let store = another_store(&db).await;
    let mut run = tokio::spawn(async move { prune_m(&store).await });
    tokio::select! {
        () = within("the prune reads the processes twice", async {
            while processes_reads(&db, admin).await < before + 2 {}
        }) => {}
        r = &mut run => panic!("the prune ended while the chain insert ran: {r:?}"),
    }
    assert_eq!(running(&db, &id).await, 1);
    assert!(log(&db).await.is_empty());
    assert_eq!(partitions(&db).await, all);
    kill(&db, &id).await;
    let doc = within("the prune ends after the insert", run)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(doc.id, Some(1));
    assert_eq!(sightings_of(&db, RelayId(99)).await, 0);
    // The end row of the killed insert comes to the log after the engine ended it (#1935): read until it is there.
    // The inserts of the chain have the same id, so the row is that of the statement sent here.
    let ended: Vec<i64> = db
        .query_log(
            &format!(
                "SELECT toUnixTimestamp64Micro(event_time_microseconds) FROM system.query_log \
                 WHERE current_database = ? AND query_id = '{id}' AND type != 'QueryStart' \
                 AND startsWith(query, 'INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                   SELECT ')"
            ),
            1,
        )
        .await;
    let dropped: Vec<i64> = db
        .query_log(
            "SELECT toUnixTimestamp64Micro(query_start_time_microseconds) FROM system.query_log \
             WHERE current_database = ? AND type = 'QueryStart' \
             AND startsWith(query, 'ALTER TABLE `sightings` DROP PARTITION') ORDER BY query_start_time_microseconds",
            1,
        )
        .await;
    assert!(
        ended.len() == 1 && dropped.first() > ended.first(),
        "insert ended {ended:?}, drops started {dropped:?}"
    );
    db.known_by_the_rule().await;
}

// Property (hostile): a writer of collect that lost its lock session while a prune held the pause writes nothing
// more. The test ends the backend of the writer's lock once `pause_held` is true; the prune runs to `done`; the writer,
// which asked nothing meanwhile, then commits a `Known` copy of a removed id of 2024-11: `CollectFenced` (exit 1), no
// sighting and no `batch` row. The same with a prune killed after step 2 (its pause freed with it) before
// `finish_running`: the writer's commit of a `Known` copy of an id of 2024-11, whose body step 3 has not dropped yet,
// is `CollectFenced`; `finish_running` then ends the row `done` and `doctor` exits 0. Source of truth:
// docs/spec/collect.md#collect-fence ("the prune writes the token before it reads the lock"), `pg_terminate_backend`
// called here, and the rows read with SQL.
#[tokio::test]
async fn fences_a_writer_without_its_session() {
    for killed in [false, true] {
        let (db, events, _) = setup().await;
        let third = super::relays(&db, 3).await[2];
        let collect = another_store(&db).await;
        let lock = collect.collect_lock().await.unwrap();
        let mut writer = collect.collect_writers(lock).await.unwrap().live;
        commit(&mut writer, 2, &[]).await;
        let token = fence_token(&db).await;
        let acked = batches(&db).await;

        let store = another_store(&db).await;
        let run = tokio::spawn(async move {
            if killed {
                prune::before_with(&store, month(M), History::LiveOnly, Hooks::killed(2))
                    .await
                    .map(|d| d.id)
            } else {
                prune_m(&store).await.map(|d| d.id)
            }
        });
        until_paused(&db, &token).await;
        end_collect_holder(&db).await;
        let id = within("the prune runs once the lock is free", run)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(id, Some(1), "killed {killed}");
        let step = if killed { ("running", 2) } else { ("done", 3) };
        let row = &log(&db).await[0];
        assert_eq!((row.3.as_str(), row.4), step, "killed {killed}");

        let known = Seen::Known { sig8: None };
        let late = epoch(3, &[(&events[0], third, known)]);
        let e = commit_after_end(&mut writer, &late).await.unwrap_err();
        assert!(matches!(e, Error::CollectFenced), "killed {killed}: {e}");
        assert_eq!(e.exit_code(), 1);
        assert_eq!(sightings_of(&db, third).await, 0, "killed {killed}");
        assert_eq!(batches(&db).await, acked, "killed {killed}");

        if killed {
            assert_eq!(prune::finish_running(db.store()).await.unwrap(), vec![1]);
            assert_eq!(log(&db).await[0].3, "done");
        }
        let (code, doc) = doctor(&db).await;
        assert_eq!(code, 0, "killed {killed}: {doc:?}");
        let inv = doc.invariants.unwrap();
        assert_eq!(
            (inv.sightings_without_event, inv.events_without_sighting),
            (0, 0),
            "killed {killed}"
        );
        assert_eq!(before_m(&db).await, (0, 0, 0), "killed {killed}");
    }
}

// Property (fault injection): a holder of the collect lock that never frees it. With a bound of 0 s the prune exits 1
// and names collect; `prune_pause` is free, no `prune_log` row is written, every partition is kept, and `doctor` exits
// 0 and counts both invariants (no `prune in progress`). A prune killed while it waits frees `prune_pause` with its
// session, long before the bound of 300 s. With a `running` row at step 2 and the same holder, `finish_running` with a
// bound of 0 s returns the same error and leaves the row and the partitions as they were; with the lock free it ends
// the row `done`. The error names the lock, never "another collect". Source of truth: docs/spec/collect.md#prune-pause
// (step 3: "the prune gave up before the row of step 0"; "A `finish_running` that gives up leaves its row as it found
// it"), `system.parts`, `prune_log` and `pg_locks`.
#[tokio::test]
async fn give_up_writes_no_row() {
    let (db, _, _) = setup().await;
    let all = partitions(&db).await;
    let holder = another_store(&db).await;
    let lock = holder.collect_lock().await.unwrap();

    let e = prune::before_with(
        db.store(),
        month(M),
        History::LiveOnly,
        Hooks::bounded(Duration::ZERO),
    )
    .await
    .unwrap_err();
    assert_collect_not_stopped(&e, LOCK_HELD);
    assert!(!prune::pause_held(db.store()).await.unwrap());
    assert!(log(&db).await.is_empty());
    assert_eq!(partitions(&db).await, all);
    let (code, doc) = doctor(&db).await;
    assert_eq!(code, 0, "{doc:?}");
    assert!(doc.prune.is_none());
    assert!(doc.findings.is_empty(), "{:?}", doc.findings);
    let inv = doc.invariants.unwrap();
    assert_eq!(
        (inv.sightings_without_event, inv.events_without_sighting),
        (0, 0)
    );

    let token = fence_token(&db).await;
    let store = another_store(&db).await;
    let mut run = tokio::spawn(async move { prune_m(&store).await });
    tokio::select! {
        () = until_paused(&db, &token) => {}
        r = &mut run => panic!("the prune ended beside a holder of the collect lock: {r:?}"),
    }
    run.abort();
    assert!(run.await.unwrap_err().is_cancelled());
    within("a killed prune frees prune_pause with its session", async {
        while prune::pause_held(db.store()).await.unwrap() {}
    })
    .await;
    assert!(log(&db).await.is_empty());
    assert_eq!(partitions(&db).await, all);
    drop(lock);

    let (db, _, _) = setup().await;
    prune::before_with(db.store(), month(M), History::LiveOnly, Hooks::killed(2))
        .await
        .unwrap();
    let logged = log(&db).await;
    let parts = partitions(&db).await;
    let holder = another_store(&db).await;
    let lock = holder.collect_lock().await.unwrap();
    let e = prune::finish_running_with(db.store(), Hooks::bounded(Duration::ZERO))
        .await
        .unwrap_err();
    assert_collect_not_stopped(&e, LOCK_HELD);
    assert!(!prune::pause_held(db.store()).await.unwrap());
    assert_eq!(log(&db).await, logged);
    assert_eq!(partitions(&db).await, parts);
    drop(lock);
    assert_eq!(prune::finish_running(db.store()).await.unwrap(), vec![1]);
    assert_eq!(log(&db).await[0].3, "done");
}

/// The run of the imports beside a prune.
const RUN: NonZeroU16 = NonZeroU16::new(7).unwrap();

/// The writer of `run` through `store`, as `bigbrotr import` starts it: the id is taken from the sequence `import_id`,
/// and the job row names the source `jsonl:<run>`.
pub(crate) async fn import(db: &TempDb, store: &Store, run: NonZeroU16) -> ImportWriter {
    import_of(db, store, run, "jsonl").await
}

/// `import` of a source `<form>:<run>`.
async fn import_of(db: &TempDb, store: &Store, run: NonZeroU16, form: &str) -> ImportWriter {
    let given = format!("SELECT setval('import_id', greatest(last_value, {run})) FROM import_id");
    db.postgres().batch_execute(&given).await.unwrap();
    let source = serde_json::json!({ "name": format!("{form}:{run}"), "sha256": "ab" });
    let first = Checkpoint::from_iter([("source".to_owned(), source)]);
    store.import(run, &first).await.unwrap()
}

/// A block with the bodies alone, as an export folder writes them before the first sighting.
fn bodies_alone(events: &[Event], relay: RelayId) -> Block {
    let mut block = Block::default();
    for e in events {
        block.push_body(&copy(e, relay, W_MS));
    }
    block
}

/// Ends the process of `writer` before the end of its run, and waits until its job lock is free and no insert of it runs.
async fn stopped(db: &TempDb, run: NonZeroU16, writer: ImportWriter, importing: Store) {
    drop((writer, importing));
    within("the import has stopped", async {
        while !db.store().import_stopped(run).await.unwrap() {}
    })
    .await;
}

/// A block of an import: the full body of each event and its sighting on `relay`.
pub(crate) fn import_block(events: &[Event], relay: RelayId) -> Block {
    let mut block = Block::default();
    for e in events {
        block.push_body(&copy(e, relay, W_MS));
        block.push_sighting(seen(e, relay));
    }
    block
}

/// The sighting of `e` on `relay` as an import states it.
fn seen(e: &Event, relay: RelayId) -> ImportSighting {
    ImportSighting {
        id: e.id,
        created_at: e.created_at,
        kind: e.kind,
        relay,
        method: Method::Req,
        access: Access::Anon,
        first_seen_ms: W_MS,
    }
}

/// The ids of `events`, lower-case hex.
fn ids(events: &[Event]) -> BTreeSet<String> {
    events.iter().map(|e| hex::encode(e.id.0)).collect()
}

/// The ids of the rows of `table` that `cond` keeps, lower-case hex.
async fn ids_in(db: &TempDb, table: &str, cond: &str) -> BTreeSet<String> {
    let sql = format!("SELECT DISTINCT lower(hex(id)) FROM {table} FINAL WHERE {cond}");
    let ids: Vec<String> = db.clickhouse().query(&sql).fetch_all().await.unwrap();
    ids.into_iter().collect()
}

/// The sessions that hold the job lock of the import `run`.
async fn job_locks(db: &TempDb, run: NonZeroU16) -> i64 {
    let held = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND objsubid = 1 \
                AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
                AND ((classid::bigint << 32) | objid::bigint) = hashtext($1)::bigint";
    let name = format!("import:{run}");
    let row = db.postgres().query_one(held, &[&name]).await.unwrap();
    row.get(0)
}

// Property (race): an import that holds its job lock between two blocks holds a prune before its row. The import reads
// `prune_pause` before its next block and frees the lock; the prune then removes the months, with the rows that the
// import wrote there, and the import goes on after `done`: its next block is in the record, `finish` ends its job row,
// and `doctor` finds nothing. Source of truth: docs/spec/collect.md#prune-pause (step 3), the events written here, the
// rows by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waits_for_an_import() {
    let (db, _, relays) = setup().await;
    let all = partitions(&db).await;
    let importing = another_store(&db).await;
    let mut run = import(&db, &importing, RUN).await;
    let old = synthetic_at(3, month("2024-11").start_s() + 200_000);
    let new = synthetic_at(3, month(M).start_s() + 200_000);
    let ack = run.block(import_block(&old, relays[0]), |_| Checkpoint::new());
    assert_eq!(ack.await.unwrap().new, 3);
    assert_eq!(ids_in(&db, "sightings", "src = 7").await, ids(&old));

    let token = fence_token(&db).await;
    let store = another_store(&db).await;
    let mut pruning = tokio::spawn(async move { prune_m(&store).await });
    tokio::select! {
        () = until_paused(&db, &token) => {}
        r = &mut pruning => panic!("the prune ended beside an import that holds its lock: {r:?}"),
    }
    assert!(log(&db).await.is_empty());
    assert_eq!(partitions(&db).await, all);
    let ack = Box::pin(run.block(import_block(&new, relays[0]), |_| Checkpoint::new()));
    let (ack, doc) = within("the prune and the import end", async {
        tokio::join!(ack, pruning)
    })
    .await;
    assert_eq!(doc.unwrap().unwrap().id, Some(1));
    assert_eq!(ack.unwrap().new, 3);
    assert_eq!(before_m(&db).await, (0, 0, 0));
    assert_eq!(ids_in(&db, "sightings", "src = 7").await, ids(&new));
    run.finish().await.unwrap();
    assert_eq!(log(&db).await[0].3, "done");
    let (code, doc) = doctor(&db).await;
    assert_eq!(code, 0, "{doc:?}");
}

// Property (fault injection): an import that does not stop makes the prune give up at its bound, exit 1, with an error
// that names the run and what still runs of it: its job lock, or with that lock free an insert with an id of the run
// that outlived its process. No `prune_log` row is written, no partition goes and `prune_pause` is free. Once the insert
// has ended the prune runs with the same bound, though the job row is still `running`. Source of truth:
// docs/spec/collect.md#prune-pause (step 3), docs/spec/data.md#writer-stopped (the import id, built here from the token
// read by SQL), `prune_log`, `system.parts`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gives_up_on_a_stuck_import() {
    use super::doctor::{import_id, insert_of_a_dead_client, kill, token};

    let (db, _, _) = setup().await;
    let all = partitions(&db).await;
    let gives_up = async |still: &str| {
        let bound = Hooks::bounded(Duration::ZERO);
        let e = prune::before_with(db.store(), month(M), History::LiveOnly, bound)
            .await
            .unwrap_err();
        assert_not_stopped(&e, "import 7", still);
        assert!(!prune::pause_held(db.store()).await.unwrap());
        assert!(log(&db).await.is_empty());
        assert_eq!(partitions(&db).await, all);
    };
    let importing = another_store(&db).await;
    let run = import(&db, &importing, RUN).await;
    gives_up(LOCK_HELD).await;

    let id = import_id(&db, RUN.get(), &token(&db).await);
    let nov = month("2024-11").start_s() + 100_000;
    insert_of_a_dead_client(&db, db.clickhouse().clone(), &id, nov).await;
    drop((run, importing));
    within("the lock of the import is free", async {
        while job_locks(&db, RUN).await > 0 {}
    })
    .await;
    gives_up("its lock is free and 1 of its inserts still run in ClickHouse").await;

    kill(&db, &id).await;
    let bound = Hooks::bounded(Duration::ZERO);
    let doc = prune::before_with(db.store(), month(M), History::LiveOnly, bound).await;
    assert_eq!(doc.unwrap().id, Some(1));
    assert_eq!(before_m(&db).await, (0, 0, 0));
}

/// The import that the tests of `--import` remove, and the one that stays.
const TWO: NonZeroU16 = NonZeroU16::new(2).unwrap();
const ONE: NonZeroU16 = NonZeroU16::MIN;

/// `block` as one block of the import `run`, which ends then, with the `imports` row that `bigbrotr import` writes.
async fn imported(db: &TempDb, run: NonZeroU16, block: Block) {
    let mut writer = import(db, db.store(), run).await;
    let written = Box::pin(writer.block(block, |_| Checkpoint::new()));
    written.await.unwrap();
    imports_row(db, run).await;
    writer.finish().await.unwrap();
}

/// The `imports` row of `run`, of the source `jsonl:<run>`, started on 2026-12-12.
async fn imports_row(db: &TempDb, run: NonZeroU16) {
    let row = format!(
        "INSERT INTO imports SELECT {run}, 1, 'jsonl:{run}', 'jsonl', 0, '', toDateTime64('2026-12-12 10:00:00', 3, 'UTC'), \
         toDateTime64('2026-12-12 11:00:00', 3, 'UTC'), 0, 0, 0, 0, []"
    );
    db.clickhouse().query(&row).execute().await.unwrap();
}

/// A record that collect and two imports wrote: the events of `events()` with their transitions, the four that import 1
/// alone brought and the seven that import 2 alone brought, three of them in a month that nobody else has. Import 1 saw
/// three events of collect too, and import 2 the same three and two of import 1. An audit found one event of each import
/// gone, and a spot check asked for it. Returns the events of import 1 and of import 2.
async fn two_imports() -> (TempDb, Vec<Event>, Vec<Event>) {
    let (db, local, relays) = setup().await;
    let november = month("2024-11").start_s();
    let one = synthetic_at(4, november + 50_000);
    let mut two = synthetic_at(4, november + 70_000);
    two.extend(synthetic_at(3, month("2025-03").start_s() + 1_000));
    let shared = [&local[..2], &local[local.len() - 1..]].concat();
    imported(
        &db,
        ONE,
        import_block(&[&one[..], &shared].concat(), relays[0]),
    )
    .await;
    let of_two = [&two[..], &shared, &one[..2]].concat();
    imported(&db, TWO, import_block(&of_two, relays[1])).await;
    audited(&db, relays[0], &[(&one[0], 1), (&two[0], 1)]).await;
    let [of_one, of_two] = [&one[0], &two[0]].map(|e| hex::encode(e.id.0));
    let both = format!("id IN (unhex('{of_one}'), unhex('{of_two}'))");
    checked(&db, &both, month("2025-04")).await;
    (db, one, two)
}

/// Every row of the record with a checksum of all its columns: `<table> <id> <src> <checksum>`, sorted.
async fn checksums(db: &TempDb) -> Vec<String> {
    let of = |table: &str, src: &str| {
        format!(
            "SELECT concat('{table} ', lower(hex(id)), ' {src} ', toString(cityHash64(toString(tuple(*))))) AS r \
             FROM {table} FINAL"
        )
    };
    let sql = [
        of("events", ""),
        of("sightings", "', toString(src), '"),
        of("transitions", ""),
        of("samples", ""),
    ]
    .join(" UNION ALL ");
    let sql = format!("SELECT r FROM ({sql}) ORDER BY r");
    db.clickhouse().query(&sql).fetch_all().await.unwrap()
}

/// The rows of `checksums` that stay without import 2, which alone brought the events `own`.
fn without_two(rows: &[String], own: &[Event]) -> Vec<String> {
    let own = ids(own);
    let stays = |row: &&String| {
        let [table, id, src, ..] = row.split(' ').collect::<Vec<_>>()[..] else {
            panic!("{row}")
        };
        !own.contains(id) && !(table == "sightings" && src == "2")
    };
    rows.iter().filter(stays).cloned().collect()
}

/// The job rows of the imports: `<name> <state>`.
async fn import_jobs(db: &TempDb) -> Vec<String> {
    let sql = "SELECT name || ' ' || state FROM job WHERE name LIKE 'import:%' ORDER BY name";
    let rows = db.postgres().query(sql, &[]).await.unwrap();
    rows.iter().map(|r| r.get(0)).collect()
}

/// The ids of the `imports` rows, in their order.
async fn imports(db: &TempDb) -> Vec<u16> {
    let sql = "SELECT id FROM imports FINAL ORDER BY id";
    db.clickhouse().query(sql).fetch_all().await.unwrap()
}

// Property: after `prune --import 2` the sightings of import 2 and the events that it alone brought are gone, one with
// a transition and a sample too, and `bb.event_by_id` finds none of them; every row of collect and of import 1 has the
// checksum that it had, also the events that import 2 saw as well. One `prune_log` row is `done` with the rows removed,
// no key is left, the touched partitions are marked for compaction, the four locators are queued, and `doctor` exits 0.
// The `imports` row and the job row of the run are gone, and its number is never given again, also when a restore lost
// the sequence. The same prune again finds nothing. The next import of the same rows is a new run that stores every
// body again. Source of truth: docs/spec/data.md#prune ("One import run"), docs/spec/cli.md#import, the events written
// here and the checksums before the prune.
#[tokio::test]
async fn import_removes_one_run() {
    let (db, one, two) = Box::pin(two_imports()).await;
    let before = checksums(&db).await;
    compact::snapshot(db.store()).await.unwrap();
    let snapped = async || -> i64 {
        let sql = "SELECT count(*) FROM part_snapshot WHERE tbl = 'imports'";
        db.postgres().query_one(sql, &[]).await.unwrap().get(0)
    };
    assert!(snapped().await > 0);
    let doc = confirmed(db.store(), Action::Import(TWO)).await;
    // A merge of the emptied part is no lost part.
    assert_eq!(snapped().await, 0);
    assert_eq!(checksums(&db).await, without_two(&before, &two));
    assert_eq!(ids_in(&db, "sightings", "src = 2").await, BTreeSet::new());
    let by_id = async |e: &Event| -> u64 {
        let view = format!("bb_event_by_id(id = '{}')", hex::encode(e.id.0));
        let sql = format!("SELECT count() FROM {view}");
        db.clickhouse().query(&sql).fetch_one().await.unwrap()
    };
    for (events, found) in [(&two, 0), (&one, 1)] {
        for e in events {
            assert_eq!(by_id(e).await, found);
        }
    }

    // 7 events, their 7 sightings and the 5 of the shared events, one transition and one sample.
    assert_eq!((doc.events, doc.rows, doc.id), (Some(7), 21, Some(1)));
    assert_eq!(doc.months, [202_411, 202_501, 202_503]);
    let run = doc.import.unwrap();
    assert_eq!(
        (run.source.as_deref(), run.day.as_deref()),
        (Some("jsonl:2"), Some("2026-12-12"))
    );
    assert_eq!((run.sightings, run.events_kept), (12, 0));
    let logged = "sightings,transitions,samples,events".to_owned();
    assert_eq!(
        forms_logged(&db).await,
        [(
            "import".into(),
            "{\"import\":2,\"meta\":[]}".into(),
            logged,
            "done".into(),
            3
        )]
    );
    assert_eq!(log(&db).await[0].5, 21);
    assert_eq!(keys_left(&db).await, 0);
    let mut want = marks(&["sightings"], &[202_411, 202_501, 202_503]);
    want.extend(marks(&["events"], &[202_411, 202_503]));
    want.extend(marks(&["transitions"], &[202_411]));
    want.extend(marks(&["samples"], &[202_504]));
    assert_eq!(marked(&db).await, want);
    assert_eq!(doc.rebuilds.len(), 4, "{:?}", doc.rebuilds);
    doctor_clean(&db).await;

    assert_eq!(
        (imports(&db).await, import_jobs(&db).await),
        (vec![1], vec!["import:1 done".to_owned()])
    );
    db.postgres()
        .batch_execute("SELECT setval('import_id', 1, false)")
        .await
        .unwrap();
    let moved = bigbrotr_store::ops::reconcile::sequences(db.store())
        .await
        .unwrap();
    let moved = moved.iter().find(|m| m.name == "import").unwrap();
    assert_eq!(moved.to, 3);
    let again = confirmed(db.store(), Action::Import(TWO)).await;
    assert_eq!((again.id, again.rows), (None, 0));
    let of = again.import.unwrap();
    assert_eq!((of.import_id, of.source), (2, None));

    let mut writer = import(&db, db.store(), NonZeroU16::new(3).unwrap()).await;
    let ack = writer.block(import_block(&two, RelayId(1)), |_| Checkpoint::new());
    assert_eq!(ack.await.unwrap().new, 7);
    writer.finish().await.unwrap();
    assert_eq!(
        ids_in(&db, "events", "1")
            .await
            .intersection(&ids(&two))
            .count(),
        7
    );
    doctor_clean(&db).await;
}

// Property: outside a terminal `prune --import 2` without `--confirm=2`, or with another number, exits 2 and changes
// nothing; `--dry-run` gives the counts of the prune and changes nothing. A number that no import has removes nothing.
// `--import` goes with no other form, and 0, a word and 65536 are no numbers of an import. Source of truth:
// docs/spec/cli.md#prune (`name`: the import number), docs/spec/data.md#import (the numbers are 1 to 65535), the rows
// written by the test, and the prune itself.
#[tokio::test]
async fn import_confirm() {
    let (db, _, _) = Box::pin(two_imports()).await;
    let before = checksums(&db).await;
    for flags in [&["--import", "2"][..], &["--import", "2", "--confirm=1"]] {
        let e = command(db.store(), flags).await.unwrap_err();
        assert_eq!(e.exit_code(), 2, "{e}");
        let Error::PruneRefused { fix, .. } = &e else {
            panic!("{e}")
        };
        assert_eq!(fix, "bigbrotr prune --import 2 --confirm=2");
    }
    let plan = command(db.store(), &["--import", "2", "--dry-run"])
        .await
        .unwrap();
    let unknown = command(db.store(), &["--import", "9", "--confirm=9"])
        .await
        .unwrap();
    assert_eq!((unknown.id, unknown.events), (None, Some(0)));
    assert_eq!(checksums(&db).await, before);
    assert_eq!(imports(&db).await, [1, 2]);
    assert_eq!(import_jobs(&db).await, ["import:1 done", "import:2 done"]);
    assert!(log(&db).await.is_empty());

    let of = plan.import.clone().unwrap();
    assert_eq!((of.sightings, plan.events), (12, Some(7)));
    assert_eq!(
        (of.source.as_deref(), of.day.as_deref()),
        (Some("jsonl:2"), Some("2026-12-12"))
    );
    let done = command(db.store(), &["--import", "2", "--confirm=2"])
        .await
        .unwrap();
    assert_eq!(
        (
            plan.events,
            plan.rows,
            &plan.months,
            plan.bytes,
            &plan.import
        ),
        (
            done.events,
            done.rows,
            &done.months,
            done.bytes,
            &done.import
        )
    );

    #[derive(clap::Parser, Debug)]
    struct Cli {
        #[command(flatten)]
        _args: Args,
    }
    for flags in [
        "--import 0",
        "--import two",
        "--import 65536",
        "--import 2 --before 2025-01",
        "--import 2 --kinds 4",
        "--import 2 --id ab",
        "--import 2 --author ab",
    ] {
        let words = std::iter::once("prune").chain(flags.split(' '));
        <Cli as clap::Parser>::try_parse_from(words).expect_err(flags);
    }
}

// Property: an import that did not end is removed whole, whatever `by_arrival` says of its epochs. While a process writes
// it, the prune and its dry run exit 1, name it and change nothing. Once the process went, after the events of an export
// folder and two of their sightings, and import 3 wrote on the same day, a rebuild gives each row of `by_arrival` the
// last epoch of its day, or stops with an empty table: the events with no sighting go too, and the rows of import 3
// stay. Source of truth: docs/spec/data.md#prune-import, docs/spec/data.md#import (every event of a folder, then every
// sighting), the rows before the import.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_that_did_not_end() {
    for stop in [None, Some(rebuild::Step::Truncated)] {
        let (db, _, relays) = setup().await;
        let own = synthetic_at(6, month("2024-12").start_s() + 70_000);
        let importing = another_store(&db).await;
        let mut writer = import(&db, &importing, TWO).await;
        let mut sightings = Block::default();
        for e in &own[..2] {
            sightings.push_sighting(seen(e, relays[0]));
        }
        for block in [bodies_alone(&own, relays[0]), sightings] {
            writer.block(block, |_| Checkpoint::new()).await.unwrap();
        }
        let stored = checksums(&db).await;
        for dry_run in [true, false] {
            let e = prune::apply(db.store(), Action::Import(TWO), Some("2"), dry_run)
                .await
                .unwrap_err();
            assert_eq!(e.exit_code(), 1, "{e}");
            assert!(e.to_string().contains("import 2 runs now"), "{e}");
        }
        assert_eq!(checksums(&db).await, stored);
        stopped(&db, TWO, writer, importing).await;

        let three = NonZeroU16::new(3).unwrap();
        let other = synthetic_at(2, month("2024-12").start_s() + 90_000);
        imported(&db, three, import_block(&other, relays[0])).await;
        let stored = checksums(&db).await;
        let room = bigbrotr_store::disk::DiskFreeMin::Bytes(1);
        let mut progress = |_: &rebuild::MonthDone| {};
        if let Some(step) = stop {
            let hooks = Hooks::killed(step);
            let by_arrival = Locator::ByArrival;
            Box::pin(rebuild::run_with(
                db.store(),
                by_arrival,
                room,
                &mut progress,
                hooks,
            ))
            .await
            .unwrap();
        }
        let whole = async |progress: &mut (dyn FnMut(&rebuild::MonthDone) + Send)| {
            Box::pin(rebuild::run(db.store(), Locator::ByArrival, room, progress))
                .await
                .unwrap()
        };
        if stop.is_none() {
            whole(&mut progress).await;
        }

        let doc = confirmed(db.store(), Action::Import(TWO)).await;
        assert_eq!((doc.events, doc.rows), (Some(6), 8), "{stop:?}");
        assert_eq!(doc.import.unwrap().source.as_deref(), Some("jsonl:2"));
        assert_eq!(checksums(&db).await, without_two(&stored, &own));
        assert_eq!(import_jobs(&db).await, ["import:3 done"]);
        if stop.is_some() {
            whole(&mut progress).await;
        }
        doctor_clean(&db).await;
    }
}

// Property (fault injection): an import whose block was cut between its bodies and its acknowledgement is removed whole,
// also once maintain has released the number of that block, which no table names then, and
// before it. After the rebuild of each locator, which the prune queues, `doctor` exits 0. Source of truth: docs/spec/data.md#prune-import, docs/spec/flow.md#epoch-number (rule 3),
// the rows before the import.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_cut_in_a_block() {
    let released = async |db: &TempDb| {
        let now = std::time::SystemTime::now();
        let freed = db.store().free_stopped_writers(now).await.unwrap();
        assert!(matches!(freed[..], [(_, Ok(1))]), "{freed:?}");
    };
    for first in [true, false] {
        let (db, _, relays) = setup().await;
        let before = checksums(&db).await;
        let own = synthetic_at(6, month("2024-12").start_s() + 70_000);
        let importing = another_store(&db).await;
        let mut writer = import(&db, &importing, TWO).await;
        // The acknowledgement of the block waits on a lock of this test. The cut comes then: each insert of the block has
        // ended, so none is on its way to the server once the writer has stopped.
        let holder = super::doctor::pg_session(&db).await;
        let hold = "BEGIN; LOCK TABLE batch IN SHARE MODE";
        holder.batch_execute(hold).await.unwrap();
        let cut = Box::pin(writer.block(bodies_alone(&own, relays[0]), |_| Checkpoint::new()));
        let written = within("the block is written", super::doctor::waiting(&db));
        tokio::select! {
            r = cut => panic!("the block ended: {r:?}"),
            () = written => {}
        }
        assert_eq!(checksums(&db).await.len(), before.len() + 6);
        holder.batch_execute("ROLLBACK").await.unwrap();
        stopped(&db, TWO, writer, importing).await;

        if first {
            released(&db).await;
        }
        let doc = confirmed(db.store(), Action::Import(TWO)).await;
        assert_eq!((doc.events, doc.rows), (Some(6), 6));
        assert_eq!(checksums(&db).await, before);
        if !first {
            released(&db).await;
        }
        for locator in LOCATORS {
            let room = bigbrotr_store::disk::DiskFreeMin::Bytes(1);
            let mut progress = |_: &rebuild::MonthDone| {};
            Box::pin(rebuild::run(db.store(), locator, room, &mut progress))
                .await
                .unwrap();
        }
        doctor_clean(&db).await;
    }
}

// Property (race): `prune --import 1` beside import 2, an export folder that brought the same four events and two of its
// own and has no sighting yet. While a process writes import 2 the prune is refused. Once it is stopped, the plan says
// that import 2 reads its source again, and the four events go. Import 2 starts at its first checkpoint, also when the
// prune stopped after step 1 and import 2 went on before the next start finished it: that process ends at its next turn,
// and the next one stores the four events again. A file of events that did not end keeps its checkpoint. Source of truth:
// docs/spec/data.md#prune-import, the rows of the same record by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_sets_a_stopped_folder_back() {
    let (db, _, relays) = setup().await;
    let all = synthetic_at(6, month("2024-12").start_s() + 70_000);
    imported(&db, ONE, import_block(&all[..4], relays[0])).await;
    let file = another_store(&db).await;
    let mut writer = import(&db, &file, RUN).await;
    let seen = import_block(&all[..1], relays[0]);
    let ack = writer.block(seen, |_| Checkpoint::new()).await.unwrap();
    assert_eq!((ack.new, ack.known), (0, 1));
    stopped(&db, RUN, writer, file).await;
    let folder = async || {
        let importing = another_store(&db).await;
        let writer = import_of(&db, &importing, TWO, "export").await;
        (writer, importing)
    };
    let done = |_: &BlockAck| Checkpoint::from_iter([("done".to_owned(), 1.into())]);

    let (mut writer, importing) = folder().await;
    let ack = writer
        .block(bodies_alone(&all, relays[1]), done)
        .await
        .unwrap();
    assert_eq!((ack.new, ack.known), (2, 4));
    let stored = checksums(&db).await;
    for dry_run in [true, false] {
        let e = prune::apply(db.store(), Action::Import(ONE), Some("1"), dry_run)
            .await
            .unwrap_err();
        assert_eq!(e.exit_code(), 1, "{e}");
        assert!(e.to_string().contains("import 2 runs now"), "{e}");
    }
    assert_eq!(checksums(&db).await, stored);
    assert!(log(&db).await.is_empty());
    stopped(&db, TWO, writer, importing).await;

    let plan = prune::apply(db.store(), Action::Import(ONE), None, true)
        .await
        .unwrap();
    assert_eq!(
        (plan.events, plan.import.unwrap().start_over),
        (Some(3), vec![2])
    );
    let running = ["import:1 done", "import:2 running", "import:7 running"];
    assert_eq!(import_jobs(&db).await, running);

    prune::apply_with(db.store(), Action::Import(ONE), Hooks::killed(1))
        .await
        .unwrap();
    assert_eq!(
        import_jobs(&db).await,
        ["import:2 failed", "import:7 running"]
    );
    let (mut writer, importing) = folder().await;
    assert!(!writer.checkpoint().contains_key("done"));
    let ack = writer
        .block(bodies_alone(&all, relays[1]), done)
        .await
        .unwrap();
    assert_eq!((ack.new, ack.known), (0, 6));
    let paused = async {
        within("the prune holds prune_pause", async {
            while !prune::pause_held(db.store()).await.unwrap() {}
        })
        .await;
        writer.turn().await.map(drop)
    };
    let (finished, turn) = tokio::join!(prune::finish_running(db.store()), paused);
    assert_eq!(finished.unwrap(), [1]);
    let e = turn.unwrap_err().to_string();
    assert!(e.contains("reads its source again from the start"), "{e}");
    assert_eq!(
        ids_in(&db, "events", "1")
            .await
            .intersection(&ids(&all))
            .count(),
        3
    );
    stopped(&db, TWO, writer, importing).await;

    let (mut writer, _importing) = folder().await;
    assert!(!writer.checkpoint().contains_key("done"));
    let block = import_block(&all, relays[1]);
    let ack = writer.block(block, done).await.unwrap();
    assert_eq!((ack.new, ack.known), (3, 3));
    writer.finish().await.unwrap();
    assert_eq!(
        import_jobs(&db).await,
        ["import:2 done", "import:7 running"]
    );
    doctor_clean(&db).await;
}

// Property (restricted): the plan counts the events with no sighting that stay: on an insert day with provenance `off`
// no row says whether import 2, which stopped before its first sighting, or collect brought them. Source of truth:
// docs/spec/cli.md#prune (`<n> events stay`), the rows before the prune.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_counts_the_events_that_stay() {
    let (db, _, relays) = setup().await;
    super::doctor::config_start(&db, SEAL_MS, "off").await;
    let own = synthetic_at(6, month("2024-12").start_s() + 70_000);
    let importing = another_store(&db).await;
    let mut writer = import(&db, &importing, TWO).await;
    writer
        .block(bodies_alone(&own, relays[0]), |_| Checkpoint::new())
        .await
        .unwrap();
    stopped(&db, TWO, writer, importing).await;
    let stored = checksums(&db).await;
    let doc = confirmed(db.store(), Action::Import(TWO)).await;
    assert_eq!(checksums(&db).await, stored);
    assert_eq!((doc.events, doc.import.unwrap().events_kept), (Some(0), 6));
    db.known_by_the_rule().await;
}

// Property (restricted): an event of collect that has no sighting of its own stays when import 2 is the only one that
// saw it: one of an insert day with provenance `off`, and one of a month whose sightings `prune --provenance` removed.
// An event that import 2 brought into that month after the prune goes. Source of truth: docs/spec/data.md#prune ("One
// import run"), docs/spec/config.md#prune (`--provenance`: the events stay), the bodies before the import.
#[tokio::test]
async fn import_keeps_local_bodies() {
    let db = TempDb::with_views().await;
    let [november, december] = ["2024-11", "2024-12"].map(|m| month(m).start_s() + 1_000);
    let local = [synthetic_at(3, november), synthetic_at(3, december)].concat();
    let (relays, _) = record(&db, &local).await;
    let provenance = Action::Provenance {
        month: month("2024-12"),
        since: History::LiveOnly,
        sightings: Some(false),
    };
    confirmed(db.store(), provenance).await;
    // Provenance was off on the insert day of the record, and collect wrote no sighting of December.
    let day = SEAL_MS / 86_400_000 * 86_400_000;
    for (at, provenance) in [(day, "off"), (day + 86_400_000, "all")] {
        super::doctor::config_start(&db, at, provenance).await;
    }
    let december = "DELETE FROM sightings WHERE created_at >= 1733011200";
    db.clickhouse().query(december).execute().await.unwrap();
    let before = checksums(&db).await;
    assert_eq!(before.len(), 6);

    let own = synthetic_at(2, november + 70_000);
    let later = std::sync::Arc::new(testkit::Manual::new(1_900_000_000_000));
    let mut writer = import(&db, db.store(), TWO).await.with_clock(later);
    let block = import_block(&[&own[..], &local].concat(), relays[0]);
    let ack = writer.block(block, |_| Checkpoint::new()).await.unwrap();
    assert_eq!((ack.new, ack.known), (2, 6));
    writer.finish().await.unwrap();
    let doc = confirmed(db.store(), Action::Import(TWO)).await;
    assert_eq!(checksums(&db).await, before);
    assert_eq!((doc.events, doc.rows), (Some(2), 10));
    assert_eq!(doc.import.unwrap().events_kept, 6);
    db.known_by_the_rule().await;
}

// Property (restricted): provenance goes `off` the day after import 2 brought three events, and collect then receives a
// copy of each from another relay, of which it writes nothing. They stay when import 2 goes, the plan counts them and says
// why, and `doctor` exits 0, though provenance was `all` on their insert day. Those that import 3 brings on the first day
// with provenance `all` again go with it. Source of truth: the table of docs/spec/data.md#prune-import-events, the events
// written here.
#[tokio::test]
async fn import_keeps_what_collect_can_have_seen() {
    let (db, _, relays) = setup().await;
    let [before, day] = [0, SEAL_MS / DAY_MS].map(|day| day * DAY_MS);
    for (at, provenance) in [
        (before, "all"),
        (day + DAY_MS, "off"),
        (day + 2 * DAY_MS, "all"),
    ] {
        super::doctor::config_start(&db, at, provenance).await;
    }
    let december = month("2024-12").start_s();
    let [two, three] = [70_000, 80_000].map(|at| synthetic_at(3, december + at));
    const THREE: NonZeroU16 = NonZeroU16::new(3).unwrap();
    for (run, own, at) in [(TWO, &two, day), (THREE, &three, day + 2 * DAY_MS)] {
        let clock = std::sync::Arc::new(testkit::Manual::new(at + DAY_MS / 2));
        let mut writer = import(&db, db.store(), run).await.with_clock(clock);
        let block = import_block(own, relays[0]);
        writer.block(block, |_| Checkpoint::new()).await.unwrap();
        imports_row(&db, run).await;
        writer.finish().await.unwrap();
    }

    let mut writer = db.writer().await.with_provenance(Provenance::Off);
    let mut epoch = testkit::epoch(3);
    testkit::provenance_off(&mut epoch);
    let mut map = Recent::default();
    for e in &two {
        let (copy, seen) = judge(db.store(), &mut map, e, relays[1]).await;
        assert!(matches!(seen, Seen::Known { .. }), "{seen:?}");
        epoch.push(copy, seen);
    }
    testkit::seal(&mut epoch, day + DAY_MS + 5_000, W_MS + DAY_MS);
    writer.commit(&epoch).await.unwrap();
    drop(writer);
    let collected = ids_in(&db, "sightings", "src = 0").await;
    assert!(collected.is_disjoint(&ids(&two)));

    let doc = confirmed(db.store(), Action::Import(TWO)).await;
    let left = ids_in(&db, "events", "1").await;
    assert!(left.is_superset(&ids(&two)), "events of collect went");
    assert_eq!((doc.events, doc.import.unwrap().events_kept), (Some(0), 3));
    assert_eq!(ids_in(&db, "sightings", "src = 2").await, BTreeSet::new());
    doctor_clean(&db).await;
    assert_eq!(kept_by_prune(&db).await, Some(3));

    let doc = confirmed(db.store(), Action::Import(THREE)).await;
    assert_eq!((doc.events, doc.import.unwrap().events_kept), (Some(3), 0));
    let left = &left - &ids(&three);
    assert_eq!(ids_in(&db, "events", "1").await, left);
    doctor_clean(&db).await;
    assert_eq!(kept_by_prune(&db).await, Some(3));
}

/// `events_kept_by_prune` of `doctor`.
async fn kept_by_prune(db: &TempDb) -> Option<u64> {
    doctor(db).await.1.events_kept_by_prune
}

// Property (restricted): `doctor` finds a lost sighting of collect after a `prune --import` as before it. Provenance was
// `off` on the day after D alone. Import 2 brought three events on D, which stay with no sighting, or on the third day
// after D, and then none stays. `doctor` gives the number that stayed and exits 0. Then an event of collect of D loses its
// sightings: `doctor` counts 1 and exits 3, on the open days, with `--full` and from the stored check of D. An event which
// stayed is not in the number while it has a sighting of import 3, and is in it again when import 3 goes. A later prune
// that takes such an event takes it from the number too. Source of truth: docs/spec/data.md#prune-kept, the sightings
// deleted and imported here.
#[tokio::test]
async fn a_lost_sighting_after_an_import_went() {
    use super::doctor::{check_closed, doctor_on};
    for (came, kept) in [(0, Some(3)), (3, None)] {
        let (db, events, relays) = setup().await;
        let day = SEAL_MS / DAY_MS;
        for (at, provenance) in [(0, "all"), (day + 1, "off"), (day + 2, "all")] {
            super::doctor::config_start(&db, at * DAY_MS, provenance).await;
        }
        let own = synthetic_at(3, month("2024-12").start_s() + 70_000);
        let clock = testkit::Manual::new((day + came) * DAY_MS + 1_000);
        let writer = import(&db, db.store(), TWO).await;
        let mut writer = writer.with_clock(std::sync::Arc::new(clock));
        let block = import_block(&own, relays[0]);
        writer.block(block, |_| Checkpoint::new()).await.unwrap();
        writer.finish().await.unwrap();
        let doc = confirmed(db.store(), Action::Import(TWO)).await;
        assert_eq!(doc.import.unwrap().events_kept, kept.unwrap_or(0));
        doctor_clean(&db).await;
        assert_eq!(kept_by_prune(&db).await, kept);

        let lost = format!(
            "DELETE FROM sightings WHERE id = unhex('{}')",
            hex::encode(events[0].id.0)
        );
        db.clickhouse().query(&lost).execute().await.unwrap();
        let day = i32::try_from(day).unwrap();
        for stored in [false, true] {
            if stored {
                assert!(check_closed(&db, day + 1).await.contains(&day));
            }
            for full in [false, true] {
                // Until its check is stored a plain run counts the day only while it is open.
                let today = if stored { day + 1 } else { day };
                let (code, doc) = doctor_on(&db, today, full).await;
                let faults = doc.invariants.unwrap().events_without_sighting;
                let found = (code, faults, doc.events_kept_by_prune);
                assert_eq!(found, (3, 1, kept), "stored {stored}, --full {full}");
            }
        }
        if kept.is_some() {
            let three = NonZeroU16::new(3).unwrap();
            imported(&db, three, import_block(&own[2..], relays[1])).await;
            assert_eq!(kept_by_prune(&db).await, Some(2));
            confirmed(db.store(), Action::Import(three)).await;
            assert_eq!(kept_by_prune(&db).await, kept);
            confirmed(db.store(), Action::Id(own[0].id)).await;
            assert_eq!(kept_by_prune(&db).await, Some(2));
            prune_m(db.store()).await.unwrap();
            assert_eq!(kept_by_prune(&db).await, None);
        }
    }
}

// Property (restricted): the events of a month whose sightings `prune --provenance` removed stay when import 2, which
// brought each of them again, goes, though provenance was `all` all the time: the plan counts them, and `doctor` exits 0
// and names none, as no event of such a month needs a sighting. Source of truth: the row of `prune --provenance` in the
// table of docs/spec/data.md#prune-import-events, the events before the import.
#[tokio::test]
async fn import_keeps_the_events_of_a_month_with_no_provenance() {
    let db = TempDb::with_views().await;
    let own = synthetic_at(3, month("2024-11").start_s() + 1_000);
    let (relays, _) = record(&db, &own).await;
    super::doctor::config_start(&db, 0, "all").await;
    let provenance = Action::Provenance {
        month: month("2024-12"),
        since: History::LiveOnly,
        sightings: Some(false),
    };
    confirmed(db.store(), provenance).await;
    assert_eq!(ids_in(&db, "sightings", "1").await, BTreeSet::new());
    imported(&db, TWO, import_block(&own, relays[0])).await;
    assert_eq!(ids_in(&db, "sightings", "src = 2").await, ids(&own));

    let doc = confirmed(db.store(), Action::Import(TWO)).await;
    assert_eq!(ids_in(&db, "events", "1").await, ids(&own));
    assert_eq!(ids_in(&db, "sightings", "1").await, BTreeSet::new());
    assert_eq!((doc.events, doc.import.unwrap().events_kept), (Some(0), 3));
    doctor_clean(&db).await;
    assert_eq!(kept_by_prune(&db).await, None);
}

// Property (an empty input): an import with no event goes with its `imports` row and its job row, and nothing else of the
// record changes. Source of truth: docs/spec/data.md#prune-import ("What else goes"), the rows before the import.
#[tokio::test]
async fn import_with_no_event() {
    let (db, _, _) = setup().await;
    let before = checksums(&db).await;
    imported(&db, TWO, Block::default()).await;
    assert_eq!(imports(&db).await, [2]);
    let doc = confirmed(db.store(), Action::Import(TWO)).await;
    assert_eq!((doc.events, doc.rows), (Some(0), 0));
    assert_eq!(checksums(&db).await, before);
    assert_eq!(imports(&db).await, Vec::<u16>::new());
    assert_eq!(import_jobs(&db).await, Vec::<String>::new());
    doctor_clean(&db).await;
}

// Property: a prune that removes events removes nothing while the journal holds an epoch of a killed collect, which its
// next start would write again with the removed events; after that start it runs. Source of truth: the ids of `events` by
// SQL, and docs/spec/collect.md#prune-pause.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prune_waits_for_the_epochs_that_come_again() {
    let (mut db, events, relays) = setup().await;
    db.sync_with(|| Ok(()));
    let mut writer = db.writer().await;
    let mut epoch = testkit::epoch(0);
    epoch.push(copy(&events[0], relays[0], W_MS), Seen::New);
    testkit::seal(&mut epoch, SEAL_MS, W_MS);
    testkit::commit(&mut writer, &mut epoch).await.unwrap();
    drop(writer);
    let before = ids_in(&db, "events", "1").await;
    let action = || Action::Id(events[0].id);
    let refused = prune::apply(db.store(), action(), Some(&action().name()), false).await;
    let e = refused.unwrap_err();
    assert!(matches!(e, Error::CollectNotStopped { .. }), "{e}");
    assert!(
        e.to_string().contains("writes its last 1 epochs again"),
        "{e}"
    );
    assert_eq!(ids_in(&db, "events", "1").await, before);

    db.writer().await.complete_journal().await.unwrap();
    confirmed(db.store(), action()).await;
    assert_eq!(ids_in(&db, "events", "1").await.len(), before.len() - 1);
}

// Property: a `prune --to` lowers nothing while the journal holds an epoch of a killed collect, which its next start would
// write again at the level of before; after that start it runs, and the next start brings no richer row. Source of truth:
// the levels of `events` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prune_to_a_level_waits_for_the_epochs_that_come_again() {
    let (mut db, events, relays) = setup().await;
    db.sync_with(|| Ok(()));
    let mut writer = db.writer().await;
    let mut epoch = testkit::epoch(0);
    epoch.push(copy(&events[0], relays[0], W_MS), Seen::New);
    testkit::seal(&mut epoch, SEAL_MS, W_MS);
    testkit::commit(&mut writer, &mut epoch).await.unwrap();
    drop(writer);
    let kind = events[0].kind.0;
    let action = || Action::Kinds {
        list: KindList::parse(&kind.to_string()).unwrap(),
        stores: vec![Level::Lean],
        to: Some(Poorer::Lean),
        before: None,
    };
    let richer = format!("kind = {kind} AND level = 'full'");
    let before = ids_in(&db, "events", &richer).await;
    assert!(before.contains(&hex::encode(events[0].id.0)));
    let refused = prune::apply(db.store(), action(), Some(&action().name()), false).await;
    let e = refused.unwrap_err();
    assert!(matches!(e, Error::CollectNotStopped { .. }), "{e}");
    assert_eq!(ids_in(&db, "events", &richer).await, before);

    db.writer().await.complete_journal().await.unwrap();
    confirmed(db.store(), action()).await;
    db.writer().await.complete_journal().await.unwrap();
    assert_eq!(ids_in(&db, "events", &richer).await, BTreeSet::new());
}

// Property (race): a `prune --to` ends well beside a collect that stores the events richer again the whole time, also
// between a delete and what follows it: such a row is no sign that ClickHouse did not delete. With the writer still, the
// next one leaves no richer row and loses no event. Source of truth: the levels of `events` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prune_to_a_level_beside_a_writer() {
    let (db, events, _) = setup().await;
    let kind = events[0].kind.0;
    let action = move || Action::Kinds {
        list: KindList::parse(&kind.to_string()).unwrap(),
        stores: vec![Level::Lean],
        to: Some(Poorer::Lean),
        before: None,
    };
    let of_kind = format!("kind = {kind}");
    let richer = format!("{of_kind} AND level = 'full'");
    let all = ids_in(&db, "events", &of_kind).await;
    let ch = db.clickhouse();
    for sql in [
        "CREATE TABLE again AS events".to_owned(),
        format!("INSERT INTO again SELECT * FROM events WHERE {richer}"),
    ] {
        ch.query(&sql).execute().await.unwrap();
    }
    let store = another_store(&db).await;
    let run =
        tokio::spawn(
            async move { prune::apply(&store, action(), Some(&action().name()), false).await },
        );
    within("the prune ends beside a writer", async {
        while !run.is_finished() {
            let write = ch.query("INSERT INTO events SELECT * FROM again");
            write.execute().await.unwrap();
        }
    })
    .await;
    run.await.unwrap().unwrap();
    assert_eq!(ids_in(&db, "events", &of_kind).await, all);

    confirmed(db.store(), action()).await;
    assert_eq!(ids_in(&db, "events", &richer).await, BTreeSet::new());
    assert_eq!(ids_in(&db, "events", &of_kind).await, all);
}

// Property: a prune says that a step is done, in `prune_log`, only after a good call of the disk: with the disk refusing
// one call of the action, first, second and so on, the action ends there and the newest row is that of the step before.
// The next tick of `maintain` ends it. Source of truth: docs/spec/flow.md#one-sync ("Every other writer"), `prune_log` by
// SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prune_says_no_step_before_its_call() {
    let (mut db, events, _) = setup().await;
    let good = Arc::new(AtomicU32::new(u32::MAX));
    let left = Arc::clone(&good);
    db.sync_with(move || match left.fetch_sub(1, Ordering::SeqCst) {
        0 => Err("a test disk that fails".to_owned()),
        _ => Ok(()),
    });
    let said = async |id| {
        let mut rows = log(&db).await.into_iter().filter(|r| r.0 == id);
        rows.next().map(|(_, _, _, state, step, _)| (state, step))
    };
    let running = |step| Some(("running".to_owned(), step));
    let befores = [None, running(0), running(1), running(2), running(3)];
    let mut id = 0;
    for ((calls, before), event) in (0..).zip(befores).zip(&events) {
        good.store(calls, Ordering::SeqCst);
        let action = Action::Id(event.id);
        let name = action.name();
        let failed = prune::apply(db.store(), action, Some(&name), false).await;
        assert!(matches!(failed, Err(Error::DiskSync { .. })), "{failed:?}");
        good.store(u32::MAX, Ordering::SeqCst);
        id += u64::from(before.is_some());
        assert_eq!(said(id.max(1)).await, before, "after {calls} good calls");
        let ended: &[u64] = if before.is_some() { &[id] } else { &[] };
        assert_eq!(prune::finish_running(db.store()).await.unwrap(), ended);
        if id > 0 {
            assert_eq!(said(id).await, Some(("done".to_owned(), 3)));
        }
    }
    let left = ids_in(&db, "events", "1").await;
    assert_eq!(left.len(), events.len() - 4);
}

// Property (race): the events that collect wrote in an epoch that was cut before its sightings go with import 2, which
// did not end and has such events too. The next start of collect writes no sighting of them, its `epoch_journal` row is
// gone, and `doctor` exits 0. The epoch has no `batch` row, so collect asks for its range again. Source of truth: the
// table of docs/spec/data.md#prune-import-events, `epoch_journal` and `batch` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_takes_what_a_cut_epoch_left() {
    let (db, _, relays) = setup().await;
    let count =
        async |sql: &str| -> i64 { db.postgres().query_one(sql, &[]).await.unwrap().get(0) };
    let before = ids_in(&db, "events", "1").await;
    let december = month("2024-12").start_s();
    let [two, cut] = [70_000, 80_000].map(|at| synthetic_at(3, december + at));
    let importing = another_store(&db).await;
    let mut import = import(&db, &importing, TWO).await;
    let block = bodies_alone(&two, relays[0]);
    import.block(block, |_| Checkpoint::new()).await.unwrap();
    stopped(&db, TWO, import, importing).await;

    let batches = "SELECT count(*) FROM batch";
    let acknowledged = count(batches).await;
    let mut writer = db.writer().await;
    let mut epoch = testkit::epoch(3);
    for e in &cut {
        epoch.push(copy(e, relays[1], W_MS + 500), Seen::New);
    }
    testkit::seal(&mut epoch, now_ms(), W_MS + 2_000);
    let hold = "ALTER TABLE sightings ADD CONSTRAINT held CHECK relay = 0";
    db.clickhouse().query(hold).execute().await.unwrap();
    writer.commit(&epoch).await.unwrap_err();
    drop(writer);
    let release = "ALTER TABLE sightings DROP CONSTRAINT held";
    db.clickhouse().query(release).execute().await.unwrap();
    let journal = "SELECT count(*) FROM epoch_journal";
    assert_eq!(count(journal).await, 1);

    let doc = confirmed(db.store(), Action::Import(TWO)).await;
    assert_eq!((doc.events, doc.import.unwrap().events_kept), (Some(6), 0));
    assert_eq!(ids_in(&db, "events", "1").await, before);
    let done = db.writer().await.complete_journal().await.unwrap();
    let done: Vec<_> = done.iter().map(|c| (c.sightings, c.not_found)).collect();
    assert_eq!((done, count(journal).await), (vec![(0, 3)], 0));
    assert_eq!(count(batches).await, acknowledged);
    doctor_clean(&db).await;
}

/// The time of the clock, Unix milliseconds.
fn now_ms() -> i64 {
    i64::try_from(std::time::UNIX_EPOCH.elapsed().unwrap().as_millis()).unwrap()
}

// Property (race): provenance goes `off` between the stop of a `prune --import 2` after step 0, 1 or 2 and the next
// start, which finishes it, on the day after the insert day of the import. Collect can have received a copy of each
// event of import 2 in between and written nothing, so each one stays, also one whose key step 1 wrote; the sightings
// of import 2 go. Its transitions and its sample stay but where step 2 had taken them. `prune_kept` names each one, so
// `doctor` exits 0. Source of truth: docs/spec/data.md#prune-import-events ("asks again"), the rows before.
#[tokio::test]
async fn import_goes_on_after_provenance_went_off() {
    for stop in [0u8, 1, 2] {
        let (db, _, two) = Box::pin(two_imports()).await;
        let before = checksums(&db).await;
        prune::apply_with(db.store(), Action::Import(TWO), Hooks::killed(stop))
            .await
            .unwrap();
        super::doctor::config_start(&db, now_ms() + DAY_MS, "off").await;
        assert_eq!(prune::finish_running(db.store()).await.unwrap(), [1]);
        let mut want = without_two(&before, &[]);
        if stop == 2 {
            let taken = ids(&two);
            want.retain(|r| {
                let mut words = r.split(' ');
                let points = ["transitions", "samples"].contains(&words.next().unwrap());
                !points || !taken.contains(words.next().unwrap())
            });
        }
        assert_eq!(checksums(&db).await, want, "step {stop}");
        assert_eq!((imports(&db).await, keys_left(&db).await), (vec![1], 0));
        doctor_clean(&db).await;
        let kept = ids_in(&db, "prune_kept", "1").await;
        assert_eq!(kept, ids(&two), "step {stop}");
    }
}

// Property (race): a `prune --import 2` that stopped after step 0, 1 or 2 is finished by the next start, and an event of
// import 2 that collect saw in between stays, with that sighting alone. A stop before step 1 can come before the job row
// goes, and the same import can start again: the start then leaves the row, and finishes it once the import has gone. From
// step 1 on no job row names the source. Source of truth: docs/spec/data.md#prune-restart ("collect writes into every
// month until the next run pauses it again"), the checksums of the same prune with no stop.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_goes_on_after_a_stop() {
    for stop in [0u8, 1, 2] {
        let (db, _, two) = Box::pin(two_imports()).await;
        let hooks = Hooks::killed(stop);
        prune::apply_with(db.store(), Action::Import(TWO), hooks)
            .await
            .unwrap();
        let jobs = ["import:1 done", "import:2 done"];
        assert_eq!(
            import_jobs(&db).await,
            jobs[..if stop == 0 { 2 } else { 1 }]
        );
        let (code, doc) = doctor(&db).await;
        assert_eq!(code, 0, "{doc:?}");
        let warning = format!("prune in progress: import 2, step {stop} of 3");
        assert_eq!(doc.findings[0].detail, warning);

        let e = &two[0];
        let sighting = format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT {}, unhex('{}'), 1, 'live', 0, now64(3), 20799, {}",
            e.created_at,
            hex::encode(e.id.0),
            e.kind.0
        );
        db.clickhouse().query(&sighting).execute().await.unwrap();
        let mut want = without_two(&checksums(&db).await, &two[1..]);
        if stop == 0 {
            let importing = another_store(&db).await;
            let writer = importing.import(TWO, &Checkpoint::new()).await.unwrap();
            assert!(prune::finish_running(db.store()).await.unwrap().is_empty());
            stopped(&db, TWO, writer, importing).await;
        }
        assert_eq!(prune::finish_running(db.store()).await.unwrap(), [1]);
        want.sort();
        assert_eq!(checksums(&db).await, want, "step {stop}");
        assert_eq!((imports(&db).await, keys_left(&db).await), (vec![1], 0));
        assert_eq!(import_jobs(&db).await, jobs[..1]);
        doctor_clean(&db).await;
    }
}

// Property (restricted): `pause_held` reads only the key of `prune_pause`. A session of the test that holds the lock
// `prune`, the key of another name, and the two-key form with the hash of `prune_pause` reads as not held; the same
// session with `prune_pause` reads as held, and as not held again once it frees it. Source of truth: the locks taken
// here with SQL, and the PostgreSQL manual ("Advisory locks": a one-key lock has `objsubid` 1, a two-key lock 2).
#[tokio::test]
async fn pause_held_reads_its_key_only() {
    let db = TempDb::with_views().await;
    let pg = db.postgres();
    for (take, free) in [
        (
            "SELECT pg_advisory_lock(hashtext('prune'))",
            "SELECT pg_advisory_unlock(hashtext('prune'))",
        ),
        (
            "SELECT pg_advisory_lock(hashtext('prune_pause2'))",
            "SELECT pg_advisory_unlock(hashtext('prune_pause2'))",
        ),
        (
            "SELECT pg_advisory_lock(0, hashtext('prune_pause'))",
            "SELECT pg_advisory_unlock(0, hashtext('prune_pause'))",
        ),
    ] {
        pg.query_one(take, &[]).await.unwrap();
        assert!(!prune::pause_held(db.store()).await.unwrap(), "{take}");
        pg.query_one(free, &[]).await.unwrap();
    }
    pg.query_one(PAUSE, &[]).await.unwrap();
    assert!(prune::pause_held(db.store()).await.unwrap());
    pg.query_one(PAUSE_FREE, &[]).await.unwrap();
    assert!(!prune::pause_held(db.store()).await.unwrap());
}

/// Ends the backend that holds `prune_pause`, as a PostgreSQL restart or an operator would, and returns once no
/// session holds it.
async fn end_pause_holder(db: &TempDb) {
    let pid: i32 = db
        .postgres()
        .query_one(
            "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
             AND ((classid::bigint << 32) | objid::bigint) = hashtext('prune_pause')::bigint",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    db.postgres()
        .execute("SELECT pg_terminate_backend($1)", &[&pid])
        .await
        .unwrap();
    within("prune_pause is free", async {
        while prune::pause_held(db.store()).await.unwrap() {}
    })
    .await;
}

/// A copy of `e` from `relay` as collect judges it with `map`: an id that the map knows is `Known`; else the fallback
/// read on the `events` key decides: a stored body makes the copy a stray, `Known`, and no body lets it enter, `New`
/// (docs/spec/collect.md#dedupe).
async fn judge(store: &Store, map: &mut Recent, e: &Event, relay: RelayId) -> (Admitted, Seen) {
    let a = copy(e, relay, W_MS + 3_000);
    let seen = match map.lookup(&e.id) {
        Seen::Unsure if resolve(store, &[Key::of(e)]).await.unwrap().is_empty() => map.enter(&a, 1),
        Seen::Unsure => map.stored(&a),
        known => known,
    };
    (a, seen)
}

/// Commits the epoch `number` of `writer` with the one copy `a`, as judged `seen`.
async fn commit_judged(writer: &mut Writer, number: u64, a: Admitted, seen: Seen) {
    let mut epoch = testkit::epoch(number);
    epoch.push(a, seen);
    let n = i64::try_from(number).unwrap();
    testkit::seal(&mut epoch, SEAL_MS + 1_000 * n, W_MS + 1_000 * n);
    writer.commit(&epoch).await.unwrap();
}

/// The rows of `events` and of `sightings` of the id of `e`.
async fn rows_of(db: &TempDb, e: &Event) -> (u64, u64) {
    db.clickhouse()
        .query(
            "SELECT assumeNotNull((SELECT count() FROM events WHERE id = unhex(?))), \
             assumeNotNull((SELECT count() FROM sightings WHERE id = unhex(?)))",
        )
        .bind(hex::encode(e.id.0))
        .bind(hex::encode(e.id.0))
        .fetch_one()
        .await
        .unwrap()
}

/// The error of a prune that could not prove its pause: exit 1, and it names the pause.
fn assert_pause_lost(e: &Error) {
    assert!(matches!(e, Error::Postgres { .. }), "{e}");
    assert_eq!(e.exit_code(), 1);
    assert!(e.to_string().contains("prove the pause of collect"), "{e}");
}

// Property (hostile): a prune whose pause session ended never writes `done`. The test ends the backend of
// `prune_pause` once step 2 is logged; a writer of collect then takes its lock, and a new real map with the fallback
// read judges a copy of E (2024-11, its body not dropped yet) `Known`: it commits a sighting only. The prune runs step
// 3 and the end, exits 1, and its row stays `running` at step 3. The same map judges a second copy of E `Known`: a
// sighting with no body, which `doctor` does not count while the row is `running` (exit 0, with the warning). Once the
// writer frees its lock, `finish_running` ends the row `done` and removes that sighting; a map loaded afterwards judges
// a copy of E `New`, so its body is stored, and `doctor` exits 0 with both invariants 0. Source of truth:
// docs/spec/collect.md#prune-pause (step 4: "Only the answer true lets it write `done`"), `pg_terminate_backend` called
// here, and the rows read with SQL.
#[tokio::test]
async fn pause_session_lost() {
    let (db, events, _) = setup().await;
    let e = &events[0];
    let [_, second, third] = super::relays(&db, 3).await[..] else {
        unreachable!()
    };
    let collect = another_store(&db).await;
    let mut map = Recent::default();
    let mut writer = None;
    let err = prune::before_with(
        db.store(),
        month(M),
        History::LiveOnly,
        Hooks::awaiting(2, async {
            end_pause_holder(&db).await;
            let mut w = collect
                .collect_writers(collect.collect_lock().await.unwrap())
                .await
                .unwrap()
                .live;
            let (a, seen) = judge(&collect, &mut map, e, third).await;
            assert!(matches!(seen, Seen::Known { .. }), "{seen:?}");
            commit_judged(&mut w, 2, a, seen).await;
            assert_eq!(rows_of(&db, e).await, (1, 1));
            writer = Some(w);
        }),
    )
    .await
    .unwrap_err();
    assert_pause_lost(&err);
    let row = &log(&db).await[0];
    assert_eq!((row.3.as_str(), row.4), ("running", 3));
    assert_eq!(rows_of(&db, e).await, (0, 0));

    let mut writer = writer.unwrap();
    let (a, seen) = judge(&collect, &mut map, e, second).await;
    assert!(matches!(seen, Seen::Known { .. }), "{seen:?}");
    commit_judged(&mut writer, 3, a, seen).await;
    assert_eq!(rows_of(&db, e).await, (0, 1));
    let (code, doc) = doctor(&db).await;
    assert_eq!(code, 0, "{doc:?}");
    assert_eq!(doc.prune.unwrap().step, 3);
    assert_eq!(doc.invariants.unwrap().sightings_without_event, 1);

    drop(writer);
    assert_eq!(prune::finish_running(db.store()).await.unwrap(), vec![1]);
    assert_eq!(log(&db).await[0].3, "done");
    assert_eq!(rows_of(&db, e).await, (0, 0));
    let mut writer = collect
        .collect_writers(collect.collect_lock().await.unwrap())
        .await
        .unwrap()
        .live;
    let (a, seen) = judge(&collect, &mut Recent::default(), e, second).await;
    assert_eq!(seen, Seen::New);
    commit_judged(&mut writer, 4, a, seen).await;
    assert_eq!(rows_of(&db, e).await, (1, 1));
    drop(writer);
    let (code, doc) = doctor(&db).await;
    assert_eq!(code, 0, "{doc:?}");
    assert!(doc.prune.is_none());
    let inv = doc.invariants.unwrap();
    assert_eq!(
        (inv.sightings_without_event, inv.events_without_sighting),
        (0, 0)
    );
}

// Property (race): the pause session ends while the prune waits for the writer of collect. A holder keeps the collect
// lock; the backend of `prune_pause` ends during the wait, and collect could resume from then on; the holder frees the
// lock: the steps run (the months before M are gone), the prune exits 1, and the row stays `running` at step 3. Source
// of truth: docs/spec/collect.md#prune-pause ("one that lost it during its wait has run its steps too, because only the
// unlock reads the session"), the rows read with SQL.
#[tokio::test]
async fn pause_lost_in_the_wait() {
    let (db, _, _) = setup().await;
    let holder = another_store(&db).await;
    let lock = holder.collect_lock().await.unwrap();
    let token = fence_token(&db).await;
    let store = another_store(&db).await;
    let mut run = tokio::spawn(async move { prune_m(&store).await });
    tokio::select! {
        () = until_paused(&db, &token) => {}
        r = &mut run => panic!("the prune ended beside a holder of the collect lock: {r:?}"),
    }
    end_pause_holder(&db).await;
    assert!(log(&db).await.is_empty());
    assert!(!run.is_finished());
    drop(lock);
    let e = within("the prune ends once the lock is free", run)
        .await
        .unwrap()
        .unwrap_err();
    assert_pause_lost(&e);
    assert_eq!(before_m(&db).await, (0, 0, 0));
    let row = &log(&db).await[0];
    assert_eq!((row.3.as_str(), row.4), ("running", 3));
    assert!(!prune::pause_held(db.store()).await.unwrap());
}

// Property (fault injection): `finish_running` proves its own pause. With a `running` row at step 2, the backend of
// the pause of `finish_running` ends once step 3 is logged: it returns the error and the row stays `running` at step
// 3; the next `finish_running` takes a new pause and ends the row `done`. Source of truth:
// docs/spec/collect.md#prune-pause ("`finish_running` takes and proves the pause the same way"), `prune_log` read with
// SQL.
#[tokio::test]
async fn finish_loses_its_pause() {
    let (db, _, _) = setup().await;
    prune::before_with(db.store(), month(M), History::LiveOnly, Hooks::killed(2))
        .await
        .unwrap();
    let e = prune::finish_running_with(db.store(), Hooks::awaiting(3, end_pause_holder(&db)))
        .await
        .unwrap_err();
    assert_pause_lost(&e);
    let row = &log(&db).await[0];
    assert_eq!((row.3.as_str(), row.4), ("running", 3));
    assert_eq!(prune::finish_running(db.store()).await.unwrap(), vec![1]);
    let row = &log(&db).await[0];
    assert_eq!((row.3.as_str(), row.4), ("done", 3));
    assert_eq!(before_m(&db).await, (0, 0, 0));
}

// Property (restricted): only the session of the pause frees it. Once step 2 is logged, a session of the test calls
// `pg_advisory_unlock` on the key of `prune_pause`: the answer is false, `pause_held` stays true, and the prune ends
// `done` with no grant of its own beyond those of the admin user. Source of truth: the PostgreSQL manual ("Advisory
// locks": a session can free only a lock it holds) and `prune_log` read with SQL.
#[tokio::test]
async fn pause_freed_only_by_its_session() {
    let (db, _, _) = setup().await;
    let doc = prune::before_with(
        db.store(),
        month(M),
        History::LiveOnly,
        Hooks::awaiting(2, async {
            let freed: bool = db
                .postgres()
                .query_one(PAUSE_FREE, &[])
                .await
                .unwrap()
                .get(0);
            assert!(!freed);
            assert!(prune::pause_held(db.store()).await.unwrap());
        }),
    )
    .await
    .unwrap();
    assert_eq!(doc.id, Some(1));
    let row = &log(&db).await[0];
    assert_eq!((row.3.as_str(), row.4), ("done", 3));
    assert!(!prune::pause_held(db.store()).await.unwrap());
}

// The forms of v0.5: `--provenance --before`, `--kinds [--to] [--before]`, `--author`, `--id`.

/// Per month of `MONTHS`, per author of the first three test keys and per kind of `kinds`, one event with content
/// and two tags, at distinct seconds: 12 events of each kind.
fn form_events(kinds: &[u16]) -> Vec<Event> {
    let keys = bigbrotr_replay::fixtures::keys();
    let mut out = Vec::new();
    for m in MONTHS {
        for (k, key) in (0u64..).zip(keys.iter().take(3)) {
            for &kind in kinds {
                out.push(bigbrotr_replay::fixtures::signed(
                    key,
                    month(m).start_s() + 1_000 + 10 * k + u64::from(kind),
                    bigbrotr_core::Kind(kind),
                    vec![
                        vec!["t".to_owned(), "prune".to_owned()],
                        vec!["e".to_owned(), "aa".repeat(32)],
                    ],
                    format!("event {m} of author {k}, kind {kind}"),
                ));
            }
        }
    }
    out
}

/// The record of the kinds 1 and 4 of `form_events` as collect writes it: two relays serve every event, at level full,
/// and `audit_months` gives the transitions: in each month one of author 0 and kind 1, three of author 2 and kind 4.
pub(crate) async fn form_setup() -> (TempDb, Vec<Event>) {
    form_setup_of(&[1, 4]).await
}

/// `form_setup` with `kinds`.
async fn form_setup_of(kinds: &[u16]) -> (TempDb, Vec<Event>) {
    let db = TempDb::with_views().await;
    let events = form_events(kinds);
    let (relays, _) = record(&db, &events).await;
    audit_months(&db, &events, &relays).await;
    (db, events)
}

/// The events of `events` that `keep` holds, by reference.
fn of(events: &[Event], keep: impl Fn(&Event) -> bool) -> Vec<&Event> {
    events.iter().filter(|e| keep(e)).collect()
}

/// The rows of `rows` (`record_rows`) that name none of the events `gone`: each row names its id in upper-case hex.
fn without(rows: &[String], gone: &[&Event]) -> Vec<String> {
    let ids: Vec<String> = gone.iter().map(|e| hex::encode_upper(e.id.0)).collect();
    rows.iter()
        .filter(|r| !ids.iter().any(|id| r.contains(id.as_str())))
        .cloned()
        .collect()
}

/// `prune_log` after the merge: what, arg, tables joined by a comma, state, step.
async fn forms_logged(db: &TempDb) -> Vec<(String, String, String, String, u8)> {
    db.clickhouse()
        .query(
            "SELECT toString(what), arg, arrayStringConcat(tables, ','), toString(state), step FROM prune_log FINAL \
             ORDER BY id",
        )
        .fetch_all()
        .await
        .unwrap()
}

/// The partitions with a prune since their last compaction: `repeats` rows with `pruned_at`, as `(tbl, part)`.
async fn marked(db: &TempDb) -> BTreeSet<(String, i32)> {
    db.postgres()
        .query(
            "SELECT tbl, part FROM repeats WHERE pruned_at IS NOT NULL",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

/// `(tbl, part)` for each table of `tables` and each partition of `parts`.
fn marks(tables: &[&str], parts: &[i32]) -> BTreeSet<(String, i32)> {
    tables
        .iter()
        .flat_map(|t| parts.iter().map(|p| ((*t).to_owned(), *p)))
        .collect()
}

/// `--kinds <typed> [--to <to>] [--before <before>]`, with every kind at `stores` in the file.
pub(super) fn kinds(
    typed: &str,
    to: Option<Poorer>,
    before: Option<Month>,
    stores: Level,
) -> Action {
    let list = KindList::parse(typed).unwrap();
    Action::Kinds {
        stores: vec![stores; list.kinds().len()],
        list,
        to,
        before,
    }
}

/// The prune of `action`, confirmed with its name.
pub(crate) async fn confirmed(store: &Store, action: Action) -> PruneDoc {
    let name = action.name();
    prune::apply(store, action, Some(&name), false)
        .await
        .unwrap()
}

/// `prune` from the command tree with `flags`, as the binary passes them with the facts of the file but the levels of
/// the kinds.
async fn command(store: &Store, flags: &[&str]) -> Result<PruneDoc, Error> {
    command_at(store, flags, None).await
}

/// `command` with a file that stores every kind at `stores`.
async fn command_at(
    store: &Store,
    flags: &[&str],
    stores: Option<Level>,
) -> Result<PruneDoc, Error> {
    #[derive(clap::Parser)]
    struct Cli {
        #[command(flatten)]
        args: Args,
    }
    let mut args = <Cli as clap::Parser>::try_parse_from(
        std::iter::once("prune").chain(flags.iter().copied()),
    )
    .unwrap()
    .args;
    args.since = Some(History::LiveOnly);
    if let (Some(list), Some(level)) = (&args.kinds, stores) {
        args.stores = Some(vec![level; list.kinds().len()]);
    }
    match OpsCmd::Prune(args).run(store).await? {
        OpsReport::Prune(doc) => Ok(*doc),
        other => panic!("not a prune document: {}", super::json(&other)),
    }
}

/// The count of `prune_keys` rows of every run.
async fn keys_left(db: &TempDb) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM prune_keys")
        .fetch_one()
        .await
        .unwrap()
}

/// `doctor` exits 0 with no finding, and both invariants of the write chain are 0.
async fn doctor_clean(db: &TempDb) {
    let (code, doc) = doctor(db).await;
    assert_eq!(code, 0, "{doc:?}");
    assert!(doc.findings.is_empty(), "{:?}", doc.findings);
    let inv = doc.invariants.unwrap();
    assert_eq!(
        (inv.sightings_without_event, inv.events_without_sighting),
        (0, 0)
    );
    db.known_by_the_rule().await;
}

// Property: `--author` (hex, then npub) and `--id` (hex, then nevent with a relay hint and the author) remove exactly
// their events with their sightings and their transitions (author 0 has one event with a transition in each month,
// author 1 none, the event of the hex none, the event of the nevent three): the record is the record before without the
// rows of those ids, and nothing else; a dry run gives the counts and changes nothing; each action is one `prune_log`
// row `done` at step 3 with the rows it removed, no `prune_keys` row is left, every locator is queued for rebuild, the
// touched partitions of `events`, `sightings` and `transitions` are marked for compaction, and `doctor` exits 0. An id
// removed already, or never stored, removes nothing and writes no row; an author never stored has a row with no
// table and no rows, and one removed already no second row and the time of the first. Source of truth: docs/spec/config.md#prune (what
// each form deletes), docs/spec/data.md#prune (the steps, the marks, the rebuild of the locators), the fixture's events
// and `record_rows` before the prunes, and the NIP-19 encodings of the `nostr` crate.
#[tokio::test]
async fn author_and_id_exact() {
    use nostr::nips::nip19::{Nip19Event, ToBech32};
    use nostr::prelude::{EventId, PublicKey, RelayUrl};

    let (db, events) = form_setup().await;
    let before = record_rows(&db).await;
    let author = |e: &Event| e.pubkey;
    let (a0, a1) = (author(&events[0]), author(&events[2]));
    assert_ne!(a0, a1);
    let hex0 = hex::encode(a0.0);

    let plan = command(db.store(), &["--author", &hex0, "--dry-run"])
        .await
        .unwrap();
    assert_eq!(
        (plan.what.as_str(), plan.events, plan.rows),
        ("author", Some(8), 28)
    );
    assert_eq!(plan.months, vec![202_411, 202_412, 202_501, 202_502]);
    assert_eq!((plan.id, plan.dry_run), (None, true));
    assert!(plan.bytes > 0);
    assert_eq!(record_rows(&db).await, before);
    assert!(log(&db).await.is_empty());

    let npub0 = PublicKey::from_slice(&a0.0).unwrap().to_bech32().unwrap();
    let npub1 = PublicKey::from_slice(&a1.0).unwrap().to_bech32().unwrap();
    // The confirmation of --author is the npub, also for a hex reference.
    assert!(
        command(
            db.store(),
            &["--author", &hex0, &format!("--confirm={hex0}")]
        )
        .await
        .is_err()
    );
    let doc = command(
        db.store(),
        &["--author", &hex0, &format!("--confirm={npub0}")],
    )
    .await
    .unwrap();
    assert_eq!(
        (doc.id, doc.rows, doc.author.as_deref()),
        (Some(1), 28, Some(npub0.as_str()))
    );
    let gone0 = of(&events, |e| e.pubkey == a0);
    assert_eq!(record_rows(&db).await, without(&before, &gone0));
    command(
        db.store(),
        &["--author", &npub1, &format!("--confirm={npub1}")],
    )
    .await
    .unwrap();
    let mut gone = gone0;
    gone.extend(of(&events, |e| e.pubkey == a1));
    assert_eq!(record_rows(&db).await, without(&before, &gone));

    // Author 2: kind 1 of 2024-12 by hex, kind 4 of 2025-02 by nevent.
    let by_hex = of(&events, |e| {
        e.pubkey != a0 && e.pubkey != a1 && e.kind.0 == 1
    })[1];
    let by_nevent = of(&events, |e| {
        e.pubkey != a0 && e.pubkey != a1 && e.kind.0 == 4
    })[3];
    let hex_id = hex::encode(by_hex.id.0);
    command(
        db.store(),
        &["--id", &hex_id, &format!("--confirm={hex_id}")],
    )
    .await
    .unwrap();
    let mut nevent = Nip19Event::new(EventId::from_slice(&by_nevent.id.0).unwrap());
    nevent.author = Some(PublicKey::from_slice(&by_nevent.pubkey.0).unwrap());
    nevent.relays = vec![RelayUrl::parse("wss://relay0.example.com").unwrap()];
    let nevent = nevent.to_bech32().unwrap();
    let nevent_hex = hex::encode(by_nevent.id.0);
    let doc = command(
        db.store(),
        &["--id", &nevent, &format!("--confirm={nevent_hex}")],
    )
    .await
    .unwrap();
    assert_eq!(
        (doc.events, doc.rows, doc.months.clone()),
        (Some(1), 6, vec![202_502])
    );
    gone.extend([by_hex, by_nevent]);
    assert_eq!(record_rows(&db).await, without(&before, &gone));
    assert_eq!(gone.len(), 18);

    // Removed already, and never stored: nothing to remove, no row.
    let again = command(
        db.store(),
        &["--id", &hex_id, &format!("--confirm={hex_id}")],
    )
    .await
    .unwrap();
    assert_eq!((again.id, again.events), (None, Some(0)));
    assert!(again.months.is_empty());
    let unknown = hex::encode([0xab; 32]);
    let none = command(
        db.store(),
        &["--id", &unknown, &format!("--confirm={unknown}")],
    )
    .await
    .unwrap();
    assert_eq!(none.id, None);
    let stranger = Action::Author(bigbrotr_core::PubKey([0xab; 32]));
    let dry = prune::apply(db.store(), stranger.clone(), None, true).await;
    let dry = dry.unwrap();
    assert_eq!(
        (dry.id, dry.events, dry.removed_at_ms),
        (None, Some(0), None)
    );
    let kept_out = confirmed(db.store(), stranger.clone()).await;
    assert_eq!(
        (kept_out.id, kept_out.events, kept_out.removed_at_ms),
        (Some(5), Some(0), None)
    );
    assert!(kept_out.rebuilds.is_empty(), "{kept_out:?}");
    let started = "SELECT toUnixTimestamp64Milli(at) FROM prune_log FINAL WHERE id = ?";
    let at = async |id: u64| -> i64 {
        let row = db.clickhouse().query(started).bind(id).fetch_one();
        row.await.unwrap()
    };
    for (author, id, again) in [
        (stranger.clone(), 5, 6),
        (Action::Author(a0), 1, 7),
        (stranger, 6, 8),
    ] {
        let dry = prune::apply(db.store(), author.clone(), None, true).await;
        let dry = dry.unwrap();
        assert_eq!((dry.id, dry.removed_at_ms), (None, Some(at(id).await)));
        let doc = confirmed(db.store(), author).await;
        assert_eq!(
            (doc.id, doc.events, doc.removed_at_ms),
            (Some(again), Some(0), dry.removed_at_ms)
        );
        assert!(at(again).await > at(id).await);
    }

    let author0 = format!("\"{hex0}\"");
    let rows = |w: &str, arg: &str| {
        (
            w.to_owned(),
            arg.to_owned(),
            "sightings,transitions,samples,events".to_owned(),
            "done".to_owned(),
            3u8,
        )
    };
    let of_no_event = |hex: &str| {
        let arg = format!("\"{hex}\"");
        (
            "author".to_owned(),
            arg,
            String::new(),
            "done".to_owned(),
            3,
        )
    };
    assert_eq!(
        forms_logged(&db).await,
        vec![
            rows("author", &author0),
            rows("author", &format!("\"{}\"", hex::encode(a1.0))),
            rows("id", &format!("[\"{hex_id}\"]")),
            rows("id", &format!("[\"{nevent_hex}\"]")),
            of_no_event(&unknown),
            of_no_event(&unknown),
            of_no_event(&hex0),
            of_no_event(&unknown),
        ]
    );
    assert_eq!(
        log(&db).await.iter().map(|r| r.5).collect::<Vec<_>>(),
        vec![28, 24, 3, 6, 0, 0, 0, 0]
    );
    assert_eq!(keys_left(&db).await, 0);
    assert_eq!(
        jobs(&db)
            .await
            .iter()
            .map(|j| j.0.clone())
            .collect::<Vec<_>>(),
        [
            "rebuild:by_author",
            "rebuild:by_time",
            "rebuild:id_index",
            "rebuild:tags"
        ]
    );
    assert_eq!(
        marked(&db).await,
        marks(
            &["events", "sightings", "transitions"],
            &[202_411, 202_412, 202_501, 202_502]
        )
    );
    doctor_clean(&db).await;
}

/// A spot check of each stored event that `of` finds, on relay 1 in `at`, as collect writes it.
async fn checked(db: &TempDb, of: &str, at: Month) {
    let sql = format!(
        "INSERT INTO samples (relay, session, id, created_at, kind, claim, outcome, asked_at, ins) \
         SELECT 1, cityHash64(id, {at}), id, created_at, kind, 'elsewhere', 'served', toDateTime64({at} + 3600, 3), 20797 \
         FROM (SELECT DISTINCT id, created_at, kind FROM events WHERE {of})",
        at = at.start_s()
    );
    db.clickhouse().query(&sql).execute().await.unwrap();
}

/// Where the record names one of `ids`, of events or of keys: the 32-byte columns of the tables of its storage policy,
/// `<table>.<column>`.
async fn naming(db: &TempDb, ids: &[[u8; 32]]) -> Vec<String> {
    let columns: Vec<(String, String)> = db
        .clickhouse()
        .query(
            "SELECT c.table, c.name FROM system.columns AS c \
             JOIN system.tables AS t ON t.database = c.database AND t.name = c.table \
             WHERE c.database = currentDatabase() AND c.type = 'FixedString(32)' AND t.storage_policy = 'record' \
             ORDER BY ALL",
        )
        .fetch_all()
        .await
        .unwrap();
    let ids: Vec<String> = ids.iter().map(hex::encode).collect();
    let mut naming = Vec::new();
    for (table, column) in columns {
        let sql = format!("SELECT count() FROM `{table}` WHERE has(?, lower(hex(`{column}`)))");
        let rows = db.clickhouse().query(&sql).bind(&ids).fetch_one::<u64>();
        if rows.await.unwrap() > 0 {
            naming.push(format!("{table}.{column}"));
        }
    }
    naming
}

// Property: after `--id`, `--author` and `--kinds` no table of the record names an event that they removed, none names
// the author, and every row of another event stays. So it is for `samples` too, which has the checks of an event in the
// months of the checks and not in the one of the event. A check counts once at two unmerged copies, in the dry run as
// in the action, and the partitions of the checks are marked for compaction. Source of truth: the ids of the events,
// looked for in each 32-byte column of the record (`system.columns`); docs/spec/data.md#stays-removed.
#[tokio::test]
async fn no_table_names_a_removed_event() {
    let (db, events) = form_setup().await;
    for m in ["2025-02", "2025-03", "2025-03"] {
        checked(&db, "1", month(m)).await;
    }
    let before = record_rows(&db).await;
    let (one, author) = (&events[0], events[2].pubkey);
    let everywhere = ["events.id", "samples.id", "sightings.id", "transitions.id"];
    assert_eq!(naming(&db, &[one.id.0]).await, everywhere);
    let mut gone = Vec::new();
    // Each event has two sightings and two checks; `audit_months` says which have transitions.
    for (action, takes, rows) in [
        (Action::Id(one.id), of(&events, |e| e.id == one.id), 5 + 1),
        (
            Action::Author(author),
            of(&events, |e| e.pubkey == author),
            8 * 5,
        ),
        (
            kinds("4", None, None, Level::Skip),
            of(&events, |e| e.kind.0 == 4 && e.pubkey != author),
            8 * 5 + 4 * 3,
        ),
    ] {
        let dry = prune::apply(db.store(), action.clone(), None, true).await;
        let doc = confirmed(db.store(), action).await;
        assert_eq!((dry.unwrap().rows, doc.rows), (rows, rows), "{doc:?}");
        let ids: Vec<[u8; 32]> = takes.iter().map(|e| e.id.0).collect();
        assert_eq!(naming(&db, &ids).await, Vec::<String>::new());
        gone.extend(takes);
        assert_eq!(record_rows(&db).await, without(&before, &gone));
    }
    assert_eq!(naming(&db, &[author.0]).await, Vec::<String>::new());
    let marked = marked(&db).await;
    let of_checks: BTreeSet<_> = marked.into_iter().filter(|m| m.0 == "samples").collect();
    assert_eq!(of_checks, marks(&["samples"], &[202_502, 202_503]));
    assert_eq!(keys_left(&db).await, 0);
    doctor_clean(&db).await;
}

/// An epoch of history with one check of `e`, which a killed collect cut before its samples.
async fn cut_before_its_samples(db: &TempDb, e: &Event) {
    let mut writer = db.writer().await;
    let (relay, id) = (RelayId(1), writer.session_ids().next().await.unwrap());
    let mut epoch = testkit::epoch(3);
    epoch.push_session(session(id, relay, SessionMethod::Req));
    let sample = SampleRow {
        relay,
        session: id,
        id: e.id,
        created_at: e.created_at,
        kind: e.kind,
        claim: Claim::Elsewhere,
        outcome: SampleOutcome::NotServed,
        asked_at_ms: W_MS,
    };
    epoch.push_sample(sample).unwrap();
    testkit::seal(&mut epoch, now_ms(), W_MS + 2_000);
    let hold = "ALTER TABLE samples ADD CONSTRAINT held CHECK relay = 0";
    db.clickhouse().query(hold).execute().await.unwrap();
    writer.commit(&epoch).await.unwrap_err();
    let release = "ALTER TABLE samples DROP CONSTRAINT held";
    db.clickhouse().query(release).execute().await.unwrap();
}

// Property: a prune that removes events removes nothing while the journal holds the samples of a cut epoch, which the
// next start of collect writes, also of an event that went in between; after that start it runs, and nothing names the
// event.
// Source of truth: `naming` of the event, and docs/spec/collect.md#prune-pause (step 3).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prune_waits_for_the_samples_that_come_again() {
    let (db, events) = form_setup().await;
    let e = &events[0];
    cut_before_its_samples(&db, e).await;

    let before = record_rows(&db).await;
    let action = || Action::Id(e.id);
    let refused = prune::apply(db.store(), action(), Some(&action().name()), false).await;
    let refused = refused.unwrap_err();
    assert!(
        matches!(refused, Error::CollectNotStopped { .. }),
        "{refused}"
    );
    assert!(
        refused
            .to_string()
            .contains("writes its last 1 epochs again"),
        "{refused}"
    );
    assert_eq!(record_rows(&db).await, before);

    db.writer().await.complete_journal().await.unwrap();
    let stands = naming(&db, &[e.id.0]).await;
    assert!(stands.contains(&"samples.id".to_owned()), "{stands:?}");
    confirmed(db.store(), action()).await;
    assert_eq!(naming(&db, &[e.id.0]).await, Vec::<String>::new());
}

// Property: a `prune --to` waits for no epoch that holds samples alone, as such an epoch has no body and no level: while
// the killed collect that cut it stays down, the start of maintain ends an action that had stopped, and a new one runs.
// Source of truth: the levels of `events` by SQL; docs/spec/data.md#prune-restart (what `--to` waits for).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prune_to_a_level_waits_for_no_samples() {
    let (db, events) = form_setup().await;
    let lean = |kind| kinds(kind, Some(Poorer::Lean), None, Level::Lean);
    let stopped = prune::apply_with(db.store(), lean("4"), Hooks::killed(0)).await;
    stopped.unwrap();
    cut_before_its_samples(&db, &events[0]).await;
    assert_eq!(prune::finish_running(db.store()).await.unwrap(), [1]);
    confirmed(db.store(), lean("1")).await;
    let richer = ids_in(&db, "events", "level != 'lean'").await;
    assert_eq!(richer, BTreeSet::new());
}

// Property: `--id` of a stored event, a dry run too, exits 1 and changes nothing after a rebuild of `id_index` that
// stopped with the table empty; once a rebuild has ended, the same prune removes the event. Source of truth:
// docs/spec/statistics.md#rebuild (while the state is `rebuilding`, a miss in the locator answers "index incomplete"),
// docs/spec/cli.md#exit-codes (1: "id index being rebuilt"), `ops::rebuild`, the code of `bigbrotr rebuild`.
#[tokio::test]
async fn id_while_index_rebuilds() {
    use super::compact::ROOM;
    use bigbrotr_store::locator::Locator;
    use bigbrotr_store::ops::rebuild::{self, Step};
    let (db, events) = form_setup().await;
    let before = record_rows(&db).await;
    let id = events[5].id;
    let index = async |hooks| {
        let mut months = |_: &_| {};
        let run = rebuild::run_with(db.store(), Locator::IdIndex, ROOM, &mut months, hooks);
        Box::pin(run).await.unwrap();
    };
    index(Hooks::killed(Step::Truncated)).await;
    let confirm = hex::encode(id.0);
    for dry_run in [true, false] {
        let e = prune::apply(db.store(), Action::Id(id), Some(&confirm), dry_run)
            .await
            .unwrap_err();
        assert!(matches!(e, Error::PruneIndexIncomplete { .. }), "{e}");
        assert_eq!(e.exit_code(), 1);
        assert!(e.to_string().ends_with("nothing was changed"), "{e}");
    }
    assert_eq!(record_rows(&db).await, before);
    assert!(forms_logged(&db).await.is_empty());

    index(Hooks::default()).await;
    assert_eq!(confirmed(db.store(), Action::Id(id)).await.events, Some(1));
    let gone = of(&events, |e| e.id == id);
    assert_eq!(record_rows(&db).await, without(&before, &gone));
}

// Property (race): a rebuild that empties `id_index` after `--id` has found its event and before its step 1 stops the
// prune with exit 1 and a text that says what is still stored: nothing is removed, and the row stays `running` at step
// 0. While the index is empty the row waits: the start of maintain goes on and takes no pause of collect for it (the
// token of the fence stays), the same prune exits 1 again and writes no second row, a `--before` beside it runs to its
// end, and a prune that finds the lock taken names it as a row that waits, not as one that a process runs. Once a
// rebuild has ended the start finishes it: the event and its sightings are gone, and only then the row is `done`.
// Source of truth: docs/spec/data.md#prune-restart, docs/spec/cli.md#exit-codes, `ops::rebuild`, the code of `bigbrotr
// rebuild`, run in the hook after step 0.
#[tokio::test]
async fn id_while_index_empties_before_step_1() {
    use super::compact::ROOM;
    use bigbrotr_store::locator::Locator;
    use bigbrotr_store::ops::rebuild::{self, Step};
    let (db, events) = form_setup().await;
    let before = record_rows(&db).await;
    // of 2025-01, a month that the `--before` below keeps
    let id = events[12].id;
    let index = async |hooks| {
        let mut months = |_: &_| {};
        let run = rebuild::run_with(db.store(), Locator::IdIndex, ROOM, &mut months, hooks);
        Box::pin(run).await.unwrap();
    };
    let logged = async || {
        let rows = forms_logged(&db).await;
        rows.into_iter()
            .map(|r| (r.0, r.3, r.4))
            .collect::<Vec<_>>()
    };
    let row = |what: &str, state: &str, step| (what.to_owned(), state.to_owned(), step);
    let emptied = Hooks::awaiting(0, index(Hooks::killed(Step::Truncated)));
    let e = prune::apply_with(db.store(), Action::Id(id), emptied)
        .await
        .unwrap_err();
    assert_eq!(e.exit_code(), 1, "{e}");
    assert!(e.to_string().contains("the event is still stored"), "{e}");
    let token = fence_token(&db).await;
    assert!(prune::finish_running(db.store()).await.unwrap().is_empty());
    let confirm = hex::encode(id.0);
    let again = async || {
        prune::apply(db.store(), Action::Id(id), Some(&confirm), false)
            .await
            .unwrap_err()
    };
    let e = again().await;
    assert_eq!(e.exit_code(), 1, "{e}");
    assert_eq!(fence_token(&db).await, token);
    assert_eq!(record_rows(&db).await, before);
    assert_eq!(logged().await, [row("id", "running", 0)]);

    let beside = async {
        assert_eq!(
            again().await.to_string(),
            format!(
                "prune in progress: id {confirm}, step 0 of 3, waits for id_index; prune in progress: months 2024-11, \
                 step 2 of 3, in another process; this prune changed nothing"
            )
        );
    };
    let hooks = Hooks::awaiting(2, beside);
    let doc = prune::before_with(db.store(), month("2024-12"), History::LiveOnly, hooks).await;
    assert!(doc.unwrap().finished.is_empty());

    index(Hooks::default()).await;
    let gone = of(&events, |e| e.id == id);
    let left = record_rows(&db).await;
    let want = without(&left, &gone);
    assert_ne!(left, want, "the event is still stored");
    assert_eq!(prune::finish_running(db.store()).await.unwrap(), vec![1]);
    assert_eq!(record_rows(&db).await, want);
    assert_eq!(
        logged().await,
        [row("id", "done", 3), row("months", "done", 3)]
    );
}

// Property (edge: an unknown id): `--id` of an id that no stored event has removes nothing and writes no row; while
// `id_index` waits for its whole rebuild, the index cannot prove that, and the same prune exits 1 and changes nothing.
// Source of truth: docs/spec/data.md#locators (a miss proves nothing then), the state written here.
#[tokio::test]
async fn id_while_index_incomplete() {
    let (db, events) = form_setup().await;
    let unknown = Action::Id(bigbrotr_core::EventId([0xab; 32]));
    assert_eq!(confirmed(db.store(), unknown.clone()).await.id, None);
    let id_index = bigbrotr_store::locator::Locator::IdIndex;
    bigbrotr_store::testkit::is_whole(db.postgres(), id_index, false).await;
    let name = unknown.name();
    let e = prune::apply(db.store(), unknown, Some(&name), false)
        .await
        .unwrap_err();
    assert_eq!(e.exit_code(), 1, "{e}");
    // A stored id is found through the index all the same.
    let doc = confirmed(db.store(), Action::Id(events[5].id)).await;
    assert_eq!(doc.events, Some(1));
    assert_eq!(forms_logged(&db).await.len(), 1);
}

// Property: the `--kinds` part of `prune::restart_after_crash` (v0.5): a `prune --kinds 4` killed after step 0, 1, 2 or
// 3 leaves a `running` row; `doctor` then exits 0 with the warning `prune in progress: kind 4, step <n> of 3` and does
// not count the two invariants (after step 2 the events of kind 4 have no sighting); the start of maintain
// (`finish_running`), on a store whose PostgreSQL session ended, finishes it: the row is `done`, both invariants are 0,
// `prune_keys` holds no row, and the record and the row equal those of the same prune without a kill on a twin record.
// Source of truth: docs/spec/data.md#prune-restart (the test `prune::restart_after_crash` with `--kinds`), the twin
// pruned here without a kill.
#[tokio::test]
async fn restart_after_crash_kind() {
    let action = kinds("4", None, None, Level::Skip);
    let (twin, events) = form_setup().await;
    let before = record_rows(&twin).await;
    confirmed(twin.store(), action.clone()).await;
    let want = record_rows(&twin).await;
    assert_eq!(want, without(&before, &of(&events, |e| e.kind.0 == 4)));
    let want_log = log(&twin).await;
    assert_eq!(want_log[0].1, r#"{"kinds":[4]}"#);

    for stop in [0u8, 1, 2, 3] {
        let (db, _) = form_setup().await;
        prune::apply_with(db.store(), action.clone(), Hooks::killed(stop))
            .await
            .unwrap();
        let (code, doc) = doctor(&db).await;
        assert_eq!(code, 0, "step {stop}: {doc:?}");
        let warning: Vec<_> = doc.findings.iter().map(|f| f.detail.clone()).collect();
        assert_eq!(
            warning,
            vec![format!("prune in progress: kind 4, step {stop} of 3")]
        );
        assert!(doc.findings.iter().all(|f| f.severity == Severity::Warning));
        let raised = doc.invariants.unwrap().events_without_sighting;
        assert_eq!(raised > 0, stop == 2, "step {stop}: {raised}");
        let progress = doc.prune.unwrap();
        assert_eq!((progress.what.as_str(), progress.step), ("kind", stop));

        end_session(&db).await;
        assert_eq!(prune::finish_running(db.store()).await.unwrap(), vec![1]);
        doctor_clean(&db).await;
        assert_eq!(keys_left(&db).await, 0, "step {stop}");
        assert_eq!(record_rows(&db).await, want, "step {stop}");
        assert_eq!(log(&db).await, want_log, "step {stop}");
        assert!(prune::finish_running(db.store()).await.unwrap().is_empty());
    }
}

/// One row of `events` after the merge of its key.
#[derive(Clone, Debug, PartialEq, clickhouse::Row, serde::Deserialize)]
struct Body {
    kind: u16,
    id: String,
    level: String,
    content: String,
    tags: Vec<Vec<String>>,
    /// The signature is 64 zero bytes.
    zero_sig: bool,
    content_len: u32,
    ins: u16,
}

/// Every row of `events` after the merge of each key, by id.
async fn bodies(db: &TempDb) -> Vec<Body> {
    db.clickhouse()
        .query(
            "SELECT kind, hex(id) AS id, toString(level) AS level, content, tags, sig = toFixedString('', 64) AS zero_sig, \
             content_len, ins FROM events FINAL ORDER BY id SETTINGS do_not_merge_across_partitions_select_final = 1",
        )
        .fetch_all()
        .await
        .unwrap()
}

/// The sightings of `record_rows`.
async fn sightings_rows(db: &TempDb) -> Vec<String> {
    record_rows(db)
        .await
        .into_iter()
        .filter(|r| r.starts_with("sightings"))
        .collect()
}

// Property: `--kinds 4 --to lean` writes each row of kind 4 again at `lean`: after the merge each of the 12 rows has
// no content and keeps its tags, signature, `content_len` and `ins`; kind 1 and the sightings are as before; its plan
// names `full → lean`, 12 rows in 4 partitions, and changes nothing. Then `--to meta` takes them from `lean` to `meta`
// (none of the tags `t` and `e`, a signature of zeros) and queues the rebuild of `tags`; a third run finds
// nothing to rewrite and writes no row. Each run marks the partitions of `events` that it rewrote. Source of truth:
// docs/spec/data.md#levels (the columns of each level), docs/spec/data.md#prune (insert, then delete; same `ins`),
// the rows read before the prunes.
#[tokio::test]
async fn level_rewrites_in_place() {
    let (db, _) = form_setup().await;
    let before = bodies(&db).await;
    let sightings = sightings_rows(&db).await;
    let to = |to, stores| kinds("4", Some(to), None, stores);
    let lean = to(Poorer::Lean, Level::Lean);
    let plan = prune::apply(db.store(), lean.clone(), None, true)
        .await
        .unwrap();
    assert_eq!(
        (plan.what.as_str(), plan.events, plan.kinds[0].from.clone()),
        ("level", Some(12), vec!["full".to_owned()])
    );
    let months = vec![202_411, 202_412, 202_501, 202_502];
    assert_eq!((&plan.kinds[0].months, &plan.months), (&months, &months));
    assert_eq!(plan.kinds[0].stores, "lean");
    assert_eq!(bodies(&db).await, before);

    let doc = confirmed(db.store(), lean).await;
    assert_eq!((doc.rows, doc.rebuilds.len()), (12, 0));
    let at = |level: &str, b: &Body| match (b.kind, level) {
        (4, "lean") => Body {
            level: "lean".to_owned(),
            content: String::new(),
            ..b.clone()
        },
        (4, _) => Body {
            level: "meta".to_owned(),
            content: String::new(),
            tags: Vec::new(),
            zero_sig: true,
            ..b.clone()
        },
        _ => b.clone(),
    };
    let want: Vec<Body> = before.iter().map(|b| at("lean", b)).collect();
    assert_eq!(bodies(&db).await, want);
    assert_eq!(want.iter().filter(|b| b.level == "lean").count(), 12);
    assert_eq!(sightings_rows(&db).await, sightings);
    assert_eq!(
        marked(&db).await,
        marks(&["events"], &[202_411, 202_412, 202_501, 202_502])
    );

    let meta = to(Poorer::Meta, Level::Skip);
    let doc = confirmed(db.store(), meta.clone()).await;
    assert_eq!(
        (doc.rows, doc.kinds[0].from.clone(), doc.rebuilds.clone()),
        (12, vec!["lean".to_owned()], vec!["rebuild:tags".to_owned()])
    );
    let want: Vec<Body> = before.iter().map(|b| at("meta", b)).collect();
    assert_eq!(bodies(&db).await, want);
    assert_eq!(confirmed(db.store(), meta).await.kinds[0].id, None);
    assert_eq!(
        forms_logged(&db).await,
        vec![
            (
                "level".to_owned(),
                r#"{"kinds":[4],"to":"lean"}"#.to_owned(),
                "events".to_owned(),
                "done".to_owned(),
                3
            ),
            (
                "level".to_owned(),
                r#"{"kinds":[4],"to":"meta"}"#.to_owned(),
                "events".to_owned(),
                "done".to_owned(),
                3
            ),
        ]
    );
    doctor_clean(&db).await;
}

// Property: `prune --kinds 4,1059 --to lean --confirm=4,1059` rewrites every row of the two kinds at `lean` and leaves
// each row of the kinds 1 and 7 and every sighting as it was, with one `prune_log` row per kind in the order typed, and
// names the 12 rows of each kind. A confirmation that is one kind of the list, the list in another order, or none is
// exit 2 and changes nothing; so is, as the SQL user `collect`, the whole command. Then `--kinds 1000-60000 --before
// 2025-01` removes the kind 1059 of the first two months and no other row: the kinds of the range that the record does
// not hold are 0 rows and write no row. Source of truth: docs/spec/cli.md#prune (one action per kind, the name is the
// kinds as typed), docs/spec/data.md#levels, and the rows read before the prunes.
#[tokio::test]
async fn kinds_list() {
    let (db, events) = form_setup_of(&[1, 4, 7, 1059]).await;
    let before = bodies(&db).await;
    let sightings = sightings_rows(&db).await;
    let lean = ["--kinds", "4,1059", "--to", "lean"];
    let confirm = |name: &'static str| [&lean[..], &[name]].concat();
    for flags in [
        lean.to_vec(),
        confirm("--confirm=4"),
        confirm("--confirm=1059,4"),
    ] {
        let e = command_at(db.store(), &flags, Some(Level::Lean))
            .await
            .unwrap_err();
        assert_eq!(e.exit_code(), 2, "{flags:?}: {e}");
    }
    let named = confirm("--confirm=4,1059");
    let collect = db.store_as("collect").await;
    let e = command_at(&collect, &named, Some(Level::Lean))
        .await
        .unwrap_err();
    assert_may_not_drop(&e, &db.user("collect"));
    assert_eq!(bodies(&db).await, before);
    assert!(log(&db).await.is_empty());

    let doc = command_at(db.store(), &named, Some(Level::Lean))
        .await
        .unwrap();
    assert_eq!(
        doc.kinds
            .iter()
            .map(|k| (k.kind, k.events, k.id))
            .collect::<Vec<_>>(),
        [(4, 12, Some(1)), (1059, 12, Some(2))]
    );
    let want: Vec<Body> = before
        .iter()
        .map(|b| match b.kind {
            4 | 1059 => Body {
                level: "lean".to_owned(),
                content: String::new(),
                ..b.clone()
            },
            _ => b.clone(),
        })
        .collect();
    assert_eq!(bodies(&db).await, want);
    assert_eq!(sightings_rows(&db).await, sightings);
    let logged = |kinds: &str| {
        (
            "level".to_owned(),
            format!(r#"{{"kinds":[{kinds}],"to":"lean"}}"#),
            "events".to_owned(),
            "done".to_owned(),
            3,
        )
    };
    assert_eq!(forms_logged(&db).await, [logged("4"), logged("1059")]);
    doctor_clean(&db).await;

    let rows = record_rows(&db).await;
    let range = [
        "--kinds",
        "1000-60000",
        "--before",
        "2025-01",
        "--confirm=1000-60000",
    ];
    let doc = command_at(db.store(), &range, Some(Level::Skip))
        .await
        .unwrap();
    assert_eq!(doc.events, Some(6));
    assert_eq!(doc.kinds.len(), 59_001);
    let gone = of(&events, |e| e.kind.0 == 1059 && e.created_at < m_start());
    assert_eq!(record_rows(&db).await, without(&rows, &gone));
    assert_eq!(log(&db).await.len(), 3);
    doctor_clean(&db).await;
}

/// 400,000 events of kind 4 in the four `MONTHS`, each with one sighting, by SQL.
async fn many_of_one_kind(db: &TempDb) {
    for m in MONTHS {
        let from = month(m).start_s();
        for sql in [
            format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 SELECT 4, SHA256('a'), {from} + number, SHA256(toString({from} + number)), toFixedString('', 64), [], '', 0, \
                 'full', 20000 FROM numbers(100000)"
            ),
            format!(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                 SELECT {from} + number, SHA256(toString({from} + number)), 1, 'live', 0, now64(3), 20000, 4 FROM numbers(100000)"
            ),
        ] {
            db.clickhouse().query(&sql).execute().await.unwrap();
        }
    }
}

// Property: step 1 of a prune by kind holds no key in memory, so a prune whose plan fits in the memory of one statement
// of a job (docs/spec/flow.md#jobs-limits) goes to its end: the 400,000 events of the kind and their sightings are gone,
// the row is `done`, and the start of maintain has nothing to finish. A step 1 that needs more than the plan leaves a
// row `running` that every later prune and each start of maintain try to finish first, with the same error (code 241).
// Source of truth: the rows that this test wrote, and `prune_log`.
#[tokio::test]
async fn kind_with_more_keys_than_a_statement_holds() {
    let db = TempDb::with_views().await;
    many_of_one_kind(&db).await;
    // Of the statements of the run, the plan needs the most: 80 MB at these rows, with two threads.
    let store = db
        .store_limited("max_threads = 2, max_untracked_memory = 0, max_memory_usage = 110000000")
        .await;
    let doc = confirmed(&store, kinds("4", None, None, Level::Skip)).await;
    assert_eq!(doc.events, Some(400_000));
    for table in ["events", "sightings", "prune_keys"] {
        let rows = format!("SELECT count() FROM {table}");
        let rows: u64 = db.clickhouse().query(&rows).fetch_one().await.unwrap();
        assert_eq!(rows, 0, "{table}");
    }
    let states: Vec<String> = log(&db).await.into_iter().map(|row| row.3).collect();
    assert_eq!(states, ["done"]);
    let left = prune::finish_running(&store).await.unwrap();
    assert!(left.is_empty(), "{left:?}");
}

// Property: `--kinds 4,1059` with no `--to` removes both kinds in one command, events, sightings and transitions (kind
// 1059 has three in each month, kind 4 none), and leaves every row of kind 1 as it was: one `prune_log` row per kind,
// each `done`, no key left in `prune_keys`, `prune_pause` free and `doctor` clean. Each kind has a pause of its own:
// the token of the collect fence after step 3 of kind 4 is not the one before the command, and kind 1059 writes a third
// one. Source of truth: docs/spec/cli.md#prune (one action per kind), docs/spec/collect.md#prune-pause (every form that
// removes events takes the lock and replaces the token, and frees the lock before its row says `done`), the fixture's
// events, and `record_rows` before the prune.
#[tokio::test]
async fn kinds_list_removes_two_stored_kinds() {
    let (db, events) = form_setup_of(&[1, 4, 1059]).await;
    let rows = record_rows(&db).await;
    let before = fence_token(&db).await;
    let mut first = String::new();
    let doc = prune::apply_with(
        db.store(),
        kinds("4,1059", None, None, Level::Skip),
        Hooks::awaiting(3, async {
            assert!(prune::pause_held(db.store()).await.unwrap());
            first = fence_token(&db).await;
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        doc.kinds
            .iter()
            .map(|k| (k.kind, k.events, k.id))
            .collect::<Vec<_>>(),
        [(4, 12, Some(1)), (1059, 12, Some(2))]
    );
    let gone = of(&events, |e| e.kind.0 != 1);
    assert_eq!(gone.len(), 24);
    assert_eq!(record_rows(&db).await, without(&rows, &gone));
    let logged = |kind: &str| {
        (
            "kind".to_owned(),
            format!(r#"{{"kinds":[{kind}]}}"#),
            "sightings,transitions,samples,events".to_owned(),
            "done".to_owned(),
            3,
        )
    };
    assert_eq!(forms_logged(&db).await, [logged("4"), logged("1059")]);
    let left: u64 = db
        .clickhouse()
        .query("SELECT count() FROM prune_keys")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(left, 0);
    assert_ne!(first, before);
    assert_ne!(fence_token(&db).await, first);
    assert!(!prune::pause_held(db.store()).await.unwrap());
    doctor_clean(&db).await;
}

// Property (race): `--kinds 4` beside a running collect removes what that collect writes while the prune waits for it:
// the sighting of an event of kind 4 from a third relay in its last epoch, and three transitions of that event by its
// audits. The rows that it writes then of an event of kind 1 stay, and so does every other row of kind 1; the row of
// the action counts exactly the rows that went. Source of truth: docs/spec/collect.md#prune-pause (step 1),
// docs/spec/data.md#prune-restart, and `record_rows` read while the prune waits.
#[tokio::test]
async fn kind_beside_a_running_collect() {
    let (db, events) = form_setup().await;
    let third = super::relays(&db, 3).await[2];
    let collect = another_store(&db).await;
    let lock = collect.collect_lock().await.unwrap();
    let mut writer = collect.collect_writers(lock).await.unwrap().live;
    let token = fence_token(&db).await;
    let store = another_store(&db).await;
    let mut run = tokio::spawn(async move {
        prune::apply(
            &store,
            kinds("4", None, None, Level::Skip),
            Some("4"),
            false,
        )
        .await
    });
    tokio::select! {
        () = until_paused(&db, &token) => {}
        r = &mut run => panic!("the prune ended beside a writer that holds its lock: {r:?}"),
    }
    let (one, four) = (&events[0], &events[1]);
    assert_eq!((one.kind.0, four.kind.0), (1, 4));
    let known = Seen::Known { sig8: None };
    commit(&mut writer, 2, &[(one, third, known), (four, third, known)]).await;
    audited(&db, third, &[(one, 3), (four, 3)]).await;
    let during = record_rows(&db).await;
    assert!(log(&db).await.is_empty());

    drop(writer);
    within("the prune ends once the writer freed its lock", run)
        .await
        .unwrap()
        .unwrap();
    let want = without(&during, &of(&events, |e| e.kind.0 == 4));
    assert_eq!(record_rows(&db).await, want);
    let gone = u64::try_from(during.len() - want.len()).unwrap();
    assert_eq!(gone, 12 + 24 + 12 + 4);
    let row = &log(&db).await[0];
    assert_eq!((row.3.as_str(), row.4, row.5), ("done", 3, gone));
    super::clean_stop(&db).await;
    doctor_clean(&db).await;
}

// Property (restricted: the disk fills during the command): `--kinds 4,1059 --to lean` that finds no room for kind 1059
// exits 1, and its problem names 4 as done and 1059 as left; the rows of 4 are `lean`, those of 1059 are as before, and
// 1059 has no `prune_log` row. The same command with room does the rest: kind 4 has 0 rows left, 1059 is `lean`. A
// list whose first kind stops inside its steps names every kind as left, its row stays `running`, and the same command
// finishes it and goes on with the next one. Source of truth: docs/spec/cli.md#prune ("the problem names the kinds done
// and the kinds left, and the same command goes on"), docs/spec/data.md#prune ("Rewrites under a full disk"), and the
// rows read here.
#[tokio::test]
async fn kinds_stop_names_what_is_left() {
    let levels = async |db: &TempDb, kind: u16| -> BTreeSet<String> {
        let bodies = bodies(db).await;
        let of = bodies.into_iter().filter(|b| b.kind == kind);
        of.map(|b| b.level).collect()
    };
    let one = |level: &str| BTreeSet::from([level.to_owned()]);
    // Under the collection guard, 4/3 of the refusal, and the engine still takes the row that says `done`.
    let full = async |db: &TempDb| {
        let free = bigbrotr_store::disk::volume(db.store()).await.unwrap().free;
        db.refuse_inserts_under(free / 10 * 9).await;
    };

    let (db, _) = form_setup_of(&[4, 1059]).await;
    let list = || kinds("4,1059", Some(Poorer::Lean), None, Level::Lean);
    let e = prune::apply_with(db.store(), list(), Hooks::awaiting(3, full(&db)))
        .await
        .unwrap_err();
    assert!(matches!(e, Error::PruneNoRoom { .. }), "{e}");
    assert_eq!(e.exit_code(), 1);
    let text = e.to_string();
    assert!(text.contains("; kinds done: 4; kinds left: 1059"), "{text}");
    assert!(!text.contains("nothing was changed"), "{text}");
    assert_eq!(levels(&db, 4).await, one("lean"));
    assert_eq!(levels(&db, 1059).await, one("full"));
    assert_eq!(log(&db).await.len(), 1);
    db.refuse_inserts_under(1).await;
    let doc = confirmed(db.store(), list()).await;
    assert_eq!(
        doc.kinds.iter().map(|k| k.events).collect::<Vec<_>>(),
        [0, 12]
    );
    assert_eq!(levels(&db, 1059).await, one("lean"));
    doctor_clean(&db).await;

    let (db, _) = form_setup_of(&[4, 1059]).await;
    let list = || kinds("1059,4", Some(Poorer::Lean), None, Level::Lean);
    let e = prune::apply_with(db.store(), list(), Hooks::awaiting(2, full(&db)))
        .await
        .unwrap_err();
    let text = e.to_string();
    assert!(
        text.contains("; kinds done: none; kinds left: 1059, 4"),
        "{text}"
    );
    assert!(
        text.contains("prune_log row 1 stays running at step 2 of 3"),
        "{text}"
    );
    db.refuse_inserts_under(1).await;
    let doc = confirmed(db.store(), list()).await;
    assert_eq!(doc.finished, [1]);
    assert_eq!(levels(&db, 4).await, one("lean"));
    assert_eq!(levels(&db, 1059).await, one("lean"));
    doctor_clean(&db).await;
}

// Property: a kind lowered with `--kinds K --to` never takes the mark of a lowered row away. Rows of one event that
// wait for a merge, as an earlier level of the kind, a later copy and a lowering leave them (`meta`, `full` and lowered
// `lean`;
// `full` and lowered `meta`; `full` and lowered `full`): after `--to meta`, and after `--to lean`, and a full copy
// after it, the event is still lowered, at the lower of the two levels; an event with no lowered row is not, and its
// later copy wins. Source of truth: docs/spec/data.md#marked-level ("A prune by kind keeps it"), the rows planted here
// with SQL.
#[tokio::test]
async fn level_keeps_lowered() {
    let events = form_events(&[4]);
    let cases: [(&[(&str, u8)], &str); 4] = [
        (&[("meta", 0), ("lean", 1)], "lean"),
        (&[("meta", 1)], "meta"),
        (&[("full", 1)], "full"),
        (&[("meta", 0)], "full"),
    ];
    for to in [Poorer::Meta, Poorer::Lean] {
        let db = TempDb::with_views().await;
        record(&db, &events).await;
        merges(&db, "STOP").await;
        let plant = async |e: &Event, level: &str, lowered: u8| {
            let sql = format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins, lowered) \
                 SELECT kind, pubkey, created_at, id, sig, tags, if('{level}' = 'full', content, ''), content_len, \
                 '{level}', ins, {lowered} FROM events WHERE id = unhex(?) AND level = 'full' AND lowered = 0 LIMIT 1"
            );
            let query = db.clickhouse().query(&sql).bind(hex::encode(e.id.0));
            query.execute().await.unwrap();
        };
        for (e, (rows, _)) in events.iter().zip(cases) {
            for (level, lowered) in rows {
                plant(e, level, *lowered).await;
            }
        }
        // A copy that a later writer leaves, once the prune has deleted the full rows: written before, kept aside.
        let later = "CREATE TABLE later ENGINE = Memory AS SELECT kind, pubkey, created_at, id, sig, tags, content, content_len, \
                     level, ins + 1 AS ins FROM events WHERE level = 'full' AND lowered = 0";
        db.clickhouse().query(later).execute().await.unwrap();
        merges(&db, "START").await;
        let list = kinds("4", Some(to), None, to_level(to));
        confirmed(db.store(), list).await;
        let copies = "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                      SELECT * FROM later";
        db.clickhouse().query(copies).execute().await.unwrap();
        for (e, (rows, level)) in events.iter().zip(cases) {
            let found: (String, u8, bool) = db
                .clickhouse()
                .query("SELECT toString(level), lowered, content = '' FROM events FINAL WHERE id = unhex(?)")
                .bind(hex::encode(e.id.0))
                .fetch_one()
                .await
                .unwrap();
            let is_lowered = rows.iter().any(|(_, lowered)| *lowered == 1);
            let want = match (is_lowered, level, to) {
                (false, _, _) => ("full", 0, false),
                (true, "meta", _) | (true, _, Poorer::Meta) => ("meta", 1, true),
                (true, _, Poorer::Lean) => ("lean", 1, true),
            };
            let found = (found.0.as_str(), found.1, found.2);
            assert_eq!(found, want, "{rows:?} --to {to:?}");
        }
    }
}

fn to_level(to: Poorer) -> Level {
    match to {
        Poorer::Lean => Level::Lean,
        Poorer::Meta => Level::Meta,
    }
}

// Property: step 1 of `--kinds`, `--author` and `--id` writes the whole key of `events` of each event that the form
// finds, once, and no other key. Source of truth: the keys of the events of the fixture;
// docs/spec/data.md#marked-level.
#[tokio::test]
async fn keys_have_full_key() {
    let (db, events) = form_setup().await;
    type Key = (u16, String, u64, String);
    let key = |e: &Event| -> Key {
        let (pubkey, id) = (hex::encode(e.pubkey.0), hex::encode(e.id.0));
        (e.kind.0, pubkey, e.created_at, id)
    };
    let author = events[0].pubkey;
    let one = events.last().unwrap();
    for (n, action, found) in [
        (1u64, Action::Id(one.id), of(&events, |e| e.id == one.id)),
        (
            2,
            Action::Author(author),
            of(&events, |e| e.pubkey == author),
        ),
        (
            3,
            kinds("4", None, None, Level::Skip),
            of(&events, |e| {
                e.kind.0 == 4 && e.pubkey != author && e.id != one.id
            }),
        ),
    ] {
        prune::apply_with(db.store(), action, Hooks::killed(1))
            .await
            .unwrap();
        let mut keys: Vec<Key> = db
            .clickhouse()
            .query("SELECT kind, lower(hex(pubkey)), created_at, lower(hex(id)) FROM prune_keys WHERE run = ?")
            .bind(n)
            .fetch_all()
            .await
            .unwrap();
        let mut want: Vec<Key> = found.into_iter().map(key).collect();
        keys.sort_unstable();
        want.sort_unstable();
        assert_eq!(keys, want, "run {n}");
        assert_eq!(prune::finish_running(db.store()).await.unwrap(), [n]);
    }
    assert_eq!(keys_left(&db).await, 0);
}

/// The rows of `events` after a merge, each column of a row in one text.
async fn event_rows(db: &TempDb) -> Vec<String> {
    db.clickhouse()
        .query(
            "SELECT toJSONString(tuple(kind, hex(pubkey), created_at, hex(id), hex(sig), tags, content, content_len, \
                                       toString(level), ins, ver)) \
             FROM events FINAL ORDER BY kind, id",
        )
        .fetch_all()
        .await
        .unwrap()
}

// Property: the rows that `--kinds <list> --to meta` writes from `full` rows and from `lean` rows equal, column by column, those
// that the writer stores for the same events at `meta`: with a `d` and an `expiration` in any order, with a second one of
// each, with more elements, with no value, with an empty tag, and with neither, for an addressable kind and for kinds
// that keep no `d`. Source of truth: the rows of the writer, read by SQL from a second database.
#[tokio::test]
async fn to_meta_equals_writer() {
    let key = bigbrotr_replay::fixtures::keys()[0];
    let tags: [&[&[&str]]; 7] = [
        &[
            &["e", "aa"],
            &["expiration", "9", "x"],
            &["d", "v", "y"],
            &["d", "w"],
            &["expiration", "8"],
        ],
        &[&["d"], &["d", "w"]],
        &[&["expiration"], &[], &["d", ""]],
        &[&["d", "it's a \\ \u{0} é"]],
        &[&["expiration", "soon"]],
        &[&["D", "v"], &["Expiration", "9"]],
        &[],
    ];
    let mut events = Vec::new();
    for kind in [1u16, 10_002, 30_000, 39_999] {
        for (n, tags) in (0u64..).zip(tags) {
            events.push(bigbrotr_replay::fixtures::signed(
                &key,
                m_start() + n,
                bigbrotr_core::Kind(kind),
                tags.iter()
                    .map(|t| t.iter().map(|s| (*s).to_owned()).collect())
                    .collect(),
                format!("text {n}"),
            ));
        }
    }
    let stored = async |levels: [Level; 2]| {
        let db = TempDb::with_views().await;
        let relay = super::relays(&db, 1).await[0];
        let mut epoch = testkit::epoch(1);
        for (i, e) in events.iter().enumerate() {
            let policy = KindPolicy::all(levels[i % 2]);
            epoch.push(super::received(e, relay, W_MS, &policy).0, Seen::New);
        }
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        db.writer().await.commit(&epoch).await.unwrap();
        db
    };
    let (rewritten, written) = (
        stored([Level::Full, Level::Lean]).await,
        stored([Level::Meta, Level::Meta]).await,
    );
    let list = kinds("1,10002,30000,39999", Some(Poorer::Meta), None, Level::Meta);
    let doc = confirmed(rewritten.store(), list).await;
    assert_eq!(
        doc.kinds.iter().map(|k| k.events).collect::<Vec<_>>(),
        [7; 4]
    );
    let want = event_rows(&written).await;
    assert_eq!(want.len(), 28);
    assert_eq!(event_rows(&rewritten).await, want);
}

/// `--provenance --before M` with `since` at M and `provenance = "all"`.
fn provenance(before: &str) -> Action {
    Action::Provenance {
        month: month(before),
        since: History::From(month(before).start_s()),
        sightings: Some(true),
    }
}

// Property: `--provenance --before 2025-01` drops the sightings and the transitions of 2024-11 and 2024-12 and keeps
// every event: its dry run gives those months and their rows and changes nothing; it writes one `provenance` row with
// the two months, queues no rebuild (no locator reads sightings) and marks no partition (a drop frees its space at
// once); `doctor` exits 0 and counts no event of the two months as one without a sighting (outside removed months),
// while an event of a kept month with no sighting still counts. An audit of an event that stays writes a transition
// into 2024-11 after it: the same command removes it. Source of truth: docs/spec/config.md#prune ("sightings and
// transitions of whole months before that month; events stay"), docs/spec/data.md#write-chain
// (`events_without_sighting` outside removed months), the fixture.
#[tokio::test]
async fn provenance_drops_sightings_only() {
    let (db, events) = form_setup().await;
    let before = record_rows(&db).await;
    let plan = prune::apply(db.store(), provenance(M), None, true)
        .await
        .unwrap();
    assert_eq!(
        (plan.what.as_str(), plan.months.clone(), plan.rows),
        ("provenance", vec![202_411, 202_412], 32)
    );
    assert_eq!(record_rows(&db).await, before);

    let doc = confirmed(db.store(), provenance(M)).await;
    assert_eq!((doc.id, doc.rows, doc.rebuilds.len()), (Some(1), 32, 0));
    let removed: Vec<String> = before
        .iter()
        .filter(|r| {
            (r.starts_with("sightings") || r.starts_with("transitions"))
                && r.split(' ').nth(1).unwrap().parse::<u64>().unwrap() < m_start()
        })
        .cloned()
        .collect();
    assert_eq!(removed.len(), 32);
    let kept: Vec<String> = before
        .iter()
        .filter(|r| !removed.contains(r))
        .cloned()
        .collect();
    assert_eq!(record_rows(&db).await, kept);
    assert_eq!(
        forms_logged(&db).await,
        vec![(
            "provenance".to_owned(),
            "[202411,202412]".to_owned(),
            "sightings,transitions".to_owned(),
            "done".to_owned(),
            3
        )]
    );
    assert!(jobs(&db).await.is_empty());
    assert!(marked(&db).await.is_empty());
    doctor_clean(&db).await;

    audited(&db, RelayId(1), &[(&events[0], 1)]).await;
    let doc = confirmed(db.store(), provenance(M)).await;
    assert_eq!((doc.id, doc.months, doc.rows), (Some(2), vec![202_411], 1));
    assert_eq!(record_rows(&db).await, kept);

    db.known_by_the_rule().await;

    // An event of 2025-01 that loses its sightings by hand is still a fault.
    let e = of(&events, |e| e.created_at >= m_start())[0];
    db.clickhouse()
        .query("DELETE FROM sightings WHERE id = unhex(?)")
        .bind(hex::encode(e.id.0))
        .execute()
        .await
        .unwrap();
    let (code, doc) = doctor(&db).await;
    assert_eq!(code, 3, "{doc:?}");
    assert_eq!(doc.invariants.unwrap().events_without_sighting, 1);
}

// Property (race, restricted): a form that removes events (`--id`) waits for the writer of collect inside the pause,
// so beside a holder of the collect lock it exits 1 at the bound and writes no row; the forms that keep the bodies
// (`--provenance`, `--to lean`) take no pause and run to `done` beside the same holder. Source of truth:
// docs/spec/collect.md#prune-pause (step 1: "A form that keeps the bodies takes no pause"), `prune_log` and
// `pg_locks` through `pause_held`.
#[tokio::test]
async fn only_forms_that_remove_events_pause() {
    let (db, events) = form_setup().await;
    let holder = another_store(&db).await;
    let lock = holder.collect_lock().await.unwrap();
    let before = record_rows(&db).await;
    let e = prune::apply_with(
        db.store(),
        Action::Id(events[0].id),
        Hooks::bounded(Duration::ZERO),
    )
    .await
    .unwrap_err();
    assert_collect_not_stopped(&e, LOCK_HELD);
    assert!(!prune::pause_held(db.store()).await.unwrap());
    assert!(log(&db).await.is_empty());
    assert_eq!(record_rows(&db).await, before);

    for action in [
        provenance(M),
        kinds("4", Some(Poorer::Lean), None, Level::Lean),
    ] {
        let doc = prune::apply_with(db.store(), action.clone(), Hooks::bounded(Duration::ZERO))
            .await
            .unwrap();
        assert!(doc.ok, "{action:?}");
    }
    assert_eq!(
        forms_logged(&db)
            .await
            .iter()
            .map(|r| (r.0.clone(), r.3.clone()))
            .collect::<Vec<_>>(),
        [("provenance", "done"), ("level", "done")].map(|(w, s)| (w.to_owned(), s.to_owned()))
    );
    drop(lock);
}

// Property: `--kinds 4 --to lean` while the file stores kind 4 `full`, `--kinds 4` while it stores kind 4 `lean`,
// `--provenance --before M` while `provenance = "all"` and `since` asks history for months before M, `--kinds` from the
// command tree without the levels of the file, a confirmation that is not the name, and (restricted) `--author` and
// `--to lean` as the SQL user `collect`, each exit 2 and change nothing: no row, no job, no mark, the record as
// before. Source of truth: docs/spec/config.md#prune (the stops of
// `prune`), docs/spec/cli.md#exit-codes (2: `prune` refused).
#[tokio::test]
async fn refusals_exit_2() {
    let (db, events) = form_setup().await;
    let before = record_rows(&db).await;
    let kind = |to, stores| kinds("4", to, None, stores);
    let cases = [
        (kind(Some(Poorer::Lean), Level::Full), "4"),
        (kind(None, Level::Lean), "4"),
        (
            Action::Provenance {
                month: month(M),
                since: History::From(m_start() - 86_400),
                sightings: Some(true),
            },
            M,
        ),
        (provenance(M), "2024-12"),
        (Action::Id(events[0].id), "4"),
    ];
    for (action, confirm) in cases {
        let e = prune::apply(db.store(), action.clone(), Some(confirm), false)
            .await
            .unwrap_err();
        assert!(matches!(e, Error::PruneRefused { .. }), "{action:?}: {e}");
        assert_eq!(e.exit_code(), 2, "{action:?}");
    }
    let Error::PruneRefused { reason, fix } = prune::apply(
        db.store(),
        kind(Some(Poorer::Lean), Level::Full),
        Some("4"),
        false,
    )
    .await
    .unwrap_err() else {
        panic!("not a refusal")
    };
    assert!(reason.contains("still stores kind 4 as full"), "{reason}");
    // The steps of docs/spec/config.md#reload for `[collect.kinds]`.
    assert_eq!(
        fix,
        "\"4\" = \"lean\"\nthen: bigbrotr config env && docker compose up -d"
    );
    let e = command(db.store(), &["--kinds", "4", "--confirm=4"])
        .await
        .unwrap_err();
    assert_eq!(e.exit_code(), 2, "{e}");
    // Restricted: the SQL user of collect may delete nothing either.
    let collect = db.store_as("collect").await;
    for action in [
        Action::Author(events[0].pubkey),
        kind(Some(Poorer::Lean), Level::Lean),
    ] {
        let name = action.name();
        let e = prune::apply(&collect, action, Some(&name), false)
            .await
            .unwrap_err();
        assert_may_not_drop(&e, &db.user("collect"));
    }

    assert_eq!(record_rows(&db).await, before);
    assert!(log(&db).await.is_empty());
    assert!(jobs(&db).await.is_empty());
    assert!(marked(&db).await.is_empty());
}

// Property: each form writes its `prune_log` row with its `what` and `arg`, and each form with a lightweight delete
// marks exactly the partitions of the tables where it removed rows: `--provenance --before 2024-12` drops the sightings
// and transitions of 2024-11 and marks nothing; `--kinds 1 --before 2025-01` marks the events of 2024-11 and 2024-12
// and the sightings and transitions of 2024-12 only; `--kinds 4 --to lean --before 2024-12` rewrites the 3 rows of
// 2024-11; `--author` of author 2 adds the events, sightings and transitions of 2025-01 and 2025-02; `--id` of an event
// of 2025-02 adds nothing new. Source of truth: the arg shapes of docs/spec/data.md#small-record, "Every form with a
// lightweight delete sets repeats.pruned_at for each partition it touched" (docs/spec/data.md#prune), and the fixture.
#[tokio::test]
async fn removed_marker() {
    let (db, events) = form_setup().await;
    let a2 = events[4].pubkey;
    confirmed(db.store(), provenance("2024-12")).await;
    assert!(marked(&db).await.is_empty());
    confirmed(db.store(), kinds("1", None, Some(month(M)), Level::Skip)).await;
    let mut want = marks(&["events"], &[202_411, 202_412]);
    want.extend(marks(&["sightings", "transitions"], &[202_412]));
    assert_eq!(marked(&db).await, want);
    let lean = confirmed(
        db.store(),
        kinds("4", Some(Poorer::Lean), Some(month("2024-12")), Level::Lean),
    )
    .await;
    assert_eq!((lean.rows, lean.months.clone()), (3, vec![202_411]));
    assert_eq!(marked(&db).await, want);
    let doc = confirmed(db.store(), Action::Author(a2)).await;
    // Author 2 keeps kind 1 of 2025-01 and 2025-02 and kind 4 of every month; the sightings of 2024-11 are gone.
    assert_eq!(doc.events, Some(6));
    want.extend(marks(&["events"], &[202_501, 202_502]));
    want.extend(marks(&["sightings", "transitions"], &[202_501, 202_502]));
    assert_eq!(marked(&db).await, want);
    let id = of(&events, |e| {
        e.pubkey == events[0].pubkey && e.created_at > month("2025-02").start_s()
    })[0];
    confirmed(db.store(), Action::Id(id.id)).await;
    assert_eq!(marked(&db).await, want);
    assert_eq!(
        forms_logged(&db)
            .await
            .iter()
            .map(|r| (r.0.clone(), r.1.clone()))
            .collect::<Vec<_>>(),
        vec![
            ("provenance".to_owned(), "[202411]".to_owned()),
            (
                "kind".to_owned(),
                r#"{"kinds":[1],"before":202501}"#.to_owned()
            ),
            (
                "level".to_owned(),
                r#"{"kinds":[4],"to":"lean","before":202412}"#.to_owned()
            ),
            ("author".to_owned(), format!("\"{}\"", hex::encode(a2.0))),
            ("id".to_owned(), format!("[\"{}\"]", hex::encode(id.id.0))),
        ]
    );
    doctor_clean(&db).await;
}

// Property (restricted: a full disk; the reviews of #2192): with the engine refusal of every record table above the free
// space, so free space is under the collection guard, `--kinds 4 --to lean` and `--author` are refused with exit 1 (not
// enough disk), as a dry run too, and write no row. A `--to lean` stopped after step 0 then waits for room: `prune
// --before 2024-12` drops its month beside it, for which it takes the refusal off, and with the refusal off no other
// rewrite begins; the start of maintain (`finish_running`) finishes nothing and returns, and `doctor` exits 0 with the
// warning. A third prune while the drop runs exits 1 and names both rows: the drop
// runs in another process, the rewrite waits for room. Once the engine has room the next start finishes the rewrite,
// and each row of kind 4 left is `lean`. A form by key stopped after step 2 waits the same way, without a pause of
// collect. Before the fix, the drop and the start ran the insert of the waiting row first and failed with it. Source
// of truth: docs/spec/flow.md#disk ("The guards must not block the way out"; a rewrite "never under the collection
// guard"; a drop "under every guard"), docs/spec/cli.md#exit-codes (1: not enough disk), docs/spec/data.md#prune-restart
// ("prune exits 1 and names it"), and the rows read here.
#[tokio::test]
async fn level_on_a_full_disk() {
    let (db, events) = form_setup().await;
    let before = bodies(&db).await;
    let lean = kinds("4", Some(Poorer::Lean), None, Level::Lean);
    let author = Action::Author(events[2].pubkey);
    db.refuse_inserts_under(u64::MAX / 2).await;
    for action in [lean.clone(), author.clone()] {
        for dry_run in [true, false] {
            let name = action.name();
            let e = prune::apply(db.store(), action.clone(), Some(&name), dry_run)
                .await
                .unwrap_err();
            assert!(matches!(e, Error::PruneNoRoom { .. }), "{action:?}: {e}");
            assert_eq!(e.exit_code(), 1);
            assert!(e.to_string().contains("collection guard"), "{e}");
            assert!(e.to_string().ends_with("nothing was changed"), "{e}");
        }
    }
    assert!(forms_logged(&db).await.is_empty());
    assert_eq!(bodies(&db).await, before);

    db.refuse_inserts_under(1).await;
    prune::apply_with(db.store(), lean.clone(), Hooks::killed(0))
        .await
        .unwrap();
    db.refuse_inserts_under(u64::MAX / 2).await;
    let third = async {
        let e = prune::apply(db.store(), author.clone(), Some(&author.name()), false)
            .await
            .unwrap_err();
        assert!(matches!(e, Error::PruneRunning { .. }), "{e}");
        assert_eq!(e.exit_code(), 1);
        assert_eq!(
            e.to_string(),
            "prune in progress: level kind 4 → lean, step 0 of 3, waits for room; prune in progress: months \
             2024-11, step 2 of 3, in another process; this prune changed nothing"
        );
    };
    let doc = prune::before_with(
        db.store(),
        month("2024-12"),
        History::LiveOnly,
        Hooks::awaiting(2, third),
    )
    .await
    .unwrap();
    assert_eq!((doc.finished, doc.months), (Vec::new(), vec![202_411]));
    let refused = prune::apply(db.store(), author.clone(), None, true).await;
    assert!(matches!(refused, Err(Error::PruneNoRoom { .. })));
    assert!(prune::finish_running(db.store()).await.unwrap().is_empty());
    let (code, doc) = doctor(&db).await;
    assert_eq!(code, 0, "{doc:?}");
    assert_eq!(
        doc.prune.map(|p| (p.what, p.step)),
        Some(("level".to_owned(), 0))
    );
    assert_eq!(
        forms_logged(&db)
            .await
            .iter()
            .map(|r| (r.0.as_str(), r.3.as_str()))
            .collect::<Vec<_>>(),
        [("level", "running"), ("months", "done")]
    );

    db.refuse_inserts_under(1).await;
    assert_eq!(prune::finish_running(db.store()).await.unwrap(), vec![1]);
    let fours: Vec<Body> = bodies(&db)
        .await
        .into_iter()
        .filter(|b| b.kind == 4)
        .collect();
    // 2024-11 is dropped: three months of three authors are left.
    assert_eq!(fours.len(), 9);
    assert!(
        fours
            .iter()
            .all(|b| b.level == "lean" && b.content.is_empty())
    );
    doctor_clean(&db).await;

    prune::apply_with(db.store(), author, Hooks::killed(2))
        .await
        .unwrap();
    db.refuse_inserts_under(u64::MAX / 2).await;
    assert!(prune::finish_running(db.store()).await.unwrap().is_empty());
    assert!(!prune::pause_held(db.store()).await.unwrap());
    db.refuse_inserts_under(1).await;
    assert_eq!(prune::finish_running(db.store()).await.unwrap(), vec![3]);
    let left: u64 = db
        .clickhouse()
        .query("SELECT count() FROM events WHERE pubkey = unhex(?)")
        .bind(hex::encode(events[2].pubkey.0))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(left, 0);
    doctor_clean(&db).await;
}

// Property (restricted: a full disk): a prune by author that stopped with its events gone and its row still `running` does
// not hold up `prune --before`, which ends it first and then drops its month. Source of truth: docs/spec/flow.md#disk ("The
// guards must not block the way out"), `prune_log`.
#[tokio::test]
async fn a_full_disk_ends_a_prune_with_nothing_left() {
    let (db, events, _) = setup().await;
    let author = Action::Author(events[2].pubkey);
    prune::apply_with(db.store(), author, Hooks::killed(3))
        .await
        .unwrap();
    db.refuse_inserts_under(u64::MAX / 2).await;
    let doc = prune_m(db.store()).await.unwrap();
    assert_eq!(doc.finished, [1]);
    let logged = forms_logged(&db).await;
    let logged: Vec<_> = logged
        .iter()
        .map(|r| (r.0.as_str(), r.3.as_str()))
        .collect();
    assert_eq!(logged, [("author", "done"), ("months", "done")]);
}

// Property (restricted: a full disk): `prune --before` that has to wait for the epochs of a killed collect says so and
// takes the engine refusal off, so that the start of collect which it asks for writes them; then the same prune drops its
// month, and the event of the epoch is stored. Source of truth: docs/spec/flow.md#disk ("The guards must not block the way
// out"), the ids of `events` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_disk_takes_the_epochs_that_come_again() {
    let (mut db, events, relays) = setup().await;
    let old: BTreeSet<String> = of(&events, |e| e.created_at < m_start())
        .iter()
        .map(|e| hex::encode(e.id.0))
        .collect();
    let before = ids_in(&db, "events", "1").await;
    assert!(!old.is_empty() && old.is_subset(&before));
    db.sync_with(|| Ok(()));
    let new = synthetic_at(1, m_start() + 40 * 86_400).remove(0);
    let mut writer = db.writer().await;
    let mut epoch = testkit::epoch(0);
    epoch.push(copy(&new, relays[0], W_MS), Seen::New);
    testkit::seal(&mut epoch, SEAL_MS, W_MS);
    db.refuse_inserts_under(u64::MAX / 2).await;
    let refused = testkit::commit(&mut writer, &mut epoch).await;
    refused.unwrap_err();
    drop(writer);
    let refused = db.writer().await.complete_journal().await.unwrap_err();
    assert!(
        refused.to_string().contains("NOT_ENOUGH_SPACE"),
        "{refused}"
    );

    let e = prune_m(db.store()).await.unwrap_err();
    assert!(matches!(e, Error::CollectNotStopped { .. }), "{e}");
    assert_eq!(ids_in(&db, "events", "1").await, before);
    db.writer().await.complete_journal().await.unwrap();
    prune_m(db.store()).await.unwrap();
    let mut left = &before - &old;
    left.insert(hex::encode(new.id.0));
    assert_eq!(ids_in(&db, "events", "1").await, left);
}

/// The rows of `events` of `pubkey` and of `sightings` of its events, each stored copy (no `FINAL`).
async fn rows_of_author(db: &TempDb, pubkey: bigbrotr_core::PubKey) -> (u64, u64) {
    let hex = hex::encode(pubkey.0);
    let events: u64 = db
        .clickhouse()
        .query("SELECT count() FROM events WHERE pubkey = unhex(?)")
        .bind(&hex)
        .fetch_one()
        .await
        .unwrap();
    let sightings: u64 = db
        .clickhouse()
        .query(
            "SELECT count() FROM sightings WHERE (created_at, id) IN \
             (SELECT created_at, id FROM events WHERE pubkey = unhex(?))",
        )
        .bind(&hex)
        .fetch_one()
        .await
        .unwrap();
    (events, sightings)
}

// Property (restricted: the disk fills during a run; the review of #2192): a form by key that loses its room before a
// partition of a step stops there with exit 1 (not enough disk), names its row, frees the pause of collect and leaves
// its row `running` at its last step: here `--author` with the engine refusal raised after step 2, so the author's
// sightings are gone and its 8 events are still there, and `doctor` exits 0 with the warning. A start with no room
// leaves the row as it is and takes no pause for it (the token of the collect fence stays); with room it finishes it,
// the events go and `doctor` is clean. Source of truth:
// docs/spec/data.md#prune ("Rewrites under a full disk"), docs/spec/cli.md#exit-codes, docs/spec/collect.md#prune-pause
// (the pause is freed when no step runs), and the fixture: 4 months × 2 kinds per author, two sightings each.
#[tokio::test]
async fn stop_for_room_keeps_the_row() {
    let (db, events) = form_setup().await;
    let author = events[2].pubkey;
    assert_eq!(rows_of_author(&db, author).await, (8, 16));
    let e = prune::apply_with(
        db.store(),
        Action::Author(author),
        Hooks::awaiting(2, db.refuse_inserts_under(u64::MAX / 2)),
    )
    .await
    .unwrap_err();
    assert!(matches!(e, Error::PruneNoRoom { .. }), "{e}");
    assert_eq!(e.exit_code(), 1);
    let text = e.to_string();
    assert!(text.contains("stopped for room"), "{text}");
    assert!(
        text.ends_with("its prune_log row 1 stays running at step 2 of 3"),
        "{text}"
    );
    assert!(!prune::pause_held(db.store()).await.unwrap());
    assert_eq!(rows_of_author(&db, author).await, (8, 0));
    assert_eq!(
        forms_logged(&db)
            .await
            .iter()
            .map(|r| (r.0.as_str(), r.3.as_str(), r.4))
            .collect::<Vec<_>>(),
        [("author", "running", 2)]
    );
    let (code, doc) = doctor(&db).await;
    assert_eq!(code, 0, "{doc:?}");
    assert_eq!(
        doc.prune.map(|p| (p.what, p.step)),
        Some(("author".to_owned(), 2))
    );
    let token = fence_token(&db).await;
    assert!(prune::finish_running(db.store()).await.unwrap().is_empty());
    assert_eq!(fence_token(&db).await, token);

    db.refuse_inserts_under(1).await;
    assert_eq!(prune::finish_running(db.store()).await.unwrap(), vec![1]);
    assert_ne!(fence_token(&db).await, token);
    assert_eq!(rows_of_author(&db, author).await, (0, 0));
    assert_eq!(forms_logged(&db).await[0].3, "done");
    doctor_clean(&db).await;
}

/// The rows of kind 4 at `level`, each stored copy (no `FINAL`).
async fn fours_at(db: &TempDb, level: &str) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM events WHERE kind = 4 AND level = ?")
        .bind(level)
        .fetch_one()
        .await
        .unwrap()
}

/// Starts or stops the background merges of `events`, so a count of stored copies sees each copy written.
async fn merges(db: &TempDb, verb: &str) {
    db.clickhouse()
        .query(&format!("SYSTEM {verb} MERGES events"))
        .execute()
        .await
        .unwrap();
}

// Property (the review of #2192): `--to lean` writes only the copies still missing. The lean copies of 2024-12, and of
// one row of 2025-01, are there before it, as a run that stopped after that partition and in the middle of the next
// leaves them; the run then loses its room before its first partition and exits 1 with nothing written, and the
// start with room writes the 8 copies left, and once more the 4 that a stopped run left, as no call is known to cover
// them (docs/spec/flow.md#doubt): with the parts of before gone each of the 12 rows of kind 4 has one lean copy before the
// deletes, and after them the 12 lean rows are all that is left of kind 4. Merges are stopped until the copies are
// counted, so a doubled copy cannot merge away. Source of truth: docs/spec/data.md#prune ("Order of `--to`"; a step
// that runs again writes only what is missing), the fixture (3 rows of kind 4 per month), and the copies written here
// with SQL.
#[tokio::test]
async fn level_writes_only_missing_copies() {
    let (db, events) = form_setup().await;
    // Author 0, kind 4, 2025-01 (`form_events`).
    let one = &events[13];
    assert_eq!(one.kind.0, 4);
    merges(&db, "STOP").await;
    db.clickhouse()
        .query(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT kind, pubkey, created_at, id, sig, tags, '', content_len, 'lean', ins FROM events FINAL \
             WHERE kind = 4 AND (created_at >= ? AND created_at < ? OR id = unhex(?))",
        )
        .bind(month("2024-12").start_s())
        .bind(month("2025-01").start_s())
        .bind(hex::encode(one.id.0))
        .execute()
        .await
        .unwrap();
    assert_eq!(
        (fours_at(&db, "lean").await, fours_at(&db, "full").await),
        (4, 12)
    );
    let lean = kinds("4", Some(Poorer::Lean), None, Level::Lean);
    let e = prune::apply_with(
        db.store(),
        lean,
        Hooks::awaiting(0, db.refuse_inserts_under(u64::MAX / 2)),
    )
    .await
    .unwrap_err();
    assert!(matches!(e, Error::PruneNoRoom { .. }), "{e}");
    assert_eq!(e.exit_code(), 1);
    assert!(e.to_string().contains("step 0 of 3"), "{e}");
    assert_eq!(fours_at(&db, "lean").await, 4);

    db.refuse_inserts_under(1).await;
    let lost: Vec<String> = db
        .clickhouse()
        .query("SELECT DISTINCT _part FROM events WHERE kind = 4 AND level = 'lean'")
        .fetch_all()
        .await
        .unwrap();
    let copies = async {
        assert_eq!(fours_at(&db, "lean").await, 16);
        for part in lost {
            let sql = format!("ALTER TABLE events DROP PART '{part}'");
            db.clickhouse().query(&sql).execute().await.unwrap();
        }
        assert_eq!(fours_at(&db, "lean").await, 12);
        merges(&db, "START").await;
    };
    assert_eq!(
        prune::finish_running_with(db.store(), Hooks::awaiting(2, copies))
            .await
            .unwrap(),
        vec![1]
    );
    assert_eq!(
        (fours_at(&db, "lean").await, fours_at(&db, "full").await),
        (12, 0)
    );
    doctor_clean(&db).await;
}

/// The levels of the rows of kind 4 after the merge of each key (`FINAL`), with the rows at each.
async fn fours_merged(db: &TempDb) -> BTreeMap<String, usize> {
    let mut levels = BTreeMap::new();
    for b in bodies(db).await.into_iter().filter(|b| b.kind == 4) {
        *levels.entry(b.level).or_insert(0) += 1;
    }
    levels
}

// Property (the review of #2192): `--to lean` that loses its room after its copies (step 2) stops before the first
// delete of step 3 with exit 1 and names its row at step 2. Each of the 12 rows of kind 4 has one lean copy at that
// point (merges stopped, so no copy can merge away), and after the stop its full row still wins by the version rule:
// nothing was deleted. The row stays `running` and `doctor` exits 0 with the warning. A start with no room finishes
// nothing; with room it deletes the full rows: 12 lean, 0 full. Merges run again before the stop, as the deletes need
// them. Source of truth: docs/spec/data.md#prune ("Rewrites under a full disk", "Order of `--to`": the richer row wins
// until the delete), docs/spec/cli.md#exit-codes (1: not enough disk), and the fixture (3 rows of kind 4 per month).
#[tokio::test]
async fn level_stops_for_room_before_its_deletes() {
    let (db, _) = form_setup().await;
    merges(&db, "STOP").await;
    let lean = kinds("4", Some(Poorer::Lean), None, Level::Lean);
    let copied = async {
        assert_eq!(
            (fours_at(&db, "full").await, fours_at(&db, "lean").await),
            (12, 12)
        );
        merges(&db, "START").await;
        db.refuse_inserts_under(u64::MAX / 2).await;
    };
    let e = prune::apply_with(db.store(), lean, Hooks::awaiting(2, copied))
        .await
        .unwrap_err();
    assert!(matches!(e, Error::PruneNoRoom { .. }), "{e}");
    assert_eq!(e.exit_code(), 1);
    assert!(e.to_string().contains("step 2 of 3"), "{e}");
    assert_eq!(
        fours_merged(&db).await,
        BTreeMap::from([("full".to_owned(), 12)])
    );
    assert_eq!(
        forms_logged(&db)
            .await
            .iter()
            .map(|r| (r.0.as_str(), r.3.as_str(), r.4))
            .collect::<Vec<_>>(),
        [("level", "running", 2)]
    );
    let (code, doc) = doctor(&db).await;
    assert_eq!(code, 0, "{doc:?}");
    assert_eq!(
        doc.prune.map(|p| (p.what, p.step)),
        Some(("level".to_owned(), 2))
    );
    assert!(prune::finish_running(db.store()).await.unwrap().is_empty());
    assert_eq!(
        fours_merged(&db).await,
        BTreeMap::from([("full".to_owned(), 12)])
    );

    db.refuse_inserts_under(1).await;
    assert_eq!(prune::finish_running(db.store()).await.unwrap(), vec![1]);
    assert_eq!(
        (fours_at(&db, "full").await, fours_at(&db, "lean").await),
        (0, 12)
    );
    doctor_clean(&db).await;
}

// Property (the owner's test of a form that removes bodies, the #764 comment of 2026-12-15): a copy of an id that
// `--id` removed, arriving after `done`, brings its body and a sighting again: collect resumes after the pause with a
// new dedupe map, so the id is new to it. The record holds the body once, at its level with its content, one
// sighting, no `prune_keys` row, and `doctor` exits 0. The collect side, the new map after the pause, is tested in
// `crates/bigbrotr/tests/collect/pause.rs` (lane collect) for `--before`. Source of truth: that comment,
// docs/spec/collect.md#prune-pause, and the event of the fixture.
#[tokio::test]
async fn removed_id_comes_back() {
    let (db, events) = form_setup().await;
    let e = &events[7];
    confirmed(db.store(), Action::Id(e.id)).await;
    let pruned_ms: i64 = db
        .clickhouse()
        .query("SELECT toUnixTimestamp64Milli(max(updated)) FROM prune_log FINAL")
        .fetch_one()
        .await
        .unwrap();
    let relays = super::relays(&db, 1).await;
    let mut again = testkit::epoch(2);
    again.push(copy(e, relays[0], pruned_ms + 86_400_000), Seen::New);
    testkit::seal(&mut again, pruned_ms + 86_400_000, pruned_ms + 86_400_000);
    db.writer().await.commit(&again).await.unwrap();

    let id = hex::encode_upper(e.id.0);
    let back: Vec<Body> = bodies(&db)
        .await
        .into_iter()
        .filter(|b| b.id == id)
        .collect();
    assert_eq!(back.len(), 1);
    assert_eq!(
        (back[0].level.as_str(), back[0].content.as_str()),
        ("full", e.content.as_str())
    );
    let seen: u64 = db
        .clickhouse()
        .query("SELECT count() FROM sightings WHERE id = unhex(?)")
        .bind(hex::encode(e.id.0))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(seen, 1);
    assert_eq!(keys_left(&db).await, 0);
    doctor_clean(&db).await;
}
