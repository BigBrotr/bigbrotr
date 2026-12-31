//! The reference of the `bb.*` views and its committed file `migrations/clickhouse/SCHEMA.md`
//! (docs/spec/api.md#sql-views, docs/spec/code.md#migrations).

use std::path::Path;
use std::time::Duration;

use bigbrotr_store::migrations::list;
use bigbrotr_store::migrations::schema::{View, ViewColumn, declared, docs, views};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::{Engine, Error};
use tokio::time::timeout;

use crate::statistics::V08;

/// A guard against a hang only: every wait here ends on a fact long before it.
const HANG: Duration = Duration::from_secs(120);

/// The key of the schema lock of `migrate`, "bbschema" (crates/store/src/migrations/lock.rs).
const SCHEMA_LOCK: i64 = 0x6262_7363_6865_6d61;

/// The words that nothing prints for a number of the tables of v0.8, in lower case (docs/spec/statistics.md#v08).
const REFUSED_V08: [&str; 5] = [
    "propagation",
    "censorship",
    "evidence",
    "lost from nostr",
    "availability",
];

fn committed() -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations/clickhouse/SCHEMA.md"),
    )
    .unwrap()
}

/// `None` when `generated` equals `file`; else the failure, with the first line that differs.
fn stale(generated: &str, file: &str) -> Option<String> {
    if generated == file {
        return None;
    }
    let (n, (g, f)) = generated
        .lines()
        .chain(std::iter::repeat(""))
        .zip(file.lines().chain(std::iter::repeat("")))
        .enumerate()
        .find(|(_, (g, f))| g != f)
        .unwrap_or((0, ("", "")));
    Some(format!(
        "migrations/clickhouse/SCHEMA.md differs from the comments of the views and bb.help at line {}:\n  generated: {g}\n  \
         committed: {f}\nWrite it again: bigbrotr schema docs > migrations/clickhouse/SCHEMA.md, on a migrated database",
        n + 1
    ))
}

/// Each view and column without a comment, as `bb.view` or `bb.view.column`, and each view with no column list.
fn uncommented(views: &[View]) -> Vec<String> {
    let mut out = Vec::new();
    for v in views {
        if v.comment.trim().is_empty() {
            out.push(format!("bb.{}", v.name));
        }
        if v.columns.is_empty() {
            out.push(format!("bb.{}: no column list", v.name));
        }
        for c in &v.columns {
            if c.comment.trim().is_empty() {
                out.push(format!("bb.{}.{}", v.name, c.name));
            }
        }
    }
    out
}

// Property: the committed SCHEMA.md is the text that the comments of the migrated views and the rows of `bb.help` give,
// as the user reader reads them, and every view and column has a comment. A changed view comment without the file written again fails.
// The text of a view of v0.8 holds no word that its numbers do not claim.
// Source of truth: the committed file, the comment written here into the engine, and the words of
// docs/spec/statistics.md#v08.
#[tokio::test]
async fn schema_md_is_fresh() {
    let db = TempDb::with_views().await;
    let reader = db.store_as(&db.reader().await).await;
    let read = views(&reader).await.unwrap();
    assert_eq!(uncommented(&read), Vec::<String>::new());
    let text = docs(&reader).await.unwrap();
    if let Some(failure) = stale(&text, &committed()) {
        panic!("{failure}");
    }
    for view in V08 {
        let section = text
            .split("\n## bb.")
            .find(|s| s.lines().next() == Some(view));
        let section = section.unwrap().to_lowercase();
        for word in REFUSED_V08 {
            assert!(!section.contains(word), "bb.{view}: {word}");
        }
    }

    db.clickhouse()
        .query_raw(&format!(
            "ALTER TABLE {}.bb_event MODIFY COMMENT 'A comment that no file holds.'",
            db.name()
        ))
        .execute()
        .await
        .unwrap();
    let failure = stale(&docs(&reader).await.unwrap(), &committed()).unwrap();
    assert!(
        failure.contains("A comment that no file holds."),
        "{failure}"
    );
}

// Property: the page "question → view" of the guide has the rows of the specification, one per question and in its
// order, and a line of it that starts with a cell is such a row. Each view that a row of v0.3 or v0.4 names is in
// SCHEMA.md; a view of a later release can still be missing. Source of truth: the table of
// docs/spec/api.md#sql-questions, and SCHEMA.md.
#[test]
fn question_page_has_each_question() {
    let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs");
    let rows = |text: &str| -> Vec<String> {
        let rows = text.lines().filter(|l| l.starts_with("| "));
        rows.map(str::to_owned).collect()
    };
    let api = std::fs::read_to_string(docs.join("spec/api.md")).unwrap();
    let (_, spec) = api.split_once("<a id=\"sql-questions\"></a>").unwrap();
    let (spec, _) = spec.split_once("<a id=").unwrap();
    let page = std::fs::read_to_string(docs.join("guide/sql-questions.md")).unwrap();
    let of_page = rows(&page);
    assert_eq!(of_page, rows(spec)[1..]);
    assert!(of_page.len() > 30, "{of_page:?}");
    let schema = committed();
    let ready = |row: &&String| row.ends_with("| v0.3 |") || row.ends_with("| v0.4 |");
    for row in of_page.iter().filter(ready) {
        let words = row.split(|c: char| !(c.is_ascii_alphanumeric() || "._*".contains(c)));
        for view in words.filter(|w| w.starts_with("bb.") && !w.ends_with('*')) {
            assert!(schema.contains(&format!("\n## {view}\n")), "{view}: {row}");
        }
    }
}

// Property: the views whose section of SCHEMA.md says `Slow:` are those that the question page of the SQL reference
// marks slow, and each of them is a scan view. Source of truth: the table of docs/spec/api.md#sql-questions.
#[test]
fn slow_views_are_those_of_the_question_page() {
    let api = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/spec/api.md");
    let api = std::fs::read_to_string(api).unwrap();
    let page = api.split("<a id=\"sql-questions\"></a>").nth(1).unwrap();
    let page = page.split("<a id=").next().unwrap();
    let mut marked: Vec<String> = Vec::new();
    for line in page.lines() {
        let cells: Vec<&str> = line.split(" | ").collect();
        if let [_, views, speed, _] = cells.as_slice()
            && speed.starts_with("slow: ")
        {
            let names = views.split('`').filter(|w| w.starts_with("bb."));
            marked.extend(names.map(str::to_owned));
        }
    }
    marked.sort();
    marked.dedup();
    let text = committed();
    let slow: Vec<String> = text
        .split("\n## ")
        .skip(1)
        .filter(|section| section.contains("Slow: "))
        .map(|section| {
            assert!(section.contains("\n\nScan view.\n\n"), "{section}");
            assert!(
                section.contains("\n\nCost: slow: always with "),
                "{section}"
            );
            section.lines().next().unwrap().to_owned()
        })
        .collect();
    assert_eq!(slow, marked);
    assert_eq!(slow, ["bb.event", "bb.session", "bb.sighting"]);
}

// Property (restricted): the user reader, with only its grants, reads the same views as the admin user, and `bb.` and
// `bigbrotr.` in a comment read as the migration wrote them, not as the names of the test database. A user that may
// read the ledger and no view gets the refusal of the engine, never a short reference. Source of truth: the admin
// read of the same database, the text of migrations/clickhouse/0001_record.sql, and the grants written here.
#[tokio::test]
async fn reader_reads_what_admin_reads() {
    let db = TempDb::with_views().await;
    let reader = db.store_as(&db.reader().await).await;
    let read = views(&reader).await.unwrap();
    assert_eq!(read, views(db.store()).await.unwrap());
    assert_eq!(read.len(), 79);
    let event = read.iter().find(|v| v.name == "event").unwrap();
    assert!(
        event.comment.contains("one id is bb.event_by_id."),
        "{}",
        event.comment
    );
    let help = event.help.as_ref().unwrap();
    assert_eq!(
        (help.view.as_str(), help.family.as_str()),
        ("bb.event", "scan")
    );
    assert!(help.example.contains(" FROM bb.event WHERE "), "{help:?}");
    let latest = read
        .iter()
        .find(|v| v.name == "relay_check_latest")
        .unwrap();
    assert!(
        latest.comment.contains(": bigbrotr.checks, with DISTINCT,"),
        "{}",
        latest.comment
    );
    assert!(!docs(&reader).await.unwrap().contains(db.name()));

    // A user that reads the ledgers, the marks and the macros and no view: the engine refuses it the list of the views.
    let user = db.own("ledger");
    for sql in [
        format!(
            "CREATE USER {user} IDENTIFIED WITH sha256_password BY '{}'",
            db.clickhouse_password()
        ),
        format!("GRANT SELECT ON {}.schema_migrations TO {user}", db.name()),
        format!("GRANT SELECT ON {}.schema_views TO {user}", db.name()),
        format!("GRANT SHOW TABLES ON {}.* TO {user}", db.name()),
        format!("GRANT SELECT ON system.macros TO {user}"),
        format!("GRANT SELECT ON system.user_directories TO {user}"),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
    let refused = views(&db.store_as(&user).await).await;
    db.clickhouse()
        .query_raw(&format!("DROP USER {user}"))
        .execute()
        .await
        .unwrap();
    let e = refused.unwrap_err();
    assert!(e.to_string().contains("ACCESS_DENIED"), "{e}");
    assert!(e.to_string().contains("bb.help"), "{e}");
}

// Property: the columns read from the CREATE text of each view equal the columns of system.columns, in order, for
// every view that system.columns lists (it lists no parametric view). Source of truth: system.columns of the engine.
#[tokio::test]
async fn declared_columns_equal_system_columns() {
    let db = TempDb::with_views().await;
    let rows: Vec<(String, String)> = db
        .clickhouse()
        .query(
            "SELECT name, create_table_query FROM system.tables WHERE database = currentDatabase() \
             AND engine = 'View' AND startsWith(name, 'bb_') AND empty(parameterized_view_parameters)",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(rows.len(), 67);
    for (name, create) in rows {
        let listed: Vec<(String, String, String)> = db
            .clickhouse()
            .query(
                "SELECT name, type, comment FROM system.columns WHERE database = currentDatabase() AND table = ? \
                 ORDER BY position",
            )
            .bind(&name)
            .fetch_all()
            .await
            .unwrap();
        let read: Vec<(String, String, String)> = declared(&create)
            .unwrap()
            .into_iter()
            .map(|c| (c.name, c.ty, c.comment))
            .collect();
        assert_eq!(read, listed, "{name}");
    }
}

// Property (hostile): a view whose comments hold Markdown and table syntax, quotes, back slashes and line ends keeps
// them inside its own section: the other sections, the table and its rows stay whole and the text reads back. A view
// with no comment and a lookup view that declares no column are shown so, and named as missing; a view that `bb.help`
// does not list says so. Source of truth: the sections written here by hand from the CommonMark escapes.
#[tokio::test]
async fn hostile_comments_stay_in_their_cell() {
    let db = TempDb::with_views().await;
    let name = db.name();
    for sql in [
        format!(
            "CREATE VIEW {name}.bb_hostile (`a|b` String COMMENT 'x | y\\n# not a heading\\n```\\n<!-- rest', \
             `c` Enum8('p|q' = 1) COMMENT '1. it''s \\\\ [l](u) **b**') \
             COMMENT '- starts a list | ends a cell' AS SELECT 'v' AS `a|b`, 'p|q' AS c"
        ),
        format!("CREATE VIEW {name}.bb_bare AS SELECT 1 AS a"),
        format!("CREATE VIEW {name}.bb_lookup_bare AS SELECT {{p:UInt8}} AS a"),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
    let reader = db.store_as(&db.reader().await).await;
    let read = views(&reader).await.unwrap();
    assert_eq!(
        uncommented(&read),
        [
            "bb.bare",
            "bb.bare.a",
            "bb.lookup_bare",
            "bb.lookup_bare: no column list"
        ]
    );
    assert_eq!(
        read.iter().find(|v| v.name == "hostile").unwrap().columns,
        [
            ViewColumn {
                name: "a|b".into(),
                ty: "String".into(),
                comment: "x | y\n# not a heading\n```\n<!-- rest".into(),
            },
            ViewColumn {
                name: "c".into(),
                ty: "Enum8('p|q' = 1)".into(),
                comment: "1. it's \\ [l](u) **b**".into(),
            },
        ]
    );

    let text = docs(&reader).await.unwrap();
    let section = |view: &str| {
        let head = format!("\n## bb.{view}\n");
        let at = text.find(&head).unwrap() + 1;
        let end = text[at + head.len()..]
            .find("\n## ")
            .map_or(text.len(), |e| at + head.len() + e);
        text[at..end].to_owned()
    };
    assert_eq!(
        section("hostile"),
        "## bb.hostile\n\nNot in bb.help.\n\n\
         \\- starts a list \\| ends a cell\n\n\
         | Column | Type | Comment |\n|---|---|---|\n\
         | a\\|b | String | x \\| y<br># not a heading<br>\\`\\`\\`<br>&lt;!-- rest |\n\
         | c | Enum8('p\\|q' = 1) | 1\\. it's \\\\ [l]\\(u) \\*\\*b\\*\\* |\n"
    );
    assert_eq!(
        section("bare"),
        "## bb.bare\n\nNot in bb.help.\n\nNo comment.\n\n\
         | Column | Type | Comment |\n|---|---|---|\n| a | UInt8 | No comment. |\n"
    );
    assert!(
        section("lookup_bare")
            .starts_with("## bb.lookup_bare\n\nNot in bb.help.\n\nNo comment.\n\nNo column list")
    );
    // 79 views of the migrations and the 3 of this test, each one heading; no line of the text starts a block that
    // the generator did not write.
    assert_eq!(text.lines().filter(|l| l.starts_with("## ")).count(), 82);
    let mut example = false;
    for line in text.lines() {
        if line.starts_with("```") {
            example = line == "```sql";
            continue;
        }
        assert!(
            example
                || line.is_empty()
                || line.starts_with("# The bb.* views")
                || line.starts_with("## bb.")
                || line.starts_with("| ")
                || line == "|---|---|---|"
                || line.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '\\'),
            "{line}"
        );
    }
}

// Property (race): a migration that holds the schema lock while the reference is asked for makes the read wait, so
// the reference shows the whole migration, never a part of it. Source of truth: pg_locks of PostgreSQL (the read waits
// for the lock) and the two comments written here under the lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_migration_is_read_whole() {
    let db = TempDb::with_views().await;
    let (pg, connection) = tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    // What migrate does while it applies: the lock in exclusive mode.
    pg.execute("SELECT pg_advisory_lock($1)", &[&SCHEMA_LOCK])
        .await
        .unwrap();
    let reader = db.store_as(&db.reader().await).await;
    let read = tokio::spawn(async move { docs(&reader).await });
    timeout(HANG, async {
        loop {
            let waiting: i64 = db
                .postgres()
                .query_one(
                    "SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
                     WHERE l.locktype = 'advisory' AND NOT l.granted \
                       AND a.application_name = 'bigbrotr schema docs' AND a.datname = current_database()",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            if waiting == 1 {
                break;
            }
        }
    })
    .await
    .unwrap();
    for (view, comment) in [
        ("event", "First half of a migration."),
        ("sighting", "Second half of a migration."),
    ] {
        db.clickhouse()
            .query_raw(&format!(
                "ALTER TABLE {}.bb_{view} MODIFY COMMENT '{comment}'",
                db.name()
            ))
            .execute()
            .await
            .unwrap();
    }
    pg.execute("SELECT pg_advisory_unlock($1)", &[&SCHEMA_LOCK])
        .await
        .unwrap();
    let text = timeout(HANG, read).await.unwrap().unwrap().unwrap();
    assert!(text.contains("First half of a migration."));
    assert!(text.contains("Second half of a migration."));
}

// Property (race): on a database that a migration left half done, the reference is refused as behind this binary,
// never written from the half schema. Source of truth: the ClickHouse ledger without the row of its last file and
// with the mark of that file, the state that a file stopped before its row leaves (docs/spec/data.md#migrations).
#[tokio::test]
async fn half_done_migration_is_refused() {
    let db = TempDb::new().await;
    let files = list(Engine::ClickHouse);
    let [earlier @ .., last] = files else {
        panic!("no ClickHouse file")
    };
    // The schema before the last file: 0 with the one schema file.
    let before = earlier.last().map_or(0, |m| m.version);
    db.clickhouse()
        .query("DELETE FROM schema_migrations WHERE version = ?")
        .bind(last.version)
        .execute()
        .await
        .unwrap();
    db.clickhouse()
        .query_raw(&format!(
            "ALTER TABLE schema_migrations MODIFY COMMENT 'applying {} {}'",
            last.full_name(),
            last.sha256()
        ))
        .execute()
        .await
        .unwrap();
    let e = docs(&db.store_as(&db.reader().await).await)
        .await
        .unwrap_err();
    let at = format!("the clickhouse schema is at {before:04}");
    assert!(
        matches!(&e, Error::Behind { details } if details.len() == 1 && details[0].starts_with(&at)),
        "{e}"
    );
}
