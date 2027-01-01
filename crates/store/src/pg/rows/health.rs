//! The health word of a relay as every surface shows it (docs/spec/census.md#health-word): one expression over the word
//! that the census wrote, its time and the heartbeat of the census, the count of it, and the write of that time.

use std::time::SystemTime;

use bigbrotr_core::relay_state::REFUSES_MS;
use bigbrotr_core::url::Network;
use tokio_postgres::GenericClient;

use super::get;
use crate::applied::STALE_MS;
use crate::{Error, pg_error};

/// The status row `s` of the relay `r`, and the row `t` of a census that was not stopped.
pub(crate) const BESIDE: &str = "LEFT JOIN relay_status s ON s.relay_url_id = r.id \
     LEFT JOIN role_status t ON t.role = 'census' AND t.state != 'stopped'";

/// `BESIDE` for the census itself, which lives at `$1` also before its first tick.
pub(crate) const BESIDE_ITSELF: &str = "LEFT JOIN relay_status s ON s.relay_url_id = r.id \
     CROSS JOIN (SELECT $1::timestamptz AS at) t";

/// The word of the relay `r` at `$1`, with the rows of `BESIDE` or `BESIDE_ITSELF`. `$2`: the URLs that the census
/// measures, null for each relay of the registry; `$3`: the networks that it dials. Null: nothing measures the relay.
pub(crate) fn word() -> String {
    format!(
        "CASE WHEN t.at IS NULL OR r.url <> ALL($2::text[]) OR r.network <> ALL($3::text[]) THEN NULL \
           WHEN r.state <> 'active' THEN r.health \
           WHEN t.at < $1::timestamptz - interval '{STALE_MS} ms' OR coalesce(r.health_until < $1, true) \
             OR {} THEN 'unknown' \
           ELSE r.health END",
        refuses()
    )
}

/// The relay `r` has refused this installation for 7 days at `$1`: `relay_state::refuses`.
pub(crate) fn refuses() -> String {
    format!("s.refused_since <= $1::timestamptz - interval '{REFUSES_MS} ms'")
}

/// The `active` relays that the census measures, by their word. The three parts add up to all of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Words {
    pub up: u64,
    pub down: u64,
    /// Not checked yet, checked too long ago, or refusing.
    pub unknown: u64,
    /// The relays of `unknown` that have refused this installation for 7 days.
    pub refusing: u64,
}

/// The `Words` at `at` of the relays `listed`, `None` for each relay of the registry, on `networks`; `None` when no census
/// runs.
pub async fn words(
    c: &impl GenericClient,
    listed: Option<&[&str]>,
    networks: &[Network],
    at: SystemTime,
) -> Result<Option<Words>, Error> {
    let what = "count the relays by health";
    let sql = format!(
        "SELECT EXISTS (SELECT FROM role_status WHERE role = 'census' AND state != 'stopped'), \
           count(*) FILTER (WHERE w.word = 'up'), count(*) FILTER (WHERE w.word = 'down'), \
           count(*) FILTER (WHERE w.word = 'unknown'), count(*) FILTER (WHERE w.word IS NOT NULL AND w.refuses) \
         FROM relay_url r {BESIDE} \
         CROSS JOIN LATERAL (SELECT {} AS word, {} AS refuses) w \
         WHERE r.state = 'active' AND r.host IS NOT NULL",
        word(),
        refuses()
    );
    let networks: Vec<&str> = networks.iter().map(|n| n.as_str()).collect();
    let row = c.query_one(&sql, &[&at, &listed, &networks]).await;
    let row = row.map_err(pg_error(what))?;
    let n = |i| get::<i64>(&row, i, what).map(i64::unsigned_abs);
    let words = Words {
        up: n(1)?,
        down: n(2)?,
        unknown: n(3)?,
        refusing: n(4)?,
    };
    Ok(get::<bool>(&row, 0, what)?.then_some(words))
}

/// What a judged slice says of how long the word of a relay holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Holds {
    pub relay: i32,
    /// The newest evidence of the slice; `None` when the census only left its check out, in a pause of the host.
    pub evidence_at: Option<SystemTime>,
    pub until: SystemTime,
}

/// Writes `holds` into the `active` rows of its relays, in relay order, in one statement. A check that a pause left out
/// carries the word on, up to 3 days after the newest evidence.
pub async fn hold(c: &impl GenericClient, holds: &[Holds]) -> Result<(), Error> {
    let relay: Vec<i32> = holds.iter().map(|h| h.relay).collect();
    let evidence: Vec<Option<SystemTime>> = holds.iter().map(|h| h.evidence_at).collect();
    let until: Vec<SystemTime> = holds.iter().map(|h| h.until).collect();
    c.execute(
        "WITH held AS (SELECT r.id, h.evidence_at, h.until FROM relay_url r \
           JOIN unnest($1::integer[], $2::timestamptz[], $3::timestamptz[]) AS h(relay, evidence_at, until) \
             ON h.relay = r.id \
           WHERE r.state = 'active' ORDER BY r.id FOR NO KEY UPDATE OF r) \
         UPDATE relay_url r SET evidence_at = coalesce(h.evidence_at, r.evidence_at), \
           health_until = CASE WHEN h.evidence_at IS NOT NULL THEN h.until \
             WHEN r.evidence_at IS NULL THEN r.health_until \
             ELSE greatest(r.health_until, least(h.until, r.evidence_at + interval '3 days')) END \
         FROM held h WHERE r.id = h.id",
        &[&relay, &evidence, &until],
    )
    .await
    .map_err(pg_error("write until when the health words hold"))?;
    Ok(())
}
