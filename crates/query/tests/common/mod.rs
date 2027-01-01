//! The parts that the test files of the query core share: a test database with its relay map, the core as its reader,
//! and direct answers.
// Each test file compiles this module whole and uses a part of it.
#![allow(dead_code, clippy::unwrap_used, clippy::panic)]

pub(crate) mod fixture;

use std::fmt::Display;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::Level;
use bigbrotr_core::doc::Source;
use bigbrotr_core::filter::Filter;
use bigbrotr_core::policy::KindPolicy;
use bigbrotr_query::{Budget, Collect, Query, ReadError, Relays, ServedCount};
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
    Locator::Ids,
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
    Filter::nostr(&serde_json::from_str(json).unwrap()).unwrap_or_else(|e| panic!("{json}: {e:?}"))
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

/// Where the ranking stands, in the status row of maintain.
pub(crate) async fn maintain_says(db: &TempDb, rank: &serde_json::Value) {
    let sql = format!(
        "INSERT INTO role_status (role, at, state, since, fields) VALUES \
         ('maintain', now(), 'running', now(), jsonb_build_object('rank', '{rank}'::jsonb)) \
         ON CONFLICT (role) DO UPDATE SET fields = EXCLUDED.fields"
    );
    db.postgres().batch_execute(&sql).await.unwrap();
}
