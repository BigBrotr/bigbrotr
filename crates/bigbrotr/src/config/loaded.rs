//! What the file and its derived values say in a document (docs/spec/api.md#res-status, docs/spec/config.md#config-check):
//! `bigbrotr.config/1` of a serve, and the parts of it that `config check` prints.

use bigbrotr_query::config::{
    CollectPlan, DiskPlan, FilterPlan, KeyValue, Loaded, MemorySplit, Threshold, TrafficPlan,
};
use bigbrotr_store::disk;

use super::census;
use super::keys::{self, KEYS};
use super::{
    Config, Derived, DiskFreeMin, HISTORY_FLOOR, MAINTAIN, MESSAGE_POOL, POOL_FLOOR, Relays,
    SOCKET, TOR, WORKING_MEMORY,
};

/// `config` and `derived` as `bigbrotr.config/1` holds them. A key that names a secret file gives its path, and
/// `[census] directories` the name and the host of each entry, because a query can hold a token.
pub(crate) fn loaded(config: &Config, derived: &Derived) -> Loaded {
    let k = &derived.collect;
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
            memory_bytes: derived.memory,
            fixed_bytes: derived.split.fixed,
            tor_bytes: if config.tor() { TOR } else { 0 },
            rank_bytes: derived.split.maintain - MAINTAIN,
            clickhouse_bytes: derived.split.clickhouse,
            collect_bytes: derived.split.collect,
            serve_bytes: derived.split.serve,
            postgres_bytes: derived.split.postgres,
        },
        collect: CollectPlan {
            discovered: matches!(config.relays, Relays::Discovered),
            relays: derived.load.relays,
            need_bytes: derived.need,
            seeds_date: derived.seeds_date.clone(),
            sockets: k.sockets(),
            live: k.live,
            history_pool: k.history_pool,
            socket_room: k.socket_room,
            history_floor: HISTORY_FLOOR,
            socket_bytes: SOCKET,
            message_pool_bytes: MESSAGE_POOL,
            events_per_day: k.events_per_day,
            dedupe_map_bytes: k.map_bytes,
            working_memory_bytes: WORKING_MEMORY,
            pool_floor_bytes: POOL_FLOOR,
            live_pool_bytes: k.live_bytes,
            history_cap_bytes: k.history_cap,
            cold_total_bytes: k.cold_total,
            cold_per_relay_bytes: k.cold_per_relay,
            max_event_size_bytes: config.max_event_size,
            message_limit_bytes: derived.message_limit,
        },
        disk: disk_plan(config.disk_free_min),
        traffic: TrafficPlan {
            bandwidth_bytes_per_s: derived.bandwidth,
            transfer_per_month_bytes: derived.transfer_per_month,
            live_month_bytes: derived.load.live_month(),
        },
        filters: FilterPlan {
            live_kinds: derived.filters.live.clone(),
            live_known: derived.filters.known,
            history_kinds: derived.filters.history.clone(),
            live_only: derived.filters.live_only.clone(),
            live: derived.filters.live_text(),
            history: derived.filters.history_text(),
        },
        history_from: derived.since.to_string(),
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
