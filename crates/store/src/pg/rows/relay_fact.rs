//! `relay_fact`: what stays for days at each relay, as it was last seen. Collect alone writes it, in the transaction of an
//! epoch: each value that it ever had is in `relay_facts` of ClickHouse by then.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::relay_fact::FactName;
use bigbrotr_core::{RelayId, unix_ms};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_postgres::GenericClient;

use super::{Json, get};
use crate::{Error, pg_error};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fact {
    pub relay: RelayId,
    pub name: FactName,
    /// JSON, as its text: the journal of live is JSON too, and what a relay nested would be too deep there to be read back.
    pub value: String,
    /// Unix milliseconds.
    pub seen_ms: i64,
    /// It had another value before, or none.
    pub is_new: bool,
}

/// A fact that is there twice, as a person asked between two calls, has one row with the newest value.
pub(crate) async fn write(c: &impl GenericClient, rows: &[Fact]) -> Result<(), Error> {
    if rows.is_empty() {
        return Ok(());
    }
    let at = "write the facts of the relays";
    let time = |ms| UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0));
    let relay = |f: &&Fact| i32::try_from(f.relay.0).unwrap_or(0);
    let new: Vec<&Fact> = rows.iter().filter(|f| f.is_new).collect();
    let relays: Vec<i32> = new.iter().map(relay).collect();
    let names: Vec<&str> = new.iter().map(|f| f.name.word()).collect();
    let values: Vec<&str> = new.iter().map(|f| f.value.as_str()).collect();
    let seen: Vec<SystemTime> = new.iter().map(|f| time(f.seen_ms)).collect();
    c.execute(
        "INSERT INTO relay_fact (relay_url_id, name, value, since, seen_at) \
         SELECT DISTINCT ON (relay, name) relay, name, value::jsonb, seen, seen \
         FROM unnest($1::integer[], $2::text[], $3::text[], $4::timestamptz[]) AS n(relay, name, value, seen) \
         JOIN relay_url ON relay_url.id = relay \
         ORDER BY relay, name, seen DESC \
         ON CONFLICT (relay_url_id, name) DO UPDATE \
           SET value = EXCLUDED.value, since = EXCLUDED.since, seen_at = EXCLUDED.seen_at",
        &[&relays, &names, &values, &seen],
    )
    .await
    .map_err(pg_error(at))?;
    let relays: Vec<i32> = rows.iter().map(|f| relay(&f)).collect();
    let names: Vec<&str> = rows.iter().map(|f| f.name.word()).collect();
    let seen: Vec<SystemTime> = rows.iter().map(|f| time(f.seen_ms)).collect();
    c.execute(
        "UPDATE relay_fact f SET seen_at = n.seen \
         FROM (SELECT relay, name, max(seen) AS seen \
               FROM unnest($1::integer[], $2::text[], $3::timestamptz[]) AS n(relay, name, seen) GROUP BY 1, 2) n \
         WHERE f.relay_url_id = n.relay AND f.name = n.name AND f.seen_at < n.seen",
        &[&relays, &names, &seen],
    )
    .await
    .map_err(pg_error(at))?;
    Ok(())
}

/// When something was last seen of each relay, in Unix milliseconds.
pub async fn last_seen(c: &impl GenericClient) -> Result<Vec<(RelayId, i64)>, Error> {
    let at = "read when the facts of the relays were seen";
    let rows = c
        .query(
            "SELECT relay_url_id, max(seen_at) FROM relay_fact GROUP BY relay_url_id",
            &[],
        )
        .await
        .map_err(pg_error(at))?;
    let id = |id: i32| RelayId(u32::try_from(id).unwrap_or(0));
    rows.iter()
        .map(|r| Ok((id(get(r, 0, at)?), unix_ms(get(r, 1, at)?))))
        .collect()
}

pub async fn values(
    c: &impl GenericClient,
    relay: RelayId,
) -> Result<BTreeMap<FactName, Value>, Error> {
    let at = "read the facts of a relay";
    let relay = i32::try_from(relay.0).unwrap_or(0);
    let rows = c
        .query(
            "SELECT name, value FROM relay_fact WHERE relay_url_id = $1",
            &[&relay],
        )
        .await
        .map_err(pg_error(at))?;
    let mut out = BTreeMap::new();
    for r in &rows {
        // The table takes no other name.
        if let Some(name) = FactName::of_word(get(r, 0, at)?) {
            out.insert(name, get::<Json>(r, 1, at)?.0);
        }
    }
    Ok(out)
}
