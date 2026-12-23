//! What `config check` compares a valid file with: the registry of relays, the months of the record and the memory of
//! this machine (docs/spec/config.md#config-check).

use std::collections::HashMap;
use std::path::Path;
use std::time::SystemTime;

use bigbrotr_core::doc::KeepNext;
use bigbrotr_core::nip19::{Input, decode};
use bigbrotr_core::sign::RANK_ALGORITHM;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::{Kind, Level, PubKey, RelayId};
use bigbrotr_jobs::io::keep::{self, Limit, NEWEST};
use bigbrotr_jobs::stats::run::Job;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::ops::text_index;
use bigbrotr_store::pg::{Registered, State};
use bigbrotr_store::rank::LastRuns;
use bigbrotr_store::{Store, disk};

use crate::config::{Checked, Config, DiskFreeMin, Finding, IndexRow, Relays, size};
use crate::doc::{KeepPlan, RankPlan, RankPublishPlan, SearchPlan, SearchSource};
use crate::init::answers::shown;
use crate::key::{identity, npub_text, secret_mode};
use crate::login::{self, User};
use crate::render::form::{disk_size, gb, gb1, thousands};

/// What the engines say to a valid file.
pub(crate) struct Around {
    /// The number of relays that collect reads by the registry; `None`: it was not read.
    pub(crate) relays: Option<u64>,
    /// `None`: `keep` is `"off"`, or the file has an error.
    pub(crate) keep: Option<KeepPlan>,
    /// `None`: there is no seed, or the file has an error.
    pub(crate) rank: Option<RankPlan>,
    /// The cost of the text index by the text of the archive; `None`: search is off, or no text was read.
    pub(crate) search: Option<SearchPlan>,
}

/// The bytes of one assertion with its nine tags (docs/spec/nip85.md#signing, measured).
const ASSERTION: u64 = 604;

/// Compares the file with the engines that `env` names and with the machine whose `/proc` and `/sys` are under `root`.
/// An engine that `env` does not name is not asked.
pub(crate) fn compare(
    checked: &mut Checked,
    env: impl Fn(&str) -> Option<String>,
    root: &Path,
) -> Around {
    let postgres = login::postgres(&env).map_err(|refused| refused.to_string());
    let relays = match &postgres {
        Ok(url) => url.as_deref().and_then(|url| relays(checked, url)),
        Err(why) => registry_not_read(checked, why),
    };
    // The disk and the parts of the record are in system tables that `reader` has no grant for.
    let clickhouse = login::clickhouse(User::Admin, &env).map_err(|refused| refused.to_string());
    let urls = clickhouse.and_then(|clickhouse| Ok(clickhouse.zip(postgres?)));
    let keep = keep(checked, urls.clone());
    let search = search(checked, urls.clone());
    let rank = rank(checked, urls, env);
    memory(checked, root);
    Around {
        relays,
        keep,
        rank,
        search,
    }
}

/// The cost of the text index by the text of the archive in the engines at `urls`, ClickHouse then PostgreSQL, and a
/// warning when `memory` is below the one that holds the index, by the archive or, before it has text, by the seed list.
fn search(
    checked: &mut Checked,
    urls: Result<Option<(String, String)>, String>,
) -> Option<SearchPlan> {
    let (config, derived) = checked.valid.as_ref()?;
    let estimate = derived.text.as_ref()?.as_ref().ok().copied();
    let kinds = config.search.kinds.runs();
    let is_stored = |k: Kind| config.kinds.level(k.0) == Level::Full;
    let memory = derived.memory;
    let stored = urls.transpose().map(|urls| {
        let (clickhouse, postgres) = urls?;
        read(async {
            let store = Store::connect(&clickhouse, &postgres).await;
            let stored = async { text_index::content(&store?, &kinds, is_stored).await };
            stored.await.map_err(|e| crate::store_problem(&e).title)
        })
    });
    let content = match stored {
        Some(Ok(content)) => content,
        Some(Err(why)) => {
            checked.notes.push(format!(
                "the text of the record is not read: {why}; the cost of the text index is that of the seed list"
            ));
            None
        }
        None => None,
    };
    let plan =
        content.map(|c| SearchPlan::of(SearchSource::Archive, c.compressed, None, c.largest));
    let largest = content.map(|c| c.largest).or(estimate.map(|t| t.largest));
    if let Some(row) = largest.map(IndexRow::of)
        && row.memory > memory
    {
        let message = format!(
            "the text index of the search can take {} GB of memory for {} of text in one part of events ({}), and \
             memory = \"{}\" may not hold it: the index then stops by itself, and collection goes on. Write memory = \
             \"{}\", or enabled = false in [search]",
            gb(row.index),
            disk_size(largest.unwrap_or_default()),
            if content.is_some() {
                "the archive"
            } else {
                "estimate"
            },
            size::text(memory),
            size::text(row.memory),
        );
        warn(checked, "resources.memory", "search-memory", message);
    }
    plan
}

/// The number of relays that collect reads by the registry of `postgres_url`: the active ones in `networks`, and of a
/// list those that are active or new. Each listed relay in another state is a warning. `None`: the file has an error,
/// or the registry was not read, which is a note.
fn relays(checked: &mut Checked, postgres_url: &str) -> Option<u64> {
    let (config, _) = checked.valid.as_ref()?;
    let read = read(async {
        let coordination = Coordination::connect(postgres_url).await;
        let relays = async { coordination?.relays().await };
        relays.await.map_err(|e| crate::store_problem(&e).title)
    });
    let registry = match read {
        Ok(registry) => registry,
        Err(why) => return registry_not_read(checked, &why),
    };
    let (count, warnings) = read_by(config, &registry);
    for message in warnings {
        warn(checked, "collect.relays", "relay-state", message);
    }
    Some(count)
}

fn read_by(config: &Config, registry: &[Registered]) -> (u64, Vec<String>) {
    let read = |url: &RelayUrl| config.networks.contains(&url.network());
    let mut warnings = Vec::new();
    let count = match &config.relays {
        Relays::Discovered => {
            let active = registry.iter().filter(|r| r.state == State::Active);
            active
                .filter_map(|r| canonical(&r.url).ok())
                .filter(read)
                .count()
        }
        Relays::Listed(list) => {
            let states: HashMap<&str, State> =
                registry.iter().map(|r| (r.url.as_str(), r.state)).collect();
            let listed = list.iter().filter(|u| read(u));
            listed
                .filter(|url| {
                    let what = match states.get(url.as_str()) {
                        None | Some(State::Active) => return true,
                        Some(State::Blocked) => "blocked",
                        Some(State::Dormant) => "dormant",
                        Some(State::Alias) => "an alias of another relay",
                    };
                    warnings.push(format!(
                        "{} is {what} in the registry, so collect does not read it",
                        shown(url)
                    ));
                    false
                })
                .count()
        }
    };
    (u64::try_from(count).unwrap_or(u64::MAX), warnings)
}

fn registry_not_read(checked: &mut Checked, why: &str) -> Option<u64> {
    checked.notes.push(format!(
        "the registry is not read: {why}; the relays are those of the seed list"
    ));
    None
}

fn read<T>(from: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?
        .block_on(from)
}

/// What `keep` takes from the record of the engines at `urls`, ClickHouse then PostgreSQL, or why they cannot be read.
/// `None`: it is `"off"`, or the file has an error. A record that was not read is a note.
fn keep(checked: &mut Checked, urls: Result<Option<(String, String)>, String>) -> Option<KeepPlan> {
    let (config, derived) = checked.valid.as_ref()?;
    if config.keep.limit == Limit::Off {
        return None;
    }
    let steady = match (config.disk_free_min, &derived.estimate) {
        (DiskFreeMin::Percent(_), _) | (_, Err(_)) => None,
        (_, Ok(estimate)) => estimate.disk.as_ref().map(|disk| disk.guard),
    };
    let of_record = urls.transpose().map(|urls| {
        let (clickhouse, postgres) = urls?;
        read(async {
            let store = Store::connect(&clickhouse, &postgres).await;
            let store = store.map_err(|e| crate::store_problem(&e).title)?;
            let disk_free_min = config.disk_free_min.of_store();
            let job = Job {
                store: &store,
                postgres_url: &postgres,
                disk_free_min,
            };
            let plan = keep::plan(job, &config.keep, SystemTime::now()).await;
            let plan = plan.map_err(|e| match e {
                bigbrotr_jobs::Error::Store(e) => crate::store_problem(&e).title,
                other => other.to_string(),
            })?;
            let of_disk =
                async { Ok((disk::volume(&store).await?, disk::partitions(&store).await?)) };
            let (volume, partitions) = of_disk
                .await
                .map_err(|e: bigbrotr_store::Error| crate::store_problem(&e).title)?;
            Ok((plan, volume, partitions))
        })
    });
    let mut doc = KeepPlan {
        written: config.keep.written.clone(),
        history_guard_bytes: steady,
        ..KeepPlan::default()
    };
    let (plan, volume, partitions) = match of_record {
        Some(Ok(record)) => record,
        Some(Err(why)) => {
            checked.notes.push(format!(
                "the record is not read: {why}; the months that keep removes are not known here"
            ));
            return Some(doc);
        }
        None => return Some(doc),
    };
    doc.read = true;
    doc.first_kept = plan.first_kept.map(|month| month.to_string());
    doc.next = plan.next.map(|next| KeepNext {
        month: next.month.to_string(),
        at_ms: next.at_ms,
        keep: doc.written.clone(),
    });
    doc.above_bytes = plan.above;
    doc.waiting_bytes = plan.waiting;
    doc.newest_bytes = plan.newest_bytes;
    if let Limit::Size(size) = config.keep.limit {
        let data: u64 = partitions.iter().map(|p| p.bytes).sum();
        let guard = steady.unwrap_or_else(|| {
            let min = config.disk_free_min.of_store().value(volume, &partitions);
            disk::thresholds(min).history
        });
        doc.free_at_size_bytes = Some(volume.free.saturating_add(data).saturating_sub(size));
        doc.history_guard_bytes = Some(guard);
    }
    for message in doc.warnings() {
        warn(checked, "collect.keep", "keep-size", message);
    }
    Some(doc)
}

impl KeepPlan {
    /// A size that frees no more, or that stops history before it removes a month.
    fn warnings(&self) -> Vec<String> {
        let keep = format!("keep = \"{}\"", self.written);
        let mut said = Vec::new();
        if let Some(newest) = self.newest_bytes {
            said.push(format!(
                "{keep} is below the {NEWEST} newest months, which take {} and are never removed: no month goes; write \
                 a larger size or \"off\"",
                disk_size(newest)
            ));
        } else if let Some(above) = self.above_bytes {
            said.push(format!(
                "the data stays {} above {keep} once every month that goes is gone (estimate): write a larger size, \
                 use a larger disk, or remove every month before one with bigbrotr prune --before <month>",
                disk_size(above)
            ));
        }
        if let (Some(free), Some(guard)) = (self.free_at_size_bytes, self.history_guard_bytes)
            && free < guard
        {
            said.push(format!(
                "when the data reaches {keep}, {} of the disk is free, and history stops at {} (estimate): write a \
                 smaller size",
                disk_size(free),
                disk_size(guard)
            ));
        }
        said
    }
}

/// What the ranking and its NIP-85 publication do with the seeds of the file, by the runs of the engines at `urls`,
/// ClickHouse then PostgreSQL (docs/spec/nip85.md#enable). Runs that were not read are a note.
fn rank(
    checked: &mut Checked,
    urls: Result<Option<(String, String)>, String>,
    env: impl Fn(&str) -> Option<String>,
) -> Option<RankPlan> {
    let (config, derived) = checked.valid.as_ref()?;
    let rank = &config.rank;
    let view = rank.view()?;
    let publish = &rank.publish;
    let of_engines = urls.transpose().map(|urls| {
        let (clickhouse, postgres) = urls?;
        read(async {
            let store = Store::connect(&clickhouse, &postgres).await;
            let of_store = async {
                let store = store?;
                let owners = owners(&store, &publish.relays).await?;
                Ok((store.last_rank_runs().await?, owners))
            };
            let title = |e: bigbrotr_store::Error| crate::store_problem(&e).title;
            of_store.await.map_err(title)
        })
    });
    let (runs, owners, unread) = match of_engines {
        Some(Ok((runs, owners))) => (Some(runs), owners, None),
        Some(Err(why)) => (None, HashMap::new(), Some(why)),
        None => (None, HashMap::new(), None),
    };
    let last = runs.as_ref().and_then(|runs| runs.converged.as_ref());
    let floor = last.map(|run| u64::from(run.floor));
    let mut warnings = Vec::new();
    let publish = match checked.service_key {
        Some(service) if publish.enabled => {
            let new = runs.as_ref().and_then(|runs| new_key(runs, view, service));
            if let Some((why, Some(old))) = &new {
                let message = format!(
                    "the service key of the ranking is new, {}: {why}. A reader that names the old key {} in its kind \
                     10040 has to change it",
                    npub_text(service),
                    npub_text(*old)
                );
                warnings.push(("rank.seeds", "service-key", message));
            }
            let own = [identity(&env), contact_key(config)];
            for (i, relay) in publish.relays.iter().enumerate() {
                let owner = owners.get(relay);
                if owner.is_some_and(|owner| own.contains(&Some(*owner))) {
                    continue;
                }
                let why = match owner {
                    Some(_) => {
                        "is not your own relay (its NIP-11 pubkey is not the identity key or [identity] contact)"
                    }
                    None => "is not known as your own relay (no NIP-11 pubkey of it was read)",
                };
                let first = match last {
                    Some(run) => format!(
                        "the floor set of run {} is {} events",
                        run.run,
                        thousands(u64::from(run.floor))
                    ),
                    None => "the first push is an event for each key of the floor set".to_owned(),
                };
                let message = format!(
                    "[rank.publish] relays[{i}] = \"{}\" {why}: {first}; ask its operator first",
                    shown(relay)
                );
                warnings.push(("rank.publish.relays", "not-own-relay", message));
            }
            let pushed = floor.filter(|_| !publish.relays.is_empty());
            Some(RankPublishPlan {
                secret_mode: secret_mode(&env),
                service_key: npub_text(service),
                service_key_new: new.map(|(why, _)| why),
                relays: publish.relays.iter().map(shown).collect(),
                first_push_events: pushed,
                first_push_bytes: pushed.map(|events| events * ASSERTION),
            })
        }
        _ => None,
    };
    let plan = RankPlan {
        seeds: u64::try_from(rank.seeds.len()).unwrap_or(u64::MAX),
        seeds_sha256: view.iter().map(|b| format!("{b:02x}")).collect(),
        algorithm: RANK_ALGORITHM,
        bound_bytes: derived.split.maintain - crate::config::MAINTAIN,
        last_run: last.map(|run| run.run),
        floor,
        publish,
    };
    for (key, rule, message) in warnings {
        warn(checked, key, rule, message);
    }
    if let Some(why) = unread {
        checked.notes.push(format!(
            "the runs of the ranking are not read: {why}; whether the service key is new is not known here"
        ));
    }
    Some(plan)
}

/// Why `service`, the service key of `view`, is not the one of the newest run that has one, and that one; `None` when it
/// is the same.
fn new_key(runs: &LastRuns, view: [u8; 32], service: PubKey) -> Option<(String, Option<PubKey>)> {
    let Some(run) = &runs.published else {
        return Some(("no run has one yet".to_owned(), None));
    };
    let old = run.service_key;
    let what = if old == service {
        return None;
    } else if run.seeds_hash != view {
        "the seeds differ"
    } else if run.algorithm != RANK_ALGORITHM {
        "the algorithm differs"
    } else {
        "nip85_key differs"
    };
    Some((format!("{what} from run {}", run.run), Some(old)))
}

/// The NIP-11 `pubkey` of each of `relays`, as the census last read it; a relay with none is not here.
async fn owners(
    store: &Store,
    relays: &[RelayUrl],
) -> Result<HashMap<RelayUrl, PubKey>, bigbrotr_store::Error> {
    if relays.is_empty() {
        return Ok(HashMap::new());
    }
    let registry = store.relays().await?;
    let listed: HashMap<RelayId, (&RelayUrl, u32)> = registry
        .iter()
        .filter_map(|r| Some((r.id, (relays.iter().find(|u| u.as_str() == r.url)?, r.host))))
        .collect();
    let keys: Vec<(RelayId, u32)> = listed.iter().map(|(id, (_, host))| (*id, *host)).collect();
    let facts = store.nip11_facts(&keys).await?;
    let owner = |facts: &str| {
        let facts: serde_json::Value = serde_json::from_str(facts).ok()?;
        match decode(facts.get("pubkey")?.as_str()?) {
            Ok(Input::Hex(id)) => Some(PubKey(id.0)),
            _ => None,
        }
    };
    Ok(facts
        .iter()
        .filter_map(|(relay, facts)| Some((listed.get(relay)?.0.clone(), owner(facts)?)))
        .collect())
}

/// The key of a `nostr:npub1…` contact.
fn contact_key(config: &Config) -> Option<PubKey> {
    match decode(config.identity.contact.as_deref()?.strip_prefix("nostr:")?) {
        Ok(Input::Author(key)) => Some(key),
        _ => None,
    }
}

/// Warns when `memory` is above what the machine whose `/proc` and `/sys` are under `root` has available.
fn memory(checked: &mut Checked, root: &Path) {
    let Some((_, derived)) = &checked.valid else {
        return;
    };
    let memory = derived.memory;
    match crate::machine::memory(root) {
        None => checked.notes.push(
            "the memory of this machine is not known: /proc/meminfo cannot be read".to_owned(),
        ),
        Some(host) if memory > host.available => {
            let message = format!(
                "memory = \"{}\" is above the {} GB of RAM available here (the smaller of MemAvailable and the \
                 container limit; an installation that runs here uses a part of it)",
                crate::config::size::text(memory),
                gb1(host.available)
            );
            warn(checked, "resources.memory", "available-memory", message);
        }
        Some(_) => {}
    }
}

/// A warning at the line of `key`, when the file has one.
fn warn(checked: &mut Checked, key: &str, rule: &str, message: String) {
    let setting = checked.values.iter().find(|v| v.key == key && v.set);
    let line = setting.and_then(|v| v.origin.rsplit_once(':')?.1.parse().ok());
    checked.warnings.push(Finding {
        key: key.to_owned(),
        line,
        column: line.map(|_| 1),
        rule: rule.to_owned(),
        message,
    });
}
