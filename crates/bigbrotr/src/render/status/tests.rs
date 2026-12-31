//! The reference screens of `bigbrotr status`, at the ordinary state, at a failure and at the largest counts, and what
//! the texts do that no single screen shows.
#![allow(clippy::unwrap_used)]

use bigbrotr_census::status::{CensusStatusDoc, NoRelay, Publish, PublishRelay, RoundStatus};
use bigbrotr_core::doc::{
    Alert, AlertSeverity, Broken, CollectStatus, Delivery, HistoryWaits, Imported, Missing,
    MissingWord, NetworkPace, NextJob, NoLiveRelays, OpenPrune, Pending, PresentLeft, RefetchEnded,
    RefetchOpen, Refetches, RoleState, Sightings, StatusDoc,
};
use bigbrotr_store::ops::APPLY;
use bigbrotr_store::pg::rows::governor::Guard;
use bigbrotr_store::pg::rows::job::TargetRoom;
use bigbrotr_store::pg::rows::seen::Seen;
use serde_json::{Value, json};

use super::super::census::{self, tests::example as census_doc};
use super::super::examples::{cli_status, golden};
use super::super::mark::Mark;
use super::super::screen::{WIDTH, width};
use super::super::screens::{DETAIL, PIPE, Reference, TTY};
use super::*;
use crate::alerts::{Part, RULES, rule as rule_of};
use crate::cli::Style;
use crate::config::DiskFreeMin;
use crate::status::backup::{BackupDoc, FailedProof, RefusedRun, Running};
use crate::status::parts::{
    CollectDoc, DayTransfer, DiskDoc, Fires, HistoryDoc, Input, Parts as _, StageLimits, TableUse,
};
use crate::status::relays::RelaysDoc;
use crate::status::tests::{NOW, at, derived, firing, governor, monitor_only, part, rows};
use crate::status::{CollectNow, PRUNE, RelayNow, build};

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
        { "id": "heartbeat", "state": "off", "fix": fix },
        { "id": "ranking", "state": "off", "fix": fix }
    ]);
    let roles = &mut doc["roles"];
    for role in ["collect", "census", "maintain"] {
        roles[role]["since_ms"] = json!(since);
    }
    let collect = &mut roles["collect"];
    collect["relays"] = json!({
        "live": 412, "beyond_live_budget": 0, "beyond_traffic": 0, "no_live": { "auth_required": 0, "blocked": 0, "broad_filters_refused": 0 }, "connecting": 1380, "first_dial": 1380, "first_dial_s": 93, "spent": 20, "backoff": 0, "paused": 0, "refusing": 0,
        "history": 1812, "history_done": 0, "history_begun": 0
    });
    collect["ingest"]["events_per_s"] = json!(61.2);
    for key in ["days_left", "end"] {
        collect["history"][key] = Value::Null;
    }
    roles["census"]["last_check_ms"] = Value::Null;
    roles["maintain"]["next"] = json!([{ "job": "compaction", "at_ms": now + 58 * 60_000 }]);
    doc["stored"] = json!(7_204);
    doc["seen"] = json!({
        "events": 7_204, "relays": 398, "since_ms": since, "events_today": 7_204, "events_yesterday": 0
    });
    doc["sightings"] = json!({
        "count": 31_880, "count_at_most": null, "relays": 398, "first_seen_ms": since + 1_000, "last_seen_ms": since + 119_000,
        "span_s": 118, "as_of": null, "so_far_ms": now, "missing": {}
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

/// A refetch that runs, with two kinds behind it, and one that ended two days ago.
fn refetching() -> StatusDoc {
    let mut doc = first_screen();
    let maintain = doc.roles.maintain.as_mut().unwrap();
    maintain.refetch = Some(Refetches {
        open: Some(RefetchOpen {
            kind: 30_023,
            started_ms: Some(doc.as_of_ms - 86_400_000),
            events: Some(481_220),
            done: 120_000,
            no_holder: 2_317,
        }),
        behind: vec![1, 0],
        ended: Some(RefetchEnded {
            kind: 7,
            ended_ms: doc.as_of_ms - 2 * 86_400_000,
            events: 9_012,
            raised: 9_000,
            not_served: 10,
            no_holder: 2,
        }),
    });
    doc
}

/// A statistic failed three times in 2 h 50 min, another one waits behind it, and the next try is in 17 min.
fn a_statistic_failed() -> StatusDoc {
    let mut doc = first_screen();
    let failed = |table: &str, waits_for: Value, months: Value| {
        json!({ "table": table, "waits_for": waits_for, "why": "memory", "reason": "there was not enough memory for it",
                "months": months, "since_ms": doc.as_of_ms - 10_200_000, "tries": 3, "tried_ms": doc.as_of_ms - 2_580_000,
                "next_ms": doc.as_of_ms + 1_020_000 })
    };
    let failed = json!([
        failed("overlap", Value::Null, json!(["2027-04"])),
        failed("replication_month", "overlap".into(), json!([]))
    ]);
    let value = "overlap failed for 2 h 50 min: there was not enough memory for it".to_owned();
    doc.roles.maintain.as_mut().unwrap().failed = serde_json::from_value(failed).unwrap();
    let fix = fix_of("StatisticFailed", &value);
    doc.verdict.state = VerdictState::Warn;
    doc.verdict.reason = Some("StatisticFailed".to_owned());
    doc.verdict.value = Some(value.clone());
    doc.verdict.fix.clone_from(&fix);
    doc.warnings = Some(vec![Alert {
        name: "StatisticFailed".to_owned(),
        severity: AlertSeverity::Warn,
        since_ms: doc.as_of_ms - 3_000_000,
        value,
        fix,
        doc: "https://bigbrotr.com/docs/0.5/alerts#statistic-failed".to_owned(),
    }]);
    doc
}

/// The fix of `rule` that fires with `value`.
fn fix_of(rule: &str, value: &str) -> Vec<String> {
    alerts::fix(alerts::rule(rule).unwrap(), &firing(rule, value))
}

/// The roles gave no tick for an hour, so none is compared with the file, and an alert stands beside them.
fn stale() -> StatusDoc {
    let mut doc: StatusDoc = golden("status");
    let hour = 3_600;
    let roles = &mut doc.roles;
    let c = roles.collect.as_mut().unwrap();
    (c.state, c.heartbeat_age_s, c.config_applied) = (RoleState::Stale, hour, None);
    let c = roles.census.as_mut().unwrap();
    (c.state, c.heartbeat_age_s, c.config_applied) = (RoleState::Stale, hour + 60, None);
    let v = roles.serve.as_mut().unwrap();
    (v.state, v.heartbeat_age_s, v.config_applied) = (RoleState::Stale, hour + 180, None);
    let m = roles.maintain.as_mut().unwrap();
    (m.state, m.heartbeat_age_s, m.config_applied) = (RoleState::Stale, hour + 120, None);
    doc.config_applied = None;
    let alert = doc.alerts.as_mut().unwrap().remove(1);
    doc.verdict.state = VerdictState::Fail;
    doc.verdict.reason = Some(alerts::ROLE_DOWN.to_owned());
    let old = |role: &str, s: u64| format!("{role} status row {s} s old");
    let old = [
        old("collect", hour),
        old("census", hour + 60),
        old("maintain", hour + 120),
        old("serve", hour + 180),
    ];
    doc.verdict.value = Some(old.join(", "));
    doc.verdict.fix = fix_of(alerts::ROLE_DOWN, doc.verdict.value.as_deref().unwrap());
    doc.alerts = Some(vec![alert]);
    doc
}

/// Every role works and one warning fires, which the verdict names; the last run of the ranking did not converge.
fn warned() -> StatusDoc {
    let mut doc = first_screen();
    let last = json!({ "run": 413, "as_of": "2027-05-17", "passes": 256, "converged": false });
    let rank = json!({ "state": "ready", "in_force": 412, "last": last, "over": null });
    doc.roles.maintain.as_mut().unwrap().rank = serde_json::from_value(rank).unwrap();
    let fix = vec![
        "bigbrotr status collect -v".to_owned(),
        "bigbrotr status history".to_owned(),
    ];
    doc.verdict.state = VerdictState::Warn;
    doc.verdict.reason = Some("PartsHigh".to_owned());
    doc.verdict.value = Some("parts 312".to_owned());
    doc.verdict.fix.clone_from(&fix);
    doc.warnings = Some(vec![Alert {
        name: "PartsHigh".to_owned(),
        severity: AlertSeverity::Warn,
        since_ms: doc.as_of_ms - 900_000,
        value: "parts 312".to_owned(),
        fix,
        doc: "https://bigbrotr.com/docs/0.5/alerts#parts-high".to_owned(),
    }]);
    doc
}

/// After a restore, which brings no key of the ranking: the new run is due since a minute before.
fn restored() -> StatusDoc {
    let mut doc = first_screen();
    let due = doc.as_of_ms - 60_000;
    let last = json!({ "run": 412, "as_of": "2027-05-16", "passes": 84, "converged": true });
    let rank = json!({ "state": "computed_anew", "in_force": null, "last": last, "over": null, "due_ms": due });
    doc.roles.maintain.as_mut().unwrap().rank = serde_json::from_value(rank).unwrap();
    doc
}

/// Collect lives and gives no tick, because PostgreSQL holds a write; what it wrote before holds a value that it never
/// writes. No rule reads a value of a collect that is late, so none waits to fire.
fn late_collect() -> StatusDoc {
    let mut doc = first_screen();
    let c = doc.roles.collect.as_mut().unwrap();
    (c.state, c.heartbeat_age_s) = (RoleState::Late, 47);
    c.held_by = Some("chain".to_owned());
    doc.verdict.state = VerdictState::Warn;
    doc.verdict.reason = Some(alerts::ROLE_LATE.to_owned());
    let value = "collect late 47 s: a write takes long";
    doc.verdict.fix = fix_of(alerts::ROLE_LATE, value);
    doc.verdict.value = Some(value.to_owned());
    doc.lag.live_p95_s = Some(16.8);
    let c = doc.roles.collect.as_mut().unwrap();
    (c.relays.history_done, c.history.days_left) = (c.relays.history, None);
    let wrong = "relays.history_done 1813 is above relays.history 1812";
    doc.wrong_values = Some(vec![wrong.to_owned()]);
    doc
}

/// The first screen after an edit of the file that no role runs yet.
fn not_applied() -> StatusDoc {
    let mut doc = first_screen();
    doc.config_hash = Some("7a1d0e4b".to_owned());
    (doc.config_applied, doc.generated_current) = (Some(false), Some(false));
    doc.config_fix = Some(vec![
        "bigbrotr config env".to_owned(),
        "docker compose up -d".to_owned(),
    ]);
    let with_serve: StatusDoc = golden("status");
    let r = &mut doc.roles;
    r.serve = with_serve.roles.serve;
    r.collect.as_mut().unwrap().config_applied = Some(false);
    r.census.as_mut().unwrap().config_applied = Some(false);
    r.serve.as_mut().unwrap().config_applied = Some(false);
    r.maintain.as_mut().unwrap().config_applied = Some(false);
    let left = [
        "collect",
        "census",
        "serve",
        "maintain",
        "clickhouse",
        "postgres",
    ];
    doc.not_applied = Some(left.map(str::to_owned).into());
    doc
}

/// The first screen while the edited file has an error.
fn wrong_file() -> StatusDoc {
    let mut doc = first_screen();
    doc.config_applied = None;
    doc.config_error = Some("line 4: [collect] since: expected a value".to_owned());
    doc.config_fix = Some(vec!["bigbrotr config check".to_owned()]);
    doc
}

/// Maintain was stopped a minute ago: nobody looks.
fn nobody_looks() -> StatusDoc {
    let mut doc = first_start();
    doc.verdict.state = VerdictState::Unknown;
    doc.verdict.value = Some("maintain does not run".to_owned());
    doc.verdict.fix = vec![Service::Maintain.start()];
    let m = doc.roles.maintain.as_mut().unwrap();
    (m.state, m.heartbeat_age_s) = (RoleState::Stopped, 60);
    doc
}

/// The first minutes behind a network that broke at the key; `broken`: it takes no new connection now, `holds`: beside so
/// many.
fn on_a_slow_network(broken: Option<Broken>, holds: Option<u32>) -> StatusDoc {
    let mut doc = first_start();
    let now = doc.as_of_ms;
    // The last quarter of the pace is for the census: 1,380 relays at 1.5 a second, or at 0.75.
    let (pace, first_dial_s) = broken.map_or((2, 920), |_| (1, 1_840));
    doc.roles.collect.as_mut().unwrap().relays.first_dial_s = Some(first_dial_s);
    doc.network = Some(NetworkPace {
        broken,
        connections_per_s: pace,
        connections_per_s_max: 20,
        broke_per_s: Some(20),
        broke_ms: Some(now - 60_000),
        holds,
    });
    doc
}

/// The count of a record with no event, on its first day.
fn nothing_so_far(at_ms: i64) -> Sightings {
    Sightings {
        count: Some(0),
        relays: Some(0),
        so_far_ms: Some(at_ms),
        missing: Missing::default(),
        ..Sightings::none(MissingWord::NotYet)
    }
}

/// The first minute: no relay answers yet.
fn no_answer_yet() -> StatusDoc {
    let mut doc = first_start();
    let now = doc.as_of_ms;
    let c = doc.roles.collect.as_mut().unwrap();
    (c.relays.connecting, c.relays.spent, c.relays.backoff) = (1812, 0, 0);
    (c.relays.live, c.ingest.events_per_s) = (0, 0.0);
    (c.relays.first_dial, c.relays.first_dial_s) = (1812, Some(122));
    (doc.stored, doc.seen, doc.lag.live_p95_s) = (None, None, None);
    doc.sightings = nothing_so_far(now);
    doc.pending = Some(vec![Pending {
        name: NOTHING_LIVE.to_owned(),
        since_ms: now - 40_000,
        fires_ms: now + 560_000,
    }]);
    doc
}

/// Half an hour after the first start: more rows of sightings than a first read counts.
fn first_hours() -> StatusDoc {
    let mut doc = first_start();
    let now = doc.as_of_ms;
    let since = now - 30 * 60_000;
    let c = doc.roles.collect.as_mut().unwrap();
    (c.relays.connecting, c.relays.first_dial, c.relays.backoff) = (0, 0, 1380);
    c.relays.first_dial_s = None;
    c.since_ms = since;
    doc.roles.census.as_mut().unwrap().since_ms = since;
    doc.roles.maintain.as_mut().unwrap().since_ms = since;
    doc.stored = Some(431_220);
    let seen = doc.seen.as_mut().unwrap();
    (seen.events, seen.events_today, seen.since_ms) = (431_220, 431_220, since);
    doc.sightings = Sightings::at_most(15_204_118, now);
    doc
}

/// The first seconds: collect lives, and no role has written a row.
pub(super) fn starting() -> StatusDoc {
    let mut rows = rows(governor(NOW, None));
    rows.governor = None;
    rows.roles.clear();
    let started = at(NOW - 4_000);
    rows.sessions.live.insert("collect".into(), Some(started));
    build(&rows, &derived().limits(), NOW).unwrap().doc
}

/// The documents of the first screen: calm, in the first seconds and hours, paused, and with the largest values.
pub(super) fn documents() -> Vec<(&'static str, StatusDoc)> {
    let mut empty = first_start();
    (empty.stored, empty.seen) = (None, None);
    empty.sightings = nothing_so_far(empty.as_of_ms);
    let mut stale = first_screen();
    if let Some(collect) = &mut stale.roles.collect {
        collect.state = RoleState::Stale;
        collect.heartbeat_age_s = 248;
    }
    // an age over the age of the calendar has no day
    let mut largest = largest_first_screen();
    if let Some(collect) = &mut largest.roles.collect {
        collect.heartbeat_age_s = 999_999_999;
    }
    vec![
        ("first screen", first_screen()),
        ("first seconds", starting()),
        ("first hours", first_start()),
        ("no event yet", empty),
        ("paused", paused()),
        ("stale collect", stale),
        ("largest", largest),
    ]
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
    let mut doc = build(&rows(g), &derived().limits(), NOW)
        .unwrap()
        .collect_part()
        .unwrap();
    // 2026-12-09 10:42:08.212 UTC.
    doc.epoch = Some(1_796_812_928_212);
    doc.lag.chain_s = Some(0.31);
    doc.memory.clickhouse.limit_bytes = 5_488_560_138;
    doc.memory.postgres.limit_bytes = 265_575_491;
    doc.limits = StageLimits {
        bandwidth_bytes_per_s: Some(60_000_000),
        new_connections_per_s: 20,
        wanted_max: 2_308_752,
    };
    doc.sizes.as_mut().unwrap().cold_quota_bytes = 512_000_000;
    doc
}

/// The first hour of `status collect`: no tick yet.
fn no_stages() -> CollectDoc {
    let mut doc = stages();
    (doc.collect, doc.stages, doc.epoch) = (None, None, None);
    doc.sizes = None;
    (doc.lag.chain_s, doc.lag.live_p95_s) = (None, None);
    doc.memory.collect.used_bytes = None;
    doc
}

/// A new event waits 31 s, because of the database.
fn behind() -> CollectDoc {
    let mut doc = stages();
    doc.lag.live_p95_s = Some(31.2);
    let c = doc.collect.as_mut().unwrap();
    c.bottleneck = "engine".to_owned();
    c.history.held_by = Some("database".to_owned());
    doc
}

/// The network takes two connections a second, or with `broken` none now; with `holds`, no more than these at one time.
fn slow_network(broken: Option<Broken>, holds: Option<u32>) -> CollectDoc {
    let mut doc = stages();
    doc.network = on_a_slow_network(broken, holds)
        .network
        .map(|n| NetworkPace {
            broke_ms: Some(doc.as_of_ms - 7_200_000),
            ..n
        });
    doc
}

// Property: with a network that takes no new connection the first sentence of the screen of collect says so, whatever the
// lag of live is, and names IPv4 when that alone broke: with one that is full it leaves the way out to the row `network`, and says no "Nothing to do". Source
// of truth: docs/spec/collect.md#learned-pace, docs/spec/cli.md#first-screen (rule 5).
#[test]
fn a_network_that_takes_nothing_is_the_answer() {
    let first = |holds: Option<u32>, broken| {
        let mut doc = slow_network(None, None);
        let n = doc.network.as_mut().unwrap();
        (n.holds, n.broken) = (holds, broken);
        let text = super::collect(&doc, &TTY);
        let answer = text.split("collect ").next().unwrap().to_owned();
        (
            answer.split_whitespace().collect::<Vec<_>>().join(" "),
            text,
        )
    };
    let (answer, text) = first(Some(320), Some(Broken::All));
    assert!(answer.contains("holds about 320 connections"), "{answer}");
    assert!(!answer.contains("Nothing to do"), "{answer}");
    assert!(text.contains("set [resources] connections = 288"), "{text}");
    let (answer, _) = first(None, Some(Broken::All));
    assert!(answer.contains("takes no new connection now"), "{answer}");
    let (answer, _) = first(None, Some(Broken::V4));
    assert!(
        answer.contains("takes no new connection over IPv4 now"),
        "{answer}"
    );
    let (answer, _) = first(None, None);
    assert!(answer.starts_with("Collect keeps up"), "{answer}");
}

// Property: a collect of less than a minute has no time of a new event, and the screen says that it is not measured yet; that
// none came in the last minute is said when that minute is one of this collect. Source of truth: the times here.
#[test]
fn the_first_minute_is_not_measured() {
    for (age_ms, says, not) in [
        (20_000, "not measured yet", "none came"),
        (60_000, "none came in the last minute", "not measured yet"),
    ] {
        let mut doc = stages();
        doc.lag.live_p95_s = None;
        doc.collect.as_mut().unwrap().since_ms = doc.as_of_ms - age_ms;
        let text = super::collect(&doc, &TTY);
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(text.contains(says) && !text.contains(not), "{text}");
    }
}

// Property: `SeenOnNoOtherHigh` as the verdict shows the relay first, then what a block would end; both only read, so neither
// stands after `fix:`, and no command blocks. Source of truth: docs/spec/flow.md#alerts (the person decides),
// docs/spec/cli.md#first-screen, rule 4.
#[test]
fn a_relay_that_floods_is_looked_at_first() {
    let mut doc = warned();
    let value = "relay 7: seen on no other 90.0%";
    let fix = fix_of("SeenOnNoOtherHigh", value);
    doc.verdict.reason = Some("SeenOnNoOtherHigh".to_owned());
    doc.verdict.value = Some(value.to_owned());
    doc.verdict.fix.clone_from(&fix);
    let alert = &mut doc.warnings.as_mut().unwrap()[0];
    (alert.name, alert.value, alert.fix) = ("SeenOnNoOtherHigh".to_owned(), value.to_owned(), fix);
    let text = status(&doc, &TTY);
    let ways = "more: bigbrotr relay show 7\n                bigbrotr relay block 7 --dry-run\n";
    assert!(text.contains(ways) && !text.contains("fix:"), "{text}");
    assert_eq!(text.matches("relay block").count(), 1, "{text}");
}

/// `collect` as `late_collect` has it.
fn late(collect: &mut Option<CollectStatus>) {
    let c = collect.as_mut().unwrap();
    (c.state, c.heartbeat_age_s) = (RoleState::Late, 47);
    c.held_by = Some("chain".to_owned());
}

/// The verdict beside a fault of the role `of`, with the repairs of its rule.
fn role_verdict(of: Service, state: VerdictState, rule: &str, value: &str) -> Verdict {
    Verdict {
        state,
        reason: Some(rule.to_owned()),
        value: Some(value.to_owned()),
        fix: rule_of(rule)
            .unwrap()
            .commands()
            .iter()
            .map(|command| command.replace("<role>", of.name()))
            .collect(),
    }
}

/// The verdict beside `late`.
fn late_verdict() -> Verdict {
    let value = "collect late 47 s: a write takes long";
    role_verdict(Service::Collect, VerdictState::Warn, "RoleLate", value)
}

/// `collect` waits for a prune that began half an hour ago (docs/spec/collect.md#prune-pause).
fn waits(collect: &mut Option<CollectStatus>) {
    let c = collect.as_mut().unwrap();
    (c.state, c.heartbeat_age_s) = (RoleState::Paused, 1_800);
    c.held_by = Some(PRUNE.to_owned());
}

/// The verdict beside `waits`.
fn prune_verdict() -> Verdict {
    Verdict {
        state: VerdictState::Warn,
        reason: None,
        value: Some("collect waits for a prune: no relay is read until it ends".to_owned()),
        fix: Vec::new(),
    }
}

/// The first screen while a prune runs, with the verdict that `status` gives then.
pub(super) fn a_prune_runs() -> StatusDoc {
    let mut doc = first_screen();
    waits(&mut doc.roles.collect);
    doc.verdict = prune_verdict();
    doc.prune = Some(OpenPrune {
        what: "author".to_owned(),
        started_ms: doc.as_of_ms - 40_000,
    });
    doc
}

// Property: the line of an action of `prune` that has not ended says what ends it when it stopped in the middle: maintain,
// and where no maintain runs its start or the next prune. Source of truth: docs/spec/data.md#stays-removed.
#[test]
fn what_ends_a_stopped_prune() {
    let mut doc = a_prune_runs();
    let line = "if it stopped, maintain ends it in minutes when nothing holds it up";
    assert!(status(&doc, &PIPE).contains(line));
    for state in [RoleState::Stopped, RoleState::Stale] {
        doc.roles.maintain.as_mut().unwrap().state = state;
        let text = status(&doc, &PIPE);
        let line = "if it stopped, a start of maintain or the next prune ends it";
        assert!(text.contains(line), "{text}");
    }
    doc.prune = None;
    assert!(!status(&doc, &PIPE).contains("if it stopped"));
}

/// The memory of history is full, and a history whose collect is late.
fn full_memory(is_late: bool) -> HistoryDoc {
    let mut doc = history_with_credit();
    doc.memory_bytes = doc.memory_limit_bytes.map(|limit| limit / 100 * 93);
    doc.held_by = vec![Input::Memory];
    let h = &mut doc.collect.as_mut().unwrap().history;
    (h.held_by, h.end) = (Some("memory".to_owned()), Some("memory".to_owned()));
    if is_late {
        late(&mut doc.collect);
        doc.verdict = late_verdict();
    }
    doc
}

/// The months of every relay are done, and 12 of them still give the newest profiles and lists from before `since`.
fn history_of_profiles() -> HistoryDoc {
    let mut doc = full_speed(|p| {
        p["relays"]["history_done"] = json!(1_800);
        let h = &mut p["history"];
        h["since"] = json!("2026-11-13");
        (h["months"], h["months_done"]) = (json!(12_684), json!(12_684));
        (h["reached"], h["ends"]) = (Value::Null, Value::Null);
        h["present"] = json!({ "before": "2026-11-13", "relays": 12, "alone": true });
        h["waits"] = json!({ "asked": 9, "host_pace": 2, "host_pace_at_key": 0, "hourly_connections": 0,
                             "relay_wait": 1, "memory": 0, "sockets": 0, "credit": 0, "own_fault": 0, "own_fault_clock": 0, "own_fault_path": 0 });
    });
    doc.since = Some("2026-11-13".to_owned());
    doc
}

/// History at its full speed, with no relay done.
fn first_history() -> HistoryDoc {
    let mut doc = history_with_credit();
    doc.credit_bytes = doc.credit_cap_bytes;
    let c = doc.collect.as_mut().unwrap();
    c.relays.history_done = 0;
    c.since_ms = NOW - 40 * 60_000;
    let h = &mut c.history;
    (h.days_left, h.end, h.received_events) = (None, None, Some(1_204_113));
    h.reached = Some("2027-05-18".to_owned());
    (h.waits.relay_wait, h.waits.sockets) = (0, 1_490);
    h.held_by = Some("sockets".to_owned());
    doc
}

/// History at its full speed with `change` of the part of collect, as `status` reads it.
fn full_speed(change: impl FnOnce(&mut Value)) -> HistoryDoc {
    let mut p = part(NOW);
    change(&mut p);
    let mut doc = build(&rows(governor(NOW, Some(p))), &derived().limits(), NOW)
        .unwrap()
        .history_part()
        .unwrap();
    doc.cold_quota_bytes = Some(512_000_000);
    doc
}

/// History takes all of `bandwidth`.
fn history_at_bandwidth() -> HistoryDoc {
    full_speed(|p| {
        p["stages"]["sockets"]["history_bytes_60s"] = json!(294_000_000);
        p["history"]["bytes_per_s_1h"] = json!(4.8e6);
    })
}

/// Most of the relays that are left wait for hosts that take more than `requests_per_minute`.
fn history_at_the_pace() -> HistoryDoc {
    full_speed(|p| {
        p["history"]["waits"] = json!({
            "asked": 38, "host_pace": 412, "host_pace_at_key": 390, "hourly_connections": 12,
            "relay_wait": 138, "memory": 0, "sockets": 1, "credit": 0, "own_fault": 0, "own_fault_clock": 0, "own_fault_path": 0
        });
    })
}

/// Most of the relays that are left have no history socket, and the network takes no new connection to IPv4.
fn history_behind_a_broken_path() -> HistoryDoc {
    let mut doc = full_speed(|p| {
        p["history"]["waits"] = json!({
            "asked": 38, "host_pace": 0, "host_pace_at_key": 0, "hourly_connections": 0,
            "relay_wait": 138, "memory": 0, "sockets": 0, "credit": 0, "own_fault": 425,
            "own_fault_clock": 0, "own_fault_path": 425
        });
    });
    doc.network_broken = Some(Broken::V4);
    doc
}

/// History in the first minute, before the first probe of a relay.
fn no_relay_asked() -> HistoryDoc {
    let mut doc = first_history();
    let c = doc.collect.as_mut().unwrap();
    c.relays.history = 0;
    let h = &mut c.history;
    (h.reached, h.received_events, h.bytes_per_s_1h) = (None, Some(0), 0.0);
    (h.waits, h.held_by) = (HistoryWaits::default(), None);
    (doc.months, doc.months_done) = (Some(0), Some(0));
    doc
}

/// History under way: the credit is half its cap and no input holds it.
fn history_with_credit() -> HistoryDoc {
    let mut g = governor(NOW, None);
    g.credit = g.cap / 2;
    // History uses all of what it has.
    let mut p = part(NOW);
    p["stages"]["permits"]["history_bytes"] = json!(g.credit);
    g.stages["collect"] = p;
    let mut doc = build(&rows(g), &derived().limits(), NOW)
        .unwrap()
        .history_part()
        .unwrap();
    doc.cold_quota_bytes = Some(512_000_000);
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
    let mut doc = build(&rows(g), &derived().limits(), NOW)
        .unwrap()
        .history_part()
        .unwrap();
    doc.cold_quota_bytes = Some(512_000_000);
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
        },
        "tables": [
            ["events", 857_204_118_u64, 231_449_111_860_u64],
            ["sightings", 8_301_557_004_u64, 71_393_390_234_u64],
            ["id_index", 857_204_118_u64, 41_145_797_664_u64],
            ["by_author", 857_204_118_u64, 21_430_102_950_u64],
            ["tags", 2_144_010_295_u64, 19_296_092_655_u64],
            ["by_arrival", 857_204_118_u64, 13_715_265_888_u64],
            ["by_time", 857_204_118_u64, 12_858_061_770_u64],
            ["sessions", 88_120_411_u64, 616_842_877_u64],
            ["checks", 24_118_903_u64, 96_475_612_u64],
            ["kind_day", 1_204_118_u64, 2_890_190_u64],
            ["relays", 21_604_u64, 85_300_u64],
            ["deletion", 0_u64, 0_u64]
        ]
    });
    let v = build(&rows(g), &derived().limits(), NOW).unwrap();
    let mut doc = v.disk_part(DiskFreeMin::Auto).unwrap();
    doc.bigbrotr = "0.5.0".to_owned();
    doc.growth_bytes_per_day = Some(1_400_000_000);
    doc
}

/// A disk with room, and that of the first hour: no growth is known, and no month is whole.
fn room(first: bool) -> DiskDoc {
    let mut doc = full_disk();
    doc.verdict = Verdict::ok();
    doc.free_bytes = 3_190_000_000_000;
    doc.volume_bytes = 3_640_000_000_000;
    doc.guard = "none".to_owned();
    doc.days_to_history_guard = Some(2_210);
    if first {
        (doc.used_bytes, doc.growth_bytes_per_day) = (100_000_000, None);
        doc.days_to_history_guard = None;
        doc.disk_free_min.largest_partition = None;
        doc.months.as_mut().unwrap().count = 0;
        doc.months.as_mut().unwrap().oldest.clear();
        doc.months.as_mut().unwrap().before = None;
        let tables = doc.tables.as_mut().unwrap();
        tables.truncate(1);
        (tables[0].rows, tables[0].bytes) = (371_004, 100_000_000);
    }
    doc
}

/// A collect that runs, in `relay show`.
pub(in crate::render) fn collect_now() -> CollectNow {
    CollectNow {
        state: RoleState::Running,
        heartbeat_age_s: 2,
        held_by: None,
        auth_clock_off_s: None,
    }
}

/// `now` of `relay show`.
pub(in crate::render) fn relay_now() -> RelayNow {
    serde_json::from_value(json!({
        "at_ms": NOW - 5_000, "attempts": 0, "next_attempt_ms": null, "last_error": null, "live_rate": 412.0,
        "live_filter": "known", "bucket": 1840.0, "read_pause_ms": 41_000,
        "credit_bytes": 2_100_000, "cold_bytes": 6_200_000,
        "cold_per_relay_bytes": 32_000_000, "pinned_ms": NOW - 241_000, "wanted": 0, "invalid": {},
        "silence_closes": 0, "seen_on_no_other": 0.004,
        "host": {
            "requests_today": 8_204, "requests_per_minute_max": 20,
            "relay_connections_left": 9, "relay_connections_max": 12,
            "host_connections_left": 53, "host_connections_max": 60, "next_connection_ms": null,
            "refusals_today": 0, "paused_until_ms": null
        },
        "spot_checks_today": { "passed": 6 }, "broad_filters_refused": false, "depth_limit": null
    }))
    .unwrap()
}

pub(in crate::render) fn out_of_live() -> RelaysDoc {
    let min = 60_000;
    let backoff = |url: &str, relay: i32, attempts: i32, next: i64, reason: &str| json!({ "relay": url, "relay_id": relay, "attempts": attempts, "next_attempt_ms": NOW + next, "reason": reason });
    serde_json::from_value(json!({
        "format": "bigbrotr.status.relays/1", "ok": true, "as_of_ms": NOW, "verdict": Verdict::ok(), "alerts": [],
        "collects": true, "collect": "running", "heartbeat_age_s": 4, "held_by": null,
        "relays": { "live": 1664, "beyond_live_budget": 2, "beyond_traffic": 0, "no_live": { "auth_required": 104, "blocked": 1, "broad_filters_refused": 35 }, "connecting": 0, "first_dial": 0, "first_dial_s": null, "spent": 1, "backoff": 2, "paused": 1, "refusing": 2,
                    "history": 1812, "history_done": 1211, "history_begun": 598 },
        "revisit": [
            { "relay": "wss://small.example.net", "relay_id": 1741, "reason": "live_budget" },
            { "relay": "wss://shared.example.net", "relay_id": 1802, "reason": "address_cap" }
        ],
        "no_live": [
            { "relay": "wss://members.example.org", "relay_id": 61, "reason": "auth_required" },
            { "relay": "wss://narrow.example.org", "relay_id": 207, "reason": "broad_filters_refused" },
            { "relay": "wss://moody.example.org", "relay_id": 958, "reason": "blocked" }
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
        "spent": [
            { "relay": "wss://busy.example.net", "relay_id": 733, "next_attempt_ms": NOW + 4 * min }
        ],
        "backoff": [
            backoff("wss://down.example.org", 88, 4, 3 * min, "timeout"),
            backoff("wss://gone.example.org", 412, 19, 55 * min, "dns")
        ]
    }))
    .unwrap()
}

// status::a_spent_budget_is_no_fault_of_this_host
//
// Property: with no relay read live, `status relays` sends the operator to the network of the host only while a new
// connection fails or waits for its answer: a relay whose budget of new connections is spent connects again by itself.
// Source of truth: docs/spec/collect.md#limits (the next connection comes back within 5 min), docs/spec/cli.md#status.
#[test]
fn a_spent_budget_is_no_fault_of_this_host() {
    let said = |spent: u32, connecting: u32, backoff: u32| {
        let mut doc = all_live(false);
        let of = doc.relays.as_mut().unwrap();
        (of.live, of.spent, of.connecting, of.backoff) = (0, spent, connecting, backoff);
        relays_part(&doc, &PIPE)
    };
    let text = said(1, 0, 0);
    let start = "answer\tNo relay is read live now, of 1 relay: 1 has no new connection left. ";
    assert!(text.contains(start), "{text}");
    assert!(!text.contains("network"), "{text}");
    for (spent, connecting, backoff) in [(1, 0, 1), (1, 1, 0), (0, 0, 1)] {
        let text = said(spent, connecting, backoff);
        assert!(text.contains("Look at the network"), "{text}");
    }
    // A relay that lets only a known key read has answered.
    let mut doc = all_live(false);
    let of = doc.relays.as_mut().unwrap();
    (of.live, of.no_live.auth_required) = (0, 1);
    let text = relays_part(&doc, &PIPE);
    let start = "answer\tNo relay is read live now, of 1 relay: 1 lets only a known key read. ";
    assert!(text.contains(start), "{text}");
    assert!(!text.contains("network"), "{text}");
    // Before the first connections nothing has failed.
    let mut doc = all_live(false);
    let of = doc.relays.as_mut().unwrap();
    (of.live, of.connecting, of.first_dial, of.first_dial_s) = (0, 1812, 1812, Some(122));
    let text = relays_part(&doc, &PIPE);
    let start = "answer\tNo relay is read live now, of 1812 relays: 1812 wait for their first connection, about 2 min. ";
    assert!(text.contains(start), "{text}");
    assert!(!text.contains("network"), "{text}");
}

/// Every relay is read live, and the first hour: no tick yet.
fn all_live(first: bool) -> RelaysDoc {
    let mut doc = out_of_live();
    (doc.revisit, doc.no_live, doc.paused) = (Vec::new(), Vec::new(), Vec::new());
    (doc.spent, doc.backoff) = (Vec::new(), Vec::new());
    let of = doc.relays.as_mut().unwrap();
    (of.live, of.beyond_live_budget, of.no_live) = (1812, 0, NoLiveRelays::default());
    (of.spent, of.backoff, of.paused, of.refusing) = (0, 0, 0, 0);
    if first {
        (doc.collect, doc.heartbeat_age_s, doc.relays) = (None, None, None);
    }
    doc
}

/// The last backup is good, and the first hour: a target and no backup.
fn good_backup(first: bool) -> BackupDoc {
    let mut doc = late_backup();
    doc.verdict = Verdict::ok();
    let ended = NOW - 7 * 3_600_000;
    let run = doc.run.as_mut().unwrap();
    (run.started_ms, run.ended_ms) = (ended, Some(ended));
    run.backup = Some("2027-05-12T0140Z".to_owned());
    (doc.last_ok, doc.last_ok_ms) = (run.backup.clone(), Some(ended));
    doc.fix.clear();
    if first {
        (doc.run, doc.verify_run, doc.last_ok, doc.last_ok_ms) = (None, None, None, None);
        (doc.cycle, doc.last_proven_ms, doc.room) = (None, None, None);
    }
    doc
}

/// The last backup was good, and none came after it.
fn late_backup() -> BackupDoc {
    let mut doc = failed_backup();
    let verify = doc.verify_run.as_mut().unwrap();
    verify.waits = None;
    doc.run = Some(verify.clone());
    doc.fix.truncate(1);
    doc
}

/// The first days of an installation: no check has reached every partition.
fn unproven_backup(left: u64) -> BackupDoc {
    let mut doc = good_backup(false);
    doc.last_proven_ms = None;
    doc.cycle.as_mut().unwrap().unproven = left;
    doc
}

/// A restored record beside the target of the old machine, on a disk that is full in a week.
fn refused_backup() -> BackupDoc {
    let mut doc = good_backup(false);
    doc.target = Some("file".to_owned());
    doc.room = Some(TargetRoom {
        used_bytes: 1_204_000_000_000,
        free_bytes: Some(12_000_000_000),
        in_30_days_bytes: Some(1_310_000_000_000),
        kept_days: Some(35),
    });
    doc.refused = Some(RefusedRun {
        command: "backup run".to_owned(),
        at_ms: NOW - 3_600_000,
        error: "the backup target holds the backups of another installation; nothing was written"
            .to_owned(),
    });
    doc.fix = vec![bigbrotr_store::ops::backup::owner::ways()];
    doc
}

/// A partition that never had room for its proof, in a backup that is made each day.
fn late_proof() -> BackupDoc {
    let mut doc = good_backup(false);
    doc.verdict = backup_verdict(
        "BackupLate",
        "1 partition of the backup has had no passed proof for 34 days",
    );
    (doc.last_proven_ms, doc.late_proof_ms) = (None, Some(NOW - 34 * 86_400_000));
    doc.cycle.as_mut().unwrap().unproven = 1;
    doc.verify_run = failed_backup().verify_run;
    doc.fix = ["bigbrotr status disk", "bigbrotr backup verify"]
        .map(str::to_owned)
        .into();
    doc
}

/// An installation with no backup target.
fn no_backup() -> BackupDoc {
    let mut doc = good_backup(true);
    doc.target = Some("none".to_owned());
    doc.fix = crate::status::setup_gaps(false, true, true, true)
        .remove(0)
        .fix;
    doc
}

/// Publication is on, and one of its relays takes next to nothing.
fn census_refused() -> CensusStatusDoc {
    let mut doc = census_doc();
    let of = |relay: &str, taken, refused, untried| PublishRelay {
        relay: relay.to_owned(),
        taken,
        refused,
        untried,
        answer: (refused > 0).then(|| "blocked: only members can write here".to_owned()),
        next_try_ms: (refused > 0).then_some(doc.as_of_ms + 12 * 60_000),
    };
    let relays = vec![
        of("wss://relay.example.org", 1, 40, 0),
        of("wss://nos.example.net", 38, 0, 3),
    ];
    doc.publish = Publish {
        on: true,
        events: Some(41),
        acknowledged: Some(39),
        waiting: Some(43),
        not_announced: Some(0),
        relays,
    };
    doc
}

/// The first hour of the census, and a census that its operator stopped, which is no fault of the installation.
fn census_now(running: bool) -> CensusStatusDoc {
    let mut doc = census_doc();
    if running {
        (doc.round, doc.last_check_ms) = (None, None);
    } else {
        (doc.ok, doc.running_since_ms) = (false, None);
        for of in &mut doc.relays {
            of.health = None;
        }
        for of in &mut doc.networks {
            (of.up, of.down, of.unknown) = (None, None, None);
        }
        doc.active.refusing = 0;
    }
    doc
}

/// The verdict beside a fault of the backups.
fn backup_verdict(rule: &str, value: &str) -> Verdict {
    Verdict {
        state: VerdictState::Warn,
        reason: Some(rule.to_owned()),
        value: Some(value.to_owned()),
        fix: vec!["bigbrotr status backup".to_owned()],
    }
}

/// The alert `rule` as a part tells it, with the commands of the rule.
fn fires(rule: &str, value: &str) -> Fires {
    Fires {
        name: rule.to_owned(),
        value: value.to_owned(),
        fix: rule_of(rule).unwrap().commands(),
    }
}

/// `alert` is the reason of the verdict.
fn because(alert: &Fires) -> Verdict {
    Verdict {
        state: VerdictState::Warn,
        reason: Some(alert.name.clone()),
        value: Some(alert.value.clone()),
        fix: alert.fix.clone(),
    }
}

/// Collect keeps up, and each commit takes seconds.
fn slow_commits() -> CollectDoc {
    let mut doc = stages();
    let alert = fires("CommitSlow", "a commit gets up to 22.5 s, 5 s is usual");
    doc.verdict = because(&alert);
    doc.alerts = Some(vec![alert]);
    doc
}

/// The first minute: relays are read live, and none has had its probe, so history has none to ask.
fn before_probes() -> CollectDoc {
    let mut doc = stages();
    let c = doc.collect.as_mut().unwrap();
    (c.relays.history, c.relays.history_done, c.history.held_by) = (0, 0, None);
    c.bottleneck = "none".to_owned();
    let sockets = &mut doc.stages.as_mut().unwrap().sockets;
    (sockets.history, sockets.history_requests) = (0, 0);
    (sockets.history_bytes_per_s, sockets.history_bytes_60s) = (0.0, 0);
    doc
}

/// Every threshold is far, and the growth reaches the first in ten days.
fn filling_disk() -> DiskDoc {
    let mut doc = room(false);
    doc.growth_bytes_per_day = Some(300_000_000_000);
    doc.days_to_history_guard = Some(10);
    let alert = fires("DiskLow", "history guard in 10 days at 300 GB/day");
    doc.verdict = because(&alert);
    doc.alerts = Some(vec![alert]);
    doc
}

// Property: on a disk under `disk_free_min` the answer says that ClickHouse refuses nothing, and until when, only while the
// refusal is off, and the threshold does not say `refused` then. Source of truth: the numbers of `full_disk` by hand.
#[test]
fn a_refusal_that_is_off_is_told() {
    let mut doc = full_disk();
    doc.free_bytes = 20_000_000_000;
    let sentence = "refuses no insert until 31 GB are free again";
    for (off, now) in [(false, "refused"), (true, "off")] {
        doc.refusal_off = off;
        let text = disk(&doc, &PIPE);
        assert_eq!(text.contains(sentence), off, "{text}");
        let row = format!("below\t31000000000\tClickHouse refuses inserts\t{now}\n");
        assert!(text.contains(&row), "{text}");
    }
}

/// Hosts refuse this installation, beside a verdict of another alert.
fn refused_relays() -> RelaysDoc {
    let mut doc = out_of_live();
    let value = "131 of 1204 hosts refused this installation more than once today";
    doc.alerts = Some(vec![fires("RefusedHigh", value)]);
    doc.verdict = backup_verdict("BackupLate", "last backup 31 h ago");
    doc
}

// render::a_part_tells_its_alerts (row 15). Property: each alert that a part tells stands first in its answer, with
// the sentence of its rule, also beside numbers that are calm and a verdict of another alert; its value is on the
// screen, no part says that there is room or nothing to do beside it, and a part with no such alert has no row for one.
// Source of truth: docs/spec/flow.md#alerts, the parts of each rule by hand.
#[test]
fn a_part_tells_its_alerts() {
    let told = |part: Part| -> Vec<&str> {
        let rules = RULES.iter();
        rules
            .filter(|r| r.tells.contains(&part))
            .map(|r| r.name)
            .collect()
    };
    let other = backup_verdict("BackupLate", "last backup 31 h ago");
    let check = |part: Part, names: &[&str], text_of: &dyn Fn(Vec<Fires>) -> String| {
        let mut all = told(part);
        all.sort_unstable();
        assert_eq!(all, names, "{part:?}");
        assert!(!text_of(Vec::new()).contains("\nalert\t"), "{part:?}");
        for name in names {
            let text = text_of(vec![fires(name, "a value of the rule")]);
            let answer = text
                .lines()
                .find_map(|l| l.strip_prefix("answer\t"))
                .unwrap();
            let says = sentence(rule_of(name).unwrap().says);
            let first = match *name {
                "DiskLow" => "The disk fills up: at this growth",
                "RoleDown" => {
                    "Collect restarts again and again. Between two starts a new event is stored 1.9 s after"
                }
                _ => &says,
            };
            assert!(answer.starts_with(first), "{name}: {answer}");
            assert!(
                text.contains(&format!("alert\t{name}\ta value of the rule\n")),
                "{text}"
            );
            let calm = ["has room", "Nothing to do"];
            let is_calm = *name == "DiskLow" && calm.iter().any(|c| text.contains(c));
            assert!(!is_calm && !text.contains(calm[1]), "{name}: {text}");
        }
    };
    let of_collect = [
        "ClickHouseBusy",
        "ClickHouseRestarts",
        "ClockOffset",
        "CommitSlow",
        "DiskSyncLate",
        "EngineDown",
        "InsertRejected",
        "PostgresRestarts",
        "PruneStands",
        "RoleDown",
    ];
    check(Part::Collect, &of_collect, &|alerts| {
        let verdict = other.clone();
        collect(
            &CollectDoc {
                alerts: Some(alerts),
                verdict,
                ..stages()
            },
            &PIPE,
        )
    });
    check(Part::Relays, &["RefusedHigh"], &|alerts| {
        let verdict = other.clone();
        relays_part(
            &RelaysDoc {
                alerts: Some(alerts),
                verdict,
                ..out_of_live()
            },
            &PIPE,
        )
    });
    let of_disk = ["DiskLow", "DiskSyncLate", "InsertRejected"];
    check(Part::Disk, &of_disk, &|alerts| {
        let verdict = other.clone();
        disk(
            &DiskDoc {
                alerts: Some(alerts),
                verdict,
                ..room(false)
            },
            &PIPE,
        )
    });
}

// Property: the table of a disk has a word for a row of the governor with no sizes and for a record with no row, `—` for
// the row of an empty table, and the sum of what it does not name; a pipe has each table with its bytes. An alert of
// the growth with no known number of days says no number. Source of truth: docs/spec/cli.md#status, the numbers by hand.
#[test]
fn tables_of_the_disk() {
    let with = |tables: Option<Vec<TableUse>>| DiskDoc {
        tables,
        ..room(false)
    };
    let text = disk(&with(None), &TTY);
    assert!(
        text.contains("\nthe sizes of the tables: not read\n"),
        "{text}"
    );
    let text = disk(&with(Some(Vec::new())), &TTY);
    assert!(text.contains("\nno table has a row yet\n"), "{text}");
    let of = |n: u64| TableUse {
        table: format!("t{n}"),
        rows: n,
        bytes: 10 * n,
    };
    let ten = with(Some((0..10).rev().map(of).collect()));
    let text = disk(&ten, &TTY);
    assert!(
        text.contains("  2 more ") && !text.contains("  t1 "),
        "{text}"
    );
    let text = disk(&ten, &PIPE);
    let last = "\ntable\tt1\t1\t10\t10.0 B\ntable\tt0\t0\t0\t\u{2014}\n";
    assert!(text.contains(last), "{text}");
    let mut fills = filling_disk();
    for (days, says) in [
        (None, "The disk fills up. Make room: "),
        (
            Some(0),
            "The disk fills up: at this growth history stops within a day. ",
        ),
    ] {
        fills.days_to_history_guard = days;
        let text = disk(&fills, &PIPE);
        assert!(text.contains(&format!("answer\t{says}")), "{text}");
    }
}

// Property: a growth that reaches the history guard in less than 14 days fills the disk also while no rule is evaluated,
// as with maintain stopped, and then no row says that the alert fires; at 14 days the disk has room. Source of truth:
// docs/spec/flow.md#alerts, `DiskLow`, the days by hand.
#[test]
fn a_disk_fills_with_no_evaluator() {
    let with = |days: u32| {
        let mut doc = room(false);
        (doc.alerts, doc.days_to_history_guard) = (None, Some(days));
        disk(&doc, &TTY)
    };
    let text = with(13);
    let says = "The disk fills up: at this growth history stops in about 13 days.";
    assert!(text.contains(says), "{text}");
    assert!(
        text.contains("ways forward") && !text.contains("firing"),
        "{text}"
    );
    let text = with(14);
    assert!(
        text.starts_with("The disk has room, for about 14 days at this growth."),
        "{text}"
    );
}

// Property: before the first probe `status collect` says of history what `status history` says, and with no history in
// the file too: not that nothing is left. Source of truth: docs/spec/flow.md#history-progress, both sentences by hand.
#[test]
fn the_first_minute_is_not_the_end_of_history() {
    let mut doc = before_probes();
    for (asks, says) in [
        (
            true,
            "History asks no relay yet: one that gives its past joins by itself after its first probe.",
        ),
        (
            false,
            "There is no history to fetch: the file asks for none.",
        ),
    ] {
        doc.asks = asks;
        let text = collect(&doc, &PIPE);
        let answer = text
            .lines()
            .find_map(|l| l.strip_prefix("answer\t"))
            .unwrap();
        assert!(
            answer.contains(says) && !answer.contains("is left"),
            "{answer}"
        );
    }
}

// Property: a rule that judges every role is told by `status collect` only when its value names collect: one that starts
// again and again, whose numbers are calm between two starts, and one that waits for ClickHouse, not a census that does.
// Source of truth: docs/spec/flow.md#alerts, the values of `RoleDown` and `ClickHouseBusy` by hand.
#[test]
fn a_part_tells_the_alert_of_its_role() {
    let told = |rule: &str, value: &str| {
        let mut doc: StatusDoc = golden("status");
        doc.alerts = Some(vec![Alert {
            name: rule.to_owned(),
            severity: AlertSeverity::Critical,
            since_ms: doc.as_of_ms - 60_000,
            value: value.to_owned(),
            fix: Vec::new(),
            doc: String::new(),
        }]);
        Fires::of(&doc, Part::Collect).unwrap().len()
    };
    for (rule, value, is_told) in [
        ("RoleDown", "collect restarted 5 times in 10 min", 1),
        ("RoleDown", "census restarted 5 times in 10 min", 0),
        ("RoleDown", "collect status row 47 s old", 0),
        (
            "ClickHouseBusy",
            "census waits 6 min, collect waits 2 min: clickhouse runs 40 of 40 statements (default 35)",
            1,
        ),
        (
            "ClickHouseBusy",
            "census waits 2 min: clickhouse runs 40 of 40 statements (collect 35)",
            0,
        ),
        ("CommitSlow", "a commit gets up to 22.5 s, 5 s is usual", 1),
    ] {
        assert_eq!(told(rule, value), is_told, "{rule}: {value}");
    }
    // no rule was evaluated yet, or the evaluator stands still: not known, and not none
    let mut doc: StatusDoc = golden("status");
    (doc.alerts, doc.warnings) = (None, None);
    assert_eq!(Fires::of(&doc, Part::Collect), None);
}

// Property: where no stage is at its limit the last line of `status collect -v` names none, and says of history nothing
// that the first sentence does not: whatever holds it, a place of the pool of this host too. Of a collect that does not
// run nothing is known. Source of truth: docs/spec/flow.md#status, steps 3 and 4, and #history-limit.
#[test]
fn the_last_line_says_no_more_than_the_rule() {
    let last = |doc: &CollectDoc| collect(doc, &DETAIL).lines().last().unwrap().to_owned();
    let calm = "no bottleneck now: no stage is at its limit.";
    // the first hour: most relays wait for a place
    let mut p = part(NOW);
    p["history"]["waits"]["sockets"] = json!(1_490);
    let v = build(&rows(governor(NOW, Some(p))), &derived().limits(), NOW).unwrap();
    let doc = v.collect_part().unwrap();
    let c = doc.collect.as_ref().unwrap();
    assert_eq!(
        (&*c.bottleneck, c.history.held_by.as_deref()),
        ("sockets", Some("sockets"))
    );
    assert_eq!(last(&doc), calm);

    let mut doc = stages();
    doc.limits.bandwidth_bytes_per_s = None;
    for word in ["none", "sockets", "hosts"] {
        doc.collect.as_mut().unwrap().bottleneck = word.to_owned();
        assert_eq!(last(&doc), calm);
    }
    doc.collect.as_mut().unwrap().state = RoleState::Stopped;
    assert_eq!(
        last(&doc),
        "bottleneck now: not known, collect does not run."
    );
}

// Property: with live late the last line names no bandwidth of history, which the first sentence does not blame either.
// Source of truth: docs/spec/flow.md#status, the bottleneck, step 1.
#[test]
fn a_late_live_is_no_limit_of_history() {
    let mut doc = stages();
    doc.collect.as_mut().unwrap().history.held_by = Some("bandwidth".to_owned());
    for (lag, word, says) in [
        (
            0.3,
            "sockets",
            "bottleneck now: history bandwidth (60MB/s).",
        ),
        (5.1, "chain", "bottleneck now: chain."),
        (
            5.1,
            "sockets",
            "no bottleneck now: no stage is at its limit.",
        ),
    ] {
        doc.lag.live_p95_s = Some(lag);
        doc.collect.as_mut().unwrap().bottleneck = word.to_owned();
        assert_eq!(collect(&doc, &DETAIL).lines().last(), Some(says));
    }
}

/// The last backup failed.
pub(in crate::render) fn failed_backup() -> BackupDoc {
    let hour = 3_600_000;
    serde_json::from_value(json!({
        "format": "bigbrotr.status.backup/1", "ok": true, "as_of_ms": NOW, "target": "s3",
        "verdict": backup_verdict("BackupLate", "last backup 31 h ago"),
        "last_ok_ms": NOW - 31 * hour, "last_ok": "2027-05-11T0140Z", "last_proven_ms": 1_809_049_200_000_i64,
        "late_proof_ms": null, "running": null,
        "run": {
            "state": "failed", "backup": "2027-05-12T0140Z", "started_ms": NOW - 7 * hour, "ended_ms": NOW - 7 * hour,
            "error": "clickhouse: BACKUP of events/202705: the target answered HTTP 403 AccessDenied; the last complete backup stays",
            "waits": null
        },
        "verify_run": {
            "state": "done", "backup": "2027-05-11T0140Z", "started_ms": NOW - 30 * hour,
            "ended_ms": NOW - 30 * hour, "error": null,
            "waits": "events/202704 needs 26.0 GB above the history guard (100.0 GB free, history stops at 86.0 GB)"
        },
        "refused": null,
        "room": { "used_bytes": 1_204_000_000_000_u64, "free_bytes": null, "in_30_days_bytes": 1_310_000_000_000_u64,
                  "kept_days": 90 },
        "cycle": { "cycle": 3, "done": 41, "total": 112, "unproven": 0 }, "last_failure_ms": null, "failures": 0, "failed": [],
        "fix": ["bigbrotr backup run", "bigbrotr status disk"]
    }))
    .unwrap()
}

/// The reference screens of `status`.
pub(in crate::render) fn references() -> Vec<Reference> {
    let first = |name, doc: &StatusDoc| Reference::new(name, "bigbrotr status", doc, status);
    let mut all = vec![
        first("status/status", &first_screen()),
        first("status/starting", &starting()),
        first("status/first-start", &first_start()),
        first("status/paused", &paused()),
        first("status/stale", &stale()),
        first("status/late", &late_collect()),
        first("status/prune-runs", &a_prune_runs()),
        first("status/not-applied", &not_applied()),
        first("status/wrong-file", &wrong_file()),
        first("status/unknown", &nobody_looks()),
        first("status/warning", &warned()),
        first("status/statistic-failed", &a_statistic_failed()),
        first("status/restored", &restored()),
        first("status/first-minute", &no_answer_yet()),
        first("status/first-hours", &first_hours()),
        first("status/largest", &largest_first_screen()),
        first("status/slow-network", &on_a_slow_network(None, None)),
        first(
            "status/broken-network",
            &on_a_slow_network(Some(Broken::V4), None),
        ),
        first(
            "status/full-network",
            &on_a_slow_network(Some(Broken::All), Some(320)),
        ),
        first("status/refetch", &refetching()),
    ];
    let (screen, stopped, _, room_left, paused_hosts) = monitor(true);
    all.push(first("status/monitor", &screen));
    all.push(first("status/imports", &only_imports()));
    let part = "bigbrotr status collect";
    all.push(Reference::new(
        "status/collect-monitor",
        part,
        &stopped,
        collect,
    ));
    all.push(Reference::new(
        "status/disk-monitor",
        "bigbrotr status disk",
        &room_left,
        disk,
    ));
    all.push(Reference::new(
        "status/relays-monitor",
        "bigbrotr status relays",
        &paused_hosts,
        relays_part,
    ));
    let detail = "bigbrotr status collect -v";
    let mut late_stages = stages();
    late(&mut late_stages.collect);
    late_stages.verdict = late_verdict();
    let mut waiting = stages();
    waits(&mut waiting.collect);
    waiting.verdict = prune_verdict();
    for (name, typed, doc) in [
        ("status/collect-late", part, late_stages),
        ("status/collect-prune-runs", part, waiting),
        ("status/collect", part, stages()),
        ("status/collect-first", part, no_stages()),
        ("status/collect-behind", part, behind()),
        (
            "status/collect-slow-network",
            part,
            slow_network(None, None),
        ),
        (
            "status/collect-broken-network",
            part,
            slow_network(Some(Broken::V4), None),
        ),
        (
            "status/collect-full-network",
            part,
            slow_network(Some(Broken::All), Some(320)),
        ),
        ("status/collect-commits", part, slow_commits()),
        ("status/collect-no-relay", part, before_probes()),
        ("status/collect-largest", part, largest_stages()),
        ("status/collect-detail", detail, stages()),
        ("status/collect-detail-largest", detail, largest_stages()),
    ] {
        all.push(Reference::new(name, typed, &doc, collect));
    }
    for (name, typed, doc) in [
        ("status/history", "", slow_history()),
        ("status/history-first", "", first_history()),
        ("status/history-bandwidth", "", history_at_bandwidth()),
        ("status/history-pace", "", history_at_the_pace()),
        (
            "status/history-broken-network",
            "",
            history_behind_a_broken_path(),
        ),
        ("status/history-profiles", "", history_of_profiles()),
        ("status/history-no-relay", "", no_relay_asked()),
        ("status/history-with-credit", "", history_with_credit()),
        ("status/history-memory", "", full_memory(false)),
        ("status/history-late", "", full_memory(true)),
        ("status/history-largest", "", largest_history()),
        ("status/history-detail", " -v", slow_history()),
    ] {
        let typed = format!("bigbrotr status history{typed}");
        all.push(Reference::new(name, typed, &doc, history));
    }
    let mut late_disk = room(false);
    late(&mut late_disk.collect);
    late_disk.verdict = late_verdict();
    for (name, doc) in [
        ("status/disk", full_disk()),
        ("status/disk-late", late_disk),
        ("status/disk-room", room(false)),
        ("status/disk-fills", filling_disk()),
        ("status/disk-first", room(true)),
        ("status/disk-largest", largest_disk()),
    ] {
        all.push(Reference::new(name, "bigbrotr status disk", &doc, disk));
    }
    let part = "bigbrotr status relays";
    let mut late_relays = out_of_live();
    (late_relays.collect, late_relays.heartbeat_age_s) = (Some(RoleState::Late), Some(47));
    late_relays.held_by = Some("chain".to_owned());
    late_relays.verdict = late_verdict();
    for (name, doc) in [
        ("status/relays", out_of_live()),
        ("status/relays-late", late_relays),
        ("status/relays-refused", refused_relays()),
        ("status/relays-live", all_live(false)),
        ("status/relays-first", all_live(true)),
        ("status/relays-largest", largest_relays()),
    ] {
        all.push(Reference::new(name, part, &doc, relays_part));
    }
    let part = "bigbrotr status backup";
    for (name, doc) in [
        ("status/backup", good_backup(false)),
        ("status/backup-first", good_backup(true)),
        ("status/backup-unproven", unproven_backup(112)),
        ("status/backup-in-part", unproven_backup(70)),
        ("status/backup-refused", refused_backup()),
        ("status/backup-none", no_backup()),
        ("status/backup-late", late_backup()),
        ("status/backup-late-proof", late_proof()),
        ("status/backup-failed", failed_backup()),
        ("status/backup-largest", largest_backup()),
    ] {
        all.push(Reference::new(name, part, &doc, backup_part));
    }
    for (name, typed, doc) in [
        ("status/census", "", census_doc()),
        ("status/census-first", "", census_now(true)),
        ("status/census-stopped", "", census_now(false)),
        ("status/census-refused", "", census_refused()),
        ("status/census-largest", "", largest_census()),
        ("status/census-detail", " -v", publishing_census()),
        ("status/census-detail-largest", " -v", largest_census()),
    ] {
        let typed = format!("bigbrotr status census{typed}");
        all.push(Reference::new(name, typed, &doc, census::status));
    }
    all
}

/// The census of an installation that has the write probe and publication on, with a host of more relays than it can
/// announce.
fn publishing_census() -> CensusStatusDoc {
    let mut doc = census_doc();
    let p = &mut doc.probe;
    p.on = true;
    (p.relays_24h, p.ok_24h) = (Some(412), Some(388));
    (p.fail_24h, p.skip_24h, p.unknown_24h) = (Some(20), Some(3), Some(1));
    let p = &mut doc.publish;
    p.on = true;
    (p.events, p.acknowledged, p.waiting) = (Some(2_115), Some(4_230), Some(12));
    p.not_announced = Some(68);
    let took = |relay: &str| PublishRelay {
        relay: relay.to_owned(),
        taken: 2_115,
        refused: 0,
        untried: 6,
        answer: None,
        next_try_ms: None,
    };
    p.relays = ["wss://relay.damus.io", "wss://relay.primal.net"]
        .map(took)
        .to_vec();
    let url = |reason: &str, urls| NoRelay {
        reason: reason.to_owned(),
        urls,
    };
    doc.no_relay_30d = vec![
        url("no-name", 812),
        url("timeout", 240),
        url("http", 96),
        url("tls", 56),
    ];
    doc
}

// status::census_not_announced. Property: the screen says how many relays get no event, with `-v` beside the counts of
// the publication, and is silent when each of them gets one, as when publication is off. Source of truth:
// docs/spec/nip66.md#cadence.
#[test]
fn census_not_announced() {
    let text = |doc: &CensusStatusDoc, detail: bool| {
        let text = census::status(doc, &Style { detail, ..TTY });
        let words: Vec<&str> = text.split_whitespace().collect();
        words.join(" ")
    };
    let why = "68 active relays not announced: not checked every 2 h, no live socket";
    let mut doc = publishing_census();
    let counts = "publish on · 2,115 events kept · 4,230 of their sends acknowledged 12 waiting";
    assert!(text(&doc, true).contains(&format!("{counts} {why} publish wss://")));
    assert!(text(&doc, false).contains(&format!("publish {why} publish wss://")));
    doc.publish.not_announced = Some(1);
    assert!(text(&doc, false).contains(" 1 active relay not announced: "));
    doc.publish.not_announced = Some(0);
    for detail in [false, true] {
        assert!(!text(&doc, detail).contains("announced"));
    }
    let off = "publish off ([census.publish] enabled = false)";
    assert!(text(&census_doc(), true).contains(off));
    assert!(!text(&census_doc(), false).contains("publish"));
}

// render::status_first_start. Property: for the first hour of the record, and while nothing is in it, the screen
// has its own form: the verdict says it, `stored` its start, and `try` three commands; after them neither. Source of
// truth: the rule in words of docs/spec/cli.md#status.
#[test]
fn status_first_start() {
    let doc = first_start();

    let mut later = doc.clone();
    let hour = 3_600_000;
    for (age, first) in [(hour - 1, true), (hour, false), (25 * hour, false)] {
        later.seen.as_mut().unwrap().since_ms = later.as_of_ms - age;
        let text = status(&later, &TTY);
        assert_eq!(text.contains("\ntry "), first, "{age}: {text}");
        assert_eq!(text.contains("first start"), first, "{age}: {text}");
        assert_eq!(text.contains("\nmore "), !first, "{age}: {text}");
    }

    let mut empty = doc;
    (empty.stored, empty.seen) = (None, None);
    let text = status(&empty, &TTY);
    assert!(text.starts_with("verdict   ok · first start\n"), "{text}");
    assert!(text.contains("\nstored    nothing yet\n"), "{text}");
    assert!(text.contains("\ntry       bigbrotr relay list\n"), "{text}");
}

// render::status_config_line. Property: the roles that do not run the files stand on one line and the stale generated
// files on the next, over the one way; four roles fit 80 columns; stale files alone have the one line; with nothing to
// do there is no line, and with `-v` the version line says `applied`. Source of truth: the example of
// docs/spec/config.md#reload.
#[test]
fn status_config_line() {
    let doc = first_screen();
    let detail = |doc: &StatusDoc| status(doc, &detailed(TTY));
    assert!(detail(&doc).contains(" · config 5e1d07c2 applied · "));
    assert!(!status(&doc, &TTY).contains("5e1d07c2"));
    assert!(!status(&doc, &TTY).contains("\nconfig "));
    let spec = include_str!("../../../../../docs/spec/config.md");
    let (_, example) = spec.split_once("```\nconfig    not applied: ").unwrap();
    let (example, _) = example.split_once("```").unwrap();

    let doc = not_applied();
    let text = status(&doc, &TTY);
    assert!(
        text.contains(&format!("\nconfig    not applied: {example}")),
        "{text}"
    );
    assert!(text.lines().all(|l| width(l) <= WIDTH), "{text}");
    let text = detail(&doc);
    assert!(text.contains(" · config 7a1d0e4b · "), "{text}");

    let mut stale = first_screen();
    stale.generated_current = Some(false);
    stale.config_fix.clone_from(&doc.config_fix);
    let text = detail(&stale);
    assert!(text.contains(" · config 5e1d07c2 applied · "), "{text}");
    assert!(
        text.contains("\nconfig    generated files stale !\n          fix: "),
        "{text}"
    );
}

// render::dedupe_map_line (#2126). Property: the dedupe stage shows the ids of the dedupe map: with its separators at
// the end of a line on a terminal, as a cell of its record and as a bare number in a pipe. Source of truth:
// docs/spec/flow.md#status (the example, "In a pipe a stage is one record"), docs/spec/cli.md#output.
#[test]
fn dedupe_map_line() {
    let of = |style: &Style| {
        let text = collect(&stages(), &detailed(*style));
        let rest = text.split_once("\ndedupe").unwrap().1;
        rest.split_once("\nwriter").unwrap().0.to_owned()
    };
    let tty = of(&TTY);
    assert!(
        tty.lines().any(|l| l.ends_with(" map 6,120,334 ids")),
        "{tty}"
    );
    let pipe = of(&PIPE);
    assert!(
        pipe.split('\t').any(|cell| cell == "map 6120334 ids"),
        "{pipe}"
    );
    assert!(!pipe.contains('\n'), "{pipe}");
}

/// `style` with `-v`.
fn detailed(style: Style) -> Style {
    Style {
        detail: true,
        ..style
    }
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
    doc.verdict.value = Some("a value of many words ".repeat(12));
    doc.imported = Some(Imported {
        import_id: u16::MAX,
        source: format!("export:{}", "wide".repeat(16)),
        started_ms: 1,
        ended_ms: None,
        events: LARGEST,
        ok: None,
    });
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
    collect.auth_clock_off_s = Some(-1_815_125_760);
    let census = doc.roles.census.as_mut().unwrap();
    // A clock that starts at 1970.
    census.clock_offset_s = Some(-1_815_125_760);
    let c = &mut census.relays;
    let most = Some(u32s);
    (c.up, c.down, c.unknown, c.refusing) = (most, most, most, most);
    // A graph over the bound, behind it the run that stays in force.
    let over = json!({ "as_of": "2027-07-08", "nodes": u32s, "edges": u32s, "need_bytes": LARGEST, "bound_bytes": LARGEST });
    let rank = json!({ "state": "ready", "in_force": u32s, "last": null, "over": over });
    doc.roles.maintain.as_mut().unwrap().rank = serde_json::from_value(rank).unwrap();
    doc.lag.live_p95_s = Some(1e9);
    let seen = doc.seen.as_mut().unwrap();
    (seen.events, seen.relays) = (LARGEST, Some(u32s));
    (seen.events_today, seen.events_yesterday) = (LARGEST, LARGEST);
    (doc.stored, doc.sightings.count) = (Some(LARGEST), Some(LARGEST));
    let traffic = doc.traffic.as_mut().unwrap();
    traffic.cap_bytes = 999_000_000_000_000;
    traffic.month_bytes = Some(998_900_000_000_000);
    traffic.cap_reached = true;
    let disk = doc.disk.as_mut().unwrap();
    (disk.used_bytes, disk.volume_bytes) = (999_000_000_000_000, 999_000_000_000_000);
    let memory = &mut doc.memory.collect;
    memory.used_bytes = Some(memory.limit_bytes);
    let backup = doc.backup.as_mut().unwrap();
    backup.verify.last_failure_ms = Some(1);
    (backup.verify.unproven, backup.verify.cycle_total) = (u32s, u32s);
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
    (st.dedupe.waiting, st.dedupe.entries) = (u32s, Some(LARGEST));
    st.writer.cold_bytes = LARGEST;
    (st.wanted.oldest_ms, st.wanted.fetch_per_s) = (LARGEST, 1e13 - 1.0);
    st.derived.tables = ["id_index", "tags", "by_time", "by_author"]
        .map(str::to_owned)
        .to_vec();
    doc.epoch = i64::try_from(LARGEST).ok();
    doc.credit_bytes = 1;
    let collect = doc.collect.as_mut().unwrap();
    collect.governor.wanted = LARGEST;
    collect.auth_clock_off_s = Some(-1_815_125_760);
    doc.limits.wanted_max = LARGEST;
    doc
}

fn largest_census() -> CensusStatusDoc {
    let mut doc = census_doc();
    let late = "census late 47 s";
    doc.verdict = Some(role_verdict(
        Service::Census,
        VerdictState::Warn,
        "RoleLate",
        late,
    ));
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
        (n.up, n.down, n.unknown) = (Some(LARGEST), Some(LARGEST), Some(LARGEST));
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
    p.not_announced = most;
    doc.checks.canary_now[0] = format!("wss://relay.example.org/{}", "a".repeat(176));
    doc.round.as_mut().unwrap().status = RoundStatus::Unknown;
    doc
}

// Property: up to 10 min a part says why a late collect gives no tick and names its log; after them it can hang, so with
// no stage that holds it no cause is said, and the way on is the first screen, whose verdict has the restart. Source of
// truth: docs/spec/flow.md#late-role.
#[test]
fn a_late_collect_can_hang() {
    let logs = "docker compose logs collect --tail 50";
    for (age_s, held_by, why, fix) in [
        (
            600,
            None,
            "10 min ago: an engine or the disk is slow.",
            logs,
        ),
        (601, None, "10 min ago.", "bigbrotr status"),
        (
            601,
            Some("chain"),
            "10 min ago: a write takes long.",
            "bigbrotr status",
        ),
    ] {
        let (says, to) = super::late(RoleState::Late, age_s, held_by).unwrap();
        assert_eq!(says, format!("Collect runs, and its last tick was {why}"));
        assert_eq!(to, fix);
    }
    assert_eq!(super::late(RoleState::Running, 601, None), None);
}

// Property: each word for what holds history has one sentence, and the sentence names the key that makes history faster,
// or says that no setting does: `requests_per_minute` only while most of the hosts that hold are at it. That of the
// connections says how many are open and how many may be. A full disk has a command. Source of truth: the table and the rule of docs/spec/flow.md#history-limit.
#[test]
fn what_holds_history_and_the_key() {
    let of = |word: Option<&str>, at_key: u32| {
        let mut doc = stages();
        let h = &mut doc.collect.as_mut().unwrap().history;
        h.held_by = word.map(str::to_owned);
        h.waits.host_pace_at_key = at_key;
        collect(&doc, &PIPE).lines().next().unwrap().to_owned()
    };
    let keys = [
        "bandwidth",
        "memory",
        "requests_per_minute",
        "transfer_per_month",
        "connections",
    ];
    for (word, at_key, want) in [
        ("disk", 0, &[][..]),
        ("transfer", 0, &["transfer_per_month"]),
        ("memory", 0, &["memory"]),
        ("bandwidth", 0, &["bandwidth"]),
        ("database", 0, &["memory"]),
        ("processor", 0, &[]),
        ("answers", 0, &[]),
        // 96 relays wait for the pace of their host.
        ("host_pace", 48, &[]),
        ("host_pace", 49, &["requests_per_minute"]),
        ("hourly_connections", 0, &[]),
        ("relay_wait", 0, &[]),
        ("sockets", 0, &["bandwidth", "memory", "connections"]),
        ("credit", 0, &[]),
        ("own_fault", 0, &[]),
    ] {
        let said = of(Some(word), at_key);
        let named: Vec<&str> = keys.into_iter().filter(|key| said.contains(key)).collect();
        assert_eq!(named, want, "{word}: {said}");
        let none = ["answers", "hourly_connections", "relay_wait"].contains(&word) || at_key == 48;
        assert_eq!(said.contains("No setting makes it faster."), none, "{said}");
    }
    assert!(of(None, 0).contains("No history is left to fetch."));
    // The same two numbers as in the row of the connections.
    let places = of(Some("sockets"), 0);
    assert!(
        places.contains("397 of 400 are open, and 141 relays wait for one."),
        "{places}"
    );
    // Every relay is done, and ids still wait for their body.
    let mut by_id = stages();
    let c = by_id.collect.as_mut().unwrap();
    c.relays.history_done = c.relays.history;
    c.history.held_by = Some("answers".to_owned());
    assert!(collect(&by_id, &PIPE).contains("but for events that collect still asks by id."));
    let held = |word: &str, clock_off_s: Option<i64>, (faults, of_clock): (u32, u32)| {
        let mut doc = stages();
        let c = doc.collect.as_mut().unwrap();
        c.history.held_by = Some(word.to_owned());
        c.auth_clock_off_s = clock_off_s;
        c.history.waits.own_fault = faults;
        c.history.waits.own_fault_clock = of_clock;
        collect(&doc, &PIPE)
    };
    let disk = held("disk", None, (0, 0));
    assert!(disk.contains("\nmore\tbigbrotr status disk\n"), "{disk}");
    // With both faults at once the sentence is of the one that most relays wait for.
    for (clock_off_s, waits) in [(None, (900, 0)), (Some(-61), (900, 450))] {
        let proxy = held("own_fault", clock_off_s, waits);
        assert!(proxy.contains("Its Tor proxy does not answer."), "{proxy}");
        assert!(proxy.contains("\nfix\tdocker compose up -d\n"), "{proxy}");
    }
    let clock = held("own_fault", Some(-61), (900, 451));
    assert!(clock.contains("Its clock is off by -61 s"), "{clock}");
    assert!(!clock.contains("\nfix\t") && !clock.contains("Nothing to do."));
    let mut network = history_behind_a_broken_path();
    let said = super::history(&network, &PIPE);
    let why = "Its network takes no new connection over IPv4 now.";
    assert!(said.contains(why), "{said}");
    assert!(!said.contains("\nfix\t"), "{said}");
    // The network is broken, and most relays wait for the proxy.
    let waits = &mut network.collect.as_mut().unwrap().history.waits;
    (waits.own_fault_path, waits.own_fault_clock) = (200, 20);
    let said = super::history(&network, &PIPE);
    assert!(said.contains("Its Tor proxy does not answer."), "{said}");
    let each = "200 held by the network of this host";
    assert!(
        said.contains(each) && said.contains("205 held by the Tor proxy"),
        "{said}"
    );
}

fn largest_history() -> HistoryDoc {
    let mut held = slow_history();
    (held.wanted, held.wanted_max) = (LARGEST, LARGEST);
    held.held_by = vec![Input::Transfer];
    let h = &mut held.collect.as_mut().unwrap().history;
    h.held_by = Some("transfer".to_owned());
    h.received_events = Some(LARGEST);
    h.bytes_per_s_1h = 1e13;
    (h.days_left, h.end) = (Some(u32::MAX), Some("relay.example.com.".repeat(14)));
    h.waits = HistoryWaits {
        asked: u32::MAX,
        host_pace: u32::MAX,
        host_pace_at_key: u32::MAX,
        hourly_connections: u32::MAX,
        relay_wait: u32::MAX,
        memory: u32::MAX,
        sockets: u32::MAX,
        credit: u32::MAX,
        own_fault: u32::MAX,
        own_fault_clock: u32::MAX / 3,
        own_fault_path: u32::MAX / 3,
    };
    // Live alone uses the rest of the month: the longest sentence, beside the longest numbers.
    held.transfer = Some(DayTransfer {
        today_bytes: LARGEST,
        quota_bytes: LARGEST,
        come_bytes: LARGEST,
        month_bytes: LARGEST,
        cap_bytes: 999_000_000_000_000,
        goes_on_ms: Some(NOW + 2 * 86_400_000),
    });
    held
}

/// The oldest reading there is, with a collect that does not run.
fn largest_disk() -> DiskDoc {
    let mut doc = full_disk();
    doc.months.as_mut().unwrap().count = LARGEST;
    let tables = doc.tables.as_mut().unwrap();
    tables[0].table = "a_table_with_a_name_of_forty_characters_".to_owned();
    (tables[0].rows, tables[0].bytes) = (LARGEST, 999_000_000_000_000);
    doc.governor_tick_ms = 0;
    doc.days_to_history_guard = Some(u32::MAX);
    let c = doc.collect.as_mut().unwrap();
    (c.state, c.heartbeat_age_s) = (RoleState::Stale, LARGEST);
    doc
}

pub(in crate::render) fn largest_relay_now() -> RelayNow {
    let mut far = relay_now();
    (far.attempts, far.wanted) = (i32::MAX, Some(i32::MAX));
    far.last_error = Some(many_words());
    far.invalid =
        Some(json!({ "id": LARGEST, "signature": LARGEST, "filter": LARGEST, "size": LARGEST }));
    let h = &mut far.host;
    (h.requests_today, h.refusals_today) = (i64::MAX, i64::MAX);
    (h.relay_connections_left, h.host_connections_left) = (0, Some(0));
    h.next_connection_ms = Some(NOW + 300_000);
    h.paused_until_ms = Some(NOW);
    far.next_attempt_ms = Some(NOW + 86_400_000);
    far.depth_limit = Some(NOW / 1_000);
    far
}

fn many_words() -> String {
    "a cause of many words ".repeat(12)
}

fn largest_relays() -> RelaysDoc {
    let mut doc = out_of_live();
    let far = format!("wss://relay.example.org/{}", "a".repeat(176));
    (doc.collect, doc.heartbeat_age_s) = (Some(RoleState::Stale), Some(LARGEST));
    doc.verdict = role_verdict(
        Service::Collect,
        VerdictState::Fail,
        "RoleDown",
        "collect status row 9999999999999 s old",
    );
    doc.revisit[0].url.clone_from(&far);
    doc.no_live[0].url.clone_from(&far);
    let paused = &mut doc.paused[0];
    paused.host = "h".repeat(253);
    paused.reasons = vec!["rate-limited".to_owned(); 8];
    doc.spent[0].url.clone_from(&far);
    let backoff = &mut doc.backoff[0];
    backoff.url = far;
    (backoff.reason, backoff.attempts) = (Some(many_words()), i32::MAX);
    doc
}

fn largest_backup() -> BackupDoc {
    let mut doc = failed_backup();
    doc.running = Some(Running {
        command: "bigbrotr backup verify --all".to_owned(),
        backup: Some("2027-05-12T0140Z".to_owned()),
        started_ms: NOW - 86_400_000,
    });
    doc.fix.clear();
    doc.verify_run = doc.run.clone();
    doc.failures = LARGEST;
    doc.last_failure_ms = Some(NOW);
    doc.failed = vec![FailedProof {
        table: "events".to_owned(),
        partition: "p".repeat(200),
        backup: "2027-05-12T0140Z".to_owned(),
        at_ms: NOW,
        detail: Some(many_words()),
    }];
    doc
}

// render::long_groups_are_cut. Property: on a terminal a group of `status relays` shows its first 10 relays, the count of
// all and that of the rest, with the command that gives each one; a pipe has one record for each; exactly 10 have no
// rest, and an empty group has no line, but `none` with `-v`. Source of truth: docs/spec/cli.md#status (the table "Parts").
#[test]
fn long_groups_are_cut() {
    let mut doc = out_of_live();
    let one = doc.backoff[0].clone();
    (doc.revisit, doc.no_live) = (Vec::new(), Vec::new());
    (doc.paused, doc.spent) = (Vec::new(), Vec::new());
    for (n, more) in [(10, false), (1_011, true)] {
        doc.backoff = vec![one.clone(); n];
        let tty = relays_part(&doc, &TTY);
        assert!(!tty.contains("none"), "{tty}");
        let detail = relays_part(&doc, &detailed(TTY));
        assert!(
            detail.contains(
                "\nnot live  none\nrefuse    none\nwaiting   none\nspent     none\nbackoff   1"
            ),
            "{detail}"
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
    let tty = detailed(TTY);
    let normal = collect(&stages(), &tty);
    let header = normal.lines().find(|l| l.starts_with("STAGE")).unwrap();
    let columns = ["IN FLIGHT", "OLDEST", "RATE", "USE"].map(|c| header.find(c).unwrap());
    for doc in [stages(), largest_stages()] {
        let text = collect(&doc, &tty);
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
    let four = collect(&largest_stages(), &tty);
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
    let text = collect(&stages(), &detailed(PIPE));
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
        let text = collect(&doc, &detailed(TTY));
        let row = text.lines().find(|l| l.starts_with("permits")).unwrap();
        assert!(row.contains(bar), "{used}: {row}");
        assert!(!collect(&doc, &detailed(PIPE)).contains(['█', '▁']));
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
        ("statistics", 3),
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

// Property: the build of the text index and its stop are facts of the line of maintain, and a ready index is none. Source
// of truth: the line `maintain` of the table of docs/spec/cli.md#status.
#[test]
fn text_index_on_the_maintain_line() {
    let with = |index: Value| {
        let mut doc = cli_status();
        doc["roles"]["maintain"]["text_index"] = index;
        status(&serde_json::from_value(doc).unwrap(), &TTY)
    };
    let of = |state: &str, progress: u8| {
        with(json!({ "state": state, "progress": progress, "kinds": [[1, 1]], "stop": null }))
    };
    let stop = json!({ "reason": "memory", "step": "merge", "at_ms": 1_810_198_260_000_i64 });
    let stopped =
        with(json!({ "state": "disabled", "progress": 0, "kinds": [[1, 1]], "stop": stop }));
    let line = "text index stopped: not enough memory for a merge";
    assert!(stopped.contains(line), "{stopped}");
    let building = of("building", 41);
    assert!(building.contains("text index build (41 %)"), "{building}");
    assert_eq!(
        of("ready", 100),
        status(&serde_json::from_value(cli_status()).unwrap(), &TTY)
    );
}

// Property: a statistic that is counted from the whole record is on the line of maintain with its months. Source of truth:
// the line `maintain` of the table of docs/spec/cli.md#status.
#[test]
fn a_count_of_all_on_the_maintain_line() {
    let mut doc = cli_status();
    doc["roles"]["maintain"]["counting"] =
        json!([{ "table": "arrival_spread", "done": 14, "months": 38 }]);
    let text = status(&serde_json::from_value(doc).unwrap(), &TTY);
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let line = "counts arrival_spread from the whole record: 14 of 38 months";
    assert!(text.contains(line), "{text}");
}

// render::refetch_on_the_maintain_line. Property: a refetch that waits or runs is on the line of maintain with its kind,
// the events below the level at its start, those done, those with no known holder and the kinds behind it; one that ended
// is there for a week with the rows made richer, those that no relay gave and those with no holder. Source of truth: the line
// `maintain` of the table of docs/spec/cli.md#status.
#[test]
fn refetch_on_the_maintain_line() {
    let as_of = cli_status()["as_of_ms"].as_i64().unwrap();
    let with = |refetch: Value| {
        let mut doc = cli_status();
        doc["roles"]["maintain"]["refetch"] = refetch;
        let text = status(&serde_json::from_value(doc).unwrap(), &TTY);
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let day = 86_400_000;
    let ended = |ago: i64| json!({ "kind": 1, "ended_ms": as_of - ago, "events": 9_003, "raised": 9_000, "not_served": 2, "no_holder": 1 });
    let runs = with(json!({
        "open": { "kind": 30023, "started_ms": as_of - day, "events": 481_220, "done": 120_000, "no_holder": 2_317 },
        "behind": [1, 0], "ended": ended(2 * day),
    }));
    for fact in [
        "refetch of kind 30023: 120,000 of 481,220 events done",
        "started 24 h ago · 2,317 with no known holder",
        "behind it: kind 1, 0",
        "refetch of kind 1 ended 2 d ago: 9,000 richer",
        "2 that no relay gave · 1 with no known holder",
    ] {
        assert!(runs.contains(fact), "{runs}");
    }
    let waits = json!({ "kind": 7, "started_ms": null, "events": null, "done": 0, "no_holder": 0 });
    let waits = with(json!({ "open": waits, "behind": [], "ended": null }));
    assert!(waits.contains("refetch of kind 7 waits"), "{waits}");
    assert!(
        !waits.contains("behind it") && !waits.contains("holder"),
        "{waits}"
    );
    let old = with(json!({ "open": null, "behind": [], "ended": ended(7 * day) }));
    assert_eq!(old, with(json!(null)));
}

// Property: a run that the disk has no room for is a fact of the line of maintain, with its table, the space that it needs
// and what is missing; with no such run the line is as it was. A name with control characters prints inert. Source of
// truth: the line `maintain` of the table of docs/spec/cli.md#status.
#[test]
fn a_wait_for_space_on_the_maintain_line() {
    let with = |wait: Value| {
        let mut doc = cli_status();
        doc["roles"]["maintain"]["waits_for_space"] = wait;
        status(&serde_json::from_value(doc).unwrap(), &TTY)
    };
    let of = |table: &str| json!({ "table": table, "need_bytes": 3_670_000_000_u64, "missing_free_bytes": 410_000_000_u64 });
    let text = with(of("author_dist"));
    for fact in [
        "author_dist waits for 3.7 GB of free space",
        "needs 0.4 GB more free space",
    ] {
        assert!(text.contains(fact), "{text}");
    }
    assert!(!with(of("a\u{1b}[31m")).contains("\u{1b}[31m"));
    assert_eq!(
        with(json!(null)),
        status(&serde_json::from_value(cli_status()).unwrap(), &TTY)
    );
}

// Property: each job that gives way is a fact of the line of maintain, with what it waits for; with none the line is as it
// was. A name with control characters prints inert. Source of truth: the line `maintain` of the table of
// docs/spec/cli.md#status.
#[test]
fn a_job_that_gives_way_on_the_maintain_line() {
    let with = |waiting: Value| {
        let mut doc = cli_status();
        doc["roles"]["maintain"]["waiting"] = waiting;
        let text = status(&serde_json::from_value(doc).unwrap(), &TTY);
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let text = with(json!([
        { "job": "statistics", "for": "live" },
        { "job": "backup", "for": "statistics" },
    ]));
    for fact in [
        "statistics waits for live",
        "backup waits for the end of statistics",
    ] {
        assert!(text.contains(fact), "{text}");
    }
    let hostile = with(json!([{ "job": "a\u{1b}[31m", "for": "b\u{1b}[31m" }]));
    assert!(!hostile.contains("\u{1b}[31m"), "{hostile}");
    assert!(!with(json!([])).contains("waits for"));
}

// Property: below a disk guard the lines of maintain name the jobs that wait and the free space that they wait for: past
// the history guard every one but the daily statistics, past the collection guard these too; at a guard, and above it, no
// line. The space is that at which the guard ends, 1/15 of the engine refusal above it. The ranking is named only where
// there is one. Source of truth: docs/spec/flow.md#days and #disk, the guards in the document.
#[test]
fn a_disk_guard_names_the_jobs_that_wait() {
    let said = |free: u64, ranks: bool, line: &str| {
        let mut doc = cli_status();
        doc["disk"]["free_bytes"] = json!(free);
        doc["disk"]["history_guard_bytes"] = json!(50_000_000_000_u64);
        doc["disk"]["collection_guard_bytes"] = json!(40_000_000_000_u64);
        doc["disk"]["refuse_bytes"] = json!(30_000_000_000_u64);
        let rank =
            json!({ "state": "no_converged_run", "in_force": null, "last": null, "over": null });
        doc["roles"]["maintain"]["rank"] = ranks.then_some(rank).into();
        // A line that is longer than the screen goes on in the next one.
        let text = status(&serde_json::from_value(doc).unwrap(), &TTY);
        let words: Vec<&str> = text.split_whitespace().collect();
        words.join(" ").contains(line)
    };
    let days = "daily statistics wait for more than 42 GB of free space";
    let others =
        "monthly statistics, rebuilds and compaction wait for more than 52 GB of free space";
    let ranking = format!("ranking, {others}");
    for (free, of_days, of_others) in [
        (50_000_000_000, false, false),
        (49_999_999_999, false, true),
        (40_000_000_000, false, true),
        (39_999_999_999, true, true),
    ] {
        assert_eq!(said(free, true, days), of_days, "{free}");
        assert_eq!(said(free, true, &ranking), of_others, "{free}");
        assert_eq!(said(free, false, others), of_others, "{free}");
        assert!(!said(free, false, "ranking, monthly"), "{free}");
    }
}

// Property: while a removal of whole months holds the daily statistics their one line names the prune, also below the
// collection guard, whose space that removal frees, and with no reading of the disk; the jobs that the history guard holds
// keep their line. Source of truth: docs/spec/cli.md#status.
#[test]
fn a_prune_names_the_daily_statistics() {
    let of = |free: Option<u64>, held_by: Value| {
        let mut doc = cli_status();
        match free {
            Some(free) => {
                doc["disk"]["free_bytes"] = json!(free);
                doc["disk"]["history_guard_bytes"] = json!(50_000_000_000_u64);
                doc["disk"]["collection_guard_bytes"] = json!(40_000_000_000_u64);
            }
            None => doc["disk"] = json!(null),
        }
        doc["roles"]["maintain"]["statistics_held_by"] = held_by;
        let text = status(&serde_json::from_value(doc).unwrap(), &TTY);
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let line = "daily statistics wait for a prune";
    for (free, others) in [
        (Some(60_000_000_000), false),
        (Some(39_000_000_000), true),
        (None, false),
    ] {
        let text = of(free, json!("prune"));
        assert!(text.contains(line), "{text}");
        assert_eq!(text.matches("daily statistics").count(), 1, "{text}");
        assert_eq!(text.contains("compaction wait"), others, "{text}");
        assert!(!of(free, json!(null)).contains(line), "{free:?}");
    }
}

// Property: the lines of the census name a clock that is off by more than 60 s, ahead or behind, with the offset, and
// one whose offset is not known; at 60 s they say nothing of the clock. Those of collect name the one that keeps it
// from answering a login. Source of truth: docs/spec/nip66.md#enable ("The clock"), docs/spec/collect.md#auth.
#[test]
fn clock_stop_named() {
    let clock = |offset_s: Option<i64>| {
        let mut doc = first_screen();
        doc.roles.census.as_mut().unwrap().clock_offset_s = offset_s;
        let text = status(&doc, &TTY);
        let line = text.lines().find_map(|l| l.split_once("clock "));
        line.map(|(_, said)| said.to_owned())
    };
    let off = |n: &str| Some(format!("off by {n} s: nothing is signed"));
    assert_eq!(clock(Some(61)), off("61"));
    assert_eq!(clock(Some(-61)), off("-61"));
    assert_eq!(clock(None).as_deref(), Some("offset unknown"));
    for right in [60, 0, -60] {
        assert_eq!(clock(Some(right)), None);
    }
    // collect answers no login for the same reason, and says it under its own label.
    let mut doc = first_screen();
    doc.roles.collect.as_mut().unwrap().auth_clock_off_s = Some(61);
    let text = status(&doc, &TTY);
    let of_collect = text.split("\ncollect ").nth(1).unwrap();
    let of_collect = of_collect.split("\ncensus ").next().unwrap();
    assert!(
        of_collect.contains("clock off by 61 s: nothing is signed"),
        "{text}"
    );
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
    let fix = "\n          fix: docker compose up -d --no-recreate collect\n";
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

/// The first screen, the parts of collect, history and disk, and the relays of an installation that only measures.
/// `left`: the part and the counts that a collect of an earlier file left.
fn monitor(left: bool) -> (StatusDoc, CollectDoc, HistoryDoc, DiskDoc, RelaysDoc) {
    let mut r = rows(governor(NOW, left.then(|| part(NOW - 90_000_000))));
    r.epochs.clear();
    let v = build(&r, &monitor_only().limits(), NOW).unwrap();
    let mut first = v.doc.clone();
    first.seen = first_screen().seen.filter(|_| left);
    first.stored = first.seen.map(|seen| seen.events);
    let mut relays = out_of_live();
    relays.collects = false;
    (relays.collect, relays.heartbeat_age_s) = (None, None);
    relays.revisit.clear();
    relays.backoff.clear();
    let disk = v.disk_part(DiskFreeMin::Auto).unwrap();
    (
        first,
        v.collect_part().unwrap(),
        v.history_part().unwrap(),
        disk,
        relays,
    )
}

/// The first screen of an installation that names no relay, an hour after its third import.
fn only_imports() -> StatusDoc {
    let (mut doc, ..) = monitor(false);
    (doc.runs_census, doc.roles.census) = (false, None);
    doc.imported = Some(Imported {
        import_id: 3,
        source: "export:Alice \u{202e}archive".to_owned(),
        started_ms: NOW - 2 * 3_600_000,
        ended_ms: Some(NOW - 3_600_000),
        events: 2_143_008,
        ok: Some(true),
    });
    doc.stored = Some(2_143_008);
    doc
}

// Property: the first screen shows the last import: whether it ended, whether rows were left out, and its source with no
// character that moves the text. Where collect runs, the line stands until a day after the end, and before the first
// epoch `stored` says that nothing came from relays. Source of truth: docs/spec/cli.md#status, the row `import`.
#[test]
fn the_last_import() {
    let line = |doc: &StatusDoc| -> Vec<String> {
        let text = status(doc, &PIPE);
        assert!(!text.contains('\u{202e}'), "{text}");
        let of = |l: &str| Some(l.strip_prefix("import\t")?.to_owned());
        text.lines().filter_map(of).collect()
    };
    let mut doc = only_imports();
    let of = "run 3 of export:Alice \\u{202e}archive\t2143008 new events";
    assert_eq!(line(&doc), [format!("{of}\t1 h ago")]);
    let import = doc.imported.as_mut().unwrap();
    import.ok = Some(false);
    assert_eq!(
        line(&doc),
        [format!("{of}\trows were left out warning:\t1 h ago")]
    );
    let import = doc.imported.as_mut().unwrap();
    (import.ended_ms, import.ok) = (None, None);
    assert_eq!(line(&doc), [format!("{of}\tnot ended, started 2 h ago")]);

    let mut first = first_start();
    first.seen = None;
    (first.stored, first.imported) = (Some(2_143_008), only_imports().imported);
    let text = status(&first, &PIPE);
    assert!(
        text.contains("\nstored\t2143008 events\tnothing from relays yet\t31880 sightings so far, at 10:14 UTC\n"),
        "{text}"
    );
    for (age_ms, shown) in [(86_400_000, 1), (86_400_001, 0)] {
        first.imported.as_mut().unwrap().ended_ms = Some(first.as_of_ms - age_ms);
        assert_eq!(line(&first).len(), shown, "{age_ms}");
    }
}

// Property: while a prune has collect wait, each part that is about collect says that it waits and goes on by itself: it
// gives no command, and none says that nothing was deleted, for the prune deletes. Source of truth:
// docs/spec/collect.md#prune-pause.
#[test]
fn a_prune_is_named_in_each_part() {
    let (mut histories, mut disks, mut relays, mut stages) =
        (slow_history(), room(false), out_of_live(), stages());
    waits(&mut histories.collect);
    waits(&mut disks.collect);
    waits(&mut stages.collect);
    let held = stages.collect.as_ref().unwrap();
    (relays.collect, relays.heartbeat_age_s) = (Some(held.state), Some(held.heartbeat_age_s));
    relays.held_by.clone_from(&held.held_by);
    for text in [
        status(&a_prune_runs(), &PIPE),
        collect(&stages, &PIPE),
        history(&histories, &PIPE),
        disk(&disks, &PIPE),
        relays_part(&relays, &PIPE),
    ] {
        let (first, rest) = text.split_once('\n').unwrap();
        assert!(first.contains("for a prune"), "{text}");
        assert!(!rest.starts_with("fix\t"), "{text}");
        assert!(!text.contains(NOTHING_LOST), "{text}");
    }
}

// Property: with a file that runs no collect, the first screen and each part that names collect say so or leave it out,
// also over the part and the counts that a collect of an earlier file left: no command starts it, nothing waits for a
// first tick or a first start. What an earlier collect stored stays. `status relays` keeps the paused hosts, which the
// census asks no more either. Source of truth: docs/spec/cli.md#status ("Where every kind of the file is `skip`").
#[test]
fn no_collect_is_to_run() {
    let answer = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    for left in [false, true] {
        let (first, collects, histories, disks, relays) = monitor(left);
        let screen = status(&first, &TTY);
        for label in ["collect", "history", "try"] {
            assert_eq!(lines_of(&screen, label), Vec::<&str>::new(), "{screen}");
        }
        assert_eq!(
            lines_of(&screen, "stored").len(),
            usize::from(left),
            "{screen}"
        );
        assert_eq!(
            lines_of(&screen, "verdict"),
            ["verdict   ok · nothing to do"],
            "{screen}"
        );
        let nothing = format!("{NO_COLLECT} Nothing to do.");
        assert_eq!(answer(&collect(&collects, &TTY)), nothing);
        assert_eq!(answer(&history(&histories, &TTY)), nothing);
        let disk = disk(&disks, &TTY);
        assert!(disk.contains("\ncollect   does not run\n"), "{disk}");
        let relays = relays_part(&relays, &TTY);
        assert!(answer(&relays).starts_with(NO_COLLECT), "{relays}");
        assert_eq!(lines_of(&relays, "waiting").len(), 1, "{relays}");
        for label in ["not live", "backoff"] {
            assert_eq!(lines_of(&relays, label), Vec::<&str>::new(), "{relays}");
        }
        for text in [&screen, &disk, &relays] {
            for word in ["--no-recreate collect", "no state", "first"] {
                assert!(!text.contains(word), "{word}: {text}");
            }
        }
    }
}

// Property: with `provenance = "off"` no sighting is written, so the line of the stored events names no number of
// relays, and never "0 relays"; with the number recorded it does. Source of truth: docs/spec/config.md#provenance, the
// row written here.
#[test]
fn stored_with_no_relay_written_down() {
    let of = |provenance: bool, relays: i32| {
        let mut limits = derived().limits();
        limits.records_relays = provenance;
        let mut rows = rows(governor(NOW, Some(part(NOW))));
        rows.seen = Some(Seen {
            events: 38_151,
            relays,
            since: at(NOW - 3_600_000),
            ins: i32::try_from(NOW / 86_400_000).unwrap(),
            events_ins: 38_151,
            events_before: 0,
        });
        rows.stored = Some(38_151);
        let doc = build(&rows, &limits, NOW).unwrap().doc;
        (status(&doc, &PIPE), doc.seen.unwrap().relays)
    };
    let (text, relays) = of(false, 0);
    assert_eq!(relays, None);
    let stored = lines_of(&text, "stored\t");
    assert!(
        !stored.is_empty() && !stored.concat().contains("relay"),
        "{text}"
    );
    let (text, relays) = of(true, 5);
    assert_eq!(relays, Some(5));
    assert!(
        lines_of(&text, "stored\t")
            .concat()
            .contains("events on 5 relays"),
        "{text}"
    );
}

// Property: a record of one relay and one event reads as one, and an empty registry as none, not as an unread value.
// Source of truth: the counts of the documents, and the nouns written here.
#[test]
fn a_record_of_one_relay() {
    let mut doc = first_start();
    let r = &mut doc.roles.collect.as_mut().unwrap().relays;
    (r.live, r.connecting, r.spent) = (1, 0, 0);
    (r.first_dial, r.first_dial_s) = (0, None);
    (r.history, r.history_done) = (1, 0);
    let seen = doc.seen.as_mut().unwrap();
    (seen.events, seen.relays) = (1, Some(1));
    doc.stored = Some(1);
    let text = status(&doc, &TTY);
    for line in [
        "\ncollect   ● running   1 of 1 relay answer\n",
        "\nstored    1 event on 1 relay · ",
        "\nhistory   0 of 1 relay done, 0 begun\n",
    ] {
        assert!(text.contains(line), "{line:?}: {text}");
    }
    let r = &mut doc.roles.collect.as_mut().unwrap().relays;
    (r.live, r.history) = (0, 0);
    let text = status(&doc, &TTY);
    assert!(
        text.contains("\ncollect   ● running   no relay is read yet\n"),
        "{text}"
    );
    assert!(
        text.contains("\nhistory   no relay is asked for its past so far\n"),
        "{text}"
    );

    let mut none = census_doc();
    let r = &mut none.registry;
    (r.relays, r.candidates, r.expired, r.aliases) = (0, 1, 0, 1);
    none.relays.clear();
    none.round = None;
    none.last_check_ms = None;
    none.checks.canary_now.clear();
    let text = census::status(&none, &detailed(TTY));
    for line in [
        "\nregistry  0 relays · 1 candidate waiting · 0 expired · 1 alias\n",
        "· no check yet\n                      no round has ended yet · ",
        "\nblocked   0 relays\n",
        "\ncanary    pool of 9\n",
    ] {
        assert!(text.contains(line), "{line:?}: {text}");
    }
}

// Property: what a person can do about each input that holds history is a larger value in the file and the one way to
// apply it, but for the disk, whose ways stand on its own screen, and the ids to fetch, which do not hold the speed; no input that was not read is marked ok. Source of
// truth: docs/spec/flow.md#governor (the inputs).
#[test]
fn each_hold_has_its_fix() {
    let mut doc = slow_history();
    doc.transfer = Some(DayTransfer {
        today_bytes: 80_000_000_000,
        quota_bytes: 80_000_000_000,
        come_bytes: 80_000_000_000,
        month_bytes: 900_000_000_000,
        cap_bytes: 2_000_000_000_000,
        goes_on_ms: Some(NOW + 86_400_000),
    });
    let memory = "a higher memory under [resources] in bigbrotr.toml";
    let of_collect = "a higher memory under [resources] or collect under [resources.memory_parts] in bigbrotr.toml";
    for (input, edit) in [
        (Input::Parts, Some(memory)),
        (Input::Merges, Some(memory)),
        (Input::Delayed, Some(memory)),
        (Input::Chain, Some(memory)),
        (Input::Wanted, None),
        (Input::Disk, None),
        (Input::Cold, Some(of_collect)),
        (Input::Memory, Some(of_collect)),
        (
            Input::Transfer,
            Some("A higher transfer_per_month in bigbrotr.toml"),
        ),
    ] {
        doc.held_by = vec![input];
        let text = history(&doc, &detailed(PIPE));
        let answer = text.lines().next().unwrap();
        assert!(edit.is_none_or(|edit| answer.contains(edit)), "{answer}");
        let fix: Vec<String> = edit.iter().map(|_| format!("fix\t{APPLY}")).collect();
        assert_eq!(lines_of(&text, "fix\t"), fix, "{input:?}: {text}");
        let look = lines_of(&text, "more\tbigbrotr status disk");
        assert_eq!(look.len(), usize::from(input == Input::Disk), "{text}");
        let marked = text.lines().filter(|l| l.ends_with("\twarning:")).count();
        assert_eq!(marked, 1, "{input:?}: {text}");
    }
    let transfer = history(&doc, &detailed(TTY));
    assert!(
        transfer.contains(
            "  traffic     80 GB today (history waits at 80 GB now, at 80 GB in the day) !\n"
        ),
        "{transfer}"
    );
    doc.held_by.clear();
    (doc.parts_max, doc.merge_pool_share, doc.cold_bytes) = (None, None, None);
    let text = history(&doc, &detailed(PIPE));
    for input in ["parts", "merges", "old months"] {
        let row = lines_of(&text, &format!("{input}\t"));
        assert!(
            row[0].contains("\tnot read\t") && !row[0].ends_with("ok"),
            "{row:?}"
        );
    }
}

// Property: `status history` with no relay to ask gives the reason it knows: a relay is asked after its first probe, and
// only one that gives its past, or the file asks for no history, and then nothing is to come. Neither says that a relay
// has no history, or that one waits: collect counts one of class `live` as it does one with no probe yet. Source of
// truth: docs/spec/cli.md#status, the first minute.
#[test]
fn history_of_no_relay_says_why() {
    let mut doc = no_relay_asked();
    for (asks, sentence) in [
        (
            true,
            "History asks no relay yet: one that gives its past joins by itself after its first probe.",
        ),
        (
            false,
            "There is no history to fetch: the file asks for none.",
        ),
    ] {
        doc.asks = asks;
        for style in [&PIPE, &TTY] {
            let text = history(&doc, style);
            let says = text.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(says.contains(sentence), "{text}");
            assert!(!says.contains("fix:"), "{text}");
        }
    }
}

// Property: `status collect` says what limits collect in the words of a person: for each stage that the rule can name, a
// sentence while live keeps up, with nothing to do, and another one while a new event waits over 5 s: what to change with
// the way to apply it where a person can change it, a look at the disk where the database is slow, else that it catches up
// by itself: a limit of history is no reason of it.
// Source of truth: the stages of docs/spec/flow.md#status, and the target of the live lag of docs/spec/flow.md#alerts.
#[test]
fn collect_says_what_limits_it() {
    let mut doc = stages();
    // History is far from the bandwidth.
    doc.limits.bandwidth_bytes_per_s = None;
    for stage in [
        "sockets",
        "hosts",
        "permits",
        "admission",
        "dedupe",
        "writer",
        "chain",
        "engine",
        "wanted",
        "none",
    ] {
        doc.collect.as_mut().unwrap().bottleneck = stage.to_owned();
        let behind = match stage {
            "engine" | "chain" => {
                " The writes of the database take too long. Mostly the disk is slow,"
            }
            "admission" => {
                " fewer relays or kinds in bigbrotr.toml, once the file is applied.\nfix\tbigbrotr config env && "
            }
            "permits" => {
                " in bigbrotr.toml, once the file is applied.\nfix\tbigbrotr config env && "
            }
            // no stage that a live event goes through
            _ => {
                " Nothing here is at its limit, so the cause is not known. If it lasts: doctor looks at the rest.\nmore\tbigbrotr doctor\n"
            }
        };
        for (lag, starts, does) in [
            (
                5.0,
                "answer\tCollect keeps up: ",
                " Nothing to do.\ncollect\t",
            ),
            (5.1, "answer\tCollect is behind: ", behind),
        ] {
            doc.lag.live_p95_s = Some(lag);
            let text = collect(&doc, &PIPE);
            assert!(text.starts_with(starts), "{stage}: {text}");
            assert!(text.contains(does), "{stage}: {text}");
            assert!(!text.contains(&format!("{stage}\t")), "{stage}: {text}");
            if lag > 5.0 && ["engine", "chain"].contains(&stage) {
                assert!(text.contains("\nmore\tbigbrotr doctor --probe\n"), "{text}");
                assert!(!text.contains("memory under"), "{stage}: {text}");
            }
        }
    }
}

// Property: a minute after a start, on an engine at rest, both screens say in the same sentence that history gets faster,
// and none blames the database. Source of truth: docs/spec/flow.md#governor, the credit of six calm ticks from 0.
#[test]
fn a_rising_credit_blames_no_database() {
    let mut p = part(NOW);
    p["since_ms"] = json!(NOW - 60_000);
    p["stages"]["permits"]["history_bytes"] = json!(190_000_000);
    let mut g = governor(NOW, Some(p));
    g.credit = g.cap / 20 * 6;
    let v = build(&rows(g), &derived().limits(), NOW).unwrap();
    let held_by = &v.doc.roles.collect.as_ref().unwrap().history.held_by;
    assert_eq!(held_by.as_deref(), Some("credit"));
    let says = "History goes on at 30 % of its full speed and gets faster.";
    for screen in [
        collect(&v.collect_part().unwrap(), &PIPE),
        super::history::history(&v.history_part().unwrap(), &PIPE),
    ] {
        assert!(screen.contains(says), "{screen}");
        assert!(!screen.contains("database writes"), "{screen}");
    }
}

// Property: a credit below its cap that no signal lets rise is said to stand, on both screens, with the first signal that
// keeps it there: between the calm and the hot limit of each, and while the engine is not read. At a calm tick it gets
// faster. Source of truth: the dead band of docs/spec/flow.md#governor.
#[test]
fn a_credit_that_stands_gets_no_faster() {
    type Signals = (Option<f32>, Option<f32>, Option<f32>);
    let says = |(p, m, l): Signals, sentence: &str| {
        let mut c = part(NOW);
        c["stages"]["permits"]["history_bytes"] = json!(190_000_000);
        let mut g = governor(NOW, Some(c));
        g.credit = g.cap / 20 * 6;
        (g.p, g.m, g.l) = (p, m, l);
        let v = build(&rows(g), &derived().limits(), NOW).unwrap();
        for screen in [
            collect(&v.collect_part().unwrap(), &PIPE),
            super::history::history(&v.history_part().unwrap(), &PIPE),
        ] {
            assert!(screen.contains(sentence), "{sentence}: {screen}");
        }
    };
    says(
        (Some(149.0), Some(1.0), Some(0.24)),
        "History goes on at 30 % of its full speed and gets faster.",
    );
    let stays = "History is held at 30 % of its full speed until the database is calmer: ";
    for (signals, why) in [
        (
            (Some(150.0), Some(0.9), Some(0.5)),
            "150 parts, not under 150.",
        ),
        (
            (Some(149.0), Some(1.0), Some(0.25)),
            "its writes take 25 % of the time, not under 25 %.",
        ),
        ((None, None, Some(0.1)), "it did not answer the last tick."),
    ] {
        says(signals, &format!("{stays}{why}"));
    }
}

// render::what_comes_after_the_notes. Property: with the months of every relay done and the second range open, the row
// `end` says so, with the day and the relays, and the first screen does not leave the relays that are not done with no
// reason; while months are left it stands after the days, which do not count it; with nothing of it left the row is as
// before. Source of truth: docs/spec/collect.md#present-state, docs/spec/flow.md#history-progress, the values here.
#[test]
fn what_comes_after_the_notes() {
    let mut doc = history_of_profiles();
    let end = |doc: &HistoryDoc| {
        let screen = super::history::history(doc, &PIPE);
        lines_of(&screen, "end\t").join("\n")
    };
    let done = "end\tthe notes since 2026-11-13 are done; the newest profiles and lists from before still come from ";
    assert_eq!(end(&doc), format!("{done}12 relays"));
    let first = |doc: &HistoryDoc| {
        let mut all = first_screen();
        all.roles.collect.clone_from(&doc.collect);
        lines_of(&status(&all, &PIPE), "history\t").join("\n")
    };
    let left = "\tonly the newest profiles and lists from before 2026-11-13 are left";
    assert_eq!(
        first(&doc),
        format!("history\t1800 of 1812 relays done, 12 begun{left}")
    );
    let set = |doc: &mut HistoryDoc, relays, alone| {
        let before = "2026-11-13".to_owned();
        doc.collect.as_mut().unwrap().history.present = Some(PresentLeft {
            before,
            relays,
            alone,
        });
    };
    set(&mut doc, 1, true);
    assert_eq!(end(&doc), format!("{done}1 relay"));

    set(&mut doc, 1, false);
    doc.months_done = Some(12_000);
    let h = &mut doc.collect.as_mut().unwrap().history;
    (h.days_left, h.end) = (Some(6), Some("bandwidth".to_owned()));
    let after = "then the profiles and lists from before 2026-11-13: 1 relay gives them already";
    let days = end(&doc);
    assert!(
        days.starts_with("end\tat least 6 days left\tbandwidth sets the end"),
        "{days}"
    );
    assert!(days.ends_with(after), "{days}");
    assert!(!first(&doc).contains("profiles"), "{}", first(&doc));

    let c = doc.collect.as_mut().unwrap();
    (c.history.present, c.history.days_left, c.history.end) = (None, None, None);
    c.relays.history_done = c.relays.history;
    doc.months_done = doc.months;
    assert_eq!(end(&doc), "");
}

// Property: beside the days stands what sets the end, a host or the limit that all relays share, and under such a limit
// they are the least that it takes: the slowest host can take longer than all at the pace of all; and with no days stands
// why: the first hour, a full disk, or too little that came. Source of truth: docs/spec/flow.md#history-days.
#[test]
fn the_end_has_its_limit_or_its_reason() {
    let row = |change: &dyn Fn(&mut CollectStatus)| {
        let mut doc = history_with_credit();
        change(doc.collect.as_mut().unwrap());
        let screen = super::history::history(&doc, &PIPE);
        let row = screen.lines().find_map(|l| l.strip_prefix("end\t"));
        row.unwrap().to_owned()
    };
    let set_by = |word: &str| {
        row(&|c| (c.history.days_left, c.history.end) = (Some(4), Some(word.to_owned())))
    };
    assert_eq!(
        set_by("slow.example"),
        "about 4 days left\tslow.example sets the end"
    );
    for (word, limit) in [
        ("bandwidth", "bandwidth"),
        ("memory", "memory"),
        ("transfer", "transfer_per_month"),
        ("sockets", "the number of its places"),
        ("database", "the database"),
        ("processor", "the processor"),
        ("credit", "the speed of history"),
    ] {
        assert_eq!(
            set_by(word),
            format!("at least 4 days left\t{limit} sets the end")
        );
    }
    let hours = row(&|c| (c.history.days_left, c.history.end) = (Some(0), Some("sockets".into())));
    assert!(hours.starts_with("at least some hours left\t"), "{hours}");
    // Only what a restart left above the range of the relays: no end to tell.
    let mut doc = history_with_credit();
    doc.months_done = doc.months;
    let screen = super::history::history(&doc, &PIPE);
    assert!(!screen.contains("\nend\t"), "{screen}");
    let why = |change: &dyn Fn(&mut CollectStatus)| {
        row(&|c| {
            (c.history.days_left, c.history.end) = (None, None);
            c.since_ms = NOW - 3_600_000;
            change(c);
        })
    };
    let little = "not known yet: too little came in the last 24 h to tell";
    assert_eq!(why(&|_| {}), little);
    let hour = "not known yet: collect has run for less than an hour";
    assert_eq!(why(&|c| c.since_ms += 1), hour);
    let disk = "not known: the disk is almost full";
    assert_eq!(why(&|c| c.history.held_by = Some("disk".to_owned())), disk);
}

// Property: a statistic that failed is on the line of maintain with its months, its reason and its tries, the next try
// comes before the next jobs, and those that wait behind it have one line; three are named and the others counted. In the
// first two hours the verdict is `ok` with the failure as its value, and nothing says that there is nothing to do. A name
// with control characters prints inert. Source of truth: docs/spec/flow.md#failed-statistic, the document written here.
#[test]
fn a_failed_statistic_on_the_maintain_line() {
    let words = |doc: &StatusDoc| {
        let text = status(doc, &TTY);
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let mut doc = a_statistic_failed();
    let text = words(&doc);
    for fact in [
        "overlap failed for 2027-04: there was not enough memory for it",
        "3 tries since 2027-05-18 04:50 UTC",
        "behind them: replication_month",
        "next: overlap again in 17 min",
    ] {
        assert!(text.contains(fact), "{fact}: {text}");
    }
    let value = "overlap failed: there was not enough memory for it; the next try is in 17 min";
    doc.verdict = serde_json::from_value(
        json!({ "state": "ok", "reason": null, "value": value, "since_ms": null, "fix": [] }),
    )
    .unwrap();
    doc.warnings = Some(Vec::new());
    let text = words(&doc);
    assert!(
        text.contains(value) && !text.contains("nothing to do"),
        "{text}"
    );

    let maintain = doc.roles.maintain.as_mut().unwrap();
    let one = maintain.failed.take().unwrap().remove(0);
    let five = (0..5).map(|n| {
        let mut one = one.clone();
        one.table = format!("t\u{1b}{n}");
        one
    });
    maintain.failed = Some(five.collect());
    let text = words(&doc);
    assert!(
        !text.contains("t\u{1b}") && text.contains("failed too: "),
        "{text}"
    );
    assert!(!text.contains("behind them"), "{text}");
}
