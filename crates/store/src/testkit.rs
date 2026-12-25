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
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::Provenance;
use bigbrotr_core::{EventId, Kind, PubKey};
use futures_util::{FutureExt, StreamExt, TryStreamExt, stream};
use serde_json::Value;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::chain::queue::{self, Items};
use crate::chain::{self, Clock, Item, Rows};
use crate::client::{Client, Places};
use crate::dedupe::fallback::Key;
use crate::dedupe::known::stored;
use crate::migrations::{CLICKHOUSE, Mode, POSTGRES, Target, apply, migrate, statements};
use crate::ops::prune::Poorer;
use crate::ops::text_index::ON_INSERT;
use crate::pg::Connection;
use crate::url::ClickHouseUrl;
use crate::writer::{
    Ack, Acked, CensusEpoch, ColdBytes, Epoch, Lane, Lanes, Refused, StateLogRow, Writer, lower,
    lower_to,
};
use crate::{Engine, Error, Store, clickhouse_client};

pub mod ranking;
mod server;
#[cfg(test)]
mod tests;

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
/// insert into `sessions` has `collect_span` first. The views write inside the insert, and have no row of their own.
pub const INSERT_INTO: &str = "extract(query, '^INSERT INTO [^a-z]*([a-z0-9_]+)')";

/// The roles whose ClickHouse user a migrated pair has for itself (`TempDb::user`).
const OWN: [&str; 2] = ["collect", "census"];

/// The database `t_<unix>_<random>` in both engines. `Drop` removes everything whose name starts with that name: the
/// pair, its companions (`<name>_verify` of `backup verify`), the users of the pair, and the grants on all of them,
/// never a shared user or a role. Then it removes a few leftovers of killed tests (`leftovers`). All that is done before
/// it returns with no runtime around it, before the runtime ends inside one (`Removal`). It holds one PostgreSQL
/// connection and one ClickHouse client; the admin connections live only while the pair is made or removed. So a test
/// holds at most 2 connections per engine, and more only while `without_fsync` changes its tables (`ALTERS_AT_ONCE`).
pub struct TempDb {
    name: String,
    store: Store,
    /// The URLs of the admin user, with no database: they make and remove the pair.
    ch_admin: ClickHouseUrl,
    pg_admin: tokio_postgres::Config,
    /// The PostgreSQL URL of the admin user as given: `postgres_url` names this database in it.
    pg_url: String,
    /// The readers of the test, each made at the first call of `TempDb::reader` or `TempDb::reader_public`.
    reader: tokio::sync::OnceCell<String>,
    reader_public: tokio::sync::OnceCell<String>,
    holds: Holds,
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

/// What a `TempDb` has beside its empty databases.
#[derive(Clone, Copy, PartialEq)]
enum Holds {
    /// Nothing: the test runs `migrate` itself.
    Nothing,
    /// Every migration, and the users of `OWN` for itself. It can have a reader, which takes the settings profiles that
    /// `migrate` makes.
    Migrated,
    /// The PostgreSQL migrations, and no ClickHouse database (`TempDb::postgres_only`).
    PostgresOnly,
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

    /// Applies every migration, then gives the pair its users.
    async fn migrate(self) -> TempDb {
        // Boxed, as the users below: this future is part of the future of every test.
        if let Err(e) = Box::pin(migrate(&self.store, Mode::Apply)).await {
            panic!("migrate {}: {e}", self.name);
        }
        Box::pin(self.with_own_users()).await
    }

    /// Moves the grants on this database from the shared users `collect` and `census` to users of the pair
    /// (`TempDb::user`): each `GRANT` to a user with the grants on every test database makes the engine work through all
    /// of them for each of its sessions (docs/spec/code.md#users-of-a-pair). For an `unmigrated` pair whose tables the
    /// test has made, by a restore: a maintain that runs on it changes a setting of its `collect`, and the setting of a
    /// shared user holds for every test on the server.
    pub async fn with_own_users(mut self) -> TempDb {
        let name = &self.name;
        let shared = format!("REVOKE ALL ON {name}.* FROM {}", OWN.join(", "));
        let (_, _, revoked) = Box::pin(async {
            tokio::join!(
                self.make_user("collect"),
                self.make_user("census"),
                self.clickhouse().query_raw(&shared).execute(),
            )
        })
        .await;
        revoked.unwrap_or_else(|e| panic!("{shared}: {e}"));
        self.holds = Holds::Migrated;
        self
    }

    /// A pair as `new` makes it, whose ClickHouse tables write each part with no fsync: `fsync_after_insert` and
    /// `fsync_part_directory` are 0 where the migrations set 1. For the tests of what the writer and the chain write,
    /// not of how durably: a page cache that is lost is the crash drill's case. The test PostgreSQL of `compose.yaml`
    /// runs with `fsync=off` for the same reason. On the shared disk of the development host an insert into a table
    /// with fsync took 3 to 4 times as long (#1586), and the chain tests write thousands of them.
    pub async fn without_fsync() -> TempDb {
        let db = TempDb::new().await;
        let tables: Vec<String> = db
            .clickhouse()
            .query(
                "SELECT name FROM system.tables WHERE database = currentDatabase() AND endsWith(engine, 'MergeTree') \
                 AND match(create_table_query, 'fsync_(after_insert|part_directory) = 1')",
            )
            .fetch_all()
            .await
            .expect("the tables of the pair");
        let alters = tables.iter().map(|table| {
            db.clickhouse()
                .query(&format!(
                    "ALTER TABLE {table} MODIFY SETTING fsync_after_insert = 0, fsync_part_directory = 0"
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
        let files: Vec<_> = POSTGRES.iter().map(|m| (Engine::Postgres, m)).collect();
        if let Err(e) = apply(&store, &files).await {
            panic!("the PostgreSQL files in {name}: {e}");
        }
        TempDb {
            name,
            store,
            ch_admin,
            pg_admin,
            pg_url,
            reader: tokio::sync::OnceCell::new(),
            reader_public: tokio::sync::OnceCell::new(),
            holds: Holds::PostgresOnly,
            shares: Shares::Both,
        }
    }

    /// An empty pair, for the tests of `migrate` itself.
    pub async fn unmigrated() -> TempDb {
        let mut db = TempDb::unmigrated_on(clickhouse_admin(), postgres_url()).await;
        db.shares = Shares::Both;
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
        TempDb {
            name,
            store,
            ch_admin,
            pg_admin,
            pg_url,
            reader: tokio::sync::OnceCell::new(),
            reader_public: tokio::sync::OnceCell::new(),
            holds: Holds::Nothing,
            shares: Shares::ClickHouse,
        }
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

    /// The rows of `sql`, a read of `system.query_log` with the name of this database bound to its one `?`, once
    /// it gives at least `n`, the rows the test knows must come. ClickHouse sends the answer of a query before it adds
    /// the `QueryFinish` row of that query to the log (`finishExecutedQuery`: the answer, then `onFinish`), so a
    /// `SYSTEM FLUSH LOGS` just after the last answer can come before that row. The flush and the read are made again
    /// until there are `n` rows, at most 100 times, never on a clock; then the rows come as they are, and the
    /// assertion of the caller fails on a missing or an extra row and shows them.
    pub async fn query_log<T: clickhouse::RowOwned + clickhouse::RowRead>(
        &self,
        sql: &str,
        n: usize,
    ) -> Vec<T> {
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

    /// The password of the ClickHouse URL: the parameter `{password:String}` of a migration statement run by hand.
    pub fn clickhouse_password(&self) -> &str {
        &self.ch_admin.password
    }

    /// The ClickHouse user of `role` on this pair, for SQL and URLs that a test writes by hand. A migrated pair has a
    /// `collect` and a `census` for itself, `<database>_<role>`, each with what the ClickHouse migrations give that
    /// role, on this database only. A pair that the test migrates itself has the shared ones, as an installation. Any
    /// other name is the name of the user.
    pub fn user(&self, role: &str) -> String {
        if self.holds == Holds::Migrated && OWN.contains(&role) {
            format!("{}_{role}", self.name)
        } else {
            role.to_owned()
        }
    }

    /// The URL of this database as `TempDb::user(user)`: a user that a migration or this pair made has the password of
    /// the engine URL.
    fn clickhouse_url_as(&self, user: &str) -> ClickHouseUrl {
        if self.holds == Holds::PostgresOnly {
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
            match self.holds {
                Holds::PostgresOnly => Store::unasked(clickhouse_client(&ch), &ch, &pg).await,
                Holds::Nothing | Holds::Migrated => Store::open(&ch, &pg).await,
            }
        })
        .await;
        store.unwrap_or_else(|e| panic!("store of {} as {}: {e}", self.name, ch.user))
    }

    /// A store of this pair whose jobs run under `settings` and not under those of `bb_jobs`: the profile
    /// `<database>_jobs`, for a limit that a test can reach (docs/spec/flow.md#jobs-limits).
    pub async fn store_limited(&self, settings: &str) -> Store {
        let profile = format!("{}_jobs", self.name);
        let sql = format!("CREATE SETTINGS PROFILE {profile} SETTINGS {settings}");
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

    /// The reader of this test, for `clickhouse_as` and `store_as`: the user `<database>_reader`, made at the first
    /// call. In this database it has what `reader` has: the grants, the profiles and the login with the password of the
    /// engine URL. Its query slots are its own: the engine counts the 16 of `max_concurrent_queries_for_user`
    /// (docs/spec/api.md#sql-limits) by user over the whole server, and on the shared engines every test of every
    /// checkout and gate that read as the one `reader` took from them, so a read failed with code 202 (#1928, #1937).
    ///
    /// Only of a migrated pair: the user takes the settings profiles `bb_reader` and `bb_reader_modes`, which
    /// the schema file makes for the whole server. On an unmigrated pair it would be made only where an earlier
    /// test had migrated, and on a fresh engine its `ALTER USER ... SETTINGS PROFILE` fails with code 180 (`THERE_IS_NO_PROFILE`).
    pub async fn reader(&self) -> String {
        self.reader_of(&self.reader, "reader").await
    }

    /// The anonymous reader of this test, the user `<database>_reader_public`: what `TempDb::reader` is to `reader`,
    /// it is to `reader_public`, with the profile `bb_public` and 8 query slots of its own.
    pub async fn reader_public(&self) -> String {
        self.reader_of(&self.reader_public, "reader_public").await
    }

    async fn reader_of(&self, made: &tokio::sync::OnceCell<String>, role: &str) -> String {
        assert!(
            self.holds == Holds::Migrated,
            "the {role} of {} needs a migrated pair (TempDb::new)",
            self.name
        );
        made.get_or_init(|| self.make_user(role)).await.clone()
    }

    /// Makes the user `<database>_<role>` by the statements of the ClickHouse migrations that make the user `role`, in
    /// the order of the files, with its name in the place of `role`, as `migrate` runs them in this database. Grants
    /// that follow each other go in one statement: the engine runs the access statements of all tests one by one.
    async fn make_user(&self, role: &str) -> String {
        let user = format!("{}_{role}", self.name);
        let ch = self.clickhouse();
        let target = Target::of(self.store.clickhouse())
            .await
            .expect("the database and the cores of ClickHouse");
        let to = format!(" TO {user}");
        let mut sqls: Vec<String> = Vec::new();
        for statement in CLICKHOUSE.iter().flat_map(|m| statements(m.parts().0)) {
            // The word `reader`, not the profile `bb_reader`; the comment lines before a statement are no code.
            let code: Vec<&str> = statement
                .lines()
                .filter(|l| !l.trim_start().starts_with("--"))
                .collect();
            let code = code.join("\n");
            let code = code.trim();
            let named = rename(code, role, &user);
            if named == code
                || ![
                    "CREATE USER",
                    "ALTER USER",
                    "GRANT",
                    "REVOKE",
                    "CREATE ROW POLICY",
                ]
                .iter()
                .any(|k| code.starts_with(k))
            {
                continue;
            }
            let sql = target.statement(&named);
            let before = sqls.last_mut().filter(|s| s.starts_with("GRANT "));
            match (before, sql.strip_prefix("GRANT ")) {
                (Some(grants), Some(grant)) if grants.ends_with(&to) && grant.ends_with(&to) => {
                    grants.truncate(grants.len() - to.len());
                    grants.push_str(&format!(", {grant}"));
                }
                _ => sqls.push(sql),
            }
        }
        assert!(
            !sqls.is_empty(),
            "no statement of the migrations makes {role}"
        );
        for sql in sqls {
            ch.query_raw(&sql)
                .param("password", self.clickhouse_password())
                .execute()
                .await
                .unwrap_or_else(|e| panic!("the {role} of {}: {sql}: {e}", self.name));
        }
        user
    }

    /// The writer of the live lane as the user `collect`, the user of the role that writes the record, with its own
    /// PostgreSQL connection: with the store's connection, the 2 of a test.
    pub async fn writer(&self) -> Writer {
        let pg = Connection::new(self.store.pg_config.clone(), None);
        match Writer::open(self.collect_client(Places::LIVE), pg).await {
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
        match Writer::lanes(clients, pg).await {
            Ok(w) => w,
            Err(e) => panic!("writers of {}: {e}", self.name),
        }
    }

    /// The stored event `id` is lowered to `meta` for good, as a mark leaves it.
    pub async fn lower(&self, id: &EventId) {
        if let Err(e) = lower(&self.store, id).await {
            panic!("{e}");
        }
    }

    /// The rule that the known read rests on (docs/spec/collect.md#loose-months): the read knows each body of the record, so
    /// no copy of one is written again, and each sighting has its body. A test of what takes rows away, brings them back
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
        let known = stored(&self.store, Provenance::All, &keys)
            .await
            .expect("the known read");
        let lacks: Vec<&Key> = keys.iter().filter(|k| !known.contains(&k.id)).collect();
        assert!(lacks.is_empty(), "the known read leaves out {lacks:?}");
        let alone = ch
            .query("SELECT uniqExact(id) FROM sightings WHERE id NOT IN (SELECT id FROM events)")
            .fetch_one::<u64>()
            .await
            .expect("count the sightings with no body");
        assert_eq!(alone, 0, "sightings with no body");
    }

    /// The stored events `ids` are lowered to `to` by the level copy of `prune --marked`, whatever their marks.
    pub async fn lower_to(&self, ids: &[EventId], to: Poorer) {
        if let Err(e) = lower_to(&self.store, ids, to).await {
            panic!("{e}");
        }
    }

    /// The writer as the user `census`, the user of the census role, with its own PostgreSQL connection.
    pub async fn census_writer(&self) -> Writer {
        let pg = Connection::new(self.store.pg_config.clone(), None);
        let ch = Client::new(self.clickhouse_as("census"), Places::CENSUS);
        match Writer::open(ch, pg).await {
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

    /// A census that gave its heartbeat at `at`, and whose words of the `active` relays hold for a day from it.
    pub async fn census_measures(&self, at: SystemTime) {
        let role = "INSERT INTO role_status (role, at, state, since, fields) VALUES ('census', $1, 'running', $1, '{}') \
                    ON CONFLICT (role) DO UPDATE SET at = $1, state = 'running'";
        let beat = self.postgres().execute(role, &[&at]).await;
        beat.expect("the heartbeat of the census");
        let hold = "UPDATE relay SET evidence_at = $1, health_until = $1::timestamptz + interval '1 day' WHERE state = 'active'";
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

/// An open epoch with this number, as the chain of a lane makes it.
pub fn epoch(number: u64) -> Epoch {
    Epoch::new(number, Provenance::All)
}

/// Seals `epoch` at `at_ms` with the watermark `w_ms`, as the chain of a lane does when the epoch is due: the `ins` of
/// its rows is the UTC day of `at_ms`, and `w_ms` is the `w` of its `batch` row.
pub fn seal(epoch: &mut Epoch, at_ms: i64, w_ms: i64) {
    epoch.seal(at_ms, w_ms);
}

/// The rows pushed into `epoch` from now on follow provenance `off`, as in an epoch of a writer `with_provenance(Off)`:
/// no sighting, and a copy after the first of its id only counted (docs/spec/config.md#provenance). A sighting pushed
/// before stays, and `Writer::commit` refuses the epoch.
pub fn provenance_off(epoch: &mut Epoch) {
    epoch.set_provenance_off();
}

/// Pushes a `relay_state_log` copy row into a census epoch, as `CensusLock::copy_missing` does from a PostgreSQL row:
/// the tests of the census epoch write the copy table without a PostgreSQL row.
pub fn push_state_log(epoch: &mut CensusEpoch, row: StateLogRow) -> Result<(), Refused> {
    epoch.push_state_log(row)
}

/// `text` with each word `from` in it, a name with no letter, digit or `_` on either side, replaced by `to`: the profile
/// `bb_reader` keeps its name where `reader` becomes the reader of a test.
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
        let name = self.name.clone();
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
                rt.block_on(remove(&name, ch.as_ref(), pg.as_ref()))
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

/// Removes everything whose name starts with `name`, the name of a pair, from the shared servers `ch` and `pg`. Then, with
/// both, on the connections and with the names that this took, it removes leftovers of killed tests.
async fn remove(
    name: &str,
    ch: Option<&ClickHouseUrl>,
    pg: Option<&tokio_postgres::Config>,
) -> Result<(), String> {
    let ch = ch.map(clickhouse_client);
    let own = |n: &str| n.starts_with(name);
    let Some(pg) = pg else {
        let ch = ch.ok_or("a pair with no shared server")?;
        let there = Names::of_clickhouse(&ch).await?;
        return there.of(own, own).remove_clickhouse(&ch, Whose::Own).await;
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
        there.of(own, own).remove(&ch, &pg, Whose::Own).await?;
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

/// What the engines hold under names that start with `t_`.
struct Names {
    clickhouse: Vec<String>,
    /// Each PostgreSQL database, and whether a client is connected to it.
    postgres: Vec<(String, bool)>,
    /// The ClickHouse users.
    users: Vec<String>,
    /// The ClickHouse settings profiles.
    profiles: Vec<String>,
    /// The database of each ClickHouse grant and the user that holds it: a grant outlives its database.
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
        let clickhouse = Names::of_clickhouse(ch).await?;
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
        let (clickhouse, users, profiles, grants, policies) = tokio::try_join!(
            ch.query("SELECT name FROM system.databases WHERE startsWith(name, 't_')")
                .fetch_all(),
            ch.query("SELECT name FROM system.users WHERE startsWith(name, 't_')")
                .fetch_all(),
            ch.query("SELECT name FROM system.settings_profiles WHERE startsWith(name, 't_')")
                .fetch_all(),
            ch.query(
                "SELECT DISTINCT assumeNotNull(database), assumeNotNull(user_name) FROM system.grants \
                 WHERE startsWith(database, 't_') AND user_name IS NOT NULL",
            )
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
            users,
            profiles,
            grants,
            policies,
        })
    }

    /// The databases that `database` takes, with the grants and the policies on them, and the users and profiles that
    /// `user` takes.
    fn of(&self, database: impl Fn(&str) -> bool, user: impl Fn(&str) -> bool) -> Names {
        fn only<T: Clone>(all: &[T], take: impl Fn(&T) -> bool) -> Vec<T> {
            all.iter().filter(|x| take(x)).cloned().collect()
        }
        Names {
            clickhouse: only(&self.clickhouse, |d| database(d)),
            postgres: only(&self.postgres, |(d, _)| database(d)),
            users: only(&self.users, |u| user(u)),
            profiles: only(&self.profiles, |p| user(p)),
            grants: only(&self.grants, |(d, _)| database(d)),
            policies: only(&self.policies, |(d, ..)| database(d)),
        }
    }

    /// Drops the databases, the users, the profiles and the policies, and revokes the grants of the users that stay.
    /// PostgreSQL comes first: the database there is what shows that a pair is at work (`leftovers`), so a removal that
    /// stops half way is finished by the next one.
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
        if !self.users.is_empty() {
            sqls.push(format!("DROP USER IF EXISTS `{}`", self.users.join("`, `")));
        }
        if !self.profiles.is_empty() {
            let profiles = self.profiles.join("`, `");
            sqls.push(format!("DROP SETTINGS PROFILE IF EXISTS `{profiles}`"));
        }
        for d in &self.clickhouse {
            sqls.push(format!("DROP DATABASE IF EXISTS `{d}`{sync}"));
        }
        let mut stay: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for (d, user) in self.grants.iter().filter(|(_, u)| !self.users.contains(u)) {
            let on = stay.entry(user).or_default();
            on.push(format!("ALL ON `{d}`.*"));
        }
        for (user, on) in stay {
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

/// How many leftover pairs one call of `leftovers` tries: the test that ends waits for them.
const AT_ONCE: usize = 4;

/// `pg_advisory_lock` key of `leftovers`, "bbtestkt", in the database of the admin URL.
const LOCK: i64 = 0x6262_7465_7374_6b74;

/// Removes leftovers of killed tests, which had no `Drop`: of up to `AT_ONCE` pairs that are older than `LEFT_AFTER_S`
/// at `now_s`, the pair, its companions, its users and the grants on them. A pair whose PostgreSQL database has a client
/// is at work, whatever its age, and stays; so does one that ClickHouse shows in use (`in_use`).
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
        .chain(there.users.iter().filter_map(|u| pair_of_user(u)))
        .chain(there.profiles.iter().filter_map(|p| pair_of_user(p)))
        .filter(|pair| **pair < *new)
        .collect();
    let at_work = there.postgres.iter().filter(|(_, client)| *client);
    for pair in at_work.filter_map(|(d, _)| pair_of_database(d)) {
        old.remove(pair);
    }
    if old.is_empty() {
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
    let random = RandomState::new().hash_one(LOCK);
    let start = usize::try_from(random).unwrap_or(0) % old.len();
    let tried = AT_ONCE.min(old.len());
    for pair in old.iter().cycle().skip(start).take(tried) {
        let left = there.of(
            |d| pair_of_database(d) == Some(pair),
            |u| pair_of_user(u) == Some(pair),
        );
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

/// The pair of a database: the database itself, or the one that it is a companion of (`backup verify`, `backup run` and
/// `gates/seeds/build` make them).
fn pair_of_database(name: &str) -> Option<&str> {
    pair(name, &["", "_verify", "_seeds"])
}

/// The pair of a user or of a profile that a pair has for itself.
fn pair_of_user(name: &str) -> Option<&str> {
    let own = ["_collect", "_census", "_reader", "_reader_public", "_jobs"];
    pair(name, &own)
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
