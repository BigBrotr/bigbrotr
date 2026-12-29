//! The doors of the census role, so `crates/census` builds on `store` alone (docs/spec/code.md#dependency-rules,
//! rule 7): its lock (docs/spec/data.md#postgresql), the registry writes of its judgement on the session of that lock
//! (docs/spec/census.md#registry-writes), the copies of `relay_state_log`, of the alias tests and of the relays it checks
//! (`copies`), the number of its last round (docs/spec/census.md#check-result), the rows of `status census`
//! (docs/spec/census.md#reading; `day`: its counts of 24 h) and what publication reads and writes (`publication`).

mod copies;
pub mod day;
pub mod publication;

use std::time::SystemTime;

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{Health, Network, RelayState};
use bigbrotr_core::relay_state::ChangeReason;
use bigbrotr_core::url::{self, RelayUrl};
use serde::Deserialize;
use serde::de::{DeserializeOwned, IntoDeserializer};
use tokio::sync::watch;
use tokio_postgres::types::{FromSql, Type};
use tokio_postgres::{Client, IsolationLevel, Row};

use crate::lookup::registry::{Relays, STATE_REASON};
use crate::pg::lock::{self, Key};
use crate::pg::rows::candidate::{self, Status as Candidate};
use crate::pg::rows::health::{self, Holds};
use crate::pg::rows::job;
use crate::pg::rows::registry as rows;
use crate::pg::rows::relay_state::{self, Judged, Judgement};
use crate::pg::rows::relay_status;
use crate::pg::{Again, Ended, relay_key};
use crate::reading::Reading;
use crate::registry::{self, Validation};
use crate::writer::{COLLECT_METHOD, ChainIds, Families, Form, RoundRow, doubt};
use crate::{Error, Store, ch_error, pg_error, postgres_client};

/// The URLs of one seed transaction: each holds its URL lock until the commit, and PostgreSQL holds 3,200 locks of all
/// sessions together (`max_locks_per_transaction` 64 times the `max_connections` of `server_settings`).
const SEED_PART: usize = 1_000;

/// The census lock of a database, held by a PostgreSQL session of its own that is never opened again: the lock ends
/// with that session, and the census with the lock. It is released when it drops. Every registry write of the census
/// runs on that session, one at a time, so a census that lost its lock commits none (docs/spec/census.md#registry-writes).
#[must_use = "the census lock is released when it drops"]
pub struct CensusLock {
    /// The session that holds the lock.
    pg: tokio::sync::Mutex<Client>,
    ended: Ended,
    /// The log rows of the copies in census epochs not yet acknowledged (`copy_missing`).
    flights: std::sync::Mutex<Vec<copies::Flight>>,
    /// Whether the epoch with the alias tests of the last `take_tests` deleted them (`copies::is_open`); `None` before
    /// the first.
    tests: std::sync::Mutex<Option<watch::Receiver<bool>>>,
}

impl CensusLock {
    /// The documents, certificates and addresses that an earlier census left in doubt, onto the disk with the call of
    /// `store` (docs/spec/flow.md#doubt): before the census reads which of them it has.
    pub async fn on_disk(&self, store: &Store) -> Result<(), Error> {
        doubt::whole(store.clickhouse(), store.disk(), &doubt::OF_CENSUS).await
    }

    /// The session of the lock, for a write of `alias`.
    pub(crate) async fn session(&self) -> tokio::sync::MutexGuard<'_, Client> {
        self.pg.lock().await
    }

    /// Settles when the session of the lock has ended (a terminated backend, a PostgreSQL restart): another census can
    /// hold the lock from then on, so the census exits 1.
    pub async fn lost(&self) {
        self.ended.wait().await;
    }

    /// Writes the judged changes, in relay order, in one transaction: each with one conditional update of its `relay`
    /// row, which holds only while the row has the state and health that the census judged from, and its log row
    /// (`relay_state::apply`). A change whose row changed meanwhile (a `relay block`, another writer) is `Stale` and
    /// writes nothing: the census reads the relay again. The judgements come in the order of `judged`.
    pub async fn judge(&self, judged: &[Judged]) -> Result<Vec<Judgement>, Error> {
        let at = "write the judgement of the census";
        let mut order: Vec<usize> = (0..judged.len()).collect();
        // Relay order: two writers that take the rows of several relays take them in one order and never deadlock.
        order.sort_by_key(|&i| (judged[i].change.relay, judged[i].change.at));
        let mut out = vec![Judgement::Stale; judged.len()];
        let mut pg = self.pg.lock().await;
        let tx = pg.transaction().await.map_err(pg_error(at))?;
        for i in order {
            out[i] = relay_state::apply(&tx, &judged[i]).await?;
        }
        tx.commit().await.map_err(pg_error(at))?;
        Ok(out)
    }

    /// Writes until when the words of the relays of a judged slice hold (`health::hold`), after its changes.
    pub async fn hold(&self, holds: &[Holds]) -> Result<(), Error> {
        health::hold(&*self.pg.lock().await, holds).await
    }

    /// Sets the next dormant check of `relay` to `at` while the row is `dormant` (`relay_state::recheck`). Returns
    /// whether it was `dormant`.
    pub async fn recheck(&self, relay: RelayId, at: SystemTime) -> Result<bool, Error> {
        let relay = relay_key(relay)?;
        relay_state::recheck(&*self.pg.lock().await, relay, at).await
    }

    /// Writes `refused_since` of `relay`, `None` to clear it, in a statement of its own (`relay_status::refused_since`):
    /// the tick of collect never writes the column.
    pub async fn refused_since(
        &self,
        relay: RelayId,
        since: Option<SystemTime>,
    ) -> Result<(), Error> {
        let relay = relay_key(relay)?;
        relay_status::refused_since(&*self.pg.lock().await, relay, since).await
    }

    /// Writes the pause of the 403 rule of `host` at `at` into every row of the host (`relay_status::pause_403`).
    /// Returns the rows written.
    pub async fn pause_403(&self, host: u32, at: SystemTime) -> Result<u64, Error> {
        // An id above the key range names no host, so no row of it.
        let Ok(host) = i32::try_from(host) else {
            return Ok(0);
        };
        relay_status::pause_403(&*self.pg.lock().await, host, at).await
    }

    /// Ends the pause of the 403 rule of `host` that a `pause_403` at or before `at` wrote (`relay_status::end_403`):
    /// the first round that is not refused ends the run of refusals. Returns the rows written.
    pub async fn end_403(&self, host: u32, at: SystemTime) -> Result<u64, Error> {
        // An id above the key range names no host, so no row of it.
        let Ok(host) = i32::try_from(host) else {
            return Ok(0);
        };
        relay_status::end_403(&*self.pg.lock().await, host, at).await
    }

    /// Writes the result `v` of a validation attempt of `url` at `at`, in one transaction under the URL lock
    /// (`registry::validated`): only a `waiting` candidate is written, so a URL that another writer took meanwhile
    /// (a listed URL, `relay block`) gets nothing, and a failure only on the count it was made from, so one that
    /// overlapped an attempt of `relay add` gets nothing. Returns whether it wrote.
    pub async fn validated(
        &self,
        url: &RelayUrl,
        at: SystemTime,
        v: &Validation,
    ) -> Result<bool, Error> {
        let step = "write a validation attempt";
        let mut pg = self.pg.lock().await;
        let tx = pg.transaction().await.map_err(pg_error(step))?;
        let written = registry::validated(&tx, url, v, || at).await?;
        tx.commit().await.map_err(pg_error(step))?;
        Ok(written)
    }

    /// Enters the shipped list of `release` once (docs/spec/census.md#sources): the URLs of `candidates` that have no
    /// row in `relay` or `candidate`, `SEED_PART` a transaction, each under the URL locks of its URLs; the `job` row
    /// `discover:seed` of the release comes in the last one. A release with that row inserts nothing. A seed that
    /// stopped after some transactions inserts the rest when it runs again. Returns the candidates inserted.
    pub async fn seed(
        &self,
        candidates: &[candidate::Candidate],
        release: &str,
        at: SystemTime,
    ) -> Result<u64, Error> {
        let step = "seed the candidates of a release";
        let mut pg = self.pg.lock().await;
        if job::seeded(&*pg, release).await? {
            return Ok(0);
        }
        let parts: Vec<&[candidate::Candidate]> = match candidates.len() {
            0 => vec![&[]],
            _ => candidates.chunks(SEED_PART).collect(),
        };
        let last = parts.len() - 1;
        let mut inserted = 0;
        for (i, part) in parts.into_iter().enumerate() {
            let tx = pg.transaction().await.map_err(pg_error(step))?;
            let urls: Vec<&str> = part.iter().map(|c| c.url.as_str()).collect();
            rows::lock_all(&tx, &urls).await?;
            inserted += rows::insert_new(&tx, part).await?;
            if i == last {
                job::seed_done(&tx, release, at).await?;
            }
            tx.commit().await.map_err(pg_error(step))?;
        }
        Ok(inserted)
    }
}

/// The relays of one state, health and network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelayCount {
    pub state: RelayState,
    /// The word that every surface shows (`rows::health`); `None`: no census measures them.
    pub health: Option<Health>,
    pub network: Network,
    pub relays: u64,
    /// Of `relays`, the `active` ones that have refused this installation for 7 days, and those that refuse it since a
    /// shorter time; none outside the list that the census measures.
    pub refusing: u64,
    pub paused: u64,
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

// docs/spec/census.md#reading.
/// The rows of `status census`. The PostgreSQL fields come from one committed state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CensusStatus {
    /// One item per state, health and network that has relays, in the order of the stored words.
    pub relays: Vec<RelayCount>,
    /// The `dormant` relays whose state has the reason `refused-30d`.
    pub dormant_refused: u64,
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
    /// (docs/spec/data.md#postgresql), then stops each insert with a census id that an earlier census left running on
    /// the server, and returns only after each has ended (docs/spec/data.md#writer-stopped, "The census ids"): the
    /// server goes on with an insert after its client died or lost the lock, so `last_round` and `copy_missing` read
    /// a record in which nothing of an earlier census lands any more. `Err(CensusLocked)` when another session of this
    /// database holds the key, exclusive or shared; `Err(ChainHeld)` when an insert did not end in 60 s or a query of
    /// another user holds a census id: the session ends with the error, so the lock goes with it. Either way the census
    /// exits 1.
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
        if !got {
            return Err(Error::CensusLocked);
        }
        // After the take, so no other census of this database sends an insert meanwhile.
        ChainIds::read(&self.ch, &pg, Form::Census)
            .await?
            .stop(&self.ch)
            .await?;
        Ok(CensusLock {
            pg: tokio::sync::Mutex::new(pg),
            ended,
            flights: std::sync::Mutex::default(),
            tests: std::sync::Mutex::default(),
        })
    }

    /// The value of the installation (docs/spec/census.md#pace, rule 1): the `system_identifier` of its PostgreSQL
    /// cluster, which no other installation has and which a restart of the cluster keeps.
    pub async fn installation_value(&self) -> Result<i64, Error> {
        let at = "read the installation value";
        self.postgres_run(Again::Always, |pg| async move {
            pg.query_one("SELECT system_identifier FROM pg_control_system()", &[])
                .await
                .and_then(|r| r.try_get(0))
                .map_err(pg_error(at))
        })
        .await
    }

    /// The highest round number of this installation, 0 with none; the next round is one above it, so no number is
    /// used twice (docs/spec/census.md#check-result). A round writes its `checks` rows and its PostgreSQL
    /// `relay_state_log` rows before its `rounds` row, and the PostgreSQL row of a change before its ClickHouse copy,
    /// so a census that stopped in a round leaves its number in one of them. Read: `rounds`; the census rows of
    /// `checks` (`method` below 128) from the `started` of the newest `rounds` row on, or all of them with no `rounds`
    /// row; the `relay_state_log` of PostgreSQL; and its ClickHouse copy, for a PostgreSQL that `reconcile` rebuilt.
    /// The census reads it after `census_lock`, which stopped every insert of an earlier census, so no row of an
    /// earlier round lands after this read.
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

    /// The rows of `status census` at `at` of a census that measures `relays` on `networks`, which is the caller with
    /// `itself`: in one REPEATABLE READ READ ONLY transaction of PostgreSQL the relays by state, health and network, the candidates
    /// by status and the session that holds the census lock; from ClickHouse the newest `rounds` row, the `unknown`
    /// rounds, the `checks` rows and the newest census `open` or `read` of `relay_latest`.
    pub async fn census_status(
        &self,
        relays: &Relays,
        networks: &[url::Network],
        at: SystemTime,
        itself: bool,
    ) -> Result<CensusStatus, Error> {
        let registry = async {
            let (mut slot, seen) = self.pg_tx.lock().await;
            slot.run(Again::Always, seen, |mut c| async move {
                let read = registry(&mut c, (relays, networks), at, itself).await;
                (c, read)
            })
            .await
        };
        let (registry, (newest_round, record)) = tokio::try_join!(registry, self.census_record())?;
        Ok(CensusStatus {
            relays: registry.relays,
            dormant_refused: registry.dormant_refused,
            candidates_waiting: registry.waiting,
            candidates_expired: registry.expired,
            holder: registry.holder,
            newest_round,
            rounds_unknown: record.rounds_unknown,
            checks_rows: record.checks_rows,
            last_check_ms: record.last_check,
        })
    }

    /// The place that the newest round was measured from (`rounds.vantage`), empty when it was not known; `None` before
    /// the first round.
    pub async fn newest_vantage(&self) -> Result<Option<String>, Error> {
        let newest = Store::newest_round(&self.reading()).await?;
        Ok(newest.map(|round| round.row.vantage))
    }

    /// The `rounds` row with the highest number; `None` before the first.
    pub(crate) async fn newest_round(ch: &Reading) -> Result<Option<StoredRound>, Error> {
        let newest: Option<RoundRecord> = ch
            .query(
                "SELECT round AS number, monitor, toUnixTimestamp64Milli(started) AS started_ms, \
                   toUnixTimestamp64Milli(finished) AS finished_ms, canary = 'ok' AS canary_ok, \
                   status = 'unknown' AS unknown, subjects, toInt8(families) AS families_value, vantage, vantage_asn, \
                   clock_offset_s \
                 FROM rounds ORDER BY round DESC LIMIT 1",
            )
            .fetch_optional()
            .await
            .map_err(ch_error("read the newest round"))?;
        Ok(newest.map(StoredRound::from))
    }

    /// The ClickHouse part of `census_status`.
    async fn census_record(&self) -> Result<(Option<StoredRound>, Record), Error> {
        let at = "read the census record";
        let newest = Store::newest_round(&self.reading()).await?;
        let record: Record = self
            .ch
            .query(
                "SELECT r.unknown AS rounds_unknown, c.rows AS checks_rows, \
                   toUnixTimestamp64Milli(l.newest) AS last_check FROM \
                   (SELECT uniqExactIf(round, status = 'unknown') AS unknown FROM rounds) AS r, \
                   (SELECT count() AS rows FROM checks) AS c, \
                   (SELECT maxOrNull(at) AS newest FROM relay_latest WHERE type IN ('open', 'read')) AS l",
            )
            .fetch_one()
            .await
            .map_err(ch_error(at))?;
        Ok((newest, record))
    }
}

/// The PostgreSQL part of `CensusStatus`.
struct Registry {
    relays: Vec<RelayCount>,
    dormant_refused: u64,
    waiting: u64,
    expired: u64,
    holder: Option<Holder>,
}

async fn registry(
    c: &mut Client,
    (relays, networks): (&Relays, &[url::Network]),
    now: SystemTime,
    itself: bool,
) -> Result<Registry, Error> {
    let at = "read the census registry";
    let tx = c
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await
        .map_err(pg_error(at))?;
    let networks: Vec<&str> = networks.iter().map(|n| n.as_str()).collect();
    let relays = tx
        .query(
            &format!(
                "SELECT r.state, {word} AS word, r.network, count(*), \
                   count(*) FILTER (WHERE {measured} AND {refuses}), \
                   count(*) FILTER (WHERE {measured} AND s.refused_since IS NOT NULL AND NOT {refuses}) \
                 FROM relay r {} WHERE r.network <> 'import' \
                 GROUP BY r.state, word, r.network ORDER BY r.state, word, r.network",
                if itself { health::BESIDE_ITSELF } else { health::BESIDE },
                word = health::word(),
                measured = "r.state = 'active' AND (r.url <> ALL($2::text[])) IS NOT TRUE \
                            AND r.network = ANY($3::text[])",
                refuses = health::refuses(),
            ),
            &[&now, &relays.urls(), &networks],
        )
        .await
        .map_err(pg_error(at))?
        .iter()
        .map(|r| {
            Ok(RelayCount {
                state: get::<Word<RelayState>>(r, 0, at)?.0,
                health: get::<Option<Word<Health>>>(r, 1, at)?.map(|w| w.0),
                network: get::<Word<Network>>(r, 2, at)?.0,
                relays: count(r, 3, at)?,
                refusing: count(r, 4, at)?,
                paused: count(r, 5, at)?,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let dormant_refused = tx
        .query_one(
            &format!(
                "SELECT count(*) FROM relay r WHERE r.state = 'dormant' AND ({STATE_REASON}) = $1"
            ),
            &[&ChangeReason::Refused30d.as_str()],
        )
        .await
        .map_err(pg_error(at))
        .and_then(|r| count(&r, 0, at))?;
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
    Ok(Registry {
        relays,
        dormant_refused,
        waiting,
        expired,
        holder,
    })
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
    clock_offset_s: Option<i64>,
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
                clock_offset_s: r.clock_offset_s,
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
