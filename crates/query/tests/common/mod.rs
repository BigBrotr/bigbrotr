//! The parts that the test files of the query core share: a test database with its relay map, the core as its reader,
//! direct answers, and what a request ran.
// Each test file compiles this module whole and uses a part of it.
#![allow(dead_code, clippy::unwrap_used, clippy::panic)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_query::{Budget, Collect, Event, Filter, Page, Query, ReadError, Relays};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::ops::repair;
use bigbrotr_store::pg::rows::marked_day::{self, Locator};
use bigbrotr_store::testkit::TempDb;

/// The insert day of every body: 2026-11-28.
pub(crate) const INS: i32 = 20_785;
/// `created_at` of the first body of the fixture.
pub(crate) const T0: u64 = 1_796_000_000;
pub(crate) const A1: &str = "1111111111111111111111111111111111111111111111111111111111111111";
/// The budget of a test whose property is an answer: the rows of the operator, and the longest time that `reader` may
/// set for a statement (`max_execution_time`, migrations/clickhouse/0001_record.sql), so no limit of the test's own.
/// The time of a statement on the shared server is no property of an answer: while a disk sync stalls, the whole server
/// waits, `SELECT 1` too, 20 to 30 s measured, and `Budget::OPERATOR` gives a request 10 s.
pub(crate) const ANSWER: Budget = Budget {
    max_time: Duration::from_secs(3_600),
    ..Budget::OPERATOR
};

pub(crate) async fn run(db: &TempDb, sql: &str) {
    db.clickhouse()
        .query(sql)
        .execute()
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// Builds the rows of `locators` for the insert day as maintain does: a mark, then the rebuild of the marked days.
pub(crate) async fn rebuild(db: &TempDb, locators: &[Locator]) {
    for l in locators {
        marked_day::mark(db.postgres(), *l, INS, SystemTime::now())
            .await
            .unwrap();
    }
    repair::rebuild_marked(db.store()).await.unwrap();
}

pub(crate) const ALL: [Locator; 4] = [
    Locator::IdIndex,
    Locator::Tags,
    Locator::ByTime,
    Locator::ByAuthor,
];

/// A migrated test database whose relay map loads: the dictionary `canon` logs in as `canon_loader`
/// (docs/spec/security.md#secrets), made here as the store tests make it, with `SELECT` on the map of this database.
pub(crate) async fn database() -> TempDb {
    let db = TempDb::new().await;
    for sql in [
        "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
        format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name()),
    ] {
        run(&db, &sql).await;
    }
    db
}

/// `json` with `"limit": n` added.
pub(crate) fn with_limit(json: &str, n: u16) -> String {
    let fields = json.trim_end_matches('}');
    let comma = if fields == "{" { "" } else { ", " };
    format!("{fields}{comma}\"limit\": {n}}}")
}

/// `ANSWER` with fewer rows.
pub(crate) fn budget(max_rows_to_read: u64) -> Budget {
    Budget {
        max_rows_to_read,
        ..ANSWER
    }
}

/// The second of the clock that the core reads.
pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// The core as the reader of the test database, as the CLI opens it: collect reads every active relay.
pub(crate) async fn query(db: &TempDb) -> Query {
    let discovered = Collect {
        runs: true,
        relays: Relays::Discovered,
    };
    query_of(db, discovered).await
}

/// `query` of an installation whose `[collect]` is `collect`.
pub(crate) async fn query_of(db: &TempDb, collect: Collect) -> Query {
    let reader = db.reader().await;
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    Query::new(
        db.store_as(&reader).await,
        db.clickhouse_as(&reader),
        coordination,
        collect,
    )
    .await
    .unwrap()
}

pub(crate) fn filter(json: &str) -> Filter {
    Filter::parse(json.as_bytes()).unwrap_or_else(|e| panic!("{json}: {e:?}"))
}

/// The ids of a direct query over `events` with `cond`, in the order of a page.
pub(crate) async fn direct(db: &TempDb, cond: &str) -> Vec<String> {
    db.clickhouse()
        .query(&format!(
            "SELECT lower(hex(id)) FROM events FINAL WHERE {cond} ORDER BY created_at DESC, id \
             SETTINGS do_not_merge_across_partitions_select_final = 1"
        ))
        .fetch_all()
        .await
        .unwrap_or_else(|e| panic!("{cond}: {e}"))
}

/// `n` bodies in one insert, so in one part of each month: the kind, the author, `created_at` and the tags are SQL over
/// `number`, and `salt` makes the ids of this insert its own.
pub(crate) async fn bodies(db: &TempDb, salt: &str, n: u64, [kind, author, at, tags]: [&str; 4]) {
    run(
        db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT {kind}, {author}, {at}, SHA256(concat('{salt}', toString(number))), unhex(repeat('00', 64)), \
             {tags}, 'x', 1, 'full', {INS} FROM numbers({n})"
        ),
    )
    .await;
}

/// One part for each partition of each of `tables`, as after the merges.
pub(crate) async fn merge(db: &TempDb, tables: &[&str]) {
    for table in tables {
        run(db, &format!("OPTIMIZE TABLE {table} FINAL")).await;
    }
}

/// The ids of a page, in its order.
pub(crate) fn ids_of(page: Page<Event>) -> Vec<String> {
    page.items.into_iter().map(|e| e.event.id).collect()
}

/// The estimate of a `422 query-too-broad`, and its `fix`.
pub(crate) fn too_broad(e: &ReadError) -> (Option<u64>, Vec<String>) {
    let p = e.problem();
    assert_eq!(
        (p.status, p.kind.as_str()),
        (422, "/docs/problems#query-too-broad"),
        "{e:?}"
    );
    (p.estimate.map(|e| e.rows), p.fix)
}

/// A statement that read rows for a request.
#[derive(Clone, Debug)]
pub(crate) struct Read {
    pub(crate) sql: String,
    /// The rows that the engine read for it.
    pub(crate) rows: u64,
}

impl Read {
    /// Whether it reads this table of the test database.
    pub(crate) fn reads(&self, table: &str) -> bool {
        self.sql.contains(&format!(".{table} "))
    }
}

/// The rows of `reads` together.
pub(crate) fn rows(reads: &[Read]) -> u64 {
    reads.iter().map(|r| r.rows).sum()
}

/// The reads of the requests that come after this value was made, from `system.query_log`.
pub(crate) struct Reads(String);

impl Reads {
    pub(crate) async fn from_now(db: &TempDb) -> Reads {
        Reads(
            db.clickhouse()
                .query("SELECT toString(now64(6))")
                .fetch_one()
                .await
                .unwrap(),
        )
    }

    /// The reads so far, in their order. The engine logs the start of a statement before it answers, so every start is
    /// there after a flush, and the ends are read until there is one for each.
    pub(crate) async fn so_far(&self, db: &TempDb) -> Vec<Read> {
        let of = |kind: &str| {
            format!(
                "current_database = ? AND endsWith(log_comment, ' read') AND type = '{kind}' \
                 AND query_start_time_microseconds >= '{}'",
                self.0
            )
        };
        let starts: Vec<u64> = db
            .query_log(
                &format!(
                    "SELECT count() FROM system.query_log WHERE {}",
                    of("QueryStart")
                ),
                1,
            )
            .await;
        let rows: Vec<(String, u64)> = db
            .query_log(
                &format!(
                    "SELECT query, read_rows FROM system.query_log WHERE {} ORDER BY query_start_time_microseconds",
                    of("QueryFinish")
                ),
                usize::try_from(starts[0]).unwrap(),
            )
            .await;
        rows.into_iter()
            .map(|(sql, rows)| Read { sql, rows })
            .collect()
    }

    /// The statements of any kind so far, the estimates too.
    pub(crate) async fn statements(&self, db: &TempDb) -> u64 {
        db.query_log(
            &format!(
                "SELECT count() FROM system.query_log WHERE current_database = ? AND startsWith(log_comment, 'query ') \
                 AND type = 'QueryStart' AND query_start_time_microseconds >= '{}'",
                self.0
            ),
            1,
        )
        .await[0]
    }

    /// Those of one table.
    pub(crate) async fn of(&self, db: &TempDb, table: &str) -> Vec<Read> {
        let mut reads = self.so_far(db).await;
        reads.retain(|r| r.reads(table));
        reads
    }
}

/// The rows that the engine estimates for `reads` together, each with the tag values of `f`.
pub(crate) async fn estimated(db: &TempDb, reads: &[Read], f: &Filter) -> u64 {
    let mut sum = 0;
    for read in reads {
        let mut query = db
            .clickhouse()
            .query(&format!("EXPLAIN ESTIMATE {}", read.sql));
        for (letter, values) in &f.tags {
            query = query.param(&format!("tv_{}", u32::from(*letter)), values);
        }
        let rows: Vec<(String, String, u64, u64, u64)> = query.fetch_all().await.unwrap();
        sum += rows.iter().map(|r| r.3).sum::<u64>();
    }
    sum
}
