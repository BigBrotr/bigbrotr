//! `candidate`: the URLs that wait for validation, with no relay id yet (docs/spec/census.md#validation). The census
//! decides each attempt and its outcome; this keeps the rows.

use std::time::SystemTime;

use bigbrotr_core::url::{Network, RelayUrl, canonical};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;
use tokio_postgres::types::{FromSql, Type};

use super::{BoxError, Id, get, text_enum};
use crate::{Error, pg_error};

text_enum! {
    /// Whether the URL waits for an attempt or has none left. A closed list.
    #[derive(Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "lowercase")]
    #[schemars(rename = "CandidateStatus")]
    Status {
        Waiting = "waiting",
        Expired = "expired",
    }
}

/// One row. The URL is canonical by its type, and `network` is the network of the URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub url: RelayUrl,
    pub discovered_at: SystemTime,
    pub discovered_source: String,
    /// The id of the first source event; `None` for seed, operator, directory.
    pub discovered_from: Option<[u8; 32]>,
    pub last_mentioned_at: SystemTime,
    pub attempts: i16,
    pub next_attempt_at: Option<SystemTime>,
    pub last_reason: Option<String>,
    pub status: Status,
}

/// A URL read back: text that the URL rules do not give back unchanged fails the read.
struct Url(RelayUrl);

impl<'a> FromSql<'a> for Url {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Url, BoxError> {
        let text = <&str as FromSql>::from_sql(ty, raw)?;
        match canonical(text) {
            Ok(url) if url.as_str() == text => Ok(Url(url)),
            _ => Err(format!("{text} is no canonical relay URL").into()),
        }
    }

    fn accepts(ty: &Type) -> bool {
        <&str as FromSql>::accepts(ty)
    }
}

/// The result of one validation attempt, as the census decided it (docs/spec/census.md#validation).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attempt {
    pub attempts: i16,
    pub next_attempt_at: Option<SystemTime>,
    pub last_reason: Option<String>,
    pub status: Status,
}

/// Whether `url` waits for its validation: a relay that the census has not tried or that has not passed yet.
pub async fn waits(c: &impl GenericClient, url: &str) -> Result<bool, Error> {
    let at = "read whether a relay waits for its validation";
    let row = c
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM candidate WHERE url = $1 AND status = 'waiting')",
            &[&url],
        )
        .await
        .map_err(pg_error(at))?;
    get(&row, 0, at)
}

/// A mention of `cand.url`: a new URL gets the whole row of `cand`; a URL that has a row only moves its
/// `last_mentioned_at` to the later of the two (docs/spec/census.md#sources), so a mention never changes the attempt
/// schedule or the status. Returns whether the row is new. Two writers of one new URL at once give one row: the second
/// waits on the first and moves only its mention.
pub async fn upsert(c: &impl GenericClient, cand: &Candidate) -> Result<bool, Error> {
    let at = "upsert a candidate";
    let from = cand.discovered_from.as_ref().map(|id| &id[..]);
    let row = c
        .query_one(
            "INSERT INTO candidate AS c (url, network, discovered_at, discovered_source, discovered_from, \
               last_mentioned_at, attempts, next_attempt_at, last_reason, status) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
             ON CONFLICT (url) DO UPDATE SET \
               last_mentioned_at = greatest(c.last_mentioned_at, EXCLUDED.last_mentioned_at) \
             RETURNING old.url IS NULL",
            &[
                &cand.url.as_str(),
                &cand.url.network().as_str(),
                &cand.discovered_at,
                &cand.discovered_source,
                &from,
                &cand.last_mentioned_at,
                &cand.attempts,
                &cand.next_attempt_at,
                &cand.last_reason,
                &cand.status.as_str(),
            ],
        )
        .await
        .map_err(pg_error(at))?;
    get(&row, 0, at)
}

/// Writes the result `a` of an attempt into the row of `url`: its attempt columns and status, nothing else. Returns
/// whether the row exists: `false` for an unknown URL, which writes nothing.
pub async fn attempt(c: &impl GenericClient, url: &RelayUrl, a: &Attempt) -> Result<bool, Error> {
    let changed = c
        .execute(
            "UPDATE candidate SET attempts = $2, next_attempt_at = $3, last_reason = $4, status = $5 WHERE url = $1",
            &[
                &url.as_str(),
                &a.attempts,
                &a.next_attempt_at,
                &a.last_reason,
                &a.status.as_str(),
            ],
        )
        .await
        .map_err(pg_error("write a candidate attempt"))?;
    Ok(changed == 1)
}

/// Counts one URL of `network` that its last attempt, for `reason`, at `at` found to be no relay, in the UTC day of `at`.
pub async fn count_expired(
    c: &impl GenericClient,
    network: Network,
    reason: &str,
    at: SystemTime,
) -> Result<(), Error> {
    c.execute(
        "INSERT INTO candidate_day AS d (day, network, reason, urls) \
         VALUES (($1::timestamptz AT TIME ZONE 'UTC')::date, $2, $3, 1) \
         ON CONFLICT (day, network, reason) DO UPDATE SET urls = d.urls + 1",
        &[&at, &network.as_str(), &reason],
    )
    .await
    .map_err(pg_error("count a URL that is no relay"))?;
    Ok(())
}

/// The URLs found to be no relay in the UTC day of `since` and after it, by reason: the most frequent first.
pub async fn expired_since(
    c: &impl GenericClient,
    since: SystemTime,
) -> Result<Vec<(String, u64)>, Error> {
    let at = "count the URLs that are no relay";
    let rows = c
        .query(
            "SELECT reason, sum(urls) FROM candidate_day \
             WHERE day >= ($1::timestamptz AT TIME ZONE 'UTC')::date GROUP BY reason ORDER BY 2 DESC, 1",
            &[&since],
        )
        .await
        .map_err(pg_error(at))?;
    rows.iter()
        .map(|r| {
            let urls: i64 = get(r, 1, at)?;
            Ok((get(r, 0, at)?, urls.unsigned_abs()))
        })
        .collect()
}

/// The `waiting` rows of `networks` whose next attempt is due at `now`, the oldest first, at most `limit`, past those of
/// the hosts `without` (`RelayUrl::host`). A row with no `next_attempt_at` has no attempt planned and is never due.
pub async fn due(
    c: &impl GenericClient,
    now: SystemTime,
    networks: &[Network],
    without: &[String],
    limit: i64,
) -> Result<Vec<Candidate>, Error> {
    let at = "read the due candidates";
    let networks: Vec<&str> = networks.iter().map(|n| n.as_str()).collect();
    let rows = c
        .query(
            "SELECT url, discovered_at, discovered_source, discovered_from, last_mentioned_at, attempts, \
               next_attempt_at, last_reason, status FROM candidate \
             WHERE status = 'waiting' AND next_attempt_at <= $1 AND network = ANY($2) \
               AND substring(url FROM '^wss?://(\\[[^]]*\\]|[^:/]+)') <> ALL($3) \
             ORDER BY next_attempt_at, url LIMIT $4",
            &[&now, &networks, &without, &limit],
        )
        .await
        .map_err(pg_error(at))?;
    rows.iter()
        .map(|r| {
            Ok(Candidate {
                url: get::<Url>(r, 0, at)?.0,
                discovered_at: get(r, 1, at)?,
                discovered_source: get(r, 2, at)?,
                discovered_from: get::<Option<Id>>(r, 3, at)?.map(|id| id.0),
                last_mentioned_at: get(r, 4, at)?,
                attempts: get(r, 5, at)?,
                next_attempt_at: get(r, 6, at)?,
                last_reason: get(r, 7, at)?,
                status: get(r, 8, at)?,
            })
        })
        .collect()
}

/// Makes the `waiting` row of `url` `expired`. Returns whether a row changed: `false` for an unknown or an expired URL.
pub async fn expire(c: &impl GenericClient, url: &RelayUrl) -> Result<bool, Error> {
    let changed = c
        .execute(
            "UPDATE candidate SET status = 'expired' WHERE url = $1 AND status = 'waiting'",
            &[&url.as_str()],
        )
        .await
        .map_err(pg_error("expire a candidate"))?;
    Ok(changed == 1)
}
