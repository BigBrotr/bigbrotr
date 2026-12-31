//! `prune_stats` (docs/spec/data.md#prune-stats): the copy that a removal of whole months makes of their statistics
//! rows. The rows are random values of every column type, and typed hashes of the engine compare them.

use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::governor::{Bulk, Disk};
use bigbrotr_store::ops::prune::statistics::{
    By, Copied, Kept, Of, TABLES, back, beside, copies, forget, lacking,
};
use bigbrotr_store::pg::rows::derived::{self, Derived, State};
use bigbrotr_store::pg::rows::governor;

use super::super::clean_stop;
use super::super::governor::at_guard;
use super::*;

/// The last insert day of the tables of this module, above every insert day of `rows`.
const DONE: i32 = 70;

/// The insert day of now: a table that holds it lacks none that has ended, also when the test runs over midnight.
fn today() -> i32 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    i32::try_from(now.as_secs() / 86_400).unwrap()
}

/// 40 rows of `table` in 2024-11 and 20 in 2025-01, of the insert days 60 to 65 where a row has one, all other columns
/// random. A key can repeat, so a reader sees fewer rows. All of them count.
async fn rows(db: &TempDb, table: &Kept) {
    let columns: Vec<(String, String)> = db
        .clickhouse()
        .query(
            "SELECT name, type FROM system.columns WHERE database = currentDatabase() AND table = ? \
             AND default_kind NOT IN ('ALIAS', 'MATERIALIZED') ORDER BY position",
        )
        .bind(table.table)
        .fetch_all()
        .await
        .unwrap();
    let has_ins = columns.iter().any(|(name, _)| name == "ins");
    assert_eq!(table.by == By::RowOfDay, has_ins, "{}", table.table);
    let is = |name: &str| table.month.contains(&format!("({name} <")) || table.month == name;
    let values: Vec<String> = columns
        .iter()
        .map(|(name, of)| match (name.as_str(), of.as_str()) {
            // Of `zap_invoice`: the insert day, `created_at` and the id of a receipt.
            ("first", _) => {
                "(toUInt16(60 + number % 6), if(number < 40, 1730937600, 1736208000) + number, r.first.3)"
                    .to_owned()
            }
            ("ins", _) => "toUInt16(60 + number % 6)".to_owned(),
            // Of `write_relay_span`: `created_at` of a list.
            ("t_from", _) if table.month.contains("t_from") => {
                "toUInt64(if(number < 40, 1730937600, 1736208000) + number)".to_owned()
            }
            ("day", _) => {
                "if(number < 40, toDate('2024-11-07'), toDate('2025-01-07')) + number % 3"
                    .to_owned()
            }
            (name, "Date") if is(name) => {
                "if(number < 40, toDate('2024-11-01'), toDate('2025-01-01'))".to_owned()
            }
            (name, _) if is(name) => "if(number < 40, 202411, 202501)".to_owned(),
            (name, _) => format!("r.{name}"),
        })
        .collect();
    let of: Vec<String> = columns
        .iter()
        .map(|(name, of)| format!("`{name}` {of}"))
        .collect();
    db.clickhouse()
        .query(&format!(
            "INSERT INTO {table} SELECT {} FROM (SELECT *, rowNumberInAllBlocks() AS number \
             FROM generateRandom('{}', 7, 12, 3) LIMIT 60) AS r",
            values.join(", "),
            of.join(", ").replace('\'', "\\'"),
            table = table.table,
        ))
        .execute()
        .await
        .unwrap();
    if table.by == By::Named {
        let all = format!(
            "INSERT INTO counted (table, state, at, day, fills, rows) \
             SELECT '{table}', 'stands', now64(3), toDate(1), groupUniqArray(fill), count() FROM {table}",
            table = table.table,
        );
        db.clickhouse().query(&all).execute().await.unwrap();
    }
}

/// How many rows of `from`, a table with the columns of `table`, are of `month`, and a hash of all their values.
async fn hash(db: &TempDb, table: &Kept, from: &str, month: u32) -> (u64, u64) {
    db.clickhouse()
        .query(&format!(
            "SELECT count(), sum(cityHash64(*)) FROM {from} WHERE {} = {month} SETTINGS final = 1",
            table.month
        ))
        .fetch_one()
        .await
        .unwrap()
}

async fn built(db: &TempDb, table: &str, done_ins: i32, canon: i32) {
    stands(db, table, State::Ok, done_ins, canon).await;
}

async fn stands(db: &TempDb, table: &str, state: State, done_ins: i32, canon: i32) {
    let row = Derived {
        tbl: table.to_owned(),
        done_ins,
        epoch: 1,
        canon,
        canon_removed: None,
        kept_months: Vec::new(),
        moved_months: Vec::new(),
        rolled: 0,
        state,
        updated: SystemTime::now(),
    };
    derived::put(db.postgres(), &row).await.unwrap();
}

/// The copies of `table` that a backup would hold, by month.
async fn of(db: &TempDb, table: &str) -> Vec<Copied> {
    copies(db.store(), table).await.unwrap()
}

// Property: `keep` of 2024-11 copies the rows of that month of each statistics table, and of no other month, into
// `prune_stats`. Put into an empty table they are the same values, for every column type and every byte. A copy counts
// up to the last day of its table, by the relay map of the table. A table that is not built has none. Nothing changes in
// the statistics tables. Source of truth: the random rows of `rows` and `cityHash64` of the typed columns.
#[tokio::test]
async fn a_month_goes_into_the_record() {
    let (db, _, _) = setup().await;
    let not_built = "relay_lag";
    let mut before = Vec::new();
    for table in &TABLES {
        rows(&db, table).await;
        let done = if table.table == not_built { 0 } else { DONE };
        built(&db, table.table, done, 3).await;
        let of_month = hash(&db, table, table.table, 202_411).await;
        assert!(of_month.0 > 0, "{}", table.table);
        before.push((of_month, hash(&db, table, table.table, 202_501).await));
    }

    prune::keep(db.store(), month("2024-11")).await.unwrap();
    for (table, before) in TABLES.iter().zip(&before) {
        let name = table.table;
        let live = (
            hash(&db, table, name, 202_411).await,
            hash(&db, table, name, 202_501).await,
        );
        assert_eq!(live, *before, "{name}");
        let copied = of(&db, name).await;
        if name == not_built {
            assert_eq!(copied, [], "{name}");
            continue;
        }
        let [copy] = copied[..] else {
            panic!("{name}: {copied:?}")
        };
        let (rows, _) = before.0;
        assert_eq!(
            (copy.month, i32::from(copy.done), copy.canon, copy.rows),
            (202_411, DONE, 3, rows),
            "{name}"
        );
        let run = async |sql: String| db.clickhouse().query(&sql).execute().await.unwrap();
        run(format!("CREATE TABLE put_back AS {name}")).await;
        run(back(db.store(), name, "put_back", &copied).await.unwrap()).await;
        assert_eq!(
            hash(&db, table, "put_back", 202_411).await,
            before.0,
            "{name}"
        );
        assert_eq!(hash(&db, table, "put_back", 202_501).await.0, 0, "{name}");
        run("DROP TABLE put_back SYNC".to_owned()).await;
    }
}

// Property: a second removal of a month, after events of it came again, copies its rows as they are then and leaves no
// row of the first copy. A table that lost its rows since, all of them or a part of them, keeps the first one, and the prune
// names it, as one that no job made yet. `prune --provenance` copies the tables that count sightings and no other. `prune
// --before` copies each month apart, also the time before 2020. Source of truth: docs/spec/data.md#prune-stats, the rows
// written here.
#[tokio::test]
async fn the_newest_copy_counts() {
    let (db, _, relays) = setup().await;
    let done = today();
    for table in &TABLES {
        rows(&db, table).await;
        built(&db, table.table, done, 3).await;
    }
    let made = async |of: Of| {
        let mut months = BTreeSet::new();
        for table in TABLES.iter().filter(|t| t.of == of) {
            months.insert(copies(db.store(), table.table).await.unwrap().len());
        }
        months.into_iter().collect::<Vec<_>>()
    };
    let gone = Action::Provenance {
        month: month("2024-12"),
        since: History::LiveOnly,
        sightings: None,
    };
    let doc = prune::apply(db.store(), gone, Some("2024-12"), false)
        .await
        .unwrap();
    assert!(doc.not_counted_by.is_empty(), "{:?}", doc.not_counted_by);
    assert_eq!(
        (
            made(Of::Events).await,
            made(Of::Sightings).await,
            made(Of::Samples).await
        ),
        (vec![0], vec![1], vec![0])
    );

    let sql = async |sql: &str| db.clickhouse().query(sql).execute().await.unwrap();
    let next = u16::try_from(done + 1).unwrap();
    sql(&format!(
        "INSERT INTO kind_day VALUES ('2024-11-20', 1, {next}, 0, 0, 5), ('1999-01-01', 1, 66, 2, 9, 0)"
    ))
    .await;
    sql("TRUNCATE TABLE relay_day").await;
    built(&db, "relay_day", 0, 3).await;
    sql("ALTER TABLE seen_day DELETE WHERE ins > 60 SETTINGS mutations_sync = 1").await;
    stands(&db, "seen_day", State::Rebuilding, done, 3).await;
    db.postgres()
        .execute("DELETE FROM derived WHERE tbl = 'facet_day'", &[])
        .await
        .unwrap();
    let first = (of(&db, "relay_day").await, of(&db, "seen_day").await);
    let old = synthetic_at(1, 1_000).remove(0);
    let mut writer = db.writer().await;
    let mut again = testkit::epoch(3);
    again.push(copy(&old, relays[0], W_MS), Seen::New);
    testkit::seal(&mut again, SEAL_MS + 60_000, W_MS + 60_000);
    writer.commit(&again).await.unwrap();
    clean_stop(&db).await;
    let doc = prune::before(
        db.store(),
        month("2024-12"),
        History::LiveOnly,
        Some("2024-12"),
        false,
    )
    .await
    .unwrap();
    assert_eq!(doc.not_counted_by, ["relay_day", "seen_day", "facet_day"]);
    let kinds: Vec<(u32, u16)> = (of(&db, "kind_day").await.iter())
        .map(|copy| (copy.month, copy.done))
        .collect();
    // The rows of the next day are in place, and the checkpoint does not name it yet.
    assert_eq!(kinds, [(0, next - 1), (202_411, next)]);
    let kept = (of(&db, "relay_day").await, of(&db, "seen_day").await);
    assert_eq!(kept, first);
    let copies_of = async |table: &str| -> u64 {
        db.clickhouse()
            .query("SELECT uniqExact(at) FROM prune_stats WHERE tbl = ? AND month = 202411")
            .bind(table)
            .fetch_one()
            .await
            .unwrap()
    };
    for table in ["seen_day", "relay_day", "kind_day"] {
        assert_eq!(copies_of(table).await, 1, "{table}");
    }
    assert_eq!(doctor(&db).await.0, 0);
}

// Property: a removal names a table of the day job that lacks an insert day which has ended, of which it takes rows that the
// table then never counts. Not one that holds each such day, nor one of the monthly job, whose last run is always older. The
// plan says it before the removal. Source of truth: the days written here beside the clock.
#[tokio::test]
async fn names_a_table_that_is_behind() {
    let (db, _, _) = setup().await;
    let named = async |dry_run: bool| {
        let (store, until) = (db.store(), month("2024-12"));
        let confirm = (!dry_run).then_some("2024-12");
        let doc = prune::before(store, until, History::LiveOnly, confirm, dry_run).await;
        doc.unwrap().not_counted_by
    };
    for table in &TABLES {
        let done = if table.by == By::Month { DONE } else { today() };
        built(&db, table.table, done, 3).await;
    }
    assert_eq!(named(true).await, [""; 0]);
    built(&db, "relay_day", today() - 2, 3).await;
    assert_eq!(named(true).await, ["relay_day"]);
    assert_eq!(named(false).await, ["relay_day"]);
}

// Property: the counts of zap receipts and their invoices are copied together. While one of the three tables is not built a
// removal copies none of them and names all three, and while one waits for its rebuild each keeps the copy that it has:
// counts whose invoices are not known would count a later receipt again. Source of truth:
// docs/spec/data.md#prune-stats, the rows written here.
#[tokio::test]
async fn the_zap_tables_are_copied_together() {
    const ZAPS: [&str; 3] = ["zap_invoice", "zap_month", "zap_signer_month"];
    let (db, _, relays) = setup().await;
    for name in ZAPS {
        rows(&db, TABLES.iter().find(|t| t.table == name).unwrap()).await;
        built(&db, name, today(), 3).await;
    }
    let copied = async || -> Vec<Vec<Copied>> {
        let mut all = Vec::new();
        for name in ZAPS {
            all.push(of(&db, name).await);
        }
        all
    };
    let named = async |sql: &str| -> Vec<&str> {
        db.postgres().batch_execute(sql).await.unwrap();
        let mut lacking = lacking(db.store(), SystemTime::now()).await.unwrap();
        lacking.retain(|name| ZAPS.contains(name));
        lacking
    };
    let none: [&str; 0] = [];
    assert_eq!(named("SELECT 1").await, none);
    assert_eq!(
        named("UPDATE derived SET done_ins = 0, state = 'rebuilding' WHERE tbl = 'zap_invoice'")
            .await,
        ZAPS
    );
    prune::keep(db.store(), month("2024-11")).await.unwrap();
    assert_eq!(copied().await, [const { Vec::new() }; 3]);

    // An event of the month, so that the next removal takes the month again.
    let comes_again = async |n: u64| {
        let e =
            &synthetic_at(3, month("2024-11").start_s() + 50_000)[usize::try_from(n).unwrap() - 2];
        let mut writer = db.writer().await;
        commit(&mut writer, n, &[(e, relays[0], Seen::New)]).await;
        clean_stop(&db).await;
    };
    comes_again(2).await;
    let again = format!(
        "UPDATE derived SET done_ins = {}, state = 'ok' WHERE tbl = 'zap_invoice'",
        today()
    );
    assert_eq!(named(&again).await, none);
    prune::keep(db.store(), month("2024-11")).await.unwrap();
    let first = copied().await;
    assert!(first.iter().all(|of| of.len() == 1), "{first:?}");
    assert_eq!(
        named("UPDATE derived SET state = 'failed' WHERE tbl = 'zap_signer_month'").await,
        ZAPS
    );
    comes_again(3).await;
    let doc = prune::keep(db.store(), month("2024-11")).await.unwrap();
    assert_eq!(doc.id, Some(3));
    assert_eq!(copied().await, first);
}

// Property (race): a month that a removal takes while a backup copies the record leaves that backup, which then holds its
// row of `prune_log` and the copy of its statistics, so a restore of it loses none. Source of truth: `keep` of 2024-11 at a
// point of the run that the test holds, the rows of `prune_stats` after it, and ClickHouse's RESTORE of the two pieces.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_backup_beside_a_removal_holds_the_copy() {
    use super::super::backup::{clean, manifest, plan, restored_of, start, target};
    use bigbrotr_store::ops::backup::{Point, run_with};

    let (db, _, _) = setup().await;
    let kind_day = TABLES.iter().find(|t| t.table == "kind_day").unwrap();
    rows(&db, kind_day).await;
    built(&db, "kind_day", DONE, 3).await;
    let target = target(&db).await;
    let other = another_store(&db).await;
    let removal = Hooks::awaiting(Point::Listed("sightings"), async {
        prune::keep(db.store(), month("2024-11")).await.unwrap();
    });
    let doc = run_with(&other, &target, plan(start()), removal)
        .await
        .unwrap();
    let backup = manifest(&target, &doc.id).await;
    let of = |table: &str| -> Vec<(&str, &str)> {
        (backup.tables.iter())
            .filter(|t| t.table == table)
            .map(|t| (t.partition.as_str(), t.piece.as_str()))
            .collect()
    };
    assert!(of("events").iter().all(|(month, _)| *month != "202411"));
    let [("all", log)] = of("prune_log")[..] else {
        panic!("{backup:?}")
    };
    assert!(restored_of(&db, "prune_log", log, "r_log").await > 0);
    let [("202411", copy)] = of("prune_stats")[..] else {
        panic!("{:?}", of("prune_stats"))
    };
    let sql = "SELECT count() FROM prune_stats";
    let copied: u64 = db.clickhouse().query(sql).fetch_one().await.unwrap();
    assert!(copied > 1);
    assert_eq!(
        restored_of(&db, "prune_stats", copy, "r_stats").await,
        copied
    );
    clean(&target).await;
}

/// The lock of the day job, as `crates/jobs` takes it.
const DAY_PASS: &str = "SELECT pg_advisory_lock(hashtext('day_pass')::bigint)";
const DAY_JOB: &str = "SELECT pg_advisory_lock(hashtext('day_job')::bigint)";
const DAY_DONE: &str = "SELECT pg_advisory_unlock(hashtext('day_pass')::bigint)";

/// The insert day 80 of the day job: a row of 2024-11 in `kind_day`, then its checkpoint; and a run of 2024-11 in `overlap`
/// up to the same day as the last one, with twice its rows.
async fn a_day_ends(db: &TempDb) {
    let sql = async |sql: &str| db.clickhouse().query(sql).execute().await.unwrap();
    sql("INSERT INTO kind_day VALUES ('2024-11-20', 1, 80, 0, 0, 5)").await;
    built(db, "kind_day", 80, 3).await;
    sql("INSERT INTO overlap SELECT * FROM overlap WHERE month = 202411").await;
    built(db, "overlap", DONE, 3).await;
}

/// The last day of the copy of 2024-11 of `kind_day`, and the rows of the one of `overlap`.
async fn copied(db: &TempDb) -> (u16, u64) {
    let (kinds, overlap) = (of(db, "kind_day").await, of(db, "overlap").await);
    let ([kinds], [overlap]) = (&kinds[..], &overlap[..]) else {
        panic!("{kinds:?} {overlap:?}")
    };
    (kinds.done, overlap.rows)
}

/// A record with the rows of the two tables of `a_day_ends`.
async fn with_two_tables() -> TempDb {
    let (db, _, _) = setup().await;
    for name in ["kind_day", "overlap"] {
        rows(&db, TABLES.iter().find(|t| t.table == name).unwrap()).await;
        built(&db, name, DONE, 3).await;
    }
    db
}

// Property (race): a day of the statistics that ends between the copy of a month and its drop is in the copy, with no lock
// that holds the day back, as under a disk guard. Source of truth: docs/spec/data.md#prune-stats, the rows of `a_day_ends`
// at a point of the run that the test holds.
#[tokio::test]
async fn a_day_that_ends_before_the_drop_is_in_the_copy() {
    let db = with_two_tables().await;
    let at = Hooks::awaiting(0, a_day_ends(&db));
    prune::keep_with(db.store(), month("2024-11"), at)
        .await
        .unwrap();
    assert_eq!(copied(&db).await, (80, 80));
}

// Property: so is a day that ends while a removal stands still, stopped after its row, until the next start finishes it,
// which takes nothing while a day is counted, or a table rebuilt, in another process. Source of truth: as above, and the
// lock that this test holds.
#[tokio::test]
async fn a_removal_finished_later_copies_again() {
    let db = with_two_tables().await;
    prune::keep_with(db.store(), month("2024-11"), Hooks::killed(0))
        .await
        .unwrap();
    assert_eq!(copied(&db).await, (70, 40));
    db.postgres().execute(DAY_PASS, &[]).await.unwrap();
    let none: [u64; 0] = [];
    assert_eq!(prune::finish_running(db.store()).await.unwrap(), none);
    assert_eq!(copied(&db).await, (70, 40));
    a_day_ends(&db).await;
    db.postgres().execute(DAY_DONE, &[]).await.unwrap();
    assert_eq!(prune::finish_running(db.store()).await.unwrap(), [1]);
    assert_eq!(copied(&db).await, (80, 80));
}

// Property (race, restricted): `prune --before` waits for the lock of the day job, which a rebuild holds too, before it
// copies or writes anything: the day that ended meanwhile is in the copy. Source of truth: docs/spec/data.md#prune-stats,
// `pg_locks`, and the rows of `a_day_ends`.
#[tokio::test]
async fn a_prune_waits_for_the_day_job() {
    const WAITS: &str = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
                         AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
    let db = with_two_tables().await;
    db.postgres().execute(DAY_PASS, &[]).await.unwrap();
    let store = another_store(&db).await;
    let mut run = tokio::spawn(async move { prune_m(&store).await });
    let waits = within("the prune waits for the lock", async {
        while db
            .postgres()
            .query_one(WAITS, &[])
            .await
            .unwrap()
            .get::<_, i64>(0)
            == 0
        {}
    });
    tokio::select! {
        () = waits => {}
        ended = &mut run => panic!("the prune ended beside a day of the day job: {ended:?}"),
    }
    assert!(log(&db).await.is_empty());
    assert_eq!(of(&db, "kind_day").await, []);
    a_day_ends(&db).await;
    db.postgres().execute(DAY_DONE, &[]).await.unwrap();
    let doc = within("the prune ends after the day", run).await.unwrap();
    assert_eq!(doc.unwrap().id, Some(1));
    assert_eq!(copied(&db).await, (80, 80));
}

// Property (race): a prune looks at the schema under its lock, which `migrate` takes too, so one that began before
// `migrate` of another build made the statistics new removes nothing: it would copy a table that waits for its count.
// Source of truth: the mark that such a `migrate` leaves (docs/spec/data.md#statistics-file), written here by hand.
#[tokio::test]
async fn a_prune_beside_another_build_removes_nothing() {
    let db = with_two_tables().await;
    let sql = "ALTER TABLE kind_day MODIFY COMMENT 'statistics.sql of another build'";
    db.clickhouse().query(sql).execute().await.unwrap();
    let e = prune_m(db.store()).await.unwrap_err();
    assert!(matches!(e, Error::Behind { .. }), "{e}");
    assert!(log(&db).await.is_empty());
    assert_eq!(of(&db, "kind_day").await, []);
}

// Property (restricted: a full disk): `prune --before` does not wait for a holder of that lock that stands still until a
// removal frees space: the day job while the governor says `stop`, and a rebuild, which has no lock `day_job`, past the
// history guard. Source of truth: docs/spec/flow.md#disk ("The guards must not block the way out").
#[tokio::test]
async fn a_prune_on_a_full_disk_waits_for_no_one_that_stands_still() {
    for is_day in [true, false] {
        let db = with_two_tables().await;
        db.postgres().execute(DAY_PASS, &[]).await.unwrap();
        let free = bigbrotr_store::disk::volume(db.store()).await.unwrap().free;
        let refuse = if is_day {
            db.postgres().execute(DAY_JOB, &[]).await.unwrap();
            // The tick that the day reads.
            let stop = at_guard(Disk::Collection, Bulk::Stop);
            governor::upsert(db.postgres(), &stop).await.unwrap();
            u64::MAX / 2
        } else {
            free / 3 * 2
        };
        db.refuse_inserts_under(refuse).await;
        let doc = within("a prune under a disk guard", prune_m(db.store())).await;
        assert_eq!(doc.unwrap().id, Some(1));
        assert_eq!(copied(&db).await, (70, 40));
    }
}

// Property (race): beside a day that has both locks a removal has no right unless the last tick of the governor says `stop`:
// with each other word the day goes on, and with no tick in the last 30 s nobody knows, so the removal waits. So it does
// after the tick of a prune, whose engine refusal can be above the value that the day goes by. Source of truth:
// docs/spec/data.md#prune-stats, the rows of `governor` written here.
#[tokio::test]
async fn a_removal_waits_for_a_day_that_no_tick_stops() {
    let (db, _) = form_setup().await;
    for lock in [DAY_PASS, DAY_JOB] {
        db.postgres().execute(lock, &[]).await.unwrap();
    }
    let refuse = u64::MAX / 2;
    db.refuse_inserts_under(refuse).await;
    let goes = async || {
        let min = DiskFreeMin::Bytes(refuse);
        beside(db.store(), min).await.unwrap().is_some()
    };
    assert!(!goes().await, "no tick");
    for (bulk, age_s, may) in [
        (Bulk::Stop, 31, false),
        (Bulk::Pause, 0, false),
        (Bulk::Stop, 0, true),
        (Bulk::Days, 0, false),
    ] {
        let mut tick = at_guard(Disk::Collection, bulk);
        tick.at -= Duration::from_secs(age_s);
        governor::upsert(db.postgres(), &tick).await.unwrap();
        assert_eq!(goes().await, may, "{bulk:?} of {age_s} s ago");
    }
    let lean = kinds("4", Some(Poorer::Lean), None, Level::Lean);
    let refused = prune::apply(db.store(), lean, None, true).await;
    assert!(matches!(refused, Err(Error::PruneNoRoom { .. })));
    let row = governor::read(db.postgres()).await.unwrap().unwrap();
    assert_eq!(row.bulk, Bulk::Stop);
    assert!(!goes().await, "the prune ticks by its own guard");
}

// Property: the copies that a person has forgotten (`rebuild --drop-removed`) are off the disk, not hidden in it, and those
// of the other tables stay. Source of truth: the rows of the parts, read without the mask of the engine.
#[tokio::test]
async fn a_forgotten_copy_is_off_the_disk() {
    let db = with_two_tables().await;
    prune::keep(db.store(), month("2024-11")).await.unwrap();
    // One part with both copies, so none goes with its whole part, and no merge comes that could take it out.
    let merge = "OPTIMIZE TABLE prune_stats PARTITION ID '202411' FINAL";
    db.clickhouse().query(merge).execute().await.unwrap();
    let left = async || -> Vec<(String, u64)> {
        let sql = "SELECT toString(tbl), count() FROM prune_stats GROUP BY tbl ORDER BY tbl SETTINGS apply_deleted_mask = 0";
        db.clickhouse().query(sql).fetch_all().await.unwrap()
    };
    let before = left().await;
    assert_eq!(before.len(), 2, "{before:?}");
    forget(db.store(), "kind_day", &[202_411]).await.unwrap();
    assert_eq!(left().await, before[1..]);
}
