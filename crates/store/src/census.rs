//! The doors of the census role, so `crates/census` builds on `store` alone (docs/spec/code.md#dependency-rules,
//! rule 7): its lock (docs/spec/data.md#postgresql), the number of its last round (docs/spec/census.md#check-result)
//! and the rows of `census status` (docs/spec/census.md#reading).

use std::time::SystemTime;

use bigbrotr_core::doc::{Health, RelayState};
use serde::Deserialize;
use serde::de::{DeserializeOwned, IntoDeserializer};
use tokio_postgres::types::{FromSql, Type};
use tokio_postgres::{Client, IsolationLevel, Row};

use crate::pg::lock::{self, Key};
use crate::pg::rows::candidate::Status as Candidate;
use crate::pg::{Again, Ended};
use crate::writer::{COLLECT_METHOD, Families, RoundRow};
use crate::{Error, Store, ch_error, pg_error, postgres_client};

/// The census lock of a database, held by a PostgreSQL session of its own that is never opened again: the lock ends
/// with that session, and the census with the lock. It is released when it drops.
#[must_use = "the census lock is released when it drops"]
pub struct CensusLock {
    /// The session that holds the lock: kept only so that it lives.
    _pg: Client,
    ended: Ended,
}

impl CensusLock {
    /// Settles when the session of the lock has ended (a terminated backend, a PostgreSQL restart): another census can
    /// hold the lock from then on, so the census exits 1.
    pub async fn lost(&self) {
        self.ended.wait().await;
    }
}

/// The relays of one pair of state and health.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelayCount {
    pub state: RelayState,
    pub health: Health,
    pub relays: u64,
}

/// The session that holds the census lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Holder {
    /// The `backend_start` of the session; `None` when `pg_stat_activity` hides it from this user.
    pub started: Option<SystemTime>,
}

/// A stored `rounds` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredRound {
    pub number: u32,
    pub monitor: u16,
    pub row: RoundRow,
}

/// The rows of `census status` (docs/spec/census.md#reading). The PostgreSQL fields come from one committed state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CensusStatus {
    /// One item per pair of state and health that has relays, in the order of the stored words.
    pub relays: Vec<RelayCount>,
    pub candidates_waiting: u64,
    pub candidates_expired: u64,
    /// `None` when no session holds the census lock exclusively: no census runs.
    pub holder: Option<Holder>,
    /// The `rounds` row with the highest number; `None` before the first.
    pub newest_round: Option<StoredRound>,
    /// The stored rounds with status `unknown`.
    pub rounds_unknown: u64,
    /// The rows of `checks`, of the census and of collect.
    pub checks_rows: u64,
    /// The newest `at` of an `open` or `read` of `relay_latest`, which holds census rows only; `None` before the first.
    pub last_check_ms: Option<i64>,
}

impl Store {
    /// Takes the census lock, `pg_try_advisory_lock(0x626263656e737573)`, on a new PostgreSQL session that it keeps
    /// (docs/spec/data.md#postgresql). `Err(CensusLocked)` when another session of this database holds the key,
    /// exclusive or shared: the census exits 1.
    pub async fn census_lock(&self) -> Result<CensusLock, Error> {
        let (pg, ended) = postgres_client(&self.pg_config).await?;
        let got: bool = pg
            .query_one(
                &format!("SELECT pg_try_advisory_lock({})", Key::CENSUS.sql()),
                &[],
            )
            .await
            .and_then(|r| r.try_get(0))
            .map_err(pg_error("take the census lock"))?;
        match got {
            true => Ok(CensusLock { _pg: pg, ended }),
            false => Err(Error::CensusLocked),
        }
    }

    /// The highest round number of this installation, 0 with none; the next round is one above it, so no number is
    /// used twice (docs/spec/census.md#check-result). A round writes its `checks` rows and its PostgreSQL
    /// `relay_state_log` rows before its `rounds` row, and the PostgreSQL row of a change before its ClickHouse copy,
    /// so a census that stopped in a round leaves its number in one of them. Read: `rounds`; the census rows of
    /// `checks` (`method` below 128) from the `started` of the newest `rounds` row on, or all of them with no `rounds`
    /// row; the `relay_state_log` of PostgreSQL; and its ClickHouse copy, for a PostgreSQL that `reconcile` rebuilt.
    pub async fn last_round(&self) -> Result<u32, Error> {
        let at = "read the last round";
        let registry: Option<i32> = self
            .postgres_run(Again::Always, |pg| async move {
                pg.query_one("SELECT max(round) FROM relay_state_log", &[])
                    .await
                    .and_then(|r| r.try_get(0))
                    .map_err(pg_error(at))
            })
            .await?;
        let (rounds, newest, stored): (u32, i64, u64) = self
            .ch
            .query(
                "SELECT max(round), toUnixTimestamp64Milli(argMax(started, round)), count() FROM rounds",
            )
            .fetch_one()
            .await
            .map_err(ch_error(at))?;
        let checks = match stored {
            0 => self
                .ch
                .query("SELECT max(round) FROM checks WHERE method < ?")
                .bind(COLLECT_METHOD),
            _ => self
                .ch
                .query(
                    "SELECT max(round) FROM checks WHERE method < ? AND at >= fromUnixTimestamp64Milli(?)",
                )
                .bind(COLLECT_METHOD)
                .bind(newest),
        };
        let checks: u32 = checks.fetch_one().await.map_err(ch_error(at))?;
        let copy: u32 = self
            .ch
            .query("SELECT max(round) FROM relay_state_log")
            .fetch_one()
            .await
            .map_err(ch_error(at))?;
        // A negative round is none: the census numbers from 1.
        let registry = registry.and_then(|r| u32::try_from(r).ok()).unwrap_or(0);
        Ok(registry.max(rounds).max(checks).max(copy))
    }

    /// The rows of `census status`: in one REPEATABLE READ READ ONLY transaction of PostgreSQL the relays by state
    /// and health, the candidates by status and the session that holds the census lock; from ClickHouse the newest
    /// `rounds` row, the `unknown` rounds, the `checks` rows and the newest census `open` or `read` of
    /// `relay_latest`.
    pub async fn census_status(&self) -> Result<CensusStatus, Error> {
        let registry = async {
            let (mut slot, seen) = self.pg_tx.lock().await;
            slot.run(Again::Always, seen, |mut c| async move {
                let read = registry(&mut c).await;
                (c, read)
            })
            .await
        };
        let ((relays, waiting, expired, holder), (newest_round, record)) =
            tokio::try_join!(registry, self.census_record())?;
        Ok(CensusStatus {
            relays,
            candidates_waiting: waiting,
            candidates_expired: expired,
            holder,
            newest_round,
            rounds_unknown: record.rounds_unknown,
            checks_rows: record.checks_rows,
            last_check_ms: record.last_check,
        })
    }

    /// The ClickHouse part of `census_status`.
    async fn census_record(&self) -> Result<(Option<StoredRound>, Record), Error> {
        let at = "read the census record";
        let newest: Option<RoundRecord> = self
            .ch
            .query(
                "SELECT round AS number, monitor, toUnixTimestamp64Milli(started) AS started_ms, \
                   toUnixTimestamp64Milli(finished) AS finished_ms, canary = 'ok' AS canary_ok, \
                   status = 'unknown' AS unknown, subjects, toInt8(families) AS families_value, vantage, vantage_asn \
                 FROM rounds ORDER BY round DESC LIMIT 1",
            )
            .fetch_optional()
            .await
            .map_err(ch_error(at))?;
        let record: Record = self
            .ch
            .query(
                "SELECT r.unknown AS rounds_unknown, c.rows AS checks_rows, \
                   toUnixTimestamp64Milli(l.newest) AS last_check FROM \
                   (SELECT countIf(status = 'unknown') AS unknown FROM rounds) AS r, \
                   (SELECT count() AS rows FROM checks) AS c, \
                   (SELECT maxOrNull(at) AS newest FROM relay_latest WHERE type IN ('open', 'read')) AS l",
            )
            .fetch_one()
            .await
            .map_err(ch_error(at))?;
        Ok((newest.map(StoredRound::from), record))
    }
}

/// The PostgreSQL part of `census_status`: relays by state and health, candidates waiting and expired, the holder.
async fn registry(c: &mut Client) -> Result<(Vec<RelayCount>, u64, u64, Option<Holder>), Error> {
    let at = "read the census registry";
    let tx = c
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await
        .map_err(pg_error(at))?;
    let relays = tx
        .query(
            "SELECT state, health, count(*) FROM relay GROUP BY state, health ORDER BY state, health",
            &[],
        )
        .await
        .map_err(pg_error(at))?
        .iter()
        .map(|r| {
            Ok(RelayCount {
                state: get::<Word<RelayState>>(r, 0, at)?.0,
                health: get::<Word<Health>>(r, 1, at)?.0,
                relays: count(r, 2, at)?,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let (mut waiting, mut expired) = (0, 0);
    for r in tx
        .query(
            "SELECT status, count(*) FROM candidate GROUP BY status",
            &[],
        )
        .await
        .map_err(pg_error(at))?
    {
        match get::<Candidate>(&r, 0, at)? {
            Candidate::Waiting => waiting = count(&r, 1, at)?,
            Candidate::Expired => expired = count(&r, 1, at)?,
        }
    }
    // The census holds its key exclusively; a shared holder of the key keeps a census out, but is none.
    let holder = tx
        .query_opt(
            &format!(
                "SELECT (SELECT a.backend_start FROM pg_stat_activity a WHERE a.pid = l.pid) FROM {} \
                 AND l.mode = 'ExclusiveLock'",
                lock::holders_sql(Key::CENSUS.sql())
            ),
            &[],
        )
        .await
        .map_err(pg_error(at))?
        .map(|r| get(&r, 0, at).map(|started| Holder { started }))
        .transpose()?;
    // It wrote nothing: the commit only frees the snapshot.
    tx.commit().await.map_err(pg_error(at))?;
    Ok((relays, waiting, expired, holder))
}

fn get<'a, T: FromSql<'a>>(row: &'a Row, i: usize, at: &str) -> Result<T, Error> {
    row.try_get(i).map_err(pg_error(at))
}

/// A `count(*)`: never negative.
fn count(row: &Row, i: usize, at: &str) -> Result<u64, Error> {
    Ok(u64::try_from(get::<i64>(row, i, at)?).unwrap_or(0))
}

/// A word of a `text` column read as the enum of `core` whose serde name it is, so the words have one source: a word
/// outside the enum fails the read.
struct Word<T>(T);

impl<'a, T: DeserializeOwned> FromSql<'a> for Word<T> {
    fn from_sql(
        ty: &Type,
        raw: &'a [u8],
    ) -> Result<Word<T>, Box<dyn std::error::Error + Sync + Send>> {
        let word = <&str as FromSql>::from_sql(ty, raw)?;
        let value = T::deserialize(word.into_deserializer())
            .map_err(|e: serde::de::value::Error| e.to_string())?;
        Ok(Word(value))
    }

    fn accepts(ty: &Type) -> bool {
        <&str as FromSql>::accepts(ty)
    }
}

#[derive(clickhouse::Row, Deserialize)]
struct RoundRecord {
    number: u32,
    monitor: u16,
    started_ms: i64,
    finished_ms: i64,
    canary_ok: u8,
    unknown: u8,
    subjects: u32,
    families_value: i8,
    vantage: String,
    vantage_asn: Option<u32>,
}

impl From<RoundRecord> for StoredRound {
    fn from(r: RoundRecord) -> StoredRound {
        StoredRound {
            number: r.number,
            monitor: r.monitor,
            row: RoundRow {
                started_ms: r.started_ms,
                finished_ms: r.finished_ms,
                canary_ok: r.canary_ok != 0,
                unknown: r.unknown != 0,
                subjects: r.subjects,
                // The values of the enum `families` of docs/spec/data.md#census-tables.
                families: match r.families_value {
                    4 => Some(Families::V4),
                    6 => Some(Families::V6),
                    10 => Some(Families::V4V6),
                    _ => None,
                },
                vantage: r.vantage,
                vantage_asn: r.vantage_asn,
            },
        }
    }
}

#[derive(clickhouse::Row, Deserialize)]
struct Record {
    rounds_unknown: u64,
    checks_rows: u64,
    last_check: Option<i64>,
}
