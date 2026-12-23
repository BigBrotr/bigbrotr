//! The reference screens of `bigbrotr status`, at the ordinary state, at a failure and at the largest counts, and what
//! the texts do that no single screen shows.
#![allow(clippy::unwrap_used)]

use bigbrotr_census::status::{CensusStatusDoc, RoundStatus};
use bigbrotr_core::doc::{
    Alert, AlertSeverity, CollectStatus, Delivery, NextJob, RoleState, StatusDoc,
};
use bigbrotr_store::pg::rows::governor::Guard;
use serde_json::{Value, json};

use super::super::census::{self, tests::example as census_doc};
use super::super::examples::{cli_status, golden};
use super::super::mark::Mark;
use super::super::screens::{PIPE, Reference, TTY};
use super::*;
use crate::cli::Style;
use crate::config::DiskFreeMin;
use crate::status::backup::{BackupDoc, FailedProof, Running};
use crate::status::parts::{CollectDoc, DayTransfer, DiskDoc, HistoryDoc, Input, StageLimits};
use crate::status::relays::RelaysDoc;
use crate::status::tests::{NOW, derived, governor, part, rows};
use crate::status::{RelayDoc, build};

/// The document of the first example of docs/spec/cli.md#status.
fn first_screen() -> StatusDoc {
    serde_json::from_value(cli_status()).unwrap()
}

/// The first hours: 2 min after the first epoch, with nothing set up.
fn first_start() -> StatusDoc {
    let mut doc = cli_status();
    let now = 1_801_563_240_000_i64;
    let since = now - 120_000;
    doc["bigbrotr"] = json!("0.3.0");
    doc["as_of_ms"] = json!(now);
    let fix = json!(["bigbrotr config env", "docker compose up -d"]);
    doc["setup"] = json!([
        { "id": "backup", "state": "none", "fix": fix },
        { "id": "notify", "state": "off", "fix": fix },
        { "id": "heartbeat", "state": "off", "fix": fix }
    ]);
    let roles = &mut doc["roles"];
    for role in ["collect", "census", "maintain"] {
        roles[role]["since_ms"] = json!(since);
    }
    let collect = &mut roles["collect"];
    collect["relays"] = json!({
        "live": 412, "beyond_live_budget": 0, "connecting": 1400, "backoff": 0, "paused": 0, "refusing": 0,
        "history": 1812, "history_done": 0
    });
    collect["ingest"]["events_per_s"] = json!(61.2);
    collect["history"] = json!({ "days_left": null, "end": null });
    roles["census"]["last_check_ms"] = Value::Null;
    roles["maintain"]["next"] = json!([{ "job": "compaction", "at_ms": now + 58 * 60_000 }]);
    doc["seen"] = json!({
        "events": 7_204, "sightings": 31_880, "relays": 398, "since_ms": since,
        "events_today": 7_204, "events_yesterday": 0
    });
    doc["lag"]["live_p95_s"] = json!(1.4);
    doc["disk"]["used_bytes"] = json!(100_000_000);
    doc["disk"]["free_bytes"] = json!(3_600_000_000_000_u64);
    doc["disk"]["days_to_history_guard"] = Value::Null;
    doc["backup"]["target"] = Value::Null;
    doc["notify"]["on"] = json!(false);
    serde_json::from_value(doc).unwrap()
}

/// A collect paused at its guard: the document of docs/spec/api.md#res-status with its heartbeat set up
/// and no `transfer_per_month`.
fn paused() -> StatusDoc {
    let mut doc: StatusDoc = golden("status");
    doc.bigbrotr = "0.5.0".to_owned();
    doc.setup = Some(Vec::new());
    doc.heartbeat = Some(Delivery {
        on: true,
        last_sent_ms: Some(1_815_124_020_000),
        last_error: None,
    });
    doc.traffic = None;
    doc.alerts_ended = Some(Vec::new());
    doc
}

/// The roles gave no tick for an hour, a changed file is not applied, and the verdict names a warning.
fn stale() -> StatusDoc {
    let mut doc: StatusDoc = golden("status");
    let hour = 3_600;
    let roles = &mut doc.roles;
    let c = roles.collect.as_mut().unwrap();
    (c.state, c.heartbeat_age_s) = (RoleState::Stale, hour);
    let c = roles.census.as_mut().unwrap();
    (c.state, c.heartbeat_age_s) = (RoleState::Stale, hour + 60);
    let m = roles.maintain.as_mut().unwrap();
    (m.state, m.heartbeat_age_s) = (RoleState::Stale, hour + 120);
    doc.config_applied = Some(false);
    let warning = doc.alerts.as_mut().unwrap().remove(1);
    doc.verdict.state = VerdictState::Warn;
    doc.verdict.reason = Some(warning.name.clone());
    doc.verdict.fix.clone_from(&warning.fix);
    (doc.alerts, doc.warnings) = (Some(Vec::new()), Some(vec![warning]));
    doc
}

/// A working `status collect`.
pub(in crate::render) fn stages() -> CollectDoc {
    let mut p = part(NOW - 3_000);
    p["since_ms"] = json!(NOW - 529_260_000);
    let stages = &mut p["stages"];
    stages["sockets"]["history_bytes_per_s"] = json!(59.8e6);
    stages["sockets"]["history_bytes_60s"] = json!(3_588_000_000_u64);
    stages["permits"]["history_bytes"] = json!(612_000_000);
    stages["dedupe"]["entries"] = json!(6_120_334);
    stages["wanted"]["fetch_per_s"] = json!(2_400.0);
    let mut g = governor(NOW - 3_000, Some(p));
    g.stages["store"]["delayed_inserts"] = json!(0);
    let mut doc = build(&rows(g), &derived(), NOW).unwrap().collect_part();
    // 2026-12-09 10:42:08.212 UTC.
    doc.epoch = Some(1_796_812_928_212);
    doc.lag.chain_s = Some(0.31);
    doc.memory.clickhouse.limit_bytes = 5_488_560_138;
    doc.memory.postgres.limit_bytes = 265_575_491;
    doc.limits = StageLimits {
        bandwidth_bytes_per_s: Some(60_000_000),
        live_pool_bytes: 152_000_000,
        cold_quota_bytes: 512_000_000,
        new_connections_per_s: 20,
        wanted_max: 2_308_752,
    };
    doc
}

/// History under way: the credit is half its cap and no input holds it.
fn history_with_credit() -> HistoryDoc {
    let mut g = governor(NOW, Some(part(NOW)));
    g.credit = g.cap / 2;
    let mut doc = build(&rows(g), &derived(), NOW).unwrap().history_part();
    doc.cold_quota_bytes = 512_000_000;
    doc
}

/// `status history` with merges behind the inserts for 41 min.
pub(in crate::render) fn slow_history() -> HistoryDoc {
    let mut g = governor(NOW, Some(part(NOW)));
    (g.p, g.m, g.l) = (Some(412.0), Some(0.94), Some(0.36));
    (g.credit, g.wanted, g.disk_free) = (0, 38_104, 3_100_000_000_000);
    let store = &mut g.stages["store"];
    store["disk_free_min_bytes"] = json!(31_000_000_000_u64);
    store["delayed_inserts"] = json!(0);
    store["wanted_max"] = json!(2_308_752);
    store["credit_zero_since_ms"] = json!(NOW - 41 * 60_000);
    store["most_parts"] = json!({ "table": "sightings", "partition": "202705" });
    let mut doc = build(&rows(g), &derived(), NOW).unwrap().history_part();
    doc.cold_quota_bytes = 512_000_000;
    doc
}

/// 41 GB free, at the collection guard.
pub(in crate::render) fn full_disk() -> DiskDoc {
    let mut g = governor(NOW, Some(part(NOW)));
    (g.disk_free, g.guard) = (41_000_000_000, Guard::Collection);
    let month = |month: &str, events: u64, sightings: u64| json!({ "month": month, "events_bytes": events, "sightings_bytes": sightings });
    g.stages["store"] = json!({
        "tables_bytes": 412_004_118_000_u64,
        "volume_bytes": 466_000_000_000_u64,
        "disk_free_min_bytes": 31_000_000_000_u64,
        "largest_partition": { "table": "events", "partition": "202705", "bytes": 26_000_000_000_u64 },
        "months": {
            "count": 6, "events_bytes": 139_000_000_000_u64, "sightings_bytes": 31_000_000_000_u64,
            "oldest": [
                month("2026-11", 22_100_000_000, 4_900_000_000),
                month("2026-12", 23_400_000_000, 5_200_000_000),
                month("2027-01", 23_100_000_000, 5_100_000_000)
            ]
        }
    });
    let v = build(&rows(g), &derived(), NOW).unwrap();
    let mut doc = v.disk_part(DiskFreeMin::Auto);
    doc.bigbrotr = "0.5.0".to_owned();
    doc.growth_bytes_per_day = Some(1_400_000_000);
    doc
}

pub(in crate::render) fn one_relay() -> RelayDoc {
    serde_json::from_value(json!({
        "format": "bigbrotr.status.relay/1", "ok": true, "url": "wss://relay.example.org", "relay": 912,
        "at_ms": NOW - 5_000, "socket": "connected", "class": "paged", "attempts": 0, "next_attempt_ms": null,
        "last_error": null, "live_rate": 412.0, "bucket": 1840.0, "read_pause_ms": 41_000,
        "credit_bytes": 2_100_000, "served_today_bytes": 3_400_000_000_u64, "cold_bytes": 6_200_000,
        "cold_per_relay_bytes": 32_000_000, "pinned_ms": NOW - 241_000, "wanted": 0, "invalid": {},
        "silence_closes": 0, "seen_on_no_other": 0.004,
        "host": {
            "requests_today": 8_204, "requests_per_minute_max": 20,
            "relay_connections_hour": 3, "relay_connections_hour_max": 12,
            "host_connections_hour": 7, "host_connections_hour_max": 60,
            "refusals_today": 0, "paused_until_ms": null
        },
        "spot_checks_today": { "passed": 6 }, "broad_filters_refused": false, "depth_limit": null
    }))
    .unwrap()
}

pub(in crate::render) fn out_of_live() -> RelaysDoc {
    let min = 60_000;
    let backoff = |url: &str, relay: i32, attempts: i32, next: i64, reason: &str| json!({ "url": url, "relay": relay, "attempts": attempts, "next_attempt_ms": NOW + next, "reason": reason });
    serde_json::from_value(json!({
        "format": "bigbrotr.status.relays/1", "ok": true, "as_of_ms": NOW,
        "collect": "running", "heartbeat_age_s": 4,
        "revisit": [
            { "url": "wss://small.example.net", "relay": 1741, "reason": "live_budget_or_address_cap" }
        ],
        "paused": [
            {
                "host": "relay.example.com", "state": "paused", "until_ms": NOW + 12 * min,
                "refused_since_ms": null, "reasons": ["429"], "relays": ["wss://relay.example.com"]
            },
            {
                "host": "filter.example.org", "state": "refusing", "until_ms": NOW + 1_290 * min,
                "refused_since_ms": 1_809_216_000_000_i64, "reasons": ["403"],
                "relays": ["wss://filter.example.org/a", "wss://filter.example.org/b"]
            }
        ],
        "backoff": [
            backoff("wss://down.example.org", 88, 4, 3 * min, "timeout"),
            backoff("wss://gone.example.org", 412, 19, 55 * min, "dns")
        ]
    }))
    .unwrap()
}

/// The last backup failed.
pub(in crate::render) fn failed_backup() -> BackupDoc {
    let hour = 3_600_000;
    serde_json::from_value(json!({
        "format": "bigbrotr.status.backup/1", "ok": true, "as_of_ms": NOW, "target": "s3",
        "last_ok_ms": NOW - 31 * hour, "last_ok": "2027-05-11T0140Z", "running": null,
        "run": {
            "state": "failed", "backup": "2027-05-12T0140Z", "started_ms": NOW - 7 * hour, "ended_ms": NOW - 7 * hour,
            "error": "clickhouse: BACKUP of events/202705: the target answered HTTP 403 AccessDenied; the last complete backup stays"
        },
        "verify_run": {
            "state": "done", "backup": "2027-05-11T0140Z", "started_ms": NOW - 30 * hour,
            "ended_ms": NOW - 30 * hour, "error": null
        },
        "cycle": { "cycle": 3, "done": 41, "total": 112 }, "last_failure_ms": null, "failures": 0, "failed": [],
        "fix": ["bigbrotr backup run"]
    }))
    .unwrap()
}

/// The reference screens of `status`.
pub(in crate::render) fn references() -> Vec<Reference> {
    let relay_command = "bigbrotr status relay wss://relay.example.org";
    let far_command = format!("{relay_command}/{}", "a".repeat(176));
    let first = |name, doc: &StatusDoc| Reference::new(name, "bigbrotr status", doc, status);
    let mut all = vec![
        first("status/status", &first_screen()),
        first("status/first-start", &first_start()),
        first("status/paused", &paused()),
        first("status/stale", &stale()),
        first("status/largest", &largest_first_screen()),
    ];
    for (name, doc) in [
        ("status/collect", stages()),
        ("status/collect-largest", largest_stages()),
    ] {
        all.push(Reference::new(
            name,
            "bigbrotr status collect",
            &doc,
            collect,
        ));
    }
    for (name, doc) in [
        ("status/history", slow_history()),
        ("status/history-with-credit", history_with_credit()),
        ("status/history-largest", largest_history()),
    ] {
        all.push(Reference::new(
            name,
            "bigbrotr status history",
            &doc,
            history,
        ));
    }
    for (name, doc) in [
        ("status/disk", full_disk()),
        ("status/disk-largest", largest_disk()),
    ] {
        all.push(Reference::new(name, "bigbrotr status disk", &doc, disk));
    }
    all.push(Reference::new(
        "status/relay",
        relay_command,
        &one_relay(),
        relay,
    ));
    all.push(Reference::new(
        "status/relay-largest",
        far_command,
        &largest_relay(),
        relay,
    ));
    for (name, doc) in [
        ("status/relays", out_of_live()),
        ("status/relays-largest", largest_relays()),
    ] {
        all.push(Reference::new(
            name,
            "bigbrotr status relays",
            &doc,
            relays_part,
        ));
    }
    for (name, doc) in [
        ("status/backup", failed_backup()),
        ("status/backup-largest", largest_backup()),
    ] {
        all.push(Reference::new(
            name,
            "bigbrotr status backup",
            &doc,
            backup_part,
        ));
    }
    for (name, doc) in [
        ("status/census", census_doc()),
        ("status/census-largest", largest_census()),
    ] {
        all.push(Reference::new(
            name,
            "bigbrotr status census",
            &doc,
            census::status,
        ));
    }
    all
}

// render::status_first_start. Property: for the first 24 hours of the record, and while nothing is in it, the screen
// has its own form: the verdict says it, `seen` its start, and `try` three commands; after them neither. Source of
// truth: the rule in words of docs/spec/cli.md#status.
#[test]
fn status_first_start() {
    let doc = first_start();

    let mut later = doc.clone();
    let hour = 3_600_000;
    for (age, first) in [
        (24 * hour - 1, true),
        (24 * hour, false),
        (25 * hour, false),
    ] {
        later.seen.as_mut().unwrap().since_ms = later.as_of_ms - age;
        let text = status(&later, &TTY);
        assert_eq!(text.contains("\ntry "), first, "{age}: {text}");
        assert_eq!(text.contains("first start"), first, "{age}: {text}");
        assert_eq!(text.contains("\nmore "), !first, "{age}: {text}");
    }

    let mut empty = doc;
    empty.seen = None;
    let text = status(&empty, &TTY);
    assert!(text.starts_with("verdict   ok · first start\n"), "{text}");
    assert!(text.contains("\nseen      nothing yet\n"), "{text}");
    assert!(text.contains("\ntry       bigbrotr relay list\n"), "{text}");
}

// render::dedupe_map_line (#2126). Property: the dedupe line ends with the ids of the dedupe map: with its separators
// on a terminal, as the last cell of its record and as a bare number in a pipe. Source of truth:
// docs/spec/flow.md#status (the example, "In a pipe a stage is one record"), docs/spec/cli.md#output.
#[test]
fn dedupe_map_line() {
    let of = |style: &Style| {
        let text = collect(&stages(), style);
        let rest = text.split_once("\ndedupe").unwrap().1;
        rest.split_once("\nwriter").unwrap().0.to_owned()
    };
    let tty = of(&TTY);
    assert!(tty.ends_with(" map 6,120,334 ids"), "{tty}");
    let pipe = of(&PIPE);
    assert!(pipe.ends_with("\tmap 6120334 ids"), "{pipe}");
    assert!(!pipe.contains('\n'), "{pipe}");
}

/// The largest count of 13 digits: more than a record of every event of Nostr has.
const LARGEST: u64 = 9_999_999_999_999;

/// The first screen with every line at its longest: five alerts, the largest counts, a cap of `"999TB"`.
fn largest_first_screen() -> StatusDoc {
    let mut doc: StatusDoc = golden("status");
    let alert = |name: &str, value: &str| Alert {
        name: name.to_owned(),
        severity: AlertSeverity::Critical,
        since_ms: 1,
        value: value.to_owned(),
        fix: vec![
            "bigbrotr config env && docker compose up -d".to_owned(),
            format!(
                "bigbrotr relay show wss://relay.example.org/{}",
                "a".repeat(176)
            ),
        ],
        doc: "https://bigbrotr.com/docs/0.6/alerts".to_owned(),
    };
    doc.alerts = Some(vec![
        alert("CollectionPaused", &"a value of many words ".repeat(12)),
        alert("BackupVerifyFailed", "x"),
        alert("HistoryCreditZero", "x"),
        alert("TextIndexStopped", "x"),
        alert("RecordPartBroken", "x"),
    ]);
    doc.warnings.clone_from(&doc.alerts);
    let ended = doc.alerts_ended.as_mut().unwrap();
    *ended = vec![ended[0].clone(); 5];
    let u32s = u32::MAX;
    let collect = doc.roles.collect.as_mut().unwrap();
    collect.state = RoleState::Stale;
    collect.heartbeat_age_s = LARGEST;
    let r = &mut collect.relays;
    (r.live, r.connecting, r.backoff, r.paused) = (u32s, u32s, u32s, u32s);
    (r.refusing, r.beyond_live_budget) = (u32s, u32s);
    (r.history, r.history_done) = (u32s, u32s);
    collect.history.days_left = Some(u32s);
    collect.ingest.events_per_s = 1e13;
    let c = &mut doc.roles.census.as_mut().unwrap().relays;
    let most = Some(u32s);
    (c.up, c.flaky, c.down, c.unknown, c.refusing) = (most, most, most, most, most);
    doc.lag.live_p95_s = Some(1e9);
    let seen = doc.seen.as_mut().unwrap();
    (seen.events, seen.sightings, seen.relays) = (LARGEST, LARGEST, u32s);
    (seen.events_today, seen.events_yesterday) = (LARGEST, LARGEST);
    let traffic = doc.traffic.as_mut().unwrap();
    traffic.cap_bytes = 999_000_000_000_000;
    traffic.month_bytes = Some(998_900_000_000_000);
    traffic.cap_reached_ms = Some(doc.as_of_ms + 1);
    let disk = &mut doc.disk;
    (disk.used_bytes, disk.volume_bytes) = (999_000_000_000_000, 999_000_000_000_000);
    let memory = &mut doc.memory;
    for m in [
        &mut memory.collect,
        &mut memory.clickhouse,
        &mut memory.postgres,
    ] {
        m.used_bytes = Some(m.limit_bytes);
    }
    let backup = doc.backup.as_mut().unwrap();
    backup.verify.last_failure_ms = Some(1);
    (backup.verify.cycle_done, backup.verify.cycle_total) = (u32s, u32s);
    for d in [&mut doc.notify, &mut doc.heartbeat] {
        *d = Some(Delivery {
            on: true,
            last_sent_ms: Some(1),
            last_error: Some("no answer in 10 s ".repeat(9)),
        });
    }
    doc
}

/// The stage table with a derived cell of four tables and each count at 13 digits, or at the largest of its type.
fn largest_stages() -> CollectDoc {
    let mut doc = stages();
    let st = doc.stages.as_mut().unwrap();
    let u32s = u32::MAX;
    let s = &mut st.sockets;
    (s.live, s.out_of_live, s.history_requests) = (u32s, u32s, u32s);
    (s.live_bytes_per_s, s.history_bytes_per_s, s.read_pause_s) = (1e13, 1e13, 1e9);
    let h = &mut st.hosts;
    (h.paused, h.refusing_24h, h.hosts, h.holding) = (u32s, u32s, u32s, u32s);
    (st.permits.live_bytes, st.permits.history_bytes) = (LARGEST, LARGEST);
    (st.admission.queue_bytes, st.admission.received_per_s) = (LARGEST, 1e13 - 1.0);
    (st.admission.oldest_ms, st.dedupe.oldest_ms) = (LARGEST, LARGEST);
    (st.dedupe.fallback, st.dedupe.entries) = (u32s, Some(LARGEST));
    (st.writer.hot_months, st.writer.cold_bytes) = (u32s, LARGEST);
    (st.wanted.oldest_ms, st.wanted.fetch_per_s) = (LARGEST, 1e13 - 1.0);
    st.derived.tables = ["id_index", "tags", "by_time", "by_author"]
        .map(str::to_owned)
        .to_vec();
    doc.epoch = i64::try_from(LARGEST).ok();
    (doc.credit_bytes, doc.marked_days) = (1, LARGEST);
    doc.collect.as_mut().unwrap().governor.wanted = LARGEST;
    doc.limits.wanted_max = LARGEST;
    for m in [&mut doc.memory.clickhouse, &mut doc.memory.postgres] {
        m.used_bytes = Some(m.limit_bytes);
    }
    doc
}

fn largest_census() -> CensusStatusDoc {
    let mut doc = census_doc();
    let r = &mut doc.registry;
    (r.relays, r.candidates, r.expired, r.aliases) = (LARGEST, LARGEST, LARGEST, LARGEST);
    for pair in &mut doc.relays {
        pair.relays = LARGEST;
    }
    let a = &mut doc.active;
    (a.addresses, a.addresses_cdn) = (LARGEST, LARGEST);
    (a.limited_rounds_24h, a.limited_relays_24h) = (LARGEST, LARGEST);
    (doc.dormant.addresses, doc.dormant.addresses_cdn) = (LARGEST, LARGEST);
    for n in &mut doc.networks {
        (n.up, n.flaky, n.down, n.unknown) = (LARGEST, LARGEST, LARGEST, LARGEST);
        (n.refusing, n.dormant, n.open_p50_ms) = (LARGEST, LARGEST, Some(u32::MAX));
    }
    let day = &mut doc.last_24h;
    (day.discovered, day.validated, day.aliases_found) = (LARGEST, LARGEST, LARGEST);
    (day.went_down, day.came_back) = (LARGEST, LARGEST);
    let most = Some(LARGEST);
    let p = &mut doc.probe;
    p.on = true;
    (
        p.relays_24h,
        p.ok_24h,
        p.fail_24h,
        p.skip_24h,
        p.unknown_24h,
    ) = (most, most, most, most, most);
    let p = &mut doc.publish;
    p.on = true;
    (p.events, p.acknowledged, p.waiting) = (most, most, most);
    doc.checks.canary_now[0] = format!("wss://relay.example.org/{}", "a".repeat(176));
    doc.round.as_mut().unwrap().status = RoundStatus::Unknown;
    doc
}

fn largest_history() -> HistoryDoc {
    let mut held = slow_history();
    (held.wanted, held.wanted_max) = (LARGEST, LARGEST);
    held.held_by = vec![Input::Transfer];
    // Live alone uses the rest of the month: the longest sentence.
    held.transfer = Some(DayTransfer {
        today_bytes: LARGEST,
        quota_bytes: 0,
        month_bytes: LARGEST,
        cap_bytes: 999_000_000_000_000,
        next_quota_ms: Some(NOW),
    });
    held
}

/// The oldest reading there is, with a collect that does not run.
fn largest_disk() -> DiskDoc {
    let mut doc = full_disk();
    doc.months.as_mut().unwrap().count = LARGEST;
    doc.governor_tick_ms = 0;
    doc.days_to_history_guard = Some(u32::MAX);
    let c = doc.collect.as_mut().unwrap();
    (c.state, c.heartbeat_age_s) = (RoleState::Stale, LARGEST);
    doc
}

fn largest_relay() -> RelayDoc {
    let mut far = one_relay();
    far.url = format!("wss://relay.example.org/{}", "a".repeat(176));
    far.socket = "backoff".to_owned();
    (far.attempts, far.relay, far.wanted) = (i32::MAX, i32::MAX, Some(i32::MAX));
    far.last_error = Some("a cause of many words ".repeat(12));
    far.invalid =
        Some(json!({ "id": LARGEST, "signature": LARGEST, "filter": LARGEST, "size": LARGEST }));
    let h = &mut far.host;
    (h.requests_today, h.relay_connections_hour) = (i64::MAX, i64::MAX);
    (h.host_connections_hour, h.refusals_today) = (i64::MAX, i64::MAX);
    h.paused_until_ms = Some(NOW);
    far.next_attempt_ms = Some(NOW + 86_400_000);
    far.depth_limit = Some(NOW / 1_000);
    far
}

fn largest_relays() -> RelaysDoc {
    let (mut doc, far) = (out_of_live(), largest_relay());
    (doc.collect, doc.heartbeat_age_s) = (Some(RoleState::Stale), Some(LARGEST));
    doc.revisit[0].url.clone_from(&far.url);
    let paused = &mut doc.paused[0];
    paused.host = "h".repeat(253);
    paused.reasons = vec!["rate-limited".to_owned(); 8];
    let backoff = &mut doc.backoff[0];
    backoff.url = far.url;
    (backoff.reason, backoff.attempts) = (far.last_error, i32::MAX);
    doc
}

fn largest_backup() -> BackupDoc {
    let mut doc = failed_backup();
    doc.running = Some(Running {
        command: "bigbrotr backup verify --all".to_owned(),
        backup: Some("2027-05-12T0140Z".to_owned()),
        started_ms: NOW - 86_400_000,
    });
    doc.verify_run = doc.run.clone();
    doc.failures = LARGEST;
    doc.last_failure_ms = Some(NOW);
    doc.failed = vec![FailedProof {
        table: "events".to_owned(),
        partition: "p".repeat(200),
        backup: "2027-05-12T0140Z".to_owned(),
        at_ms: NOW,
        detail: largest_relay().last_error,
    }];
    doc
}

// render::long_groups_are_cut. Property: on a terminal a group of `status relays` shows its first 10 relays, the count of
// all and that of the rest, with the command that gives each one; a pipe has one record for each; exactly 10 have no
// rest, and an empty group says `none`. Source of truth: docs/spec/cli.md#status (the table "Parts").
#[test]
fn long_groups_are_cut() {
    let mut doc = out_of_live();
    let one = doc.backoff[0].clone();
    (doc.revisit, doc.paused) = (Vec::new(), Vec::new());
    for (n, more) in [(10, false), (1_011, true)] {
        doc.backoff = vec![one.clone(); n];
        let tty = relays_part(&doc, &TTY);
        assert!(
            tty.starts_with("revisit   none\npaused    none\nbackoff   1"),
            "{tty}"
        );
        assert_eq!(tty.matches(&one.url).count(), 10);
        let rest = "\n  1,001 more: bigbrotr status relays --json\n";
        assert_eq!(tty.contains(rest), more, "{tty}");
        let pipe = relays_part(&doc, &PIPE);
        assert_eq!(pipe.matches("\nbackoff\twss://").count(), n);
    }
}

// render::stage_cells_never_touch. Property: in each line of the table two cells have a space between them, at the
// normal counts and at the largest: the character before the first of each column is a space. Source of truth: the
// columns of the header line.
#[test]
fn stage_cells_never_touch() {
    let normal = collect(&stages(), &TTY);
    let header = normal.lines().find(|l| l.starts_with("STAGE")).unwrap();
    let columns = ["IN FLIGHT", "OLDEST", "RATE", "USE"].map(|c| header.find(c).unwrap());
    for doc in [stages(), largest_stages()] {
        let text = collect(&doc, &TTY);
        let table: Vec<&str> = text
            .lines()
            .skip_while(|l| !l.starts_with("STAGE"))
            .take_while(|l| !l.is_empty())
            .collect();
        assert!(table.len() > 12, "{text}");
        for line in table {
            let cells: Vec<char> = line.chars().collect();
            for column in columns {
                assert!(
                    cells.get(column - 1).is_none_or(|c| *c == ' '),
                    "{column}: {line}"
                );
            }
        }
    }
    let four = collect(&largest_stages(), &TTY);
    for table in ["id_index", "tags", "by_time", "by_author"] {
        assert!(four.contains(table), "{table}: {four}");
    }
}

// render::status_texts_say_received. Property: the texts name the events that relays send `received`, and say what the
// dedupe map answered; no `copies`, `cps` or `in RAM`. Source of truth: docs/spec/README.md#vocabulary.
#[test]
fn status_texts_say_received() {
    for screen in references() {
        for style in [TTY, PIPE] {
            let text = screen.text(&style);
            for old in ["copies", "cps", "in RAM"] {
                assert!(!text.contains(old), "{}: {old} in {text}", screen.name);
            }
        }
    }
    let text = collect(&stages(), &PIPE);
    assert!(text.contains("\t27970 events received/s\t"), "{text}");
    assert!(
        text.contains("\tanswered by the dedupe map 99.6 %\t"),
        "{text}"
    );
}

// render::marks_three_ways. Property: each of the thirteen marks prints as itself on a terminal, as its word or as
// nothing in a pipe, and in ASCII with no UTF-8 locale; only the mark has a color. A bar is ten cells of `█` and `▁`: a
// cell for each tenth that has begun, the last one only at the limit. Source of truth: "Marks" of
// docs/spec/cli.md#first-screen, read as text.
#[test]
fn marks_three_ways() {
    let spec = super::super::examples::spec("cli.md");
    let line = spec
        .lines()
        .find(|l| l.starts_with("Marks: thirteen"))
        .unwrap();
    let ascii_of = &line[line.find("In ASCII the marks are ").unwrap()..];
    let ascii: Vec<&str> = ascii_of.split('`').skip(1).step_by(2).take(13).collect();
    let order = [
        '●', '◐', '○', '◌', '✓', '!', '✗', '·', '→', '…', '—', '█', '▁',
    ];
    assert_eq!(Mark::ALL.map(Mark::symbol), order);
    let words = [
        "", "", "", "", "ok", "warning:", "error:", "", "->", "", "—", "", "",
    ];
    for (((mark, symbol), ascii), word) in Mark::ALL.into_iter().zip(order).zip(ascii).zip(words) {
        assert!(line.contains(&format!("`{symbol}`")), "{symbol}");
        assert_eq!(mark.show(&TTY), symbol.to_string());
        assert_eq!(mark.show(&PIPE), word, "{symbol}");
        assert_eq!(super::super::ascii(&mark.show(&TTY)), ascii, "{symbol}");
        let color = mark.show(&Style { color: true, ..TTY });
        assert!(
            color == symbol.to_string() || color.ends_with(&format!("m{symbol}\x1b[0m")),
            "{color:?}"
        );
    }

    let mut doc = stages();
    for (used, bar) in [
        (0, "▁▁▁▁▁▁▁▁▁▁ 0 %"),
        (1, "█▁▁▁▁▁▁▁▁▁ 0 %"),
        (15_200_000, "█▁▁▁▁▁▁▁▁▁ 10 %"),
        (151_999_999, "█████████▁ 99 %"),
        (152_000_000, "██████████ 100 %"),
        (304_000_000, "██████████ 200 %"),
    ] {
        doc.stages.as_mut().unwrap().permits.live_bytes = used;
        let text = collect(&doc, &TTY);
        let row = text.lines().find(|l| l.starts_with("permits")).unwrap();
        assert!(row.contains(bar), "{used}: {row}");
        assert!(!collect(&doc, &PIPE).contains(['█', '▁']));
    }
}

/// Every group of facts of `text` that starts with `label`.
fn lines_of<'a>(text: &'a str, label: &str) -> Vec<&'a str> {
    text.lines().filter(|l| l.starts_with(label)).collect()
}

// Property: of the eight jobs of maintain the line names the next two of `backup`, `verify`, `compaction` and `scrub`, in
// the order of the document, with a backup target and with none; a job that is due says so; with no job at all none is
// planned. Source of truth: the line `maintain` of docs/spec/cli.md#status, docs/spec/code.md#maintain-jobs.
#[test]
fn the_next_two_jobs_of_maintain() {
    let line = |jobs: &[(&str, i64)]| {
        let mut doc = first_screen();
        let now = doc.as_of_ms;
        let next = jobs.iter().map(|(job, minutes)| NextJob {
            job: (*job).to_owned(),
            at_ms: now + minutes * 60_000,
        });
        doc.roles.maintain.as_mut().unwrap().next = next.collect();
        let text = status(&doc, &TTY);
        let lines = lines_of(&text, "maintain");
        lines[0]
            .split_once("  next: ")
            .unwrap_or(("", lines[0]))
            .1
            .to_owned()
    };
    let six = [
        ("day_checks", 3),
        ("relay_map", 130),
        ("backup", 130),
        ("backup_verify", 160),
        ("compaction", 160),
        ("scrub", 160),
    ];
    assert_eq!(line(&six), "backup in 2 h 10 min · verify in 2 h 40 min");
    let no_target = [six[0], ("scrub", -1), six[1], six[4]];
    assert_eq!(line(&no_target), "scrub due now · compaction in 2 h 40 min");
    assert!(line(&[]).ends_with("no job is planned"));
}

// Property: a role that does not work says so with its mark, the age of its last tick and the command that starts it, and
// that its numbers are its last; a collect with no tick has `no state`, never 0 relays. Source of truth: docs/spec/cli.md#first-screen (rules 3 and 4) and the line
// `collect` of docs/spec/cli.md#status.
#[test]
fn a_role_that_does_not_run_has_its_fix() {
    let with = |edit: &dyn Fn(&mut Option<CollectStatus>)| {
        let mut doc = first_screen();
        edit(&mut doc.roles.collect);
        status(&doc, &TTY)
    };
    let fix = "\n          fix: docker compose up -d collect\n";
    let never = with(&|c| *c = None);
    assert!(
        never.contains(&format!(
            "\ncollect   ◌ no state  collect has not given a first tick yet{fix}census "
        )),
        "{never}"
    );
    assert_eq!(lines_of(&never, "history"), Vec::<&str>::new());
    let stale = with(&|c| {
        let c = c.as_mut().unwrap();
        (c.state, c.heartbeat_age_s) = (RoleState::Stale, 31);
    });
    assert!(
        stale.contains(
            "\ncollect   ○ stale     last tick 31 s ago, its last numbers:\n                      1,642 of 1,812"
        ),
        "{stale}"
    );
    assert!(stale.contains(fix), "{stale}");
    // The oldest start is of a role that runs: a stale one is up no more.
    let mut doc = first_screen();
    doc.roles.collect.as_mut().unwrap().state = RoleState::Stale;
    doc.roles.census = None;
    doc.roles.maintain = None;
    assert!(!status(&doc, &TTY).contains("· up "));
}

// Property: a record of one relay and one event reads as one, and an empty registry as none, not as an unread value.
// Source of truth: the counts of the documents, and the nouns written here.
#[test]
fn a_record_of_one_relay() {
    let mut doc = first_start();
    let r = &mut doc.roles.collect.as_mut().unwrap().relays;
    (r.live, r.connecting, r.history, r.history_done) = (1, 0, 1, 0);
    let seen = doc.seen.as_mut().unwrap();
    (seen.events, seen.sightings, seen.relays) = (1, 1, 1);
    let text = status(&doc, &TTY);
    for line in [
        "\ncollect   ● running   1 of 1 relay live\n",
        "\nseen      1 event · 1 sighting · on 1 relay\n",
        "\nhistory   0 of 1 relay done\n",
    ] {
        assert!(text.contains(line), "{line:?}: {text}");
    }
    let r = &mut doc.roles.collect.as_mut().unwrap().relays;
    (r.live, r.history) = (0, 0);
    let text = status(&doc, &TTY);
    assert!(
        text.contains("\ncollect   ● running   0 of 0 relays live\n"),
        "{text}"
    );
    assert!(text.contains("\nhistory   no relay to ask\n"), "{text}");

    let mut none = census_doc();
    let r = &mut none.registry;
    (r.relays, r.candidates, r.expired, r.aliases) = (0, 1, 0, 1);
    none.relays.clear();
    none.round = None;
    none.last_check_ms = None;
    none.checks.canary_now.clear();
    let text = census::status(&none, &TTY);
    for line in [
        "\nregistry  0 relays · 1 candidate waiting · 0 expired · 1 alias\n",
        "· no check yet\n                      no round has ended yet · ",
        "\nblocked   0 relays\n",
        "\ncanary    pool of 9\n",
    ] {
        assert!(text.contains(line), "{line:?}: {text}");
    }
}

// Property: what a person can do about each input that holds history is a command, and no input that was not read is
// marked ok. Source of truth: docs/spec/flow.md#governor (the inputs), the one way to apply a configuration change of
// docs/spec/config.md#reload.
#[test]
fn each_hold_has_its_fix() {
    let mut doc = slow_history();
    doc.transfer = Some(DayTransfer {
        today_bytes: 80_000_000_000,
        quota_bytes: 80_000_000_000,
        month_bytes: 900_000_000_000,
        cap_bytes: 2_000_000_000_000,
        next_quota_ms: Some(NOW + 86_400_000),
    });
    for (input, fix) in [
        (Input::Parts, "bigbrotr config check"),
        (Input::Merges, "bigbrotr config check"),
        (Input::Delayed, "bigbrotr config check"),
        (Input::Chain, "bigbrotr status collect"),
        (Input::Wanted, "bigbrotr status collect"),
        (Input::Disk, "bigbrotr status disk"),
        (Input::Cold, "bigbrotr config check"),
        (
            Input::Transfer,
            "bigbrotr config env && docker compose up -d",
        ),
    ] {
        doc.held_by = vec![input];
        let text = history(&doc, &PIPE);
        assert_eq!(
            lines_of(&text, "fix\t"),
            [format!("fix\t{fix}")],
            "{input:?}: {text}"
        );
        let marked = text.lines().filter(|l| l.ends_with("\twarning:")).count();
        assert_eq!(marked, 1, "{input:?}: {text}");
    }
    let transfer = history(&doc, &TTY);
    assert!(
        transfer.contains("  transfer    80 GB today (history waits at 80 GB) !\n"),
        "{transfer}"
    );
    doc.held_by.clear();
    (doc.parts_max, doc.merge_pool_share, doc.cold_bytes) = (None, None, None);
    let text = history(&doc, &PIPE);
    for input in ["parts max", "merges", "cold rows"] {
        let row = lines_of(&text, &format!("{input}\t"));
        assert!(
            row[0].contains("\tnot read\t") && !row[0].ends_with("ok"),
            "{row:?}"
        );
    }
}
