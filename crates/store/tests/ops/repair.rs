//! The repair after an unclean stop of ClickHouse or the host (docs/spec/data.md#unclean-stop, steps 1 and 2) and the
//! rebuild of the marked insert days of the locators (docs/spec/data.md#locators): the parts that a stop cut, each marked
//! day equal to a build from `events` written here, a skip of the chain in the middle of the rebuild, a kill of the role
//! and a stop of ClickHouse in the middle, a broken part of a derived and of a record table, and the SQL users with
//! their grants.

use std::path::Path;
use std::time::{Duration, SystemTime};

use bigbrotr_core::nip19::Input;
use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_store::disk_sync::SYNCED;
use bigbrotr_store::governor::{Bulk, Disk};
use bigbrotr_store::lookup::{self, LookupError};
use bigbrotr_store::ops::doctor::broken_parts;
use bigbrotr_store::ops::merged::{HOLD, Synced};
use bigbrotr_store::ops::prune::Poorer;
use bigbrotr_store::ops::rebuild as whole;
use bigbrotr_store::ops::repair::{self, Blocks, DayStep};
use bigbrotr_store::ops::{Hooks, LOCATORS, view_tables};
use bigbrotr_store::pg::rows::marked_day::{self, Locator};
use bigbrotr_store::pg::rows::open_epoch::{self, BodyWriter};
use bigbrotr_store::testkit::{OwnClickHouse, TempDb};
use tokio::sync::oneshot;

use super::compact::ROOM;
use super::doctor::{break_a_part, waiting, within};
use super::governor::{Held, with_go_ahead};
use super::prune::canon_loader;
use super::rebuild::{Mortal, actual, commit, expected, noon, ok, states};

/// The insert day of the tests: 2026-12-10.
const D: i32 = 20_797;
/// The first second of the `created_at` of the bodies of these tests: 2024-12-01.
const BASE: u64 = 1_733_011_200;

fn at(ms: i64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap())
}

async fn synced(db: &TempDb) -> Blocks {
    let (ch, disk) = (db.store().clickhouse(), db.store().disk());
    repair::synced(ch, disk).await.unwrap()
}

/// The open marks, `(table, day)`.
async fn marks(db: &TempDb) -> Vec<(Locator, i32)> {
    marked_day::list(db.postgres())
        .await
        .unwrap()
        .into_iter()
        .map(|m| (m.tbl, m.ins))
        .collect()
}

async fn mark(db: &TempDb, tbl: Locator, ins: i32) {
    marked_day::mark(db.postgres(), tbl, ins, SystemTime::now())
        .await
        .unwrap();
}

/// The rows of the bodies of insert day `ins` that `tbl` lacks.
async fn missing(db: &TempDb, tbl: Locator, ins: i32) -> usize {
    let want = expected(db, tbl, &format!("ins = {ins}")).await;
    let have = actual(db, tbl).await;
    want.difference(&have).count()
}

/// Takes out of `tbl` (a locator keyed by `id8`) the rows of the bodies of insert day `ins`, as a power loss drops the
/// newest parts.
async fn remove(db: &TempDb, tbl: Locator, ins: i32) {
    let ch = db.clickhouse();
    let ids: Vec<String> = ch
        .query("SELECT hex(left(id, 8)) FROM events WHERE ins = ?")
        .bind(ins)
        .fetch_all()
        .await
        .unwrap();
    ch.query(&format!(
        "ALTER TABLE {} DELETE WHERE has(?, hex(id8)) SETTINGS mutations_sync = 2",
        tbl.as_str()
    ))
    .bind(&ids)
    .execute()
    .await
    .unwrap();
    assert_eq!(missing(db, tbl, ins).await, ids.len(), "{tbl:?}");
}

/// Moves the ClickHouse start of the checkpoint of the job row `repair` back by `s` seconds.
async fn start_back(db: &TempDb, s: i64) {
    set_back(db, "clickhouse_start", s).await;
}

pub(crate) async fn clear_marks(db: &TempDb) {
    db.postgres()
        .execute("DELETE FROM marked_day", &[])
        .await
        .unwrap();
}

/// Sets a number of the checkpoint of the job row `repair` back by `s` seconds.
async fn set_back(db: &TempDb, key: &str, s: i64) {
    let sql = "UPDATE job SET checkpoint = jsonb_set(checkpoint, ARRAY[$1], \
                 to_jsonb((checkpoint->>$1)::bigint - $2)) WHERE name = 'repair'";
    db.postgres().execute(sql, &[&key, &s]).await.unwrap();
}

// Property: a new start of ClickHouse on the boot of the last check marks no day of a locator. A new boot of the host, or
// of the kernel under a ClickHouse that runs on another host, marks the last 24 h of each locator where ClickHouse syncs
// each insert, for it syncs none into a locator; and none where one call covers them, as the journal of live has what a
// power cut took. With no check before it the form of now decides. A check with no new start marks nothing. Source of
// truth: docs/spec/data.md#unclean-stop: D is the day of the clock of the check.
#[tokio::test]
async fn only_a_new_boot_marks_the_last_day() {
    let (now, boot) = (at(noon(D)), repair::boot_id().unwrap());
    let all: Vec<(Locator, i32)> = [D - 1, D]
        .into_iter()
        .flat_map(|day| LOCATORS.map(|l| (l, day)))
        .collect();
    for is_one_call in [false, true] {
        let db = match is_one_call {
            true => TempDb::without_fsync().await,
            false => TempDb::new().await,
        };
        let synced = async || Some(synced(&db).await);
        let run =
            async |boot: &str, on_disk| repair::run(db.store(), boot, on_disk, now).await.unwrap();
        let marked = if is_one_call { 0 } else { 8 };
        assert_eq!(run(&boot, synced().await).await.marked, marked, "no check");
        for (back, before, want) in [
            // no new start
            (("clickhouse_start", 1), &*boot, 0),
            // ClickHouse alone
            (("clickhouse_start", 3), &*boot, 0),
            (("clickhouse_start", 900), &*boot, 0),
            // the host, with this process
            (("clickhouse_start", 900), "another boot", marked),
        ] {
            clear_marks(&db).await;
            run(before, synced().await).await;
            clear_marks(&db).await;
            set_back(&db, back.0, back.1).await;
            let check = run(&boot, None).await;
            let case = format!("{is_one_call} {back:?} {before}");
            assert_eq!(check.marked, want, "{case}");
            let mut want = if want > 0 { all.clone() } else { Vec::new() };
            let mut found = marks(&db).await;
            want.sort_by_key(|(l, day)| (l.as_str(), *day));
            found.sort_by_key(|(l, day)| (l.as_str(), *day));
            assert_eq!(found, want, "{case}");
        }
        // the kernel under a ClickHouse on another host
        clear_marks(&db).await;
        run(&boot, synced().await).await;
        set_back(&db, "clickhouse_start", 900).await;
        set_back(&db, "kernel_start", 900).await;
        assert_eq!(run(&boot, None).await.marked, marked, "another kernel");
    }
}

// Property: a stop of ClickHouse alone, an ordered one or a kill, loses no row that it had answered for, although it
// synced none of them: no part is broken, no day of a locator is marked, and each event is there at the first question.
// Source of truth: the events written here, and docs/spec/data.md#unclean-stop.
#[tokio::test]
async fn a_stop_of_clickhouse_alone_loses_nothing() {
    let own = OwnClickHouse::start(Path::new(env!("CARGO_TARGET_TMPDIR")));
    let db = TempDb::on_clickhouse(&own.url()).await;
    for table in SYNCED {
        let sql = format!(
            "ALTER TABLE {table} MODIFY SETTING fsync_after_insert = 0, fsync_part_directory = 0"
        );
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let (now, boot) = (at(noon(D)), repair::boot_id().unwrap());
    repair::run(db.store(), &boot, None, now).await.unwrap();
    clear_marks(&db).await;
    let events = synthetic_at(40, BASE);
    commit(&db, 1, &events, D).await;
    for stop in ["kill", "stop"] {
        own.docker(&[stop, own.name()]);
        own.docker(&["start", own.name()]);
        own.ready();
        // The server has another port after a start.
        let addr = own.url().trim_start_matches("http://").parse().unwrap();
        let store = db.store_through("maintain", addr).await;
        for event in &events {
            let found = lookup::event(&store, &Input::Event(event.id), None, noon(D)).await;
            assert!(found.is_ok(), "{stop}: {:?}", found.err());
        }
        let check = repair::run(&store, &boot, None, now).await.unwrap();
        assert_eq!(
            (check.marked, check.cut, check.queued),
            (0, vec![], vec![]),
            "{stop}"
        );
        assert_eq!(broken_parts(&store).await.unwrap(), 0, "{stop}");
        assert_eq!(marks(&db).await, [], "{stop}");
    }
}

// Property: while a call of maintain does not end, ClickHouse removes no source of a merge, also long after its lifetime,
// and it removes them after the call. In a server with the defaults the calls are stopped long before that lifetime
// ends. Source of truth: `system.parts`; a table that no maintain looks after, whose sources go meanwhile, says that
// the lifetime is over; `system.merge_tree_settings` of the server.
#[tokio::test]
async fn a_late_sync_keeps_the_sources_of_a_merge() {
    let soon = "old_parts_lifetime = 1, cleanup_delay_period = 1, cleanup_delay_period_random_add = 0, \
                max_cleanup_delay_period = 1, merge_tree_clear_old_parts_interval_seconds = 1";
    let mut db = TempDb::without_fsync().await;
    let other = TempDb::unmigrated().await;
    let made =
        format!("CREATE TABLE control (a UInt64) ENGINE = MergeTree ORDER BY a SETTINGS {soon}");
    other.clickhouse().query(&made).execute().await.unwrap();
    let ours = format!("ALTER TABLE hosts MODIFY SETTING {soon}");
    db.clickhouse().query(&ours).execute().await.unwrap();
    let merge = async |of: &TempDb, table: &str, row: &str| {
        for _ in 0..2 {
            let sql = format!("INSERT INTO {table} SELECT {row}");
            of.clickhouse().query(&sql).execute().await.unwrap();
        }
        let sql = format!("OPTIMIZE TABLE {table} FINAL");
        of.clickhouse().query(&sql).execute().await.unwrap();
    };
    let sources = async |of: &TempDb, table: &str| -> u64 {
        let sql = format!(
            "SELECT count() FROM system.parts WHERE database = currentDatabase() AND table = '{table}' AND NOT active"
        );
        of.clickhouse().query(&sql).fetch_one().await.unwrap()
    };
    // A send waits for the call that takes it.
    let (answer, answers) = std::sync::mpsc::sync_channel(0);
    db.sync_with(move || answers.recv().unwrap());

    let calls = Synced::start(db.store(), Duration::from_millis(100), Duration::ZERO);
    // The first merge can come before the stop.
    within("the sources stay", async {
        loop {
            merge(&db, "hosts", "1, 'a.example', 'clearnet'").await;
            for _ in 0..3 {
                merge(&other, "control", "1").await;
                while sources(&other, "control").await > 0 {}
            }
            if sources(&db, "hosts").await > 0 {
                break;
            }
        }
    })
    .await;
    // Each call has its answer from here on, until the last one is gone.
    std::thread::spawn(move || while answer.send(Ok(())).is_ok() {});
    within("the sources go after a call", async {
        while sources(&db, "hosts").await > 0 {}
    })
    .await;
    drop(calls);

    let sql =
        "SELECT toUInt64(value) FROM system.merge_tree_settings WHERE name = 'old_parts_lifetime'";
    let lifetime: u64 = other.clickhouse().query(sql).fetch_one().await.unwrap();
    assert!(HOLD.as_secs() * 4 <= lifetime, "{lifetime} s");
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
                repair::run(db.store(), before, Some(synced(&db).await), now)
                    .await
                    .unwrap();
                for table in ["events", "tags"] {
                    let sql = format!("TRUNCATE TABLE {table}");
                    db.clickhouse().query(&sql).execute().await.unwrap();
                }
            }
            commit(
                &db,
                epoch,
                &synthetic_at(6, BASE + u64::try_from(epoch).unwrap()),
                D,
            )
            .await;
        }
        if checked == Some("after") {
            repair::run(db.store(), before, Some(synced(&db).await), now)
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

// Property: a merge that a stop of the host cut is no loss while a part that it replaced is there again from before the
// start; an insert after the start can take a block number in its range, and says nothing. Source of truth:
// docs/spec/data.md#unclean-stop, and the parts made here: the merge is copied into `detached/` under the name that
// ClickHouse gives to a broken part.
#[tokio::test]
async fn a_merge_that_a_stop_cut_is_no_loss() {
    let (now, boot) = (at(noon(D)), repair::boot_id().unwrap());
    for is_older in [true, false] {
        let db = TempDb::new().await;
        for epoch in [1, 2] {
            commit(
                &db,
                epoch,
                &synthetic_at(6, BASE + u64::try_from(epoch).unwrap()),
                D,
            )
            .await;
        }
        let before = "another boot";
        repair::run(db.store(), before, Some(synced(&db).await), now)
            .await
            .unwrap();
        merge_cut(&db, "events", is_older).await;
        let check = repair::run(db.store(), &boot, None, now).await.unwrap();
        assert_eq!(check.cut.len(), usize::from(is_older), "{check:?}");
        assert_eq!(
            broken_parts(db.store()).await.unwrap(),
            u64::from(!is_older)
        );
    }
}

/// Puts a merge of all parts of one partition of `table` into `detached/` as a broken one, with the parts active, which
/// are `is_older` than the start of the engine.
async fn merge_cut(db: &TempDb, table: &str, is_older: bool) {
    let ch = db.clickhouse();
    let (host, path, first, last, partition): (String, String, i64, i64, String) = ch
        .query(
            "SELECT hostName(), any(path), min(min_block_number), max(max_block_number), partition_id FROM system.parts \
             WHERE database = currentDatabase() AND table = ? AND active GROUP BY partition_id \
             HAVING count() > 1 ORDER BY partition_id LIMIT 1",
        )
        .bind(table)
        .fetch_one()
        .await
        .unwrap();
    let time = if is_older { "2020-01-01" } else { "2100-01-01" };
    let script = format!(
        "cd {path}.. && cp -r {path} detached/broken-on-start_{partition}_{first}_{last}_1 && touch -d {time} {partition}_*"
    );
    let made = std::process::Command::new("docker")
        // A folder of root would hold the drop of the test database for ever.
        .args(["exec", "--user", "clickhouse", &host, "sh", "-c", &script])
        .status()
        .unwrap();
    assert!(made.success(), "docker exec {host}");
    for sql in [
        format!("DETACH TABLE {table} SYNC"),
        format!("ATTACH TABLE {table}"),
    ] {
        ch.query(&sql).execute().await.unwrap();
    }
}

// Property (race): the repair after a start and the release of a stopped import mark their days in the order in which an
// epoch transaction of collect marks its own, by day, then by table name. So a transaction that has marked one of these
// days takes every later one while the other writer waits for it, and neither ends in a deadlock. The first mark tells
// an order that is not by name, the second one an order by table before day. Source of truth: the deadlock check of
// PostgreSQL on two real transactions.
#[tokio::test]
async fn marks_wait_in_no_cycle() {
    let db = TempDb::new().await;
    let connect = async || {
        let (client, connection) =
            tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
                .await
                .unwrap();
        tokio::spawn(connection);
        client
    };
    let (mut epoch, import) = (connect().await, connect().await);
    let mut names = LOCATORS;
    names.sort_by_key(|l| l.as_str());
    let all: Vec<(Locator, i32)> = [D - 1, D]
        .into_iter()
        .flat_map(|day| names.map(|l| (l, day)))
        .collect();
    let writer = BodyWriter::Import(7.try_into().unwrap());
    for of_import in [false, true] {
        for held in [0, 1] {
            clear_marks(&db).await;
            let open = format!(
                "INSERT INTO open_epoch VALUES (1, '{writer}', '{{{}, {D}}}')",
                D - 1
            );
            db.postgres().batch_execute(&open).await.unwrap();
            let tx = epoch.transaction().await.unwrap();
            let (tbl, ins) = all[held];
            marked_day::mark(&tx, tbl, ins, at(noon(D))).await.unwrap();
            let boot = format!("boot-{held}");
            let other = async {
                if of_import {
                    open_epoch::release(&import, writer).await.map(drop)
                } else {
                    repair::run(db.store(), &boot, None, at(noon(D)))
                        .await
                        .map(drop)
                }
            };
            let later = async {
                waiting(&db).await;
                for &(tbl, ins) in &all[held + 1..] {
                    marked_day::mark(&tx, tbl, ins, at(noon(D))).await?;
                }
                tx.commit().await.unwrap();
                Ok::<_, bigbrotr_store::Error>(())
            };
            let both = Box::pin(async { tokio::join!(other, later) });
            let ended = within("both transactions end", both).await;
            assert!(
                matches!(ended, (Ok(()), Ok(()))),
                "held {:?}, of_import {of_import}: {ended:?}",
                all[held]
            );
            assert_eq!(marks(&db).await.len(), all.len());
            db.postgres()
                .batch_execute("DELETE FROM open_epoch")
                .await
                .unwrap();
        }
    }
}

// Property: with the `id_index` and `by_author` rows of day D taken out and D marked for both, the repair gives each a
// row for every body of D and deletes both marks; a marked day with no body loses its mark and adds no row. The rows of
// a day that no mark names stay out (the day D + 1 of a body whose rows were lost with no mark): the repair reads
// `ins` of the marked day only. Source of truth: the build from `events` by the SQL of `rebuild::expected`, restricted
// to `ins = D`, and docs/spec/data.md#locators.
#[tokio::test]
async fn rebuilds_marked_day() {
    let db = TempDb::new().await;
    for (n, ins) in [(1_u64, D - 1), (2, D), (3, D + 1)] {
        commit(&db, n, &synthetic_at(5, BASE + n * 100), ins).await;
    }
    remove(&db, Locator::IdIndex, D).await;
    remove(&db, Locator::ByAuthor, D).await;
    remove(&db, Locator::IdIndex, D + 1).await;
    mark(&db, Locator::IdIndex, D).await;
    mark(&db, Locator::ByAuthor, D).await;
    mark(&db, Locator::Tags, D + 5).await;
    let tags = actual(&db, Locator::Tags).await;
    let done = repair::rebuild_marked_with(db.store(), None, Hooks::default())
        .await
        .unwrap();
    assert_eq!(done.len(), 3);
    assert_eq!(marks(&db).await, Vec::new());
    assert_eq!(missing(&db, Locator::IdIndex, D).await, 0);
    assert_eq!(missing(&db, Locator::ByAuthor, D).await, 0);
    assert_eq!(missing(&db, Locator::IdIndex, D + 1).await, 5);
    assert_eq!(actual(&db, Locator::Tags).await, tags);
}

/// Makes the chain skip `id_index`: more than 300 active parts in its one partition, with merges stopped, as under a
/// load that outruns them (docs/spec/flow.md#epoch, step 3). The rows of the parts are no body's.
async fn overload_id_index(db: &TempDb) {
    let ch = db.clickhouse();
    for sql in [
        "SYSTEM STOP MERGES id_index",
        "INSERT INTO id_index SELECT unhex('0000000000000000'), number, 0, unhex('00000000') FROM numbers(301) \
         SETTINGS max_block_size = 1, max_insert_block_size = 1, min_insert_block_size_rows = 0, \
         min_insert_block_size_bytes = 0",
    ] {
        ch.query(sql).execute().await.unwrap();
    }
}

/// Day D with its `id_index` rows taken out and its mark, and the chain made to skip `id_index`.
async fn marked_and_overloaded() -> TempDb {
    let db = TempDb::new().await;
    commit(&db, 1, &synthetic_at(5, BASE), D).await;
    remove(&db, Locator::IdIndex, D).await;
    mark(&db, Locator::IdIndex, D).await;
    overload_id_index(&db).await;
    db
}

// Property: an epoch of day D whose `id_index` insert the chain skips, committed after the first insert of the repair
// read `events` and before the mark is deleted, marks a day that is already marked, so its mark leaves no trace; the
// repair still leaves no body of D without its row, and deletes the mark. Without the second insert, which reads the
// parts of `events` made since the first read, its 4 bodies would keep no row and no mark. Source of truth: the skip of
// docs/spec/flow.md#epoch (the mark of a skipped day in the epoch transaction), the build of `rebuild::expected`, and
// `marked_day` read here.
#[tokio::test]
async fn skip_between_the_inserts_of_a_day() {
    let db = marked_and_overloaded().await;
    let late = async {
        commit(&db, 2, &synthetic_at(4, BASE + 1_000), D).await;
        assert_eq!(marks(&db).await, [(Locator::IdIndex, D)]);
        assert_eq!(missing(&db, Locator::IdIndex, D).await, 4);
    };
    let done =
        repair::rebuild_marked_with(db.store(), None, Hooks::awaiting(DayStep::Inserted, late))
            .await
            .unwrap();
    assert_eq!(done.len(), 1);
    assert_eq!(
        expected(&db, Locator::IdIndex, &format!("ins = {D}"))
            .await
            .len(),
        9
    );
    assert_eq!(marks(&db).await, Vec::new());
    assert_eq!(missing(&db, Locator::IdIndex, D).await, 0);
}

// Property: the repair of a marked day of `tags` writes the tags of the row that wins: beside an event lowered to
// `meta` neither its old row nor a full body that lands between the two inserts, in a part of its own, brings a tag
// back. Source of truth: docs/spec/data.md#marked-gone; the event written here, whose one tag of one letter goes at
// `meta`.
#[tokio::test]
async fn marked_day_of_tags_reads_the_winner() {
    let db = TempDb::new().await;
    let event = |n: u64| {
        let tags = vec![vec!["t".to_owned(), format!("topic{n}")]];
        let key = &bigbrotr_replay::fixtures::keys()[0];
        let kind = bigbrotr_core::Kind(1);
        bigbrotr_replay::fixtures::signed(key, BASE + n, kind, tags, String::new())
    };
    let (lowered, whole) = (event(1), event(2));
    commit(&db, 1, &[lowered.clone(), whole], D).await;
    db.lower_to(&[lowered.id], Poorer::Meta).await;
    let truncate = "TRUNCATE TABLE tags";
    db.clickhouse().query(truncate).execute().await.unwrap();
    mark(&db, Locator::Tags, D).await;
    let late = async {
        let again = "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                     SELECT kind, pubkey, created_at, id, sig, [['t', 'topic1']], 'text', 4, 'full', ins FROM events FINAL \
                     WHERE lowered = 1";
        db.clickhouse().query(again).execute().await.unwrap();
    };
    repair::rebuild_marked_with(db.store(), None, Hooks::awaiting(DayStep::Inserted, late))
        .await
        .unwrap();
    let values: Vec<String> = db
        .clickhouse()
        .query("SELECT DISTINCT value FROM tags")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(values, ["topic2"]);
}

// Property: a marked day of `tags` whose insert does not fit the memory of a job is cut and gets the same rows, and so
// does the month of a rebuild of the whole locator. Source of truth: the rows of the repair with no such limit, and the
// codes in `system.query_log`.
#[tokio::test]
async fn a_day_of_tags_that_does_not_fit_is_cut() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    let events = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, tags, content_len, level, ins) \
         SELECT 1, toFixedString(unhex(hex(sipHash128(number, 1))), 32), {BASE} + number, \
                toFixedString(unhex(hex(sipHash128(number))), 32), \
                arrayMap(i -> ['p', lower(hex(sipHash128(number, i, 2)))], range(20)), 0, 'full', {D} FROM numbers(40000)"
    );
    ch.query(&events).execute().await.unwrap();
    let rows = async || -> (u64, u64) {
        let sql = "SELECT count(), sum(cityHash64(*)) FROM tags FINAL";
        let rows = ch.query(sql).fetch_one().await.unwrap();
        ch.query("TRUNCATE TABLE tags").execute().await.unwrap();
        rows
    };
    let repair = async |store| {
        mark(&db, Locator::Tags, D).await;
        let done = repair::rebuild_marked_with(store, None, Hooks::default()).await;
        assert_eq!(done.unwrap().len(), 1);
    };
    repair(db.store()).await;
    let whole = rows().await;
    assert_eq!(whole.0, 800_000);

    let small = "max_threads = 2, max_untracked_memory = 0, max_memory_usage = 100000000";
    let store = db.store_limited(small).await;
    repair(&store).await;
    assert_eq!(rows().await, whole);
    whole::run(&store, Locator::Tags, ROOM, &mut |_| {})
        .await
        .unwrap();
    assert_eq!(rows().await, whole);
    for kind in ["repair", "rebuild"] {
        let refused = "SELECT exception_code FROM system.query_log WHERE type != 'QueryStart' AND current_database = ? \
                       AND exception_code IN (241, 734)";
        let sql = format!("{refused} AND match(query_id, '^bulk:[^:]+:{kind}[.]')");
        assert!(!db.query_log::<i32>(&sql, 1).await.is_empty(), "{kind}");
    }
}

/// Waits until a session of this database waits for a lock: the epoch transaction that marks a day whose mark another
/// transaction has deleted and not committed.
async fn until_a_session_waits(db: &TempDb) {
    within("an epoch transaction waits for the deleted mark", async {
        loop {
            let n: i64 = db
                .postgres()
                .query_one(
                    "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
                     AND wait_event_type = 'Lock'",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            if n > 0 {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
}

// Property: an epoch of day D that skips `id_index` and reaches its transaction after the repair deleted the mark and
// before it committed waits for that commit (well inside its 5 s), then writes a new mark: the day stays marked, so a
// miss still answers "index incomplete", and its bodies have their rows too. Source of truth: docs/spec/flow.md#epoch
// (the epoch transaction and its 5 s), `pg_stat_activity` and `marked_day` read here, and `rebuild::expected`.
#[tokio::test]
async fn skip_after_the_delete_marks_again() {
    let db = marked_and_overloaded().await;
    let (go, started) = oneshot::channel();
    let epoch = async {
        started.await.unwrap();
        commit(&db, 2, &synthetic_at(4, BASE + 1_000), D).await;
    };
    let waits = async {
        go.send(()).unwrap();
        until_a_session_waits(&db).await;
    };
    let (done, ()) = tokio::join!(
        repair::rebuild_marked_with(db.store(), None, Hooks::awaiting(DayStep::Deleted, waits)),
        epoch
    );
    assert_eq!(done.unwrap().len(), 1);
    assert_eq!(
        expected(&db, Locator::IdIndex, &format!("ins = {D}"))
            .await
            .len(),
        9
    );
    assert_eq!(marks(&db).await, [(Locator::IdIndex, D)]);
    assert_eq!(missing(&db, Locator::IdIndex, D).await, 0);
}

// Property: a kill of the role between the two inserts of a day, and a stop of ClickHouse after the delete of the mark
// and before the second insert, leave the mark open (the transaction of the delete rolls back); the next repair, with
// the engine back, gives every body of D its row and deletes the mark. Source of truth: docs/spec/data.md#unclean-stop
// ("the steps are idempotent"), `marked_day` read on another session, and `rebuild::expected`.
#[tokio::test]
async fn day_rebuild_survives_a_kill_and_a_stop() {
    let db = TempDb::new().await;
    commit(&db, 1, &synthetic_at(5, BASE), D).await;
    remove(&db, Locator::IdIndex, D).await;
    mark(&db, Locator::IdIndex, D).await;
    let killed = repair::rebuild_marked_with(db.store(), None, Hooks::killed(DayStep::Inserted))
        .await
        .unwrap();
    assert_eq!(
        (killed.len(), marks(&db).await),
        (0, vec![(Locator::IdIndex, D)])
    );
    remove(&db, Locator::IdIndex, D).await;
    let engine = Mortal::new(&db).await;
    let stopped = repair::rebuild_marked_with(
        &engine.store(&db).await,
        None,
        Hooks::awaiting(DayStep::Deleted, async { engine.die() }),
    )
    .await;
    assert!(
        matches!(stopped, Err(bigbrotr_store::Error::ClickHouse { .. })),
        "{stopped:?}"
    );
    assert_eq!(marks(&db).await, [(Locator::IdIndex, D)]);
    let done = repair::rebuild_marked_with(db.store(), None, Hooks::default())
        .await
        .unwrap();
    assert_eq!(done.len(), 1);
    assert_eq!(marks(&db).await, Vec::new());
    assert_eq!(missing(&db, Locator::IdIndex, D).await, 0);
}

// Property: a check after a start, as `census` or as `collect` (no INSERT on `collect_span`), and the repair of a day, as
// `census` (no INSERT on a locator), fail on the engine's refusal and write nothing: no mark, no checkpoint, the mark
// kept. The user of maintain runs the check, and `collect` (INSERT on the locators) can rebuild the day. Source of truth:
// the grants of the migrations, the engine's refusals, `marked_day` and `job` read here, and `rebuild::expected`.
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
    assert_eq!((checks, marks(&db).await), (0, Vec::new()));
    repair::run(db.store(), "boot-a", None, now).await.unwrap();
    remove(&db, Locator::IdIndex, D).await;
    mark(&db, Locator::IdIndex, D).await;
    let refused = repair::rebuild_marked_with(&census, None, Hooks::default())
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("ACCESS_DENIED"), "{refused}");
    assert_eq!(marks(&db).await, [(Locator::IdIndex, D)]);
    assert_eq!(missing(&db, Locator::IdIndex, D).await, 5);
    assert_eq!(
        repair::rebuild_marked_with(&collect, None, Hooks::default())
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(marks(&db).await, Vec::new());
    assert_eq!(missing(&db, Locator::IdIndex, D).await, 0);
}

// Property: with a `disk_free_min` the marked days are rebuilt on the go-ahead of the governor, asked before each: under
// a pause none is; one that comes in the middle of a day lets that day end, and the next one keeps its mark until the
// go-ahead is back. Source of truth: docs/spec/flow.md#give-up-order, step 3 ("the current block finishes; the next
// waits"), the `governor` rows written here, and the rows of each day built from `events`.
#[tokio::test]
async fn marked_days_ask_for_the_go_ahead() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    commit(&db, 1, &synthetic_at(5, BASE), D).await;
    commit(&db, 2, &synthetic_at(5, BASE + 1_000), D + 1).await;
    clear_marks(&db).await;
    for ins in [D, D + 1] {
        remove(&db, Locator::IdIndex, ins).await;
        mark(&db, Locator::IdIndex, ins).await;
    }
    let held = Held::new(&db, &collect, Disk::History, Bulk::Days).await;
    let run = |hooks| repair::rebuild_marked_with(db.store(), Some(ROOM), hooks);
    let none = held.during(run(Hooks::default())).await.unwrap();
    assert_eq!(none, []);
    held.set(Disk::None, Bulk::MayStart).await;
    let pause = held.set(Disk::History, Bulk::Days);
    let first = held
        .during(run(Hooks::awaiting(DayStep::Inserted, pause)))
        .await
        .unwrap();
    assert_eq!(first.iter().map(|m| m.ins).collect::<Vec<_>>(), [D]);
    assert_eq!(marks(&db).await, [(Locator::IdIndex, D + 1)]);
    assert_eq!(missing(&db, Locator::IdIndex, D).await, 0);
    assert_eq!(missing(&db, Locator::IdIndex, D + 1).await, 5);
    held.set(Disk::None, Bulk::MayStart).await;
    let second = held.during(run(Hooks::default())).await.unwrap();
    assert_eq!(second.iter().map(|m| m.ins).collect::<Vec<_>>(), [D + 1]);
    assert_eq!(missing(&db, Locator::IdIndex, D + 1).await, 0);
}

// Property: a marked day whose rebuild fails each time (the table of `by_author` is not there) keeps its mark and holds
// back no other one: the same run closes the day of `id_index`, which comes after it in the list, and answers the
// error. With the table back the next run closes the mark that is left. Source of truth:
// docs/spec/code.md#maintain-jobs, the marks read here, and the rows of `id_index` against `events`.
#[tokio::test]
async fn a_failing_day_holds_back_no_other() {
    let db = TempDb::new().await;
    commit(&db, 1, &synthetic_at(5, BASE), D).await;
    commit(&db, 2, &synthetic_at(5, BASE + 1_000), D + 1).await;
    clear_marks(&db).await;
    remove(&db, Locator::ByAuthor, D).await;
    remove(&db, Locator::IdIndex, D + 1).await;
    mark(&db, Locator::ByAuthor, D).await;
    mark(&db, Locator::IdIndex, D + 1).await;
    let rename = async |sql: &str| db.clickhouse().query(sql).execute().await.unwrap();
    rename("RENAME TABLE by_author TO by_author_away").await;
    let run = || repair::rebuild_marked_with(db.store(), None, Hooks::default());
    let failed = run().await.unwrap_err().to_string();
    assert!(failed.contains("by_author"), "{failed}");
    assert_eq!(marks(&db).await, [(Locator::ByAuthor, D)]);
    assert_eq!(missing(&db, Locator::IdIndex, D + 1).await, 0);
    rename("RENAME TABLE by_author_away TO by_author").await;
    assert_eq!(run().await.unwrap().len(), 1);
    assert_eq!(marks(&db).await, []);
    assert_eq!(missing(&db, Locator::ByAuthor, D).await, 0);
}

// Property: the engine loses a part of `id_index` while a whole rebuild of it runs, and the check after that start
// finds it. The rebuild still writes `ok` at its end, though its table lacks the rows of the part; until the rebuild
// that the check queued has started, the marks of `id_index` stay and the lost event answers "index incomplete", never
// "not found". The marks of the three other locators, which wait for no whole rebuild, close at once. After the queued
// rebuild no mark is left and the event is found. Source of truth: docs/spec/data.md#unclean-stop (steps 1 and 2),
// docs/spec/code.md#maintain-jobs, the part cut here, and the event written here.
#[tokio::test]
async fn marks_wait_for_the_queued_rebuild() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let collect = db.store().collect_lock().await.unwrap();
    // Two months, so the first one is a part of the table when the second one starts.
    let lost = synthetic_at(5, BASE);
    commit(&db, 1, &lost, D).await;
    commit(&db, 2, &synthetic_at(5, BASE + 40 * 86_400), D).await;
    let now = at(noon(D));
    repair::run(db.store(), "boot-a", None, now).await.unwrap();
    // As an epoch leaves them that the start finished (docs/spec/data.md#locators).
    for (tbl, ins) in LOCATORS.into_iter().flat_map(|l| [(l, D - 1), (l, D)]) {
        mark(&db, tbl, ins).await;
    }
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
    assert_eq!(states(&db, Locator::IdIndex).await, ok("ok"));
    assert_eq!(missing(&db, Locator::IdIndex, D).await, 5);
    let lacking = whole::lacking(db.store()).await.unwrap();
    assert_eq!(
        (lacking.whole, lacking.days),
        (vec![Locator::IdIndex], true)
    );

    let done = repair::rebuild_marked_with(db.store(), None, Hooks::default());
    assert_eq!(done.await.unwrap().len(), 6);
    let left = [(Locator::IdIndex, D - 1), (Locator::IdIndex, D)];
    assert_eq!(marks(&db).await, left);
    assert!(!whole::lacking(db.store()).await.unwrap().days);
    assert_eq!(answer().await, "incomplete");

    let run = whole::run(db.store(), Locator::IdIndex, ROOM, &mut progress);
    with_go_ahead(&db, &collect, run).await.unwrap();
    assert_eq!(marks(&db).await, []);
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
    assert_eq!(
        whole::lacking(db.store()).await.unwrap().whole,
        [Locator::Tags]
    );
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
// the row of another table stays, and a table with no row gets none. Source of truth: docs/spec/data.md#unclean-stop,
// step 2, the rows written here.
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
    ] {
        db.clickhouse().query(sql).execute().await.unwrap();
    }
    repair::run(db.store(), "boot-a", None, now).await.unwrap();
    for table in ["kind_day", "author_day"] {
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
