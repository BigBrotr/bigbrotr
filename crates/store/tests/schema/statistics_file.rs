//! The file `statistics.sql`: a table that changed is made new and counted again, and every other one keeps its rows
//! (docs/spec/data.md#statistics-file).

use std::time::Duration;

use bigbrotr_core::kinds::RESTRICTED;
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
        reads: &[("author_volume_month", &["kind_day"])],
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

/// The end of the copy of a removed month of `table`.
fn copy_of(table: &str) -> String {
    format!("INSERT INTO prune_stats (tbl, month, at, rows) VALUES ('{table}', 202211, 1, 1)")
}

/// The rows of each table that has some, without the ledger of the views and the copy of the states.
async fn rows(db: &TempDb) -> Vec<(String, u64)> {
    db.clickhouse()
        .query(
            "SELECT name, assumeNotNull(total_rows) FROM system.tables WHERE database = currentDatabase() \
             AND total_rows > 0 AND name NOT IN ('schema_views', 'derived_state') ORDER BY name",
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
    let db = TempDb::with_views().await;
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
    let reader = db.reader().await;
    let url = format!("http://{reader}:{password}@{at}/{}", db.name());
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
    // `relay_day` was not reached, and is that of this build.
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

// Property: a table with no mark, as an installation from before the marks has them all, is of nobody knows which build:
// each is made new and counted again, also when the run stops between, and none is empty and `ok`. The numbers of a
// removed month hold their columns there too. Source of truth: the rows of `derived` and `job`.
#[tokio::test]
async fn a_table_with_no_mark_is_counted_again() {
    let db = TempDb::unmigrated().await;
    migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    counted(&db).await;
    let marks = "SELECT name FROM system.tables WHERE database = currentDatabase() AND startsWith(comment, 'statistics.sql ')";
    let marked: Vec<String> = db.clickhouse().query(marks).fetch_all().await.unwrap();
    assert_eq!(marked.len(), statements(STATISTICS).len());
    for table in &marked {
        ch(&db, &format!("ALTER TABLE {table} MODIFY COMMENT ''")).await;
    }
    ch(&db, &copy_of("kind_day")).await;
    let more = with("kind_day", ") ENGINE", ", more UInt8\n) ENGINE");
    let e = run(db.store(), &more).await.unwrap_err();
    assert!(e.to_string().contains("kind_day (2022-11)"), "{e}");

    // The tables go in the order of their names, and the engine refuses this one.
    let relay_day = statement("relay_day");
    let stops = STATISTICS.replacen(relay_day, &relay_day.replace("UInt32", "NoType"), 1);
    run(db.store(), &stops).await.unwrap_err();
    let all = ["author_volume_month", "kind_day", "relay_day"];
    let wait = (
        all.map(|table| state(table, "rebuilding", 0)).to_vec(),
        all.map(|table| format!("rebuild:{table}")).to_vec(),
    );
    assert_eq!(states(&db).await, wait);
    let doc = run(db.store(), STATISTICS).await.unwrap();
    assert_eq!(doc.counted_again, ["relay_day"]);
    assert_eq!(states(&db).await, wait);
    let left = migrations::migrate(db.store(), Mode::Check).await.unwrap();
    assert_eq!(left, []);
}

// Property (race): the numbers of a month that a prune copied while `migrate` waited for its lock are not lost. Source of
// truth: the lock of a prune and the row that it leaves, both made here by hand.
#[tokio::test]
async fn a_month_removed_while_migrate_waits_is_seen() {
    let db = TempDb::unmigrated().await;
    migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    counted(&db).await;
    let (held, before) = (rows(&db).await, states(&db).await);
    let more = with("kind_day", ") ENGINE", ", more UInt8\n) ENGINE");
    let pg = db.postgres();
    let lock = "pg_advisory_lock(hashtext('prune')::bigint)";
    pg.batch_execute(&format!("SELECT {lock}")).await.unwrap();
    let prune = async {
        let sql = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
                   AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
        while pg.query_one(sql, &[]).await.unwrap().get::<_, i64>(0) == 0 {
            tokio::task::yield_now().await;
        }
        ch(&db, &copy_of("kind_day")).await;
        let unlock = lock.replace("lock(", "unlock(");
        pg.batch_execute(&format!("SELECT {unlock}")).await.unwrap();
    };
    let (ran, ()) = tokio::join!(run(db.store(), &more), prune);
    let e = ran.unwrap_err();
    assert!(e.to_string().contains("kind_day (2022-11)"), "{e}");
    let mut after = rows(&db).await;
    after.retain(|(name, _)| name != "prune_stats");
    assert_eq!((after, states(&db).await), (held, before));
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

// Property: a table that the file has no more goes with the tables of its steps, its state and its job, and with one that
// the engine left when it stopped in a `CREATE OR REPLACE`; what was made from it is counted again. Source of truth: the
// tables of the system and the rows of `derived` and `job`.
#[tokio::test]
async fn a_table_that_is_no_more_goes_with_its_state() {
    let db = TempDb::unmigrated().await;
    migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    counted(&db).await;
    ch(&db, "CREATE TABLE kind_day_next AS kind_day").await;
    ch(&db, "CREATE TABLE _tmp_replace_a1_b2 AS kind_day").await;
    let sql = "INSERT INTO job (name, args, state) VALUES ('rebuild:kind_day', '{}', 'queued')";
    db.postgres().batch_execute(sql).await.unwrap();

    let doc = run(db.store(), &without("kind_day")).await.unwrap();
    assert_eq!(doc.counted_again, ["author_volume_month"]);
    let sql = "SELECT count() FROM system.tables WHERE database = currentDatabase() \
               AND (startsWith(name, 'kind_day') OR startsWith(name, '_tmp_'))";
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
// another key is not, for the rows fit it. Also of a table that this build keeps no months of. Source of truth: the tables
// of the system before, and the rows of `prune_stats`.
#[tokio::test]
async fn the_numbers_of_a_removed_month_hold_their_columns() {
    let db = TempDb::unmigrated().await;
    migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    counted(&db).await;
    ch(&db, &copy_of("kind_day")).await;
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
    ch(&db, &copy_of("cited_day")).await;
    let e = run(db.store(), &without("cited_day")).await.unwrap_err();
    assert!(e.to_string().contains("cited_day (2022-11)"), "{e}");
    let doc = run(db.store(), &with("kind_day", KEY.0, KEY.1))
        .await
        .unwrap();
    assert_eq!(doc.statistics, FileState::Applied);
}

// Property: a copy of one of these tables that a person made is theirs, though the engine gives it the comment of the
// table that it copies: no role waits for it, and no run takes it, also one of a build that makes the table new or has it
// no more. Source of truth: the row that this test puts into the copy.
#[tokio::test]
async fn a_copy_of_a_person_stays() {
    let db = TempDb::unmigrated().await;
    migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    counted(&db).await;
    ch(&db, "CREATE TABLE my_kind_day AS kind_day").await;
    ch(&db, "INSERT INTO my_kind_day SELECT * FROM kind_day").await;
    let waits = migrations::migrate(db.store(), Mode::Check).await.unwrap();
    assert_eq!(waits, []);
    for file in [with("kind_day", KEY.0, KEY.1), without("kind_day")] {
        let doc = run(db.store(), &file).await.unwrap();
        assert_eq!(doc.statistics, FileState::Applied);
        let mine = ("my_kind_day".to_owned(), 1);
        assert!(rows(&db).await.contains(&mine), "{:?}", rows(&db).await);
        let again = run(db.store(), &file).await.unwrap();
        assert_eq!(again.statistics, FileState::Current);
    }
}

// Property: the mark names the statement that the engine got, in which the list of the hidden kinds of the binary stands:
// with the same list written out a table is current, and with another one it is made new. Source of truth: `RESTRICTED`,
// and what the engine says of a row of a kind that only the other list has.
#[tokio::test]
async fn another_list_of_hidden_kinds_is_another_table() {
    let db = TempDb::unmigrated().await;
    migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    let hidden = |kinds: &str| with("author_kind", "{restricted_kinds}", kinds);
    let same = RESTRICTED.map(|kind| kind.0.to_string()).join(", ");
    let doc = run(db.store(), &hidden(&same)).await.unwrap();
    assert_eq!(doc.statistics, FileState::Current);
    let doc = run(db.store(), &hidden(&format!("{same}, 9")))
        .await
        .unwrap();
    assert_eq!(doc.statistics, FileState::Applied);
    ch(&db, "INSERT INTO author_kind (kind) VALUES (9)").await;
    let sql = "SELECT restricted FROM author_kind";
    let is_hidden: u8 = db.clickhouse().query(sql).fetch_one().await.unwrap();
    assert_eq!(is_hidden, 1);
}
