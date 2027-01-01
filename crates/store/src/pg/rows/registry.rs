//! The rows of one relay URL in `relay` and `candidate`, under the URL lock (docs/spec/census.md#registry-writes,
//! docs/spec/data.md#postgresql): the lock, the reads that lock the row, and the writes of an entry and of a user
//! transition. Each function runs in the caller's transaction: the lock lives until its end, and a writer takes it in
//! a statement of its own before its first read of the URL, as a statement that locks and reads has a snapshot older
//! than its lock. The callers decide what to write; these statements write it.

use std::time::SystemTime;

use bigbrotr_core::doc::RelayState;
use bigbrotr_core::url::RelayUrl;
use tokio_postgres::GenericClient;

use super::candidate::{Candidate, Status};
use super::get;
use super::relay_state::{State, state_word};
use crate::{Error, pg_error};

/// The first key of the URL lock, "bbur": the two-key form `pg_advisory_xact_lock(int, int)` is a key space of its
/// own, apart from the bigint keys of the other locks. The second key is `hashtext` of the canonical URL; two URLs
/// with one hash wait for each other, which costs time and no row.
pub const URL_LOCK: i32 = 0x6262_7572;

/// Takes the URL lock of `url` until the end of the caller's transaction, waiting for another writer of the URL.
pub async fn lock(c: &impl GenericClient, url: &RelayUrl) -> Result<(), Error> {
    c.execute(
        "SELECT pg_advisory_xact_lock($1, hashtext($2))",
        &[&URL_LOCK, &url.as_str()],
    )
    .await
    .map_err(pg_error("take the URL lock"))?;
    Ok(())
}

/// Takes the URL locks of `urls` in one statement, in key order. Only the seed, discovery and an import hold more than
/// one URL lock at a time: in one order, so none waits for a lock while another waits for one of its own.
pub async fn lock_all(c: &impl GenericClient, urls: &[&str]) -> Result<(), Error> {
    c.execute(
        "SELECT count(pg_advisory_xact_lock($1, h)) FROM \
         (SELECT DISTINCT hashtext(u) AS h FROM unnest($2::text[]) AS u ORDER BY h) AS k",
        &[&URL_LOCK, &urls],
    )
    .await
    .map_err(pg_error("take the URL locks"))?;
    Ok(())
}

/// The id and the host of the relay of `url`, with no row lock: the caller writes no relay column.
pub async fn relay_of(
    c: &impl GenericClient,
    url: &RelayUrl,
) -> Result<Option<(i32, Option<i32>)>, Error> {
    let at = "read the relay of a URL";
    let row = c
        .query_opt(
            "SELECT id, host FROM relay_url WHERE url = $1",
            &[&url.as_str()],
        )
        .await
        .map_err(pg_error(at))?;
    row.map(|r| Ok((get(&r, 0, at)?, get(&r, 1, at)?)))
        .transpose()
}

/// The `relay` row of a URL, locked by `relay_for_update`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Locked {
    pub id: i32,
    pub state: RelayState,
    /// `None` for an import pseudo relay.
    pub host: Option<i32>,
}

/// The `relay` row of `url`, locked `FOR NO KEY UPDATE` until the end of the transaction: a judgement of the census
/// on the row waits for it, and then finds the row as this transaction left it.
pub async fn relay_for_update(
    c: &impl GenericClient,
    url: &RelayUrl,
) -> Result<Option<Locked>, Error> {
    let at = "read and lock the relay row of a URL";
    let row = c
        .query_opt(
            "SELECT id, state, host FROM relay_url WHERE url = $1 FOR NO KEY UPDATE",
            &[&url.as_str()],
        )
        .await
        .map_err(pg_error(at))?;
    row.map(|r| {
        Ok(Locked {
            id: get(&r, 0, at)?,
            state: get::<State>(&r, 1, at)?.0,
            host: get(&r, 2, at)?,
        })
    })
    .transpose()
}

/// The status and the count of failed attempts of the `candidate` row of `url`, locked until the end of the
/// transaction: the count that a failure of the URL is written on.
pub async fn candidate_for_update(
    c: &impl GenericClient,
    url: &RelayUrl,
) -> Result<Option<(Status, i16)>, Error> {
    let at = "read and lock the candidate row of a URL";
    let row = c
        .query_opt(
            "SELECT status, attempts FROM candidate WHERE url = $1 FOR UPDATE",
            &[&url.as_str()],
        )
        .await
        .map_err(pg_error(at))?;
    row.map(|r| Ok((get(&r, 0, at)?, get(&r, 1, at)?)))
        .transpose()
}

/// The id of the `host` row of `url`, inserted when it is new. Two writers of one new host at once give one row: the
/// second waits for the first, and then reads its row in a statement of its own, because the statement that waited
/// read with a snapshot from before the first one's commit.
pub async fn host(c: &impl GenericClient, url: &RelayUrl) -> Result<i32, Error> {
    let at = "insert the host row";
    let new = c
        .query_opt(
            "WITH new AS (INSERT INTO host (name, network) VALUES ($1, $2) ON CONFLICT (name) DO NOTHING RETURNING id) \
             SELECT id FROM new UNION ALL SELECT id FROM host WHERE name = $1",
            &[&url.host(), &url.network().as_str()],
        )
        .await
        .map_err(pg_error(at))?;
    let row = match new {
        Some(row) => row,
        None => c
            .query_one("SELECT id FROM host WHERE name = $1", &[&url.host()])
            .await
            .map_err(pg_error(at))?,
    };
    get(&row, 0, at)
}

/// The discovery columns of a registry row (docs/spec/census.md#sources): a candidate gives its own to the relay that
/// takes its place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Discovery {
    pub at: SystemTime,
    pub source: String,
    /// The id of the first source event, as the candidate row holds it; `None` for seed, operator, directory.
    pub from: Option<Vec<u8>>,
    pub last_mentioned_at: Option<SystemTime>,
}

/// Deletes the `candidate` row of `url`, `waiting` or `expired`, and returns its discovery columns; `None` when the URL
/// has no row.
pub async fn take_candidate(
    c: &impl GenericClient,
    url: &RelayUrl,
) -> Result<Option<Discovery>, Error> {
    let at = "take the candidate row of a URL";
    let row = c
        .query_opt(
            "DELETE FROM candidate WHERE url = $1 \
             RETURNING discovered_at, discovered_source, discovered_from, last_mentioned_at",
            &[&url.as_str()],
        )
        .await
        .map_err(pg_error(at))?;
    row.map(|r| {
        Ok(Discovery {
            at: get(&r, 0, at)?,
            source: get(&r, 1, at)?,
            from: get(&r, 2, at)?,
            last_mentioned_at: get(&r, 3, at)?,
        })
    })
    .transpose()
}

/// The ids of the `active` relays, in order, with `urls` only of these; by the ids alone, because a caller at each tick
/// reads no URL.
pub async fn active(c: &impl GenericClient, urls: Option<&[&str]>) -> Result<Vec<i32>, Error> {
    let at = "read the ids of the active relays";
    c.query(
        "SELECT id FROM relay_url WHERE state = 'active' AND host IS NOT NULL \
           AND ($1::text[] IS NULL OR url = ANY($1)) ORDER BY id",
        &[&urls],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| get(r, 0, at))
    .collect()
}

/// Inserts the `relay` row of `url` on `host`, in `state` with health `unknown` since `at`, with the discovery columns
/// of `d` and `norm_version` 1, the URL rules v1 of `core::url` (docs/spec/census.md#url-rules). Returns its id. The
/// caller holds the URL lock and found no relay of the URL; `None` when a writer without that lock (a restore)
/// wrote a row of the URL meanwhile: the insert waits for its commit and then leaves that row as it is.
pub async fn insert_relay(
    c: &impl GenericClient,
    url: &RelayUrl,
    host: i32,
    state: RelayState,
    at: SystemTime,
    d: &Discovery,
) -> Result<Option<i32>, Error> {
    let at_step = "insert the relay row";
    let row = c
        .query_opt(
            "INSERT INTO relay_url (url, norm_version, host, network, state, health, state_at, secret_path, discovered_at, \
               discovered_source, discovered_from, last_mentioned_at) \
             VALUES ($1, 1, $2, $3, $4, 'unknown', $5, $6, $7, $8, $9, $10) ON CONFLICT (url) DO NOTHING RETURNING id",
            &[
                &url.as_str(),
                &host,
                &url.network().as_str(),
                &state_word(state),
                &at,
                &url.secret_path(),
                &d.at,
                &d.source,
                &d.from,
                &d.last_mentioned_at,
            ],
        )
        .await
        .map_err(pg_error(at_step))?;
    row.map(|r| get(&r, 0, at_step)).transpose()
}

/// A relay that an import brings.
#[derive(Clone, Debug)]
pub struct Brought<'u> {
    pub url: &'u RelayUrl,
    pub state: RelayState,
    /// The relay that it is an alias of, with the state `alias` alone.
    pub alias_of: Option<i32>,
}

/// Inserts the `relay` row of each URL of `new` that has none, with health `unknown`, its `host` row and the first row
/// of its `relay_state_log`, whose reason is `source`; the `candidate` row of the URL goes, and the relay keeps when it
/// was mentioned last. The caller holds the URL locks.
pub async fn insert_brought(
    c: &impl GenericClient,
    new: &[Brought<'_>],
    at: SystemTime,
    source: &str,
) -> Result<(), Error> {
    let urls: Vec<&str> = new.iter().map(|r| r.url.as_str()).collect();
    let hosts: Vec<&str> = new.iter().map(|r| r.url.host()).collect();
    let networks: Vec<&str> = new.iter().map(|r| r.url.network().as_str()).collect();
    let states: Vec<&str> = new.iter().map(|r| state_word(r.state)).collect();
    let secret: Vec<bool> = new.iter().map(|r| r.url.secret_path()).collect();
    let alias_of: Vec<Option<i32>> = new.iter().map(|r| r.alias_of).collect();
    // A statement of its own, in the order of the names: `host` says why, and two writers of many hosts do not wait for
    // each other.
    c.execute(
        "INSERT INTO host (name, network) SELECT DISTINCT ON (name) name, network \
         FROM unnest($1::text[], $2::text[]) AS h (name, network) ORDER BY name ON CONFLICT (name) DO NOTHING",
        &[&hosts, &networks],
    )
    .await
    .map_err(pg_error("insert the hosts of new relays"))?;
    c.execute(
        "WITH brought AS ( \
           SELECT * FROM unnest($1::text[], $2::text[], $3::text[], $4::text[], $5::boolean[], $6::integer[]) \
             AS b (url, host, network, state, secret_path, alias_of) \
           WHERE NOT EXISTS (SELECT 1 FROM relay_url AS r WHERE r.url = b.url)), \
         gone AS (DELETE FROM candidate AS c USING brought AS b WHERE c.url = b.url RETURNING c.url, c.last_mentioned_at), \
         new AS (INSERT INTO relay_url (url, norm_version, host, network, state, health, state_at, alias_of, alias_method, \
             alias_at, secret_path, discovered_at, discovered_source, last_mentioned_at) \
           SELECT b.url, 1, h.id, b.network, b.state, 'unknown', $7::timestamptz, b.alias_of, \
             CASE WHEN b.alias_of IS NOT NULL THEN 'import' END, CASE WHEN b.alias_of IS NOT NULL THEN $7::timestamptz END, \
             b.secret_path, $7::timestamptz, $8::text, g.last_mentioned_at \
           FROM brought AS b JOIN host AS h ON h.name = b.host LEFT JOIN gone AS g ON g.url = b.url \
           ORDER BY b.url ON CONFLICT (url) DO NOTHING RETURNING id, state, health, alias_of) \
         INSERT INTO relay_state_log (relay_url_id, at, to_state, health, alias_of, reason) \
         SELECT id, $7::timestamptz, state, health, alias_of, $8::text FROM new",
        &[&urls, &hosts, &networks, &states, &secret, &alias_of, &at, &source],
    )
    .await
    .map_err(pg_error("insert the relays of an import"))?;
    Ok(())
}

/// Moves `relay` to `state` with health `unknown` and no `alias_of`, `state_at` = `at`; `recheck_at` when given, else
/// the column stays. The other columns, `secret_path` and the discovery columns among them, stay.
pub async fn set_state(
    c: &impl GenericClient,
    relay: i32,
    state: RelayState,
    at: SystemTime,
    recheck_at: Option<SystemTime>,
) -> Result<(), Error> {
    c.execute(
        "UPDATE relay_url SET state = $2, health = 'unknown', alias_of = NULL, state_at = $3, \
           recheck_at = coalesce($4, recheck_at) WHERE id = $1",
        &[&relay, &state_word(state), &at, &recheck_at],
    )
    .await
    .map_err(pg_error("write a user transition of a relay"))?;
    Ok(())
}

/// Makes the `candidate` row of `url` `waiting`, with its next attempt at `next`; its attempts and reason stay.
/// Returns whether the URL has a row.
pub async fn requeue(
    c: &impl GenericClient,
    url: &RelayUrl,
    next: SystemTime,
) -> Result<bool, Error> {
    let changed = c
        .execute(
            "UPDATE candidate SET status = 'waiting', next_attempt_at = $2 WHERE url = $1",
            &[&url.as_str(), &next],
        )
        .await
        .map_err(pg_error("make a candidate waiting again"))?;
    Ok(changed == 1)
}

/// Moves the next attempt of the `waiting` row of `url` to `until`: a refused answer is no attempt
/// (docs/spec/census.md#validation). Returns whether a row changed.
pub async fn refused(
    c: &impl GenericClient,
    url: &RelayUrl,
    until: SystemTime,
) -> Result<bool, Error> {
    let changed = c
        .execute(
            "UPDATE candidate SET next_attempt_at = $2 WHERE url = $1 AND status = 'waiting'",
            &[&url.as_str(), &until],
        )
        .await
        .map_err(pg_error("move the attempt of a refused candidate"))?;
    Ok(changed == 1)
}

/// Inserts a row for each URL of `cands` that has none in `relay` or `candidate`, in one statement: a URL that is
/// already a relay or a candidate is skipped (docs/spec/census.md#sources). Returns the rows inserted.
pub async fn insert_new(c: &impl GenericClient, cands: &[Candidate]) -> Result<u64, Error> {
    let urls: Vec<&str> = cands.iter().map(|k| k.url.as_str()).collect();
    let networks: Vec<&str> = cands.iter().map(|k| k.url.network().as_str()).collect();
    let discovered: Vec<SystemTime> = cands.iter().map(|k| k.discovered_at).collect();
    let sources: Vec<&str> = cands.iter().map(|k| k.discovered_source.as_str()).collect();
    let from: Vec<Option<&[u8]>> = cands
        .iter()
        .map(|k| k.discovered_from.as_ref().map(|id| &id[..]))
        .collect();
    let mentioned: Vec<SystemTime> = cands.iter().map(|k| k.last_mentioned_at).collect();
    let attempts: Vec<i16> = cands.iter().map(|k| k.attempts).collect();
    let next: Vec<Option<SystemTime>> = cands.iter().map(|k| k.next_attempt_at).collect();
    let reasons: Vec<Option<&str>> = cands.iter().map(|k| k.last_reason.as_deref()).collect();
    let status: Vec<&str> = cands.iter().map(|k| k.status.as_str()).collect();
    c.execute(
        "INSERT INTO candidate (url, network, discovered_at, discovered_source, discovered_from, last_mentioned_at, \
           attempts, next_attempt_at, last_reason, status) \
         SELECT u.* FROM unnest($1::text[], $2::text[], $3::timestamptz[], $4::text[], $5::bytea[], \
           $6::timestamptz[], $7::smallint[], $8::timestamptz[], $9::text[], $10::text[]) \
           AS u(url, network, discovered_at, discovered_source, discovered_from, last_mentioned_at, attempts, \
                next_attempt_at, last_reason, status) \
         WHERE NOT EXISTS (SELECT 1 FROM relay_url r WHERE r.url = u.url) ON CONFLICT (url) DO NOTHING",
        &[
            &urls,
            &networks,
            &discovered,
            &sources,
            &from,
            &mentioned,
            &attempts,
            &next,
            &reasons,
            &status,
        ],
    )
    .await
    .map_err(pg_error("insert the new candidates"))
}

/// A `relay` row as its `relays` copy needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayRow {
    pub id: i32,
    pub url: String,
    pub network: String,
    /// `None` for an import pseudo relay.
    pub host: Option<i32>,
    pub norm_version: i16,
    pub secret_path: bool,
    /// Milliseconds, rounded down, as `DateTime64(3)` holds them.
    pub discovered_at_ms: i64,
    pub discovered_source: String,
}

/// A `host` row as its `hosts` copy needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostRow {
    pub id: i32,
    pub name: String,
    pub network: String,
}

/// The `relay` rows of `ids`, in id order.
pub async fn relay_rows(c: &impl GenericClient, ids: &[i32]) -> Result<Vec<RelayRow>, Error> {
    let at = "read the relay rows to copy";
    let rows = c
        .query(
            "SELECT id, url, network, host, norm_version, secret_path, \
               floor(extract(epoch FROM discovered_at) * 1000)::bigint, discovered_source \
             FROM relay_url WHERE id = ANY($1) ORDER BY id",
            &[&ids],
        )
        .await
        .map_err(pg_error(at))?;
    rows.iter()
        .map(|r| {
            Ok(RelayRow {
                id: get(r, 0, at)?,
                url: get(r, 1, at)?,
                network: get(r, 2, at)?,
                host: get(r, 3, at)?,
                norm_version: get(r, 4, at)?,
                secret_path: get(r, 5, at)?,
                discovered_at_ms: get(r, 6, at)?,
                discovered_source: get(r, 7, at)?,
            })
        })
        .collect()
}

/// The `host` rows of `ids`, in id order.
pub async fn host_rows(c: &impl GenericClient, ids: &[i32]) -> Result<Vec<HostRow>, Error> {
    let at = "read the host rows to copy";
    let rows = c
        .query(
            "SELECT id, name, network FROM host WHERE id = ANY($1) ORDER BY id",
            &[&ids],
        )
        .await
        .map_err(pg_error(at))?;
    rows.iter()
        .map(|r| {
            Ok(HostRow {
                id: get(r, 0, at)?,
                name: get(r, 1, at)?,
                network: get(r, 2, at)?,
            })
        })
        .collect()
}
