//! `TempDb`: a database pair of its own for each test, migrated, with the real users and grants, on the shared engines
//! of `compose.yaml` (docs/spec/code.md#integration, docs/spec/code.md#isolation). The other crates take it through the
//! feature `testkit` of a dev-dependency.
#![allow(
    clippy::panic,
    clippy::expect_used,
    reason = "a failure of the test kit ends the test that uses it"
)]

use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::migrations::{Mode, migrate};
use crate::url::ClickHouseUrl;
use crate::{Store, clickhouse_client};

/// The engines of `compose.yaml`, as `tools/gate` sets them.
const CLICKHOUSE_URL: &str = "http://bigbrotr:bigbrotr@127.0.0.1:18123";
const POSTGRES_URL: &str = "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres";

/// The repair of a ClickHouse that a checkout older than its storage policies recreated (docs/spec/code.md#isolation).
const REPAIR: &str =
    "git show origin/dev:compose.yaml | docker compose -f - up -d --wait clickhouse";

/// The database `t_<unix>_<random>` in both engines. `Drop` removes that pair and the grants on it, never a user or a
/// role. It holds one PostgreSQL connection and one ClickHouse client; the admin connections live only while the pair
/// is made or removed, so a test holds at most 2 connections per engine.
pub struct TempDb {
    name: String,
    store: Store,
    /// The URLs of the admin user, with no database: they make and remove the pair.
    ch_admin: ClickHouseUrl,
    pg_admin: tokio_postgres::Config,
}

impl TempDb {
    /// A pair with every migration of this binary applied.
    pub async fn new() -> TempDb {
        let db = TempDb::unmigrated().await;
        if let Err(e) = migrate(&db.store, Mode::Apply).await {
            panic!("migrate {}: {e}", db.name);
        }
        db
    }

    /// An empty pair, for the tests of `migrate` itself.
    pub async fn unmigrated() -> TempDb {
        let ch_url =
            std::env::var("BB_TEST_CLICKHOUSE").unwrap_or_else(|_| CLICKHOUSE_URL.to_owned());
        let pg_url = std::env::var("BB_TEST_POSTGRES").unwrap_or_else(|_| POSTGRES_URL.to_owned());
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

    /// The connection of the store, in this database.
    pub fn postgres(&self) -> &tokio_postgres::Client {
        self.store.postgres()
    }

    /// The password of the ClickHouse URL: the parameter `{password:String}` of a migration statement run by hand.
    pub fn clickhouse_password(&self) -> &str {
        &self.ch_admin.password
    }

    /// A client of this database as `user`, a user that a migration created: it has the password of the engine URL.
    pub fn clickhouse_as(&self, user: &str) -> clickhouse::Client {
        clickhouse_client(&ClickHouseUrl {
            user: user.to_owned(),
            database: Some(self.name.clone()),
            ..self.ch_admin.clone()
        })
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let (name, ch, pg) = (
            self.name.clone(),
            self.ch_admin.clone(),
            self.pg_admin.clone(),
        );
        // Drop cannot await, and the runtime of a test is often single-threaded: the pair is removed on a thread with a
        // runtime of its own. A failure only leaves the pair for the full gate, which drops it after 24 h.
        let removed = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            rt.block_on(remove(&name, &ch, &pg))
        })
        .join();
        match removed {
            Ok(Ok(())) => {}
            Ok(Err(e)) => eprintln!("TempDb {}: not removed: {e}", self.name),
            Err(_) => eprintln!(
                "TempDb {}: not removed: the remove thread panicked",
                self.name
            ),
        }
    }
}

async fn remove(name: &str, ch: &ClickHouseUrl, pg: &tokio_postgres::Config) -> Result<(), String> {
    let admin = clickhouse_client(ch);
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

/// `t_<unix seconds>_<16 hex digits>`, from the standard library only: the random keys of `RandomState` (new keys per
/// process, a different hasher per call) over a counter of this process.
fn fresh_name() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let random =
        RandomState::new().hash_one((NEXT.fetch_add(1, Ordering::Relaxed), std::process::id()));
    format!("t_{unix}_{random:016x}")
}
