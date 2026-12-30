//! The repair after an unclean stop of ClickHouse or the host (docs/spec/data.md#unclean-stop, steps 1 and 2): the parts
//! that a stop cut, a broken part of a derived and of a record table, and the SQL users with their grants.

use std::path::Path;
use std::time::{Duration, SystemTime};

use bigbrotr_core::nip19::Input;
use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_store::disk_sync::SYNCED;
use bigbrotr_store::locator::Locator;
use bigbrotr_store::lookup::{self, LookupError};
use bigbrotr_store::ops::doctor::broken_parts;
use bigbrotr_store::ops::rebuild as whole;
use bigbrotr_store::ops::repair;
use bigbrotr_store::ops::{Hooks, view_tables};
use bigbrotr_store::testkit::{OwnClickHouse, TempDb};

use super::compact::ROOM;
use super::doctor::break_a_part;
use super::governor::with_go_ahead;
use super::prune::canon_loader;
use super::rebuild::{actual, commit, expected, noon, ok, states};

/// The insert day of the tests: 2026-12-10.
const D: i32 = 20_797;
/// The first second of the `created_at` of the bodies of these tests: 2024-12-01.
const BASE: u64 = 1_733_011_200;

fn at(ms: i64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap())
}

/// The rows of the bodies of insert day `ins` that `tbl` lacks.
async fn missing(db: &TempDb, tbl: Locator, ins: i32) -> usize {
    let want = expected(db, tbl, &format!("ins = {ins}")).await;
    let have = actual(db, tbl).await;
    want.difference(&have).count()
}

/// Moves the ClickHouse start of the checkpoint of the job row `repair` back by `s` seconds.
async fn start_back(db: &TempDb, s: i64) {
    set_back(db, "clickhouse_start", s).await;
}

/// Sets a number of the checkpoint of the job row `repair` back by `s` seconds.
async fn set_back(db: &TempDb, key: &str, s: i64) {
    let sql = "UPDATE job SET checkpoint = jsonb_set(checkpoint, ARRAY[$1], \
                 to_jsonb((checkpoint->>$1)::bigint - $2)) WHERE name = 'repair'";
    db.postgres().execute(sql, &[&key, &s]).await.unwrap();
}

// Property: a stop of ClickHouse alone, an ordered one or a kill, loses no row that it had answered for, although it
// synced none of them: no part is broken, and each event is there at the first question.
// Source of truth: the events written here, and docs/spec/data.md#unclean-stop.
#[tokio::test]
async fn a_stop_of_clickhouse_alone_loses_nothing() {
    let own = OwnClickHouse::start(Path::new(env!("CARGO_TARGET_TMPDIR")));
    let db = TempDb::on_clickhouse(&own.url()).await;
    canon_loader(&db).await;
    for table in SYNCED {
        let sql = format!(
            "ALTER TABLE {table} MODIFY SETTING fsync_after_insert = 0, fsync_part_directory = 0"
        );
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let (now, boot) = (at(noon(D)), repair::boot_id().unwrap());
    repair::run(db.store(), &boot, None, now).await.unwrap();
    let events = synthetic_at(40, BASE);
    commit(&db, 1, &events, D).await;
    for stop in ["kill", "stop"] {
        own.docker(&[stop, own.name()]);
        own.docker(&["start", own.name()]);
        own.ready();
        // The server has another port after a start.
        let addr = own.url().trim_start_matches("http://").parse().unwrap();
        let store = db.store_through("bigbrotr", addr).await;
        for event in &events {
            let found = lookup::event(&store, &Input::Event(event.id), None, noon(D)).await;
            assert!(found.is_ok(), "{stop}: {:?}", found.err());
        }
        let check = repair::run(&store, &boot, None, now).await.unwrap();
        assert_eq!((check.cut, check.queued), (vec![], vec![]), "{stop}");
        assert_eq!(broken_parts(&store).await.unwrap(), 0, "{stop}");
    }
}

// Property: a start of the engine or of the host gives the small tables of the views, `collect_span`, `session_span` and
// `check_day`, the rows that they lost, those of the last 40 days in `check_day`, from those of `sessions` and `checks`,
// and adds nothing to the rows that are there; a check with no start since the last one does not. Each statement that
// fills them has the limits of a job (docs/spec/flow.md#jobs-limits) and reads the sessions of one month alone, or the
// checks of one day, so its memory does not grow with the record.
// Source of truth: docs/spec/data.md#collect-span, #session-span and #check-day, and the rows written here.
#[tokio::test]
async fn the_tables_of_the_views_are_whole_after_a_restart() {
    let db = TempDb::new().await;
    let (ch, now) = (db.clickhouse(), at(noon(D)));
    let run = async |sql: &str| ch.query(sql).execute().await.unwrap();
    run(
        "INSERT INTO sessions (id, relay, method, started, ended, t_from, t_to, status) VALUES \
         (1, 7, 'live', 1000, 0, 0, 0, 'open'), (2, 7, 'req', 2000, 3000, 50, 60, 'ok')",
    )
    .await;
    // of the two months after it
    run(
        "INSERT INTO sessions (id, relay, method, started, ended, t_from, t_to, status) VALUES \
         (3, 7, 'req', 3000000, 3000001, 60, 70, 'ok'), (4, 7, 'neg', 6000000, 6000001, 70, 80, 'ok')",
    )
    .await;
    run("INSERT INTO checks (type, relay, at, method) VALUES ('open', 8, 5000, 128), ('live', 9, 6000, 128), \
         ('open', 7, 9000, 1)")
    .await;
    for days in [0, 40, 41] {
        run(&format!(
            "INSERT INTO checks (type, relay, at, method, status) VALUES \
             ('read', 5, toDateTime64({}, 3, 'UTC'), 1, 'ok')",
            noon(D - days) / 1000
        ))
        .await;
    }
    let rows = async || -> Vec<(u32, i64, i64)> {
        ch.query(
            "SELECT relay, toInt64(min(first_at)), toInt64(max(last_at)) FROM collect_span \
             GROUP BY relay ORDER BY relay",
        )
        .fetch_all()
        .await
        .unwrap()
    };
    let spans = async || -> Vec<(u32, u64, u64)> {
        ch.query(
            "SELECT DISTINCT relay, s.1, s.2 FROM session_span ARRAY JOIN spans AS s ORDER BY ALL",
        )
        .fetch_all()
        .await
        .unwrap()
    };
    let days = async || -> Vec<(u32, i32, u64)> {
        let sql = "SELECT relay, toInt32(day), length(groupUniqArrayArray(runs)) FROM check_day \
                   WHERE relay = 5 GROUP BY relay, day ORDER BY day";
        ch.query(sql).fetch_all().await.unwrap()
    };
    let kept = vec![(5, D - 40, 1), (5, D, 1)];
    let mut all = kept.clone();
    all.insert(0, (5, D - 41, 1));
    assert_eq!(days().await, all);
    let whole = vec![(7, 1000, 6_000_001), (8, 5000, 5000)];
    assert_eq!(rows().await, whole);
    let covered = [(7, 50, 60), (7, 60, 70), (7, 70, 80)];
    assert_eq!(spans().await, covered);
    for (boot, lost, found) in [
        ("boot-a", true, whole.clone()),
        ("boot-a", true, Vec::new()),
        ("boot-b", true, whole.clone()),
        ("boot-c", false, whole.clone()),
    ] {
        if lost {
            run("TRUNCATE TABLE collect_span").await;
            run("TRUNCATE TABLE session_span").await;
            run("TRUNCATE TABLE check_day").await;
        }
        repair::run(db.store(), boot, None, now).await.unwrap();
        assert_eq!(rows().await, found, "{boot}");
        let covered = if found.is_empty() { &[][..] } else { &covered };
        assert_eq!(spans().await, covered, "{boot}");
        let kept = if found.is_empty() { &[][..] } else { &kept };
        assert_eq!(days().await, kept, "{boot}");
    }
    let fills: Vec<(String, u64)> = db
        .query_log(
            "SELECT Settings['workload'], written_rows FROM system.query_log WHERE type = 'QueryFinish' \
             AND current_database = ? AND startsWith(query, 'INSERT INTO session_span')",
            9,
        )
        .await;
    // three repairs, each of three months with one window
    assert_eq!(fills, vec![("jobs".to_owned(), 1); 9]);
    let fills: Vec<(String, u64, u64)> = db
        .query_log(
            "SELECT Settings['workload'] AS w, max(written_rows), sum(written_rows) FROM system.query_log \
             WHERE type = 'QueryFinish' AND current_database = ? AND startsWith(query, 'INSERT INTO check_day') GROUP BY w",
            1,
        )
        .await;
    // three repairs, each with the one row of the relay on two days, and no statement with both
    assert_eq!(fills, [("jobs".to_owned(), 1, 6)]);
}

// Property: each month of `check_day` that ended over 40 days ago goes as a whole, the month with the 40th day stays with
// all its days, a second run removes nothing, and no row of `checks` goes. Source of truth: docs/spec/data.md#check-day,
// and the days written here: D is 2026-12-10, so the 40th day before it is 2026-10-31.
#[tokio::test]
async fn check_day_drops_its_old_months() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    ch.query(
        "INSERT INTO checks (type, relay, at, method, status) SELECT 'open', 5, toDateTime64(d, 3, 'UTC'), 1, 'ok' \
         FROM values('d String', '2026-08-31 23:59:59', '2026-09-30 12:00:00', '2026-10-01 00:00:00', \
                     '2026-10-31 12:00:00', '2026-12-10 00:00:00')",
    )
    .execute()
    .await
    .unwrap();
    let days = async || -> Vec<String> {
        let sql = "SELECT toString(day) FROM check_day ORDER BY day";
        ch.query(sql).fetch_all().await.unwrap()
    };
    assert_eq!(days().await.len(), 5);
    let now = at(noon(D));
    let trim = async || view_tables::trim_check_days(db.store(), now).await.unwrap();
    assert_eq!(trim().await, 2);
    let left = ["2026-10-01", "2026-10-31", "2026-12-10"];
    assert_eq!(days().await, left);
    assert_eq!(trim().await, 0);
    assert_eq!(days().await, left);
    let rows: u64 = ch
        .query("SELECT count() FROM checks")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(rows, 5);
}

/// The names of the parts that ClickHouse set aside, by table.
async fn aside(db: &TempDb) -> Vec<(String, String)> {
    let sql = "SELECT table, name FROM system.detached_parts WHERE database = currentDatabase() ORDER BY ALL";
    db.clickhouse().query(sql).fetch_all().await.unwrap()
}

// Property: after a new start of the host, a broken part with blocks after those of the last sync is a write that nobody
// acknowledged: the check removes it, queues no rebuild, and `doctor` counts none. A part with a block that the sync
// covered stays and is a loss, of the record or of a derived table; and with the same boot of the host, or no check
// before it, each broken part is a loss, as only a stop of the host takes written data from the disk. Source of truth:
// docs/spec/data.md#unclean-stop, and the parts cut here.
#[tokio::test]
async fn a_part_that_a_stop_cut_is_removed() {
    let (now, boot) = (at(noon(D)), repair::boot_id().unwrap());
    for (checked, before, lost) in [
        (Some("after"), "another boot", true),
        (Some("after"), &*boot, true),
        (Some("between"), "another boot", false),
        (Some("between"), &*boot, true),
        (None, "", true),
    ] {
        let case = format!("{checked:?} {before}");
        let db = TempDb::new().await;
        for epoch in [1, 2] {
            // The blocks of the second epoch are above those of the check between the two.
            if checked == Some("between") && epoch == 2 {
                repair::run(
                    db.store(),
                    before,
                    Some(repair::synced(db.store()).await.unwrap()),
                    now,
                )
                .await
                .unwrap();
                for table in ["events", "tags"] {
                    let sql = format!("TRUNCATE TABLE {table}");
                    db.clickhouse().query(&sql).execute().await.unwrap();
                }
            }
            commit(&db, epoch, &synthetic_at(6, BASE + epoch), D).await;
        }
        if checked == Some("after") {
            repair::run(
                db.store(),
                before,
                Some(repair::synced(db.store()).await.unwrap()),
                now,
            )
            .await
            .unwrap();
        }
        for table in ["events", "tags"] {
            break_a_part(&db, table).await;
        }
        start_back(&db, 3).await;
        let check = repair::run(db.store(), &boot, None, now).await.unwrap();
        let rebuilds: &[&str] = if lost { &["rebuild:tags"] } else { &[] };
        assert_eq!(check.queued, rebuilds, "{case}");
        assert_eq!(
            check.cut.len(),
            if lost { 0 } else { 2 },
            "{case}: {check:?}"
        );
        assert_eq!(aside(&db).await.len(), if lost { 2 } else { 0 }, "{case}");
        assert_eq!(
            broken_parts(db.store()).await.unwrap(),
            u64::from(lost),
            "{case}"
        );
    }
}

// Property: ClickHouse reads the parts that a merge had replaced behind its start, so it can set one that the stop of the
// host cut aside after the check of that start: `doctor` counts none then, and the next tick removes it and queues no
// rebuild. After one more start on the same boot a broken part is a loss, found at any tick. Source of truth:
// docs/spec/data.md#unclean-stop, and the parts cut here.
#[tokio::test]
async fn a_part_set_aside_after_the_check_is_judged_by_the_boot() {
    let (now, boot) = (at(noon(D)), repair::boot_id().unwrap());
    let db = TempDb::new().await;
    let tick = async || repair::run(db.store(), &boot, None, now).await.unwrap();
    commit(&db, 1, &synthetic_at(6, BASE), D).await;
    let synced = repair::synced(db.store()).await.unwrap();
    repair::run(db.store(), "another boot", Some(synced), now)
        .await
        .unwrap();
    for (epoch, lost) in [(2, false), (3, true)] {
        for table in ["events", "tags"] {
            let sql = format!("TRUNCATE TABLE {table}");
            db.clickhouse().query(&sql).execute().await.unwrap();
        }
        commit(&db, epoch, &synthetic_at(6, BASE + epoch), D).await;
        start_back(&db, 3).await;
        assert_eq!(tick().await.cut, Vec::<String>::new());
        for table in ["events", "tags"] {
            break_a_part(&db, table).await;
        }
        assert_eq!(broken_parts(db.store()).await.unwrap(), u64::from(lost));
        let check = tick().await;
        let rebuilds: &[&str] = if lost { &["rebuild:tags"] } else { &[] };
        assert_eq!(check.queued, rebuilds, "{epoch}");
        assert_eq!(check.cut.len(), if lost { 0 } else { 2 }, "{check:?}");
        assert_eq!(aside(&db).await.len(), if lost { 2 } else { 0 });
        assert_eq!(tick().await.queued, Vec::<String>::new());
    }
}

// Property: a check after a start, as `census` or as `collect` (no INSERT on `collect_span`), fails on the engine's
// refusal and writes no checkpoint; the user of maintain runs it. Source of truth: the grants of the migrations, the
// engine's refusals, and `job` read here.
#[tokio::test]
async fn repair_as_the_sql_users() {
    let db = TempDb::new().await;
    commit(&db, 1, &synthetic_at(5, BASE), D).await;
    let now = at(noon(D));
    let census = db.store_as("census").await;
    let collect = db.store_as("collect").await;
    for user in [&census, &collect] {
        let refused = repair::run(user, "boot-a", None, now)
            .await
            .unwrap_err()
            .to_string();
        assert!(refused.contains("ACCESS_DENIED"), "{refused}");
    }
    let checks: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM job WHERE name = 'repair'", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(checks, 0);
    repair::run(db.store(), "boot-a", None, now).await.unwrap();
}

// Property: the engine loses a part of `id_index` while a whole rebuild of it runs, and the check after that start
// finds it. Its table lacks the rows of the part at its end, so it stays `rebuilding`; until the rebuild
// that the check queued has ended, the lost event answers "index incomplete", never "not found". Source of truth:
// docs/spec/data.md#unclean-stop (steps 1 and 2), docs/spec/code.md#maintain-jobs, the part cut here, and the event
// written here.
#[tokio::test]
async fn a_miss_waits_for_the_queued_rebuild() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let collect = db.store().collect_lock().await.unwrap();
    // Two months, so the first one is a part of the table when the second one starts.
    let lost = synthetic_at(5, BASE);
    commit(&db, 1, &lost, D).await;
    commit(&db, 2, &synthetic_at(5, BASE + 40 * 86_400), D).await;
    let now = at(noon(D));
    repair::run(db.store(), "boot-a", None, now).await.unwrap();
    let answer = async || {
        let input = Input::Event(lost[0].id);
        match lookup::event(db.store(), &input, None, noon(D)).await {
            Ok(_) => "found",
            Err(LookupError::IndexIncomplete(_)) => "incomplete",
            Err(LookupError::NotFound) => "not found",
            Err(e) => panic!("{e}"),
        }
    };
    assert_eq!(answer().await, "found");

    let breaks = async {
        let reason = break_a_part(&db, "id_index").await;
        assert!(reason.starts_with("broken"), "{reason}");
        start_back(&db, 3).await;
        let check = repair::run(db.store(), "boot-a", None, now).await.unwrap();
        assert_eq!(check.queued, ["rebuild:id_index"]);
    };
    let mut progress = |_: &whole::MonthDone| ();
    let hooks = Hooks::awaiting(whole::Step::Month(1), breaks);
    let run = whole::run_with(db.store(), Locator::IdIndex, ROOM, &mut progress, hooks);
    Box::pin(with_go_ahead(&db, &collect, run)).await.unwrap();
    assert_eq!(states(&db, Locator::IdIndex).await, ok("rebuilding"));
    assert_eq!(missing(&db, Locator::IdIndex, D).await, 5);
    let lacking = whole::lacking(db.store()).await.unwrap();
    assert_eq!(lacking, [Locator::IdIndex]);
    assert_eq!(answer().await, "incomplete");

    let run = whole::run(db.store(), Locator::IdIndex, ROOM, &mut progress);
    with_go_ahead(&db, &collect, run).await.unwrap();
    assert_eq!(states(&db, Locator::IdIndex).await, ok("ok"));
    assert_eq!(answer().await, "found");
}

/// The `job` rows whose name starts with `rebuild:`, `(name, state)`.
async fn rebuild_jobs(db: &TempDb) -> Vec<(String, String)> {
    db.postgres()
        .query(
            "SELECT name, state FROM job WHERE name LIKE 'rebuild:%' ORDER BY id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

// Property: after a start, a part of `tags` that the engine set aside as broken queues `rebuild:tags` once and leaves the
// state of `tags`, and of no other locator, `rebuilding`, as the part can hold the rows of any insert day; after the
// whole rebuild the next start finds the same part, queues nothing more and keeps the state `ok`. A broken part of
// `events` queues nothing (no rebuild gives a record row back: `doctor` and `RecordPartBroken` report it). Source of
// truth: docs/spec/data.md#unclean-stop, step 2, the reason that `system.detached_parts` gives the parts cut here, and
// the rows of `job` and `derived` read here.
#[tokio::test]
async fn broken_derived_part() {
    let db = TempDb::new().await;
    commit(&db, 1, &synthetic_at(6, BASE), D).await;
    let now = at(noon(D));
    assert_eq!(
        repair::run(db.store(), "boot-a", None, now)
            .await
            .unwrap()
            .queued,
        Vec::<String>::new()
    );
    let reason = break_a_part(&db, "tags").await;
    assert!(reason.starts_with("broken"), "{reason}");
    start_back(&db, 3).await;
    let check = repair::run(db.store(), "boot-a", None, now).await.unwrap();
    assert_eq!(check.queued, ["rebuild:tags"]);
    assert_eq!(states(&db, Locator::Tags).await, ok("rebuilding"));
    assert_eq!(states(&db, Locator::IdIndex).await, (None, None));
    let lacking = whole::lacking(db.store()).await.unwrap();
    assert_eq!(lacking, [Locator::Tags]);
    let collect = db.store().collect_lock().await.unwrap();
    let mut progress = |_: &whole::MonthDone| ();
    let run = whole::run(db.store(), Locator::Tags, ROOM, &mut progress);
    with_go_ahead(&db, &collect, run).await.unwrap();
    start_back(&db, 3).await;
    assert_eq!(
        repair::run(db.store(), "boot-a", None, now)
            .await
            .unwrap()
            .queued,
        Vec::<String>::new()
    );
    let reason = break_a_part(&db, "events").await;
    assert!(reason.starts_with("broken"), "{reason}");
    start_back(&db, 3).await;
    let check = repair::run(db.store(), "boot-a", None, now).await.unwrap();
    assert_eq!(check.queued, Vec::<String>::new());
    assert_eq!(
        rebuild_jobs(&db).await,
        [("rebuild:tags".to_owned(), "done".to_owned())]
    );
    assert_eq!(states(&db, Locator::Tags).await, ok("ok"));
}

// Property (#2744): after a start, a broken part of a statistics table queues its rebuild and leaves its state
// `rebuilding` in both engines, with the last day that it had, by which its rebuild copies the rows of a removed month;
// the row of another table stays, and a table with no row gets none. That of a table that a step fills queues nothing:
// the next step makes it new; nor does that of `derived_state`, which no job rebuilds. Source of truth:
// docs/spec/data.md#unclean-stop, step 2, the rows written here.
#[tokio::test]
async fn broken_statistics_part() {
    let db = TempDb::new().await;
    commit(&db, 1, &synthetic_at(6, BASE), D).await;
    let now = at(noon(D));
    db.postgres()
        .batch_execute(
            "INSERT INTO derived (tbl, done_ins, epoch, canon_removed, kept_months, state, updated) VALUES \
             ('kind_day', 20000, 3, 2, '{202401}', 'ok', now()), ('relay_day', 20000, 3, NULL, '{}', 'ok', now())",
        )
        .await
        .unwrap();
    for sql in [
        "INSERT INTO kind_day (day, kind, ins, n) VALUES ('2026-12-01', 1, 20000, 1)",
        "INSERT INTO author_day (day, pk8) VALUES ('2026-12-01', 'abcdefgh')",
        "CREATE TABLE relay_day_next AS relay_day",
        "INSERT INTO relay_day_next (relay, day, ins, n) VALUES (1, '2026-12-01', 20000, 1)",
        "INSERT INTO derived_state (tbl, done_ins, state) VALUES ('relay_day', 20000, 'ok')",
    ] {
        db.clickhouse().query(sql).execute().await.unwrap();
    }
    repair::run(db.store(), "boot-a", None, now).await.unwrap();
    for table in ["kind_day", "author_day", "relay_day_next", "derived_state"] {
        let reason = break_a_part(&db, table).await;
        assert!(reason.starts_with("broken"), "{table}: {reason}");
    }
    start_back(&db, 3).await;
    let check = repair::run(db.store(), "boot-a", None, now).await.unwrap();
    assert_eq!(check.queued, ["rebuild:author_day", "rebuild:kind_day"]);
    let sql = "SELECT concat_ws(' ', tbl, done_ins, epoch, canon_removed, kept_months, state) FROM derived ORDER BY tbl";
    let held = db.postgres().query(sql, &[]).await.unwrap();
    let held: Vec<String> = held.iter().map(|r| r.get(0)).collect();
    let row = "20000 3 2 {202401} rebuilding";
    assert_eq!(
        held,
        [
            format!("kind_day {row}"),
            "relay_day 20000 3 {} ok".to_owned()
        ]
    );
    let sql = "SELECT concat(toString(tbl), ' ', toString(done_ins), ' ', toString(state)) FROM derived_state FINAL";
    let copied: Vec<String> = db.clickhouse().query(sql).fetch_all().await.unwrap();
    assert_eq!(copied, ["kind_day 20000 rebuilding"]);
}

// Property: a run of the ranking that lost a part, in one table or in both, loses its keys and its follows whole and is
// named once; its row in `rank_runs` and the other run stay, and no rebuild is queued, as none makes them. The next start
// meets the same broken parts and does nothing. Source of truth: docs/spec/data.md#unclean-stop, step 2, the rows
// written here.
#[tokio::test]
async fn broken_part_of_a_run() {
    let db = TempDb::new().await;
    let now = at(noon(D));
    repair::run(db.store(), "boot-a", None, now).await.unwrap();
    for run in [1, 2, 3] {
        super::backup::ranking_run(&db, run, true).await;
        let edge = format!("INSERT INTO rank_edges VALUES ({run}, 0, 1)");
        db.clickhouse().query(&edge).execute().await.unwrap();
    }
    let runs = async |table: &str| -> Vec<u32> {
        let sql = format!("SELECT DISTINCT run FROM {table} ORDER BY run");
        db.clickhouse().query(&sql).fetch_all().await.unwrap()
    };
    let check = async || {
        start_back(&db, 3).await;
        let check = repair::run(db.store(), "boot-a", None, now).await.unwrap();
        assert_eq!(check.queued, Vec::<String>::new());
        check.runs.into_iter().collect::<Vec<String>>()
    };
    // The first part by name: that of the first run that is left.
    for (tables, lost, left) in [
        (&["rank", "rank_edges"][..], "1", vec![2, 3]),
        (&["rank_edges"], "2", vec![3]),
    ] {
        for table in tables {
            let reason = break_a_part(&db, table).await;
            assert!(reason.starts_with("broken"), "{table}: {reason}");
        }
        assert_eq!(check().await, [lost]);
        assert_eq!(
            [runs("rank").await, runs("rank_edges").await],
            [left.clone(), left]
        );
    }
    assert_eq!(check().await, Vec::<String>::new());
    assert_eq!(runs("rank_runs").await, [1, 2, 3]);
    assert_eq!(runs("rank").await, [3]);
}
