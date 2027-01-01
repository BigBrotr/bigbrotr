#![allow(clippy::unwrap_used, clippy::panic, clippy::as_conversions)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_store::pg::rows::alert_state::{self, Alert};
use bigbrotr_store::pg::rows::governor::{Bulk, Governor, Guard, History, Live};
use bigbrotr_store::pg::rows::role_status::{self, Role, RoleStatus, State};
use bigbrotr_store::testkit::TempDb;

use serde_json::{Value, json};

use super::*;
use crate::alerts;
use crate::cli::Style;
use crate::config;
use crate::date::Date;

/// A fixed reading time, so no case reads the clock.
pub(crate) const NOW: i64 = 1_810_112_043_000;

/// The path of a `-c` with no file: the roles are compared with nothing.
pub(crate) fn no_file() -> &'static Path {
    Path::new("no-file.toml")
}

/// The limits of the shipped example file, with a two-line seed list.
pub(crate) fn derived() -> Derived {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/example.toml");
    derived_of(std::path::Path::new(path))
}

/// The limits of the file of `init --store nothing`: collect does not run.
pub(crate) fn monitor_only() -> Derived {
    of_monitor_only(derived_of)
}

/// What maintain starts from on that file.
pub(crate) fn monitor_only_start() -> config::Start {
    let today = Date::parse_day("2027-01-21").unwrap();
    of_monitor_only(|file| config::for_role(file, config::Service::Maintain, today, None)).unwrap()
}

fn of_monitor_only<T>(read: impl FnOnce(&Path) -> T) -> T {
    let text = "[collect]\nrelays = \"discovered\"\ndefault = \"skip\"\n[collect.kinds]\nencrypted = \"skip\"\n\
                [resources]\nmemory = \"6GB\"\n";
    of_text(text, read)
}

fn of_text<T>(text: &str, read: impl FnOnce(&Path) -> T) -> T {
    let (process, thread) = (std::process::id(), std::thread::current().id());
    let name = format!("bigbrotr-limits-{process}-{thread:?}.toml");
    let path = std::env::temp_dir().join(name);
    std::fs::write(&path, text).unwrap();
    let read = read(&path);
    std::fs::remove_file(&path).unwrap();
    read
}

/// `derived` of the file at `path`.
pub(crate) fn derived_of(path: &std::path::Path) -> Derived {
    let seeds = config::seeds::parse(
        "# date: 2027-01-20\n# network_rate: 3000000\n# relays_per_event: 9.69\n\
         wss://relay.damus.io  # 0.178 1\nwss://nos.lol  # 0.3 1.2\n",
    )
    .unwrap();
    let checked = config::check(
        path,
        Date::parse_day("2027-01-21").unwrap(),
        Some(Ok(seeds)),
    );
    checked.valid.unwrap().1
}

pub(crate) fn at(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap())
}

/// A part of collect at `at_ms` in the shape of `stages::Collect`, written as JSON as collect writes it.
pub(crate) fn part(at_ms: i64) -> Value {
    json!({
        "at_ms": at_ms, "since_ms": at_ms - 3_600_000,
        "no_other": { "since_ms": at_ms - 3_600_000, "enough": true },
        "relays": { "live": 1642, "beyond_live_budget": 0, "beyond_traffic": 0, "no_live": { "auth_required": 0, "blocked": 0, "broad_filters_refused": 0 }, "connecting": 3, "first_dial": 0, "first_dial_s": null, "spent": 0, "backoff": 155, "paused": 9,
                    "refusing": 3, "history": 1812, "history_done": 1211, "history_begun": 598 },
        "ingest": { "events_per_s": 34.7, "received_per_s": 336.0, "dedupe_hit_share": 0.996,
                    "repeated_bodies_share": 0.0002 },
        "lag": { "admit_s": 0.03, "derived_s": 0.9, "live_p95_s": 1.9 },
        "memory": { "used_bytes": 2_100_000_000u64, "limit_bytes": 2_478_704_579u64 },
        "history": { "since": "all", "months": 152208, "months_done": 98204,
                     "received": { "events": 8_604_118_000u64, "bytes": 9_104_000_000_000u64 },
                     "bytes_per_s_1h": 2.1e6, "reached": "2024-03-01",
                     "waits": { "asked": 214, "host_pace": 96, "hourly_connections": 12,
                                "relay_wait": 138, "memory": 0, "sockets": 141, "history": 0, "own_fault": 0, "own_fault_clock": 0, "own_fault_path": 0 },
                     "ends": { "slowest": { "host": "relay.example.com", "days": 19.2 }, "all_days": 6.4 } },
        "sizes": { "live_connections": 1812, "history_connections": 400, "live_pool_bytes": 152000000, "history_pool_bytes": 640000000,
                   "cold_quota_bytes": 152000000, "cold_per_relay_bytes": 9500000 },
        "stages": {
            "sockets": { "live": 1744, "live_bytes_per_s": 10.2e6, "read_pause_s": 0.0, "out_of_live": 0,
                         "history": 397, "history_requests": 214, "history_bytes_per_s": 2.0e6, "history_bytes_60s": 120_000_000u64 },
            "hosts": { "paused": 3, "refusing_24h": 11, "hosts": 1240, "holding": 0 },
            "permits": { "live_bytes": 4_100_000u64, "history_bytes": 100_000_000u64 },
            "admission": { "queue_bytes": 300_000u64, "oldest_ms": 8, "received_per_s": 27970.0, "new_share": 0.021,
                           "verify_busy_share": 0.2 },
            "dedupe": { "waiting": 1204, "oldest_ms": 41 },
            "writer": { "oldest_ms": 1200, "cold_bytes": 41_000_000u64 },
            "derived": { "tables": ["ids", "tags"], "oldest_ms": 1400 }
        }
    })
}

/// The governor row at `row_ms` with `collect` as its part (none for `None`).
pub(crate) fn governor(row_ms: i64, collect: Option<Value>) -> Governor {
    let mut stages = json!({
        "transfer": { "month": "2027-01" },
        "store": { "tables_bytes": 412_004_118_000u64, "volume_bytes": 3_600_000_000_000u64,
                   "disk_free_min_bytes": 10_000_000_000u64 }
    });
    if let Some(c) = collect {
        stages["collect"] = c;
    }
    Governor {
        at: at(row_ms),
        history: History::Goes,
        history_since: at(row_ms),
        live: Live::Reading,
        bulk: Bulk::MayStart,
        guard: Guard::None,
        parts: Some(87),
        rejected: 0,
        disk_free: 3_190_000_000_000,
        stages,
    }
}

/// The row of `role` that ticked at `at_ms`; maintain evaluated the rules at that tick.
pub(crate) fn ticked(role: Role, at_ms: i64) -> RoleStatus {
    let mut fields = serde_json::Map::new();
    if role == Role::Maintain {
        fields.insert(EVALUATED.into(), json!(at_ms));
    }
    RoleStatus {
        role,
        at: at(at_ms),
        state: State::Running,
        since: at(at_ms - 60_000),
        fields,
    }
}

/// The row of a `role` that its operator stopped, unless the role has one: it is neither late nor down.
pub(crate) async fn stopped(db: &TempDb, role: Role) {
    let rows = role_status::list(db.postgres()).await.unwrap();
    if rows.iter().all(|r| r.role != role) {
        let row = RoleStatus {
            state: State::Stopped,
            ..ticked(role, NOW - 86_400_000)
        };
        role_status::upsert(db.postgres(), &row).await.unwrap();
    }
}

/// The row of the rule `name` that fires with `value`.
pub(crate) fn firing(name: &str, value: &str) -> Alert {
    Alert {
        value: Some(value.to_owned()),
        ..alert(name, Some(NOW - 60_000), None, None)
    }
}

pub(crate) const PIPE: Style = Style {
    tty: false,
    color: false,
    quiet: false,
    detail: true,
    cite: false,
    width: 80,
};
pub(crate) const TTY: Style = Style {
    tty: true,
    color: false,
    quiet: false,
    detail: true,
    cite: false,
    width: 80,
};

/// The `alert_state` row `alert`: started at `since`, ended at `resolved`, its last request at `sent` with its error.
fn alert(
    alert: &str,
    since: Option<i64>,
    resolved: Option<i64>,
    sent: Option<(i64, Option<&str>)>,
) -> Alert {
    Alert {
        alert: alert.to_owned(),
        severity: match alerts::rule(alert).map(|r| r.severity) {
            Some(alerts::Severity::Critical) => alert_state::Severity::Critical,
            _ => alert_state::Severity::Warn,
        },
        state: if since.is_some() && resolved.is_none() {
            alert_state::State::Firing
        } else {
            alert_state::State::Resolved
        },
        since: since.map(at),
        value: None,
        resolved_at: resolved.map(at),
        notified_at: sent.map(|(t, _)| at(t)),
        notify_error: sent.and_then(|(_, e)| e.map(str::to_owned)),
        last_count: None,
    }
}

mod health {}
