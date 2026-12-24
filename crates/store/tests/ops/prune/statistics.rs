//! `prune_stats` (docs/spec/data.md#prune-stats): the copy that a removal of whole months makes of their statistics
//! rows. The rows are random values of every column type, and typed hashes of the engine compare them.

use std::time::SystemTime;

use bigbrotr_store::ops::prune::statistics::{Copied, Kept, Of, TABLES, back, copies};
use bigbrotr_store::pg::rows::derived::{self, Derived, State};

use super::super::clean_stop;
use super::*;

/// The last insert day of the tables of this module, above every insert day of `rows`.
const DONE: i32 = 70;

/// 40 rows of `table` in 2024-11 and 20 in 2025-01, of the insert days 60 to 65 where a row has one, all other columns
/// random. A key can repeat, so a reader sees fewer rows.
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
    let is = |name: &str| table.month.contains(&format!("({name} <")) || table.month == name;
    let values: Vec<String> = columns
        .iter()
        .map(|(name, of)| match (name.as_str(), of.as_str()) {
            ("ins", _) => "toUInt16(60 + number % 6)".to_owned(),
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
    let row = Derived {
        tbl: table.to_owned(),
        done_ins,
        epoch: 1,
        canon,
        canon_removed: None,
        kept_months: Vec::new(),
        rolled: 0,
        state: State::Ok,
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
// row of the first copy. A table that lost its rows since keeps the first one. `prune --provenance` copies the tables
// that count sightings and no other. `prune --before` copies each month apart, also the time before 2020. Source of truth:
// docs/spec/data.md#prune-stats, the rows written here.
#[tokio::test]
async fn the_newest_copy_counts() {
    let (db, _, relays) = setup().await;
    for table in &TABLES {
        rows(&db, table).await;
        built(&db, table.table, DONE, 3).await;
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
    prune::apply(db.store(), gone, Some("2024-12"), false)
        .await
        .unwrap();
    assert_eq!(
        (
            made(Of::Events).await,
            made(Of::Sightings).await,
            made(Of::Samples).await
        ),
        (vec![0], vec![1], vec![0])
    );

    let sql = async |sql: &str| db.clickhouse().query(sql).execute().await.unwrap();
    sql("INSERT INTO kind_day VALUES ('2024-11-20', 1, 80, 0, 0, 5), ('1999-01-01', 1, 66, 2, 9, 0)").await;
    sql("TRUNCATE TABLE relay_day").await;
    built(&db, "relay_day", 0, 3).await;
    let first = of(&db, "relay_day").await;
    let old = synthetic_at(1, 1_000).remove(0);
    let mut writer = db.writer().await;
    let mut again = testkit::epoch(3);
    again.push(copy(&old, relays[0], W_MS), Seen::New);
    testkit::seal(&mut again, SEAL_MS + 60_000, W_MS + 60_000);
    writer.commit(&again).await.unwrap();
    clean_stop(&db).await;
    prune::before(
        db.store(),
        month("2024-12"),
        History::LiveOnly,
        Some("2024-12"),
        false,
    )
    .await
    .unwrap();
    let kinds: Vec<(u32, u16)> = (of(&db, "kind_day").await.iter())
        .map(|copy| (copy.month, copy.done))
        .collect();
    // The rows of the day 80 are in place, and the checkpoint does not name it yet.
    assert_eq!(kinds, [(0, 70), (202_411, 80)]);
    assert_eq!(of(&db, "relay_day").await, first);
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
