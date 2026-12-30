//! The file `statistics.sql`: a table that changed is made new and counted again, and every other one keeps its rows
//! (docs/spec/data.md#statistics-file).

use std::time::Duration;

use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::migrations::{
    self, FileState, Files, MigrateDoc, Mode, Options, STATISTICS, Step, statements,
};
use bigbrotr_store::ops::doctor;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::{Error, Store};

/// The statement of `STATISTICS` that makes `table`.
fn statement(table: &str) -> &'static str {
    let head = format!("CREATE TABLE IF NOT EXISTS {table} (");
    statements(STATISTICS)
        .into_iter()
        .find(|s| s.contains(&head))
        .unwrap()
}

/// `STATISTICS` with `from` of the statement of `table`, which has it once, as `to`.
fn with(table: &str, from: &str, to: &str) -> String {
    let one = statement(table);
    assert_eq!(one.matches(from).count(), 1, "{table}: {from}");
    STATISTICS.replacen(one, &one.replace(from, to), 1)
}

/// `STATISTICS` without `table`.
fn without(table: &str) -> String {
    STATISTICS.replacen(&format!("{};", statement(table)), "", 1)
}

/// The end of the statement of `kind_day` that a build with another key of its rows has.
const KEY: (&str, &str) = ("ORDER BY (day, kind, ins)", "ORDER BY (kind, day, ins)");

async fn run(store: &Store, statistics: &str) -> Result<MigrateDoc, Error> {
    let o = Options {
        files: Files {
            statistics: Some(statistics),
            ..Files::BINARY
        },
        ..Options::new()
    };
    migrations::run(store, &o).await
}

async fn ch(db: &TempDb, sql: &str) {
    let done = db.clickhouse().query_raw(sql).execute().await;
    done.unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// An event with its sighting, and the numbers of three tables of the statistics, each up to the day 20796.
async fn counted(db: &TempDb) {
    for sql in [
        "INSERT INTO events (kind, pubkey, created_at, id, level, ins) \
         VALUES (1, repeat('a', 32), 1700000000, repeat('b', 32), 'full', 20796)",
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         VALUES (1700000000, repeat('b', 32), 1, 'live', 0, now64(3), 20796, 1)",
        "INSERT INTO kind_day (day, kind, ins, n) VALUES (toDate(1700000000), 1, 20796, 1)",
        "INSERT INTO relay_day (day) VALUES (toDate(1700000000))",
        "INSERT INTO author_volume_month (month) VALUES (toDate(1698796800))",
        "INSERT INTO derived_state (tbl, done_ins, epoch, state) SELECT arrayJoin(['kind_day', 'relay_day', \
           'author_volume_month']), 20796, 1, 'ok'",
    ] {
        ch(db, sql).await;
    }
    let sql = "INSERT INTO derived (tbl, done_ins, epoch, state, updated) SELECT t, 20796, 1, 'ok', now() \
               FROM unnest(ARRAY['kind_day', 'relay_day', 'author_volume_month']) t";
    db.postgres().batch_execute(sql).await.unwrap();
}

/// The rows of each table that has some, without the two ledgers of the files and the copy of the states.
async fn rows(db: &TempDb) -> Vec<(String, u64)> {
    db.clickhouse()
        .query(
            "SELECT name, assumeNotNull(total_rows) FROM system.tables WHERE database = currentDatabase() \
             AND total_rows > 0 AND name NOT IN ('schema_views', 'schema_statistics', 'derived_state') ORDER BY name",
        )
        .fetch_all()
        .await
        .unwrap()
}

/// The state and the last day of each table that has one, as PostgreSQL and as its copy in ClickHouse have them, and the
/// jobs that wait.
async fn states(db: &TempDb) -> (Vec<(String, String, i32)>, Vec<String>) {
    let pg = db.postgres();
    let sql = "SELECT tbl, state::text, done_ins::integer FROM derived ORDER BY tbl";
    let states: Vec<(String, String, i32)> = (pg.query(sql, &[]).await.unwrap().iter())
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    let copy: Vec<(String, String, i32)> = db
        .clickhouse()
        .query(
            "SELECT tbl, toString(argMax(state, updated)), toInt32(argMax(done_ins, updated)) FROM derived_state \
             GROUP BY tbl ORDER BY tbl",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(states, copy);
    let sql = "SELECT name FROM job WHERE state = 'queued' ORDER BY name";
    let jobs = pg.query(sql, &[]).await.unwrap();
    (states, jobs.iter().map(|r| r.get(0)).collect())
}

fn state(tbl: &str, state: &str, done_ins: i32) -> (String, String, i32) {
    (tbl.to_owned(), state.to_owned(), done_ins)
}

/// The key of `kind_day` in the engine.
async fn key(db: &TempDb) -> String {
    let sql = "SELECT sorting_key FROM system.tables WHERE database = currentDatabase() AND name = 'kind_day'";
    db.clickhouse().query(sql).fetch_one().await.unwrap()
}

// Property: a build with another statement of one table makes that table new and says that it, and the table made from
// it, wait for a count; the record and the numbers of every other table stay. The table made from it shows its numbers
// until they are counted, and the build before goes back the same way. Source of truth: the tables of the system and the
// rows of `derived` and `job` before and after.
#[tokio::test]
async fn only_what_changed_is_made_new() {
    let db = TempDb::unmigrated().await;
    migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    counted(&db).await;
    let mut held = rows(&db).await;
    let other = with("kind_day", KEY.0, KEY.1);
    let doc = run(db.store(), &other).await.unwrap();
    assert!(doc.applied.is_empty(), "{doc:?}");
    assert_eq!(doc.statistics, FileState::Applied);
    assert_eq!(doc.counted_again, ["author_volume_month", "kind_day"]);
    held.retain(|(name, _)| name != "kind_day");
    assert_eq!(rows(&db).await, held);
    assert_eq!(key(&db).await, "kind, day, ins");
    let (after, jobs) = states(&db).await;
    let wanted = [
        state("author_volume_month", "rebuilding", 20796),
        state("kind_day", "rebuilding", 0),
        state("relay_day", "ok", 20796),
    ];
    assert_eq!(after, wanted);
    assert_eq!(jobs, ["rebuild:author_volume_month", "rebuild:kind_day"]);

    let again = run(db.store(), &other).await.unwrap();
    assert_eq!(again.statistics, FileState::Current);
    let waits = migrations::migrate(db.store(), Mode::Check).await.unwrap();
    assert_eq!(waits, [Step::Statistics]);
    let back = migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    assert_eq!(back, [Step::Statistics]);
    assert_eq!(key(&db).await, "day, kind, ins");
    assert_eq!(rows(&db).await, held);
    assert_eq!(states(&db).await, (after, jobs));
}

// Property: a table that was made new hides from a visitor what the one before hid: the grant and the row policy hold by
// the name of the table. Source of truth: the rows that the user `reader_public` of this test gets, one of a kind that
// docs/spec/security.md#public-mode hides, and one that it does not.
#[tokio::test]
async fn a_table_made_new_hides_what_it_hid() {
    let db = TempDb::new().await;
    let visitor = db.reader_public().await;
    let doc = run(
        db.store(),
        &with(
            "list_span",
            "(kind, target, author,",
            "(kind, author, target,",
        ),
    )
    .await
    .unwrap();
    assert_eq!(doc.statistics, FileState::Applied);
    ch(&db, "INSERT INTO list_span (kind) VALUES (4), (3)").await;
    let sql = "SELECT toUInt32(kind) FROM list_span ORDER BY kind";
    let all: Vec<u32> = db.clickhouse().query(sql).fetch_all().await.unwrap();
    let reads = db.clickhouse_as(&visitor);
    let seen: Vec<u32> = reads.query(sql).fetch_all().await.unwrap();
    assert_eq!((all, seen), (vec![3, 4], vec![3]));
}

// Property: a run that stops after it made a table new leaves no empty table that is `ok`: the table waits for its count,
// a role of both builds waits for `migrate`, `status` and `doctor` name that command, and the next run of either build
// makes the rest. Source of truth: the rows of `derived` and the fix of each answer.
#[tokio::test]
async fn a_stop_in_the_middle_ends_in_a_count() {
    let db = TempDb::unmigrated().await;
    migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    counted(&db).await;
    let mut held = rows(&db).await;
    held.retain(|(name, _)| name != "kind_day");
    // The tables go in the order of their names, and the engine refuses the second one.
    let second = statement("relay_day");
    let both =
        with("kind_day", KEY.0, KEY.1).replacen(second, &second.replace("UInt32", "NoType"), 1);
    let e = run(db.store(), &both).await.unwrap_err();
    assert!(e.to_string().contains("make the table relay_day"), "{e}");
    assert_eq!(key(&db).await, "kind, day, ins");
    let (after, jobs) = states(&db).await;
    assert!(
        after.contains(&state("kind_day", "rebuilding", 0)),
        "{after:?}"
    );
    assert!(
        after.contains(&state("relay_day", "rebuilding", 0)),
        "{after:?}"
    );
    assert!(jobs.contains(&"rebuild:kind_day".to_owned()), "{jobs:?}");

    let (password, at) = (db.clickhouse_password(), db.clickhouse_addr());
    let url = format!("http://reader:{password}@{at}/{}", db.name());
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let why = migrations::refused(&c, Some(&url)).await.unwrap();
    assert_eq!(why.problem().fix, ["bigbrotr migrate"], "{why}");
    let args = doctor::Args::waiting(Duration::from_secs(5));
    let doc = doctor::run_with(db.store(), args).await.unwrap();
    let fixes: Vec<&String> = doc.findings.iter().flat_map(|f| &f.fix).collect();
    assert_eq!(fixes, ["bigbrotr migrate"], "{doc:?}");

    let back = migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    assert_eq!(back, [Step::Statistics]);
    assert_eq!(key(&db).await, "day, kind, ins");
    held.retain(|(name, _)| name != "relay_day");
    assert_eq!(rows(&db).await, held);
    assert_eq!(states(&db).await, (after, jobs));
    assert!(migrations::refused(&c, Some(&url)).await.is_none());
}

// Property: a first run that stopped leaves no table of its build to another one: the next build makes each table by its
// own statement. Source of truth: the key of the table that the first run had made.
#[tokio::test]
async fn a_first_run_that_stopped_leaves_no_table() {
    let db = TempDb::unmigrated().await;
    let second = statement("relay_day");
    let both =
        with("kind_day", KEY.0, KEY.1).replacen(second, &second.replace("UInt32", "NoType"), 1);
    run(db.store(), &both).await.unwrap_err();
    assert_eq!(key(&db).await, "kind, day, ins");
    let doc = run(db.store(), STATISTICS).await.unwrap();
    assert!(
        doc.applied.is_empty() && doc.counted_again.is_empty(),
        "{doc:?}"
    );
    assert_eq!(key(&db).await, "day, kind, ins");
}

// Property: a run ends the wait also when the clock of the host was ahead at the run before and is right now. Source of
// truth: the run of a day later, written here, whose `kind_day` another build made.
#[tokio::test]
async fn a_clock_set_back_ends_the_wait() {
    let db = TempDb::unmigrated().await;
    migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    ch(
        &db,
        "INSERT INTO schema_statistics SELECT now64(6) + INTERVAL 1 DAY, name, \
         if(name = 'kind_day', 'of another build', sha256), columns FROM schema_statistics",
    )
    .await;
    let done = migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    assert_eq!(done, [Step::Statistics]);
    let waits = migrations::migrate(db.store(), Mode::Check).await.unwrap();
    assert_eq!(waits, []);
}

// Property: a rebuild or a prune that a person started, which holds no schema lock, holds the tables off: `migrate` says
// so and changes nothing, and goes on when it has ended. Source of truth: the locks of these commands
// (docs/spec/statistics.md#rebuild, docs/spec/data.md#prune-stats), held here by their names.
#[tokio::test]
async fn a_count_by_hand_holds_the_tables_off() {
    let db = TempDb::unmigrated().await;
    migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    counted(&db).await;
    let (held, before) = (rows(&db).await, states(&db).await);
    let other = with("kind_day", KEY.0, KEY.1);
    let pg = db.postgres();
    for lock in ["prune", "day_job", "day_pass"] {
        let of = |what: &str| format!("SELECT pg_advisory_{what}(hashtext('{lock}')::bigint)");
        pg.batch_execute(&of("lock")).await.unwrap();
        let e = run(db.store(), &other).await.unwrap_err();
        assert!(matches!(e, Error::MigrateRefused { .. }), "{lock}: {e}");
        assert!(e.to_string().ends_with("nothing was changed"), "{e}");
        assert_eq!(
            (rows(&db).await, states(&db).await),
            (held.clone(), before.clone())
        );
        let waits = migrations::migrate(db.store(), Mode::Check).await.unwrap();
        assert_eq!(waits, []);
        pg.batch_execute(&of("unlock")).await.unwrap();
    }
    let doc = run(db.store(), &other).await.unwrap();
    assert_eq!(doc.statistics, FileState::Applied);
}

// Property: a table that the file has no more goes with the tables of its steps, its state and its job, and what was made
// from it is counted again. Source of truth: the tables of the system and the rows of `derived` and `job`.
#[tokio::test]
async fn a_table_that_is_no_more_goes_with_its_state() {
    let db = TempDb::unmigrated().await;
    migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    counted(&db).await;
    ch(&db, "CREATE TABLE kind_day_next AS kind_day").await;
    let sql = "INSERT INTO job (name, args, state) VALUES ('rebuild:kind_day', '{}', 'queued')";
    db.postgres().batch_execute(sql).await.unwrap();

    let doc = run(db.store(), &without("kind_day")).await.unwrap();
    assert_eq!(doc.counted_again, ["author_volume_month"]);
    let sql = "SELECT count() FROM system.tables WHERE database = currentDatabase() AND startsWith(name, 'kind_day')";
    let left: u64 = db.clickhouse().query(sql).fetch_one().await.unwrap();
    assert_eq!(left, 0);
    let (after, jobs) = states(&db).await;
    let wanted = [
        state("author_volume_month", "rebuilding", 20796),
        state("relay_day", "ok", 20796),
    ];
    assert_eq!(after, wanted);
    assert_eq!(jobs, ["rebuild:author_volume_month"]);
}

// Property: while the record holds the numbers of a removed month as rows of a table, a build with other columns of that
// table, and one without it, is refused before anything changed, with the table, the month and the two ways; one with
// another key is not, for the rows fit it. Source of truth: the tables of the system before, and the row of `prune_stats`.
#[tokio::test]
async fn the_numbers_of_a_removed_month_hold_their_columns() {
    let db = TempDb::unmigrated().await;
    migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    counted(&db).await;
    let copy = "INSERT INTO prune_stats (tbl, month, at, rows) VALUES ('kind_day', 202211, 1, 1)";
    ch(&db, copy).await;
    let (held, before) = (rows(&db).await, states(&db).await);
    for other in [
        with("kind_day", ") ENGINE", ", more UInt8\n) ENGINE"),
        without("kind_day"),
    ] {
        let e = run(db.store(), &other).await.unwrap_err();
        assert!(matches!(e, Error::MigrateRefused { .. }), "{e}");
        let said = e.to_string();
        assert!(said.contains("kind_day (2022-11)"), "{said}");
        assert!(said.ends_with("nothing was changed"), "{said}");
        let fix = e.problem().fix;
        assert!(
            fix[0].contains("the compose.yaml that ran before"),
            "{fix:?}"
        );
        let gives_up = "bigbrotr rebuild kind_day --drop-removed --confirm=kind_day";
        assert_eq!(fix[2..], [gives_up], "{fix:?}");
        assert_eq!(
            (rows(&db).await, states(&db).await),
            (held.clone(), before.clone())
        );
        assert_eq!(
            migrations::migrate(db.store(), Mode::Check).await.unwrap(),
            []
        );
    }
    let doc = run(db.store(), &with("kind_day", KEY.0, KEY.1))
        .await
        .unwrap();
    assert_eq!(doc.statistics, FileState::Applied);
}
