//! `TempDb`: a database pair of its own for each test, migrated, with the real users and grants, on the shared engines
//! of `compose.yaml` (docs/spec/code.md#integration, docs/spec/code.md#isolation). The other crates take it through the
//! feature `testkit` of a dev-dependency.
#![allow(
    clippy::panic,
    clippy::expect_used,
    reason = "a failure of the test kit ends the test that uses it"
)]

use std::future::Future;
use std::hash::{BuildHasher, RandomState};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::Provenance;
use tokio::sync::watch;

use crate::chain::Clock;

use crate::migrations::{CLICKHOUSE, Mode, Target, migrate, statements};
use crate::pg::Connection;
use crate::url::ClickHouseUrl;
use crate::writer::{CensusEpoch, Epoch, Refused, StateLogRow, Writer};
use crate::{Store, clickhouse_client};

/// The engines of `compose.yaml`, as `tools/gate` sets them.
const CLICKHOUSE_URL: &str = "http://bigbrotr:bigbrotr@127.0.0.1:18123";
const POSTGRES_URL: &str = "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres";

/// The repair of a ClickHouse that a checkout older than its storage policies recreated (docs/spec/code.md#isolation).
const REPAIR: &str =
    "git show origin/dev:compose.yaml | docker compose -f - up -d --wait clickhouse";

/// The database `t_<unix>_<random>` in both engines. `Drop` removes that pair, the grants on it and the reader of the
/// test (`TempDb::reader`), never another user or a role: before it returns with no runtime around it, before the
/// runtime ends inside one (`Removal`). It holds one PostgreSQL connection and one ClickHouse client; the admin
/// connections live only while the pair is made or removed, so a test holds at most 2 connections per engine.
pub struct TempDb {
    name: String,
    store: Store,
    /// The URLs of the admin user, with no database: they make and remove the pair.
    ch_admin: ClickHouseUrl,
    pg_admin: tokio_postgres::Config,
    /// The PostgreSQL URL of the admin user as given: `postgres_url` names this database in it.
    pg_url: String,
    /// Whether the test asked for its reader: then `Drop` removes that user. Set before the first statement that makes
    /// it, so a make that fails half way leaves no user either.
    reader_asked: tokio::sync::Mutex<bool>,
    /// Whether `migrate` ran on this pair: the reader takes the settings profiles that it makes (`TempDb::reader`).
    migrated: bool,
}

impl TempDb {
    /// A pair with every migration of this binary applied.
    pub async fn new() -> TempDb {
        let mut db = TempDb::unmigrated().await;
        if let Err(e) = migrate(&db.store, Mode::Apply).await {
            panic!("migrate {}: {e}", db.name);
        }
        db.migrated = true;
        db
    }

    /// A pair with every migration of this binary applied, whose PostgreSQL database is on the server of `pg_url`, an
    /// admin URL with no database: a server of the test's own, with limits that the shared one has not.
    pub async fn on_postgres(pg_url: &str) -> TempDb {
        let mut db = TempDb::unmigrated_on(pg_url.to_owned()).await;
        if let Err(e) = migrate(&db.store, Mode::Apply).await {
            panic!("migrate {}: {e}", db.name);
        }
        db.migrated = true;
        db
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
        for table in tables {
            db.clickhouse()
                .query(&format!(
                    "ALTER TABLE {table} MODIFY SETTING fsync_after_insert = 0, fsync_part_directory = 0"
                ))
                // Nor of the metadata file that the change writes.
                .with_setting("fsync_metadata", "0")
                .execute()
                .await
                .expect("ALTER TABLE MODIFY SETTING");
        }
        db
    }

    /// An empty pair, for the tests of `migrate` itself.
    pub async fn unmigrated() -> TempDb {
        TempDb::unmigrated_on(
            std::env::var("BB_TEST_POSTGRES").unwrap_or_else(|_| POSTGRES_URL.to_owned()),
        )
        .await
    }

    async fn unmigrated_on(pg_url: String) -> TempDb {
        let ch_url =
            std::env::var("BB_TEST_CLICKHOUSE").unwrap_or_else(|_| CLICKHOUSE_URL.to_owned());
        let ch_admin = ClickHouseUrl {
            database: None,
            ..ClickHouseUrl::parse(&ch_url).expect("BB_TEST_CLICKHOUSE")
        };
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
        let (pg, connection) = pg_admin
            .connect(tokio_postgres::NoTls)
            .await
            .expect("PostgreSQL of BB_TEST_POSTGRES");
        let connection = tokio::spawn(connection);
        pg.batch_execute(&format!("CREATE DATABASE {name}"))
            .await
            .expect("CREATE DATABASE in PostgreSQL");
        drop(pg);
        let _ = connection.await;

        let ch_db = ClickHouseUrl {
            database: Some(name.clone()),
            ..ch_admin.clone()
        };
        let mut pg_db = pg_admin.clone();
        pg_db.dbname(&name);
        let store = Store::open(&ch_db, &pg_db)
            .await
            .expect("connect to the test pair");
        TempDb {
            name,
            store,
            ch_admin,
            pg_admin,
            pg_url,
            reader_asked: tokio::sync::Mutex::new(false),
            migrated: false,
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
        self.store.clickhouse()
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

    /// The URL of this database as `user`, a user that a migration created: it has the password of the engine URL.
    fn clickhouse_url_as(&self, user: &str) -> ClickHouseUrl {
        ClickHouseUrl {
            user: user.to_owned(),
            database: Some(self.name.clone()),
            ..self.ch_admin.clone()
        }
    }

    /// A client of this database as `user`.
    pub fn clickhouse_as(&self, user: &str) -> clickhouse::Client {
        clickhouse_client(&self.clickhouse_url_as(user))
    }

    /// A store of this pair as `user` in ClickHouse, as the role of that user opens it: its reads pass only with the
    /// grants of the user. It has its own PostgreSQL connection: with the store's connection, the 2 of a test.
    pub async fn store_as(&self, user: &str) -> Store {
        match Store::open(&self.clickhouse_url_as(user), &self.store.pg_config).await {
            Ok(s) => s,
            Err(e) => panic!("store of {} as {user}: {e}", self.name),
        }
    }

    /// The reader of this test, for `clickhouse_as` and `store_as`: the user `<database>_reader`, made at the first
    /// call by the statements of the ClickHouse migrations that make `reader`, with its name in their place, as
    /// `migrate` runs them. So in this database it has what `reader` has: the grants, the profiles and the login with
    /// the password of the engine URL. Its query slots are its own: the engine counts the 16 of
    /// `max_concurrent_queries_for_user` (docs/spec/api.md#sql-limits) by user over the whole server, and on the shared
    /// engines every test of every checkout and gate that read as the one `reader` took from them, so a read failed
    /// with code 202 (#1928, #1937). `Drop` removes the user. A test killed before its `Drop` leaves its user; the
    /// first reader made after its database is gone removes it.
    ///
    /// Only of a migrated pair: the user takes the settings profiles `bb_reader` and `bb_reader_modes`, which
    /// the schema file makes for the whole server. On an unmigrated pair it would be made only where an earlier
    /// test had migrated, and on a fresh engine its `ALTER USER ... SETTINGS PROFILE` fails with code 180 (`THERE_IS_NO_PROFILE`).
    pub async fn reader(&self) -> String {
        assert!(
            self.migrated,
            "the reader of {} needs a migrated pair (TempDb::new)",
            self.name
        );
        let user = format!("{}_reader", self.name);
        let mut asked = self.reader_asked.lock().await;
        if !*asked {
            *asked = true;
            self.remove_left_readers().await;
            self.make_reader(&user).await;
        }
        user
    }

    /// Removes the readers of the tests whose database is gone. The users first, then the databases: a test makes its
    /// database before its reader, so a user read here whose database the next read does not show belongs to a test
    /// that ended.
    async fn remove_left_readers(&self) {
        let ch = self.clickhouse();
        let users: Vec<String> = ch
            .query("SELECT name FROM system.users WHERE match(name, '^t_[0-9]+_[0-9a-f]+_reader$')")
            .fetch_all()
            .await
            .expect("read system.users");
        let databases: Vec<String> = ch
            .query("SELECT name FROM system.databases WHERE match(name, '^t_[0-9]+_[0-9a-f]+$')")
            .fetch_all()
            .await
            .expect("read system.databases");
        for user in users {
            if user
                .strip_suffix("_reader")
                .is_some_and(|d| !databases.iter().any(|x| x == d))
            {
                ch.query_raw(&format!("DROP USER IF EXISTS `{user}`"))
                    .execute()
                    .await
                    .unwrap_or_else(|e| panic!("DROP USER {user}: {e}"));
            }
        }
    }

    /// Runs the statements of the ClickHouse migrations that make `reader` (a user statement that names it), in the
    /// order of the files, with `user` in its place, as `migrate` runs them in this database.
    async fn make_reader(&self, user: &str) {
        let ch = self.clickhouse();
        let target = Target::of(ch)
            .await
            .expect("the database and the cores of ClickHouse");
        let mut made = 0;
        for m in CLICKHOUSE {
            for statement in statements(m.parts().0) {
                // The word `reader`, not the profile `bb_reader`; the comment lines before a statement are no code.
                let code: Vec<&str> = statement
                    .lines()
                    .filter(|l| !l.trim_start().starts_with("--"))
                    .collect();
                let code = code.join("\n");
                let code = code.trim();
                let named = rename(code, "reader", user);
                if named == code
                    || !["CREATE USER", "ALTER USER", "GRANT", "REVOKE"]
                        .iter()
                        .any(|k| code.starts_with(k))
                {
                    continue;
                }
                let sql = target.statement(&named);
                ch.query_raw(&sql)
                    .param("password", self.clickhouse_password())
                    .execute()
                    .await
                    .unwrap_or_else(|e| panic!("the reader of {}: {sql}: {e}", self.name));
                made += 1;
            }
        }
        assert!(made > 0, "no statement of the migrations makes reader");
    }

    /// The writer as the user `collect`, the user of the role that writes the record, with its own PostgreSQL
    /// connection: with the store's connection, the 2 of a test.
    pub async fn writer(&self) -> Writer {
        let pg = Connection::new(self.store.pg_config.clone(), false);
        match Writer::open(self.clickhouse_as("collect"), pg).await {
            Ok(w) => w,
            Err(e) => panic!("writer of {}: {e}", self.name),
        }
    }

    /// The writer as the user `census`, the user of the census role, with its own PostgreSQL connection.
    pub async fn census_writer(&self) -> Writer {
        let pg = Connection::new(self.store.pg_config.clone(), false);
        match Writer::open(self.clickhouse_as("census"), pg).await {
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

    /// Revokes INSERT on the ClickHouse `table` of this database from `user`, a user that a migration created.
    pub async fn revoke_insert_from(&self, user: &str, table: &str) {
        let name = &self.name;
        self.clickhouse()
            .query(&format!("REVOKE INSERT ON {name}.{table} FROM {user}"))
            .execute()
            .await
            .expect("REVOKE INSERT");
    }

    pub async fn grant_insert_to(&self, user: &str, table: &str) {
        let name = &self.name;
        self.clickhouse()
            .query(&format!("GRANT INSERT ON {name}.{table} TO {user}"))
            .execute()
            .await
            .expect("GRANT INSERT");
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

/// An open epoch with this number, as `chain::run` makes it.
pub fn epoch(number: u64) -> Epoch {
    Epoch::new(number, Provenance::All)
}

/// Seals `epoch` at `at_ms` with the watermark `w_ms`, as `chain::run` does when the epoch is due: the `ins` of its
/// rows is the UTC day of `at_ms`, and `w_ms` is the `w` of its `batch` row.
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
        let (name, ch, pg) = (
            self.name.clone(),
            self.ch_admin.clone(),
            self.pg_admin.clone(),
        );
        let reader = (*self.reader_asked.get_mut()).then(|| format!("{name}_reader"));
        // Drop cannot await, and the runtime of a test is often single-threaded: the pair is removed on a thread with a
        // runtime of its own. A failure only leaves the pair for the full gate, which drops it after 24 h.
        let removal = Removal {
            name: self.name.clone(),
            thread: Some(std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| e.to_string())?;
                rt.block_on(remove(&name, reader.as_deref(), &ch, &pg))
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

async fn remove(
    name: &str,
    reader: Option<&str>,
    ch: &ClickHouseUrl,
    pg: &tokio_postgres::Config,
) -> Result<(), String> {
    let admin = clickhouse_client(ch);
    // The reader before its database: no user of a live test is ever without its database (`TempDb::reader`).
    if let Some(user) = reader {
        admin
            .query_raw(&format!("DROP USER IF EXISTS `{user}`"))
            .execute()
            .await
            .map_err(|e| e.to_string())?;
    }
    admin
        .query_raw(&format!("DROP DATABASE IF EXISTS {name} SYNC"))
        .execute()
        .await
        .map_err(|e| e.to_string())?;
    // Grants name the database (docs/spec/code.md#isolation) and outlive it: the users keep only their grants on
    // the databases that exist.
    let users: Vec<String> = admin
        .query("SELECT DISTINCT assumeNotNull(user_name) FROM system.grants WHERE database = ? AND user_name IS NOT NULL")
        .bind(name)
        .fetch_all()
        .await
        .map_err(|e| e.to_string())?;
    for user in users {
        admin
            .query_raw(&format!("REVOKE ALL ON {name}.* FROM `{user}`"))
            .execute()
            .await
            .map_err(|e| e.to_string())?;
    }
    let (client, connection) = pg
        .connect(tokio_postgres::NoTls)
        .await
        .map_err(|e| e.to_string())?;
    let connection = tokio::spawn(connection);
    // FORCE ends the connection of the store too.
    let dropped = client
        .batch_execute(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .await;
    drop(client);
    let _ = connection.await;
    dropped.map_err(|e| e.to_string())
}

/// `t_<unix seconds>_<16 hex digits>`, the name of a test database or of a container of a test's own
/// (docs/spec/code.md#own-engine). From the standard library only: the random keys of `RandomState` (new keys per
/// process, a different hasher per call) over a counter of this process.
pub fn fresh_name() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let random =
        RandomState::new().hash_one((NEXT.fetch_add(1, Ordering::Relaxed), std::process::id()));
    format!("t_{unix}_{random:016x}")
}
