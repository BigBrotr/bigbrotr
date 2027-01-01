//! The bulk statements of the operations and their cancel (`ops::bulk`, docs/spec/deploy.md#upgrade, step 2): each
//! statement of a job, a rebuild or a copy carries a bulk id of its record database, and `bulk::cancel` cancels the bulk
//! statements of its user and database, then returns when none runs. The truths: `system.processes` and
//! `system.query_log`, read as the admin user of the tests.

use std::time::SystemTime;

use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::Store;
use bigbrotr_store::discover::{Arrived, Cut, Events};
use bigbrotr_store::locator::Locator;
use bigbrotr_store::ops::{bulk, rebuild};
use bigbrotr_store::save::{self, Target};
use bigbrotr_store::testkit::TempDb;
use clickhouse::insert_formatted::InsertFormatted;

use super::ROOM;
use super::governor::with_go_ahead;
use super::record;
use super::within;

/// The start of the bulk ids of `db`.
fn prefix(db: &TempDb) -> String {
    format!("bulk:{}:", db.name())
}

/// The engine's text of a failed run, which names its code.
fn text<T: std::fmt::Debug>(ended: Result<T, bigbrotr_store::Error>) -> String {
    match ended {
        Ok(done) => panic!("the run ended well: {done:?}"),
        Err(e) => e.to_string(),
    }
}

/// A statement of `client` with the query id `id` that runs until it is killed: 600 blocks of one row, each 0.1 s of
/// engine time, so the query of a failed test ends by itself.
pub(super) fn hold(client: &clickhouse::Client, id: &str) -> tokio::task::JoinHandle<()> {
    let (ch, id) = (client.clone(), id.to_owned());
    tokio::spawn(async move {
        // Killed by the test or by the cancel: its error is the expected end.
        let _ = ch
            .query("SELECT count() FROM numbers(600) WHERE sleepEachRow(0.1) = 0 SETTINGS max_block_size = 1")
            .with_setting("query_id", id)
            .execute()
            .await;
    })
}

// Property (hostile ids): `bulk::cancel` cancels the statements of its user with a bulk id of its database, and no
// other: not the ids of the database `<database>:x`, whose name starts with this one's, and not a statement of another
// user with a bulk id of this database, which a user that may choose its query id can send. With none of its
// statements running it cancels 0, also after a `KILL QUERY` that finds no statement (an answer of no bytes). Source of
// truth: the ids started here, and `system.processes` as the admin user.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_spares_other_statements() {
    let db = TempDb::new().await;
    let d = db.name();
    let admin = db.clickhouse();
    let collect = db.clickhouse_as("collect");
    assert_eq!(bulk::cancel(db.store()).await.unwrap(), 0);
    let ours = [format!("bulk:{d}:locators.0"), format!("bulk:{d}:join.0")];
    let theirs = [
        (admin, format!("bulk:{d}:x:locators.0")),
        (&collect, format!("bulk:{d}:locators.1")),
    ];
    let mut held: Vec<_> = ours.iter().map(|id| hold(admin, id)).collect();
    held.extend(theirs.iter().map(|(client, id)| hold(client, id)));
    let all: Vec<&String> = ours.iter().chain(theirs.iter().map(|(_, id)| id)).collect();
    within("the held statements run", async {
        loop {
            let n: u64 = admin
                .query("SELECT count() FROM system.processes WHERE has(?, query_id)")
                .bind(&all)
                .fetch_one()
                .await
                .unwrap();
            if n == 4 {
                break;
            }
        }
    })
    .await;
    let found = bulk::cancel(db.store()).await.unwrap();
    let left: Vec<String> = admin
        .query("SELECT query_id FROM system.processes WHERE has(?, query_id) ORDER BY query_id")
        .bind(&all)
        .fetch_all()
        .await
        .unwrap();
    for (_, id) in &theirs {
        admin
            .query("KILL QUERY WHERE query_id = ? SYNC")
            .bind(id)
            .execute()
            .await
            .unwrap();
    }
    for h in held {
        h.await.unwrap();
    }
    let mut spared: Vec<String> = theirs.iter().map(|(_, id)| id.clone()).collect();
    spared.sort();
    assert_eq!((found, left), (2, spared));
}

// Property: the cancel ends each mutation of the worker, which goes on in the engine after its statement, and not the clear
// of the text index, which nothing would begin again. A delete that still waits for one of them fails: it never says that
// the rows are gone. Source of truth: `system.mutations`, where none ends by itself as no merge runs.
#[tokio::test]
async fn cancel_ends_what_goes_on_without_a_statement() {
    let db = TempDb::new().await;
    record(&db, &synthetic(20)).await;
    let run = async |sql: &str| {
        let query = db.clickhouse().query(sql).with_setting("alter_sync", "0");
        let query = query.with_setting("lightweight_deletes_sync", "0");
        query.execute().await.unwrap();
    };
    run("SYSTEM STOP MERGES events").await;
    for sql in [
        "DELETE FROM events WHERE kind = 1",
        "ALTER TABLE events APPLY DELETED MASK",
        "ALTER TABLE events UPDATE content = '' WHERE kind = 1",
        "ALTER TABLE events CLEAR INDEX search_text",
        "ALTER TABLE events MATERIALIZE INDEX search_text",
    ] {
        run(sql).await;
    }
    let at_work = async || -> Vec<String> {
        let sql = "SELECT command FROM system.mutations WHERE database = currentDatabase() AND NOT is_done";
        db.clickhouse().query(sql).fetch_all().await.unwrap()
    };
    // With no bulk id, so the cancel ends only its mutation.
    let waits = db.clickhouse().query("DELETE FROM events WHERE kind = 7");
    let waits = waits.with_setting("lightweight_deletes_sync", "1");
    let waits = tokio::spawn(waits.execute());
    let all_began = async { while at_work().await.len() < 6 {} };
    within("the delete waits for its mutation", all_began).await;
    bulk::cancel(db.store()).await.unwrap();
    assert_eq!(at_work().await, ["(CLEAR INDEX search_text)"]);
    assert!(waits.await.unwrap().is_err());
}

// Property (restricted): a user without `SELECT` on `system.processes` gets the engine's `ACCESS_DENIED` from
// `bulk::cancel`, never a cancel of 0 statements. Source of truth: the grants of `reader` (docs/spec/deploy.md#monitoring:
// no grant on `system`), as the reader of this test.
#[tokio::test]
async fn cancel_needs_the_processes_grant() {
    let db = TempDb::new().await;
    let reader = db.store_as(&db.reader().await).await;
    let refused = text(bulk::cancel(&reader).await);
    assert!(refused.contains("ACCESS_DENIED"), "{refused}");
}

// Property: each statement that a rebuild and a night of copies send over the events carries a bulk id
// `bulk:<database>:<kind>.<16 hex digits>` of the record database, so `bulk::cancel` finds it, and runs in the workload
// `jobs` (docs/spec/flow.md#jobs-limits). Source of truth: `system.query_log` as the admin user.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_bulk_statement_has_an_id() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    record(&db, &synthetic(20)).await;
    let begin = &mut |_: &_| {};
    let rebuilt = rebuild::run(db.store(), Locator::Ids, ROOM, begin);
    with_go_ahead(&db, &collect, rebuilt).await.unwrap();
    let folder = std::env::temp_dir().join(format!("bigbrotr-bulk-{}", db.name()));
    let target = Target::folder(folder.clone());
    let saved = save::now(db.store(), &target, Vec::new(), true, |_| {}).await;
    std::fs::remove_dir_all(folder).unwrap();
    saved.unwrap();

    let logged: Vec<(String, String, String)> = db
        .query_log(
            "SELECT query_id, query, Settings['workload'] FROM system.query_log WHERE type = 'QueryStart' \
             AND current_database = ? AND user = currentUser() \
             AND (startsWith(query, 'INSERT INTO ids') OR startsWith(query, 'INSERT INTO `ids') OR startsWith(query, 'SELECT `')) \
             ORDER BY event_time_microseconds",
            2,
        )
        .await;
    let mut kinds = std::collections::BTreeSet::new();
    for (id, query, workload) in &logged {
        let kind = match query.starts_with("INSERT") {
            true => "rebuild",
            false => "save.out",
        };
        assert!(bulk_id_of(&db, kind, id), "{id}: {query}");
        assert_eq!(workload, "jobs", "{query}");
        kinds.insert(kind);
    }
    assert_eq!(kinds.len(), 2, "{logged:?}");
}

/// A table `src` of the numbers 0 to 999 and an empty table `dst` of the same column, in the database of `db`.
async fn tables(db: &TempDb) {
    for sql in [
        "CREATE TABLE src (n UInt64) ENGINE = MergeTree ORDER BY n",
        "INSERT INTO src SELECT number FROM numbers(1000)",
        "CREATE TABLE dst (n UInt64) ENGINE = MergeTree ORDER BY n",
    ] {
        db.clickhouse().query(sql).execute().await.unwrap();
    }
}

/// The id and the rows written of each finished statement of `db` whose text starts with `start`, in the order of
/// their end, once there are `n`.
async fn finished(db: &TempDb, start: &str, n: usize) -> Vec<(String, u64)> {
    db.query_log(
        &format!(
            "SELECT query_id, written_rows FROM system.query_log WHERE type = 'QueryFinish' \
             AND current_database = ? AND startsWith(query, '{start}') ORDER BY event_time_microseconds"
        ),
        n,
    )
    .await
}

// Property (docs/spec/statistics.md#spills): of the statements of the jobs that ended in a time, `spills` gives each step
// with one that wrote to the disk, how many of its statements did, and the bytes; a step that stayed in its memory, a
// statement that no job sent, one of another database and one outside the time are in none. Source of truth: the test's own
// statements, with a bound that each one is under or over, and the counters of `system.query_log`.
#[tokio::test]
async fn a_step_that_spilled_is_told() {
    let (db, other) = tokio::join!(TempDb::new(), TempDb::new());
    let sort = async |db: &TempDb, kind: &str, bytes: u64| {
        let sql = format!(
            "SELECT length(groupArray(number)) FROM (SELECT number FROM numbers(300000) ORDER BY sipHash64(number)) \
             SETTINGS max_bytes_before_external_sort = {bytes}, max_bytes_ratio_before_external_sort = 0"
        );
        let rows = if kind.is_empty() {
            db.clickhouse().query(&sql).fetch_one::<u64>().await
        } else {
            let job = db.store().job_query(&sql, kind).unwrap();
            job.fetch_one::<u64>().await
        };
        assert_eq!(rows.unwrap(), 300_000);
    };
    // The engine logs a statement after its answer.
    let logged = async |db: &TempDb, n: usize| {
        let sql = "SELECT query_id FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? \
                   AND startsWith(query, 'SELECT length(groupArray(number))')";
        assert_eq!(db.query_log::<String>(sql, n).await.len(), n);
    };
    sort(&db, "too_early", 1).await;
    logged(&db, 1).await;
    let from = SystemTime::now();
    assert_eq!(
        db.store().spills(from, SystemTime::now()).await.unwrap(),
        []
    );
    for (kind, bytes) in [
        ("month.one", 1),
        ("month.one", 1_000_000),
        ("month.one", 0),
        ("all_in_memory", 0),
        ("two", 1),
        ("", 1),
    ] {
        sort(&db, kind, bytes).await;
    }
    sort(&other, "of_another", 1).await;
    logged(&other, 1).await;
    logged(&db, 7).await;
    let to = SystemTime::now();
    sort(&db, "too_late", 1).await;

    let mut told = db.store().spills(from, to).await.unwrap();
    told.sort_by(|a, b| a.step.cmp(&b.step));
    let of: Vec<(&str, u64, u64)> = told
        .iter()
        .map(|s| (s.step.as_str(), s.statements, s.of))
        .collect();
    assert_eq!(of, [("month.one", 2, 3), ("two", 1, 1)]);
    let bytes: u64 = db
        .query_log::<u64>(
            &format!(
                "SELECT ProfileEvents['ExternalSortCompressedBytes'] FROM system.query_log WHERE type = 'QueryFinish' \
                 AND current_database = ? AND startsWith(query_id, '{}month.one.')",
                prefix(&db)
            ),
            3,
        )
        .await
        .iter()
        .sum();
    assert!(bytes > 0 && told[0].bytes == bytes, "{told:?} {bytes}");
}

/// True when `id` is a bulk id of `db` and `kind`: `bulk:<database>:<kind>.<16 hex digits>`.
fn bulk_id_of(db: &TempDb, kind: &str, id: &str) -> bool {
    id.strip_prefix(&format!("{}{kind}.", prefix(db)))
        .is_some_and(|n| n.len() == 16 && n.bytes().all(|b| b.is_ascii_hexdigit()))
}

// Property (docs/spec/flow.md#jobs-limits, the door is the one path from `crates/jobs` to ClickHouse): from outside the
// crate, an `INSERT … SELECT` through `Store::job_query`, with a value bound by the caller, runs with a bulk id of its
// database and its kind (`bulk:<database>:<kind>.<16 hex digits>`, which `bulk::cancel` finds) and writes the rows of
// its `SELECT`. Source of truth: `system.query_log` as the admin user, and the test's own count of the source rows that
// the `SELECT` names.
#[tokio::test]
async fn job_query_from_outside() {
    let db = TempDb::new().await;
    tables(&db).await;
    let own: u64 = db
        .clickhouse()
        .query("SELECT count() FROM src WHERE n % 3 = 0")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(own, 334);
    db.store()
        .job_query(
            "INSERT INTO dst SELECT n FROM src WHERE n % ? = 0",
            "day_pass.v-1",
        )
        .unwrap()
        .bind(3)
        .execute()
        .await
        .unwrap();
    let logged = finished(&db, "INSERT INTO dst", 1).await;
    assert_eq!(logged.len(), 1, "{logged:?}");
    let (id, written) = &logged[0];
    assert!(bulk_id_of(&db, "day_pass.v-1", id), "{id}");
    assert_eq!(*written, own);
    let stored: u64 = db
        .clickhouse()
        .query("SELECT count() FROM dst")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(stored, own);
}

// Property: the bytes of a file that a caller sends through `Store::job_insert` are the rows of the table, and the
// insert runs with a bulk id of its kind; a kind that no id can hold is refused. Source of truth: the numbers sent, and
// `system.query_log` as the admin user.
#[tokio::test]
async fn job_insert_of_a_file() {
    let db = TempDb::new().await;
    tables(&db).await;
    let body = |mut insert: InsertFormatted| async {
        for part in ["7\n1", "1\n", "13\n"] {
            insert.send(part.into()).await?;
        }
        insert.end().await
    };
    let send = async |kind| {
        let store = db.store();
        store
            .job_insert("INSERT INTO dst FORMAT CSV", kind, body)
            .await
    };
    send("import.rows").await.unwrap();
    let stored: Vec<u64> = db
        .clickhouse()
        .query("SELECT n FROM dst ORDER BY n")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(stored, [7, 11, 13]);
    let logged = finished(&db, "INSERT INTO dst", 1).await;
    let [(id, written)] = &logged[..] else {
        panic!("{logged:?}")
    };
    assert!(bulk_id_of(&db, "import.rows", id), "{id}");
    assert_eq!(*written, 3);
    assert!(send("a b").await.is_err());
}

// Property: a `SELECT` through `Store::job_query` returns the rows that the test's own read of the same table
// gives, in the same order, and runs with a bulk id of its kind. Source of truth: the read of the test's client, and
// `system.query_log` as the admin user.
#[tokio::test]
async fn job_query_select() {
    let db = TempDb::new().await;
    tables(&db).await;
    let got: Vec<u64> = db
        .store()
        .job_query("SELECT n FROM src WHERE n >= ? ORDER BY n DESC", "read")
        .unwrap()
        .bind(990)
        .fetch_all()
        .await
        .unwrap();
    let own: Vec<u64> = db
        .clickhouse()
        .query("SELECT n FROM src WHERE n >= 990 ORDER BY n DESC")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(own, (990..1000).rev().collect::<Vec<u64>>());
    assert_eq!(got, own);
    let logged = finished(&db, "SELECT n FROM src WHERE n >= ", 2).await;
    let ids: Vec<&String> = logged
        .iter()
        .map(|(id, _)| id)
        .filter(|id| id.starts_with(&prefix(&db)))
        .collect();
    assert_eq!(ids.len(), 1, "{logged:?}");
    assert!(bulk_id_of(&db, "read", ids[0]), "{}", ids[0]);
}

// Property: a statement through `Store::job_query` carries each setting of the profile `bb_jobs`, in the workload `jobs`.
// Source of truth: the settings of the statement in `system.query_log`, against `system.settings_profile_elements`, both as
// the admin user.
#[tokio::test]
async fn job_query_in_workload() {
    let db = TempDb::new().await;
    let one: u8 = db
        .store()
        .job_query("SELECT 1 AS in_workload", "read")
        .unwrap()
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(one, 1);
    let profile: Vec<(String, String)> = db
        .clickhouse()
        .query(
            "SELECT assumeNotNull(setting_name) AS name, assumeNotNull(value) FROM system.settings_profile_elements \
             WHERE profile_name = 'bb_jobs' ORDER BY name",
        )
        .fetch_all()
        .await
        .unwrap();
    let workload = ("workload".to_owned(), "jobs".to_owned());
    assert!(profile.contains(&workload), "{profile:?}");
    let logged: Vec<Vec<(String, String)>> = db
        .query_log(
            "SELECT arraySort(arrayFilter(s -> s.1 IN (SELECT setting_name FROM system.settings_profile_elements \
                 WHERE profile_name = 'bb_jobs'), CAST(Settings, 'Array(Tuple(String, String))'))) \
             FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? \
             AND startsWith(query, 'SELECT 1 AS in_workload')",
            1,
        )
        .await;
    assert_eq!(logged, [profile]);
}

// Property (docs/spec/flow.md#jobs-limits): the reads of a discovery pass run under the limits of a job as `census`, and
// as `reader`, the login of `relay discover`, which may take no other limits, under the fixed ones of its own; each
// with a bulk id. Source of truth: the answers, and the settings of the statements in `system.query_log` against those
// of the profiles in `system.settings_profile_elements`, both as the admin user.
#[tokio::test]
async fn discovery_limits_of_its_login() {
    let db = TempDb::new().await;
    let mut want = Vec::new();
    for (user, profile, workload) in [
        ("census".to_owned(), "bb_jobs".to_owned(), "jobs"),
        (db.reader().await, db.own("bb_reader"), "reads_operator"),
    ] {
        let store = db.store_as(&user).await;
        assert_eq!(store.first_day(&[Events::Links]).await.unwrap(), None);
        let arrived = Arrived {
            days: (20_000, 20_001),
            epochs: Some((1, 2)),
        };
        let cuts = store.arrived_of(&[Events::Links], arrived, 1).await;
        assert!(cuts.unwrap().is_empty());
        let cut = Cut::all(Events::Links, arrived);
        let found = store.mentions(&cut).await.unwrap();
        assert_eq!((found.events, found.texts.len()), (0, 0));
        let memory: String = db
            .clickhouse()
            .query(
                "SELECT assumeNotNull(value) FROM system.settings_profile_elements \
                 WHERE profile_name = ? AND setting_name = 'max_memory_usage'",
            )
            .bind(profile)
            .fetch_one()
            .await
            .unwrap();
        // the first day, the sample of what arrived, the mentions of its days and those of every day
        want.extend(vec![(workload.to_owned(), memory); 4]);
    }
    let logged: Vec<(String, String)> = db
        .query_log(
            "SELECT Settings['workload'], Settings['max_memory_usage'] FROM system.query_log \
             WHERE type = 'QueryFinish' AND current_database = ? \
               AND startsWith(query_id, concat('bulk:', current_database, ':discover.')) ORDER BY ALL",
            8,
        )
        .await;
    assert_eq!(logged, want);
}

// Property (hostile): a statement that needs more memory than one of a job may take fails alone through the door, with
// code 241, and writes nothing: an `IN` set does not spill. Outside the door the same statement ends, with more memory
// than the limit. Source of truth: the answers, the rows of the table, and `system.query_log` as the admin user. The
// profile `bb_jobs` itself: `job_query_in_workload`, and `limits::limits_follow_the_share_and_the_cores` for its values.
#[tokio::test]
async fn limit_enforced() {
    const LIMIT: u64 = 50_000_000;
    let db = TempDb::new().await;
    tables(&db).await;
    let store = db
        .store_limited(&format!("workload = 'jobs', max_memory_usage = {LIMIT}"))
        .await;
    // The set of the 5,000,000 numbers alone takes more: at least 8 B each, in a table at most half full.
    let sql = "INSERT INTO dst SELECT n FROM src WHERE n IN (SELECT number FROM numbers(5000000))";
    let refused = store
        .job_query(sql, "heavy")
        .unwrap()
        .execute()
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("Code: 241."), "{refused}");
    let rows = "SELECT count() FROM dst";
    let ch = db.clickhouse();
    assert_eq!(ch.query(rows).fetch_one::<u64>().await.unwrap(), 0);
    ch.query(sql).execute().await.unwrap();
    assert_eq!(ch.query(rows).fetch_one::<u64>().await.unwrap(), 1_000);
    let logged: Vec<(i32, String, bool)> = db
        .query_log(
            &format!(
                "SELECT exception_code, Settings['workload'], memory_usage > {LIMIT} FROM system.query_log \
                 WHERE type != 'QueryStart' AND current_database = ? AND startsWith(query, 'INSERT INTO dst') \
                 ORDER BY event_time_microseconds"
            ),
            2,
        )
        .await;
    assert_eq!(logged.len(), 2, "{logged:?}");
    assert_eq!((logged[0].0, logged[0].1.as_str()), (241, "jobs"));
    assert_eq!(logged[1], (0, String::new(), true));
}

// Property (race): two statements of one kind at once each run with an id of their own; the engine refuses a query
// whose id runs (code 216), so with one id the second would fail. The first holds until the test kills it. Source of
// truth: `system.processes` and `system.query_log` as the admin user.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn job_query_same_kind_at_once() {
    let db = TempDb::new().await;
    let start = format!("{}same.", prefix(&db));
    let first = db
        .store()
        .job_query(
            "SELECT count() FROM numbers(600) WHERE sleepEachRow(0.1) = 0 SETTINGS max_block_size = 1",
            "same",
        )
        .unwrap();
    let (held, (running, second)) = tokio::join!(first.fetch_one::<u64>(), async {
        let running: String = within("the first statement runs", async {
            loop {
                let ids: Vec<String> = db
                    .clickhouse()
                    .query("SELECT query_id FROM system.processes WHERE startsWith(query_id, ?)")
                    .bind(&start)
                    .fetch_all()
                    .await
                    .unwrap();
                if let Some(id) = ids.into_iter().next() {
                    break id;
                }
            }
        })
        .await;
        let second: u64 = db
            .store()
            .job_query("SELECT toUInt64(7)", "same")
            .unwrap()
            .fetch_one()
            .await
            .unwrap();
        db.clickhouse()
            .query("KILL QUERY WHERE query_id = ? SYNC")
            .bind(&running)
            .execute()
            .await
            .unwrap();
        (running, second)
    });
    assert_eq!(second, 7);
    let e = held.unwrap_err().to_string();
    assert!(e.contains("QUERY_WAS_CANCELLED"), "{e}");
    let logged = finished(&db, "SELECT toUInt64(7)", 1).await;
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert!(bulk_id_of(&db, "same", &running), "{running}");
    assert!(bulk_id_of(&db, "same", &logged[0].0), "{logged:?}");
    assert_ne!(logged[0].0, running);
}

// Property (hostile input): a kind with `:` (its ids would not be found by the cancel), an empty kind, a kind with a
// space, an upper-case letter, a `/` or a non-ASCII letter is refused before any statement exists, with an error that
// names the kind; no statement of the database runs with a bulk id but the one sent after them with a good kind. Source
// of truth: `system.query_log` as the admin user, read once the good statement is logged.
#[tokio::test]
async fn job_query_kind_refused() {
    let db = TempDb::new().await;
    for kind in ["a:b", "", "a b", "A", "a/b", "é"] {
        let Err(e) = db.store().job_query("SELECT 1", kind) else {
            panic!("kind {kind:?} taken");
        };
        assert!(e.to_string().contains(&format!("{kind:?}")), "{e}");
        assert_eq!(e.exit_code(), 1, "{e}");
    }
    let one: u8 = db
        .store()
        .job_query("SELECT 1", "ok")
        .unwrap()
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(one, 1);
    let ids: Vec<String> = db
        .query_log(
            "SELECT query_id FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? \
             AND startsWith(query_id, 'bulk:')",
            1,
        )
        .await;
    assert_eq!(ids.len(), 1, "{ids:?}");
    assert!(bulk_id_of(&db, "ok", &ids[0]), "{ids:?}");
}

// Property (restricted): a store whose ClickHouse URL names no database runs in the default database of its user, whose
// name the store does not know, so the id of a job statement would name no database that the cancel reads: `job_query`
// refuses, as a configuration error (exit 2) that names the form of the URL. Source of truth: the URL of the test
// engine without its database.
#[tokio::test]
async fn job_query_needs_a_database() {
    let db = TempDb::new().await;
    let ch = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
    let store = Store::connect(&ch, &db.postgres_url()).await.unwrap();
    let Err(e) = store.job_query("SELECT 1", "read") else {
        panic!("a store with no database took a job statement");
    };
    assert!(e.to_string().contains("names no database"), "{e}");
    assert_eq!(e.exit_code(), 2, "{e}");
}
