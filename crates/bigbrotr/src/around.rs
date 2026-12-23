//! What `config check` compares a valid file with: the registry of relays, the months of the record and the memory of
//! this machine (docs/spec/config.md#config-check).

use std::collections::HashMap;
use std::path::Path;
use std::time::SystemTime;

use bigbrotr_core::doc::KeepNext;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_jobs::io::keep::{self, Limit, NEWEST};
use bigbrotr_jobs::stats::run::Job;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::ops::text_index;
use bigbrotr_store::pg::{Registered, State};
use bigbrotr_store::{Store, disk};

use crate::config::{Checked, Config, DiskFreeMin, Finding, IndexRow, Relays, size};
use crate::doc::{KeepPlan, SearchPlan, SearchSource};
use crate::init::answers::shown;
use crate::render::form::{disk_size, gb, gb1};

/// What the engines say to a valid file.
pub(crate) struct Around {
    /// The number of relays that collect reads by the registry; `None`: it was not read.
    pub(crate) relays: Option<u64>,
    /// `None`: `keep` is `"off"`, or the file has an error.
    pub(crate) keep: Option<KeepPlan>,
    /// The cost of the text index by the text of the archive; `None`: search is off, or no text was read.
    pub(crate) search: Option<SearchPlan>,
}

/// Compares the file with the engines that `env` names and with the machine whose `/proc` and `/sys` are under `root`.
/// An engine that `env` does not name is not asked.
pub(crate) fn compare(
    checked: &mut Checked,
    env: impl Fn(&str) -> Option<String>,
    root: &Path,
) -> Around {
    let postgres = env("BIGBROTR_POSTGRES_URL");
    let relays = postgres.as_deref().and_then(|url| relays(checked, url));
    let engines = env("BIGBROTR_CLICKHOUSE_URL").zip(postgres);
    let keep = keep(checked, engines.clone());
    let search = search(checked, engines);
    memory(checked, root);
    Around {
        relays,
        keep,
        search,
    }
}

/// The cost of the text index by the text of the archive in the engines at `urls`, ClickHouse then PostgreSQL, and a
/// warning when `memory` is below the one that holds the index, by the archive or, before it has text, by the seed list.
fn search(checked: &mut Checked, urls: Option<(String, String)>) -> Option<SearchPlan> {
    let (_, derived) = checked.valid.as_ref()?;
    let estimate = derived.text.as_ref()?.as_ref().ok().copied();
    let memory = derived.memory;
    let stored = urls.map(|(clickhouse, postgres)| {
        read(async {
            let store = Store::connect(&clickhouse, &postgres).await;
            let stored = async { text_index::content(&store?).await };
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
        Err(why) => {
            checked.notes.push(format!(
                "the registry is not read: {why}; the relays are those of the seed list"
            ));
            return None;
        }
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

fn read<T>(from: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?
        .block_on(from)
}

/// What `keep` takes from the record of the engines at `urls`, ClickHouse then PostgreSQL. `None`: it is `"off"`, or the
/// file has an error. A record that was not read is a note.
fn keep(checked: &mut Checked, urls: Option<(String, String)>) -> Option<KeepPlan> {
    let (config, derived) = checked.valid.as_ref()?;
    if config.keep.limit == Limit::Off {
        return None;
    }
    let steady = match (config.disk_free_min, &derived.estimate) {
        (DiskFreeMin::Percent(_), _) | (_, Err(_)) => None,
        (_, Ok(estimate)) => estimate.disk.as_ref().map(|disk| disk.guard),
    };
    let of_record = urls.map(|(clickhouse, postgres)| {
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
