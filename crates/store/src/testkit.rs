//! `TempDb`: a database pair of its own for each test, migrated, with users of its own that have the grants of the real
//! ones, on the shared engines of `compose.yaml` (docs/spec/code.md#integration, docs/spec/code.md#isolation). The other
//! crates take it through the feature `testkit` of a dev-dependency.
#![allow(
    clippy::panic,
    clippy::expect_used,
    reason = "a failure of the test kit ends the test that uses it"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::hash::{BuildHasher, RandomState};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::time::Date;
use bigbrotr_core::{Access, EventId, Kind, KindRuns, Method, PubKey, RelayId};
use futures_util::{FutureExt, StreamExt, TryStreamExt, stream};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::chain::queue::{self, Items};
use crate::chain::{self, Clock, Item, Rows};
use crate::client::{Client, Places};
use crate::dedupe::KnownId;
use crate::dedupe::fallback::Key;
use crate::dedupe::known::stored;
use crate::disk_sync::DiskSync;
use crate::door::EVENT;
use crate::locator::{Locator, short_key};
use crate::migrations::access::{self, USERS};
use crate::migrations::limits::Limits;
use crate::migrations::{Machine, Mode, POSTGRES, Target, Todo, apply, migrate};
use crate::ops::rebuild;
use crate::ops::text_index::ON_INSERT;
use crate::pg::Connection;
use crate::url::ClickHouseUrl;
use crate::writer::doubt::{self, DOUBT};
use crate::writer::{
    Ack, Acked, CensusEpoch, ColdBytes, Epoch, Lane, Lanes, PresenceChange, Reading, ReadingRows,
    Refused, StateLogRow, Stop, What, Writer,
};
use crate::{Engine, Error, Store, clickhouse_client};

mod object_store;
pub mod ranking;
mod server;
#[cfg(test)]
mod tests;

pub use object_store::{ObjectStore, object_store};
pub use server::OwnClickHouse;

/// The engines of `compose.yaml`, as `tools/gate` sets them.
const CLICKHOUSE_URL: &str = "http://bigbrotr:bigbrotr@127.0.0.1:18123";
const POSTGRES_URL: &str = "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres";

/// The repair of a ClickHouse that a checkout older than its storage policies recreated (docs/spec/code.md#isolation).
const REPAIR: &str =
    "git show origin/dev:compose.yaml | docker compose -f - up -d --wait clickhouse";

/// How many tables `TempDb::without_fsync` changes at once: each change waits for the disk, not for a core. The server
/// takes 1,000 queries at once from all tests, so not all the tables of a pair together.
const ALTERS_AT_ONCE: usize = 8;

/// The table that an insert names, for a read of `system.query_log`. No entry of its column `tables` tells it: that is a
/// sorted list, which also has the tables that the statement reads and those that the views of its table write, so an
/// insert into `events` has `by_arrival` first. The views write inside the insert, and have no row of their own.
pub const INSERT_INTO: &str = "extract(query, '^INSERT INTO [^a-z]*([a-z0-9_]+)')";

/// The machine whose limits the users of a pair have: every limit of docs/spec/flow.md#reader-limits but the memory and the
/// result of one query of `reader` is at its cap.
const MACHINE: Machine = Machine {
    clickhouse_share: 16_000_000_000,
    cores: 8,
};

/// The database `t_<unix>_<random>` in both engines, and the ClickHouse users of a number (`Number`). `Drop` removes
/// everything whose name starts with that name, so the pair and its companions (`<name>_seeds` of `gates/seeds/build`), the
/// grants on them, and the users of the number, never a shared user or a role. Then it removes a few leftovers of killed
/// tests (`leftovers`). All that is done before it returns with no runtime around it, before the runtime ends inside one
/// (`Removal`). It holds two PostgreSQL connections, one of them for the number, and one ClickHouse client; the admin
/// connections live only while the pair is made or removed. So a test holds at most 3 connections of PostgreSQL and 2 of
/// ClickHouse, and more only while `without_fsync` changes its tables (`ALTERS_AT_ONCE`).
pub struct TempDb {
    name: String,
    /// `None` in a pair of `TempDb::postgres_only`, which has no user.
    number: Option<Number>,
    store: Store,
    /// The URLs of the admin user, with no database: they make and remove the pair.
    ch_admin: ClickHouseUrl,
    pg_admin: tokio_postgres::Config,
    /// The PostgreSQL URL of the admin user as given: `postgres_url` names this database in it.
    pg_url: String,
    /// The readers of the test, each made at the first call of `TempDb::reader` or `TempDb::reader_public`.
    reader: tokio::sync::OnceCell<String>,
    reader_public: tokio::sync::OnceCell<String>,
    shares: Shares,
}

/// The inserts of `ch` build no text index, as in an installation with search off (docs/spec/config.md#search): it costs
/// more than the insert. A test of the search inserts with a client that asks for it, or as `clickhouse_as("collect")`.
fn without_text_index(ch: clickhouse::Client) -> clickhouse::Client {
    ch.with_setting(ON_INSERT, "search_text")
}

/// The servers of a pair that all tests share. A database of a server of the test's own goes with it, maybe before the end
/// of the pair, so that end does nothing there; nor does it then remove leftovers of killed tests: such a server does not
/// show whether an old pair is at work, and its lock holds back no other test.
#[derive(Clone, Copy, PartialEq)]
enum Shares {
    Both,
    ClickHouse,
    Postgres,
}

impl TempDb {
    /// A pair with every migration of this binary applied.
    pub async fn new() -> TempDb {
        TempDb::unmigrated().await.migrate().await
    }

    /// A pair with every migration of this binary applied, whose PostgreSQL database is on the server of `pg_url`, an
    /// admin URL with no database: a server of the test's own, with limits that the shared one has not.
    pub async fn on_postgres(pg_url: &str) -> TempDb {
        TempDb::unmigrated_on(clickhouse_admin(), pg_url.to_owned())
            .await
            .migrate()
            .await
    }

    /// A pair with every migration of this binary applied, whose ClickHouse database is on the server of `ch_url`, the
    /// address of a server of the test's own (`OwnClickHouse`): what a statement does to it reaches no other test.
    pub async fn on_clickhouse(ch_url: &str) -> TempDb {
        let own = ch_url.replacen("://", "://bigbrotr:bigbrotr@", 1);
        let own = ClickHouseUrl::parse(&own).expect("the address of a ClickHouse");
        let mut db = TempDb::unmigrated_on(own, postgres_url()).await;
        db.shares = Shares::Postgres;
        db.migrate().await
    }

    async fn migrate(self) -> TempDb {
        // Boxed: this future is part of the future of every test.
        if let Err(e) = Box::pin(migrate(&self.store, Mode::Apply)).await {
            panic!("migrate {}: {e}", self.name);
        }
        self
    }

    /// A pair as `new` makes it, whose ClickHouse tables write each part with no fsync: `fsync_after_insert`,
    /// `fsync_part_directory` and `min_rows_to_fsync_after_merge` are 0 where the migrations set 1. For the tests of what the writer and the chain write,
    /// not of how durably: a page cache that is lost is the crash drill's case. The test PostgreSQL of `compose.yaml`
    /// runs with `fsync=off` for the same reason. On the shared disk of the development host an insert into a table
    /// with fsync took 3 to 4 times as long (#1586), and the chain tests write thousands of them.
    pub async fn without_fsync() -> TempDb {
        let db = TempDb::new().await;
        let tables: Vec<String> = db
            .clickhouse()
            .query(
                "SELECT name FROM system.tables WHERE database = currentDatabase() AND endsWith(engine, 'MergeTree') \
                 AND match(create_table_query, 'fsync_(after_insert|part_directory|after_merge) = 1')",
            )
            .fetch_all()
            .await
            .expect("the tables of the pair");
        let alters = tables.iter().map(|table| {
            db.clickhouse()
                .query(&format!(
                    "ALTER TABLE {table} MODIFY SETTING fsync_after_insert = 0, fsync_part_directory = 0, \
                     min_rows_to_fsync_after_merge = 0"
                ))
                // Nor of the metadata file that the change writes.
                .with_setting("fsync_metadata", "0")
                .execute()
        });
        stream::iter(alters)
            .buffer_unordered(ALTERS_AT_ONCE)
            .try_collect::<()>()
            .await
            .expect("ALTER TABLE MODIFY SETTING");
        db
    }

    /// The PostgreSQL database of a pair as `new` makes it, and no ClickHouse one, for a test that reads and writes
    /// PostgreSQL alone: nearly all the time of `new` goes to the ClickHouse file and to the users of the pair. A store
    /// of it (`store`, `store_as`, `store_on`) sends its ClickHouse requests to the database `<name>_is_postgres_only`,
    /// which does not exist, so the server refuses each one at once with that name (code 81, UNKNOWN_DATABASE): a test
    /// that uses ClickHouse after all takes `new`.
    pub async fn postgres_only() -> TempDb {
        let pg_url = postgres_url();
        let pg_admin: tokio_postgres::Config = pg_url.parse().expect("BB_TEST_POSTGRES");
        let ch_admin = clickhouse_admin();
        let name = fresh_name();
        let pg_db = create_postgres(&pg_admin, &name).await;
        let ch = no_clickhouse(&ch_admin, &name);
        let store = Store::unasked(clickhouse_client(&ch), &ch, &pg_db)
            .await
            .expect("connect to the test database");
        let mut todo = Todo {
            files: POSTGRES.iter().map(|m| (Engine::Postgres, m)).collect(),
            ..Todo::default()
        };
        if let Err(e) = apply(&store, &mut todo).await {
            panic!("the PostgreSQL files in {name}: {e}");
        }
        TempDb {
            name,
            number: None,
            store,
            ch_admin,
            pg_admin,
            pg_url,
            reader: tokio::sync::OnceCell::new(),
            reader_public: tokio::sync::OnceCell::new(),
            shares: Shares::Both,
        }
    }

    /// An empty pair, for the tests of `migrate` itself and of a restore. It has its users with their rights, as ClickHouse
    /// gives them to an installation before it has a table, and `canon_loader`, the user as which the relay map loads, as
    /// each installation has it in `deploy/clickhouse/users.d`.
    pub async fn unmigrated() -> TempDb {
        // Boxed: this future is part of the future of each such test.
        let mut db = Box::pin(TempDb::unmigrated_on(clickhouse_admin(), postgres_url())).await;
        db.shares = Shares::Both;
        for sql in [
            "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
            format!("GRANT SELECT ON {}.relay_of_url TO canon_loader", db.name),
        ] {
            let made = db.clickhouse().query_raw(&sql).execute().await;
            made.unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        db
    }

    async fn unmigrated_on(ch_admin: ClickHouseUrl, pg_url: String) -> TempDb {
        let pg_admin: tokio_postgres::Config = pg_url.parse().expect("BB_TEST_POSTGRES");

        let admin = clickhouse_client(&ch_admin);
        let policies: u64 = admin
            .query("SELECT count() FROM system.storage_policies WHERE policy_name = 'record'")
            .fetch_one()
            .await
            .expect("ClickHouse of BB_TEST_CLICKHOUSE");
        if policies == 0 {
            panic!(
                "the ClickHouse of BB_TEST_CLICKHOUSE has no storage policy 'record': a checkout older than the \
                 policies recreated it. Repair, after git fetch, from any folder: {REPAIR}"
            );
        }

        // Boxed: this future is part of the future of every test.
        let number = Box::pin(Number::take(&admin, 0)).await;
        let name = fresh_name();
        admin
            .query_raw(&format!("CREATE DATABASE {name}"))
            .execute()
            .await
            .expect("CREATE DATABASE in ClickHouse");
        let pg_db = create_postgres(&pg_admin, &name).await;
        let ch_db = ClickHouseUrl {
            database: Some(name.clone()),
            ..ch_admin.clone()
        };
        let mut store = Store::open(&ch_db, &pg_db)
            .await
            .expect("connect to the test pair");
        store.ch = store.ch.with_setting(ON_INSERT, "search_text");
        let db = TempDb {
            name,
            number: Some(number),
            store,
            ch_admin,
            pg_admin,
            pg_url,
            reader: tokio::sync::OnceCell::new(),
            reader_public: tokio::sync::OnceCell::new(),
            shares: Shares::ClickHouse,
        };
        Box::pin(db.make_rights()).await;
        db
    }

    /// The name of both databases, `t_<unix>_<random>`.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// The client of the store: the admin user, in this database.
    pub fn clickhouse(&self) -> &clickhouse::Client {
        self.store.clickhouse().unplaced()
    }

    /// The rows of `sql`, a read of `system.query_log` with the name of this database bound to its one `?`, with the end
    /// of every query that was answered before this call. ClickHouse sends the answer of a query, then adds its
    /// `QueryFinish` row to the log, then takes it out of `system.processes` (`finishExecutedQuery`: the answer, then
    /// `onFinish`), so a `SYSTEM FLUSH LOGS` just after the last answer can come before that row. So the flush waits
    /// until no query of this database runs, at most 100 reads: a query that the test holds open stays. Beside such a one
    /// `n` is the number of rows the test knows must come: the flush and the read are made again until there are `n`, at
    /// most 100 times. No wait is on a clock; then the rows come as they are, and the assertion of the caller fails on a
    /// missing or an extra row and shows them.
    pub async fn query_log<T: clickhouse::RowOwned + clickhouse::RowRead>(
        &self,
        sql: &str,
        n: usize,
    ) -> Vec<T> {
        for _ in 0..100 {
            // not in the log: a test counts there every read of its database
            let running: u64 = self
                .clickhouse()
                .query(
                    "SELECT count() FROM system.processes WHERE current_database = ? AND query_id != queryID()",
                )
                .bind(self.name())
                .with_setting("log_queries", "0")
                .fetch_one()
                .await
                .expect("read the queries that run");
            if running == 0 {
                break;
            }
        }
        let mut rows = Vec::new();
        for _ in 0..100 {
            self.clickhouse()
                .query("SYSTEM FLUSH LOGS")
                .execute()
                .await
                .expect("flush the logs");
            rows = self
                .clickhouse()
                .query(sql)
                .bind(self.name())
                .fetch_all()
                .await
                .expect("read the query log");
            if rows.len() >= n {
                break;
            }
        }
        rows
    }

    /// What `product` gives once the free bytes it read, the first of its pair, lie between two reads of `free_space` of
    /// the disk `default`, one before it and one after it (compose.yaml gives this disk to both storage policies). Every
    /// process of the host writes on the disk, so two reads can differ by any number of bytes. A right value lies
    /// between the two in about one try of three when the disk moves at random, and in more when it moves one way; a
    /// value of another file system or in another unit in none, so after 40 tries the call fails. It does not tell
    /// `default` from the disk `backups`, which compose.yaml puts on the same file system, nor `free_space` from
    /// `unreserved_space`.
    pub async fn between_free_reads<T>(&self, mut product: impl AsyncFnMut() -> (u64, T)) -> T {
        let free = async || -> u64 {
            self.clickhouse()
                .query("SELECT free_space FROM system.disks WHERE name = 'default'")
                .fetch_one()
                .await
                .expect("read the free space")
        };
        let mut last = (0, 0, 0);
        for _ in 0..40 {
            let before = free().await;
            let (read, given) = product().await;
            let after = free().await;
            if (before.min(after)..=before.max(after)).contains(&read) {
                return given;
            }
            last = (before, read, after);
        }
        panic!("free bytes before, of the product and after, at the last of 40 tries: {last:?}");
    }

    /// The connection of the store, in this database.
    pub fn postgres(&self) -> &tokio_postgres::Client {
        self.store.postgres()
    }

    /// Another PostgreSQL connection to this database: two locks that wait for each other need two sessions.
    pub async fn postgres_beside(&self) -> tokio_postgres::Client {
        let (pg, connection) = tokio_postgres::connect(&self.postgres_url(), tokio_postgres::NoTls)
            .await
            .expect("another connection to the test database");
        tokio::spawn(connection);
        pg
    }

    /// A collect, as the jobs see it, that lets each of their statements start. With none, each statement first looks at the
    /// disks and the parts itself: a third of the time of a small count.
    pub async fn collect(&self) -> Collect {
        let pg = self.postgres_beside().await;
        let sql = "SELECT pg_advisory_lock(x'6262636f6c6c6563'::bigint); \
                   INSERT INTO collect_start (id, at, rules) VALUES (1, now(), 0); \
                   INSERT INTO governor (id, at, history, history_since, live, bulk, guard, rejected, disk_free, stages) \
                   VALUES (1, now(), 'goes', now(), 'reading', 'may_start', 'none', 0, 1, '{}')";
        pg.batch_execute(sql).await.expect("play a collect");
        Collect(tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                let tick = pg.batch_execute("UPDATE governor SET at = now()").await;
                tick.expect("play a tick of the governor");
            }
        }))
    }

    /// Holds the jobs beside a `collect` before their next step.
    pub async fn steps(&self) -> Steps {
        let pg = self.postgres_beside().await;
        pg.batch_execute(Steps::HOLD).await.expect("hold the jobs");
        Steps { pg }
    }

    /// The PostgreSQL URL of this database, for a client that connects by URL (`Coordination::connect`). The database
    /// is a parameter after the URL: the last value of a key wins, in both forms of a libpq URL.
    pub fn postgres_url(&self) -> String {
        let name = &self.name;
        if self.pg_url.contains("://") {
            let sep = if self.pg_url.contains('?') { '&' } else { '?' };
            format!("{}{sep}dbname={name}", self.pg_url)
        } else {
            format!("{} dbname={name}", self.pg_url)
        }
    }

    /// Runs `sql` in the PostgreSQL database of this pair, on a connection of its own, for a caller that cannot wait.
    pub fn postgres_now(&self, sql: &str) {
        let url = self.postgres_url();
        let run = || {
            let mut runtime = tokio::runtime::Builder::new_current_thread();
            let runtime = runtime.enable_all().build().expect("a runtime");
            runtime.block_on(async {
                let (pg, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
                    .await
                    .expect("PostgreSQL of BB_TEST_POSTGRES");
                tokio::spawn(connection);
                pg.batch_execute(sql).await.expect("the SQL of the test");
            });
        };
        std::thread::scope(|s| s.spawn(run).join()).expect("the SQL ran");
    }

    /// Lets new connections into the PostgreSQL database of this pair, or refuses them (`ALTER DATABASE …
    /// ALLOW_CONNECTIONS`, on an admin connection: PostgreSQL refuses it on the database itself). The open connections
    /// stay: a PostgreSQL that takes no new connection, for this database only.
    pub async fn allow_connections(&self, on: bool) {
        let (pg, connection) = self
            .pg_admin
            .connect(tokio_postgres::NoTls)
            .await
            .expect("PostgreSQL of BB_TEST_POSTGRES");
        let connection = tokio::spawn(connection);
        pg.batch_execute(&format!(
            "ALTER DATABASE {} ALLOW_CONNECTIONS {on}",
            self.name
        ))
        .await
        .expect("ALTER DATABASE ALLOW_CONNECTIONS");
        drop(pg);
        let _ = connection.await;
    }

    /// The password of the ClickHouse URL, which every user of the pair has.
    pub fn clickhouse_password(&self) -> &str {
        &self.ch_admin.password
    }

    /// The ClickHouse user of `role` on this pair, for SQL and URLs that a test writes by hand: each of `USERS` is one that
    /// the pair has for itself (`TempDb::own`), with what `access.sql` gives that role, on this database only. `reader` and
    /// `reader_public` are there from the call of `TempDb::reader` or `TempDb::reader_public` on. Any other name is the name
    /// of the user.
    pub fn user(&self, role: &str) -> String {
        if USERS.contains(&role) {
            self.own(role)
        } else {
            role.to_owned()
        }
    }

    /// The name `t_u<number>_<what>` of a ClickHouse user or settings profile of this pair, also of one that the test
    /// makes by hand: no other test that runs has it, the next one can, and the end of the pair drops what has it. A
    /// name with the database in it would stay in the memory of the server (`Number`).
    pub fn own(&self, what: &str) -> String {
        let Some(number) = &self.number else {
            panic!(
                "{} is of PostgreSQL only: it has no ClickHouse user",
                self.name
            );
        };
        prefix(number.n) + what
    }

    /// The URL of this database as `TempDb::user(user)`, with the password of the engine URL.
    fn clickhouse_url_as(&self, user: &str) -> ClickHouseUrl {
        if self.number.is_none() {
            return no_clickhouse(&self.ch_admin, &self.name);
        }
        ClickHouseUrl {
            user: self.user(user),
            database: Some(self.name.clone()),
            ..self.ch_admin.clone()
        }
    }

    /// A client of this database as `user`, a role or the name of a user (`TempDb::user`).
    pub fn clickhouse_as(&self, user: &str) -> clickhouse::Client {
        clickhouse_client(&self.clickhouse_url_as(user))
    }

    /// A store of this pair as `user` in ClickHouse, as the role of that user opens it: its reads pass only with the
    /// grants of the user (none passes in a pair of `postgres_only`). It has its own PostgreSQL connection: with the
    /// store's connection, the 2 of a test.
    pub async fn store_as(&self, user: &str) -> Store {
        self.store_on(user, &self.postgres_url()).await
    }

    /// A store as `store_as(user)` makes it, whose PostgreSQL connections take the URL `pg_url` of this database: with
    /// a name of its own for its backends, or through a proxy.
    pub async fn store_on(&self, user: &str, pg_url: &str) -> Store {
        self.store_at(self.clickhouse_url_as(user), pg_url).await
    }

    /// A store of this ClickHouse and the PostgreSQL of `other`: what an installation is whose ClickHouse lost its disk.
    pub async fn store_beside(&self, other: &TempDb) -> Store {
        let ch = ClickHouseUrl {
            database: Some(self.name.clone()),
            ..self.ch_admin.clone()
        };
        self.store_at(ch, &other.postgres_url()).await
    }

    /// A store as `store_as(user)` makes it, whose ClickHouse connections go to `proxy`, an address that hands them on
    /// to `clickhouse_addr`.
    pub async fn store_through(&self, user: &str, proxy: SocketAddr) -> Store {
        let ch = ClickHouseUrl {
            origin: format!("http://{proxy}"),
            host: proxy.ip().to_string(),
            ..self.clickhouse_url_as(user)
        };
        self.store_at(ch, &self.postgres_url()).await
    }

    /// `host:port` of ClickHouse.
    pub fn clickhouse_addr(&self) -> &str {
        let origin = &self.ch_admin.origin;
        origin.strip_prefix("http://").unwrap_or(origin)
    }

    async fn store_at(&self, ch: ClickHouseUrl, pg_url: &str) -> Store {
        let pg = pg_url.parse().expect("a PostgreSQL URL");
        // Boxed: this future is part of the future of a test.
        let store = Box::pin(async {
            match self.number {
                None => Store::unasked(clickhouse_client(&ch), &ch, &pg).await,
                Some(_) => Store::open(&ch, &pg).await,
            }
        })
        .await;
        store.unwrap_or_else(|e| panic!("store of {} as {}: {e}", self.name, ch.user))
    }

    /// A store of this pair whose jobs run under `settings` and not under those of `bb_jobs`: the profile
    /// `TempDb::own("jobs")`, for a limit that a test can reach (docs/spec/flow.md#jobs-limits). Another call changes them.
    pub async fn store_limited(&self, settings: &str) -> Store {
        let profile = self.own("jobs");
        let sql = format!("CREATE SETTINGS PROFILE OR REPLACE {profile} SETTINGS {settings}");
        self.clickhouse()
            .query(&sql)
            .execute()
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
        let pg = self.postgres_url().parse().expect("a PostgreSQL URL");
        let url = self.clickhouse_url_as(&self.ch_admin.user);
        let ch = clickhouse_client(&url).with_setting("profile", profile);
        let store = Box::pin(Store::unasked(ch, &url, &pg)).await;
        store.unwrap_or_else(|e| panic!("store of {}: {e}", self.name))
    }

    /// The reader of this test, for `clickhouse_as` and `store_as`: the user `TempDb::own("reader")`, made at the first
    /// call. In this database it has what `reader` has: the grants, the profiles and the login with the password of the
    /// engine URL. Its query slots are its own: the engine counts the 16 of `max_concurrent_queries_for_user`
    /// (docs/spec/api.md#sql-limits) by user over the whole server, and on the shared engines every test of every
    /// checkout and gate that read as the one `reader` took from them, so a read failed with code 202 (#1928, #1937).
    /// So are its settings profiles, `TempDb::own("bb_reader")` and `TempDb::own("bb_reader_modes")`.
    pub async fn reader(&self) -> String {
        self.reader_of(&self.reader, "reader").await
    }

    /// The anonymous reader of this test, the user `TempDb::own("reader_public")`: what `TempDb::reader` is to `reader`,
    /// it is to `reader_public`, with the profile `TempDb::own("bb_public")` and 8 query slots of its own.
    pub async fn reader_public(&self) -> String {
        self.reader_of(&self.reader_public, "reader_public").await
    }

    /// One more reader, the user `TempDb::own("reader_<n>")`: `system.query_log` tells its statements from those of the
    /// readers beside it. A test asks once for each `n`.
    pub async fn reader_beside(&self, n: usize) -> String {
        self.make_user("reader", &format!("reader_{n}")).await
    }

    /// Gives the user `role` itself its rights on this database, for a test of a program whose code has that name:
    /// `reader` in `bigbrotr sql`, `reader_public` in the role serve. The whole server has this one user with its query
    /// slots and its profiles, so no other test reads as it; the drop of the pair takes the rights away again.
    pub async fn real_user(&self, role: &str) {
        for sql in self.rights_of(role) {
            // A second call finds all of it, and the pair can have the policies of its own `reader_public` beside.
            let sql = sql
                .replacen("CREATE USER ", "CREATE USER IF NOT EXISTS ", 1)
                .replacen("ROW POLICY ", "ROW POLICY IF NOT EXISTS real_", 1);
            self.run(&sql).await;
        }
    }

    async fn reader_of(&self, made: &tokio::sync::OnceCell<String>, role: &str) -> String {
        made.get_or_init(|| self.make_user(role, role))
            .await
            .clone()
    }

    /// The statements of `access.sql` for this database. ClickHouse has `cores`: the CPU shares are of the whole server.
    fn rights(&self, cores: u64) -> Vec<String> {
        let mut limits = Limits::of(MACHINE);
        limits.reads_threads = (cores / 2).max(1);
        let target = Target {
            database: self.name.clone(),
        };
        let password = hex::encode(Sha256::digest(self.clickhouse_password()));
        let statements = access::statements(&limits, |_| password.clone());
        statements.iter().map(|s| target.statement(s)).collect()
    }

    /// Gives the pair what an installation has from the start of ClickHouse on: the CPU shares and the profile of the jobs,
    /// which the whole server has and every pair sets to the same, and the users `collect` and `census` of its own. The
    /// readers come at their first use: most tests have none.
    async fn make_rights(&self) {
        // The default of `max_threads` is `auto(<cores>)`, whatever a profile or a session sets.
        let cores: u64 = self
            .clickhouse()
            .query("SELECT toUInt64(extract(default, '[0-9]+')) FROM system.settings WHERE name = 'max_threads'")
            .fetch_one()
            .await
            .expect("the cores of ClickHouse");
        for sql in self.rights(cores) {
            if access::is_share(&sql) {
                self.make_share(&sql).await;
            } else if let Some(jobs) = sql.strip_prefix("CREATE SETTINGS PROFILE bb_jobs ") {
                self.run("CREATE SETTINGS PROFILE IF NOT EXISTS bb_jobs")
                    .await;
                self.run(&format!("ALTER SETTINGS PROFILE bb_jobs {jobs}"))
                    .await;
            }
        }
        tokio::join!(
            self.make_user("collect", "collect"),
            self.make_user("census", "census")
        );
    }

    /// Makes the resource or the workload of `sql`, unless the server holds it like this: a replace, also one that changes
    /// nothing, and the reads in flight wait for each other. `create_query` is the statement in the form of the engine.
    async fn make_share(&self, sql: &str) {
        let held: u64 = self
            .clickhouse()
            .query(
                "SELECT count() FROM (SELECT create_query FROM system.resources \
                 UNION ALL SELECT create_query FROM system.workloads) WHERE create_query = formatQuerySingleLine(?)",
            )
            .bind(sql)
            .fetch_one()
            .await
            .expect("system.workloads");
        if held == 0 {
            self.run(&sql.replacen("CREATE ", "CREATE OR REPLACE ", 1))
                .await;
        }
    }

    /// Makes the user `TempDb::own(name)` by the statements of `access.sql` that make the user `role`, with its name in the
    /// place of `role`, and its settings profiles as `TempDb::own` ones.
    async fn make_user(&self, role: &str, name: &str) -> String {
        let user = self.own(name);
        for sql in self.rights_of(role) {
            let profiles = ["bb_reader", "bb_reader_modes", "bb_public"];
            let sql = profiles.iter().fold(rename(&sql, role, &user), |sql, p| {
                rename(&sql, p, &self.own(p))
            });
            self.run(&sql).await;
        }
        user
    }

    /// The statements of `access.sql` that make the user `role` on this database, in the order of the file: its settings
    /// profiles, which another user can have too, the user, its grants and its row policies.
    fn rights_of(&self, role: &str) -> Vec<String> {
        const PROFILE: &str = "CREATE SETTINGS PROFILE ";
        // The cores count for the CPU shares alone, which are no part of a user.
        let mut all = self.rights(MACHINE.cores);
        let made = format!("CREATE USER {role} ");
        let made = all.iter().find(|s| s.starts_with(&made)).cloned();
        let made = made.unwrap_or_else(|| panic!("access.sql makes no {role}"));
        all.retain(|sql| match sql.strip_prefix(PROFILE) {
            Some(profile) => {
                let name = profile.split(' ').next().unwrap_or_default();
                made.contains(&format!("PROFILE '{name}'"))
            }
            None => !access::is_share(sql) && rename(sql, role, "") != *sql,
        });
        for sql in &mut all {
            *sql = sql.replacen(PROFILE, &format!("{PROFILE}IF NOT EXISTS "), 1);
        }
        all
    }

    /// Runs `sql` as the admin user.
    async fn run(&self, sql: &str) {
        let done = self.clickhouse().query_raw(sql).execute().await;
        done.unwrap_or_else(|e| panic!("{}: {sql}: {e}", self.name));
    }

    /// The writers that this pair opens from here on call `sync` where a role calls `syncfs`, and only when a writer
    /// waits for it.
    pub fn sync_with(&mut self, sync: impl FnMut() -> Result<(), String> + Send + 'static) {
        match DiskSync::start(Duration::from_secs(3_600), sync) {
            Ok(disk) => self.store.disk = disk,
            Err(e) => panic!("the sync of {}: {e}", self.name),
        }
    }

    /// The parts of `table` that a start does not trust (docs/spec/flow.md#doubt), by name.
    pub async fn in_doubt(&self, table: &str) -> Vec<String> {
        let sql = format!("SELECT DISTINCT _part FROM {table} WHERE {DOUBT} ORDER BY 1");
        let parts = self.store.clickhouse().query(&sql).fetch_all().await;
        parts.unwrap_or_else(|e| panic!("{table} of {}: {e}", self.name))
    }

    /// The writers that this pair opens from here on make no call, as those of a role that finds no folder on the disk of
    /// ClickHouse.
    pub async fn sync_each_insert(&mut self) -> Result<(), Error> {
        self.store.disk = DiskSync::each_insert(self.store.clickhouse()).await?;
        Ok(())
    }

    /// The writer of the live lane as the user `collect`, the user of the role that writes the record, with its own
    /// PostgreSQL connection: with the store's connection, the 2 of a test.
    pub async fn writer(&self) -> Writer {
        let pg = Connection::new(self.store.pg_config.clone(), None);
        let disk = self.store.disk().clone();
        match Writer::open(self.collect_client(Places::LIVE), pg, disk).await {
            Ok(w) => w,
            Err(e) => panic!("writer of {}: {e}", self.name),
        }
    }

    fn collect_client(&self, places: Places) -> Client {
        Client::new(without_text_index(self.clickhouse_as("collect")), places)
    }

    /// The writers of the two lanes of collect, as `writer` gives that of the live lane: without the collect lock.
    pub async fn writers(&self) -> Lanes<Writer> {
        self.writers_on(&self.store).await
    }

    /// `writers`, whose PostgreSQL connections are those of `store`: one of this pair, which can go through a proxy.
    pub async fn writers_on(&self, store: &Store) -> Lanes<Writer> {
        let pg = Lanes::each(|_| Connection::new(store.pg_config.clone(), None));
        let clients = Lanes {
            live: self.collect_client(Places::LIVE),
            bulk: self.collect_client(Places::HISTORY),
        };
        match Writer::lanes(clients, pg, store.disk().clone()).await {
            Ok(w) => w,
            Err(e) => panic!("writers of {}: {e}", self.name),
        }
    }

    /// The text of the stored event `id` is gone, as a rule takes it that does not keep it.
    pub async fn without_text(&self, id: &EventId) {
        let sql = format!(
            "ALTER TABLE events UPDATE content = '' WHERE id = unhex('{}') SETTINGS mutations_sync = 1",
            hex::encode(id.0)
        );
        if let Err(e) = self.clickhouse().query(&sql).execute().await {
            panic!("take the text of an event: {e}");
        }
    }

    /// The tables of the record that have rows from the day `since` on which the tray has not, each with how many.
    pub async fn not_in_the_tray(&self, since: Date) -> Vec<(String, u64)> {
        let of = [
            ("events", EVENT),
            (
                "copy_changes",
                "created_at, id, relay_url_id, change_number, method, with_auth, import_id",
            ),
            ("readings", "relay_url_id, started_at, looks_at, outcome"),
        ];
        let of = of.map(|(table, row)| {
            format!(
                "SELECT '{table}' AS of, count() AS lacks FROM {table} WHERE insert_day >= {} \
                 AND ({row}) NOT IN (SELECT {row} FROM tray_{table}) HAVING lacks > 0",
                since.days()
            )
        });
        let sql = of.join(" UNION ALL ");
        let found = self.clickhouse().query(&sql).fetch_all().await;
        found.unwrap_or_else(|e| panic!("compare the record with the tray: {e}"))
    }

    /// Of `lists` and of `ids`: the rows that no stored event gives, and those that one gives and the table lacks.
    pub async fn lists_differ(&self) -> [(u64, u64); 2] {
        let mut differ = [(0, 0); 2];
        for (n, (table, columns, gives, from)) in [
            (
                "lists",
                "name, value, created_at, kind, pk4, id4",
                format!(
                    "l.name, l.value, created_at, kind, pk4, {}",
                    short_key("id", 4)
                ),
                "events FINAL ARRAY JOIN lists AS l",
            ),
            (
                "ids",
                "id8, created_at, kind, pk4",
                format!("{}, created_at, kind, pk4", short_key("id", 8)),
                "events FINAL",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let (have, give) = (
                format!("SELECT {columns} FROM {table}"),
                format!("SELECT {gives} FROM {from}"),
            );
            let count = |of: &str, but: &str| {
                // `EXCEPT` alone counts a row that is there twice until a merge as one too many.
                format!(
                    "(SELECT count() FROM (SELECT * FROM ({of}) EXCEPT DISTINCT SELECT * FROM ({but})))"
                )
            };
            let sql = format!(
                "SELECT assumeNotNull({}), assumeNotNull({})",
                count(&have, &give),
                count(&give, &have)
            );
            let row = self.clickhouse().query(&sql).fetch_one().await;
            differ[n] = row.expect("compare the lists with the events");
        }
        differ
    }

    /// The rule that the known read rests on (docs/spec/collect.md#loose-months): the read knows each body of the record, so
    /// no copy of one is written again, and each copy has its body. A test of what takes rows away, brings them back
    /// or cuts an epoch calls it at its end.
    pub async fn known_by_the_rule(&self) {
        #[derive(clickhouse::Row, serde::Deserialize)]
        struct Body {
            kind: u16,
            pubkey: [u8; 32],
            created_at: u64,
            id: [u8; 32],
        }
        let ch = self.clickhouse();
        let bodies = ch
            .query("SELECT DISTINCT kind, pubkey, created_at, id FROM events")
            .fetch_all::<Body>()
            .await
            .expect("read the keys of the bodies");
        let key = |b: Body| Key {
            kind: Kind(b.kind),
            pubkey: PubKey(b.pubkey),
            created_at: b.created_at,
            id: EventId(b.id),
        };
        let keys: Vec<Key> = bodies.into_iter().map(key).collect();
        let known = stored(&self.store, &keys).await.expect("the known read");
        let lacks: Vec<&Key> = keys.iter().filter(|k| !known.contains(&k.id)).collect();
        assert!(lacks.is_empty(), "the known read leaves out {lacks:?}");
        let alone = ch
            .query("SELECT uniqExact(id) FROM copy_changes WHERE id NOT IN (SELECT id FROM events)")
            .fetch_one::<u64>()
            .await
            .expect("count the copies with no body");
        assert_eq!(alone, 0, "copies with no body");
    }

    /// The writer as the user `census`, the user of the census role, with its own PostgreSQL connection.
    pub async fn census_writer(&self) -> Writer {
        let pg = Connection::new(self.store.pg_config.clone(), None);
        let ch = Client::new(self.clickhouse_as("census"), Places::CENSUS);
        match Writer::open(ch, pg, self.store.disk().clone()).await {
            Ok(w) => w,
            Err(e) => panic!("census writer of {}: {e}", self.name),
        }
    }

    /// Revokes INSERT on the ClickHouse `table` of this database from the user `collect`: the engine refuses the
    /// writer's insert for real (docs/spec/code.md#integration).
    pub async fn revoke_insert(&self, table: &str) {
        self.revoke_insert_from("collect", table).await;
    }

    pub async fn grant_insert(&self, table: &str) {
        self.grant_insert_to("collect", table).await;
    }

    /// Revokes INSERT on the ClickHouse `table` of this database from `TempDb::user(user)`.
    pub async fn revoke_insert_from(&self, user: &str, table: &str) {
        let (name, user) = (&self.name, self.user(user));
        self.clickhouse()
            .query(&format!("REVOKE INSERT ON {name}.{table} FROM {user}"))
            .execute()
            .await
            .expect("REVOKE INSERT");
    }

    pub async fn grant_insert_to(&self, user: &str, table: &str) {
        let (name, user) = (&self.name, self.user(user));
        self.clickhouse()
            .query(&format!("GRANT INSERT ON {name}.{table} TO {user}"))
            .execute()
            .await
            .expect("GRANT INSERT");
    }

    /// The engine refuses inserts into every record table under `free` bytes of free space, as maintain sets it
    /// (`disk::apply_engine_setting`): above the free space of the disk, as when the disk filled up after that; 1: the
    /// disk has room.
    pub async fn refuse_inserts_under(&self, free: u64) {
        let ch = self.clickhouse();
        let record = "SELECT name FROM system.tables WHERE database = currentDatabase() AND storage_policy = 'record'";
        let tables: Vec<String> = ch
            .query(record)
            .fetch_all()
            .await
            .expect("the record tables");
        for table in tables {
            let sql = format!(
                "ALTER TABLE `{table}` MODIFY SETTING min_free_disk_bytes_to_perform_insert = {free}"
            );
            ch.query(&sql).execute().await.expect("the engine refusal");
        }
    }

    /// A census that gave its heartbeat at `at`, and whose words of the `active` relays hold for a day from it.
    pub async fn census_measures(&self, at: SystemTime) {
        let role = "INSERT INTO role_status (role, at, state, since, fields) VALUES ('census', $1, 'running', $1, '{}') \
                    ON CONFLICT (role) DO UPDATE SET at = $1, state = 'running'";
        let beat = self.postgres().execute(role, &[&at]).await;
        beat.expect("the heartbeat of the census");
        let hold = "UPDATE relay_url SET evidence_at = $1, health_until = $1::timestamptz + interval '1 day' WHERE state = 'active'";
        let held = self.postgres().execute(hold, &[&at]).await;
        held.expect("the words of the relays");
    }

    /// Makes PostgreSQL refuse every INSERT into `table` of this database, by a trigger: PostgreSQL has one role, a
    /// superuser, so no right can be revoked from the writer (docs/spec/code.md#isolation).
    pub async fn refuse_insert_postgres(&self, table: &str) {
        self.postgres()
            .batch_execute(&format!(
                "CREATE OR REPLACE FUNCTION refuse_insert() RETURNS trigger LANGUAGE plpgsql AS \
                 $$BEGIN RAISE EXCEPTION 'insert refused by the test'; END$$; \
                 CREATE TRIGGER refuse_insert BEFORE INSERT ON {table} FOR EACH ROW EXECUTE FUNCTION refuse_insert()"
            ))
            .await
            .expect("CREATE TRIGGER");
    }

    pub async fn allow_insert_postgres(&self, table: &str) {
        self.postgres()
            .batch_execute(&format!("DROP TRIGGER refuse_insert ON {table}"))
            .await
            .expect("DROP TRIGGER");
    }
}

/// The admin URL of the PostgreSQL of the tests.
fn postgres_url() -> String {
    std::env::var("BB_TEST_POSTGRES").unwrap_or_else(|_| POSTGRES_URL.to_owned())
}

/// The admin URL of the ClickHouse of the tests, with no database.
fn clickhouse_admin() -> ClickHouseUrl {
    let url = std::env::var("BB_TEST_CLICKHOUSE").unwrap_or_else(|_| CLICKHOUSE_URL.to_owned());
    ClickHouseUrl {
        database: None,
        ..ClickHouseUrl::parse(&url).expect("BB_TEST_CLICKHOUSE")
    }
}

/// The ClickHouse URL of a store of `TempDb::postgres_only`: it names a database that does not exist, and so says why.
fn no_clickhouse(admin: &ClickHouseUrl, name: &str) -> ClickHouseUrl {
    ClickHouseUrl {
        database: Some(format!("{name}_is_postgres_only")),
        ..admin.clone()
    }
}

/// The first key of the advisory lock of a number, "bbtu"; the number is the second one.
const NUMBERS: i32 = 0x6262_7475;

/// The form of a name of `TempDb::own`, with its number as the group. As each name of a test it starts with `t_`; no
/// name of a database has a `u` there.
const OF_A_NUMBER: &str = "^t_u([0-9]+)_";

/// A number that one `TempDb` holds, and no other on the engines: its ClickHouse users and settings profiles are
/// `t_u<number>_<what>` (`TempDb::own`). So their names come back: the server keeps about 0.45 MB for each user name that
/// ever ran a statement, until it stops (docs/spec/code.md#test-numbers).
struct Number {
    n: i32,
    /// The session whose advisory lock holds the number, on the shared PostgreSQL and in the database of its admin URL:
    /// such a lock is of one database, and this one is that of all tests. It says nothing more, so nobody drives its
    /// connection, which is open as long as this value lives, also after the runtime of the test, and ends with the
    /// process. In a `Mutex`, for tests share a `TempDb` between tasks and a connection is not `Sync`.
    _held: Mutex<Box<Session>>,
}

type Session = (
    tokio_postgres::Client,
    tokio_postgres::Connection<tokio_postgres::Socket, tokio_postgres::tls::NoTlsStream>,
);

impl Number {
    /// Takes the lowest number above `after` that no test holds and whose users run no statement on the server of `ch`:
    /// a killed test can leave one there, which would count in the query slots of the next user of that name. Then it
    /// drops what a killed test left of this number, so a user that the pair makes has only its own grants.
    async fn take(ch: &clickhouse::Client, after: i32) -> Number {
        let shared: tokio_postgres::Config = postgres_url().parse().expect("BB_TEST_POSTGRES");
        let (pg, mut connection) = shared
            .connect(tokio_postgres::NoTls)
            .await
            .expect("PostgreSQL of BB_TEST_POSTGRES");
        let take = async {
            let mut n = after;
            loop {
                // The scan ends at the first row that its filter lets through, so it takes one lock. PostgreSQL holds
                // at most 500 connections (`compose.yaml`).
                n = pg
                    .query_one(
                        "SELECT n FROM generate_series($2 + 1, $2 + 1000) AS n \
                         WHERE pg_try_advisory_lock($1, n) LIMIT 1",
                        &[&NUMBERS, &n],
                    )
                    .await
                    .expect("a free number")
                    .get(0);
                let runs: bool = ch
                    .query("SELECT count() > 0 FROM system.processes WHERE startsWith(user, ?)")
                    .bind(prefix(n))
                    .fetch_one()
                    .await
                    .expect("system.processes");
                if !runs {
                    return n;
                }
                pg.batch_execute("SELECT pg_advisory_unlock_all()")
                    .await
                    .expect("pg_advisory_unlock_all");
            }
        };
        let n = tokio::select! {
            n = take => n,
            end = &mut connection => panic!("PostgreSQL ended the connection of a number: {end:?}"),
        };
        if let Err(e) = drop_users(ch, n).await {
            panic!("the users that a killed test left: {e}");
        }
        Number {
            n,
            _held: Mutex::new(Box::new((pg, connection))),
        }
    }
}

/// How each name of the number `n` starts.
fn prefix(n: i32) -> String {
    format!("t_u{n}_")
}

/// Drops the users and the settings profiles of the number `n`, and with them every grant that they have. Only under the
/// lock of the number: another test makes users of these names.
async fn drop_users(ch: &clickhouse::Client, n: i32) -> Result<(), String> {
    for (what, table) in [("USER", "users"), ("SETTINGS PROFILE", "settings_profiles")] {
        let of = format!("SELECT name FROM system.{table} WHERE startsWith(name, ?)");
        let names = ch.query(&of).bind(prefix(n)).fetch_all::<String>().await;
        let names = names.map_err(|e| format!("{of}: {e}"))?;
        if !names.is_empty() {
            let sql = format!("DROP {what} IF EXISTS `{}`", names.join("`, `"));
            let done = ch.query_raw(&sql).execute().await;
            done.map_err(|e| format!("{sql}: {e}"))?;
        }
    }
    Ok(())
}

/// Makes the PostgreSQL database `name`, and gives the way to connect to it.
async fn create_postgres(admin: &tokio_postgres::Config, name: &str) -> tokio_postgres::Config {
    let (pg, connection) = admin
        .connect(tokio_postgres::NoTls)
        .await
        .expect("PostgreSQL of BB_TEST_POSTGRES");
    let connection = tokio::spawn(connection);
    pg.batch_execute(&format!("CREATE DATABASE {name}"))
        .await
        .expect("CREATE DATABASE in PostgreSQL");
    drop(pg);
    let _ = connection.await;
    let mut database = admin.clone();
    database.dbname(name);
    database
}

/// The collect of `TempDb::collect`, until this drops.
pub struct Collect(JoinHandle<()>);

impl Drop for Collect {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A job that goes on only when the test lets it: it waits before each statement that writes in ClickHouse, for it reads the
/// row of the governor first, and before each write of `derived`. So a test stops it at a place, and not at a time. While it
/// is held, a statement of the test on those two tables waits too, and with it all that follows on its connection.
pub struct Steps {
    pg: tokio_postgres::Client,
}

impl Steps {
    const HOLD: &str =
        "BEGIN; LOCK TABLE governor IN ACCESS EXCLUSIVE MODE; LOCK TABLE derived IN EXCLUSIVE MODE";

    /// Lets `job` go until it waits before a step for which `is_there` holds. What it gave, if it ended before.
    pub async fn until<T>(
        &self,
        mut job: Pin<&mut impl Future<Output = T>>,
        mut is_there: impl AsyncFnMut() -> bool,
    ) -> Option<T> {
        loop {
            tokio::select! {
                done = &mut job => return Some(done),
                () = self.waits() => {}
            }
            if is_there().await {
                return None;
            }
            // PostgreSQL gives a lock to the one that waits for it first: the job makes one step.
            let next = async { self.run(&format!("COMMIT; {}", Steps::HOLD)).await };
            tokio::select! {
                done = &mut job => return Some(done),
                () = next => {}
            }
        }
    }

    /// Whether the step before which the job waits is a write of `derived`.
    pub async fn is_checkpoint(&self) -> bool {
        self.wait("relation = 'derived'::regclass").await
    }

    /// Holds nothing from now on.
    pub async fn free(self) {
        self.run("COMMIT").await;
    }

    async fn run(&self, sql: &str) {
        self.pg.batch_execute(sql).await.expect("step a job");
    }

    /// Ends when the job waits; the ticks of the governor wait in another mode.
    async fn waits(&self) {
        let job = "relation = 'governor'::regclass AND mode = 'AccessShareLock' OR relation = 'derived'::regclass";
        while !self.wait(job).await {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// Whether a lock waits of which `which` holds.
    async fn wait(&self, which: &str) -> bool {
        let sql = format!(
            "SELECT 1 FROM pg_locks WHERE NOT granted AND ({which}) \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database())"
        );
        let rows = self.pg.query(&sql, &[]).await;
        !rows.expect("read the locks").is_empty()
    }
}

/// A statement that runs until this drops: a test holds a place of ClickHouse with it.
///
/// It takes some of the answer each second. ClickHouse ends a statement whose client takes nothing for 30 s
/// (`http_send_timeout`), and does not read that time from the settings of a statement.
pub struct Running(JoinHandle<()>);

impl Running {
    /// Returns once the statement runs, on the login of `store` and in one of its places.
    pub async fn on(store: &Store) -> Running {
        const EACH_SECOND: usize = 8 << 20;
        let sql = "SELECT number FROM numbers(1000000000000)";
        let rows = store.clickhouse().query(sql).fetch_bytes("RowBinary");
        let mut rows = rows.await.expect("a statement that a test holds");
        Running(tokio::spawn(async move {
            let mut pace = tokio::time::interval(Duration::from_secs(1));
            loop {
                pace.tick().await;
                let mut taken = 0;
                while taken < EACH_SECOND {
                    let part = rows.next().await.expect("the held statement goes on");
                    taken += part.expect("its answer has no end").len();
                }
            }
        }))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The clock of a chain that a test moves (`chain::Clock`): no epoch is due and no cold buffer ages until the test
/// sets a later time. It shows the deadline of the open epoch, so a test reads the epoch length without a wall clock.
#[derive(Clone)]
pub struct Manual {
    now: watch::Sender<i64>,
    asked: watch::Sender<Option<i64>>,
}

impl Manual {
    pub fn new(start_ms: i64) -> Manual {
        Manual {
            now: watch::Sender::new(start_ms),
            asked: watch::Sender::new(None),
        }
    }

    pub fn now(&self) -> i64 {
        *self.now.borrow()
    }

    pub fn set(&self, ms: i64) {
        self.now.send_replace(ms);
    }

    /// The last deadline the chain waits for: the end of its open epoch.
    pub fn deadline(&self) -> watch::Receiver<Option<i64>> {
        self.asked.subscribe()
    }
}

impl Clock for Manual {
    fn now_ms(&self) -> i64 {
        self.now()
    }

    fn until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        self.asked.send_if_modified(|asked| {
            let new = *asked != Some(at_ms);
            *asked = Some(at_ms);
            new
        });
        let mut now = self.now.subscribe();
        Box::pin(async move {
            // The sender lives in `self`, which outlives the wait.
            let _ = now.wait_for(|&n| n >= at_ms).await;
        })
    }
}

/// The chain of the lane of `writer` with no lane beside it, and the clean-stop mark at its end as `chain::run` sets
/// it: a test of what one lane does. `items` is a bounded channel, so a test sees when the chain takes no row.
pub async fn one_lane(
    items: mpsc::Receiver<Item>,
    writer: Writer,
    acks: watch::Sender<Option<Ack>>,
) -> Result<(), Error> {
    one_lane_to(items, writer, acks, mpsc::unbounded_channel().0).await
}

/// `one_lane`, whose acknowledged epochs tell `told`.
pub async fn one_lane_to(
    mut items: mpsc::Receiver<Item>,
    writer: Writer,
    acks: watch::Sender<Option<Ack>>,
    told: mpsc::UnboundedSender<Acked>,
) -> Result<(), Error> {
    let items = stream::poll_fn(move |cx| items.poll_recv(cx));
    let writer = chain::lane(items, writer, acks, told).await?;
    writer.mark_clean().await
}

/// The wall clock of the chain of a lane, on which its epochs end after 500 ms: a test that takes each step after the
/// rows of the one before waits for tens of them. 500 ms is the pace of W in collect (`admit::WATERMARK_EVERY`), so
/// there is still about one W an epoch.
pub struct Short(pub Lane);

impl Clock for Short {
    fn now_ms(&self) -> i64 {
        chain::Wall.now_ms()
    }

    fn until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let less = self.0.epoch() - Duration::from_millis(500);
        chain::Wall.until(at_ms - i64::try_from(less.as_millis()).unwrap_or(0))
    }
}

/// `writers`, each with the clock `Short` of its lane.
pub fn short(writers: Lanes<Writer>) -> Lanes<Writer> {
    let of = |lane, writer: Writer| {
        writer.with_inputs(chain::Inputs {
            clock: Arc::new(Short(lane)),
            ..chain::Inputs::default()
        })
    };
    Lanes {
        live: of(Lane::Live, writers.live),
        bulk: of(Lane::Bulk, writers.bulk),
    }
}

/// Both chains of collect, running.
pub struct Chains {
    pub rows: Rows,
    pub acks: Lanes<watch::Receiver<Option<Ack>>>,
    /// The cold bytes of each writer.
    pub cold: Lanes<watch::Receiver<ColdBytes>>,
    /// What each acknowledged epoch of both lanes tells.
    pub acked: mpsc::UnboundedReceiver<Acked>,
    pub run: JoinHandle<Result<(), Error>>,
}

/// Runs the chains of `writers`.
pub fn chains(writers: Lanes<Writer>) -> Chains {
    let (rows, items) = chain::queues(&writers);
    let acks = Lanes::each(|_| watch::Sender::new(None));
    let (told, acked) = mpsc::unbounded_channel();
    Chains {
        rows,
        cold: Lanes::each(|lane| writers.of(lane).cold()),
        acks: Lanes::each(|lane| acks.of(lane).subscribe()),
        acked,
        run: tokio::spawn(chain::run(items, writers, acks, told)),
    }
}

/// The id `n` of a large set at `created_at`, as a read of the record would give it, with no body behind it.
pub fn known_id(n: u64, created_at: u64) -> KnownId {
    let mut id = [0xAB; 32];
    // The first bytes differ, as those of real ids do.
    id[..8].copy_from_slice(&n.wrapping_mul(0x9e37_79b9_7f4a_7c15).to_be_bytes());
    KnownId::of(EventId(id), created_at, Kind(1))
}

/// That a relay which never had `id` announced it at `noticed_ms`.
pub fn announced(id: KnownId, noticed_ms: i64) -> PresenceChange {
    PresenceChange {
        created_at: id.created_at(),
        id: id.id(),
        kind: id.kind(),
        pubkey: None,
        seq: 0,
        method: Method::Neg,
        noticed_ms,
    }
}

/// What a producer sends to the chains of both lanes, with no chain and no engine, in the order of its sends.
pub struct Sent(Items);

/// The producer's end of the chains, and what it sends.
pub fn rows() -> (Rows, Sent) {
    let (rows, items) = queue::one_queue();
    (rows, Sent(items))
}

impl Sent {
    /// The next item; `None` once every clone of the producer's end is gone. A W is one item: both lanes get it.
    pub async fn recv(&mut self) -> Option<Item> {
        let item = self.0.next().await?;
        match item {
            Item::Watermark(_) => self.0.next().await,
            _ => Some(item),
        }
    }

    /// The number of rows sent that wait here.
    pub fn queued(&self) -> watch::Receiver<usize> {
        self.0.queued()
    }

    /// The next item that was sent, or `None`.
    pub fn try_recv(&mut self) -> Option<Item> {
        self.recv().now_or_never().flatten()
    }
}

/// What the chain of a lane does with a sealed epoch of no number: it takes the number, then commits. A second call sends
/// the same epoch again under it.
pub async fn commit(w: &mut Writer, epoch: &mut Epoch) -> Result<Ack, Error> {
    if epoch.number() == 0 {
        w.take_number(epoch).await?;
    }
    w.commit(epoch).await
}

/// `writer`, whose lane waits for a call once `live_journal` holds more than `bytes` that none has covered.
pub fn keep_at_most(mut writer: Writer, bytes: u64) -> Writer {
    writer.most = bytes;
    writer
}

/// What live heard of `relay` from `started_ms` to `ended_ms`: a reading that takes nothing else to make.
pub fn heard(relay: RelayId, started_ms: i64, ended_ms: i64) -> ReadingRows {
    let r = Reading {
        relay,
        started_ms,
        ended_ms,
        of: What::Live(Stop::Open),
        access: Access::Anon,
        kinds: KindRuns::all(),
        received: 0,
        rejected: Vec::new(),
        bytes: 0,
    };
    ReadingRows::new(&r, &[]).expect("a reading with no change")
}

/// An open epoch with this number, as the chain of a lane makes it.
pub fn epoch(number: u64) -> Epoch {
    Epoch::new(number)
}

/// Seals `epoch` at `at_ms` with the watermark `w_ms`, as the chain of a lane does when the epoch is due: the `insert_day` of
/// its rows is the UTC day of `at_ms`, and `w_ms` is the `w` of its `batch` row.
pub fn seal(epoch: &mut Epoch, at_ms: i64, w_ms: i64) {
    epoch.seal(at_ms, w_ms);
}

/// Pushes a `relay_state_log` copy row into a census epoch, as `CensusLock::copy_missing` does from a PostgreSQL row:
/// the tests of the census epoch write the copy table without a PostgreSQL row.
pub fn push_state_log(epoch: &mut CensusEpoch, row: StateLogRow) -> Result<(), Refused> {
    epoch.push_state_log(row)
}

/// `text` with each word `from` in it, a name with no letter, digit or `_` on either side, replaced by `to`.
fn rename(text: &str, from: &str, to: &str) -> String {
    let word = |c: Option<&u8>| c.is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_');
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (i, _) in text.match_indices(from) {
        if word(i.checked_sub(1).and_then(|j| b.get(j))) || word(b.get(i + from.len())) {
            continue;
        }
        out.push_str(&text[last..i]);
        out.push_str(to);
        last = i + from.len();
    }
    out.push_str(&text[last..]);
    out
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let (name, number) = (self.name.clone(), self.number.take());
        let ch = (self.shares != Shares::Postgres).then(|| self.ch_admin.clone());
        let pg = (self.shares != Shares::ClickHouse).then(|| self.pg_admin.clone());
        // Drop cannot await, and the runtime of a test is often single-threaded: the pair is removed on a thread with a
        // runtime of its own. A failure only leaves the pair for a later test, which removes it after 30 min.
        let removal = Removal {
            name: self.name.clone(),
            thread: Some(std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| e.to_string())?;
                let n = number.as_ref().map(|number| number.n);
                let removed = rt.block_on(remove(&name, n, ch.as_ref(), pg.as_ref()));
                // Not before: the next test with this number makes its users at once.
                drop(number);
                removed
            })),
        };
        // Never wait on a thread of the runtime: PostgreSQL runs DROP DATABASE only once every backend of the server
        // has taken its barrier, and a backend in its login takes it only after the answer of its client, which can be
        // another task of this thread. Each would wait for the other until `authentication_timeout`, 60 s. With no
        // runtime around it, `removal` ends here, and the drop waits.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn_blocking(move || drop(removal));
        }
    }
}

/// The thread that removes a pair. Its drop waits for that thread. A runtime waits at its end for a blocking task that
/// runs, and drops one that it has not started, so a task that holds this value keeps the runtime until the pair is
/// gone in both cases.
struct Removal {
    name: String,
    thread: Option<std::thread::JoinHandle<Result<(), String>>>,
}

impl Drop for Removal {
    fn drop(&mut self) {
        match self.thread.take().map(std::thread::JoinHandle::join) {
            None | Some(Ok(Ok(()))) => {}
            Some(Ok(Err(e))) => eprintln!("TempDb {}: not removed: {e}", self.name),
            Some(Err(_)) => eprintln!(
                "TempDb {}: not removed: the remove thread panicked",
                self.name
            ),
        }
    }
}

/// Removes everything whose name starts with `name`, the name of a pair, and what has its number `n` from the shared
/// servers `ch` and `pg`. Then, with both, on the connections and with the names that this took, it removes leftovers of
/// killed tests.
async fn remove(
    name: &str,
    n: Option<i32>,
    ch: Option<&ClickHouseUrl>,
    pg: Option<&tokio_postgres::Config>,
) -> Result<(), String> {
    let ch = ch.map(clickhouse_client);
    if let (Some(ch), Some(n)) = (&ch, n) {
        drop_users(ch, n).await?;
    }
    let own = |d: &str| d.starts_with(name);
    let Some(pg) = pg else {
        let ch = ch.ok_or("a pair with no shared server")?;
        let there = Names::of_clickhouse(&ch).await?;
        return there.of(own).remove_clickhouse(&ch, Whose::Own).await;
    };
    let (pg, connection) = pg
        .connect(tokio_postgres::NoTls)
        .await
        .map_err(|e| e.to_string())?;
    let connection = tokio::spawn(connection);
    let removed = async {
        let Some(ch) = ch else {
            let sql = format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)");
            return pg
                .batch_execute(&sql)
                .await
                .map_err(|e| format!("{sql}: {e}"));
        };
        let there = Names::read(&ch, &pg).await?;
        there.of(own).remove(&ch, &pg, Whose::Own).await?;
        if let Err(e) = leftovers(&there, &ch, &pg, unix_s()).await {
            eprintln!("TempDb {name}: the leftovers of killed tests: {e}");
        }
        Ok(())
    }
    .await;
    drop(pg);
    let _ = connection.await;
    removed
}

/// What the engines hold of tests: under names that start with `t_`, and the users of a number.
struct Names {
    clickhouse: Vec<String>,
    /// Each PostgreSQL database, and whether a client is connected to it.
    postgres: Vec<(String, bool)>,
    /// Each number that ClickHouse has a user or a settings profile of, and that no test held just before: killed tests
    /// left these. Empty with no PostgreSQL to ask.
    left: BTreeSet<i32>,
    /// The database of each ClickHouse grant and the shared user that holds it: a grant outlives its database. The
    /// grants of the users of a number go with them.
    grants: Vec<(String, String)>,
    /// The database, the table and the name of each row policy, which outlives its database too.
    policies: Vec<(String, String, String)>,
}

/// Whose names `Names::remove` removes.
#[derive(Clone, Copy, PartialEq)]
enum Whose {
    /// Those of the pair that ends: its connections are ended too, and the data is gone when the removal returns.
    Own,
    /// Those of a killed test: ClickHouse removes the data later, by itself.
    Left,
}

impl Names {
    /// Those of both engines.
    async fn read(ch: &clickhouse::Client, pg: &tokio_postgres::Client) -> Result<Names, String> {
        // First: a test drops its users before it lets its number go, so a number that is free here and still has a user
        // below is one that a killed test left, or one that a test took since, which its lock then shows.
        let held = pg
            .query(
                "SELECT objid::int FROM pg_locks WHERE locktype = 'advisory' AND classid::int = $1 AND objsubid = 2 \
                 AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
                &[&NUMBERS],
            )
            .await
            .map_err(|e| e.to_string())?;
        let mut clickhouse = Names::of_clickhouse(ch).await?;
        for number in held {
            clickhouse.left.remove(&number.get(0));
        }
        let postgres = pg
            .query(
                "SELECT datname::text, EXISTS (SELECT FROM pg_stat_activity a WHERE a.datid = d.oid \
                 AND a.backend_type = 'client backend') FROM pg_database d WHERE starts_with(datname, 't_')",
                &[],
            )
            .await
            .map_err(|e| e.to_string())?;
        Ok(Names {
            postgres: postgres.iter().map(|r| (r.get(0), r.get(1))).collect(),
            ..clickhouse
        })
    }

    async fn of_clickhouse(ch: &clickhouse::Client) -> Result<Names, String> {
        let (clickhouse, left, grants, policies) = tokio::try_join!(
            ch.query("SELECT name FROM system.databases WHERE startsWith(name, 't_')")
                .fetch_all(),
            ch.query(&format!(
                "SELECT DISTINCT toInt32(extract(name, '{OF_A_NUMBER}')) FROM \
                 (SELECT name FROM system.users UNION ALL SELECT name FROM system.settings_profiles) \
                 WHERE match(name, '{OF_A_NUMBER}')"
            ))
            .fetch_all::<i32>(),
            ch.query(&format!(
                "SELECT DISTINCT assumeNotNull(database), assumeNotNull(user_name) FROM system.grants \
                 WHERE startsWith(database, 't_') AND user_name IS NOT NULL AND NOT match(user_name, '{OF_A_NUMBER}')",
            ))
            .fetch_all(),
            ch.query(
                "SELECT database, table, short_name FROM system.row_policies \
                 WHERE startsWith(database, 't_')",
            )
            .fetch_all(),
        )
        .map_err(|e| e.to_string())?;
        Ok(Names {
            clickhouse,
            postgres: Vec::new(),
            left: left.into_iter().collect(),
            grants,
            policies,
        })
    }

    /// The databases that `database` takes, with the grants and the policies on them.
    fn of(&self, database: impl Fn(&str) -> bool) -> Names {
        fn only<T: Clone>(all: &[T], take: impl Fn(&T) -> bool) -> Vec<T> {
            all.iter().filter(|x| take(x)).cloned().collect()
        }
        Names {
            clickhouse: only(&self.clickhouse, |d| database(d)),
            postgres: only(&self.postgres, |(d, _)| database(d)),
            left: BTreeSet::new(),
            grants: only(&self.grants, |(d, _)| database(d)),
            policies: only(&self.policies, |(d, ..)| database(d)),
        }
    }

    /// Drops the databases and the policies, and revokes the grants. PostgreSQL comes first: the database there is what
    /// shows that a pair is at work (`leftovers`), so a removal that stops half way is finished by the next one.
    async fn remove(
        &self,
        ch: &clickhouse::Client,
        pg: &tokio_postgres::Client,
        whose: Whose,
    ) -> Result<(), String> {
        let force = match whose {
            Whose::Own => " WITH (FORCE)",
            Whose::Left => "",
        };
        for (d, _) in &self.postgres {
            let sql = format!("DROP DATABASE IF EXISTS \"{d}\"{force}");
            let done = pg.batch_execute(&sql).await;
            done.map_err(|e| format!("{sql}: {e}"))?;
        }
        self.remove_clickhouse(ch, whose).await
    }

    async fn remove_clickhouse(&self, ch: &clickhouse::Client, whose: Whose) -> Result<(), String> {
        let sync = match whose {
            Whose::Own => " SYNC",
            Whose::Left => "",
        };
        let mut sqls = Vec::new();
        for d in &self.clickhouse {
            sqls.push(format!("DROP DATABASE IF EXISTS `{d}`{sync}"));
        }
        let mut held: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for (d, user) in &self.grants {
            let on = held.entry(user).or_default();
            on.push(format!("ALL ON `{d}`.*"));
        }
        for (user, on) in held {
            sqls.push(format!("REVOKE {} FROM `{user}`", on.join(", ")));
        }
        if !self.policies.is_empty() {
            let policy = |(d, table, name): &(String, String, String)| {
                format!("`{name}` ON `{d}`.`{table}`")
            };
            let policies: Vec<String> = self.policies.iter().map(policy).collect();
            sqls.push(format!("DROP ROW POLICY IF EXISTS {}", policies.join(", ")));
        }
        for sql in sqls {
            let done = ch.query_raw(&sql).execute().await;
            done.map_err(|e| format!("{sql}: {e}"))?;
        }
        Ok(())
    }
}

/// The age from which a pair is a leftover of a killed test. No test runs so long. Soon, not after a day: with 27,700
/// objects of ended tests on the shared server one CREATE took 130 to 600 ms, and 1 ms with none (2026-12-23).
const LEFT_AFTER_S: u64 = 30 * 60;

/// How many leftover pairs, and how many leftover numbers, one call of `leftovers` tries: the test that ends waits for
/// them.
const AT_ONCE: usize = 4;

/// `pg_advisory_lock` key of `leftovers`, "bbtestkt", in the database of the admin URL.
const LOCK: i64 = 0x6262_7465_7374_6b74;

/// Removes leftovers of killed tests, which had no `Drop`: the users of up to `AT_ONCE` numbers that no test holds, and,
/// of up to `AT_ONCE` pairs that are older than `LEFT_AFTER_S` at `now_s`, the pair, its companions and the grants on
/// them. A pair whose PostgreSQL database has a client is at work, whatever its age, and stays; so does one that
/// ClickHouse shows in use (`in_use`).
///
/// Every `TempDb` on the shared servers calls it at its end, on what its own removal read, so with nothing left it does
/// nothing more. One process at a time removes, under a lock that ends with the connection of `pg`, also when the
/// process is killed; the others go on. A pair that an engine refuses to drop is printed and passed over: no test fails
/// for it, and the random start keeps it from standing before the others.
async fn leftovers(
    there: &Names,
    ch: &clickhouse::Client,
    pg: &tokio_postgres::Client,
    now_s: u64,
) -> Result<(), String> {
    // A name sorts by its stamp, so `new` is after each that is old enough.
    let since = now_s.saturating_sub(LEFT_AFTER_S);
    let new = format!("t_{since:010}_");
    let databases = there.clickhouse.iter();
    let mut old: BTreeSet<&str> = databases
        .chain(there.postgres.iter().map(|(d, _)| d))
        .chain(there.grants.iter().map(|(d, _)| d))
        .chain(there.policies.iter().map(|(d, ..)| d))
        .filter_map(|d| pair_of_database(d))
        .filter(|pair| **pair < *new)
        .collect();
    let at_work = there.postgres.iter().filter(|(_, client)| *client);
    for pair in at_work.filter_map(|(d, _)| pair_of_database(d)) {
        old.remove(pair);
    }
    if old.is_empty() && there.left.is_empty() {
        return Ok(());
    }
    let alone: bool = pg
        .query_one("SELECT pg_try_advisory_lock($1)", &[&LOCK])
        .await
        .map_err(|e| e.to_string())?
        .get(0);
    if !alone {
        return Ok(());
    }
    for n in there.left.iter().take(AT_ONCE) {
        // Under the lock of the number: a test that starts now takes another one.
        let is_left: bool = pg
            .query_one("SELECT pg_try_advisory_lock($1, $2)", &[&NUMBERS, n])
            .await
            .map_err(|e| e.to_string())?
            .get(0);
        if is_left {
            if let Err(e) = drop_users(ch, *n).await {
                eprintln!(
                    "TempDb: the users of number {n}, left by a killed test: not dropped: {e}"
                );
            }
            pg.execute("SELECT pg_advisory_unlock($1, $2)", &[&NUMBERS, n])
                .await
                .map_err(|e| e.to_string())?;
        }
    }
    if old.is_empty() {
        return Ok(());
    }
    let random = RandomState::new().hash_one(LOCK);
    let start = usize::try_from(random).unwrap_or(0) % old.len();
    let tried = AT_ONCE.min(old.len());
    for pair in old.iter().cycle().skip(start).take(tried) {
        let left = there.of(|d| pair_of_database(d) == Some(pair));
        let removed = match in_use(ch, pair, since).await {
            Ok(true) => Ok(()),
            Ok(false) => left.remove(ch, pg, Whose::Left).await,
            Err(e) => Err(e),
        };
        if let Err(e) = removed {
            eprintln!("TempDb: {pair}, left by a killed test: not removed: {e}");
        }
    }
    Ok(())
}

/// Whether a query or a merge runs in a ClickHouse database of `pair`, or one has a part made or a SELECT ended after
/// `since` (only a SELECT: a killed test leaves the CREATE and the GRANT of its own in the log). A harness of `gates/`
/// has a database of such a name in ClickHouse only, so no client in PostgreSQL shows that it is at work.
async fn in_use(ch: &clickhouse::Client, pair: &str, since: u64) -> Result<bool, String> {
    ch.query(
        "SELECT count() > 0 FROM (SELECT 1 FROM system.processes WHERE startsWith(current_database, ?) \
         UNION ALL SELECT 1 FROM system.parts WHERE startsWith(database, ?) \
         AND toUnixTimestamp(modification_time) > ? \
         UNION ALL SELECT 1 FROM system.merges WHERE startsWith(database, ?) \
         UNION ALL SELECT 1 FROM system.query_log WHERE event_date >= toDate(toDateTime(?)) \
         AND toUnixTimestamp(event_time) > ? AND query_kind = 'Select' \
         AND arrayExists(d -> startsWith(d, ?), databases))",
    )
    .bind(pair)
    .bind(pair)
    .bind(since)
    .bind(pair)
    .bind(since)
    .bind(since)
    .bind(pair)
    .fetch_one::<bool>()
    .await
    .map_err(|e| e.to_string())
}

/// The pair of a database: the database itself, or the one that it is a companion of (`gates/seeds/build` makes them).
fn pair_of_database(name: &str) -> Option<&str> {
    pair(name, &["", "_seeds"])
}

/// The `t_<unix>_<hex>` in `name`, when `name` as a whole is that with one of `suffixes`: 10 digits, the unix seconds
/// of today, then lower-case hex digits. `None` for every other name.
fn pair<'a>(name: &'a str, suffixes: &[&str]) -> Option<&'a str> {
    let whole = |pair: &&str| {
        let parts = pair.strip_prefix("t_").and_then(|p| p.split_once('_'));
        parts.is_some_and(|(unix, hex)| {
            unix.len() == 10
                && unix.bytes().all(|b| b.is_ascii_digit())
                && !hex.is_empty()
                && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
    };
    let mut without = suffixes.iter().filter_map(|s| name.strip_suffix(s));
    without.find(whole)
}

/// The document `doc` without `cost`, to compare it with another answer to the same question: no two of them take the
/// same time, and a merge of the parts between the two changes the rows that they read.
pub fn without_cost(mut doc: Value) -> Value {
    let cost = doc.as_object_mut().and_then(|doc| doc.remove("cost"));
    let is_whole = cost.is_some_and(|cost| cost.get("rows").is_some() && cost["ms"].is_u64());
    assert!(is_whole, "a document with rows and ms in its cost: {doc}");
    doc
}

/// `t_<unix seconds>_<16 hex digits>`, the name of a test database or of a container of a test's own
/// (docs/spec/code.md#own-engine). From the standard library only: the random keys of `RandomState` (new keys per
/// process, a different hasher per call) over a counter of this process.
pub fn fresh_name() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let unix = unix_s();
    let random =
        RandomState::new().hash_one((NEXT.fetch_add(1, Ordering::Relaxed), std::process::id()));
    format!("t_{unix}_{random:016x}")
}

fn unix_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Writes the rows of `ids` for the rows of `events` that `filter` keeps, as the chain does after its bodies: for the
/// bodies that a test wrote by SQL. `lists` has theirs.
pub async fn locate(store: &Store, filter: &str) {
    let insert = rebuild::Rows::of_chain(Locator::Ids).insert(filter);
    let insert = doubt::in_one_go(store.clickhouse().query(&insert));
    insert.execute().await.expect("the rows of ids");
}

/// `locator` waits for its whole rebuild from now on, or is whole again, as a rebuild says it.
pub async fn is_whole(pg: &tokio_postgres::Client, locator: Locator, whole: bool) {
    let state = if whole { "ok" } else { "rebuilding" };
    pg.execute(
        "INSERT INTO derived (tbl, done_insert_day, state, updated) VALUES ($1, 0, $2, now()) \
         ON CONFLICT (tbl) DO UPDATE SET state = EXCLUDED.state, updated = EXCLUDED.updated",
        &[&locator.as_str(), &state],
    )
    .await
    .expect("the state of a locator");
}
