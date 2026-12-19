//! The relay map (docs/spec/data.md#canonical): which relay each address counts as. The map comes from the registry
//! (`alias_of`, followed while the target is an alias), every version stays in `relay_canon`, and the dictionary
//! `canon` loads the newest version only at a reload. Until an alias exists the map is the identity: `relay_canon` has
//! no row, and every read gives each address itself (`dictGetOrDefault`).

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::{Error, Store, ch_error, count, pg_error};

/// The longest alias chain that resolves; a longer one, or a cycle, maps its address to itself.
pub const MAX_STEPS: usize = 8;
/// Trigger 1 of the reload: the last reload is at least this old (start value).
pub const RELOAD_AGE: Duration = Duration::from_secs(7 * 86_400);

/// One registry row as the map reads it: the address, the relay it is an alias of (only in state `alias`), and the
/// time of its last change of state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegistryRow {
    pub relay: u32,
    pub alias_of: Option<u32>,
    pub state_at_ms: i64,
}

/// The computed map: the canonical relay of each address that is not its own, the addresses whose chain is longer
/// than `MAX_STEPS` or a cycle (each mapped to itself; the alert `RelayMapCycle` is v0.4), and per address the time of
/// its last change of state, for an alias the newest one among the aliases of its chain.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Map {
    pub canonical: BTreeMap<u32, u32>,
    pub broken: Vec<u32>,
    changed_ms: HashMap<u32, i64>,
}

impl Map {
    /// The canonical relay of `relay`: itself when the map has no other.
    pub fn of(&self, relay: u32) -> u32 {
        self.canonical.get(&relay).copied().unwrap_or(relay)
    }
}

/// One address whose canonical relay differs between a map of the engine (the loaded one or the written one) and the
/// computed one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Change {
    pub relay: u32,
    pub canonical: u32,
    /// The newest change of state on its chain in the registry.
    pub since_ms: i64,
}

/// What `daily` did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Daily {
    /// The loaded map equals the registry.
    Equal,
    /// Changes wait: the last reload is younger than `RELOAD_AGE`.
    Pending { changes: u64, since_ms: i64 },
    /// The dictionary was reloaded with this new version; `changes` addresses changed their canonical relay in the
    /// reads.
    Reloaded { version: u32, changes: u64 },
}

/// The map of `rows`: each alias follows `alias_of` while the target is an alias, at most `MAX_STEPS` steps.
pub fn compute(rows: &[RegistryRow]) -> Map {
    let by_relay: HashMap<u32, &RegistryRow> = rows.iter().map(|r| (r.relay, r)).collect();
    let mut map = Map {
        changed_ms: rows.iter().map(|r| (r.relay, r.state_at_ms)).collect(),
        ..Map::default()
    };
    for r in rows.iter().filter(|r| r.alias_of.is_some()) {
        let mut at = r;
        // The newest change of state among the aliases of the chain: the end of the chain did not change it.
        let mut newest = r.state_at_ms;
        let mut end = None;
        for _ in 0..MAX_STEPS {
            let Some(next) = at.alias_of else {
                break;
            };
            match by_relay.get(&next) {
                // A target with no registry row is no alias: the chain ends there.
                None => {
                    end = Some(next);
                    break;
                }
                Some(t) if t.alias_of.is_none() => {
                    end = Some(t.relay);
                    break;
                }
                Some(t) => {
                    newest = newest.max(t.state_at_ms);
                    at = t;
                }
            }
        }
        map.changed_ms.insert(r.relay, newest);
        match end {
            Some(c) if c != r.relay => {
                map.canonical.insert(r.relay, c);
            }
            _ => map.broken.push(r.relay),
        }
    }
    map
}

/// The changes from `loaded` (address to canonical relay; an address without one is itself) to `computed`, by
/// address.
pub fn diff(loaded: &BTreeMap<u32, u32>, computed: &Map) -> Vec<Change> {
    let mut addresses: Vec<u32> = loaded
        .keys()
        .chain(computed.canonical.keys())
        .copied()
        .collect();
    addresses.extend(&computed.broken);
    addresses.sort_unstable();
    addresses.dedup();
    addresses
        .into_iter()
        .filter_map(|relay| {
            let now = computed.of(relay);
            (loaded.get(&relay).copied().unwrap_or(relay) != now).then(|| Change {
                relay,
                canonical: now,
                since_ms: computed.changed_ms.get(&relay).copied().unwrap_or(0),
            })
        })
        .collect()
}

#[derive(clickhouse::Row, Serialize)]
struct CanonRow {
    relay: u32,
    canonical: u32,
    version: u32,
    at: i64,
    reason: String,
}

#[derive(clickhouse::Row, Deserialize)]
struct Loaded {
    relay: u32,
    canonical: u32,
}

/// The registry rows of the map: the aliases and every relay they name.
pub async fn registry(store: &Store) -> Result<Vec<RegistryRow>, Error> {
    let rows = store
        .postgres()
        .query(
            "SELECT id, CASE WHEN state = 'alias' THEN alias_of END, \
             (extract(epoch FROM state_at) * 1000)::bigint FROM relay ORDER BY id",
            &[],
        )
        .await
        .map_err(pg_error("read the registry of the relay map"))?;
    Ok(rows
        .iter()
        .map(|r| RegistryRow {
            relay: u32::try_from(r.get::<_, i32>(0)).unwrap_or(0),
            alias_of: r
                .get::<_, Option<i32>>(1)
                .and_then(|a| u32::try_from(a).ok()),
            state_at_ms: r.get(2),
        })
        .collect())
}

async fn map_of(store: &Store, sql: &str, at: &'static str) -> Result<BTreeMap<u32, u32>, Error> {
    let rows: Vec<Loaded> = store
        .clickhouse()
        .query(sql)
        .fetch_all()
        .await
        .map_err(ch_error(at))?;
    Ok(rows.into_iter().map(|r| (r.relay, r.canonical)).collect())
}

/// The loaded map: the rows of the dictionary `canon`, the map that every read applies. Not the newest version in
/// `relay_canon`: an insert that passed and a reload that failed leave a version there that no read applies, and its
/// changes still wait.
pub async fn loaded(store: &Store) -> Result<BTreeMap<u32, u32>, Error> {
    let sql = "SELECT toUInt32(relay) AS relay, canonical FROM canon";
    map_of(store, sql, "read the loaded relay map").await
}

/// The written map: the newest row of each address in `relay_canon`, by the source query of the dictionary. It is
/// what the next load of the dictionary gives, and it differs from the loaded map after a reload that failed.
async fn written(store: &Store) -> Result<BTreeMap<u32, u32>, Error> {
    let sql =
        "SELECT relay, argMax(canonical, version) AS canonical FROM relay_canon GROUP BY relay";
    map_of(store, sql, "read the written relay map").await
}

/// The newest version in `relay_canon` and the time it was written; `(0, None)` while the table is empty. Not always
/// the version that the reads apply: after a reload that failed, the dictionary still holds an older one.
pub async fn version(store: &Store) -> Result<(u32, Option<i64>), Error> {
    let (v, at): (u32, i64) = store
        .clickhouse()
        .query("SELECT max(version), toUnixTimestamp64Milli(max(at)) FROM relay_canon")
        .fetch_one()
        .await
        .map_err(ch_error("read the version of the relay map"))?;
    Ok((v, (v > 0).then_some(at)))
}

/// The changes that wait for a reload, with the oldest change time: the fact behind "relay map: N changes pending
/// since T". `None` when the loaded map equals the registry.
pub async fn pending(store: &Store) -> Result<Option<(u64, i64)>, Error> {
    let changes = diff(&loaded(store).await?, &compute(&registry(store).await?));
    Ok(changes
        .iter()
        .map(|c| c.since_ms)
        .min()
        .map(|since| (count(changes.len()), since)))
}

/// Writes `changes` as version V + 1 at `at_ms` with `reason`, then reloads the dictionary `canon`. No change writes
/// nothing. Returns the version written.
pub async fn reload(
    store: &Store,
    changes: &[Change],
    reason: &str,
    at_ms: i64,
) -> Result<u32, Error> {
    let (v, _) = version(store).await?;
    if changes.is_empty() {
        return Ok(v);
    }
    let ch = store.clickhouse();
    let at = "write a version of the relay map";
    let mut insert = ch
        .insert::<CanonRow>("relay_canon")
        .await
        .map_err(ch_error(at))?;
    for c in changes {
        insert
            .write(&CanonRow {
                relay: c.relay,
                canonical: c.canonical,
                version: v + 1,
                at: at_ms,
                reason: reason.to_owned(),
            })
            .await
            .map_err(ch_error(at))?;
    }
    insert.end().await.map_err(ch_error(at))?;
    // The database of the store: a dictionary name without one is looked up in the database of the session.
    let database: String = ch
        .query("SELECT currentDatabase()")
        .fetch_one()
        .await
        .map_err(ch_error("read the database"))?;
    ch.query(&format!("SYSTEM RELOAD DICTIONARY `{database}`.canon"))
        .execute()
        .await
        .map_err(ch_error("reload the relay map"))?;
    Ok(v + 1)
}

/// The daily step of `maintain` at the hour for heavy jobs: computes the map and reloads it only on trigger 1, the
/// last reload at least `RELOAD_AGE` before `now` (or none yet). Triggers 2 and 3 (an import, `maintain rebuild`) come
/// with v0.4.
pub async fn daily(store: &Store, now: SystemTime) -> Result<Daily, Error> {
    let now_ms = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let computed = compute(&registry(store).await?);
    let changes = diff(&loaded(store).await?, &computed);
    let Some(since_ms) = changes.iter().map(|c| c.since_ms).min() else {
        return Ok(Daily::Equal);
    };
    let age = i64::try_from(RELOAD_AGE.as_millis()).unwrap_or(i64::MAX);
    let n = count(changes.len());
    match version(store).await? {
        (_, Some(last)) if now_ms - last < age => Ok(Daily::Pending {
            changes: n,
            since_ms,
        }),
        _ => {
            // The reload loads the newest row of each address in `relay_canon`, also a row of a version whose reload
            // failed. So the new version holds the changes from the written map: they undo such a row when the
            // registry no longer has it. It holds the changes from the loaded map as well: a change that only a
            // failed version holds is written again, so every reload that changes a read has its own version.
            let mut rows = diff(&written(store).await?, &computed);
            rows.extend(&changes);
            rows.sort_unstable_by_key(|c| c.relay);
            rows.dedup_by_key(|c| c.relay);
            Ok(Daily::Reloaded {
                version: reload(store, &rows, "daily", now_ms).await?,
                changes: n,
            })
        }
    }
}
