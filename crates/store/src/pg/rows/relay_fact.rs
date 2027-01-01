//! `relay_fact`: what stays for days at each relay, as it was last seen. Collect alone writes it; each value that it ever
//! had is in `relay_facts` of ClickHouse.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::RelayId;
use bigbrotr_core::relay_fact::FactName;
use serde_json::Value;
use tokio_postgres::GenericClient;

use super::{Json, get};
use crate::{Error, pg_error};

#[derive(Clone, Debug, PartialEq)]
pub struct Fact {
    pub relay: RelayId,
    pub name: FactName,
    pub value: Value,
    /// Unix milliseconds.
    pub seen_ms: i64,
    /// It had another value before, or none.
    pub is_new: bool,
}

pub async fn write(c: &impl GenericClient, rows: &[Fact]) -> Result<(), Error> {
    if rows.is_empty() {
        return Ok(());
    }
    let relays: Vec<i32> = rows
        .iter()
        .map(|f| i32::try_from(f.relay.0).unwrap_or(0))
        .collect();
    let names: Vec<&str> = rows.iter().map(|f| f.name.word()).collect();
    let values: Vec<String> = rows.iter().map(|f| f.value.to_string()).collect();
    let seen: Vec<SystemTime> = rows
        .iter()
        .map(|f| UNIX_EPOCH + Duration::from_millis(u64::try_from(f.seen_ms).unwrap_or(0)))
        .collect();
    let new: Vec<bool> = rows.iter().map(|f| f.is_new).collect();
    c.execute(
        "WITH n AS (SELECT * FROM unnest($1::integer[], $2::text[], $3::text[], $4::timestamptz[], $5::boolean[]) \
                      AS n(relay, name, value, seen, is_new)), \
              again AS (UPDATE relay_fact f SET seen_at = n.seen FROM n \
                        WHERE NOT n.is_new AND f.relay_url_id = n.relay AND f.name = n.name) \
         INSERT INTO relay_fact (relay_url_id, name, value, since, seen_at) \
         SELECT n.relay, n.name, n.value::jsonb, n.seen, n.seen FROM n JOIN relay_url ON relay_url.id = n.relay \
         WHERE n.is_new \
         ON CONFLICT (relay_url_id, name) DO UPDATE \
           SET value = EXCLUDED.value, since = EXCLUDED.since, seen_at = EXCLUDED.seen_at",
        &[&relays, &names, &values, &seen, &new],
    )
    .await
    .map_err(pg_error("write the facts of the relays"))?;
    Ok(())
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
