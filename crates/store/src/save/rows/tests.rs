use bytes::Bytes;
use futures_util::StreamExt as _;

use super::super::list::good;
use super::super::place::Target;
use super::*;
use crate::tables::{Saved, TABLES};
use crate::testkit::TempDb;
use crate::{Engine, count};

// Property: the next file has about `FILE` bytes whatever the last one had. Source of truth: the sizes, by hand.
#[test]
fn the_next_file_learns_from_the_last() {
    for (take, bytes, next) in [
        (8, FILE, 8),
        (8, FILE / 2, 16),
        (8, 1, 8 * FILE),
        (8, 2 * FILE, 4),
        (1, 20 * FILE, 1),
    ] {
        assert_eq!(
            next_take(take, bytes),
            next,
            "{take} steps of {bytes} bytes"
        );
    }
}

/// The sum of all rows of `table`, whatever their order.
async fn sum(db: &TempDb, table: &str, columns: &[String]) -> (u64, u64) {
    let columns = quoted(columns);
    // As one text: the hash of a row with a NULL is NULL, and the sum leaves it out.
    let sql = format!("SELECT count(), sum(cityHash64(toString(tuple({columns})))) FROM {table}");
    db.clickhouse().query(&sql).fetch_one().await.unwrap()
}

async fn run(db: &TempDb, sql: &str) {
    let done = db.clickhouse().query(sql).execute().await;
    done.unwrap_or_else(|e| panic!("{e}: {}", &sql[..sql.len().min(300)]));
}

// Property: the rows of each table that is saved come back the same from its files, whatever their values, and a table of
// more than one file has each row in one of them. Source of truth: a sum over every column of every row, before and after.
#[tokio::test]
async fn each_table_comes_back_the_same() {
    let db = TempDb::new().await;
    let root = std::env::temp_dir().join(format!("bigbrotr-rows-{}", db.name()));
    let target = Target::folder(root.clone());
    let draft = Draft::begin(&target, "copy".to_owned()).await.unwrap();
    let ours = TABLES
        .iter()
        .filter(|t| t.engine == Engine::ClickHouse && t.saved != Saved::Again);
    let each = ours.map(|t| t.name).map(async |table| {
        let real = Shape::of(db.store(), table).await.unwrap();
        // Without its rules, which refuse random values, and in the order of its index.
        let typed: Vec<String> = real
            .columns
            .iter()
            .map(|(n, t)| format!("`{n}` {t}"))
            .collect();
        let typed = typed.join(", ");
        let of_others: Vec<String> = db
            .clickhouse()
            .query(
                "SELECT format(', `{}` {} MATERIALIZED {}', name, type, default_expression) FROM system.columns \
                 WHERE database = currentDatabase() AND table = ? AND default_kind = 'MATERIALIZED'",
            )
            .bind(table)
            .fetch_all()
            .await
            .unwrap();
        let of_others = of_others.concat();
        for made in ["from", "into"] {
            let sql = format!(
                "CREATE TABLE {table}_{made} ({typed}{of_others}) ENGINE = MergeTree ORDER BY ({}) \
                 SETTINGS allow_nullable_key = 1",
                real.order
            );
            run(&db, &sql).await;
        }
        let plain = plain(&typed).replace('\\', "\\\\").replace('\'', "\\'");
        // Long values in the one table that has to be cut.
        let (rows, long) = if table == "events" {
            (60_000, 900)
        } else {
            (500, 20)
        };
        for part in 0..3 {
            let sql = format!(
                "INSERT INTO {table}_from SELECT * FROM generateRandom('{plain}', {part}, {long}, 3) LIMIT {rows}"
            );
            run(&db, &sql).await;
        }
        let from = Shape::of(db.store(), &format!("{table}_from"))
            .await
            .unwrap();
        let into = Shape::of(db.store(), &format!("{table}_into"))
            .await
            .unwrap();
        let stretch = Stretch {
            from: &from,
            into: &into,
            which: Which::All,
        };
        let saved = save(db.store(), &draft, stretch).await.unwrap();
        assert_eq!(saved.rows, 3 * rows, "{table}");
        assert!(
            table != "events" || saved.files.len() > 3,
            "{:?}",
            saved.files
        );
        assert!(
            saved.files.iter().all(|f| f.bytes < count(MOST)),
            "{:?}",
            saved.files
        );
        for file in &saved.files {
            let bytes: Option<Bytes> = good(&target, "copy", file).await.unwrap();
            load(db.store(), &into, &saved.columns, &[], bytes.unwrap())
                .await
                .unwrap();
        }
        let (before, after) = (
            sum(&db, &from.table, &saved.columns).await,
            sum(&db, &into.table, &saved.columns).await,
        );
        assert_eq!(before, after, "{table}");
    });
    futures_util::stream::iter(each)
        .buffer_unordered(6)
        .collect::<Vec<_>>()
        .await;
    target.remove("").await.unwrap();
}

/// `typed` with no function that joins rows, which `generateRandom` does not know.
fn plain(typed: &str) -> String {
    const JOINS: &str = "SimpleAggregateFunction(";
    let mut plain = typed.to_owned();
    while let Some(at) = plain.find(JOINS) {
        let inside = at + JOINS.len();
        let (mut depth, mut comma, mut end) = (1, None, inside);
        for (i, c) in plain[inside..].char_indices() {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                ',' if depth == 1 && comma.is_none() => comma = Some(inside + i),
                _ => {}
            }
            if depth == 0 {
                end = inside + i;
                break;
            }
        }
        let of = plain[comma.unwrap() + 1..end].trim().to_owned();
        plain.replace_range(at..=end, &of);
    }
    plain
}
