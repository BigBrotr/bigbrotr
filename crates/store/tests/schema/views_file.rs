//! The file `views.sql`: what keeps no row runs again whole when it changed (docs/spec/data.md#views-file), and what makes
//! another table of the record, a sentence about it or a list of the hidden kinds (docs/spec/data.md#fingerprint).

use std::time::Duration;

use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::migrations::{
    self, CLICKHOUSE, FileState, Files, MigrateDoc, Migration, Mode, Options, SchemaLock, Step,
    VIEWS, statements,
};
use bigbrotr_store::ops::doctor;
use bigbrotr_store::testkit::{Manual, TempDb};
use bigbrotr_store::{Error, Store};

/// `text` with `from`, which it has once, as `to`.
fn with(text: &str, from: &str, to: &str) -> String {
    assert_eq!(text.matches(from).count(), 1, "{from}");
    text.replace(from, to)
}

/// The statement of `views.sql` that holds `part`, which no other one holds.
fn statement(part: &str) -> &'static str {
    let mut found = statements(&VIEWS).into_iter().filter(|s| s.contains(part));
    let one = found.next().unwrap();
    assert_eq!(found.next(), None, "{part}");
    one
}

/// `views.sql` as another build has it: a view with another answer, and one view less.
fn another() -> String {
    let gone = statement("CREATE OR REPLACE VIEW bb.relay_list (");
    let text = with(&VIEWS, gone, "SELECT 1");
    with(
        &text,
        "CREATE OR REPLACE VIEW one_time_kinds",
        "CREATE OR REPLACE VIEW of_another_build AS SELECT 7 AS n;\nCREATE OR REPLACE VIEW one_time_kinds",
    )
}

async fn run(store: &Store, views: &str) -> Result<MigrateDoc, Error> {
    let o = Options {
        files: Files {
            views: Some(views),
            ..Files::binary()
        },
        ..Options::new()
    };
    migrations::run(store, &o).await
}

/// The views, the dictionary, the rights and the row policies of the database.
async fn made(db: &TempDb) -> Vec<String> {
    let mut rows: Vec<String> = db
        .clickhouse()
        .query(
            "SELECT concat(name, ' ', create_table_query) FROM system.tables \
             WHERE database = currentDatabase() AND engine IN ('View', 'Dictionary') \
             UNION ALL SELECT concat(assumeNotNull(user_name), ' ', toString(access_type), ' ', ifNull(table, '*'), ' ', \
                                     toString(is_partial_revoke)) \
             FROM system.grants WHERE database = currentDatabase() AND user_name IS NOT NULL \
             UNION ALL SELECT concat('policy ', short_name, ' ', assumeNotNull(table), ' ', ifNull(select_filter, '')) \
             FROM system.row_policies WHERE database = currentDatabase()",
        )
        .fetch_all()
        .await
        .unwrap();
    rows.sort();
    rows
}

/// The rows of each table that has some.
async fn rows(db: &TempDb) -> Vec<(String, u64)> {
    db.clickhouse()
        .query(
            "SELECT name, assumeNotNull(total_rows) FROM system.tables WHERE database = currentDatabase() \
             AND total_rows > 0 AND name != 'schema_views' ORDER BY name",
        )
        .fetch_all()
        .await
        .unwrap()
}

async fn ch(db: &TempDb, sql: &str) {
    let done = db.clickhouse().query_raw(sql).execute().await;
    done.unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// An event with its sighting, and a row of the statistics.
async fn record(db: &TempDb) {
    for sql in [
        "INSERT INTO events (kind, pubkey, created_at, id, level, ins) \
         VALUES (1, repeat('a', 32), 1700000000, repeat('b', 32), 'full', 20796)",
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         VALUES (1700000000, repeat('b', 32), 1, 'live', 0, now64(3), 20796, 1)",
        "INSERT INTO kind_day (day, kind, ins, n) VALUES (toDate(1700000000), 1, 20796, 1)",
    ] {
        ch(db, sql).await;
    }
}

// Property: a build with another `views.sql` keeps every row: `migrate` makes its views, takes away the view that it does
// not name, and leaves the view that a person made and every right. A role of either build finds that it waits for
// `migrate`, never that its record is another one, and the build before goes back the same way. Source of truth: the
// tables of the system before and after, and what `another` changed.
#[tokio::test]
async fn another_file_keeps_every_row() {
    let db = TempDb::unmigrated().await;
    migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    record(&db).await;
    ch(&db, "CREATE VIEW mine AS SELECT count() AS n FROM events").await;
    let (first, held) = (made(&db).await, rows(&db).await);
    assert!(held.contains(&("events".to_owned(), 1)), "{held:?}");

    let doc = run(db.store(), &another()).await.unwrap();
    assert!(
        doc.views == FileState::Applied && doc.applied.is_empty(),
        "{doc:?}"
    );
    assert_eq!(rows(&db).await, held);
    let second = made(&db).await;
    let of = |all: &[String], but: &[String]| -> Vec<String> {
        let only = all.iter().filter(|row| !but.contains(row));
        only.map(|row| row.split(" CREATE").next().unwrap().to_owned())
            .collect()
    };
    assert_eq!(of(&first, &second), ["bb_relay_list"]);
    assert_eq!(of(&second, &first), ["of_another_build"]);
    assert!(second.iter().any(|row| row.starts_with("mine ")));

    let waits = migrations::migrate(db.store(), Mode::Check).await.unwrap();
    assert_eq!(waits, [Step::Views]);
    let back = migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    assert_eq!(back, [Step::Views]);
    assert_eq!(made(&db).await, first);
    assert_eq!(rows(&db).await, held);
    assert_eq!(
        migrations::migrate(db.store(), Mode::Apply).await.unwrap(),
        []
    );
}

// Property: a run ends the wait also when the clock of the host was ahead at the run before and is right now. Source of
// truth: the row of a day later, written here.
#[tokio::test]
async fn a_clock_set_back_ends_the_wait() {
    let db = TempDb::unmigrated().await;
    migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    let ahead = "INSERT INTO schema_views SELECT now64(6) + INTERVAL 1 DAY, 'of another build', []";
    ch(&db, ahead).await;
    let done = migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    assert_eq!(done, [Step::Views]);
    let waits = migrations::migrate(db.store(), Mode::Check).await.unwrap();
    assert_eq!(waits, []);
}

// Property: a view that a stopped first run made goes with the next run, which does not name it, also beside a name of the
// ledger that is no view. Source of truth: the view that `more` adds.
#[tokio::test]
async fn a_view_of_a_stopped_run_goes() {
    let more = "CREATE OR REPLACE VIEW of_another_build AS SELECT 7 AS n;\nSELECT throwIf(1)";
    let db = TempDb::unmigrated().await;
    let left = async || {
        made(&db)
            .await
            .iter()
            .any(|v| v.starts_with("of_another_build "))
    };
    run(db.store(), &format!("{}{more}", *VIEWS))
        .await
        .unwrap_err();
    assert!(left().await);
    let more = "INSERT INTO schema_views SELECT now64(6), '', arrayConcat(argMax(names, applied), \
                ['restricted ON bigbrotr.events']) FROM schema_views";
    ch(&db, more).await;
    migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    assert!(!left().await);
}

// Property: a run that stops at its first statement or in the middle leaves an installation that says what to do:
// `doctor`, and `status`, which asks as the user `reader`, name `bigbrotr migrate` and no error of ClickHouse; a role of
// both builds waits; and the next `migrate` makes what a run with no stop made. Source of truth: the fix of each answer,
// and the tables of the system before the stop.
#[tokio::test]
async fn a_stop_in_the_middle_says_migrate() {
    let db = TempDb::unmigrated().await;
    migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    record(&db).await;
    let reader = db.reader().await;
    let (first, held) = (made(&db).await, rows(&db).await);
    let all = statements(&VIEWS);
    for at in [all[0], all[all.len() / 2]] {
        let stops = with(&VIEWS, at, &format!("SELECT throwIf(1);\n{at}"));
        let e = run(db.store(), &stops).await.unwrap_err();
        assert!(e.to_string().contains("views.sql"), "{e}");
        let waits = migrations::migrate(db.store(), Mode::Check).await.unwrap();
        assert_eq!(waits, [Step::Views]);

        let (password, at) = (db.clickhouse_password(), db.clickhouse_addr());
        let url = format!("http://{reader}:{password}@{at}/{}", db.name());
        let c = Coordination::connect(&db.postgres_url()).await.unwrap();
        let why = migrations::refused(&c, Some(&url)).await.unwrap();
        assert_eq!(why.problem().fix, ["bigbrotr migrate"], "{why}");
        let args = doctor::Args::waiting(Duration::from_secs(5));
        let doc = doctor::run_with(db.store(), args).await.unwrap();
        assert!(!doc.ok && doc.data.is_none(), "{doc:?}");
        let fixes: Vec<&String> = doc.findings.iter().flat_map(|f| &f.fix).collect();
        assert_eq!(fixes, ["bigbrotr migrate"], "{doc:?}");

        let back = migrations::migrate(db.store(), Mode::Apply).await.unwrap();
        assert_eq!(back, [Step::Views]);
        assert_eq!(made(&db).await, first);
        assert_eq!(rows(&db).await, held);
        assert!(migrations::refused(&c, Some(&url)).await.is_none());
    }
}

// Property: a role that runs holds `migrate` off when `views.sql` alone changed, as for a migration: it sees the
// announcement, and what it reads stays until it lets go. Source of truth: the tables of the system while it holds the
// lock, and after.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_role_holds_the_views_off() {
    let db = TempDb::unmigrated().await;
    migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    let first = made(&db).await;
    let holder = SchemaLock::shared(db.store(), "collect").await.unwrap();
    let holder = holder.unwrap();
    let clock = Manual::new(0);
    let views = another();
    let o = Options {
        files: Files {
            views: Some(&views),
            ..Files::binary()
        },
        clock: &clock,
        ..Options::new()
    };
    let mut run = std::pin::pin!(migrations::run(db.store(), &o));
    let mut asked = clock.deadline();
    tokio::select! {
        r = &mut run => panic!("migrate ended with the role still there: {r:?}"),
        _ = asked.wait_for(|d| *d == Some(300_000)) => {}
    }
    let seen = holder.announced().await.unwrap().unwrap();
    assert_eq!(seen.version, "views");
    assert_eq!(made(&db).await, first);
    holder.release().await.unwrap();
    assert_eq!(run.await.unwrap().views, FileState::Applied);
    assert_ne!(made(&db).await, first);
}

/// `migrate --dry-run` of a build whose file of the tables is `sql`.
async fn check(db: &TempDb, sql: String) -> Result<MigrateDoc, Error> {
    let clickhouse = [Migration {
        sql: sql.leak(),
        ..CLICKHOUSE[0]
    }];
    let o = Options {
        files: Files {
            clickhouse: &clickhouse,
            ..Files::binary()
        },
        dry_run: true,
        ..Options::new()
    };
    migrations::run(db.store(), &o).await
}

// Property: another comment, another break of a line and another `COMMENT` of a column are no other schema, and another
// type of a column is one. Source of truth: the change that each case makes.
#[tokio::test]
async fn a_sentence_is_no_other_table() {
    let db = TempDb::unmigrated().await;
    migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    let file = CLICKHOUSE[0].sql;
    let column = "  failed      UInt16           COMMENT 'Failed rounds.',";
    for (to, same) in [
        (
            "  failed UInt16\n   COMMENT 'It''s the rounds; -- that failed.',",
            true,
        ),
        ("  failed UInt16, -- it's the rounds", true),
        ("  failed /* the rounds */ UInt16,", true),
        ("  failed UInt32 COMMENT 'Failed rounds.',", false),
        ("  failures UInt16 COMMENT 'Failed rounds.',", false),
    ] {
        match check(&db, with(file, column, to)).await {
            Ok(doc) => assert!(
                same && doc.pending.is_empty() && doc.views == FileState::Current,
                "{to}"
            ),
            Err(e) => assert!(!same && matches!(e, Error::Changed { .. }), "{to}: {e}"),
        }
    }
}

// Property: the list of the hidden kinds of the binary is a part of each file that has it: a build with the same list is
// the one that made the database, and one that hides one kind more is refused, with what to do, because the tables of the
// record were made with the list before. Source of truth: the list of docs/spec/collect.md#restricted, written here.
#[tokio::test]
async fn one_more_hidden_kind_is_another_schema() {
    let db = TempDb::unmigrated().await;
    migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    let hides = |file: &str, kinds: &str| {
        assert!(file.contains("({restricted_kinds})"));
        file.replace("{restricted_kinds}", kinds)
    };
    let (same, more) = ("4, 78, 1059, 30078", "4, 78, 1059, 9000, 30078");
    let record = CLICKHOUSE[0].sql;
    let doc = check(&db, hides(record, same)).await.unwrap();
    assert!(doc.pending.is_empty());
    let e = check(&db, hides(record, more)).await.unwrap_err();
    assert_eq!(e.exit_code(), 2);
    let e = e.to_string();
    for part in ["migrations/clickhouse/0001_record.sql", "BIGBROTR_DATA"] {
        assert!(e.contains(part), "{e}");
    }
}
