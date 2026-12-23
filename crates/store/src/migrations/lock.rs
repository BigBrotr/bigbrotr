//! The schema lock and the announcement (docs/spec/deploy.md#upgrade, docs/spec/data.md#postgresql): every role holds
//! the PostgreSQL advisory lock `SCHEMA` in shared mode while it runs and reads `migration_announce` at each governor
//! tick; `migrate` writes the announcement, then waits for the lock in exclusive mode, which it gets only when every
//! role has released its hold.

use std::time::{Duration, SystemTime};

use tokio_postgres::Client;

use super::{Files, LOCK, On, Step};
use crate::chain::Clock;
use crate::pg::Ended;
use crate::pg::rows::migration_announce::{self, Announce};
use crate::{Error, Store, pg_error, postgres_client};

/// The key of the schema lock, "bbschema".
pub(crate) const SCHEMA: i64 = 0x6262_7363_6865_6d61;

/// The longest wait of `migrate` for the schema lock (start value, `DECISIONS.md`): it holds a cancel of a running
/// `BACKUP` by maintain, measured at 81 s and 97 s on ClickHouse 26.8.59.11.
pub const SCHEMA_WAIT: Duration = Duration::from_secs(300);

/// The time between two tries of the lock: a role releases its hold at its next governor tick (10 s).
const POLL: Duration = Duration::from_secs(1);

/// The schema lock in shared mode, held by a role on a PostgreSQL connection of its own while it runs. The lock ends
/// with the connection: `release`, a drop, or a lost connection, which `lost` sees.
pub struct SchemaLock {
    client: Client,
    ended: Ended,
}

impl SchemaLock {
    /// Takes the lock in shared mode on a new connection that `pg_stat_activity` names `bigbrotr <role>`, so a
    /// `migrate` that gives up names the role. It waits while a `migrate` applies. `None`: a migration is announced,
    /// and the lock is released again: the role waits for `migrate` (docs/spec/deploy.md#upgrade, the role start table).
    pub async fn shared(store: &Store, role: &str) -> Result<Option<SchemaLock>, Error> {
        let lock = SchemaLock::read(store, role).await?;
        if lock.announced().await?.is_some() {
            lock.release().await?;
            return Ok(None);
        }
        Ok(Some(lock))
    }

    /// Takes the lock in shared mode for one short read of the schema (`schema docs`), on a new connection named
    /// `bigbrotr <command>`. It waits while a `migrate` applies, and an announcement does not make it let go: it holds
    /// the lock for one read, and a `migrate` that waits tries the lock again each `POLL`.
    pub async fn read(store: &Store, command: &str) -> Result<SchemaLock, Error> {
        let mut config = store.pg_config.clone();
        config.application_name(format!("bigbrotr {command}"));
        let (client, ended) = postgres_client(&config).await?;
        client
            .execute("SELECT pg_advisory_lock_shared($1)", &[&SCHEMA])
            .await
            .map_err(pg_error("take the schema lock in shared mode"))?;
        Ok(SchemaLock { client, ended })
    }

    /// Settles when the connection of the lock has ended, for any cause (`pg_terminate_backend`, a restart of
    /// PostgreSQL, a cut socket): PostgreSQL released the lock with the session, so a `migrate` may take it in exclusive
    /// mode from then on. A role waits on it beside its tick, so it sees the end of the socket at once, not at the next
    /// read (#1898). A connection that ended already settles at once.
    pub async fn lost(&self) {
        self.ended.wait().await;
    }

    /// The announcement of a `migrate` that waits for the lock, read on the connection that holds it, so an error also
    /// says that the lock may be lost. A row is live only while a `migrate` holds its own lock on a session that began
    /// before the row was written: a row that a killed `migrate` left pauses no role, also while a later `migrate`
    /// holds the lock before it deletes that row (`clear`).
    pub async fn announced(&self) -> Result<Option<Announce>, Error> {
        live(&self.client).await
    }

    /// The migrations that are pending, as `Mode::Check`, with the PostgreSQL ledger read on the connection of the lock:
    /// so the read proves the hold, and it waits for no other call on `store`.
    pub async fn pending(&self, store: &Store) -> Result<Vec<Step>, Error> {
        let pending = super::pending(store, Files::BINARY, On::Lock(&self.client)).await?;
        Ok(super::steps(&pending.todo))
    }

    /// Releases the lock now; the connection closes.
    pub async fn release(self) -> Result<(), Error> {
        self.client
            .execute("SELECT pg_advisory_unlock_shared($1)", &[&SCHEMA])
            .await
            .map_err(pg_error("release the schema lock"))?;
        Ok(())
    }
}

/// The live announcement (`SchemaLock::announced`), read on a new connection that takes no lock. A role that paused
/// for a migration waits with it: it takes the schema lock again only once the row is gone, so it holds nothing while
/// `migrate` waits, and a `migrate` that gives up never names it (docs/spec/collect.md#start-stop-crash, "An upgrade";
/// docs/spec/deploy.md#upgrade, steps 2 and 4).
pub async fn announcement(store: &Store) -> Result<Option<Announce>, Error> {
    let (client, _) = postgres_client(&store.pg_config).await?;
    live(&client).await
}

/// The row of `migration_announce` while a `migrate` that began before it holds its lock; `None` with no table.
async fn live(client: &Client) -> Result<Option<Announce>, Error> {
    let at = "read the migration announce and the holder of the migrate lock";
    let table: bool = client
        .query_one("SELECT to_regclass('migration_announce') IS NOT NULL", &[])
        .await
        .map_err(pg_error(at))?
        .get(0);
    if !table {
        return Ok(None);
    }
    let live: bool = client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM migration_announce m, pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
               WHERE m.id = 1 AND l.locktype = 'advisory' AND l.granted AND l.objsubid = 1 \
               AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
               AND ((l.classid::bigint << 32) | l.objid::bigint) = $1 AND a.backend_start <= m.at)",
            &[&LOCK],
        )
        .await
        .map_err(pg_error(at))?
        .get(0);
    if !live {
        return Ok(None);
    }
    migration_announce::read(client).await
}

/// Deletes an announcement that a killed `migrate` left: under the lock of `migrate` no other `migrate` waits, so any
/// row is old. Every run does it, also with nothing pending.
pub(super) async fn clear(pg: &Client) -> Result<(), Error> {
    let table: bool = pg
        .query_one("SELECT to_regclass('migration_announce') IS NOT NULL", &[])
        .await
        .map_err(pg_error("find the table migration_announce"))?
        .get(0);
    if table {
        migration_announce::delete(pg).await?;
    }
    Ok(())
}

/// Writes the announcement of `last`, the full name of the last migration to apply. A database whose ledger is
/// older than the table writes none: no role of this binary runs on it. Returns whether it wrote one.
pub(super) async fn announce(pg: &Client, last: String) -> Result<bool, Error> {
    let table: bool = pg
        .query_one("SELECT to_regclass('migration_announce') IS NOT NULL", &[])
        .await
        .map_err(pg_error("find the table migration_announce"))?
        .get(0);
    if table {
        let a = Announce {
            version: last,
            at: SystemTime::now(),
        };
        migration_announce::write(pg, &a).await?;
    }
    Ok(table)
}

/// Takes the schema lock in exclusive mode: a try at once, then one each `POLL`, until `wait` has passed on `clock`.
/// Then it names each other session that holds the lock, and takes nothing.
pub(super) async fn exclusive(pg: &Client, wait: Duration, clock: &dyn Clock) -> Result<(), Error> {
    let wait_ms = i64::try_from(wait.as_millis()).unwrap_or(i64::MAX);
    let deadline = clock.now_ms().saturating_add(wait_ms);
    let mut end = clock.until(deadline);
    loop {
        let got: bool = pg
            .query_one("SELECT pg_try_advisory_lock($1)", &[&SCHEMA])
            .await
            .map_err(pg_error("take the schema lock in exclusive mode"))?
            .get(0);
        if got {
            return Ok(());
        }
        if clock.now_ms() >= deadline {
            let mut holders = holders(pg).await?;
            if holders.is_empty() {
                holders.push("a session that released it as it was read".to_owned());
            }
            return Err(Error::SchemaHeld {
                waited_s: wait.as_secs(),
                holders,
            });
        }
        tokio::select! {
            () = &mut end => {}
            () = tokio::time::sleep(POLL) => {}
        }
    }
}

/// The sessions that hold the schema lock, as `pg_locks` and `pg_stat_activity` name them.
async fn holders(pg: &Client) -> Result<Vec<String>, Error> {
    let rows = pg
        .query(
            "SELECT l.pid, coalesce(nullif(a.application_name, ''), 'no application name'), \
                    coalesce(a.usename::text, ''), coalesce(a.client_addr::text, 'local'), \
                    coalesce(to_char(a.backend_start AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), '') \
             FROM pg_locks l LEFT JOIN pg_stat_activity a ON a.pid = l.pid \
             WHERE l.locktype = 'advisory' AND l.granted AND l.objsubid = 1 AND l.pid <> pg_backend_pid() \
               AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
               AND ((l.classid::bigint << 32) | l.objid::bigint) = $1 \
             ORDER BY l.pid",
            &[&SCHEMA],
        )
        .await
        .map_err(pg_error("read the holders of the schema lock"))?;
    Ok(rows
        .iter()
        .map(|r| {
            let (pid, name, user, from, since): (i32, String, String, String, String) =
                (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4));
            format!("{name} (pid {pid}, user {user}, from {from}, since {since})")
        })
        .collect())
}

/// The end of a run that announced: the announcement goes, then the lock, so a role that sees the row gone and takes
/// its shared hold again waits until the files are applied.
pub(super) async fn end(pg: &Client, announced: bool, held: bool) -> Result<(), Error> {
    let deleted = if announced {
        migration_announce::delete(pg).await.map(drop)
    } else {
        Ok(())
    };
    if held {
        pg.execute("SELECT pg_advisory_unlock($1)", &[&SCHEMA])
            .await
            .map_err(pg_error("release the schema lock"))?;
    }
    deleted
}
