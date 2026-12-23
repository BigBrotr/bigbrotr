//! The addresses of an import (docs/spec/data.md#import, "Addresses"): an address that the registry does not know enters
//! as a relay with the starting state and the alias decision of the folder; a known one keeps its row.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::num::NonZeroU16;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::RelayState;
use bigbrotr_core::url::{self, RelayUrl};
use bigbrotr_store::pg::rows::registry::{self as rows, Discovery};
use bigbrotr_store::{Store, canon};
use tokio_postgres::Client;

use super::report::{Conflict, Relays};
use crate::Error;
use crate::stats::run::pg_failed;

/// The network of a placeholder relay, and the start of its URL.
const PLACEHOLDER: &str = "import";

/// An address as the relays file of a folder has it.
#[derive(Clone, Debug, PartialEq, Eq, clickhouse::Row, serde::Deserialize)]
pub(super) struct Address {
    pub(super) url: String,
    pub(super) network: String,
    /// A word of `RelayState`; empty when the folder has none.
    pub(super) state: String,
    /// Empty: none.
    pub(super) alias_of: String,
}

/// The addresses of a folder against the registry, before the first write.
#[derive(Debug, Default)]
pub(super) struct Found {
    /// The new addresses, each once, with the row that names it first.
    new: Vec<(RelayUrl, Address)>,
    /// The placeholder relays of the imports of the source.
    placeholders: BTreeSet<String>,
    /// The canonical URL of each text of the folder that the URL rules take.
    canonical: HashMap<String, String>,
    pub(super) counts: Relays,
    pub(super) conflicts: Vec<Conflict>,
}

impl Found {
    /// Whether the folder itself has sightings on the placeholder relay `url`: of an import into its installation.
    pub(super) fn names(&self, url: &str) -> bool {
        self.placeholders.contains(url)
    }
}

fn is_alias(address: &Address) -> bool {
    address.state == "alias" && !address.alias_of.is_empty()
}

/// Reads the registry for `addresses`. `run` is the run that goes on: an address that it wrote counts as new.
pub(super) async fn find(
    pg: &Client,
    addresses: Vec<Address>,
    run: Option<NonZeroU16>,
) -> Result<Found, Error> {
    let mut found = Found::default();
    let mut urls: BTreeMap<String, (RelayUrl, Address)> = BTreeMap::new();
    for address in addresses {
        if address.network == PLACEHOLDER {
            match placeholder(&address.url) {
                Some(url) => _ = found.placeholders.insert(url),
                None => found.counts.refused += 1,
            }
            continue;
        }
        let Ok(url) = url::canonical(&address.url) else {
            found.counts.refused += 1;
            continue;
        };
        let canonical = url.as_str().to_owned();
        found
            .canonical
            .insert(address.url.clone(), canonical.clone());
        urls.entry(canonical).or_insert((url, address));
    }
    let names: Vec<&str> = urls.keys().map(String::as_str).collect();
    let known = pg
        .query(
            "SELECT url, state, discovered_source FROM relay WHERE url = ANY($1)",
            &[&names],
        )
        .await
        .map_err(pg_failed("read the registry for an import"))?;
    let mine = run.map(source_of);
    let mut here: HashMap<String, (String, String)> = known
        .iter()
        .map(|r| (r.get(0), (r.get(1), r.get(2))))
        .collect();
    for (canonical, (url, address)) in urls {
        match here.remove(&canonical) {
            None => {
                found.counts.new += 1;
                found.new.push((url, address));
            }
            Some((_, source)) if Some(&source) == mine.as_ref() => found.counts.new += 1,
            Some((state, _)) => {
                found.counts.known += 1;
                if !address.state.is_empty() && address.state != state {
                    found.conflicts.push(Conflict {
                        url: canonical,
                        state_here: state,
                        state_folder: address.state,
                    });
                }
            }
        }
    }
    Ok(found)
}

/// Writes the new addresses of `found`, `active` when `open` holds the URL as the folder writes it, else `dormant`,
/// and gives the registry id of each URL of the folder.
pub(super) async fn enter(
    pg: &mut Client,
    run: NonZeroU16,
    found: &Found,
    open: &HashSet<String>,
    now_ms: i64,
) -> Result<HashMap<String, RelayId>, Error> {
    let now = time(now_ms);
    let start = |a: &Address| {
        if open.contains(&a.url) {
            RelayState::Active
        } else {
            RelayState::Dormant
        }
    };
    // The target of an alias first: it can be new too.
    let (aliases, others): (Vec<_>, Vec<_>) = found.new.iter().partition(|(_, a)| is_alias(a));
    for (url, address) in others {
        write(pg, run, url, start(address), None, now).await?;
    }
    for (url, address) in aliases {
        let target = match url::canonical(&address.alias_of) {
            Ok(target) if target != *url => rows::relay_of(pg, &target).await?.map(|(id, _)| id),
            _ => None,
        };
        let state = target.map_or(start(address), |_| RelayState::Alias);
        write(pg, run, url, state, target, now).await?;
    }
    let mut ids = HashMap::new();
    for url in &found.placeholders {
        ids.insert(url.clone(), enter_placeholder(pg, run, url, now_ms).await?);
    }
    let names: Vec<&str> = found.canonical.values().map(String::as_str).collect();
    let relays = pg
        .query(
            "SELECT url, id FROM relay WHERE url = ANY($1) AND id >= 0",
            &[&names],
        )
        .await
        .map_err(pg_failed("read the registry ids of an import"))?;
    let relays: HashMap<String, RelayId> = relays
        .iter()
        .map(|r| (r.get(0), relay_id(r.get(1))))
        .collect();
    for (text, canonical) in &found.canonical {
        if let Some(id) = relays.get(canonical) {
            ids.insert(text.clone(), *id);
        }
    }
    Ok(ids)
}

/// Writes a new address under its URL lock (docs/spec/census.md#registry-writes), so no other writer of the URL makes a
/// second row or a candidate of it. A URL that has a relay by now keeps it.
async fn write(
    pg: &mut Client,
    run: NonZeroU16,
    url: &RelayUrl,
    state: RelayState,
    alias_of: Option<i32>,
    now: SystemTime,
) -> Result<(), Error> {
    let at = "enter an address of an import";
    let tx = pg.transaction().await.map_err(pg_failed(at))?;
    rows::lock(&tx, url).await?;
    if rows::relay_of(&tx, url).await?.is_none() {
        let candidate = rows::take_candidate(&tx, url).await?;
        let discovery = Discovery {
            at: now,
            source: source_of(run),
            from: None,
            last_mentioned_at: candidate.and_then(|c| c.last_mentioned_at),
        };
        let host = rows::host(&tx, url).await?;
        if let Some(id) = rows::insert_relay(&tx, url, host, state, now, &discovery).await? {
            tx.execute(
                "WITH decided AS (UPDATE relay SET alias_of = $2, alias_method = 'import', alias_at = $3 \
                   WHERE id = $1 AND $2::integer IS NOT NULL) \
                 INSERT INTO relay_state_log (relay, at, to_state, health, alias_of, reason) \
                 SELECT id, $3, state, health, $2, $4 FROM relay WHERE id = $1",
                &[&id, &alias_of, &now, &source_of(run)],
            )
            .await
            .map_err(pg_failed(at))?;
        }
    }
    tx.commit().await.map_err(pg_failed(at))
}

/// The registry id of the placeholder relay `url` (docs/spec/data.md#import, "The pseudo relay"), entered when it is
/// new. It has no host and is `dormant` for good: no role connects it, and no judgement reads it.
pub(super) async fn enter_placeholder(
    pg: &Client,
    run: NonZeroU16,
    url: &str,
    now_ms: i64,
) -> Result<RelayId, Error> {
    let at = "enter the placeholder relay of an import";
    pg.execute(
        "INSERT INTO relay (url, norm_version, network, state, state_at, discovered_at, discovered_source) \
         VALUES ($1, 1, 'import', 'dormant', $2, $2, $3) ON CONFLICT (url) DO NOTHING",
        &[&url, &time(now_ms), &source_of(run)],
    )
    .await
    .map_err(pg_failed(at))?;
    let row = pg
        .query_one("SELECT id FROM relay WHERE url = $1", &[&url])
        .await
        .map_err(pg_failed(at))?;
    Ok(relay_id(row.get(0)))
}

/// The registry id of the placeholder relay `url`; `None` when no import entered it.
pub(super) async fn placeholder_id(pg: &Client, url: &str) -> Result<Option<RelayId>, Error> {
    let row = pg
        .query_opt("SELECT id FROM relay WHERE url = $1", &[&url])
        .await
        .map_err(pg_failed("read the placeholder relay of an import"))?;
    Ok(row.map(|row| relay_id(row.get(0))))
}

/// `url` when it is the URL of a placeholder relay.
fn placeholder(url: &str) -> Option<String> {
    let (network, name) = url.split_once(':')?;
    (network == PLACEHOLDER && is_name(name)).then(|| url.to_owned())
}

/// The URL of the placeholder relay of the source `name`.
pub(super) fn placeholder_of(name: &str) -> String {
    format!("{PLACEHOLDER}:{name}")
}

/// Whether `name` can name a source: it is in a registry URL, in the `imports` row and in each text that says where a
/// row came from.
pub(super) fn is_name(name: &str) -> bool {
    let word = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    (1..=64).contains(&name.len())
        && name.bytes().next().is_some_and(word)
        && name.bytes().all(|b| word(b) || b"._-".contains(&b))
}

/// Loads the relay map again when `run` brought aliases that changed it (docs/spec/data.md#canonical); gives whether it
/// brought any.
pub(super) async fn reload(
    store: &Store,
    pg: &Client,
    run: NonZeroU16,
    now_ms: i64,
) -> Result<bool, Error> {
    let brought: bool = pg
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM relay WHERE discovered_source = $1 AND state = 'alias')",
            &[&source_of(run)],
        )
        .await
        .map_err(pg_failed("read the aliases of an import"))?
        .get(0);
    if brought {
        let registry = canon::registry(store).await?;
        let changes = canon::diff(&canon::loaded(store).await?, &canon::compute(&registry));
        canon::reload(store, &changes, &source_of(run), now_ms).await?;
    }
    Ok(brought)
}

/// `relay.discovered_source` of the addresses of `run`, and the reason of their first log row.
fn source_of(run: NonZeroU16) -> String {
    format!("import:{run}")
}

fn relay_id(id: i32) -> RelayId {
    RelayId(u32::try_from(id).unwrap_or(0))
}

fn time(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::{is_name, placeholder};

    // Property: a name of a source is 1 to 64 lower-case letters, digits, `.`, `_` and `-`, and starts with a letter or
    // a digit; so it is a file name, and part of a URL, as it stands. Source of truth: docs/spec/cli.md#import.
    #[test]
    fn a_name_of_a_source() {
        let longest = "a".repeat(64);
        for name in ["a", "0", "archive-2024", "v0l_2026.03", longest.as_str()] {
            assert!(is_name(name), "{name}");
            assert_eq!(
                placeholder(&format!("import:{name}")),
                Some(format!("import:{name}"))
            );
        }
        let long = "a".repeat(65);
        for name in [
            "",
            "A",
            "-a",
            ".a",
            "../a",
            "a/b",
            "a b",
            "a:b",
            "é",
            "a\n",
            long.as_str(),
        ] {
            assert!(!is_name(name), "{name:?}");
            assert_eq!(placeholder(&format!("import:{name}")), None);
        }
        assert_eq!(placeholder("wss://a.example"), None);
    }
}
