//! The addresses of an import (docs/spec/data.md#import, "Addresses"): an address that the registry does not know enters
//! as a relay with the starting state and the alias decision of the folder; a known one keeps its row.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::num::NonZeroU16;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::RelayState;
use bigbrotr_core::relay_state::IMPORTED;
use bigbrotr_core::url::{self, HIDDEN_PATH, RelayUrl};
use bigbrotr_store::pg::rows::registry::{self as rows, Brought};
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
    /// The placeholder relays of the folder itself: of the imports into its installation.
    placeholders: BTreeSet<String>,
    /// The canonical URL of each text of the folder that the URL rules take.
    canonical: HashMap<String, String>,
    /// The texts of the folder that the URL rules refuse.
    refused: HashSet<String>,
    pub(super) counts: Relays,
    pub(super) conflicts: Vec<Conflict>,
}

impl Address {
    /// An address that only the changes of a folder name.
    pub(super) fn of_url(url: String) -> Address {
        let network = url
            .split_once(':')
            .filter(|(start, _)| *start == PLACEHOLDER);
        Address {
            network: network.map_or(String::new(), |(network, _)| network.to_owned()),
            url,
            state: String::new(),
            alias_of: String::new(),
        }
    }
}

impl Found {
    /// The addresses of the folder, and those of them that the registry does not hold yet.
    pub(super) fn addresses(&self) -> (u64, u64) {
        let Relays {
            new,
            known,
            refused,
            replaced,
        } = self.counts;
        let placeholders = super::count(self.placeholders.len());
        (
            new + known + refused + replaced + placeholders,
            super::count(self.new.len()),
        )
    }
}

fn is_alias(address: &Address) -> bool {
    address.state == "alias"
        && !address.alias_of.is_empty()
        && !address.alias_of.ends_with(HIDDEN_PATH)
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
        // Its folder left the path out, so no relay answers here, and two of one host would be one.
        if address.url.ends_with(HIDDEN_PATH) {
            found.counts.replaced += 1;
            continue;
        }
        if address.network == PLACEHOLDER {
            match placeholder(&address.url) {
                Some(url) => _ = found.placeholders.insert(url),
                None => {
                    found.counts.refused += 1;
                    found.refused.insert(address.url);
                }
            }
            continue;
        }
        let Ok(url) = url::canonical(&address.url) else {
            found.counts.refused += 1;
            found.refused.insert(address.url);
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
            "SELECT url, state, discovered_source FROM relay_url WHERE url = ANY($1)",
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

/// The new addresses of one transaction: about a second of work, so a stop loses no more, and no writer of one of
/// these URLs waits longer.
const GROUP: usize = 500;

/// The URLs of a folder in the registry.
pub(super) struct Entered {
    ids: HashMap<String, RelayId>,
    refused: HashSet<String>,
}

impl Entered {
    /// The registry id of a URL as the folder writes it; `Err`: the reason why it has none.
    pub(super) fn id(&self, url: &str) -> Result<RelayId, &'static str> {
        match self.ids.get(url) {
            Some(id) => Ok(*id),
            None if self.refused.contains(url) => Err("refused_url"),
            None => Err("unlisted_url"),
        }
    }

    pub(super) fn relays(&self) -> impl Iterator<Item = RelayId> {
        self.ids.values().copied()
    }
}

/// Writes the new addresses of `found`, `active` when `open` holds the URL as the folder writes it, else `dormant`, in
/// groups, each whole or not there: a run that goes on finds those that are there. `entered` hears their number after
/// each group. Gives the registry id of each URL of the folder.
pub(super) async fn enter(
    pg: &mut Client,
    run: NonZeroU16,
    found: &Found,
    open: &HashSet<String>,
    now_ms: i64,
    entered: &mut dyn FnMut(usize),
) -> Result<Entered, Error> {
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
    let mut done = 0;
    for group in others.chunks(GROUP) {
        let brought = group.iter().map(|(url, address)| Brought {
            url,
            state: start(address),
            alias_of: None,
        });
        write(pg, run, &brought.collect::<Vec<_>>(), now).await?;
        done += group.len();
        entered(done);
    }
    for group in aliases.chunks(GROUP) {
        let target = |of: &Address| url::canonical(&of.alias_of).ok();
        let targets: Vec<Option<RelayUrl>> = group.iter().map(|(_, a)| target(a)).collect();
        let ids = ids_of(pg, targets.iter().flatten().map(RelayUrl::as_str)).await?;
        let brought = group.iter().zip(&targets).map(|((url, address), target)| {
            let target = target.as_ref().filter(|target| *target != url);
            let alias_of = target.and_then(|target| ids.get(target.as_str()).copied());
            Brought {
                url,
                state: alias_of.map_or(start(address), |_| RelayState::Alias),
                alias_of,
            }
        });
        write(pg, run, &brought.collect::<Vec<_>>(), now).await?;
        done += group.len();
        entered(done);
    }
    let mut ids = HashMap::new();
    for url in &found.placeholders {
        ids.insert(url.clone(), enter_placeholder(pg, run, url, now_ms).await?);
    }
    let relays = ids_of(pg, found.canonical.values().map(String::as_str)).await?;
    for (text, canonical) in &found.canonical {
        if let Some(id) = relays.get(canonical) {
            ids.insert(text.clone(), relay_id(*id));
        }
    }
    Ok(Entered {
        ids,
        refused: found.refused.clone(),
    })
}

/// The registry ids of the relays of `urls`, by their URL.
async fn ids_of<'u>(
    pg: &Client,
    urls: impl Iterator<Item = &'u str>,
) -> Result<HashMap<String, i32>, Error> {
    let urls: Vec<&str> = urls.collect();
    let relays = pg
        .query(
            "SELECT url, id FROM relay_url WHERE url = ANY($1) AND id >= 0",
            &[&urls],
        )
        .await
        .map_err(pg_failed("read the registry ids of an import"))?;
    Ok(relays.iter().map(|r| (r.get(0), r.get(1))).collect())
}

/// Writes new addresses under their URL locks (docs/spec/census.md#registry-writes), so no other writer of a URL makes a
/// second row or a candidate of it. A URL that has a relay by now keeps it.
async fn write(
    pg: &mut Client,
    run: NonZeroU16,
    new: &[Brought<'_>],
    now: SystemTime,
) -> Result<(), Error> {
    let at = "enter the addresses of an import";
    let tx = pg.transaction().await.map_err(pg_failed(at))?;
    let urls: Vec<&str> = new.iter().map(|r| r.url.as_str()).collect();
    rows::lock_all(&tx, &urls).await?;
    rows::insert_brought(&tx, new, now, &source_of(run)).await?;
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
        "INSERT INTO relay_url (url, norm_version, network, state, state_at, discovered_at, discovered_source) \
         VALUES ($1, 1, 'import', 'dormant', $2, $2, $3) ON CONFLICT (url) DO NOTHING",
        &[&url, &time(now_ms), &source_of(run)],
    )
    .await
    .map_err(pg_failed(at))?;
    let row = pg
        .query_one("SELECT id FROM relay_url WHERE url = $1", &[&url])
        .await
        .map_err(pg_failed(at))?;
    Ok(relay_id(row.get(0)))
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
            "SELECT EXISTS (SELECT 1 FROM relay_url WHERE discovered_source = $1 AND state = 'alias')",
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
    format!("{IMPORTED}{run}")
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
