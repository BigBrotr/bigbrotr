//! The advisory locks of the store (docs/spec/data.md#postgresql): one key per lock, in one encoding, one read of
//! "a session holds it", and the job lock on a session of its own. The schema lock of `migrate` is in
//! `migrations::lock`.

use std::borrow::Cow;
use std::num::NonZeroU16;
use std::time::Duration;

use tokio_postgres::{Client, GenericClient};

use crate::pg::rows::open_epoch::BodyWriter;
use crate::writer::Lane;
use crate::{Error, Store, pg_error};

/// An advisory lock key: the SQL of its one bigint, as `pg_advisory_lock(bigint)` takes it. `pg_locks` shows the
/// bigint as two halves, `classid` the high one and `objid` the low one, with `objsubid` 1 (the PostgreSQL manual,
/// "Advisory locks"). A job lock is named: its key is `hashtext(name)`, so other processes take it by its name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Key {
    /// The name in logs and errors.
    pub(crate) name: Cow<'static, str>,
    sql: Cow<'static, str>,
}

impl Key {
    /// "bbcollec": the lock of the one collect of a database. Both lanes of its writer hold it in shared mode
    /// (`pg::Held`); whoever may not run beside a collect takes it alone.
    pub(crate) const COLLECT: Key = Key::new("collect", "x'6262636f6c6c6563'::bigint");
    /// "bbcensus": the lock of the one census of a database.
    pub(crate) const CENSUS: Key = Key::new("census", "x'626263656e737573'::bigint");
    /// "bbepochn": a take of an epoch number holds it to the end of its transaction (docs/spec/flow.md#epoch-number). No
    /// hash, as a job lock has: a job of the same hash would stop the chain of collect while it runs.
    pub(crate) const EPOCH_NUMBER: Key = Key::new("epoch_number", "x'626265706f63686e'::bigint");
    /// One compaction at a time.
    pub(crate) const COMPACT: Key = Key::new("compact", "hashtext('compact')::bigint");
    /// One discovery pass at a time, of the census or of `relay discover` (`discover::Queue`).
    pub(crate) const DISCOVER: Key = Key::new("discover", "hashtext('discover')::bigint");
    /// One prune action at a time (docs/spec/data.md#prune-restart).
    pub(crate) const PRUNE: Key = Key::new("prune", "hashtext('prune')::bigint");
    /// Collect pauses while a session holds it (docs/spec/collect.md#prune-pause).
    pub(crate) const PRUNE_PAUSE: Key = Key::new("prune_pause", "hashtext('prune_pause')::bigint");
    /// Whoever writes stored rows again holds it in shared mode, and a prune takes it alone for each statement that
    /// removes rows (`writer::copies`).
    pub(crate) const COPIES: Key = Key::new("copies", "hashtext('copies')::bigint");
    /// A collect that waits for a prune holds it in shared mode, and nothing waits for it: the session says that the
    /// process lives (`prune::Waiting`).
    pub(crate) const PRUNE_WAITS: Key = Key::new("prune_waits", "hashtext('prune_waits')::bigint");
    /// The day job, a rebuild of a statistics table, or a removal of whole months: `day::LOCK` of `crates/jobs`. Of the
    /// three only a removal has it, or `DAY_JOB`, as a `JobLock`. A rebuild and a removal wait for this one alone, and
    /// take `DAY_JOB` only when it is free, so no two of the three wait for each other.
    pub(crate) const DAY_PASS: Key = Key::new("day_pass", "hashtext('day_pass')::bigint");
    /// The day job alone, from before it takes `DAY_PASS`; a rebuild while it counts closed days; and a removal beside a
    /// rebuild: `day::JOB` of `crates/jobs`.
    pub(crate) const DAY_JOB: Key = Key::new("day_job", "hashtext('day_job')::bigint");
    /// One writer at the backup target (docs/spec/deploy.md#backup).
    pub(crate) const BACKUP: Key = Key::new("backup", "hashtext('backup')::bigint");

    /// "bblalive" and "bblabulk": the one session of a lane of the writer of collect.
    pub(crate) fn lane(lane: Lane) -> Key {
        match lane {
            Lane::Live => Key::new("live", "x'62626c616c697665'::bigint"),
            Lane::Bulk => Key::new("bulk", "x'62626c6162756c6b'::bigint"),
        }
    }

    const fn new(name: &'static str, sql: &'static str) -> Key {
        Key {
            name: Cow::Borrowed(name),
            sql: Cow::Borrowed(sql),
        }
    }

    /// The lock of the one process that writes the import run `run`, by the name of its job (docs/spec/data.md#import).
    pub(crate) fn import(run: NonZeroU16) -> Key {
        let name = BodyWriter::Import(run).to_string();
        Key {
            sql: format!("hashtext('{name}')::bigint").into(),
            name: name.into(),
        }
    }

    /// The SQL of the bigint.
    pub(crate) fn sql(&self) -> &str {
        &self.sql
    }

    /// The SQL condition that a session of this database holds this lock: any holder counts, also a shared one.
    pub(crate) fn held_sql(&self) -> String {
        held_sql(&self.sql)
    }
}

/// The SQL condition that a session of this database holds the advisory lock of the bigint `key`, an SQL expression:
/// a key of `Key`, or the key of a job that a column names (`hashtext(j.name)::bigint`).
pub(crate) fn held_sql(key: &str) -> String {
    format!("EXISTS (SELECT 1 FROM {})", holders_sql(key))
}

/// The SQL of the rows of `pg_locks`, as `l`, by which a session of this database holds the advisory lock of the bigint
/// `key`, from `FROM` on: a caller can add a condition with `AND`.
pub(crate) fn holders_sql(key: &str) -> String {
    format!(
        "pg_locks l WHERE l.locktype = 'advisory' AND l.granted AND l.objsubid = 1 \
           AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
           AND ((l.classid::bigint << 32) | l.objid::bigint) = {key}"
    )
}

/// Whether a session of this database holds `key`.
pub(crate) async fn held(c: &impl GenericClient, key: &Key) -> Result<bool, Error> {
    c.query_one(&format!("SELECT {}", key.held_sql()), &[])
        .await
        .map(|r| r.get(0))
        .map_err(pg_error(format!(
            "read the holder of the lock {}",
            key.name
        )))
}

/// Takes the lock `key` with no wait until the end of the transaction `tx`; false while another session holds it.
pub(crate) async fn try_in_transaction(
    tx: &tokio_postgres::Transaction<'_>,
    key: &Key,
) -> Result<bool, Error> {
    tx.query_one(
        &format!("SELECT pg_try_advisory_xact_lock({})", key.sql),
        &[],
    )
    .await
    .map(|r| r.get(0))
    .map_err(pg_error(format!("take the lock {}", key.name)))
}

/// A job lock on a PostgreSQL session of its own: the lock ends with the session, so a crash frees it, and no other
/// statement of the store waits behind it. The client never connects again, so an answer on it proves that the
/// session has held the lock since the take.
pub(crate) struct JobLock {
    pub(crate) pg: Client,
    key: Key,
}

impl JobLock {
    /// A session for the lock, which it does not hold yet.
    pub(crate) async fn open(config: &tokio_postgres::Config, key: Key) -> Result<JobLock, Error> {
        let pg = session(config, &key).await?;
        Ok(JobLock { pg, key })
    }

    /// The lock when it is free; `None` while another session holds it.
    pub(crate) async fn try_take(store: &Store, key: Key) -> Result<Option<JobLock>, Error> {
        let lock = JobLock::open(&store.pg_config, key).await?;
        Ok(lock.try_alone().await?.then_some(lock))
    }

    /// The lock, waited for with no bound.
    pub(crate) async fn take(store: &Store, key: Key) -> Result<JobLock, Error> {
        let lock = JobLock::open(&store.pg_config, key).await?;
        lock.ask("pg_advisory_lock").await?;
        Ok(lock)
    }

    /// Takes the lock in shared mode, waited for with no bound.
    pub(crate) async fn share(&self) -> Result<(), Error> {
        self.ask("pg_advisory_lock_shared").await.map(drop)
    }

    /// Takes the lock with no wait; false while another session holds it.
    pub(crate) async fn try_alone(&self) -> Result<bool, Error> {
        Ok(self.ask("pg_try_advisory_lock").await?.get(0))
    }

    /// `share` with no wait; false while a session holds the lock alone or waits for it so.
    pub(crate) async fn try_share(&self) -> Result<bool, Error> {
        Ok(self.ask("pg_try_advisory_lock_shared").await?.get(0))
    }

    /// The answer of the lock function `f` for the key.
    async fn ask(&self, f: &str) -> Result<tokio_postgres::Row, Error> {
        let Key { sql, name } = &self.key;
        self.pg
            .query_one(&format!("SELECT {f}({sql})"), &[])
            .await
            .map_err(pg_error(format!("take the job lock {name}")))
    }

    /// The lock, waited for up to `wait`; `None` at the bound. A bound of 0 waits 1 ms: `lock_timeout` 0 is no bound.
    pub(crate) async fn take_within(
        store: &Store,
        key: Key,
        wait: Duration,
    ) -> Result<Option<JobLock>, Error> {
        let lock = JobLock::open(&store.pg_config, key).await?;
        Ok(lock.lock_within(wait).await?.then_some(lock))
    }

    /// Takes the lock on this session after an `unlock`, waited for up to `wait`; false at the bound.
    pub(crate) async fn lock_within(&self, wait: Duration) -> Result<bool, Error> {
        let at = format!("take the job lock {}", self.key.name);
        let ms = wait.as_millis().max(1);
        self.pg
            .batch_execute(&format!("SET lock_timeout = {ms}"))
            .await
            .map_err(pg_error(at.clone()))?;
        match self
            .pg
            .execute(&format!("SELECT pg_advisory_lock({})", self.key.sql), &[])
            .await
        {
            Ok(_) => {}
            Err(e) if e.code() == Some(&tokio_postgres::error::SqlState::LOCK_NOT_AVAILABLE) => {
                return Ok(false);
            }
            Err(e) => return Err(pg_error(at)(e)),
        }
        self.pg
            .batch_execute("RESET lock_timeout")
            .await
            .map_err(pg_error("reset the lock wait"))?;
        Ok(true)
    }

    /// Proves that the session still holds the lock. With no answer (a PostgreSQL restart, a terminated backend)
    /// another run can hold it now: `at` says what stopped.
    pub(crate) async fn prove(&self, at: &str) -> Result<(), Error> {
        self.pg
            .query_one("SELECT 1", &[])
            .await
            .map_err(pg_error(at))?;
        Ok(())
    }

    /// Frees the lock before the session ends, and proves that this session held it to here: PostgreSQL frees a
    /// session lock only at the unlock or at the end of the session. An unlock that finds no lock is an error of the
    /// statement, so it takes the path of a session that ended.
    pub(crate) async fn release(self, at: &str) -> Result<(), Error> {
        self.unlock(at).await
    }

    /// `release` that keeps the session, which takes the lock again with `lock_within`.
    pub(crate) async fn unlock(&self, at: &str) -> Result<(), Error> {
        let Key { sql: key, name } = &self.key;
        self.pg
            .batch_execute(&format!(
                "DO $$ BEGIN IF NOT pg_advisory_unlock({key}) THEN \
                 RAISE EXCEPTION 'this session did not hold {name}'; END IF; END $$"
            ))
            .await
            .map_err(pg_error(at))
    }
}

/// The application name of the session of a job lock on `key`, by which `role_status::sessions` knows its holder. It reads
/// as no command of the CLI.
pub(crate) fn holder(key: &Key) -> String {
    format!("bigbrotr:lock:{}", key.name)
}

/// A new PostgreSQL session for the job lock `key`.
async fn session(config: &tokio_postgres::Config, key: &Key) -> Result<Client, Error> {
    let mut config = config.clone();
    config.application_name(holder(key));
    let (client, connection) = config
        .connect(tokio_postgres::NoTls)
        .await
        .map_err(pg_error(format!("connect for the job lock {}", key.name)))?;
    let name = key.name.clone();
    tokio::spawn(async move {
        if let Err(e) = connection.await {
            tracing::warn!(error = %e, lock = &*name, "connection of a job lock ended");
        }
    });
    Ok(client)
}
