//! What the file and its derived values say in a document (docs/spec/api.md#res-status, docs/spec/config.md#config-check):
//! `bigbrotr.config/1` of a serve, and the parts of it that `config check` prints.

use std::path::Path;

use bigbrotr_query::Shown;
use bigbrotr_query::config::{
    CollectPlan, DiskPlan, FilterPlan, KeyValue, Loaded, MemoryPart, MemorySplit, Threshold,
    TrafficPlan,
};
use bigbrotr_store::disk;

use super::census;
use super::keys::{self, KEYS};
use super::seeds::Seeds;
use super::{
    Config, Derived, DiskFreeMin, Finding, FromKeys, HISTORY_FLOOR, Layout, MESSAGE_POOL,
    POOL_FLOOR, Part, Relays, SOCKET, Split, WORKING_MEMORY,
};
use crate::date::Date;
use crate::render::form::gb;

/// What serve shows of the whole `bigbrotr.toml` at `path`. With no seed list there is no plan of collect. `Err`: every
/// error that `config check` prints.
pub(crate) fn shown(
    path: &Path,
    today: Date,
    seeds: Option<Result<Seeds, String>>,
) -> Result<Shown, Vec<Finding>> {
    let checked = super::check(path, today, seeds);
    if let Some((config, derived)) = &checked.valid {
        return Ok(Shown {
            limits: derived.limits(),
            loaded: loaded(config, derived, Some(derived)),
        });
    }
    if checked.no_seeds.is_none() {
        return Err(checked.errors);
    }
    let sound = checked.sound();
    let shown = sound.map(|(config, keys)| Shown {
        limits: keys.limits(),
        loaded: loaded(&config, &keys, None),
    });
    shown.ok_or_else(Vec::new)
}

/// `config` and what it gives as `bigbrotr.config/1` holds them; `derived` is `None` with no seed list. A key that names
/// a secret file gives its path, and `[census] directories` the name and the host of each entry, because a query can hold
/// a token.
pub(crate) fn loaded(config: &Config, keys: &FromKeys, derived: Option<&Derived>) -> Loaded {
    Loaded {
        values: KEYS
            .iter()
            .map(|key| {
                let key_path = key.path();
                let value = match key_path.as_str() {
                    "census.directories" => census::shown(&config.census.directories),
                    _ => keys::json(key, config),
                };
                KeyValue {
                    key: key_path,
                    value,
                }
            })
            .collect(),
        memory: MemorySplit {
            memory_bytes: keys.memory,
            parts: parts(keys),
            rank_bytes: keys.split.rank,
        },
        collect: derived.map(|derived| collect_plan(config, derived)),
        disk: disk_plan(config.disk_free_min),
        traffic: TrafficPlan {
            bandwidth_bytes_per_s: keys.bandwidth,
            transfer_per_month_bytes: keys.transfer_per_month,
            live_relays: derived.and_then(|derived| derived.live_relays),
        },
        filters: FilterPlan {
            live_kinds: keys.filters.live.clone(),
            live_known: keys.filters.known,
            history_kinds: keys.filters.history.clone(),
            live_only: keys.filters.live_only.clone(),
            live: keys.filters.live_text(),
            history: keys.filters.history_text(),
        },
        history_from: keys.since.to_string(),
    }
}

/// The part of each service that runs, with its reason (docs/spec/config.md#shares).
fn parts(keys: &FromKeys) -> Vec<MemoryPart> {
    let split = &keys.split;
    let of_part = |part: Part| MemoryPart {
        service: part.name().to_owned(),
        bytes: split.part(part),
        why: why(part, &keys.layout, split),
    };
    let tor = MemoryPart {
        service: "tor".to_owned(),
        bytes: split.tor,
        why: "the Tor proxy".to_owned(),
    };
    let all = Part::ALL.into_iter().map(of_part).chain([tor]);
    all.filter(|part| part.bytes > 0).collect()
}

/// What `part` is for, or the table that sets it.
pub(crate) fn why(part: Part, layout: &Layout, split: &Split) -> String {
    let is_set = layout.set(part).is_some();
    let bound = match part {
        Part::Serve => split.graph,
        _ => split.rank,
    };
    let ranking = match bound {
        _ if !layout.rank || !part.ranks() => String::new(),
        0 => ", with no room for the ranking".to_owned(),
        bytes if is_set => format!(", {} GB of it for the ranking", gb(bytes)),
        bytes => format!(", and {} GB for the ranking", gb(bytes)),
    };
    match part {
        _ if is_set => format!("set in [resources.memory_parts]{ranking}"),
        Part::Collect if !layout.collects => "collect does not run".to_owned(),
        Part::Collect if split.collect == layout.most => "all that its relays can use".to_owned(),
        Part::ClickHouse if split.collect == layout.most => {
            format!("{} GB to work, and all that is left", gb(layout.need(part)))
        }
        Part::ClickHouse | Part::Collect => format!(
            "{} GB to work, and {}% of what is left",
            gb(layout.need(part)),
            layout.weight(part)
        ),
        Part::Postgres => "buffers, connections and a health check".to_owned(),
        Part::Serve if layout.relay => format!("answers and the archive relay{ranking}"),
        Part::Serve => format!("answers on their way to a reader{ranking}"),
        Part::Census if layout.places => "a round of checks and the place databases".to_owned(),
        Part::Census => "a round of checks".to_owned(),
        Part::Maintain => format!("its jobs{ranking}"),
    }
}

fn collect_plan(config: &Config, derived: &Derived) -> CollectPlan {
    let k = &derived.collect;
    CollectPlan {
        discovered: matches!(config.relays, Relays::Discovered),
        relays: if derived.collects {
            derived.reads
        } else {
            derived.load.relays
        },
        need_bytes: derived.need,
        seeds_date: derived.seeds_date.clone(),
        sockets: k.sockets(),
        live: k.live,
        history_pool: k.history_pool,
        socket_room: k.socket_room,
        history_floor: HISTORY_FLOOR,
        socket_bytes: SOCKET,
        message_pool_bytes: MESSAGE_POOL,
        live_month_bytes: derived.load.live_month(),
        dedupe_map_bytes: k.map_bytes,
        working_memory_bytes: WORKING_MEMORY,
        pool_floor_bytes: POOL_FLOOR,
        live_pool_bytes: k.live_bytes,
        history_cap_bytes: k.history_cap,
        cold_total_bytes: k.cold_total,
        cold_per_relay_bytes: k.cold_per_relay,
        max_event_size_bytes: config.max_event_size,
        message_limit_bytes: derived.message_limit,
    }
}

/// The thresholds of `disk_free_min` before the first partition.
pub(super) fn disk_plan(min: DiskFreeMin) -> DiskPlan {
    #[allow(clippy::as_conversions)] // at most 10,000 basis points: exact in f64
    let percent = |basis_points: u64| Threshold::Percent(basis_points as f64 / 100.0);
    let (value, unit): (u64, fn(u64) -> Threshold) = match min {
        DiskFreeMin::Auto => (disk::AUTO_FLOOR, Threshold::Bytes),
        DiskFreeMin::Bytes(b) => (b, Threshold::Bytes),
        DiskFreeMin::Percent(p) => (u64::from(p) * 100, percent),
    };
    let g = disk::thresholds(value);
    DiskPlan {
        refuse: unit(g.refuse),
        collection_stop: unit(g.collection),
        history_stop: unit(g.history),
        alert: unit(g.alert),
    }
}
