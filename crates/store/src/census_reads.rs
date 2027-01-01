//! The reads of the census and of `relay add` (docs/spec/code.md#dependency-rules, rule 7): the registry, the head
//! of each relay's state log, the due candidates, the evidence rows of a time range (docs/spec/census.md#health-evidence),
//! the rounds and the canary counts (docs/spec/census.md#canary), the stored versions of the NIP-11 documents
//! (docs/spec/census.md#check-result), the last checks of a 6 h cadence and the stored certificates and address data
//! (docs/spec/census.md#checks), the rows of the write probe (docs/spec/census.md#write-probe), and the connection
//! budget of a URL that has no relay row yet (docs/spec/collect.md#limits, on `Coordination`). Typed rows with the
//! enums of `core`: a word that no enum holds fails the read, except a stored URL that the URL rules refuse, which fails
//! only its relay.

use std::collections::HashMap;
use std::net::Ipv6Addr;
use std::time::SystemTime;

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{CheckStatus, Health, RelayState};
use bigbrotr_core::relay_state::{CheckReason, Open, Outcome, Read, UNBLOCKED, Writer};
use bigbrotr_core::url::{Network, RelayUrl, canonical};
use serde::Deserialize;
use serde::de::{DeserializeOwned, IntoDeserializer};
use tokio_postgres::Row;
use tokio_postgres::types::{FromSql, Type};

use crate::coverage::unix_ms;
use crate::lookup::registry::STATE_REASON;
use crate::pg::Again;
use crate::pg::rows::candidate::{self, Candidate};
use crate::pg::rows::relay_state::Change;
use crate::reading::Reading;
use crate::writer::{CheckKind, CheckRow};
use crate::{Error, Store, ch_error, pg_error};

type BoxError = Box<dyn std::error::Error + Sync + Send>;

/// The `written_by` of a `checks` row from which collect wrote it (census from 1, collect from 128).
const COLLECT_METHOD: u8 = 128;

/// The UTC bucket of a `live` row of `checks`: its `at` and `last_at` lie in one (docs/spec/census.md#health-evidence).
/// So a `live` row that overlaps a range starts less than one bucket before it: the bound that keeps the read of a
/// range to the months near it.
pub(crate) const LIVE_BUCKET_MS: i64 = 300_000;

/// One `active` or `dormant` relay with a host, as the census schedules it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CensusRelay {
    pub id: RelayId,
    pub url: RelayUrl,
    pub host: u32,
    pub network: Network,
    pub state: RelayState,
    pub health: Health,
    pub state_at: SystemTime,
    /// The next alias test or dormant check.
    pub recheck_at: Option<SystemTime>,
    /// The first refused round of the current run of refusals (`relay_status`); `None` with no status row.
    pub refused_since: Option<SystemTime>,
}

/// The registry of `Store::census_relays`: the relays that the census reads, and those whose stored URL the URL
/// rules refuse, by id: one such row never hides the others.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CensusRegistry {
    pub relays: Vec<CensusRelay>,
    pub refused: Vec<RelayId>,
}

/// The head of the state log of one relay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogHead {
    pub relay: RelayId,
    /// The newest row; `None` for a relay with no log row.
    pub newest: Option<Change>,
    /// `at` of the newest row whose round was answered.
    pub answered_at: Option<SystemTime>,
    /// The newest row whose `to_state` differs from its `from_state` (a validation has no `from_state`).
    pub state_change: Option<Change>,
    /// A row of the log has the relay `active` or `alias`, before or after its change.
    pub ever_active_or_alias: bool,
}

/// One row of the evidence of a time range, as `core::relay_state` reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CensusRow {
    pub relay: RelayId,
    pub host: u32,
    /// `at` of the row: the start of the check, or the first message of a `live` bucket.
    pub at_ms: i64,
    /// 0 for a row of collect.
    pub round: u32,
    pub writer: Writer,
    pub check: Check,
}

/// What a `checks` row of the evidence says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    Open(Open),
    Read(Read),
    /// A `live` bucket of collect: its last message or pong (`at` when the row has none).
    Live {
        last_at_ms: i64,
    },
}

/// One `rounds` row (docs/spec/census.md#canary).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Round {
    pub round: u32,
    pub monitor: u16,
    pub started_ms: i64,
    pub finished_ms: i64,
    pub canary_ok: bool,
    /// Stored `unknown`: the canary or the mass-failure guard failed, and nothing in the slice is relay evidence.
    pub unknown: bool,
    pub subjects: u32,
    /// The address families whose canary passed.
    pub v4: bool,
    pub v6: bool,
    pub vantage: String,
    pub vantage_asn: Option<u32>,
    pub clock_offset_s: Option<i64>,
}

/// The census `read` rows of one relay with one result, in a range: the counts that choose the canary pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CanaryCount {
    pub relay: RelayId,
    pub host: u32,
    pub status: CheckStatus,
    pub reason: Option<CheckReason>,
    pub auth_challenge: bool,
    pub rows: u64,
}

/// The most relays or documents in one statement of `doc_versions` and `stored_docs`, whose text the engine takes up to
/// 262,144 bytes (`max_query_size`); a sha256 takes at most 75 bytes, so 2,048 take at most 153,600.
const KEYS: usize = 2_048;

/// The document that the newest `nip11` row with one names: the version that the next document of the relay is compared
/// with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DocVersion {
    /// The sha256 of its body: its `docs` row.
    pub doc: [u8; 32],
    pub doc_norm: [u8; 32],
    /// The version of the conformance rules of that row.
    pub rule_version: u8,
}

/// One stored document (`docs`).
#[derive(Clone, Debug, PartialEq, Eq, clickhouse::Row, Deserialize)]
pub struct StoredDoc {
    pub sha256: [u8; 32],
    pub first_at_ms: i64,
    pub rule_version: u8,
    /// The size of its body, only of a row whose facts older rules made (`Store::stored_docs`).
    pub old_bytes: Option<u64>,
}

/// One `write` or `retained` row of the write probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbeRow {
    pub relay: RelayId,
    /// `Write` or `Retained`.
    pub kind: CheckKind,
    pub at_ms: i64,
    pub status: CheckStatus,
    pub reason: Option<CheckReason>,
    /// `write`: the answer came after the `AUTH` of the probe.
    pub authed: bool,
    pub event: Option<[u8; 32]>,
}

/// The newest rows of each check type that `Store::probe_rows` reads of a relay: the writes of two days.
const PROBE_ROWS: u8 = 8;

/// The relays that the census can check, with the columns of `census_registry`.
const CENSUS_RELAYS: &str = "SELECT r.id, r.url, r.host, r.network, r.state, r.health, r.state_at, r.recheck_at, \
       s.refused_since \
     FROM relay_url r JOIN host h ON h.id = r.host LEFT JOIN relay_status s ON s.relay_url_id = r.id \
     WHERE r.state IN ('active', 'dormant')";

/// The relays of the rows of `CENSUS_RELAYS`.
fn census_registry(rows: &[Row], at: &'static str) -> Result<CensusRegistry, Error> {
    let mut out = CensusRegistry::default();
    for r in rows {
        // An id below 0 (a hand wrote it) names no `RelayId`: the relay is not read.
        let Ok(id) = u32::try_from(get::<i32>(r, 0, at)?).map(RelayId) else {
            tracing::warn!("a relay id below 0 in the registry: not read");
            continue;
        };
        let text: String = get(r, 1, at)?;
        let url = match canonical(&text) {
            Ok(url) if url.as_str() == text => url,
            // The URL rules changed after the row was written, or a hand wrote it: this relay is not read, and
            // the URL text is data, so only the id is logged.
            _ => {
                tracing::warn!(
                    relay_id = id.0,
                    "a stored relay URL that the URL rules refuse: not read"
                );
                out.refused.push(id);
                continue;
            }
        };
        out.relays.push(CensusRelay {
            id,
            url,
            host: u32::try_from(get::<i32>(r, 2, at)?).unwrap_or(0),
            network: get::<Word<NetworkWord>>(r, 3, at)?.0.0,
            state: get::<Word<RelayState>>(r, 4, at)?.0,
            health: get::<Word<Health>>(r, 5, at)?.0,
            state_at: get(r, 6, at)?,
            recheck_at: get(r, 7, at)?,
            refused_since: get(r, 8, at)?,
        });
    }
    Ok(out)
}

impl Store {
    /// Each `active` or `dormant` relay with a host, from one statement (one snapshot), in id order. The import
    /// pseudo relays have no host and are not here.
    pub async fn census_relays(&self) -> Result<CensusRegistry, Error> {
        let at = "read the registry of the census";
        let rows = self
            .postgres_run(Again::Always, |pg| async move {
                pg.query(&format!("{CENSUS_RELAYS} ORDER BY r.id"), &[])
                    .await
                    .map_err(pg_error(at))
            })
            .await?;
        census_registry(&rows, at)
    }

    /// Those of `census_relays` that a user unblocked at `from` or later and that are in the state that this gave them.
    pub async fn unblocked_relays(&self, from: SystemTime) -> Result<Vec<CensusRelay>, Error> {
        let at = "read the relays that a user unblocked";
        let sql = format!(
            "{CENSUS_RELAYS} AND r.state_at >= $1 AND ({STATE_REASON}) = '{UNBLOCKED}' ORDER BY r.id"
        );
        let sql = &sql;
        let rows = self
            .postgres_run(Again::Always, |pg| async move {
                pg.query(sql, &[&from]).await.map_err(pg_error(at))
            })
            .await?;
        Ok(census_registry(&rows, at)?.relays)
    }

    /// The head of the state log of each relay of `relays`, from one statement, in relay order, one per relay; a
    /// relay with no log row has no row and no time.
    pub async fn state_log_heads(&self, relays: &[RelayId]) -> Result<Vec<LogHead>, Error> {
        let at = "read the heads of the state log";
        let mut keys: Vec<i32> = relays
            .iter()
            .map(|r| crate::pg::relay_key(*r))
            .collect::<Result<_, _>>()?;
        keys.sort_unstable();
        keys.dedup();
        let keys = &keys;
        let rows = self
            .postgres_run(Again::Always, |pg| async move {
                pg.query(
                    &format!(
                        "SELECT k.relay_url_id, {n}, a.at, {c}, coalesce(e.ever, false) \
                         FROM unnest($1::integer[]) AS k(relay_url_id) \
                         LEFT JOIN LATERAL (SELECT * FROM relay_state_log l WHERE l.relay_url_id = k.relay_url_id \
                           ORDER BY l.at DESC LIMIT 1) n ON true \
                         LEFT JOIN LATERAL (SELECT max(l.at) AS at FROM relay_state_log l WHERE l.relay_url_id = k.relay_url_id \
                           AND l.round_outcome = 'answered') a ON true \
                         LEFT JOIN LATERAL (SELECT * FROM relay_state_log l WHERE l.relay_url_id = k.relay_url_id \
                           AND l.from_state IS DISTINCT FROM l.to_state ORDER BY l.at DESC LIMIT 1) c ON true \
                         LEFT JOIN LATERAL (SELECT bool_or(l.to_state IN ('active', 'alias') \
                           OR l.from_state IN ('active', 'alias')) AS ever FROM relay_state_log l \
                           WHERE l.relay_url_id = k.relay_url_id) e ON true \
                         ORDER BY k.relay_url_id",
                        n = LOG_COLUMNS.replace("{t}", "n"),
                        c = LOG_COLUMNS.replace("{t}", "c"),
                    ),
                    &[keys],
                )
                .await
                .map_err(pg_error(at))
            })
            .await?;
        rows.iter()
            .map(|r| {
                Ok(LogHead {
                    relay: RelayId(u32::try_from(get::<i32>(r, 0, at)?).unwrap_or(0)),
                    newest: change(r, 1, at)?,
                    answered_at: get(r, 9, at)?,
                    state_change: change(r, 10, at)?,
                    ever_active_or_alias: get(r, 18, at)?,
                })
            })
            .collect()
    }

    /// The `waiting` candidates of `networks` and of no host of `without` whose next attempt is due at `now`, the oldest
    /// first, at most `limit`
    /// (`pg::rows::candidate::due`).
    pub async fn due_candidates(
        &self,
        now: SystemTime,
        networks: &[Network],
        without: &[String],
        limit: u32,
    ) -> Result<Vec<Candidate>, Error> {
        let limit = i64::from(limit);
        self.postgres_run(Again::Always, |pg| async move {
            candidate::due(pg, now, networks, without, limit).await
        })
        .await
    }

    /// The evidence of `[from, to)` (docs/spec/census.md#health-evidence): the `open` and `read` rows of both writers
    /// whose `at` is in it, and the `live` rows of collect whose `[at, last_at]` overlaps it, in `at` order (then
    /// relay, then `open` before `read`). One statement.
    pub async fn census_rows(
        &self,
        from: SystemTime,
        to: SystemTime,
    ) -> Result<Vec<CensusRow>, Error> {
        self.evidence(from, to, "").await
    }

    /// `census_rows` of the relays `relays` alone, each with its host, without the checks that a pause skipped: they
    /// are no evidence, and a relay that refuses this installation has hardly another row.
    pub async fn census_rows_of(
        &self,
        relays: &[(RelayId, u32)],
        from: SystemTime,
        to: SystemTime,
    ) -> Result<Vec<CensusRow>, Error> {
        if relays.is_empty() {
            return Ok(Vec::new());
        }
        let only = format!(
            "(host, relay_url_id) IN ({}) AND status != 'skip' AND ",
            keys(relays)
        );
        self.evidence(from, to, &only).await
    }

    async fn evidence(
        &self,
        from: SystemTime,
        to: SystemTime,
        only: &str,
    ) -> Result<Vec<CensusRow>, Error> {
        #[derive(clickhouse::Row, Deserialize)]
        struct R {
            check_type: String,
            host: u32,
            relay_url_id: u32,
            at_ms: i64,
            round: u32,
            written_by: u8,
            status_word: String,
            reason_word: String,
            http_status: Option<u16>,
            has_retry_after: bool,
            has_cf_mitigated: bool,
            host_sockets: u16,
            auth_challenge: u8,
            last_at_ms: i64,
        }
        let at = "read the census rows of a range";
        let rows: Vec<R> = self
            .clickhouse()
            .query(&format!(
                "SELECT DISTINCT toString(type) AS check_type, host, relay_url_id, toUnixTimestamp64Milli(at) AS at_ms, round, written_by, \
                   toString(status) AS status_word, toString(reason) AS reason_word, http_status, \
                   retry_after IS NOT NULL AS has_retry_after, cf_mitigated IS NOT NULL AS has_cf_mitigated, \
                   host_sockets, auth_challenge, toUnixTimestamp64Milli(coalesce(last_at, at)) AS last_at_ms \
                 FROM checks \
                 WHERE {only}((type IN ('open', 'read') AND at >= fromUnixTimestamp64Milli(?) \
                        AND at < fromUnixTimestamp64Milli(?)) \
                    OR (type = 'live' AND at > fromUnixTimestamp64Milli(?) \
                        AND at < fromUnixTimestamp64Milli(?) \
                        AND coalesce(last_at, at) >= fromUnixTimestamp64Milli(?))) \
                 ORDER BY at, relay_url_id, type, written_by"
            ))
            .bind(unix_ms(from))
            .bind(unix_ms(to))
            .bind(unix_ms(from) - LIVE_BUCKET_MS)
            .bind(unix_ms(to))
            .bind(unix_ms(from))
            .fetch_all()
            .await
            .map_err(ch_error(at))?;
        rows.into_iter()
            .map(|r| {
                let status = || word::<CheckStatus>(&r.status_word, at);
                let reason = || reason(&r.reason_word, at);
                let check = match r.check_type.as_str() {
                    "open" => Check::Open(Open {
                        status: status()?,
                        reason: reason()?,
                        http_status: r.http_status,
                        retry_after: r.has_retry_after,
                        cf_mitigated: r.has_cf_mitigated,
                        host_sockets: r.host_sockets,
                    }),
                    "read" => Check::Read(Read {
                        status: status()?,
                        reason: reason()?,
                        auth_challenge: r.auth_challenge == 1,
                    }),
                    _ => Check::Live {
                        last_at_ms: r.last_at_ms,
                    },
                };
                Ok(CensusRow {
                    relay: RelayId(r.relay_url_id),
                    host: r.host,
                    at_ms: r.at_ms,
                    round: r.round,
                    writer: if r.written_by < COLLECT_METHOD {
                        Writer::Census
                    } else {
                        Writer::Collect
                    },
                    check,
                })
            })
            .collect()
    }

    /// The `rounds` rows whose slice `[started, finished)` overlaps `[from, to)`, in round order: the rule that every
    /// reader of the evidence of the range applies (docs/spec/census.md#canary). A row can be there twice
    /// (docs/spec/data.md#equal-rows).
    pub async fn rounds(&self, from: SystemTime, to: SystemTime) -> Result<Vec<Round>, Error> {
        Store::rounds_by(&self.reading(), from, to).await
    }

    /// `rounds` by the client of a lookup, which carries the limits of its request.
    pub(crate) async fn rounds_by(
        ch: &Reading,
        from: SystemTime,
        to: SystemTime,
    ) -> Result<Vec<Round>, Error> {
        #[derive(clickhouse::Row, Deserialize)]
        struct R {
            round: u32,
            monitor: u16,
            started_ms: i64,
            finished_ms: i64,
            canary_word: String,
            status_word: String,
            subjects: u32,
            families_word: String,
            vantage: String,
            vantage_asn: Option<u32>,
            clock_offset_s: Option<i64>,
        }
        let at = "read the rounds of a range";
        let rows: Vec<R> = ch
            .query(
                "SELECT DISTINCT round, monitor, toUnixTimestamp64Milli(started) AS started_ms, \
                   toUnixTimestamp64Milli(finished) AS finished_ms, toString(canary) AS canary_word, \
                   toString(status) AS status_word, subjects, toString(families) AS families_word, vantage, \
                   vantage_asn, clock_offset_s \
                 FROM rounds \
                 WHERE started < fromUnixTimestamp64Milli(?) AND finished > fromUnixTimestamp64Milli(?) \
                 ORDER BY round",
            )
            .bind(unix_ms(to))
            .bind(unix_ms(from))
            .fetch_all()
            .await
            .map_err(ch_error(at))?;
        Ok(rows
            .into_iter()
            .map(|r| Round {
                round: r.round,
                monitor: r.monitor,
                started_ms: r.started_ms,
                finished_ms: r.finished_ms,
                canary_ok: r.canary_word == "ok",
                unknown: r.status_word == "unknown",
                subjects: r.subjects,
                v4: r.families_word.contains("v4"),
                v6: r.families_word.contains("v6"),
                vantage: r.vantage,
                vantage_asn: r.vantage_asn,
                clock_offset_s: r.clock_offset_s,
            })
            .collect())
    }

    /// The census `read` rows of `[from, to)` per relay, host and result (status, reason, `auth_challenge`), in that
    /// order: the counts of the canary pool (docs/spec/census.md#canary). collect's rows never count.
    pub async fn canary_counts(
        &self,
        from: SystemTime,
        to: SystemTime,
    ) -> Result<Vec<CanaryCount>, Error> {
        #[derive(clickhouse::Row, Deserialize)]
        struct R {
            relay_url_id: u32,
            host: u32,
            status_word: String,
            reason_word: String,
            auth_challenge: u8,
            rows: u64,
        }
        let at = "read the canary counts";
        let rows: Vec<R> = self
            .clickhouse()
            .query(
                "SELECT relay_url_id, host, toString(status) AS status_word, toString(reason) AS reason_word, \
                   auth_challenge, uniqExact(at) AS rows \
                 FROM checks \
                 WHERE type = 'read' AND written_by < ? AND at >= fromUnixTimestamp64Milli(?) \
                   AND at < fromUnixTimestamp64Milli(?) \
                 GROUP BY relay_url_id, host, status, reason, auth_challenge \
                 ORDER BY relay_url_id, host, status, reason, auth_challenge",
            )
            .bind(COLLECT_METHOD)
            .bind(unix_ms(from))
            .bind(unix_ms(to))
            .fetch_all()
            .await
            .map_err(ch_error(at))?;
        rows.into_iter()
            .map(|r| {
                Ok(CanaryCount {
                    relay: RelayId(r.relay_url_id),
                    host: r.host,
                    status: word(&r.status_word, at)?,
                    reason: reason(&r.reason_word, at)?,
                    auth_challenge: r.auth_challenge == 1,
                    rows: r.rows,
                })
            })
            .collect()
    }

    /// The version of the NIP-11 document of each of `relays`, given with its host, that its newest `nip11` row with a
    /// document names; a relay with no such row is not here.
    pub async fn doc_versions(
        &self,
        relays: &[(RelayId, u32)],
    ) -> Result<Vec<(RelayId, DocVersion)>, Error> {
        #[derive(clickhouse::Row, Deserialize)]
        struct R {
            relay_url_id: u32,
            sha256: [u8; 32],
            norm: [u8; 32],
            rule_version: u8,
        }
        let mut out = Vec::new();
        for relays in relays.chunks(KEYS) {
            let rows: Vec<R> = self
                .clickhouse()
                .query(&format!(
                    "SELECT relay_url_id, assumeNotNull(doc) AS sha256, assumeNotNull(doc_norm) AS norm, rule_version \
                     FROM checks \
                     WHERE type = 'nip11' AND (host, relay_url_id) IN ({}) AND doc IS NOT NULL AND doc_norm IS NOT NULL \
                     ORDER BY relay_url_id, at DESC LIMIT 1 BY relay_url_id",
                    keys(relays)
                ))
                .fetch_all()
                .await
                .map_err(ch_error("read the document versions of the relays"))?;
            out.extend(rows.into_iter().map(|r| {
                let version = DocVersion {
                    doc: r.sha256,
                    doc_norm: r.norm,
                    rule_version: r.rule_version,
                };
                (RelayId(r.relay_url_id), version)
            }));
        }
        Ok(out)
    }

    /// The stored documents among `docs`, by sha256, each with the size of its body when rules older than `rules` made its
    /// facts.
    pub async fn stored_docs(&self, docs: &[[u8; 32]], rules: u8) -> Result<Vec<StoredDoc>, Error> {
        let columns = format!(
            "sha256, toUnixTimestamp64Milli(first_at) AS first_at_ms, rule_version, \
             if(rule_version < {rules}, length(body), NULL) AS old_bytes"
        );
        self.docs(docs, &columns, "read the stored documents").await
    }

    /// The bodies of the stored documents `docs`, by sha256: as many bytes as `stored_docs` said.
    pub async fn doc_bodies(&self, docs: &[[u8; 32]]) -> Result<Vec<([u8; 32], String)>, Error> {
        #[derive(clickhouse::Row, Deserialize)]
        struct Body {
            sha256: [u8; 32],
            body: String,
        }
        let at = "read the bodies of documents";
        let rows: Vec<Body> = self.docs(docs, "sha256, body", at).await?;
        Ok(rows.into_iter().map(|r| (r.sha256, r.body)).collect())
    }

    async fn docs<T>(
        &self,
        docs: &[[u8; 32]],
        columns: &str,
        at: &'static str,
    ) -> Result<Vec<T>, Error>
    where
        T: clickhouse::RowOwned + clickhouse::RowRead,
    {
        let mut out = Vec::new();
        for docs in docs.chunks(KEYS) {
            let keys: Vec<String> = docs
                .iter()
                .map(|d| format!("unhex('{}')", hex::encode(d)))
                .collect();
            let rows: Vec<T> = self
                .clickhouse()
                .query(&format!(
                    "SELECT {columns} FROM docs FINAL WHERE sha256 IN ({})",
                    keys.join(", ")
                ))
                .fetch_all()
                .await
                .map_err(ch_error(at))?;
            out.extend(rows);
        }
        Ok(out)
    }
}

/// A check that an interval asks for (docs/spec/census.md#cadence): of a relay, of a host, or of a port of a host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Periodic {
    /// `open` + `read` of the relay.
    Open(u32),
    /// `nip11` of the relay.
    Nip11(u32),
    /// `http` of the relay.
    Http(u32),
    /// `dns` of the host.
    Dns(u32),
    /// `ssl` of the host and port.
    Ssl(u32, u16),
}

impl Periodic {
    /// The check whose turn `row` took: none for a row of another type, nor for an `unknown` one, which says nothing. An
    /// `open`, a `nip11` or an `ssl` that this installation held back was not made.
    pub fn of(row: &CheckRow) -> Option<Periodic> {
        let held = row.status == CheckStatus::Skip && row.reason == Some(CheckReason::Monitor);
        match row.kind {
            _ if row.status == CheckStatus::Unknown => None,
            CheckKind::Open | CheckKind::Nip11 | CheckKind::Ssl if held => None,
            CheckKind::Open => Some(Periodic::Open(row.relay)),
            CheckKind::Nip11 => Some(Periodic::Nip11(row.relay)),
            CheckKind::Http => Some(Periodic::Http(row.relay)),
            CheckKind::Dns => Some(Periodic::Dns(row.host)),
            CheckKind::Ssl => Some(Periodic::Ssl(row.host, row.port)),
            _ => None,
        }
    }
}

impl Store {
    /// The time in ms of the last census check of each `Periodic` since `from`, those that `Periodic::of` takes.
    pub async fn periodic_checks(&self, from: SystemTime) -> Result<Vec<(Periodic, i64)>, Error> {
        #[derive(clickhouse::Row, Deserialize)]
        struct R {
            kind: String,
            host: u32,
            relay_url_id: u32,
            port: u16,
            last: i64,
        }
        let rows: Vec<R> = self
            .clickhouse()
            .query(
                "SELECT toString(type) AS kind, host, relay_url_id, port, toUnixTimestamp64Milli(max(at)) AS last FROM checks \
                 WHERE type IN ('open', 'nip11', 'http', 'dns', 'ssl') AND written_by < ? AND status != 'unknown' \
                   AND NOT (type IN ('open', 'nip11', 'ssl') AND status = 'skip' AND reason = 'monitor') \
                   AND at >= fromUnixTimestamp64Milli(?) \
                 GROUP BY type, host, relay_url_id, port ORDER BY type, host, relay_url_id, port",
            )
            .bind(COLLECT_METHOD)
            .bind(unix_ms(from))
            .fetch_all()
            .await
            .map_err(ch_error("read the last check of each interval"))?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let of = match r.kind.as_str() {
                    "open" => Periodic::Open(r.relay_url_id),
                    "nip11" => Periodic::Nip11(r.relay_url_id),
                    "http" => Periodic::Http(r.relay_url_id),
                    "dns" => Periodic::Dns(r.host),
                    _ => Periodic::Ssl(r.host, r.port),
                };
                (of, r.last)
            })
            .collect())
    }

    /// Those of `fingerprints` that have a `certs` row.
    pub async fn stored_certs(&self, fingerprints: &[[u8; 32]]) -> Result<Vec<[u8; 32]>, Error> {
        #[derive(clickhouse::Row, Deserialize)]
        struct Fingerprint {
            fingerprint: [u8; 32],
        }
        let mut out = Vec::new();
        for part in fingerprints.chunks(KEYS) {
            let keys: Vec<String> = part
                .iter()
                .map(|f| format!("unhex('{}')", hex::encode(f)))
                .collect();
            let rows: Vec<Fingerprint> = self
                .clickhouse()
                .query(&format!(
                    "SELECT DISTINCT fingerprint FROM certs WHERE fingerprint IN ({})",
                    keys.join(", ")
                ))
                .fetch_all()
                .await
                .map_err(ch_error("read the stored certificates"))?;
            out.extend(rows.into_iter().map(|r| r.fingerprint));
        }
        Ok(out)
    }

    /// Those of `ips` that have an `ip_info` row of `edition`.
    pub async fn stored_ip_info(
        &self,
        edition: &str,
        ips: &[Ipv6Addr],
    ) -> Result<Vec<Ipv6Addr>, Error> {
        #[derive(clickhouse::Row, Deserialize)]
        struct Stored {
            ip: [u8; 16],
        }
        let mut out = Vec::new();
        for part in ips.chunks(KEYS) {
            let keys: Vec<String> = part.iter().map(|ip| format!("toIPv6('{ip}')")).collect();
            let rows: Vec<Stored> = self
                .clickhouse()
                .query(&format!(
                    "SELECT DISTINCT ip FROM ip_info WHERE edition = ? AND ip IN ({})",
                    keys.join(", ")
                ))
                .bind(edition)
                .fetch_all()
                .await
                .map_err(ch_error("read the stored address data"))?;
            out.extend(rows.into_iter().map(|r| Ipv6Addr::from(r.ip)));
        }
        Ok(out)
    }
}

impl Store {
    /// The `write` and `retained` rows of each relay since `from`, the newest `PROBE_ROWS` of each type, oldest first.
    pub async fn probe_rows(&self, from: SystemTime) -> Result<Vec<ProbeRow>, Error> {
        #[derive(clickhouse::Row, Deserialize)]
        struct R {
            relay_url_id: u32,
            is_write: bool,
            at_ms: i64,
            status_word: String,
            reason_word: String,
            authed: bool,
            probe_event: Option<[u8; 32]>,
        }
        let at = "read the rows of the write probe";
        let rows: Vec<R> = self
            .clickhouse()
            .query(
                "SELECT * FROM ( \
                   SELECT DISTINCT relay_url_id, type = 'write' AS is_write, toUnixTimestamp64Milli(at) AS at_ms, \
                     toString(status) AS status_word, toString(reason) AS reason_word, auth_challenge = 1 AS authed, \
                     probe_event \
                   FROM checks \
                   WHERE type IN ('write', 'retained') AND at >= fromUnixTimestamp64Milli(?) \
                   ORDER BY relay_url_id, is_write, at_ms DESC LIMIT ? BY relay_url_id, is_write) \
                 ORDER BY at_ms, relay_url_id, is_write",
            )
            .bind(unix_ms(from))
            .bind(PROBE_ROWS)
            .fetch_all()
            .await
            .map_err(ch_error(at))?;
        rows.into_iter()
            .map(|r| {
                Ok(ProbeRow {
                    relay: RelayId(r.relay_url_id),
                    kind: match r.is_write {
                        true => CheckKind::Write,
                        false => CheckKind::Retained,
                    },
                    at_ms: r.at_ms,
                    status: word(&r.status_word, at)?,
                    reason: reason(&r.reason_word, at)?,
                    authed: r.authed,
                    event: r.probe_event,
                })
            })
            .collect()
    }

    /// The facts of the newest NIP-11 document of each of `relays`, given with its host, as the JSON object of
    /// `docs.facts`; a relay with no document is not here.
    pub async fn nip11_facts(
        &self,
        relays: &[(RelayId, u32)],
    ) -> Result<Vec<(RelayId, String)>, Error> {
        #[derive(clickhouse::Row, Deserialize)]
        struct R {
            sha256: [u8; 32],
            facts: String,
        }
        let versions = self.doc_versions(relays).await?;
        let mut facts = HashMap::new();
        for versions in versions.chunks(KEYS) {
            let docs: Vec<String> = versions
                .iter()
                .map(|(_, v)| format!("unhex('{}')", hex::encode(v.doc)))
                .collect();
            let rows: Vec<R> = self
                .clickhouse()
                .query(&format!(
                    "SELECT sha256, facts FROM docs FINAL WHERE sha256 IN ({})",
                    docs.join(", ")
                ))
                .fetch_all()
                .await
                .map_err(ch_error("read the facts of the documents"))?;
            facts.extend(rows.into_iter().map(|r| (r.sha256, r.facts)));
        }
        Ok(versions
            .into_iter()
            .filter_map(|(relay, v)| Some((relay, facts.get(&v.doc)?.clone())))
            .collect())
    }
}

/// The list `(host, relay), …` of `relays`: the key of `checks` after its type.
fn keys(relays: &[(RelayId, u32)]) -> String {
    let keys: Vec<String> = relays
        .iter()
        .map(|(relay, host)| format!("({host}, {})", relay.0))
        .collect();
    keys.join(", ")
}

/// The columns of a `relay_state_log` row of table alias `{t}`, in the order of `change`.
const LOG_COLUMNS: &str = "{t}.relay_url_id, {t}.at, {t}.to_state, {t}.health, {t}.alias_of, {t}.round_outcome, {t}.reason, {t}.round";

/// The log row at columns `i..i + 8` (`LOG_COLUMNS`); `None` when the join found none (`relay` is NULL).
fn change(r: &Row, i: usize, at: &str) -> Result<Option<Change>, Error> {
    let Some(relay) = get::<Option<i32>>(r, i, at)? else {
        return Ok(None);
    };
    Ok(Some(Change {
        relay,
        at: get(r, i + 1, at)?,
        state: get::<Word<RelayState>>(r, i + 2, at)?.0,
        // A log row written before health was known has none: the health of a relay with no word is `unknown`.
        health: get::<Option<Word<Health>>>(r, i + 3, at)?.map_or(Health::Unknown, |w| w.0),
        alias_of: get(r, i + 4, at)?,
        round_outcome: get::<Option<OutcomeWord>>(r, i + 5, at)?.map(|w| w.0),
        reason: get(r, i + 6, at)?,
        round: get(r, i + 7, at)?,
    }))
}

pub(crate) fn get<'a, T: FromSql<'a>>(r: &'a Row, i: usize, at: &str) -> Result<T, Error> {
    r.try_get(i).map_err(pg_error(at))
}

/// A word of a `text` column as an enum of `core` that serde names: a word outside the enum fails the read.
pub(crate) struct Word<T>(pub(crate) T);

impl<'a, T: DeserializeOwned> FromSql<'a> for Word<T> {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Word<T>, BoxError> {
        let text = <&str as FromSql>::from_sql(ty, raw)?;
        Ok(Word(parse(text)?))
    }

    fn accepts(ty: &Type) -> bool {
        <&str as FromSql>::accepts(ty)
    }
}

/// `core::url::Network` by its word: the network of a relay with a host is never `import`.
struct NetworkWord(Network);

impl<'de> Deserialize<'de> for NetworkWord {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<NetworkWord, D::Error> {
        let word = String::deserialize(d)?;
        [Network::Clearnet, Network::Tor, Network::I2p, Network::Loki]
            .into_iter()
            .find(|n| n.as_str() == word)
            .map(NetworkWord)
            .ok_or_else(|| serde::de::Error::custom(format!("{word} is no network of a host")))
    }
}

/// A round outcome by its word (`Outcome::as_str`).
struct OutcomeWord(Outcome);

impl<'a> FromSql<'a> for OutcomeWord {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<OutcomeWord, BoxError> {
        let text = <&str as FromSql>::from_sql(ty, raw)?;
        [
            Outcome::Answered,
            Outcome::Limited,
            Outcome::Failed,
            Outcome::Refused,
            Outcome::Unknown,
        ]
        .into_iter()
        .find(|o| o.as_str() == text)
        .map(OutcomeWord)
        .ok_or_else(|| format!("{text} is no round outcome").into())
    }

    fn accepts(ty: &Type) -> bool {
        <&str as FromSql>::accepts(ty)
    }
}

fn parse<T: DeserializeOwned>(text: &str) -> Result<T, serde::de::value::Error> {
    T::deserialize(text.into_deserializer())
}

/// An enum word of a ClickHouse row.
pub(crate) fn word<T: DeserializeOwned>(text: &str, at: &str) -> Result<T, Error> {
    parse(text).map_err(|e| ch_error(at)(clickhouse::error::Error::Custom(e.to_string())))
}

/// The `reason` of a `checks` row: `''` is none.
pub(crate) fn reason(text: &str, at: &str) -> Result<Option<CheckReason>, Error> {
    if text.is_empty() {
        return Ok(None);
    }
    word(text, at).map(Some)
}
