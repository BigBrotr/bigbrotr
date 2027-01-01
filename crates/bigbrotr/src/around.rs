//! What `config check` compares a valid file with: the registry of relays, the months of the record and the memory of
//! this machine (docs/spec/config.md#config-check).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use bigbrotr_census::places::gives_places;
use bigbrotr_core::doc::KeepNext;
use bigbrotr_core::nip19::{Input, decode};
use bigbrotr_core::sign::RANK_ALGORITHM;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::{Kind, Level, PubKey, RelayId, clock};
use bigbrotr_jobs::io::keep::{self, Limit, NEWEST};
use bigbrotr_jobs::stats::run::Job;
use bigbrotr_serve::settings::Surface;
use bigbrotr_store::Store;
use bigbrotr_store::applied::{Applied, Installed};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::disk::{self, PartitionSize, Volume};
use bigbrotr_store::ops::prune::{self, Action, KindList, Poorer};
use bigbrotr_store::ops::{large, text_index};
use bigbrotr_store::partition::{self, OF_STANDING};
use bigbrotr_store::pg::rows::relay_status::NoLive;
use bigbrotr_store::pg::{Registered, State};
use bigbrotr_store::rank::LastRuns;

use crate::collect::reach::{PROXY_WAIT, of_tor, waiting};
use crate::config::edit::{Change, Lowered, Stored, changes, indexed};
use crate::config::seeds::LARGE;
use crate::config::{
    Checked, Config, DiskFreeMin, Finding, IndexRow, OF_THE_RELAYS, Relays, connections_short,
    kinds, live_above_the_cap, size, sized_value, whole_gb,
};
use crate::doc::{KeepPlan, LargePlan, PublishPlan, RankPlan, RankPublishPlan, SearchPlan, Source};
use crate::host::tor_proxy;
use crate::key::{KeyFile, file_mode, identity, npub_text};
use crate::login::{self, User};
use crate::render::form::{disk_size, gb, gb1, thousands};

mod publication;

/// The URLs of the engines, ClickHouse then PostgreSQL; `None`: one has none, `Err`: why one cannot be used.
type Urls = Result<Option<(String, String)>, String>;

/// What the engines say to a valid file.
pub(crate) struct Around {
    /// The number of relays that collect reads by the registry; `None`: it was not read.
    pub(crate) relays: Option<u64>,
    /// `None`: `keep` is `"off"`, or the file has an error.
    pub(crate) keep: Option<KeepPlan>,
    /// `None`: the publication is off, or the file has an error.
    pub(crate) publish: Option<PublishPlan>,
    /// `None`: there is no seed, or the file has an error.
    pub(crate) rank: Option<RankPlan>,
    /// The cost of the text index by the text of the archive; `None`: search is off, or no text was read.
    pub(crate) search: Option<SearchPlan>,
    /// The large contents of the archive; `None`: the file leaves them out, or none was read.
    pub(crate) large: Option<LargePlan>,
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
    if let Some((active, refuse)) = relays {
        of_the_registry(checked, active, refuse);
    }
    // The disk and the parts of the record are in system tables that `reader` has no grant for.
    let clickhouse = login::clickhouse(User::Admin, &env).map_err(|refused| refused.to_string());
    let urls = clickhouse.and_then(|clickhouse| Ok(clickhouse.zip(postgres?)));
    let keep = keep(checked, urls.clone());
    let search = search(checked, urls.clone());
    let large = large_content(checked, urls.clone());
    let publish = publication::publication(checked, &urls, &env);
    let rank = rank(checked, &urls, env);
    memory(checked, root);
    places(checked);
    Around {
        relays: relays.map(|(active, _)| active),
        keep,
        publish,
        rank,
        search,
        large,
    }
}

/// What the archive in the engines at `urls` holds of the contents that `content_max = "16KiB"` leaves out.
fn large_content(checked: &mut Checked, urls: Urls) -> Option<LargePlan> {
    let (config, _) = checked.valid.as_ref()?;
    let mut levels = config.kinds.policy().runs().map(|(_, level)| level);
    let is_stored = levels.any(|level| level == Level::Full);
    let is_limited = config.kinds.content_max.is_some_and(|most| most <= LARGE);
    // `search` says when the engines do not answer, or cannot be named.
    let (clickhouse, postgres) = urls.ok().flatten().filter(|_| is_stored && !is_limited)?;
    let read = read(async {
        let read = async {
            let store = Store::connect_once(&clickhouse, &postgres).await?;
            large::read(&store.ending_dropped_reads(), LARGE).await
        };
        let late = |_| format!("no answer in {} s", COUNT.as_secs());
        let read = tokio::time::timeout(COUNT, read).await.map_err(late)?;
        read.map_err(|e| e.problem().title)
    });
    match read {
        Ok(large) => large.filter(|l| l.events > 0).map(|l| LargePlan {
            source: Source::Archive,
            events: Some(l.events),
            bytes: l.bytes,
            month_bytes: None,
        }),
        Err(why) => {
            checked.notes.push(format!(
                "the large contents of the record are not read: {why}; what content_max saves is that of the seed list"
            ));
            None
        }
    }
}

/// The cost of the text index by the text of the archive in the engines at `urls`, ClickHouse then PostgreSQL, and a
/// warning when `memory` is below the one that holds the index, by the archive or, before it has text, by the seed list.
fn search(checked: &mut Checked, urls: Urls) -> Option<SearchPlan> {
    let (config, derived) = checked.valid.as_ref()?;
    let estimate = derived.text.as_ref()?.as_ref().ok().copied();
    let kinds = config.search.kinds.runs();
    let is_stored = |k: Kind| config.kinds.level(k.0) == Level::Full;
    let memory = derived.memory;
    let stored = urls.transpose().map(|urls| {
        let (clickhouse, postgres) = urls?;
        read(async {
            let store = Store::connect_once(&clickhouse, &postgres).await;
            let stored = async {
                text_index::content(&store?.ending_dropped_reads(), &kinds, is_stored).await
            };
            stored.await.map_err(|e| e.problem().title)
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
    let plan = content.map(|c| {
        SearchPlan::of(
            Source::Archive,
            c.compressed,
            None,
            c.largest,
            &derived.layout,
        )
    });
    let largest = content.map(|c| c.largest).or(estimate.map(|t| t.largest));
    if let Some(row) = largest.map(IndexRow::of)
        && row.part() > derived.split.clickhouse
    {
        let more = match row.memory(&derived.layout) {
            Some(memory) => format!("memory = \"{}\"", size::text(memory)),
            None => format!(
                "clickhouse = \"{}\" in [resources.memory_parts]",
                size::text(whole_gb(row.part()))
            ),
        };
        let message = format!(
            "the text index of the search can take {} GB of memory for {} of text in one part of events ({}), and \
             memory = \"{}\" may not hold it: the index then stops by itself, and collection goes on. Write {more}, or \
             enabled = false in [search]",
            gb(row.index),
            disk_size(largest.unwrap_or_default()),
            if content.is_some() {
                "the archive"
            } else {
                "estimate"
            },
            size::text(memory),
        );
        warn(checked, "resources.memory", "search-memory", message);
    }
    plan
}

/// The time in which `changed` counts the stored rows (start value): a large kind of the whole network takes minutes,
/// and the check of a file answers at once.
const COUNT: Duration = Duration::from_secs(15);

/// What the file changes against `old`, the file of the last `config env`, with the stored rows that a `prune` of each
/// kind that goes down would take: the plan of its `--dry-run`, from the engines that `env` names.
pub(crate) fn changed(
    checked: &mut Checked,
    old: Result<Checked, String>,
    env: impl Fn(&str) -> Option<String>,
) -> Vec<Change> {
    let old = match old {
        Ok(old) => old,
        Err(why) => {
            checked.notes.push(format!(
                "{why}; the keys that change against it are not named here"
            ));
            return Vec::new();
        }
    };
    let clickhouse = login::clickhouse(User::Admin, &env).ok().flatten();
    let urls = clickhouse.zip(login::postgres(&env).ok().flatten());
    let mut left = COUNT;
    let mut unread = None;
    let count = |lowered: &Lowered<'_>| {
        let (clickhouse, postgres) = urls.as_ref()?;
        if unread.is_some() {
            return None;
        }
        let start = std::time::Instant::now();
        let stored = read(async {
            let stored = stored(clickhouse, postgres, lowered);
            let late = |_| format!("no answer in {} s", COUNT.as_secs());
            tokio::time::timeout(left, stored).await.map_err(late)?
        });
        left = left.saturating_sub(start.elapsed());
        stored.map_err(|why| unread = Some(why)).ok()
    };
    let mut changes = changes(checked, &old, count);
    let search = changes.iter_mut().find(|c| c.key.starts_with("search."));
    if let (Some(change), Some((now, _)), Some((was, _))) = (search, &checked.valid, &old.valid)
        && (now.search.enabled || was.search.enabled)
    {
        let rows = urls.as_ref().filter(|_| now.search.enabled);
        let rows = rows.and_then(|(clickhouse, postgres)| {
            let rows = async {
                let store = Store::connect_once(clickhouse, postgres).await?;
                let (_, rows) = text_index::TextIndex::of(&store).await?.left(None).await?;
                Ok::<_, bigbrotr_store::Error>(rows)
            };
            let in_time = async {
                tokio::time::timeout(COUNT, rows)
                    .await
                    .map_err(|e| e.to_string())
            };
            read(in_time).ok()?.ok()
        });
        change.effects.push(indexed(now.search.enabled, rows));
    }
    if let Some(why) = unread {
        checked.notes.push(format!(
            "the stored rows of the kinds that go down are not counted: {why}; bigbrotr prune --dry-run counts them"
        ));
    }
    changes
}

/// The dry run of the `prune` that lowers or removes the stored rows of `lowered`.
async fn stored(clickhouse: &str, postgres: &str, lowered: &Lowered<'_>) -> Result<Stored, String> {
    let list = KindList::parse(lowered.kinds)?;
    let action = Action::Kinds {
        to: match lowered.to {
            Level::Lean => Some(Poorer::Lean),
            Level::Meta => Some(Poorer::Meta),
            Level::Full | Level::Skip => None,
        },
        before: None,
        stores: vec![lowered.to; list.kinds().len()],
        list,
    };
    let problem = |e: bigbrotr_store::Error| e.problem().title;
    let store = Store::connect_once(clickhouse, postgres)
        .await
        .map_err(problem)?
        .ending_dropped_reads();
    let plan = prune::apply(&store, action, None, true)
        .await
        .map_err(problem)?;
    let kinds = plan.kinds.iter().filter(|k| k.events > 0).map(|k| k.kind);
    Ok(Stored {
        kinds: kinds::runs(kinds).replace(", ", ","),
        events: plan.kinds.iter().map(|k| k.events).sum(),
        bytes: plan.bytes,
    })
}

/// Whether each role runs what the install folder gives it `now`, from the status rows of the PostgreSQL that `env`
/// names, and since when collect has run. No role is compared when it does not answer, which is a note.
pub(crate) fn applied(
    now: &Installed,
    env: impl Fn(&str) -> Option<String>,
    notes: &mut Vec<String>,
) -> Applied {
    let Ok(Some(url)) = login::postgres(&env) else {
        return Applied::default();
    };
    let rows = read(async {
        let rows = async { Coordination::connect_once(&url).await?.snapshot(1).await };
        rows.await.map_err(|e| e.to_string())
    });
    match rows {
        Ok(rows) => Applied::of(now, rows.governor.as_ref(), &rows.roles, clock::now_ms()),
        Err(_) => {
            notes.push("the status rows are not read, so no role is compared".to_owned());
            Applied::default()
        }
    }
}

/// The number of relays that collect reads by the registry of `postgres_url`, and of those that refuse what live asks
/// (docs/spec/collect.md#no-live): the active ones in `networks`, and of a list those that are active or new. Each
/// listed relay in another state is a warning, and so is each host of the user with no relay. `None`: the file has an error, or the registry was not read, which is a note.
fn relays(checked: &mut Checked, postgres_url: &str) -> Option<(u64, u64)> {
    let (config, _) = checked.valid.as_ref()?;
    let read = read(async {
        let coordination = Coordination::connect_once(postgres_url).await;
        let relays = async {
            let coordination = coordination?;
            let not_live = coordination.out_of_live(clock::now()).await?;
            Ok::<_, bigbrotr_store::Error>((coordination.relays().await?, not_live))
        };
        relays.await.map_err(|e| e.problem().title)
    });
    let (registry, not_live) = match read {
        Ok(read) => read,
        Err(why) => return registry_not_read(checked, &why),
    };
    let refuse = not_live
        .into_iter()
        .filter(|l| l.row.tick.no_live.is_some_and(NoLive::refuses));
    let refuse = refuse.map(|l| l.url).collect();
    let (count, warnings) = read_by(config, &registry, &refuse);
    let of_no_relay = without_relay(config, &registry);
    let of_tor = proxy_down(config, &registry);
    for message in warnings {
        warn(checked, "collect.relays", "relay-state", message);
    }
    for message in of_no_relay {
        warn(checked, "resources.own_hosts", "own-host", message);
    }
    if let Some(message) = of_tor {
        warn(checked, "collect.networks", "tor-proxy", message);
    }
    Some(count)
}

/// The connections, their warning and what follows them for the `relays` that collect reads by the registry, `refuse` of
/// which refuse what live asks, as collect itself sizes them, in place of those of the file or of the seed list. A registry
/// with no relay yet says nothing: the list says what comes.
fn of_the_registry(checked: &mut Checked, relays: u64, refuse: u64) {
    let Some((config, derived)) = checked.valid.as_mut() else {
        return;
    };
    if relays == 0 || !derived.collects {
        return;
    }
    derived.for_relays(relays, refuse);
    let warnings = [
        connections_short(config, derived),
        live_above_the_cap(derived),
    ];
    for (key, value) in [sized_value(derived)] {
        for row in checked.values.iter_mut().filter(|row| row.key == key) {
            row.value = value.clone();
        }
    }
    checked
        .warnings
        .retain(|w| !OF_THE_RELAYS.contains(&w.rule.as_str()));
    for (key, rule, message) in warnings.into_iter().flatten() {
        warn(checked, key, rule, message);
    }
}

/// The relays that collect reads, and those of them in `refuse`; and a warning for each listed one that it does not read.
fn read_by(
    config: &Config,
    registry: &[Registered],
    refuse: &HashSet<String>,
) -> ((u64, u64), Vec<String>) {
    let read = |url: &RelayUrl| config.networks.contains(&url.network());
    let mut warnings = Vec::new();
    let relays: Vec<RelayUrl> = match &config.relays {
        Relays::Discovered => {
            let active = registry.iter().filter(|r| r.state == State::Active);
            active
                .filter_map(|r| canonical(&r.url).ok())
                .filter(read)
                .collect()
        }
        Relays::Listed(list) => {
            let states: HashMap<&str, State> =
                registry.iter().map(|r| (r.url.as_str(), r.state)).collect();
            let listed = list.iter().filter(|u| read(u));
            listed
                .filter(|url| {
                    let what = match states.get(url.as_str()) {
                        None | Some(State::Active) => return true,
                        Some(State::Excluded) => "excluded",
                        Some(State::Dormant) => "dormant",
                        Some(State::Alias) => "an alias of another relay",
                    };
                    warnings.push(format!(
                        "{} is {what} in the registry, so collect does not read it",
                        url.shown()
                    ));
                    false
                })
                .cloned()
                .collect()
        }
    };
    let count = |n| u64::try_from(n).unwrap_or(u64::MAX);
    let refuse = relays.iter().filter(|url| refuse.contains(url.as_str()));
    ((count(relays.len()), count(refuse.count())), warnings)
}

/// The Tor relays that wait for a proxy that does not answer (docs/spec/collect.md#tor); `None`: there is none, or it
/// answers. A value of its variable that is no proxy is the error of each role at its start.
fn proxy_down(config: &Config, registry: &[Registered]) -> Option<String> {
    let relays = of_tor(registry.iter().filter(|r| match &config.relays {
        Relays::Discovered => true,
        Relays::Listed(list) => list.iter().any(|u| u.as_str() == r.url),
    }));
    let proxy = tor_proxy(config).ok().flatten().filter(|_| relays > 0)?;
    let answers = read(async { Ok(proxy.answers(PROXY_WAIT).await) }) == Ok(true);
    (!answers).then(|| waiting(relays))
}

/// One line for each of `own_hosts` that is the host of no relay of the registry: a name with a mistake lifts no limit.
fn without_relay(config: &Config, registry: &[Registered]) -> Vec<String> {
    let relays: Vec<RelayUrl> = registry
        .iter()
        .filter_map(|r| canonical(&r.url).ok())
        .collect();
    let hosts: HashSet<&str> = relays.iter().map(RelayUrl::host).collect();
    let none = config
        .own_hosts
        .names()
        .filter(|name| !hosts.contains(name));
    none.map(|name| format!("own_hosts: no relay of the registry is on {name}, so nothing changes"))
        .collect()
}

fn registry_not_read<T>(checked: &mut Checked, why: &str) -> Option<T> {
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
            let store = Store::connect_once(&clickhouse, &postgres).await;
            let store = store.map_err(|e| e.problem().title)?;
            let disk_free_min = config.disk_free_min.of_store();
            let job = Job {
                store: &store,
                postgres_url: &postgres,
                disk_free_min,
                turns: None,
            };
            let plan = keep::plan(job, &config.keep, clock::now()).await;
            let plan = plan.map_err(|e| match e {
                bigbrotr_jobs::Error::Store(e) => e.problem().title,
                other => other.to_string(),
            })?;
            let of_disk =
                async { Ok((disk::volume(&store).await?, disk::partitions(&store).await?)) };
            let (volume, partitions) = of_disk
                .await
                .map_err(|e: bigbrotr_store::Error| e.problem().title)?;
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
    doc.stays_bytes = plan.stays_bytes;
    if let Limit::Size(size) = config.keep.limit {
        let guard = steady.unwrap_or_else(|| {
            let min = config.disk_free_min.of_store().value(volume, &partitions);
            disk::thresholds(min).history
        });
        doc.free_at_size_bytes = Some(free_at(size, volume, &partitions));
        doc.history_guard_bytes = Some(guard);
    }
    for message in doc.warnings() {
        warn(checked, "collect.keep", "keep-size", message);
    }
    Some(doc)
}

/// The free space once the data that `keep` compares with `size` reaches it: the tables of a run stay beside that data.
fn free_at(size: u64, volume: Volume, partitions: &[PartitionSize]) -> u64 {
    let data = disk::table_bytes(partitions);
    volume.free.saturating_add(data).saturating_sub(size)
}

impl KeepPlan {
    /// A size that frees no more, or that stops history before it removes a month.
    fn warnings(&self) -> Vec<String> {
        let keep = format!("keep = \"{}\"", self.written);
        let mut said = Vec::new();
        if let Some(stays) = self.stays_bytes {
            said.push(format!(
                "{keep} is below what is never removed: the {NEWEST} newest months and the {} take {}: no month goes; \
                 write a larger size or \"off\"",
                partition::name(OF_STANDING),
                disk_size(stays)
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
    urls: &Urls,
    env: impl Fn(&str) -> Option<String>,
) -> Option<RankPlan> {
    let (config, derived) = checked.valid.as_ref()?;
    let rank = &config.rank;
    let view = rank.view()?;
    let publish = &rank.publish;
    let of_engines = ask(urls, async |store| {
        let owners = owners(store, &publish.relays).await?;
        Ok((store.last_rank_runs().await?, owners))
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
                    relay.shown()
                );
                warnings.push(("rank.publish.relays", "not-own-relay", message));
            }
            let pushed = floor.filter(|_| !publish.relays.is_empty());
            Some(RankPublishPlan {
                secret_mode: file_mode(KeyFile::Nip85, None, &env),
                service_key: npub_text(service),
                service_key_new: new.map(|(why, _)| why),
                served: served(config),
                relays: publish.relays.iter().map(RelayUrl::shown).collect(),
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
        bound_bytes: derived.split.rank,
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

/// What `what` reads from the store of `urls`; `None`: an engine has no URL.
fn ask<T>(
    urls: &Urls,
    what: impl AsyncFnOnce(&Store) -> Result<T, bigbrotr_store::Error>,
) -> Option<Result<T, String>> {
    let (clickhouse, postgres) = match urls {
        Ok(urls) => urls.as_ref()?,
        Err(why) => return Some(Err(why.clone())),
    };
    Some(read(async {
        let of_store = async { what(&Store::connect_once(clickhouse, postgres).await?).await };
        let title = |e: bigbrotr_store::Error| e.problem().title;
        of_store.await.map_err(title)
    }))
}

/// The access mode of the relay interface, which serves the own events; `None`: it is off.
fn served(config: &Config) -> Option<String> {
    let is_on = config.serve.surfaces.contains(&Surface::Relay);
    is_on.then(|| config.serve.access.as_str().to_owned())
}

/// The NIP-11 `pubkey` of each of `relays`, as the census last read it; a relay with none is not here.
async fn owners(
    store: &Store,
    relays: &[RelayUrl],
) -> Result<HashMap<RelayUrl, PubKey>, bigbrotr_store::Error> {
    let owner = |facts: &str| {
        let facts: serde_json::Value = serde_json::from_str(facts).ok()?;
        match decode(facts.get("pubkey")?.as_str()?) {
            Ok(Input::Hex(id)) => Some(PubKey(id.0)),
            _ => None,
        }
    };
    let facts = nip11_of(store, relays).await?.into_iter();
    Ok(facts
        .filter_map(|(url, facts)| Some((url, owner(&facts)?)))
        .collect())
}

/// The `facts` of the NIP-11 document of each of `relays` that the census last read; a relay with none is not here.
async fn nip11_of(
    store: &Store,
    relays: &[RelayUrl],
) -> Result<HashMap<RelayUrl, String>, bigbrotr_store::Error> {
    if relays.is_empty() {
        return Ok(HashMap::new());
    }
    let registry = store.relays().await?;
    let listed: HashMap<RelayId, (&RelayUrl, u32)> = registry
        .iter()
        .filter_map(|r| Some((r.id, (relays.iter().find(|u| u.as_str() == r.url)?, r.host))))
        .collect();
    let keys: Vec<(RelayId, u32)> = listed.iter().map(|(id, (_, host))| (*id, *host)).collect();
    let facts = store.nip11_facts(&keys).await?.into_iter();
    Ok(facts
        .filter_map(|(relay, facts)| Some((listed.get(&relay)?.0.clone(), facts)))
        .collect())
}

/// The key of a `nostr:npub1…` contact.
fn contact_key(config: &Config) -> Option<PubKey> {
    match decode(config.identity.contact.as_deref()?.strip_prefix("nostr:")?) {
        Ok(Input::Author(key)) => Some(key),
        _ => None,
    }
}

/// Warns when `memory` is above the RAM of the machine whose `/proc` is under `root`: all of it, because an installation
/// that runs here has its part already.
fn memory(checked: &mut Checked, root: &Path) {
    let Some((_, derived)) = &checked.valid else {
        return;
    };
    let memory = derived.memory;
    match crate::machine::memory(root) {
        None => checked.notes.push(
            "the memory of this machine is not known: /proc/meminfo cannot be read".to_owned(),
        ),
        Some(host) if memory > host.total => {
            let message = format!(
                "memory = \"{}\" is above the {} GB of RAM of this machine",
                crate::config::size::text(memory),
                gb1(host.total)
            );
            warn(checked, "resources.memory", "machine-memory", message);
        }
        Some(_) => {}
    }
}

/// Warns when the file of `[census] geo_database` has no places. One that cannot be read here is the census's to say.
fn places(checked: &mut Checked) {
    let file = checked.valid.as_ref();
    let Some(file) = file.and_then(|(config, _)| config.census.geo_database.clone()) else {
        return;
    };
    if gives_places(Path::new(&file)) == Some(false) {
        let message = format!(
            "geo_database = {} holds countries and no places, so no relay gets a point on the map and no 30166 a g \
             tag; put a city file there",
            serde_json::Value::from(file)
        );
        warn(checked, "census.geo_database", "geo-places", message);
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

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the free space at a size leaves the tables of a run where they are, because `keep` does not count them: with
    // 100 GB free and 60 GB of `events`, a size of 80 GB is reached 20 GB later, whatever `rank_follows` holds. Source of
    // truth: the bytes of a disk, by hand.
    #[test]
    fn the_free_space_at_a_size_counts_what_stays() {
        const GB: u64 = 1_000_000_000;
        let part = |table: &str, bytes| PartitionSize {
            table: table.into(),
            partition: "202601".into(),
            parts: 1,
            rows: 1,
            bytes,
            record: table == "events",
        };
        let volume = Volume {
            free: 100 * GB,
            total: 200 * GB,
        };
        let parts = [part("events", 60 * GB), part("rank_follows", 30 * GB)];
        assert_eq!(free_at(80 * GB, volume, &parts), 80 * GB);
    }
}
