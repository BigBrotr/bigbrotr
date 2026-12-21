//! The relay map (docs/spec/data.md#canonical): which relay each address counts as. The map comes from the registry
//! (`alias_of`, followed while the target is an alias), every version stays in `relay_canon`, and the dictionary
//! `canon` loads the newest version only at a reload. Until an alias exists the map is the identity: `relay_canon` has
//! no row, and every read gives each address itself (`dictGetOrDefault`). The user's alias decision (`alias`,
//! `unalias`) writes the registry alone; the next daily step turns it into a map version. The version the dictionary
//! loaded, and since when, is the checkpoint of the job row `canon`.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::RelayState;
use bigbrotr_core::url::RelayUrl;
use serde::{Deserialize, Serialize};
use tokio_postgres::{Client, GenericClient};

use crate::chain::Clock;
use crate::coordination::Coordination;
use crate::pg::Again;
use crate::pg::rows::registry as rows;
use crate::registry::{relay_id, time};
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
    /// Changes wait: the loaded version is younger than `RELOAD_AGE` and holds every alias decision of the user.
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

/// The checkpoint of the job row `canon` (docs/spec/data.md#canonical, trigger 1): the version that the dictionary
/// loaded, and the time of the step that wrote it, the answered reload of that version or the first daily step that
/// found it loaded. Never the time of the newest `relay_canon` row: a version whose reload failed is written and not
/// loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Checkpoint {
    version: u32,
    at_ms: i64,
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

/// The addresses that the map gives themselves although they are aliases: each one in a cycle or at the start of a
/// chain longer than `MAX_STEPS`, with its URL, by id. The alert `RelayMapCycle` names them (docs/spec/flow.md#alerts).
pub async fn check_chains(store: &Store) -> Result<Vec<(u32, String)>, Error> {
    let broken = compute(&registry(store).await?).broken;
    let ids: Vec<i32> = broken
        .iter()
        .filter_map(|&r| i32::try_from(r).ok())
        .collect();
    let rows = store
        .postgres()
        .query(
            "SELECT id, url FROM relay WHERE id = ANY($1) ORDER BY id",
            &[&ids],
        )
        .await
        .map_err(pg_error("read the URLs of the broken alias chains"))?;
    Ok(rows
        .iter()
        .map(|r| (u32::try_from(r.get::<_, i32>(0)).unwrap_or(0), r.get(1)))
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

/// The written map at `version`: the newest row of each address in `relay_canon` up to that version, by the source
/// query of the dictionary. At the newest version it is what the next load of the dictionary gives, and it differs
/// from the loaded map after a reload that failed.
async fn written(store: &Store, version: u32) -> Result<BTreeMap<u32, u32>, Error> {
    let sql = format!(
        "SELECT relay, argMax(canonical, version) AS canonical FROM relay_canon WHERE version <= {version} \
         GROUP BY relay"
    );
    map_of(store, &sql, "read the written relay map").await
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

/// The time at which `version` was written: the time of the step that computed it from the registry.
async fn written_at(store: &Store, version: u32) -> Result<i64, Error> {
    store
        .clickhouse()
        .query("SELECT toUnixTimestamp64Milli(max(at)) FROM relay_canon WHERE version = ?")
        .bind(version)
        .fetch_one()
        .await
        .map_err(ch_error("read the time of a version of the relay map"))
}

/// The checkpoint of the newest job row `canon`; `None` before the first load, and for a checkpoint that this binary
/// cannot read, which counts as no load.
async fn checkpoint(store: &Store) -> Result<Option<Checkpoint>, Error> {
    let row = store
        .postgres()
        .query_opt(
            "SELECT checkpoint::text FROM job WHERE name = 'canon' ORDER BY id DESC LIMIT 1",
            &[],
        )
        .await
        .map_err(pg_error("read the checkpoint of the relay map"))?;
    Ok(row
        .and_then(|r| r.get::<_, Option<String>>(0))
        .and_then(|text| serde_json::from_str(&text).ok()))
}

/// Writes `c` into the newest job row `canon`, or into a new one when there is none.
async fn set_checkpoint(store: &Store, c: Checkpoint) -> Result<(), Error> {
    let text = serde_json::json!(c).to_string();
    let at = UNIX_EPOCH + Duration::from_millis(c.at_ms.unsigned_abs());
    store
        .postgres()
        .execute(
            "WITH up AS (UPDATE job SET state = 'done', started = $2, ended = $2, checkpoint = $1::text::jsonb \
               WHERE id = (SELECT max(id) FROM job WHERE name = 'canon') RETURNING id) \
             INSERT INTO job (name, state, started, ended, checkpoint) \
             SELECT 'canon', 'done', $2, $2, $1::text::jsonb WHERE NOT EXISTS (SELECT 1 FROM up)",
            &[&text, &at],
        )
        .await
        .map_err(pg_error("write the checkpoint of the relay map"))?;
    Ok(())
}

/// The time of the newest alias decision of the user, in Unix milliseconds: `alias` and `unalias` keep it in the
/// `alias_at` of the row they write. `None` before the first.
async fn newest_decision(store: &Store) -> Result<Option<i64>, Error> {
    store
        .postgres()
        .query_one(
            "SELECT floor(extract(epoch FROM max(alias_at)) * 1000)::bigint FROM relay \
             WHERE alias_method = 'operator'",
            &[],
        )
        .await
        .map(|r| r.get(0))
        .map_err(pg_error("read the newest alias decision of the user"))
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

/// Writes `changes` as version V + 1 at `at_ms` with `reason`, then reloads the dictionary `canon`, and once the
/// reload is answered writes the checkpoint: the dictionary holds V + 1 since `at_ms`. No change writes nothing.
/// Returns the version written.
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
    set_checkpoint(
        store,
        Checkpoint {
            version: v + 1,
            at_ms,
        },
    )
    .await?;
    Ok(v + 1)
}

/// The daily step of `maintain` at the hour for heavy jobs. It first writes the checkpoint when it finds the dictionary
/// loaded with the newest written version that the checkpoint does not name: a load outside `reload` (ClickHouse loads
/// the dictionary at its start, also a version whose reload failed or whose answer was lost). Then it computes the map
/// and reloads it on trigger 1, the checkpoint at least `RELOAD_AGE` before `now` (or none yet), or on trigger 4, an
/// alias decision of the user newer than the loaded version. Triggers 2 and 3 (an import, `maintain rebuild`) belong
/// to their callers.
pub async fn daily(store: &Store, now: SystemTime) -> Result<Daily, Error> {
    let now_ms = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    // `max(version)` first, then the written map up to it: a version that another writer adds between the two reads
    // is not taken as loaded.
    let (newest, _) = version(store).await?;
    let written = written(store, newest).await?;
    let loaded = loaded(store).await?;
    let mut last = checkpoint(store).await?;
    // Only when the checkpoint names another version: a write on every equal day would keep the age under 7 days for
    // ever. No version is no load: the first reload is due at once.
    if newest > 0 && loaded == written && last.is_none_or(|c| c.version != newest) {
        let found = Checkpoint {
            version: newest,
            at_ms: now_ms,
        };
        set_checkpoint(store, found).await?;
        last = Some(found);
    }
    let computed = compute(&registry(store).await?);
    let changes = diff(&loaded, &computed);
    let Some(since_ms) = changes.iter().map(|c| c.since_ms).min() else {
        return Ok(Daily::Equal);
    };
    let n = count(changes.len());
    if let Some(last) = last
        && !due(store, last, now_ms).await?
    {
        return Ok(Daily::Pending {
            changes: n,
            since_ms,
        });
    }
    // The reload loads the newest row of each address in `relay_canon`, also a row of a version whose reload failed.
    // So the new version holds the changes from the written map: they undo such a row when the registry no longer has
    // it. It holds the changes from the loaded map as well: a change that only a failed version holds is written
    // again, so every reload that changes a read has its own version.
    let mut rows = diff(&written, &computed);
    rows.extend(&changes);
    rows.sort_unstable_by_key(|c| c.relay);
    rows.dedup_by_key(|c| c.relay);
    Ok(Daily::Reloaded {
        version: reload(store, &rows, "daily", now_ms).await?,
        changes: n,
    })
}

/// Whether a reload is due at `now_ms` after the load `last`: trigger 1, `last` at least `RELOAD_AGE` old; or
/// trigger 4, an alias decision of the user after the time at which the loaded version was computed, so a decision
/// that the version does not hold takes effect at the next day pass, also when a step that found a load outside
/// `reload` wrote `last` after it.
async fn due(store: &Store, last: Checkpoint, now_ms: i64) -> Result<bool, Error> {
    let age = i64::try_from(RELOAD_AGE.as_millis()).unwrap_or(i64::MAX);
    if now_ms.saturating_sub(last.at_ms) >= age {
        return Ok(true);
    }
    let Some(decided) = newest_decision(store).await? else {
        return Ok(false);
    };
    Ok(decided > written_at(store, last.version).await?)
}

/// What an alias decision of the user did (docs/spec/census.md#life-cycle, the rows of `relay alias`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// The registry row of the address and its log row are written; `was` is its state before.
    Written { relay: RelayId, was: RelayState },
    /// Nothing is written: exit 2.
    Refused(Refusal),
    /// The registry has no relay of this URL, the address or the target: nothing is written, exit 4.
    NoRelay(RelayUrl),
}

impl Decision {
    /// The exit code of docs/spec/cli.md#exit-codes.
    pub fn exit_code(&self) -> u8 {
        match self {
            Decision::Written { .. } => 0,
            Decision::Refused(_) => 2,
            Decision::NoRelay(_) => 4,
        }
    }
}

/// Why an alias decision changes nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The target is the address itself.
    Same,
    /// The target is outside the scope of an alias: another host or port, and no scheme pair
    /// (docs/spec/census.md#scheme-pair).
    Scope,
    /// A `ws` target for the `wss` address of a scheme pair: in a pair the target is the `wss` address.
    Reversed,
    /// The target is an alias: no alias points to an alias when it is decided (docs/spec/census.md#alias-test).
    TargetAlias,
    /// The address is in a state that the decision does not leave: `alias` takes `active` or `dormant`, `unalias`
    /// takes `alias`.
    State(RelayState),
}

/// The refusal of `target` as the target of `address` outside the scope of an alias (docs/spec/census.md#scheme-pair):
/// both on one endpoint (scheme, host and port), or the address on `ws` port 80 and the target on `wss` port 443 of the
/// same host. `None`: inside it.
fn scope(address: &RelayUrl, target: &RelayUrl) -> Option<Refusal> {
    let pair = |ws: &RelayUrl, wss: &RelayUrl| {
        !ws.tls() && ws.port() == 80 && wss.tls() && wss.port() == 443 && ws.host() == wss.host()
    };
    let endpoint = address.tls() == target.tls()
        && address.port() == target.port()
        && address.host() == target.host();
    if endpoint || pair(address, target) {
        None
    } else if pair(target, address) {
        Some(Refusal::Reversed)
    } else {
        Some(Refusal::Scope)
    }
}

const DECIDE: &str = "write an alias decision of the user";

/// `relay alias <url> --of <target>` (docs/spec/census.md#life-cycle): an `active` or `dormant` relay becomes an alias
/// of `target`, a relay of the registry that is not an alias, inside the scope of an alias: `alias_of` the target,
/// `alias_method = operator`, `alias_at` and `state_at` the time, health `unknown`, and one log row with the reason
/// `operator`. The registry alone: the next daily step writes the map version (trigger 4). One transaction: the URL
/// lock of the address, then both rows locked in the order of their URLs and read again, then the time from `clock`,
/// so a target that another decision made an alias meanwhile is refused. A transaction whose answer was lost is not
/// sent again: its error is the answer (`pg::Again::Unless`).
pub async fn alias(
    co: &Coordination,
    url: &RelayUrl,
    target: &RelayUrl,
    clock: &dyn Clock,
) -> Result<Decision, Error> {
    co.run(Again::Unless, |mut c| async move {
        let decided = alias_tx(&mut c, url, target, clock).await;
        (c, decided)
    })
    .await
}

/// `relay alias <url> --none` (docs/spec/census.md#life-cycle): an alias becomes `active` with health `unknown`,
/// `alias_of` cleared and `recheck_at` the time, so the census gives it its first round as soon as possible, with one
/// log row with the reason `operator`. The row keeps `alias_method = operator` with `alias_at` the time: the latest
/// alias decision of the row is the user's, which the census leaves as it is (docs/spec/census.md#alias-retest) and
/// trigger 4 of the daily step reads. One transaction, as `alias`.
pub async fn unalias(
    co: &Coordination,
    url: &RelayUrl,
    clock: &dyn Clock,
) -> Result<Decision, Error> {
    co.run(Again::Unless, |mut c| async move {
        let decided = unalias_tx(&mut c, url, clock).await;
        (c, decided)
    })
    .await
}

async fn alias_tx(
    c: &mut Client,
    url: &RelayUrl,
    target: &RelayUrl,
    clock: &dyn Clock,
) -> Result<Decision, Error> {
    let tx = c.transaction().await.map_err(pg_error(DECIDE))?;
    rows::lock(&tx, url).await?;
    // One order of the two row locks, by URL: two decisions about one pair never wait for each other in a cycle.
    let (address, to) = if url <= target {
        let a = rows::relay_for_update(&tx, url).await?;
        (a, rows::relay_for_update(&tx, target).await?)
    } else {
        let t = rows::relay_for_update(&tx, target).await?;
        (rows::relay_for_update(&tx, url).await?, t)
    };
    let decided = match (address, to) {
        (None, _) => Decision::NoRelay(url.clone()),
        (_, None) => Decision::NoRelay(target.clone()),
        (Some(a), Some(t)) => {
            let refusal = if a.id == t.id {
                Some(Refusal::Same)
            } else if let Some(r) = scope(url, target) {
                Some(r)
            } else if !matches!(a.state, RelayState::Active | RelayState::Dormant) {
                Some(Refusal::State(a.state))
            } else if t.state == RelayState::Alias {
                Some(Refusal::TargetAlias)
            } else {
                None
            };
            match refusal {
                Some(r) => Decision::Refused(r),
                None => {
                    write(&tx, a.id, "alias", Some(t.id), time(clock), None).await?;
                    Decision::Written {
                        relay: relay_id(a.id),
                        was: a.state,
                    }
                }
            }
        }
    };
    tx.commit().await.map_err(pg_error(DECIDE))?;
    Ok(decided)
}

async fn unalias_tx(c: &mut Client, url: &RelayUrl, clock: &dyn Clock) -> Result<Decision, Error> {
    let tx = c.transaction().await.map_err(pg_error(DECIDE))?;
    rows::lock(&tx, url).await?;
    let decided = match rows::relay_for_update(&tx, url).await? {
        None => Decision::NoRelay(url.clone()),
        Some(a) if a.state != RelayState::Alias => Decision::Refused(Refusal::State(a.state)),
        Some(a) => {
            let now = time(clock);
            write(&tx, a.id, "active", None, now, Some(now)).await?;
            Decision::Written {
                relay: relay_id(a.id),
                was: a.state,
            }
        }
    };
    tx.commit().await.map_err(pg_error(DECIDE))?;
    Ok(decided)
}

/// Writes the decision of the user into the locked row `relay` and its log row with the reason `operator`, in one
/// statement: `state`, health `unknown`, `alias_of`, `alias_method = operator`, `alias_at` and `state_at` = `at`, and
/// `recheck_at` when given.
async fn write(
    c: &impl GenericClient,
    relay: i32,
    state: &str,
    alias_of: Option<i32>,
    at: SystemTime,
    recheck_at: Option<SystemTime>,
) -> Result<(), Error> {
    c.execute(
        "WITH changed AS ( \
           UPDATE relay SET state = $2, health = 'unknown', alias_of = $3, alias_method = 'operator', \
             alias_at = $4, state_at = $4, recheck_at = coalesce($5, recheck_at) \
           WHERE id = $1 RETURNING old.state AS from_state) \
         INSERT INTO relay_state_log (relay, at, from_state, to_state, health, alias_of, reason) \
         SELECT $1, $4, from_state, $2, 'unknown', $3, 'operator' FROM changed",
        &[&relay, &state, &alias_of, &at, &recheck_at],
    )
    .await
    .map_err(pg_error(DECIDE))?;
    Ok(())
}
