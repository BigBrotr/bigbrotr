//! The parts that the test files of the query core share: a test database with its relay map, the core as its reader,
//! direct answers, and what a request ran.
// Each test file compiles this module whole and uses a part of it.
#![allow(dead_code, clippy::unwrap_used, clippy::panic)]

pub(crate) mod fixture;
pub(crate) mod whole;

use std::fmt::Display;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::Level;
use bigbrotr_core::doc::{CountBasis, EventsDoc, Source};
use bigbrotr_core::policy::KindPolicy;
use bigbrotr_query::plan::{self, Path, Table};
use bigbrotr_query::{Budget, Collect, Cursor, Filter, Query, ReadError, Relays, ServedCount};
use bigbrotr_store::Store;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::locator::Locator;
use bigbrotr_store::testkit::{self, TempDb};

/// The insert day of every body, 2026-11-30: that of `T0`, so none is dated ahead of its arrival.
pub(crate) const INS: i32 = 20_787;
/// `created_at` of the first body of the fixture.
pub(crate) const T0: u64 = 1_796_000_000;
pub(crate) const A1: &str = "1111111111111111111111111111111111111111111111111111111111111111";
/// The budget of a test whose property is an answer: the rows of the operator, and the longest time that `reader` may
/// set for a statement (`max_execution_time`, migrations/clickhouse/views.sql), so no limit of the test's own.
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

/// Writes the rows of `locators` for the insert day of the fixture.
pub(crate) async fn rebuild(db: &TempDb, locators: &[Locator]) {
    rebuild_day(db, locators, INS).await;
}

pub(crate) async fn rebuild_day(db: &TempDb, locators: &[Locator], insert_day: i32) {
    testkit::locate(db.store(), locators, &format!("insert_day = {insert_day}")).await;
}

pub(crate) const ALL: [Locator; 4] = [
    Locator::IdIndex,
    Locator::Tags,
    Locator::ByTime,
    Locator::ByAuthor,
];

/// A migrated test database whose relay map loads: the dictionary `relay_of_url_now` logs in as `canon_loader`
/// (docs/spec/security.md#secrets), made here as the store tests make it, with `SELECT` on the map of this database.
pub(crate) async fn database() -> TempDb {
    let db = TempDb::new().await;
    for sql in [
        "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
        format!("GRANT SELECT ON {}.relay_of_url TO canon_loader", db.name()),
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

/// The core as the reader of the test database, as the CLI opens it: collect reads every active relay and stores every
/// kind.
pub(crate) async fn query(db: &TempDb) -> Query {
    query_storing(db, KindPolicy::all(Level::Full)).await
}

/// `query` of an installation with these levels of the kinds.
pub(crate) async fn query_storing(db: &TempDb, kinds: KindPolicy) -> Query {
    open(db, discovered(), kinds).await
}

/// `query` as the user of `store`, a store of `db`.
pub(crate) async fn query_on(db: &TempDb, store: Store) -> Query {
    open_on(db, store, discovered(), KindPolicy::all(Level::Full)).await
}

fn discovered() -> Collect {
    Collect {
        runs: true,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: Relays::Discovered,
    }
}

/// `query` of an installation whose `[collect]` is `collect`.
pub(crate) async fn query_of(db: &TempDb, collect: Collect) -> Query {
    open(db, collect, KindPolicy::all(Level::Full)).await
}

/// The name of the test installation.
pub(crate) fn source() -> Source {
    Source {
        name: Some("observatory".to_owned()),
        npub: Some("npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj".to_owned()),
    }
}

/// The number of a `COUNT` that is exact.
pub(crate) fn exact(n: usize) -> ServedCount {
    ServedCount {
        count: u64::try_from(n).unwrap(),
        is_about: false,
    }
}

/// The core as `reader_public` of the test database, for callers without a token.
pub(crate) async fn anonymous(db: &TempDb) -> Query {
    let user = db.reader_public().await;
    // The rest of the profile stays: the time of a statement on the shared server is no property of an answer.
    let time = format!("ALTER USER {user} MODIFY SETTINGS max_execution_time = 3600");
    run(db, &time).await;
    let q = query_on(db, db.store_as(&user).await).await;
    q.anonymous()
}

async fn open(db: &TempDb, collect: Collect, kinds: KindPolicy) -> Query {
    let store = db.store_as(&db.reader().await).await;
    open_on(db, store, collect, kinds).await
}

async fn open_on(db: &TempDb, store: Store, collect: Collect, kinds: KindPolicy) -> Query {
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    Query::new(store, coordination, collect, kinds, source())
        .await
        .unwrap()
}

pub(crate) fn filter(json: &str) -> Filter {
    Filter::parse(json.as_bytes(), 0).unwrap_or_else(|e| panic!("{json}: {e:?}"))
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
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
             SELECT {kind}, {author}, {at}, SHA256(concat('{salt}', toString(number))), unhex(repeat('00', 64)), \
             {tags}, 'x', 1, 'full', {INS} FROM numbers({n})"
        ),
    )
    .await;
}

/// The `by_arrival` rows of the stored bodies with `cond`, under the epoch number that the SQL `epoch` gives each, and
/// the acknowledged `batch` row of each number.
pub(crate) async fn arrive(db: &TempDb, epoch: &str, cond: &str) {
    run(
        db,
        &format!(
            "INSERT INTO by_arrival SELECT {epoch}, substring(id, 1, 8), kind, created_at, substring(pubkey, 1, 4) \
             FROM events WHERE {cond}"
        ),
    )
    .await;
    let numbers: Vec<u64> = db
        .clickhouse()
        .query("SELECT DISTINCT epoch FROM by_arrival ORDER BY epoch")
        .fetch_all()
        .await
        .unwrap();
    acknowledge(db, &numbers).await;
}

/// Acknowledges the epochs of these numbers, as a writer does: the `batch` row in, the `open_epoch` row out.
pub(crate) async fn acknowledge(db: &TempDb, numbers: &[u64]) {
    acknowledge_of(db, "live", numbers).await;
}

/// The same for the epochs of `writer`.
pub(crate) async fn acknowledge_of(db: &TempDb, writer: &str, numbers: &[u64]) {
    let list: Vec<String> = numbers.iter().map(u64::to_string).collect();
    let list = list.join(", ");
    db.postgres()
        .batch_execute(&format!(
            "BEGIN; INSERT INTO batch SELECT n, '{writer}', to_timestamp(n / 1000.0), {INS}, 0, 0 \
             FROM unnest(ARRAY[{list}]::bigint[]) AS n ON CONFLICT DO NOTHING; \
             DELETE FROM open_epoch WHERE epoch IN ({list}); COMMIT"
        ))
        .await
        .unwrap();
}

/// The checkpoint of the derived table `table`: the insert day `done` is its last one, with the relay map of now.
pub(crate) async fn done(db: &TempDb, table: &str, done: impl Display, state: &str) {
    run(
        db,
        &format!(
            "INSERT INTO derived_state (tbl, done_insert_day, epoch, map_version, kept_months, state, updated) \
             SELECT '{table}', {done}, 1, max(version), [], '{state}', now64(3) FROM relay_of_url"
        ),
    )
    .await;
}

/// One part for each partition of each of `tables`, as after the merges.
pub(crate) async fn merge(db: &TempDb, tables: &[&str]) {
    for table in tables {
        // the engine merges nothing, with no word, while a merge of its own runs
        let once = format!("OPTIMIZE TABLE {table} FINAL SETTINGS optimize_throw_if_noop = 1");
        for left in (0..50).rev() {
            let done = db.clickhouse().query(&once).execute().await;
            assert!(done.is_ok() || left > 0, "{table}: {done:?}");
            let parts: u64 = db
                .clickhouse()
                .query(
                    "SELECT max(n) FROM (SELECT count() AS n FROM system.parts WHERE database = currentDatabase() \
                     AND table = ? AND active GROUP BY partition_id)",
                )
                .bind(table)
                .fetch_one()
                .await
                .unwrap();
            if parts < 2 {
                break;
            }
            assert!(left > 0, "{table}: {parts} parts");
        }
    }
}

/// The ids of a page, in its order.
pub(crate) fn ids_of(page: &EventsDoc) -> Vec<String> {
    let items = page.items.iter().flatten();
    items.map(|e| e.event.id.clone()).collect()
}

/// The cursor of the next page, read from its text as a client sends it.
pub(crate) fn next_of(page: &EventsDoc) -> Option<Cursor> {
    let next = page.page.next.as_deref();
    next.map(|text| Cursor::parse(text).unwrap())
}

/// The path of `f` whose main table is `main`, with no set: it leaves the other conditions to the bodies.
pub(crate) fn path_of(f: &Filter, main: Table) -> Option<Path> {
    let mut paths = plan::paths(f).into_iter();
    paths.find(|p| p.main == main && p.sets.is_empty())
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
    /// The rows of its answer.
    pub(crate) gives: u64,
    /// The parts of all tables that it opened.
    pub(crate) parts: u64,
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
pub(crate) struct Reads(pub(crate) String);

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

    /// The reads so far, in their order.
    pub(crate) async fn so_far(&self, db: &TempDb) -> Vec<Read> {
        let reads = self.timed(db, "endsWith(log_comment, ' read')").await;
        reads.into_iter().map(|(_, r)| r).collect()
    }

    /// The statements of any kind so far, in their order.
    pub(crate) async fn all_so_far(&self, db: &TempDb) -> Vec<Read> {
        let sent = self.timed(db, "startsWith(log_comment, 'query ')").await;
        sent.into_iter().map(|(_, r)| r).collect()
    }

    /// The statements so far of `anonymous`, which sends no setting and so no name with them.
    pub(crate) async fn of_visitor(&self, db: &TempDb) -> Vec<Read> {
        let named = format!("user = '{}'", db.reader_public().await);
        let sent = self.timed(db, &named).await;
        sent.into_iter().map(|(_, r)| r).collect()
    }

    /// The reads so far that started after each value of `starts`, up to the next one.
    pub(crate) async fn of_each(&self, db: &TempDb, starts: &[Reads]) -> Vec<Vec<Read>> {
        self.each(db, "endsWith(log_comment, ' read')", starts)
            .await
    }

    /// `of_each` for the reads of the user `reader` alone: others can read beside it.
    pub(crate) async fn of_each_by(
        &self,
        db: &TempDb,
        reader: &str,
        starts: &[Reads],
    ) -> Vec<Vec<Read>> {
        let named = format!("endsWith(log_comment, ' read') AND user = '{reader}'");
        self.each(db, &named, starts).await
    }

    async fn each(&self, db: &TempDb, named: &str, starts: &[Reads]) -> Vec<Vec<Read>> {
        let mut each = vec![Vec::new(); starts.len()];
        for (at, read) in self.timed(db, named).await {
            let after = starts.iter().filter(|s| s.0 <= at).count();
            each[after - 1].push(read);
        }
        each
    }

    /// The statements `named` so far, each after its start. The engine logs the start of a statement before it answers, so every
    /// start is there after a flush, and the ends are read until there is one for each.
    async fn timed(&self, db: &TempDb, named: &str) -> Vec<(String, Read)> {
        let of = |kind: &str| {
            format!(
                "current_database = ? AND {named} AND type = '{kind}' \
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
        let rows: Vec<(String, String, u64, u64, u64)> = db
            .query_log(
                &format!(
                    "SELECT toString(query_start_time_microseconds), query, read_rows, result_rows, ProfileEvents['SelectedParts'] FROM system.query_log WHERE {} ORDER BY query_start_time_microseconds",
                    of("QueryFinish")
                ),
                usize::try_from(starts[0]).unwrap(),
            )
            .await;
        rows.into_iter()
            .map(|(at, sql, rows, gives, parts)| {
                let read = Read {
                    sql,
                    rows,
                    gives,
                    parts,
                };
                (at, read)
            })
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

/// The quiet author `i` of 0 to 9.
pub(crate) fn quiet(i: usize) -> String {
    format!("{:02x}", i * 25 + 3).repeat(32)
}

/// 200,000 kind 1 events of one month, 600 of them of one author; 8 sightings an event, one of them on relay 1 for
/// each second event; 2 parts a table.
pub(crate) async fn relay_month() -> TempDb {
    let db = database().await;
    for table in ["events", "copy_changes"] {
        run(&db, &format!("SYSTEM STOP MERGES {table}")).await;
    }
    run(
        &db,
        "INSERT INTO relay_urls (id, url, network, host, discovered_at, discovered_source) VALUES \
         (1, 'wss://r1.example.com', 'clearnet', 1, now64(3), 'test')",
    )
    .await;
    for part in 0..2 {
        let row = format!("(number * 2 + {part})");
        // 2026-11-01 00:00:00 UTC, and an event each 12.96 s
        let at = format!("1793491200 + intDiv({row} * 1296, 100)");
        let author = format!(
            "if({row} % 333 = 5 AND {row} < 199800, unhex('{}'), SHA256(toString({row} % 5000)))",
            quiet(0)
        );
        bodies(&db, &part.to_string(), 100_000, ["1", &author, &at, "[]"]).await;
        run(
            &db,
            &format!(
                "INSERT INTO copy_changes (created_at, id, relay_url_id, method, import_id, noticed_at, insert_day, kind) \
                 SELECT created_at, id, \
                 arrayJoin(arrayConcat([if(intDiv(created_at, 2) % 2 = 0, 1, 9)], range(2, 9))), 'live', 0, \
                 fromUnixTimestamp64Milli(toInt64(created_at) * 1000), {INS}, kind FROM events \
                 WHERE id IN (SELECT SHA256(concat('{part}', toString(number))) FROM numbers(100000))"
            ),
        )
        .await;
    }
    db
}

/// The SQL condition of an author, in the one form that `counted` knows.
pub(crate) fn by(author: &str) -> String {
    format!("startsWith(unhex('{author}'), pubkey)")
}

/// The number of a count on `basis` of the events of the SQL condition `cond`, seen on the relay addresses `relays` if
/// any: a locator holds 8 bytes of an author and of an id (docs/spec/api.md#counts), so it takes two authors with the
/// same 8 as one, and two events of one second too, and leads to the sightings of each id with those 8.
pub(crate) async fn counted(
    db: &TempDb,
    cond: &str,
    relays: Option<&str>,
    basis: CountBasis,
) -> Option<u64> {
    let by_prefix = cond.replace("'), pubkey)", "'), substring(pubkey, 1, 8))");
    let seen =
        relays.map(|r| format!("id IN (SELECT id FROM copy_changes WHERE relay_url_id IN ({r}))"));
    let (key, cond) = match (basis, seen) {
        (CountBasis::Locator, None) => (
            "(created_at, kind, substring(pubkey, 1, 8), substring(id, 1, 8))",
            by_prefix,
        ),
        (CountBasis::Locator, Some(seen)) => (
            "id",
            format!(
                "{seen} AND (created_at, substring(id, 1, 8)) IN \
                 (SELECT created_at, substring(id, 1, 8) FROM events FINAL WHERE {by_prefix})"
            ),
        ),
        (_, None) => ("id", cond.to_owned()),
        (_, Some(seen)) => ("id", format!("{cond} AND {seen}")),
    };
    let sql = format!("SELECT uniqExact({key}) FROM events FINAL WHERE {cond}");
    Some(db.clickhouse().query(&sql).fetch_one().await.unwrap())
}

/// Where the ranking stands, in the status row of maintain.
pub(crate) async fn maintain_says(db: &TempDb, rank: &serde_json::Value) {
    let sql = format!(
        "INSERT INTO role_status (role, at, state, since, fields) VALUES \
         ('maintain', now(), 'running', now(), jsonb_build_object('rank', '{rank}'::jsonb)) \
         ON CONFLICT (role) DO UPDATE SET fields = EXCLUDED.fields"
    );
    db.postgres().batch_execute(&sql).await.unwrap();
}
