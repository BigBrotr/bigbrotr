#![allow(clippy::unwrap_used, clippy::panic, clippy::as_conversions)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::path::{self, Kept, Learned};
use bigbrotr_core::url::canonical;
use bigbrotr_query::Query;
use bigbrotr_store::coordination::Ledger;
use bigbrotr_store::ops::APPLY;
use bigbrotr_store::pg::rows::alert_state::{self, Alert};
use bigbrotr_store::pg::rows::batch::Batch;
use bigbrotr_store::pg::rows::governor::{self as row, Bulk, Governor, Guard, Live};
use bigbrotr_store::pg::rows::job::{self, BackupRun, BackupStatus};
use bigbrotr_store::pg::rows::marked_day::{self, Locator};
use bigbrotr_store::pg::rows::relay_status::{self, Class, Socket, Tick};
use bigbrotr_store::pg::rows::role_status::{
    self, PRUNE_PAUSE, REMOVAL, Role, RoleStatus, Sessions, State,
};
use bigbrotr_store::pg::rows::status_hour::Hour;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::writer::Lanes;
use serde_json::{Value, json};

use bigbrotr_core::doc::{
    Alert as AlertDoc, AlertSeverity, Broken, CensusRelays, Delivery, NetworkPace, RoleState,
    SetupId, Traffic, VerdictState,
};

use super::*;
use crate::alerts;
use crate::cli::Style;
use crate::config;
use crate::config::DiskFreeMin;
use crate::date::Date;

/// One day.
const DAY_MS: i64 = 86_400_000;
/// A fixed reading time, so no case reads the clock.
pub(crate) const NOW: i64 = 1_810_112_043_000;

/// The path of a `-c` with no file: the roles are compared with nothing.
pub(crate) fn no_file() -> &'static Path {
    Path::new("no-file.toml")
}

/// PostgreSQL at `url` alone: the ledgers of a test database are not read.
pub(crate) fn engines(url: &str) -> Engines {
    Engines::of_postgres(url)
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

/// The limits of a file that names no relay: nothing asks one, and the record holds what is imported.
pub(crate) fn only_imports() -> Derived {
    let text = "[collect]\nrelays = []\n[resources]\nmemory = \"6GB\"\n";
    of_text(text, derived_of)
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
                     "waits": { "asked": 214, "host_pace": 96, "host_pace_at_key": 41, "hourly_connections": 12,
                                "relay_wait": 138, "memory": 0, "sockets": 141, "credit": 0, "own_fault": 0, "own_fault_clock": 0, "own_fault_path": 0 },
                     "ends": { "slowest": { "host": "relay.example.com", "days": 19.2 }, "all_days": 6.4 } },
        "sizes": { "live_connections": 1812, "history_connections": 400, "live_pool_bytes": 152000000,
                   "cold_quota_bytes": 152000000, "cold_per_relay_bytes": 9500000 },
        "stages": {
            "sockets": { "live": 1744, "live_bytes_per_s": 10.2e6, "read_pause_s": 0.0, "out_of_live": 0,
                         "history": 397, "history_requests": 214, "history_bytes_per_s": 2.0e6, "history_bytes_60s": 120_000_000u64 },
            "hosts": { "paused": 3, "refusing_24h": 11, "hosts": 1240, "holding": 0 },
            "permits": { "live_bytes": 4_100_000u64, "history_bytes": 100_000_000u64 },
            "admission": { "queue_bytes": 300_000u64, "oldest_ms": 8, "received_per_s": 27970.0, "new_share": 0.021,
                           "verify_busy_share": 0.2 },
            "dedupe": { "waiting": 1204, "oldest_ms": 41 },
            "writer": { "oldest_ms": 1200, "cold_bytes": 41_000_000u64, "cold_holds": false },
            "wanted": { "oldest_ms": 360_000u64, "fetch_per_s": 8000.0 },
            "derived": { "tables": ["id_index", "tags"], "oldest_ms": 1400 }
        }
    })
}

/// The governor row at `row_ms` with `collect` as its part (none for `None`).
pub(crate) fn governor(row_ms: i64, collect: Option<Value>) -> Governor {
    let mut stages = json!({
        "transfer": { "month": "2027-01" },
        "store": { "tables_bytes": 412_004_118_000u64, "volume_bytes": 3_600_000_000_000u64,
                   "disk_free_min_bytes": 10_000_000_000u64,
                   "wanted_max": 2_308_752 }
    });
    if let Some(c) = collect {
        stages["collect"] = c;
    }
    Governor {
        at: at(row_ms),
        credit: 640_000_000,
        cap: 640_000_000,
        live: Live::Reading,
        bulk: Bulk::MayStart,
        guard: Guard::None,
        p: Some(87.0),
        m: Some(0.31),
        l: Some(0.16),
        delayed: 0,
        rejected: 0,
        disk_free: 3_190_000_000_000,
        wanted: 12_408,
        reason: "calm: credit up".to_owned(),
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

/// `g`, with each other role that ticked when it was written.
pub(crate) fn rows(g: Governor) -> Rows {
    let at_ms = unix_ms(g.at);
    Rows {
        governor: Some(g),
        epochs: Vec::new(),
        marked_days: 0,
        ledger: Ledger {
            version: Some(5),
            made: None,
        },
        roles: well(at_ms),
        sessions: Sessions::new(),
        open_epoch: Lanes::default(),
        alerts: Vec::new(),
        growth_per_day: None,
        backup: BackupStatus::default(),
        seen: None,
        stored: None,
        path: Kept::default(),
    }
}

/// The row of the rule `name` that fires with `value`.
pub(crate) fn firing(name: &str, value: &str) -> Alert {
    Alert {
        value: Some(value.to_owned()),
        ..alert(name, Some(NOW - 60_000), None, None)
    }
}

/// The rows of the roles but collect, each with a tick at `at_ms`.
pub(crate) fn well(at_ms: i64) -> Vec<RoleStatus> {
    [Role::Census, Role::Maintain, Role::Serve]
        .map(|role| ticked(role, at_ms))
        .into()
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

// Property: the state and the heartbeat of collect come from `at_ms` of its part, never from the time of the row, which
// a job's tick renews: older than 30 s is `stale`; a row with no part gives no `roles.collect` and the verdict of
// `RoleDown`, as the rule says; a part that does not parse is refused with its cause, never printed; one with a value
// that no collect gives is shown whole, with the nearest value that is possible and the wrong one named on the first
// screen; a part from a clock ahead is `running` with age 0. The rows go through PostgreSQL and `Coordination`. Source
// of truth: docs/spec/flow.md#status ("at_ms older than 3 ticks (30 s) is stale") and docs/spec/api.md#res-status
// (`wrong_values`), the rows written here.
#[tokio::test]
async fn stale_collect() {
    let db = TempDb::new().await;
    let mut c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let d = derived();
    let read_at = |g: Governor| {
        let (db, d) = (&db, &d);
        async move {
            row::upsert(db.postgres(), &g).await.unwrap();
            let mut c = Coordination::connect(&db.postgres_url()).await.unwrap();
            build(&read(&mut c, at(NOW)).await.unwrap(), &d.limits(), NOW)
        }
    };
    let none = build(&read(&mut c, at(NOW)).await.unwrap(), &d.limits(), NOW);
    assert!(matches!(none, Err(Unread::NoRow)));

    let v = read_at(governor(NOW - 31_000, Some(part(NOW - 31_000))))
        .await
        .unwrap();
    let role = v.doc.roles.collect.unwrap();
    assert_eq!(role.state, RoleState::Stale);
    assert_eq!(v.doc.verdict.reason.as_deref(), Some("RoleDown"));

    let v = read_at(governor(NOW - 1_000, Some(part(NOW - 31_000))))
        .await
        .unwrap();
    let role = v.doc.roles.collect.unwrap();
    assert_eq!((role.state, role.heartbeat_age_s), (RoleState::Stale, 31));

    let v = read_at(governor(NOW - 1_000, Some(part(NOW - 30_000))))
        .await
        .unwrap();
    let role = v.doc.roles.collect.unwrap();
    assert_eq!((role.state, role.heartbeat_age_s), (RoleState::Running, 30));

    let v = read_at(governor(NOW, Some(part(NOW + 5_000))))
        .await
        .unwrap();
    let role = v.doc.roles.collect.unwrap();
    assert_eq!((role.state, role.heartbeat_age_s), (RoleState::Running, 0));

    // A first row from a job's tick, before any collect: no part. A new database, since a part once written stays.
    let fresh = TempDb::new().await;
    row::upsert(fresh.postgres(), &governor(NOW - 1_000, None))
        .await
        .unwrap();
    let mut c2 = Coordination::connect(&fresh.postgres_url()).await.unwrap();
    let v = build(&read(&mut c2, at(NOW)).await.unwrap(), &d.limits(), NOW).unwrap();
    assert_eq!(v.doc.roles.collect, None);
    assert_eq!(v.doc.verdict.state, VerdictState::Fail);
    assert_eq!(
        v.doc.verdict.value.as_deref(),
        Some("collect has no status row")
    );
    let start = Service::Collect.start();
    assert_eq!(v.doc.verdict.fix, [start.clone(), Service::Collect.log()]);
    assert_eq!(v.doc.wrong_values, None);
    let first = text::status(&v.doc, &PIPE);
    assert!(first.contains("\ncollect\tno state\t"), "{first}");
    assert!(
        first.contains("\nfix\tdocker compose up -d --no-recreate collect\n"),
        "{first}"
    );
    for (answer, part) in [
        (
            "Collect has not started yet: nothing is stored.",
            text::collect(&v.collect_part().unwrap(), &PIPE),
        ),
        (
            "History does not go on, because collect does not run.",
            text::history(&v.history_part().unwrap(), &PIPE),
        ),
    ] {
        // The verdict before the answer has the way forward.
        assert!(
            part.starts_with("verdict\tfail\tRoleDown: collect has no status row\n"),
            "{part}"
        );
        assert!(part.contains(&format!("\nfix\t{start}\n")), "{part}");
        assert!(part.contains(&format!("\nanswer\t{answer}\n")), "{part}");
    }

    let mut done_above = part(NOW);
    done_above["relays"]["history_done"] = json!(1813);
    done_above["relays"]["history_begun"] = json!(0);
    let mut no_relays = part(NOW);
    no_relays.as_object_mut().unwrap().remove("relays");
    let mut negative = part(NOW);
    negative["ingest"]["events_per_s"] = json!(-1.0);
    let mut share = part(NOW);
    share["ingest"]["dedupe_hit_share"] = json!(1.5);
    let mut backwards = part(NOW);
    backwards["since_ms"] = json!(NOW + 1);
    let mut unknown = part(NOW);
    unknown["extra"] = json!(1);
    for (bad, wrong) in [
        (part(NOW), None),
        (
            done_above,
            Some("relays.history_done 1813 is above relays.history 1812".to_owned()),
        ),
        (
            negative,
            Some("ingest.events_per_s -1 is below 0".to_owned()),
        ),
        (
            share,
            Some("ingest.dedupe_hit_share 1.5 is not a share from 0 to 1".to_owned()),
        ),
        (
            backwards,
            Some(format!("since_ms {} is after at_ms {NOW}", NOW + 1)),
        ),
    ] {
        let v = read_at(governor(NOW, Some(bad))).await.unwrap();
        assert_eq!(v.doc.wrong_values, Some(wrong.iter().cloned().collect()));
        let c = v.doc.roles.collect.as_ref().unwrap();
        assert!(c.relays.history_done <= c.relays.history && c.since_ms <= NOW);
        assert!(c.ingest.events_per_s >= 0.0 && c.ingest.dedupe_hit_share <= 1.0);
        let text = text::status(&v.doc, &PIPE);
        let line = text.lines().find_map(|l| l.strip_prefix("wrong row\t"));
        assert_eq!(
            line,
            wrong.map(|w| format!("{w} warning:")).as_deref(),
            "{text}"
        );
        assert!(text.contains("\ncollect\trunning\t"), "{text}");
    }
    for (name, bad) in [
        ("no relays", no_relays),
        ("an unknown key", unknown),
        ("a string", json!("garbage")),
        ("null", Value::Null),
    ] {
        let got = read_at(governor(NOW, Some(bad))).await;
        assert!(matches!(got, Err(Unread::Collect(_))), "{name}: {got:?}");
    }
}

// Property: `status` prints and judges `wanted`, the ids that wait for a body, against the most that the memory of the
// governor row holds: from 90 % of it on they are the bottleneck, and never lower the credit; below they are not. A row
// with no such number judges nothing. Source of truth: docs/spec/flow.md#status ("The bottleneck", step 2); the numbers
// here.
#[test]
fn wanted_against_the_memory_of_the_row() {
    const HOLDS: &str =
        " It fetches the ids that it knows before it asks for more. Nothing to do.\n";
    let d = derived();
    let full = governor(NOW, None).credit;
    let at = |most: Option<u64>, wanted: i64, credit: i64| {
        let mut p = part(NOW);
        // Below its cap history uses all of the credit.
        p["stages"]["permits"]["history_bytes"] = json!(if credit < full { credit } else { 0 });
        let mut g = governor(NOW, Some(p));
        (g.wanted, g.credit) = (wanted, credit);
        let store = g.stages["store"].as_object_mut().unwrap();
        match most {
            Some(ids) => store.insert("wanted_max".to_owned(), json!(ids)),
            None => store.remove("wanted_max"),
        };
        let v = build(&rows(g), &d.limits(), NOW).unwrap();
        let stages = text::collect(&v.collect_part().unwrap(), &PIPE);
        let credit = text::history(&v.history_part().unwrap(), &PIPE);
        (v.doc.roles.collect.unwrap().bottleneck, stages, credit)
    };
    let full_speed = "answer\tHistory is as fast as the relays answer. No setting makes it faster.";
    let (bottleneck, stages, credit) = at(Some(1_000_000), 900_000, full);
    assert_eq!(bottleneck, "wanted");
    assert!(stages.contains("of 1000000"), "{stages}");
    let line = "to fetch\t900000 known ids\tthe memory holds 1000000\twarning:";
    assert!(credit.contains(line), "{credit}");
    assert!(
        credit.starts_with(&format!("{full_speed}{HOLDS}")),
        "{credit}"
    );
    // A low speed beside it has another cause: the last climb.
    let (_, _, credit) = at(Some(1_000_000), 900_000, full / 2);
    let half = "answer\tHistory goes on at 50 % of its full speed and gets faster.";
    assert!(credit.starts_with(&format!("{half}{HOLDS}")), "{credit}");

    for (most, wanted) in [(Some(1_000_000), 899_999), (None, 899_999)] {
        let (bottleneck, _, credit) = at(most, wanted, full);
        assert_eq!(bottleneck, "sockets");
        assert!(
            credit.starts_with(&format!("{full_speed} Nothing to do.\n")),
            "{credit}"
        );
    }
}

// Property: `status history` marks exactly the inputs past their threshold, and gives for each cause a sentence and a
// command; with the cold total of history at its quota it names the old months. Source of truth: the thresholds of
// docs/spec/flow.md#governor (parts 412 and merges 0.94 are past them, the writes, the ids and the disk not) and docs/spec/flow.md#cold-quota.
#[test]
fn history_part_names_what_holds() {
    let d = derived();
    let mut g = governor(NOW, Some(part(NOW)));
    (g.p, g.m, g.credit) = (Some(412.0), Some(0.94), 0);
    let v = build(&rows(g), &d.limits(), NOW).unwrap();
    let out = text::history(&v.history_part().unwrap(), &PIPE);
    let marked: Vec<&str> = out
        .lines()
        .filter(|l| l.ends_with("\twarning:"))
        .map(|l| l.split('\t').next().unwrap())
        .collect();
    assert_eq!(marked, ["parts", "merges"], "{out}");
    let checked = out.lines().filter(|l| l.ends_with("\tok")).count();
    assert_eq!(checked, 5, "{out}");
    assert!(
        out.starts_with(
            "answer\tHistory waits: the database cannot keep up with the writes, mostly because of a slow disk or too \
             little memory. It goes on by itself; a higher memory under [resources] in bigbrotr.toml gives it more, \
             once the file is applied. Full speed comes back below 150 parts and 25 % of \
             the time of a write.\nfix\tbigbrotr config env && docker compose up -d\n"
        ),
        "{out}"
    );

    let mut cold = part(NOW);
    cold["stages"]["writer"]["cold_holds"] = json!(true);
    let v = build(&rows(governor(NOW, Some(cold))), &d.limits(), NOW).unwrap();
    let out = text::history(&v.history_part().unwrap(), &PIPE);
    let marked: Vec<&str> = out
        .lines()
        .filter(|l| l.ends_with("\twarning:"))
        .map(|l| l.split('\t').next().unwrap())
        .collect();
    assert_eq!(marked, ["old months"], "{out}");
    assert!(
        out.starts_with("answer\tHistory waits: the events of old months fill their part"),
        "{out}"
    );
    assert_eq!(v.doc.roles.collect.unwrap().bottleneck, "writer");

    // The hold of docs/spec/flow.md#history-memory: 7/8 of the limit starts it, 3/4 is where it can end.
    let mut held = part(NOW);
    held["memory"] = json!({ "used_bytes": 7_100_000_000u64, "limit_bytes": 8_000_000_000u64 });
    held["history"]["memory_hold"] = json!(true);
    let v = build(&rows(governor(NOW, Some(held))), &d.limits(), NOW).unwrap();
    let out = text::history(&v.history_part().unwrap(), &PIPE);
    let row = "memory\t7.10 GB\thistory waits at 7.00 GB\twarning:\n";
    assert!(out.contains(row), "{out}");
    assert!(
        out.starts_with(
            "answer\tHistory waits: its part of the memory is full until collect uses less than 6.00 GB."
        ),
        "{out}"
    );

    let calm = build(&rows(governor(NOW, Some(part(NOW)))), &d.limits(), NOW).unwrap();
    let out = text::history(&calm.history_part().unwrap(), &TTY);
    assert!(
        out.starts_with(
            "History is as fast as the relays answer. No setting makes it faster. Nothing to\ndo.\n"
        ),
        "{out}"
    );
}

// Property: history work is left by `history_done` below `history` or by `wanted` alone, judged on the document's own
// fields; with work left the answer is a name of the STAGE column, without it `none`. Source of truth:
// docs/spec/flow.md#status ("History work is left when ...").
#[test]
fn work_left_from_the_document() {
    let d = derived();
    let mut all_done = part(NOW);
    all_done["relays"]["history_done"] = json!(1812);
    let mut g = governor(NOW, Some(all_done.clone()));
    let by_wanted = build(&rows(g.clone()), &d.limits(), NOW).unwrap();
    assert_eq!(by_wanted.doc.roles.collect.unwrap().bottleneck, "sockets");
    g.wanted = 0;
    let none = build(&rows(g), &d.limits(), NOW).unwrap();
    assert_eq!(none.doc.roles.collect.unwrap().bottleneck, "none");
    let left = build(&rows(governor(NOW, Some(part(NOW)))), &d.limits(), NOW).unwrap();
    assert_eq!(left.doc.roles.collect.unwrap().bottleneck, "sockets");
}

// Property: with collect stopped, the credit 0 that the tick of a job writes into the row is not read as collect's: a
// stale part of collect with no stage at its limit gives `none` with no history work left and `sockets` with work left,
// and the last line of `status collect` says so; the same row with a fresh part and credit 0 gives `permits`. A part
// exactly 30 s old is fresh, 1 ms more is stale. Source of truth: docs/spec/flow.md#status, "The bottleneck", step 2
// ("while the `collect` part is fresh") and step 4, and #governor (the tick of a job: credit 0 and cap 0); the rows
// written here.
#[test]
fn bottleneck_reads_collects_credit_only() {
    let d = derived();
    let gone = "bottleneck now: not known, collect does not run.\n";
    let ours = "bottleneck now: permits.\n";
    for (age_ms, work_left, want, says) in [
        (31_000, false, "none", gone),
        (30_001, false, "none", gone),
        (31_000, true, "sockets", gone),
        (30_000, false, "permits", ours),
        (1_000, false, "permits", ours),
    ] {
        let mut p = part(NOW - age_ms);
        if !work_left {
            p["relays"]["history_done"] = p["relays"]["history"].clone();
        }
        let mut job = governor(NOW, Some(p));
        (job.credit, job.cap, job.wanted, job.l) = (0, 0, 0, Some(0.0));
        let v = build(&rows(job), &d.limits(), NOW).unwrap();
        let stages = text::collect(&v.collect_part().unwrap(), &PIPE);
        assert!(
            stages.ends_with(&format!("\n{says}")),
            "{age_ms} ms, work left {work_left}: {stages}"
        );
        assert_eq!(v.doc.roles.collect.unwrap().bottleneck, want);
    }
}

/// 2027-05-10 24:00 UTC, the end of day 10 of a month of 31 days.
const DAY_10: i64 = 1_809_993_600_000;

/// The view at the end of day 10 with `used` bytes received in the month and the cap `cap`.
fn month(used: Option<u64>, cap: Option<u64>) -> View {
    let mut d = derived();
    d.keys.transfer_per_month = cap;
    let mut g = governor(DAY_10 - 1_000, Some(part(DAY_10 - 1_000)));
    let day = u64::try_from((DAY_10 - 1) / 86_400_000).unwrap();
    g.stages["transfer"] = match used {
        Some(used) => {
            json!({ "day": day, "used": used, "live_today": 0, "history_today": 0, "live_last_day": 0 })
        }
        None => json!({}),
    };
    build(&rows(g), &d.limits(), DAY_10 - 1).unwrap()
}

/// The line of the first screen of `v` that starts with `label`.
fn first_line(v: &View, label: &str) -> Option<String> {
    let text = text::status(&v.doc, &TTY);
    text.lines()
        .find(|l| l.starts_with(label))
        .map(str::to_owned)
}

// Property: under a cap of 2 TB and with every relay live the line gives the bytes of the month in the unit of the cap,
// with no mark and no more. A row with no count is `null`, never 0, and prints `—`; a
// count of 0 is one. Source of truth: the arithmetic here, docs/spec/api.md#res-status (`traffic`) and
// docs/spec/cli.md#status.
#[test]
fn traffic_against_cap() {
    let v = month(Some(400_000_000_000), Some(2_000_000_000_000));
    assert_eq!(
        v.doc.traffic,
        Some(Traffic {
            month_bytes: Some(400_000_000_000),
            cap_bytes: 2_000_000_000_000,
            cap_reached: false
        })
    );
    assert_eq!(
        first_line(&v, "traffic").as_deref(),
        Some("traffic   0.4 of 2TB this month")
    );

    for (used, want) in [
        (None, "traffic   — of 2TB this month"),
        (Some(0), "traffic   0.0 of 2TB this month"),
    ] {
        let v = month(used, Some(2_000_000_000_000));
        let traffic = v.doc.traffic.unwrap();
        assert_eq!((traffic.month_bytes, traffic.cap_reached), (used, false));
        assert_eq!(first_line(&v, "traffic").as_deref(), Some(want));
    }
}

// Property: the used bytes and the cap have one unit, that of the shortest exact text of the cap, which is the text of the
// file for all caps here but `"1500GB"` and `"1.25TB"`; bytes that round to nothing in that unit say so and are never
// `0.0`. Source of truth: the rule of docs/spec/cli.md#first-screen ("the shortest exact text"); the caps are read by
// the parser of the file, the numbers by hand.
#[test]
fn traffic_in_the_unit_of_the_cap() {
    const MB: u64 = 1_000_000;
    for (cap, used, want) in [
        ("1.5TB", 612_000 * MB, "0.6 of 1.5TB"),
        ("2.5TB", 2_000_000 * MB, "2.0 of 2.5TB"),
        ("2TB", 49_999 * MB, "less than 0.1 of 2TB"),
        ("2TB", 50_000 * MB, "0.1 of 2TB"),
        ("1.5TB", 600 * MB, "less than 0.1 of 1.5TB"),
        ("1.5TB", 1, "less than 0.1 of 1.5TB"),
        ("1500GB", 612_000 * MB, "0.6 of 1.5TB"),
        ("1250GB", 612_000 * MB, "612.0 of 1250GB"),
        ("1.25TB", 612_000 * MB, "612.0 of 1250GB"),
        ("800GB", 612_340 * MB, "612.3 of 800GB"),
        ("800GB", 600 * MB, "0.6 of 800GB"),
        ("1.5GB", 600 * MB, "0.6 of 1.5GB"),
        ("500MB", 41 * MB, "41.0 of 500MB"),
        ("2TiB", 1 << 40, "1.0 of 2TiB"),
    ] {
        let v = month(Some(used), Some(config::size::parse(cap).unwrap()));
        let line = first_line(&v, "traffic").unwrap();
        let fact = line.strip_prefix("traffic   ").unwrap();
        assert_eq!(fact.split(" this month").next(), Some(want), "{used} {cap}");
    }
}

// Property: with relays that the traffic limit keeps out of live the line says how many are live and how the others are
// read; a month at its cap says that, with `!`, and until when collect waits, from the last thousandth of the cap on.
// Source of truth: docs/spec/flow.md#live-cap and docs/spec/cli.md#status; the counts by hand.
#[test]
fn traffic_names_the_relays_out_of_live() {
    const TB: u64 = 1_000_000_000_000;
    let mut v = month(Some(TB), Some(2 * TB));
    let relays = &mut v.doc.roles.collect.as_mut().unwrap().relays;
    (relays.live, relays.beyond_traffic) = (relays.live - 1_300, 1_300);
    let all = first_line(&month(None, Some(TB)), "collect").unwrap();
    assert!(all.contains("of 1,812 relays answer"), "{all}");
    assert_eq!(
        first_line(&v, "traffic").as_deref(),
        Some("traffic   1.0 of 2TB this month · live on 342 of 1,812 relays")
    );
    for (used, reached) in [
        (2 * TB - 2 * TB / 1_000 - 1, false),
        (2 * TB - 2 * TB / 1_000, true),
        (3 * TB, true),
    ] {
        let v = month(Some(used), Some(2 * TB));
        assert_eq!(v.doc.traffic.unwrap().cap_reached, reached, "{used}");
        let text = text::status(&v.doc, &TTY);
        assert_eq!(text.contains("the cap is reached"), reached, "{text}");
    }
}

// Property: with no cap (the shipped example file), or a cap of 0, which is none, `traffic` is `null` in the document
// and the first screen has no line for it. Source of truth: docs/spec/api.md#res-status and docs/spec/cli.md#status.
#[test]
fn traffic_null_without_cap() {
    assert_eq!(derived().transfer_per_month, None);
    for cap in [None, Some(0)] {
        let v = month(Some(400_000_000_000), cap);
        let doc = serde_json::to_value(&v.doc).unwrap();
        assert_eq!(doc.get("traffic"), Some(&Value::Null), "{cap:?}");
        assert_eq!(first_line(&v, "traffic"), None, "{cap:?}");
    }
}

// Property: `status` says what the network carries while that is less than the key: the pace, the key, the pace that broke
// it and when, and that it is the key again by itself 24 h after that; that the network takes no new connection now, or none
// over IPv4; and where it holds fewer connections than there are relays, how many it holds and what the person can do: the
// key, 9/10 of them, or another network. While nothing broke it, or when the key is as low as what it carries, `network` is
// `null` and has no line. Source of truth: docs/spec/api.md#res-status (`network`), docs/spec/collect.md#learned-pace; the
// numbers by hand.
#[test]
fn network_names_its_pace_and_its_connections() {
    let now = NOW;
    let of = |path, learned: Option<(u32, u32)>, holds, key| {
        let mut rows = rows(governor(now, Some(part(now))));
        let learned = learned.map(|(pace, broke)| Learned {
            pace,
            broke,
            broke_at_ms: now - 3 * 3_600_000,
        });
        let kept = Kept {
            learned,
            holds,
            path,
        };
        rows.path = kept;
        let limits = Limits {
            new_connections_per_second: key,
            ..derived().limits()
        };
        let v = build(&rows, &limits, now).unwrap();
        let text = text::status(&v.doc, &TTY);
        let lines = text.lines().skip_while(|l| !l.starts_with("network"));
        let mut said = lines.clone().take(1).collect::<Vec<_>>();
        said.extend(lines.skip(1).take_while(|l| l.starts_with(' ')));
        (v.doc.network, said.join("\n"))
    };
    let (doc, text) = of(path::Path::Works, Some((2, 20)), None, 20);
    let want = NetworkPace {
        broken: None,
        connections_per_s: 2,
        connections_per_s_max: 20,
        broke_per_s: Some(20),
        broke_ms: Some(now - 3 * 3_600_000),
        holds: None,
    };
    assert_eq!(doc, Some(want));
    assert_eq!(
        text,
        "network   opens 2 connections/s, set to 20 · 20/s broke it 3 h ago\n          \
         it rises by itself, to 20/s in 21 h"
    );
    let (doc, text) = of(path::Path::Broken, None, None, 20);
    assert_eq!(doc.unwrap().broken, Some(Broken::All));
    assert_eq!(
        text,
        "network   takes no new connection now !\n          one relay at a time tries it\n          \
         if other programs do connect: bigbrotr status census -v"
    );
    // It goes on over IPv6.
    let (doc, text) = of(path::Path::BrokenV4, Some((1, 20)), None, 20);
    assert_eq!(doc.unwrap().broken, Some(Broken::V4));
    let v4 = "network   takes no new connection over IPv4 now !\n          one relay at a time tries it\n          \
         if other programs do connect: bigbrotr status census -v";
    assert!(text.starts_with(v4), "{text}");
    assert!(text.contains("opens 1 connection/s, set to 20"), "{text}");
    let (doc, text) = of(path::Path::Broken, Some((1, 2)), Some(320), 20);
    assert_eq!(doc.unwrap().holds, Some(320));
    assert_eq!(
        text,
        "network   takes no new connection beside 320 open ones !\n          \
         set [resources] connections = 288 · or use a network that holds more\n          \
         opens 1 connection/s, set to 20 · 2/s broke it 3 h ago\n          \
         it rises by itself, to 20/s in 21 h"
    );
    let (doc, text) = of(path::Path::Broken, None, Some(1), 1);
    assert_eq!(doc.unwrap().connections_per_s, 1);
    assert!(text.contains("connections = 1 ·"), "{text}");
    for (learned, key) in [(None, 20), (Some((2, 20)), 2)] {
        assert_eq!(
            of(path::Path::Works, learned, None, key),
            (None, String::new())
        );
    }
}

// Property: a start 31 min ago prints `up 31 min` on the first screen and in `status collect`, and no text of `status`
// writes a rate as `cps`. Source of truth: docs/spec/cli.md#status (the ages of its examples) and
// docs/spec/README.md#vocabulary.
#[test]
fn uptime_and_rate_words() {
    let mut started = part(NOW - 1_000);
    started["since_ms"] = json!(NOW - 31 * 60_000 - 5_000);
    let v = build(
        &rows(governor(NOW - 1_000, Some(started))),
        &derived().limits(),
        NOW,
    )
    .unwrap();
    for style in [PIPE, TTY] {
        let first = text::status(&v.doc, &style);
        let collect = text::collect(&v.collect_part().unwrap(), &style);
        for text in [&first, &collect] {
            assert!(text.contains("up 31 min"), "{text}");
        }
        for text in [
            first,
            collect,
            text::history(&v.history_part().unwrap(), &style),
            text::disk(&v.disk_part(DiskFreeMin::Auto).unwrap(), &style),
        ] {
            assert!(!text.contains("cps"), "{text}");
        }
    }
}

/// The relay of the hostile case: a URL with a path, an error text with an escape sequence and a bidirectional
/// override, and a reject reason key with a control character.
pub(crate) async fn hostile_relay(db: &TempDb) -> RelayUrl {
    let url = canonical("wss://Relay.Example.org/a%20b?x=1").unwrap();
    let id = db.store().relay_id(&url, "operator").await.unwrap().0;
    let tick = Tick {
        socket: Socket::Backoff,
        class: Some(Class::Paged),
        attempts: 3,
        last_error: Some("closed \u{1b}[31mred\u{202e}txt".to_owned()),
        live_rate: Some(412.0),
        cold_bytes: Some(6_200_000),
        invalid: Some(json!({"bad\u{7}sig": 2})),
        seen_on_no_other: Some(0.004),
        ..Tick::new(i32::try_from(id).unwrap())
    };
    relay_status::upsert_changed(db.postgres(), at(NOW - 5_000), &[tick])
        .await
        .unwrap();
    url
}

/// The text of a document written as JSON and read back, which equals the text of the document itself.
fn saved<T: Serialize + serde::de::DeserializeOwned>(
    doc: &T,
    text: impl Fn(&T) -> String,
) -> String {
    let read: T = serde_json::from_str(&serde_json::to_string(doc).unwrap()).unwrap();
    let got = text(&read);
    assert_eq!(got, text(doc));
    got
}

/// 1 GB.
const GB: u64 = 1_000_000_000;

/// `capped_at` at the end of `day` (days since 1970).
fn capped(day: i64, bytes: [u64; 4]) -> String {
    capped_at((day + 1) * 86_400_000 - 1, bytes)
}

/// The text of `status history` at `now` under a cap of 2 TB, in a pipe: the bytes of the month, then of this day by live
/// and by history, and the live of the day before, in GB.
fn capped_at(now: i64, [used, live_today, history_today, live_last_day]: [u64; 4]) -> String {
    let mut d = derived();
    d.keys.transfer_per_month = Some(2_000 * GB);
    let day = now.div_euclid(86_400_000);
    let mut g = governor(now, Some(part(now)));
    g.stages["transfer"] = json!({ "day": day, "used": used * GB, "live_today": live_today * GB,
        "history_today": history_today * GB, "live_last_day": live_last_day * GB });
    text::history(
        &build(&rows(g), &d.limits(), now)
            .unwrap()
            .history_part()
            .unwrap(),
        &PIPE,
    )
}

// Property: the sentence on the traffic says when history really goes on: at the next half hour that gives it something
// while the quota of the day has more to come; at 00:00 UTC only when the next day has a quota; with the cap reached, or with live alone above its part of a day, on the 1st of the next month; with live above
// what a new month gives, no day. Below the quota there is no such sentence. Source of truth: the formula of
// docs/spec/flow.md#transfer, by hand for a cap of 2,000 GB and 22 days left: (2,000 - 936) / 22 - 4 = 44 GB today and
// (2,000 - 1,000) / 21 - 4 = 43 tomorrow; (2,000 - 1,890) / 22 - 10 < 0; a day of June has 2,000 / 30 = 66 GB.
#[test]
fn history_says_when_traffic_goes_on() {
    let may_10 = DAY_10 / 86_400_000 - 1;
    let june = "until 2027-06-01 00:00 UTC";
    let cap = "the traffic of this month is at transfer_per_month,";
    let live = "live alone uses what transfer_per_month leaves,";
    for (day, bytes, want) in [
        (
            may_10,
            [1_000, 4, 60, 4],
            "it has used the traffic of today, and goes on at 00:00 UTC".to_owned(),
        ),
        (may_10, [2_100, 0, 0, 0], format!("{cap} {june}")),
        (may_10, [2_000, 0, 0, 0], format!("{cap} {june}")),
        // The last day of the month.
        (may_10 + 21, [2_100, 0, 0, 0], format!("{cap} {june}")),
        // Live of this day took the rest of the cap after history had used its quota of (2,000 - 1,950) / 22 GB.
        (may_10, [2_013, 60, 3, 0], format!("{cap} {june}")),
        (
            may_10,
            [1_900, 10, 0, 10],
            format!("{live} at this pace {june}"),
        ),
        (
            may_10,
            [1_900, 90, 0, 100],
            "live alone uses more traffic than transfer_per_month gives".to_owned(),
        ),
        // As much live as each day of June gives, 66 GB and a rest.
        (
            may_10,
            [2_100, 67, 0, 67],
            "live alone uses more traffic than transfer_per_month gives".to_owned(),
        ),
    ] {
        let out = capped(day, bytes);
        assert!(
            out.starts_with(&format!("answer\tHistory waits: {want}. A higher")),
            "{bytes:?}: {out}"
        );
        let quota = out.lines().find(|l| l.starts_with("traffic\t")).unwrap();
        assert!(quota.ends_with("\twarning:"), "{quota}");
        assert!(!quota.contains("waits at 0 MB"), "{quota}");
    }
    // (1,980 - 977) / 22 - 4 = 41.59 GB a day: 21 parts of 48 are 18.2 GB at 10:10, and 22 are 19.1.
    let at_10_10 = may_10 * 86_400_000 + 610 * 60_000;
    let out = capped_at(at_10_10, [1_000, 4, 19, 4]);
    let want = "it has used the traffic that it has got so far, and goes on at 10:30 UTC";
    assert!(
        out.starts_with(&format!("answer\tHistory waits: {want}. A higher")),
        "{out}"
    );
    assert!(
        out.contains("history waits at 18 GB now, at 42 GB in the day"),
        "{out}"
    );
    let out = capped(may_10, [1_000, 4, 40, 4]);
    assert!(
        out.starts_with("answer\tHistory is as fast as the relays answer. No setting makes it faster. Nothing to do.\n"),
        "{out}"
    );
}

// Property: `status disk` never gives an old reading as the state of now: it says how old the reading is, and with a
// collect that does not run it says so, gives the command that starts it, and promises nothing within 60 s. With collect
// running, or with a fresh reading of a job, the reading has no age. Source of truth: docs/spec/flow.md#disk (the
// guards are of a collect that runs) and #status ("older than 3 ticks (30 s) is stale"); the rows written here.
#[test]
fn disk_part_says_what_is_old() {
    let d = derived();
    let days_5 = 5 * 86_400_000;
    let text = |row_age: i64, collect_age: Option<i64>| {
        let mut g = governor(NOW - row_age, collect_age.map(|age| part(NOW - age)));
        (g.disk_free, g.guard) = (12_000_000_000, Guard::Collection);
        let doc = build(&rows(g), &d.limits(), NOW)
            .unwrap()
            .disk_part(DiskFreeMin::Auto)
            .unwrap();
        text::disk(&doc, &PIPE)
    };
    let resumes = "collection resumes within 60 s; nothing to restart";
    let fix = "\nfix\tdocker compose up -d --no-recreate collect";

    let old = text(days_5, Some(days_5));
    assert!(old.contains("\ncollect\tstale\tlast tick 5 d ago"), "{old}");
    assert!(old.contains("\tread 5 d ago"), "{old}");
    assert!(old.contains(fix) && !old.contains("within 60 s"), "{old}");
    // The tick of a job reads the disk now; collect is down all the same.
    let job = text(1_000, Some(days_5));
    assert!(!job.contains("\tread "), "{job}");
    assert!(job.contains(fix) && !job.contains("within 60 s"), "{job}");
    let never = text(1_000, None);
    assert!(never.contains(" Collect has not started yet: "), "{never}");
    assert!(
        never.contains(fix) && !never.contains("within 60 s"),
        "{never}"
    );

    let runs = text(30_000, Some(30_000));
    assert!(runs.contains(resumes) && !runs.contains(fix), "{runs}");
    assert!(
        !runs.contains("\tread ") && !runs.contains("\ncollect\t"),
        "{runs}"
    );
}

// Property: a share that collect does not measure is null in the document and `—` in the table, and holds no stage: with
// no work left the bottleneck is `none`; the same share measured at 0.9 is `admission`. Source of truth:
// docs/spec/api.md#conventions ("a value that was not measured is `null`, never `0`").
#[test]
fn verify_busy_not_measured() {
    let d = derived();
    let view = |share: Value| {
        let mut p = part(NOW);
        p["relays"]["history_done"] = p["relays"]["history"].clone();
        p["stages"]["admission"]["verify_busy_share"] = share;
        let mut g = governor(NOW, Some(p));
        g.wanted = 0;
        build(&rows(g), &d.limits(), NOW).unwrap()
    };
    let v = view(Value::Null);
    let doc = serde_json::to_value(v.collect_part().unwrap()).unwrap();
    assert_eq!(
        doc["stages"]["admission"].get("verify_busy_share"),
        Some(&Value::Null)
    );
    let out = text::collect(&v.collect_part().unwrap(), &PIPE);
    assert!(out.contains("verify busy —"), "{out}");
    assert_eq!(v.doc.roles.collect.unwrap().bottleneck, "none");
    assert_eq!(
        view(json!(0.9)).doc.roles.collect.unwrap().bottleneck,
        "admission"
    );
}

// Property: the text of the first screen and of each part rendered from its saved document (written as JSON and read
// back) equals the text of the document before; the text of a running and of a stale collect alike. Text from a
// relay prints with its control and bidirectional characters as escapes. Source of truth: docs/spec/cli.md#rules
// (the text is a rendering of the document and nothing more) and docs/spec/security.md#output.
#[tokio::test]
async fn renders_from_document() {
    let db = TempDb::new().await;
    let d = derived();
    let url = db.postgres_url();
    let relay_url = hostile_relay(&db).await;
    for at_ms in [NOW - 2_000, NOW - 120_000] {
        let mut g = governor(NOW - 1_000, Some(part(at_ms)));
        g.p = Some(412.0);
        row::upsert(db.postgres(), &g).await.unwrap();
        let (collect, _) = relay_now(&url, &relay_url, false, NOW).await.unwrap();
        let ticks = collect.unwrap().state == RoleState::Running;
        assert_eq!(ticks, at_ms == NOW - 2_000);
        let v = view(&engines(&url), &d.limits(), no_file(), NOW)
            .await
            .ok()
            .unwrap();
        for style in [PIPE, TTY] {
            for text in [
                saved(&v.doc, |doc| text::status(doc, &style)),
                saved(&v.collect_part().unwrap(), |doc| text::collect(doc, &style)),
                saved(&v.history_part().unwrap(), |doc| text::history(doc, &style)),
                saved(&v.disk_part(DiskFreeMin::Auto).unwrap(), |doc| {
                    text::disk(doc, &style)
                }),
            ] {
                assert!(!text.is_empty());
            }
        }
        let first = text::status(&v.doc, &TTY);
        assert!(first.contains("1,642 of 1,812 relays answer"), "{first}");
        let stages = text::collect(&v.collect_part().unwrap(), &TTY);
        // a tick of 2 min ago is of a collect that does not run
        let now = match at_ms == NOW - 2_000 {
            true => "bottleneck now: engine.\n",
            false => "bottleneck now: not known, collect does not run.\n",
        };
        assert!(stages.ends_with(now), "{stages}");
    }
    let (collect, now) = relay_now(&url, &relay_url, false, NOW).await.unwrap();
    // a terminal shows the last error of a socket that is not connected
    let mut relay: bigbrotr_core::doc::RelayDoc = crate::render::examples::golden("relay");
    relay.live.as_mut().unwrap().socket = "backoff".to_owned();
    let doc = crate::relay::RelayShown {
        relay,
        now,
        collect,
        auth: false,
    };
    for style in [PIPE, TTY] {
        let out = saved(&doc, |doc| crate::render::relay::relay(doc, &style));
        assert!(
            !out.chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t'),
            "{out:?}"
        );
        assert!(!out.contains('\u{202e}'), "{out:?}");
        assert!(out.contains("\\u{001b}[31mred\\u{202e}txt"), "{out}");
        assert!(out.contains("bad\\u{0007}sig 2"), "{out}");
    }
    // A relay of the registry with no row yet, and a URL of no relay.
    let added = canonical("wss://added.example.org").unwrap();
    db.store().relay_id(&added, "operator").await.unwrap();
    for none in [added, canonical("wss://no.such.example.org").unwrap()] {
        assert_eq!(relay_now(&url, &none, false, NOW).await.unwrap().1, None);
    }
}

// Property: `relay show` of a relay whose host spent its budget names the time of the next connection; on a host of the
// user it names no limit of the host, and the budget of the relay stays. Source of truth: docs/spec/collect.md#own-hosts,
// and #limits: 60 a host and one back each minute, 12 a relay, 20 requests a minute.
#[tokio::test]
async fn an_own_host_shows_no_limit() {
    let db = TempDb::new().await;
    let url = db.postgres_url();
    let relay = canonical("wss://relay.example.org").unwrap();
    let id = db.store().relay_id(&relay, "operator").await.unwrap();
    let c = Coordination::connect(&url).await.unwrap();
    c.count_connection(id, at(NOW)).await.unwrap();
    let spent = "UPDATE host SET conns_full = $1";
    db.postgres()
        .execute(spent, &[&at(NOW + 3_600_000)])
        .await
        .unwrap();
    for (own, left, per_minute, next, words) in [
        (
            false,
            Some((0, 60)),
            Some(20),
            Some(NOW + 60_000),
            "(host 0 of 60)",
        ),
        (true, None, None, None, "(your own host: no limit)"),
    ] {
        let now = relay_now(&url, &relay, own, NOW).await.unwrap().1;
        let h = now.as_ref().unwrap().host;
        assert_eq!(h.host_connections_left.zip(h.host_connections_max), left);
        assert_eq!(
            (h.requests_per_minute_max, h.next_connection_ms),
            (per_minute, next)
        );
        assert_eq!(
            (h.relay_connections_left, h.relay_connections_max),
            (11, 12)
        );
        let doc = crate::relay::RelayShown {
            relay: crate::render::examples::golden("relay"),
            now,
            collect: None,
            auth: false,
        };
        let text = crate::render::relay::relay(
            &doc,
            &crate::cli::Style {
                detail: true,
                ..PIPE
            },
        );
        assert!(
            text.contains(&format!("new connections left 11 of 12 {words}")),
            "{text}"
        );
    }
}

// Property (`status::one_builder`): on the same rows and limits the command and `Query::status` give the same document
// byte for byte without its times, with a live collect, a stale one and none; the configuration keys are `null` from
// `Query::status`. Source of truth: one builder, docs/spec/code.md#workspace.
#[tokio::test]
async fn one_builder() {
    let db = TempDb::new().await;
    let url = db.postgres_url();
    let now = crate::date::now_ms();
    role_status::upsert(db.postgres(), &maintain(Some(json!([]))))
        .await
        .unwrap();
    let timeless = |doc: &StatusDoc| {
        let mut doc = serde_json::to_value(doc).unwrap();
        doc["as_of_ms"] = Value::Null;
        for role in ["collect", "maintain"] {
            if let Some(age) = doc["roles"][role].get_mut("heartbeat_age_s") {
                *age = Value::Null;
            }
        }
        doc.to_string()
    };
    for (derived, collect) in [
        (derived(), part(now)),
        (derived(), part(now - 600_000)),
        (monitor_only(), part(now)),
    ] {
        let g = governor(now, Some(collect));
        row::upsert(db.postgres(), &g).await.unwrap();
        let limits = derived.limits();
        let mut command = Source {
            no_bandwidth: false,
            part: None,
            // the core has read no ClickHouse
            engines: Engines {
                clickhouse: Some("http://reader:x@127.0.0.1:1/bigbrotr".to_owned()),
                ..engines(&url)
            },
            file: (Config::default(), derived),
            path: no_file().to_owned(),
            pools: Pools::new(&[], &[]),
        };
        let Ok(Reading::First(doc)) = command.read().await else {
            panic!("the command gives no first screen");
        };
        // At the time of the command: what is late depends on it, and a slow host reads late.
        let mut c = Coordination::connect(&url).await.unwrap();
        let core = Query::status(&mut c, &limits, at(doc.as_of_ms))
            .await
            .unwrap();
        assert_eq!(
            (
                &core.config_hash,
                core.config_applied,
                core.generated_current
            ),
            (&None, None, None)
        );
        assert_eq!(timeless(&doc), timeless(&core));
    }
}

// Property (`status::seen_days`): `events_today` and `events_yesterday` are the new events of the two UTC days of the
// reader: an epoch before 00:00 and one after it count in their own day; after a midnight with no epoch the new day has
// none, and a second midnight moves the counts again. Source of truth: the epochs written here at times of the test,
// docs/spec/api.md#res-status (`seen`).
#[tokio::test]
async fn seen_days() {
    use bigbrotr_core::permit::{Pool, PoolKind};
    use bigbrotr_core::verify::admit;
    use bigbrotr_core::{KindPolicy, Level, Method, Received, RelayId, SessionId};
    use bigbrotr_replay::fixtures::synthetic;
    use bigbrotr_store::dedupe::Seen as Known;
    use bigbrotr_store::testkit;

    let db = TempDb::new().await;
    let d = derived();
    let url = db.postgres_url();
    row::upsert(db.postgres(), &governor(NOW, Some(part(NOW))))
        .await
        .unwrap();
    let relay = canonical("wss://days.example.org").unwrap();
    let relay: RelayId = db.store().relay_id(&relay, "operator").await.unwrap();
    let mut events = synthetic(9).into_iter();
    let mut w = db.writer().await;
    let mut commit = async |number: u64, at_ms: i64, new: usize| {
        let mut e = testkit::epoch(number);
        for event in events.by_ref().take(new) {
            let raw = event.to_json();
            let len = u64::try_from(raw.len()).unwrap();
            let copy = Received {
                relay,
                session: SessionId(1),
                method: Method::Req,
                access: bigbrotr_core::Access::Anon,
                raw: raw.into(),
                recv_ms: at_ms - 1_000,
                permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
            };
            let copy = admit(&copy, &KindPolicy::all(Level::Full), 1 << 20, |_| None).unwrap();
            e.push(copy, Known::New);
        }
        testkit::seal(&mut e, at_ms, at_ms);
        w.commit(&e).await.unwrap();
    };
    let days = async |now_ms: i64| {
        let seen = view(&engines(&url), &d.limits(), no_file(), now_ms)
            .await
            .ok()
            .unwrap()
            .doc
            .seen
            .unwrap();
        (seen.events_today, seen.events_yesterday, seen.events)
    };
    let midnight = NOW.div_euclid(DAY_MS) * DAY_MS + DAY_MS;
    commit(1, midnight - 10_000, 3).await;
    assert_eq!(days(midnight - 1).await, (3, 0, 3));
    assert_eq!(days(midnight).await, (0, 3, 3));
    commit(2, midnight + 5_000, 2).await;
    assert_eq!(days(midnight + 5_001).await, (2, 3, 5));
    assert_eq!(days(midnight + DAY_MS).await, (0, 2, 5));
    commit(3, midnight + DAY_MS, 4).await;
    assert_eq!(days(midnight + DAY_MS).await, (4, 2, 9));
    assert_eq!(days(midnight + 4 * DAY_MS).await, (0, 0, 9));
}

// Property: a read while collect commits tick after tick sees one tick whole: every number of the view comes from the
// same commit, the governor row, the newest epoch, the chain times of the newest 30 epochs and the marked days alike.
// Source of truth: the version written into each row of one transaction here, and the nearest-rank p95 of the chain
// times `start..=v` of the epochs that a reader of version `v` sees, worked out by hand (docs/spec/flow.md#status).
#[tokio::test]
async fn one_tick_per_read() {
    let db = TempDb::new().await;
    let d = derived();
    let url = db.postgres_url();
    let write = |v: i64| {
        let mut p = part(NOW + v);
        p["relays"]["live"] = json!(v);
        p["memory"]["used_bytes"] = json!(v);
        let mut g = governor(NOW + v, Some(p));
        (g.credit, g.wanted) = (v, v);
        g
    };
    row::upsert(db.postgres(), &write(0)).await.unwrap();
    let pg = db.postgres();
    // Tick `v`: the governor row, epoch `v` with a chain time of `v` ms, and insert day `v` marked, in one commit.
    let writes = async {
        for v in 1..=300 {
            pg.batch_execute("BEGIN").await.unwrap();
            row::upsert(pg, &write(v)).await.unwrap();
            let chain = i32::try_from(v).unwrap();
            pg.execute(
                "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) VALUES ($1, 'live', now(), 0, 1, $2)",
                &[&v, &chain],
            )
            .await
            .unwrap();
            marked_day::mark(pg, Locator::IdIndex, chain, at(NOW))
                .await
                .unwrap();
            pg.batch_execute("COMMIT").await.unwrap();
        }
    };
    let reads = async {
        let mut seen = Vec::new();
        for _ in 0..100 {
            let v = view(&engines(&url), &d.limits(), no_file(), NOW)
                .await
                .ok()
                .unwrap();
            let role = v.doc.roles.collect.unwrap();
            let version = i64::from(role.relays.live);
            let governor = v.governor.unwrap();
            assert_eq!(governor.credit, version.unsigned_abs());
            assert_eq!(governor.wanted, version.unsigned_abs());
            assert_eq!(
                v.doc.memory.collect.used_bytes,
                Some(version.unsigned_abs())
            );
            assert_eq!(v.collect.unwrap().at_ms, NOW + version);
            assert_eq!(v.marked_days, version.unsigned_abs());
            if version == 0 {
                assert_eq!((v.epoch, v.doc.lag.chain_s), (None, None));
            } else {
                let n = version.min(30);
                let start = version - n + 1;
                let rank = (n * 95 + 99) / 100;
                let p95 = (start + rank - 1) as f64 / 1000.0;
                assert_eq!(v.epoch, Some(version));
                assert_eq!(v.doc.lag.chain_s, Some(p95), "{version}");
            }
            seen.push(version);
        }
        seen
    };
    let ((), seen) = tokio::join!(writes, reads);
    assert!(seen.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");
}

#[test]
fn limits_and_chain() {
    let d = derived();
    let mut r = rows(governor(NOW, Some(part(NOW))));
    r.epochs = (1..=20)
        .map(|i| Batch {
            epoch: i,
            w: at(NOW),
            ins: 0,
            rows: 1,
            chain_ms: i32::try_from(i * 100).unwrap(),
        })
        .collect();
    let v = build(&r, &d.limits(), NOW).unwrap();
    // Nearest rank: the 19th of 20 sorted values.
    assert!((v.doc.lag.chain_s.unwrap() - 1.9).abs() < 1e-9);
    r.epochs.clear();
    let none = build(&r, &d.limits(), NOW).unwrap();
    assert_eq!(none.doc.lag.chain_s, None);
    assert_eq!(v.doc.disk.unwrap().used_bytes, 412_004_118_000);
}

/// `g` as a governor with `disk_free_min = "auto"` writes it on the record of the first column of the table of
/// docs/spec/flow.md#disk: the largest partition 150 GB, so 180 GB.
pub(crate) fn auto_180(mut g: Governor) -> Governor {
    g.stages["store"]["disk_free_min_bytes"] = json!(180_000_000_000u64);
    g.stages["store"]["largest_partition"] =
        json!({ "table": "events", "partition": "202705", "bytes": 150_000_000_000u64 });
    g
}

// Property: with `"auto"` in the file (the shipped example file) and a largest record partition of 150 GB, `status`
// shows the thresholds of the governor in the document, in `status disk` and in `status history`, never the 10 GB floor
// of the file. The row counts whoever wrote it and however old it is: a fresh row, the row of a collect stopped a day
// ago, and the row of a prune between two ticks of collect, with no `largest_partition` and no part of collect. The
// rows go through PostgreSQL. Source of truth: the table of docs/spec/flow.md#disk, read from the file, and
// docs/spec/flow.md#status (the thresholds come from the row, also from a stale one).
#[tokio::test]
async fn thresholds_of_the_governor_row() {
    let db = TempDb::new().await;
    let d = derived();
    let [refuse, collection, history, alert] =
        config::tests::disk_column(1).map(|gb| (gb * 1e9) as u64);
    let day = 86_400_000;
    let mut prune = auto_180(governor(NOW - 1_000, None));
    prune.stages["store"]
        .as_object_mut()
        .unwrap()
        .remove("largest_partition");
    for (name, g) in [
        ("fresh", auto_180(governor(NOW, Some(part(NOW))))),
        (
            "stale",
            auto_180(governor(NOW - day, Some(part(NOW - day)))),
        ),
        ("prune", prune),
    ] {
        row::upsert(db.postgres(), &g).await.unwrap();
        let v = view(&engines(&db.postgres_url()), &d.limits(), no_file(), NOW)
            .await
            .ok()
            .unwrap();
        let disk = v.doc.disk.unwrap();
        assert_eq!(
            (
                disk.refuse_bytes,
                disk.collection_guard_bytes,
                disk.history_guard_bytes
            ),
            (refuse, collection, history),
            "{name}"
        );
        let why = text::disk(&v.disk_part(DiskFreeMin::Auto).unwrap(), &PIPE);
        for at in [alert, history, collection, refuse] {
            assert!(why.contains(&format!("\nbelow\t{at}\t")), "{name}: {why}");
        }
        let credit = text::history(&v.history_part().unwrap(), &PIPE);
        assert!(
            credit.contains("\thistory stops below 300 GB\t"),
            "{name}: {credit}"
        );
    }
}

// Property: the chain row names the last acknowledged epoch of the live lane by the time of its seal, as a time of day
// in UTC, also while history or an import wrote a later epoch; with no `batch` row of that lane it says "no epoch".
// Source of truth: the sample of docs/spec/flow.md#status (`epoch 10:42:08Z`), and the rows written here: 2026-12-09
// 10:42:08.212 UTC is 1,796,812,928,212 ms.
#[tokio::test]
async fn chain_row_shows_the_seal_time() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    row::upsert(pg, &governor(NOW, Some(part(NOW))))
        .await
        .unwrap();
    let chain = async || {
        let v = view(
            &engines(&db.postgres_url()),
            &derived().limits(),
            no_file(),
            NOW,
        )
        .await
        .ok()
        .unwrap();
        let out = text::collect(&v.collect_part().unwrap(), &PIPE);
        out.lines()
            .find(|l| l.starts_with("chain"))
            .unwrap_or_else(|| panic!("no chain row: {out}"))
            .to_owned()
    };
    let insert = async |epoch: &str, writer: &str| {
        pg.execute(
            &format!(
                "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
                 VALUES ((extract(epoch FROM timestamptz '{epoch}') * 1000)::bigint, '{writer}', now(), 0, 1, 310)"
            ),
            &[],
        )
        .await
        .unwrap();
    };
    insert("2026-12-09 10:43:00+00", "import:1").await;
    assert!(chain().await.contains("no epoch"));
    insert("2026-12-09 10:42:20+00", "bulk").await;
    assert!(chain().await.contains("no epoch"));
    insert("2026-12-09 10:42:06.199+00", "live").await;
    insert("2026-12-09 10:42:08.212+00", "live").await;
    let row = chain().await;
    assert!(row.contains("epoch 10:42:08Z"), "{row}");
}

// Property: a value that the rows do not give is `null` in the document, `—` in the lines of `status collect` that
// print it and "not read" in `status history`, never 0 and never past its threshold: `p` and `m` NULL (the governor
// could not read the engine), `l` NULL, a cap of 0, no `batch` row, no months. The same values read give numbers.
// Source of truth: docs/spec/api.md#res-status ("Not read is null").
#[test]
fn not_read_lines() {
    let d = derived();
    let mut g = governor(NOW, Some(part(NOW)));
    (g.p, g.m, g.l, g.cap) = (None, None, None, 0);
    let v = build(&rows(g), &d.limits(), NOW).unwrap();
    let doc = &v.doc.roles.collect.as_ref().unwrap().governor;
    assert_eq!(
        (doc.credit_share, doc.parts_max, doc.merge_pool_share),
        (None, None, None)
    );
    assert_eq!(v.doc.lag.chain_s, None);
    let line = |out: &str, label: &str| {
        out.lines()
            .rfind(|l| l.split(['\t', ' ']).find(|w| !w.is_empty()) == Some(label))
            .unwrap_or_else(|| panic!("{label}: {out}"))
            .replace('\t', " · ")
    };
    let stages = text::collect(&v.collect_part().unwrap(), &PIPE);
    assert!(stages.contains("\nchain\thistory\t—\t—\t—\n"), "{stages}");
    for (label, want) in [
        (
            "governor",
            "governor · credit — · parts — · merges — · wanted 12408",
        ),
        ("chain", "chain · live — of its 2 s epoch (—)"),
    ] {
        assert_eq!(line(&stages, label), want, "{stages}");
    }
    let memory = line(&stages, "memory");
    assert!(
        memory.contains("clickhouse at most ") && memory.contains("postgres at most "),
        "{memory}"
    );
    let history = v.history_part().unwrap();
    assert_eq!(history.held_by, []);
    let credit = text::history(&history, &PIPE);
    for input in ["parts", "merges", "writes", "slowed"] {
        assert!(
            line(&credit, input).contains("not read"),
            "{input}: {credit}"
        );
    }
    let disk = text::disk(&v.disk_part(DiskFreeMin::Auto).unwrap(), &PIPE);
    assert!(disk.contains("whole months to drop: not read"), "{disk}");
    assert!(disk.contains("\ngrowth\tnot known yet\n"), "{disk}");

    let mut r = rows(governor(NOW, Some(part(NOW))));
    r.epochs = vec![Batch {
        epoch: 1,
        w: at(NOW),
        ins: 0,
        rows: 1,
        chain_ms: 310,
    }];
    let stages = text::collect(
        &build(&r, &d.limits(), NOW).unwrap().collect_part().unwrap(),
        &PIPE,
    );
    for (label, want) in [
        (
            "governor",
            "governor · credit 100 % · parts 87 · merges 31 % · wanted 12408",
        ),
        ("chain", "chain · live 0.31 s of its 2 s epoch (16 %)"),
    ] {
        assert_eq!(line(&stages, label), want, "{stages}");
    }
}

// status::collect_part_without_entries (#2126). Property: a part with no count of the dedupe map, or with a null one,
// is read, and its dedupe line says `map —`; a count of 0 is a count. Hostile: a count as a string, below 0 or with a
// fraction refuses the whole part, never read as 0. Source of truth: docs/spec/flow.md#status (`map —`),
// docs/spec/api.md#res-status ("Not read is null").
#[test]
fn collect_part_without_entries() {
    let d = derived();
    let view = |entries: Option<Value>| {
        let mut p = part(NOW);
        let dedupe = p["stages"]["dedupe"].as_object_mut().unwrap();
        dedupe.remove("entries");
        dedupe.extend(entries.map(|n| ("entries".to_owned(), n)));
        build(&rows(governor(NOW, Some(p))), &d.limits(), NOW)
    };
    for (entries, want) in [
        (None, "map —"),
        (Some(Value::Null), "map —"),
        (Some(json!(0)), "map 0 ids"),
    ] {
        let out = text::collect(&view(entries).unwrap().collect_part().unwrap(), &PIPE);
        let line = out.lines().find(|l| l.starts_with("dedupe")).unwrap();
        assert!(line.split('\t').any(|cell| cell == want), "{line}");
    }
    for entries in [json!("24"), json!(-1), json!(24.0)] {
        let refused = view(Some(entries.clone()));
        assert!(matches!(refused, Err(Unread::Collect(_))), "{entries}");
    }
}

// Property: a `governor` row whose `store` part lacks `tables_bytes`, `volume_bytes` or `disk_free_min_bytes` is
// refused, never read as 0 bytes nor as the value of the file; the governor writes the three with each row. A value
// that is no whole number of bytes is no value. A `disk_free_min_bytes` of 0 is one (a file with "0GB", or a prune on
// an engine with no refusal and no row before it): no free space is below a guard; the largest value overflows no
// threshold. Source of truth: docs/spec/api.md#res-status and crates/store/src/governor.rs (the row it writes).
#[test]
fn store_part_without_sizes() {
    let d = derived();
    for key in ["tables_bytes", "volume_bytes", "disk_free_min_bytes"] {
        let mut g = governor(NOW, Some(part(NOW)));
        g.stages["store"].as_object_mut().unwrap().remove(key);
        assert_eq!(
            build(&rows(g), &d.limits(), NOW).map(drop),
            Err(Unread::Store(key))
        );
        for odd in [
            json!("180000000000"),
            json!(-1),
            json!(1.5),
            json!(1e30),
            Value::Null,
            json!({}),
        ] {
            let mut g = governor(NOW, Some(part(NOW)));
            g.stages["store"][key] = odd.clone();
            assert_eq!(
                build(&rows(g), &d.limits(), NOW).map(drop),
                Err(Unread::Store(key)),
                "{key} {odd}"
            );
        }
    }
    for (value, refuse, history) in [(0, 0, 0), (u64::MAX, u64::MAX, u64::MAX)] {
        let mut g = governor(NOW, Some(part(NOW)));
        g.stages["store"]["disk_free_min_bytes"] = json!(value);
        let v = build(&rows(g), &d.limits(), NOW).unwrap();
        let disk = v.doc.disk.unwrap();
        assert_eq!(
            (disk.refuse_bytes, disk.history_guard_bytes),
            (refuse, history)
        );
        let why = text::disk(&v.disk_part(DiskFreeMin::Auto).unwrap(), &PIPE);
        let past = why
            .lines()
            .filter(|l| l.starts_with("below\t") && !l.ends_with(" above it"))
            .count();
        assert_eq!(past, if value == 0 { 0 } else { 4 }, "{why}");
    }
    let mut g = governor(NOW, None);
    g.stages.as_object_mut().unwrap().remove("store");
    assert_eq!(
        build(&rows(g), &d.limits(), NOW).map(drop),
        Err(Unread::Store("volume_bytes"))
    );
}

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
        reading: None,
    }
}

/// The `role_status` row of a maintain that evaluated the rules at `NOW`, with `setup` as its gaps.
fn maintain(setup: Option<Value>) -> RoleStatus {
    let mut fields = serde_json::Map::new();
    fields.insert(EVALUATED.to_owned(), json!(NOW));
    if let Some(gaps) = setup {
        fields.insert(SETUP.to_owned(), gaps);
    }
    RoleStatus {
        role: Role::Maintain,
        at: at(NOW),
        state: role_status::State::Running,
        since: at(NOW - 60_000),
        fields,
    }
}

/// The `notify` line of the default text of `status` in a pipe; `None`: no such line.
fn notify_line(v: &View) -> Option<String> {
    text::status(&v.doc, &PIPE)
        .lines()
        .find_map(|l| l.strip_prefix("notify\t"))
        .map(str::to_owned)
}

// status::alert_targets. Property: `setup`, `notify` and `heartbeat` come from the row of maintain and the rows of
// `alert_state`, written and read through PostgreSQL: on is a target with no gap, with its last delivery; the time of a
// target that fails is that of the first change that no request delivered since the last answered one, so the line says
// since when; a failure before an answered request is over; a target that is off shows no old delivery; the heartbeat
// has its own row, whose error is no error of `notify_url`. With no maintain, or with a row that holds no such list (an
// older build, or hostile bytes), the three are `null` and the text has no line. An error with control characters
// prints inert. Source of truth: docs/spec/api.md#res-status (`setup`, `notify`, `heartbeat`; not read is `null`),
// docs/spec/cli.md#status (the notify line), docs/spec/flow.md#alerts ("notify failed since"), the rows written here.
#[tokio::test]
async fn alert_targets() {
    let db = TempDb::new().await;
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let d = derived();
    row::upsert(db.postgres(), &governor(NOW, Some(part(NOW))))
        .await
        .unwrap();
    stopped(&db, Role::Census).await;
    stopped(&db, Role::Serve).await;
    let gaps = |backup, notify, heartbeat| Some(json!(setup_gaps(backup, notify, heartbeat, true)));
    let read_back = async |fields: Option<Value>, rows: &[Alert]| {
        c.upsert_role_status(&maintain(fields)).await.unwrap();
        db.postgres()
            .batch_execute("DELETE FROM alert_state")
            .await
            .unwrap();
        c.put_alerts(rows).await.unwrap();
        view(&engines(&db.postgres_url()), &d.limits(), no_file(), NOW)
            .await
            .ok()
            .unwrap()
    };
    let delivery = |on, last_sent_ms, last_error: Option<&str>| {
        Some(Delivery {
            on,
            last_sent_ms,
            last_error: last_error.map(str::to_owned),
        })
    };

    let v = view(&engines(&db.postgres_url()), &d.limits(), no_file(), NOW)
        .await
        .ok()
        .unwrap();
    assert_eq!(
        (&v.doc.setup, &v.doc.notify, &v.doc.heartbeat),
        (&None, &None, &None)
    );
    assert_eq!(notify_line(&v), None, "no maintain ever ran");
    let none_on = read_back(gaps(false, false, false), &[]).await;
    let ids: Vec<SetupId> = none_on
        .doc
        .setup
        .as_ref()
        .unwrap()
        .iter()
        .map(|g| g.id)
        .collect();
    assert_eq!(ids, [SetupId::Backup, SetupId::Notify, SetupId::Heartbeat]);
    assert_eq!(notify_line(&none_on), None, "the line `setup` says it");

    let sent = NOW - 600_000;
    let beat = alert(
        HEARTBEAT,
        None,
        None,
        Some((NOW - 10_000, Some("HTTP 500"))),
    );
    let failed = Some("HTTP 503");
    let first_failed = alert("DiskLow", Some(sent), None, Some((sent + 900_000, failed)));
    for (rows, want, line) in [
        (vec![], delivery(true, None, None), "on"),
        (
            vec![
                alert("BackupLate", Some(sent), None, Some((sent, None))),
                alert(
                    "DiskLow",
                    Some(sent - 1),
                    Some(sent),
                    Some((sent - 5, failed)),
                ),
                alert("ChainSlow", None, None, None),
            ],
            delivery(true, Some(sent), None),
            "on\tlast alert sent 08:44 UTC",
        ),
        (
            vec![
                alert(
                    "BackupLate",
                    Some(sent - 60_000),
                    None,
                    Some((sent - 60_000, None)),
                ),
                alert(
                    "ChainSlow",
                    Some(sent - 9),
                    Some(sent + 5),
                    Some((sent + 5, failed)),
                ),
                first_failed.clone(),
            ],
            delivery(true, Some(sent), failed),
            "on\terror: last alert failed since 08:44 UTC: HTTP 503",
        ),
    ] {
        let rows: Vec<Alert> = rows.into_iter().chain([beat.clone()]).collect();
        let v = read_back(gaps(true, true, false), &rows).await;
        assert_eq!(v.doc.notify, want);
        assert_eq!(v.doc.heartbeat, delivery(false, None, None));
        assert_eq!(notify_line(&v).as_deref(), Some(line));
        let v = read_back(gaps(true, false, true), &rows).await;
        assert_eq!(v.doc.notify, delivery(false, None, None));
        assert_eq!(
            v.doc.heartbeat,
            delivery(true, Some(NOW - 10_000), Some("HTTP 500"))
        );
        assert_eq!(
            notify_line(&v).as_deref(),
            Some("off\theartbeat on\terror: last heartbeat failed at 08:53 UTC: HTTP 500")
        );
    }

    for fields in [
        None,
        Some(json!("all set")),
        Some(json!([{ "id": "\u{1b}[31m", "state": "off", "fix": [] }])),
        Some(json!(null)),
    ] {
        let v = read_back(fields.clone(), std::slice::from_ref(&first_failed)).await;
        assert_eq!(
            (&v.doc.setup, &v.doc.notify, &v.doc.heartbeat),
            (&None, &None, &None),
            "{fields:?}"
        );
        assert_eq!(notify_line(&v), None, "{fields:?}");
    }
    let hostile = alert(
        "DiskLow",
        Some(sent),
        None,
        Some((sent, Some("a\u{1b}[31m\nb\u{202e}"))),
    );
    let v = read_back(gaps(true, true, true), &[hostile]).await;
    for style in [&PIPE, &TTY] {
        let text = text::status(&v.doc, style);
        assert!(!text.contains(['\u{1b}', '\u{202e}']), "{text:?}");
    }
}

// status::migration_line. Property: `maintain.migration` of the document is that of the row of maintain, through
// PostgreSQL alone, and the text has one line for it: `waiting` with its partitions and size and the command that it asks
// for, `queued` with none, with no room the bytes that are missing, `running` with the partitions done, `failed` with
// the command again; a name with control characters prints inert. No line with `null`, with a row of an older build that
// has no such key, and with a value of another shape. The document holds to its schema. Source of truth:
// docs/spec/cli.md#status (the line `migration`), docs/spec/api.md#res-status (`maintain.migration`).
#[tokio::test]
async fn migration_line() {
    let db = TempDb::postgres_only().await;
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let d = derived();
    row::upsert(db.postgres(), &governor(NOW, Some(part(NOW))))
        .await
        .unwrap();
    let of = async |value: Option<Value>, style: &Style| {
        let mut row = maintain(None);
        if let Some(value) = value {
            row.fields.insert(MIGRATION.to_owned(), value);
        }
        c.upsert_role_status(&row).await.unwrap();
        let v = view(&engines(&db.postgres_url()), &d.limits(), no_file(), NOW)
            .await
            .ok()
            .unwrap();
        let shown = v.doc.roles.maintain.as_ref().unwrap().migration.clone();
        let text = text::status(&v.doc, style);
        let lines: Vec<String> = text
            .lines()
            .skip_while(|l| !l.starts_with("migration"))
            .enumerate()
            .take_while(|(i, l)| *i == 0 || l.starts_with("fix\t") || l.starts_with(' '))
            .map(|(_, l)| l.to_owned())
            .collect();
        (shown, lines)
    };
    let value = |state: &str, done: u64, missing: Option<u64>| {
        json!({
            "name": "0014_tags_codec", "state": state, "partitions": 88, "partitions_done": done,
            "bytes": 310_000_000_000_u64, "missing_free_bytes": missing
        })
    };
    let confirm = "fix\tbigbrotr migrate --confirm=0014_tags_codec";
    let room = Some(2_400_000_000);
    for (state, done, missing, want) in [
        (
            "waiting",
            0,
            None,
            vec![
                "migration\t0014_tags_codec waiting\t88 partitions\t310 GB",
                confirm,
            ],
        ),
        (
            "queued",
            0,
            None,
            vec!["migration\t0014_tags_codec queued\t88 partitions\t310 GB"],
        ),
        (
            "queued",
            0,
            room,
            vec![
                "migration\t0014_tags_codec queued\t88 partitions\t310 GB\tneeds 2.4 GB more free space",
            ],
        ),
        (
            "running",
            0,
            None,
            vec!["migration\t0014_tags_codec running\t0 of 88 partitions\t310 GB"],
        ),
        (
            "running",
            12,
            None,
            vec!["migration\t0014_tags_codec running\t12 of 88 partitions\t310 GB"],
        ),
        (
            "failed",
            12,
            None,
            vec![
                "migration\t0014_tags_codec failed\t12 of 88 partitions\t310 GB",
                confirm,
            ],
        ),
    ] {
        let (shown, lines) = of(Some(value(state, done, missing)), &PIPE).await;
        assert_eq!(json!(shown), value(state, done, missing));
        assert_eq!(lines, want, "{state}");
    }
    let (_, lines) = of(Some(value("waiting", 0, None)), &TTY).await;
    assert_eq!(
        lines[..2],
        [
            "migration 0014_tags_codec waiting · 88 partitions · 310 GB",
            "          fix: bigbrotr migrate --confirm=0014_tags_codec"
        ]
    );
    let mut hostile = value("waiting", 0, None);
    hostile["name"] = json!("0014_\u{1b}[31mx\ny");
    let (_, lines) = of(Some(hostile), &PIPE).await;
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines.iter().all(|l| !l.contains('\u{1b}')), "{lines:?}");
    for none in [None, Some(Value::Null), Some(json!("waiting"))] {
        assert_eq!(of(none, &PIPE).await, (None, Vec::new()));
    }
}

// status::ranking_off_setup_line. Property: with no `[rank] seeds` and every other part set, the line `setup` says that the
// ranking is off and what to set, with the page of the setup; the document has the steps, and the verdict is the one with
// the ranking on. Source of truth: docs/spec/config.md#rank (the line), docs/spec/deploy.md#setup-gaps.
#[test]
fn ranking_off_setup_line() {
    let of = |ranking: bool| {
        let mut rows = rows(governor(NOW, Some(part(NOW))));
        rows.roles.retain(|r| r.role != Role::Maintain);
        let gaps = json!(setup_gaps(true, true, true, ranking));
        rows.roles.push(maintain(Some(gaps)));
        build(&rows, &derived().limits(), NOW).unwrap().doc
    };
    let (off, on) = (of(false), of(true));
    let line = |doc: &StatusDoc| -> Option<String> {
        let text = text::status(doc, &PIPE);
        text.lines()
            .find(|l| l.starts_with("setup\t"))
            .map(str::to_owned)
    };
    let want = "setup\tranking off: set [rank] seeds, for example your own key\thow: https://";
    let shown = line(&off).unwrap();
    assert!(shown.starts_with(want), "{shown}");
    assert_eq!(line(&on), None);
    assert_eq!(off.verdict, on.verdict);
    let steps = [
        "set [rank] seeds in bigbrotr.toml, for example your own key: the ranking takes 1/8 of memory",
        "bigbrotr config check",
        "bigbrotr config env",
        "docker compose up -d",
    ];
    let gap = json!([{ "id": "ranking", "state": "off", "fix": steps }]);
    assert_eq!(json!(off.setup), gap);
}

// status::rank_over_bound. Property: the line `rank` of the default text has the last run with its insert day and its
// passes; behind a run that did not converge, and behind a graph over the bound with its counts, its need and the bound,
// the run that stays in force; before the first run it says so. A day with control characters
// prints inert, and there is no line with `null` and with a value of another shape. The document holds the value of the
// row. Source of truth: docs/spec/cli.md#status (the line `rank`), docs/spec/api.md#res-status (`maintain.rank`).
#[test]
fn rank_over_bound() {
    let of = |rank: Value| {
        let mut row = maintain(None);
        row.fields.insert(RANK.to_owned(), rank);
        let mut rows = rows(governor(NOW, Some(part(NOW))));
        rows.roles = vec![row];
        let doc = build(&rows, &derived().limits(), NOW).unwrap().doc;
        let text = text::status(&doc, &PIPE);
        let line = text.lines().find_map(|l| l.strip_prefix("rank\t"));
        let shown = json!(doc.roles.maintain.as_ref().unwrap().rank);
        (shown, line.map(str::to_owned))
    };
    let run = |run: u32, passes: u16, converged: bool| json!({ "run": run, "as_of": "2026-12-09", "passes": passes, "converged": converged });
    let over = json!({ "as_of": "2026-12-10", "nodes": 6_728_225, "edges": 50_676_898,
                       "need_bytes": 364_184_992, "bound_bytes": 250_000_000 });
    let graph = "not computed: the graph of 2026-12-10 needs 364 MB (6728225 nodes, 50676898 edges), more than the \
                 bound of 250 MB";
    let none = Value::Null;
    for (state, in_force, last, over, want) in [
        (
            "ready",
            json!(412),
            run(412, 80, true),
            &none,
            "run 412 of 2026-12-09\t80 passes".to_owned(),
        ),
        (
            "ready",
            json!(411),
            run(412, 256, false),
            &none,
            "run 412 of 2026-12-09\t256 passes\tconverged: false\trun 411 in force".to_owned(),
        ),
        (
            "no_converged_run",
            none.clone(),
            run(1, 256, false),
            &none,
            "run 1 of 2026-12-09\t256 passes\tconverged: false\tno run in force".to_owned(),
        ),
        (
            "no_converged_run",
            none.clone(),
            none.clone(),
            &none,
            "no run yet".to_owned(),
        ),
        (
            "ready",
            json!(412),
            run(412, 80, true),
            &over,
            format!("{graph}\trun 412 in force"),
        ),
        (
            "over_memory_bound",
            none.clone(),
            none.clone(),
            &over,
            graph.to_owned(),
        ),
    ] {
        let value = json!({ "state": state, "in_force": in_force, "last": last, "over": over, "due_ms": null });
        assert_eq!(of(value.clone()), (value, Some(want)));
    }
    let mut hostile = run(412, 80, true);
    hostile["as_of"] = json!("a\u{1b}[31m\nb");
    let lost = "run 412 of 2026-12-09\t80 passes\tits keys are gone, it is computed anew";
    for (due, when) in [
        (
            json!(null),
            "back some minutes after the statistics are complete",
        ),
        (
            json!(1_796_825_100_000_i64),
            "due since 2026-12-09 14:05 UTC",
        ),
    ] {
        let last = run(412, 80, true);
        let value = json!({ "state": "computed_anew", "in_force": null, "last": last, "over": null, "due_ms": due });
        assert_eq!(of(value.clone()), (value, Some(format!("{lost}\t{when}"))));
    }
    let value =
        json!({ "state": "ready", "in_force": 412, "last": hostile, "over": null, "due_ms": null });
    let (_, line) = of(value);
    assert!(!line.unwrap().contains('\u{1b}'));
    for value in [none, json!("ready"), json!({ "state": "on" })] {
        assert_eq!(of(value), (Value::Null, None));
    }
}

// status::maintain_down_printed. Property: `status` judges maintain as each other role, from its own row, its session
// and its starts, also while collect is old or stopped: the verdict line, alone with `-q`, names what it found, and
// under it stands the way forward. Race: collect and maintain down at once are one verdict with one start. Source of
// truth: docs/spec/flow.md#alerts (`RoleDown`) and docs/spec/cli.md#status (the verdict line is the first).
#[test]
fn maintain_down_printed() {
    let quiet = Style {
        quiet: true,
        ..PIPE
    };
    let of = |maintain_ms: i64, starts: usize, collect_ms: i64| {
        let mut rows = rows(governor(NOW, Some(part(collect_ms))));
        rows.roles.retain(|r| r.role != Role::Maintain);
        rows.roles.push(ticked(Role::Maintain, maintain_ms));
        let starts = vec![at(NOW - 60_000); starts];
        rows.sessions.unclean.insert("maintain".to_owned(), starts);
        let doc = build(&rows, &derived().limits(), NOW).unwrap().doc;
        (text::status(&doc, &quiet), doc.verdict.fix)
    };
    let log = Service::Maintain.log();
    let both = "docker compose up -d --no-recreate collect maintain";
    for (maintain_ms, starts, collect_ms, value, fix) in [
        (NOW - 30_000, 3, NOW, None, vec![]),
        (
            NOW - 31_000,
            0,
            NOW,
            Some("maintain status row 31 s old"),
            vec![Service::Maintain.start(), log.clone()],
        ),
        (
            NOW,
            4,
            NOW,
            Some("maintain restarted 4 times in 10 min"),
            vec![log],
        ),
        (
            NOW - 40_000,
            0,
            NOW - 31_000,
            Some("collect status row 31 s old, maintain status row 40 s old"),
            vec![both.to_owned(), Service::Collect.log()],
        ),
    ] {
        let line = match value {
            Some(value) => format!("verdict\tfail\tRoleDown: {value}\n"),
            None => "verdict\tok\tfirst start\n".to_owned(),
        };
        assert_eq!(of(maintain_ms, starts, collect_ms), (line, fix));
    }
}

// status::maintain_is_judged_from_its_rows. Property: `status` finds a dead maintain by itself, from the rows that
// PostgreSQL holds, with a collect that ticks, one that its operator stopped, and a file that runs none: a row 30 s old
// is well, one 31 s old is `RoleDown` with the start as its fix, and one that says `stopped` is no fault, however old,
// but nobody evaluates the rules, so the verdict is `unknown`. With no row it is `unknown` for the first 2 min of
// collect, then `RoleDown`; an old row of census is no row of maintain, and is named alone. The fourth start in 10 min
// after a run with no clean stop is `RoleDown` beside a fresh row, until the first of them is older than that.
// Restricted: roles that cannot be read give no verdict at all. Source of truth: docs/spec/flow.md#alerts (`RoleDown`)
// and #who-watches; the rows and the starts written here.
#[tokio::test]
async fn maintain_is_judged_from_its_rows() {
    const MIN: i64 = 60_000;
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let mut c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let put = async |row: RoleStatus| role_status::upsert(pg, &row).await.unwrap();
    // A collect that ticks at `now` and started `ago` ms before, or a governor row with no collect.
    let collect = async |now: i64, ago: Option<i64>| {
        let part = ago.map(|ago| {
            let mut part = part(now);
            part["since_ms"] = json!(now - ago);
            part
        });
        row::upsert(pg, &governor(now, part)).await.unwrap();
    };
    let mut judged = async |file: &Derived, now: i64| {
        let rows = read(&mut c, at(now)).await?;
        Ok::<_, Error>(build(&rows, &file.limits(), now).unwrap().doc.verdict)
    };
    let (runs, none) = (derived(), monitor_only());
    let down = |value: &str, fix: Vec<String>| Verdict {
        state: VerdictState::Fail,
        reason: Some("RoleDown".to_owned()),
        value: Some(value.to_owned()),
        fix,
    };
    let begin = |s: Service| vec![s.start(), s.log()];

    put(ticked(Role::Serve, NOW)).await;
    put(ticked(Role::Census, NOW - 900_000)).await;
    collect(NOW, Some(2 * MIN)).await;
    let v = judged(&runs, NOW).await.unwrap();
    let census = down("census status row 900 s old", begin(Service::Census));
    assert_eq!(v, census, "no row of maintain");
    put(ticked(Role::Census, NOW)).await;
    let v = judged(&runs, NOW).await.unwrap();
    let nobody = (VerdictState::Unknown, Some("maintain does not run"));
    assert_eq!((v.state, v.value.as_deref()), nobody);
    collect(NOW, Some(2 * MIN + 1)).await;
    let v = judged(&runs, NOW).await.unwrap();
    let never = down("maintain has no status row", begin(Service::Maintain));
    assert_eq!(v, never);

    for (file, stopped) in [(&runs, false), (&runs, true), (&none, false)] {
        collect(NOW, file.collects.then_some(60 * MIN)).await;
        if stopped {
            row::stop_collect(pg).await.unwrap();
        }
        let beside = (file.collects, stopped);
        put(ticked(Role::Maintain, NOW - 30_000)).await;
        let v = judged(file, NOW).await.unwrap();
        assert_ne!(v.state, VerdictState::Fail, "{beside:?}: {v:?}");
        put(ticked(Role::Maintain, NOW - 31_000)).await;
        let v = judged(file, NOW).await.unwrap();
        let old = down("maintain status row 31 s old", begin(Service::Maintain));
        assert_eq!(v, old, "{beside:?}");
        put(RoleStatus {
            state: State::Stopped,
            ..ticked(Role::Maintain, NOW - 86_400_000)
        })
        .await;
        let v = judged(file, NOW).await.unwrap();
        assert_eq!((v.state, v.reason), (VerdictState::Unknown, None));
        assert!(v.value.unwrap().contains("maintain do"), "{beside:?}");
    }

    // The first start comes after a clean stop, each of the next four after a run with none.
    let ticks = async |now: i64, since: i64| {
        collect(now, Some(60 * MIN)).await;
        for role in [Role::Census, Role::Serve] {
            put(ticked(role, now)).await;
        }
        put(RoleStatus {
            since: at(since),
            ..ticked(Role::Maintain, now)
        })
        .await;
    };
    let again = down(
        "maintain restarted 4 times in 10 min",
        vec![Service::Maintain.log()],
    );
    for n in 0..=4 {
        let since = NOW + n * MIN;
        let start = role_status::start(pg, Role::Maintain, at(since), &[], true);
        start.await.unwrap();
        ticks(since + 10_000, since).await;
        let v = judged(&runs, since + 10_000).await.unwrap();
        match n {
            4 => assert_eq!(v, again),
            _ => assert_eq!(v.state, VerdictState::Ok, "start {n}: {v:?}"),
        }
    }
    let last = NOW + 4 * MIN;
    for (now, ends) in [(NOW + 11 * MIN, false), (NOW + 11 * MIN + 1, true)] {
        ticks(now, last).await;
        let v = judged(&runs, now).await.unwrap();
        assert_eq!(v.state == VerdictState::Ok, ends, "{v:?}");
    }

    let away = "ALTER TABLE role_status RENAME TO away";
    pg.batch_execute(away).await.unwrap();
    assert!(judged(&runs, last).await.is_err());
}

// status::alerts_of_the_rows. Property: `alerts` and `warnings` hold the firing rules of this build, the critical ones
// first, then by start, each with the severity, the value, the fix and the page of its rule; `alerts_ended` the alerts
// that ended in the last 24 hours, that hour included, and no warning; the verdict is the first `critical` alert, then
// the first other rule, with the fix that its line has. `RoleDown` names the role of its value. With no row of a rule
// the three are `null`, also beside the row of the heartbeat. Hostile: a row of a name that is no rule is nowhere, and a
// value with control characters prints inert. Source of truth: docs/spec/flow.md#alerts ("Severity and verdict") and
// docs/spec/api.md#res-status (`alerts`, `alerts_ended`, `warnings`).
#[test]
fn alerts_of_the_rows() {
    let hour = 3_600_000;
    let of = |alerts: Vec<Alert>| {
        let mut rows = rows(governor(NOW, Some(part(NOW))));
        rows.alerts = alerts;
        build(&rows, &derived().limits(), NOW).unwrap().doc
    };
    let firing = |name: &str, since: i64, value: &str| Alert {
        value: Some(value.to_owned()),
        ..alert(name, Some(since), None, None)
    };
    let ended = |name: &str, ago: i64| alert(name, Some(NOW - 2 * ago), Some(NOW - ago), None);

    let none = of(vec![alert(HEARTBEAT, None, None, Some((NOW, None)))]);
    assert_eq!(
        (&none.alerts, &none.alerts_ended, &none.warnings),
        (&None, &None, &None)
    );
    assert_eq!(none.verdict.state, VerdictState::Ok);
    let quiet = of(vec![alert("DiskLow", None, None, None)]);
    assert_eq!(quiet.alerts, Some(Vec::new()));
    assert_eq!(quiet.alerts_ended, Some(Vec::new()));
    assert_eq!(quiet.warnings, Some(Vec::new()));

    let doc = of(vec![
        firing("BackupLate", NOW - hour, "last backup 31 h ago"),
        firing("DiskLow", NOW - 2 * hour, "41 GB free"),
        firing("RoleDown", NOW - 1_000, "census status row 40 s old"),
        firing("PartsHigh", NOW - 9 * hour, "412 parts"),
        firing("NoRuleOfThisBuild", NOW - 9 * hour, "x"),
        ended("RefusedHigh", 24 * hour),
        ended("HistoryCreditZero", 24 * hour + 1),
        ended("ListedRelayDown", hour),
        ended("ChainSlow", hour),
    ]);
    let names = |list: &Option<Vec<AlertDoc>>| -> Vec<String> {
        list.iter().flatten().map(|a| a.name.clone()).collect()
    };
    assert_eq!(names(&doc.alerts), ["RoleDown", "DiskLow", "BackupLate"]);
    assert_eq!(names(&doc.warnings), ["PartsHigh"]);
    let ended: Vec<(&str, i64)> = doc
        .alerts_ended
        .iter()
        .flatten()
        .map(|a| (a.name.as_str(), a.ended_ms))
        .collect();
    assert_eq!(
        ended,
        [
            ("RefusedHigh", NOW - 24 * hour),
            ("ListedRelayDown", NOW - hour)
        ]
    );
    let down = &doc.alerts.as_ref().unwrap()[0];
    let census = [Service::Census.start(), Service::Census.log()];
    assert_eq!(
        (down.severity, &down.fix[..]),
        (AlertSeverity::Critical, &census[..])
    );
    assert!(down.doc.ends_with("/alerts#role-down"), "{}", down.doc);
    assert_eq!(doc.verdict.state, VerdictState::Fail);
    assert_eq!(doc.verdict.reason.as_deref(), Some("RoleDown"));
    assert_eq!(doc.verdict.fix, census);

    let late = of(vec![firing(
        "BackupLate",
        NOW - hour,
        "last \u{1b}[31mbackup\u{202e} 31 h ago",
    )]);
    assert_eq!(late.verdict.state, VerdictState::Warn);
    assert_eq!(
        late.verdict.fix,
        [
            "bigbrotr backup run",
            "bigbrotr backup list",
            "bigbrotr status backup"
        ]
    );
    let value = "1 partition of the backup has had no passed proof for 40 days";
    let proof = of(vec![firing("BackupLate", NOW - hour, value)]);
    assert_eq!(proof.verdict.fix, ["bigbrotr status backup"]);
    let text = text::status(&late, &PIPE);
    assert!(
        text.starts_with("verdict\twarn\tBackupLate: last \\u{001b}[31mbackup\\u{202e} 31 h ago\tsince 07:54 UTC\n"),
        "{text}"
    );
    let warned = of(vec![firing("ChainSlow", NOW - hour, "1.9 s")]);
    assert_eq!(warned.verdict.state, VerdictState::Warn);
    assert_eq!(names(&warned.alerts), Vec::<String>::new());
}

// status::roles_of_the_rows. Property: each role is judged at the time of the read: `stale` when its row is older than
// 3 ticks, but `stopped` after a clean stop; collect is `paused` while every live subscription is closed, and `stale`
// wins over it; a stale role gives verdict `fail` with `RoleDown` and the command that starts it, before any alert. A
// role with no row is absent. A census row with `fields` `{}`, or of another shape, gives `null` counts and the line
// `no round has ended yet`. An offset of the clock that is not known, as in the first rounds of a run, is named and is
// no fault: the verdict stays `ok`. Source of truth: docs/spec/api.md#res-status (`roles`), docs/spec/flow.md#alerts
// (`RoleDown`), docs/spec/cli.md#status (the table) and docs/spec/nip66.md#enable ("The clock").
#[test]
fn roles_of_the_rows() {
    let row = |role: Role, age_ms: i64, state: State, fields: Value| RoleStatus {
        role,
        at: at(NOW - age_ms),
        state,
        since: at(NOW - 3_600_000),
        fields: fields.as_object().unwrap().clone(),
    };
    let of = |roles: Vec<RoleStatus>| {
        let mut rows = rows(governor(NOW, Some(part(NOW))));
        rows.roles.retain(|r| r.role == Role::Serve);
        rows.roles.extend(roles);
        build(&rows, &derived().limits(), NOW).unwrap().doc
    };
    let alone = of(Vec::new());
    assert_eq!((&alone.roles.census, &alone.roles.maintain), (&None, &None));

    let mut counts = json!({
        "last_check_ms": NOW - 720_000, "clock_offset_s": 0,
        "relays": { "up": 5, "down": 2, "unknown": 0, "refusing": 1, "addresses": 7, "addresses_cdn": 0 }
    });
    let next = json!({ "next": [ { "job": "backup", "at_ms": NOW + 7_800_000 } ], EVALUATED: NOW - 9_000 });
    let doc = of(vec![
        row(Role::Census, 30_000, State::Running, counts.clone()),
        row(Role::Maintain, 9_000, State::Idle, next.clone()),
    ]);
    let census = doc.roles.census.as_ref().unwrap();
    assert_eq!(
        (census.state, census.relays.up),
        (RoleState::Running, Some(5))
    );
    let maintain = doc.roles.maintain.as_ref().unwrap();
    assert_eq!((maintain.state, maintain.next.len()), (RoleState::Idle, 1));
    assert_eq!(doc.verdict.state, VerdictState::Ok);
    let text = text::status(&doc, &PIPE);
    for line in [
        "census\trunning\tlast check 12 min ago\tup 5\tdown 2\trefuse 1\n",
        "maintain\tidle\tnext: backup in 2 h 10 min\n",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }
    counts["clock_offset_s"] = Value::Null;
    let doc = of(vec![
        row(Role::Census, 30_000, State::Running, counts),
        row(Role::Maintain, 9_000, State::Idle, next),
    ]);
    assert_eq!(doc.verdict.state, VerdictState::Ok);
    let text = text::status(&doc, &PIPE);
    assert!(
        text.contains("\trefuse 1\tclock offset unknown\n"),
        "{text}"
    );

    for fields in [json!({}), json!({ "last_check_ms": "x", "relays": 7 })] {
        let doc = of(vec![row(Role::Census, 1_000, State::Running, fields)]);
        let census = doc.roles.census.as_ref().unwrap();
        assert_eq!(census.last_check_ms, None);
        assert_eq!(census.relays, CensusRelays::default());
        let text = text::status(&doc, &PIPE);
        let line = "\ncensus\trunning\tno round has ended yet\n";
        assert!(text.contains(line), "{text}");
    }

    let stale = of(vec![
        row(Role::Census, 30_001, State::Running, json!({})),
        row(Role::Maintain, 600_000, State::Stopped, json!({})),
    ]);
    let states = [
        stale.roles.census.as_ref().unwrap().state,
        stale.roles.maintain.as_ref().unwrap().state,
    ];
    assert_eq!(states, [RoleState::Stale, RoleState::Stopped]);
    assert_eq!(stale.verdict.state, VerdictState::Fail);
    assert_eq!(stale.verdict.reason.as_deref(), Some("RoleDown"));
    let fix = [Service::Census.start(), Service::Census.log()];
    assert_eq!(stale.verdict.fix, fix);

    let closed = |part_ms: i64| {
        let mut g = governor(NOW, Some(part(part_ms)));
        (g.live, g.guard) = (Live::Closed, Guard::Collection);
        let doc = build(&rows(g), &derived().limits(), NOW).unwrap().doc;
        doc.roles.collect.unwrap().state
    };
    assert_eq!(closed(NOW), RoleState::Paused);
    assert_eq!(closed(NOW - 30_001), RoleState::Stale);
}

// status::a_census_that_stands_still. Property: a census that lives and ticks, and has ended no round for more than
// 30 min, is late and down, with its restart as the fix; one that has just started has the 30 min from its start, also
// beside an old round, and with no round at all, so the first hour of an installation is no fault. Restricted: one that
// its operator stopped is well. Source of truth: docs/spec/flow.md#late-role; the ages written here, one ms at each
// side of the bound.
#[test]
fn a_census_that_stands_still() {
    const STILL: i64 = 1_800_000;
    let of = |since_ms: i64, round_ms: Option<i64>, state: State| {
        let mut rows = rows(governor(NOW, Some(part(NOW))));
        let live = &mut rows.sessions.live;
        live.insert("census".to_owned(), Some(at(NOW - since_ms)));
        let census = rows.roles.iter_mut().find(|r| r.role == Role::Census);
        let census = census.unwrap();
        (census.since, census.state) = (at(NOW - since_ms), state);
        let ended = round_ms.map(|age| NOW - age);
        census.fields.insert("last_round_ms".into(), json!(ended));
        build(&rows, &derived().limits(), NOW).unwrap().doc
    };
    let day = 86_400_000;
    for (since_ms, round_ms) in [
        (STILL, None),
        (STILL, Some(day)),
        (day, Some(STILL)),
        (0, None),
    ] {
        let doc = of(since_ms, round_ms, State::Running);
        assert_eq!(
            doc.verdict.state,
            VerdictState::Ok,
            "{since_ms} {round_ms:?}"
        );
        assert_eq!(doc.roles.census.unwrap().state, RoleState::Running);
    }
    for (since_ms, round_ms) in [(STILL + 1, None), (day, Some(STILL + 1))] {
        let doc = of(since_ms, round_ms, State::Running);
        let v = &doc.verdict;
        assert_eq!(
            (v.state, v.reason.as_deref(), v.value.as_deref()),
            (
                VerdictState::Fail,
                Some("RoleDown"),
                Some("census late 30 min: it ends no round of checks")
            )
        );
        assert_eq!(v.fix[0], "docker compose restart census");
        assert_eq!(doc.roles.census.unwrap().state, RoleState::Late);
    }
    let stopped = of(day, None, State::Stopped);
    assert_eq!(stopped.verdict.state, VerdictState::Ok);
}

/// The verdict and the state of a census that lives since a day, ticks, and whose last round ended an hour ago, or never
/// where the file names no relay, beside `alerts`.
fn standing_census(file: &Derived, alerts: Vec<Alert>) -> (VerdictState, RoleState) {
    let mut rows = rows(governor(NOW, file.collects.then(|| part(NOW))));
    let live = &mut rows.sessions.live;
    live.insert("census".to_owned(), Some(at(NOW - DAY_MS)));
    let census = rows.roles.iter_mut().find(|r| r.role == Role::Census);
    let census = census.unwrap();
    census.since = at(NOW - DAY_MS);
    let ended = file.collects.then_some(NOW - 3_600_000);
    census.fields.insert("last_round_ms".into(), json!(ended));
    rows.alerts = alerts;
    let doc = build(&rows, &file.limits(), NOW).unwrap().doc;
    (doc.verdict.state, doc.roles.census.unwrap().state)
}

// status::a_census_with_no_relay_to_check. Property: a census that lives and ticks is well for as long as it runs where
// the file names no relay, though it ends no round; beside a file that names some it stands still. Source of truth:
// docs/spec/config.md#which-relays (`relays = []`: no relay is asked) and docs/spec/flow.md#late-role (30 min).
#[test]
fn a_census_with_no_relay_to_check() {
    let well = (VerdictState::Ok, RoleState::Running);
    assert_eq!(standing_census(&only_imports(), Vec::new()), well);
    let still = (VerdictState::Fail, RoleState::Late);
    assert_eq!(standing_census(&derived(), Vec::new()), still);
}

// status::a_round_that_an_outage_held. Property: a dead engine and a full disk hold the round of the census, so for 30
// min after the end of either, that minute included, a census whose last round ended before is no `RoleDown`: the
// outage was one message. After them it is, and the end of another alert is no excuse. Source of truth:
// docs/spec/flow.md#one-message (what a cause did ends with it) and #late-role (30 min); the ages written here.
#[test]
fn a_round_that_an_outage_held() {
    const STILL: i64 = 1_800_000;
    let of = |name: &str, ago: i64| {
        let ended = alert(name, Some(NOW - 3_000_000), Some(NOW - ago), None);
        standing_census(&derived(), vec![ended])
    };
    let well = (VerdictState::Ok, RoleState::Running);
    let still = (VerdictState::Fail, RoleState::Late);
    for cause in ["EngineDown", "CollectionPaused"] {
        assert_eq!(of(cause, 0), well, "{cause}");
        assert_eq!(of(cause, STILL), well, "{cause}");
        assert_eq!(of(cause, STILL + 1), still, "{cause}");
    }
    assert_eq!(of("DiskLow", 1_000), still);
}

// status::starts_of_a_clock_ahead. Property: after the clock of the host was set back, the starts that it wrote before, of
// a time that is still to come, are no restarts of the last 10 min. Source of truth: docs/spec/flow.md#restarts; the
// times written here.
#[test]
fn starts_of_a_clock_ahead() {
    for (from, down) in [(NOW + 3_600_000, false), (NOW - 60_000, true)] {
        let mut rows = rows(governor(NOW, Some(part(NOW))));
        let unclean = vec![at(from); 4];
        rows.sessions.unclean.insert("collect".to_owned(), unclean);
        let verdict = build(&rows, &derived().limits(), NOW).unwrap().doc.verdict;
        assert_eq!(verdict.reason.as_deref() == Some("RoleDown"), down);
    }
}

// status::a_lane_that_stands_still_says_so. Property: collect ticks, no live copy waits and the last epochs were fast.
// An epoch of live open for more than 5 s is the lag of live, in the document and in the rule `LiveLagHigh`, and the
// time of its chain: `status collect` says that collect is behind because of the database, and names the chain. An epoch
// of history open for as long is no lag of live: its share L names the chain, holds `ChainSlow`, and is on the line of
// history. A write of live of more than a minute can be one that the database refuses: the answer says how long it takes
// and names the log of collect, no faster disk. An epoch at the bound, one sealed after this instant (a clock that was set back) and one of a collect whose
// process is gone, which `RoleDown` judges, change no number. Source of truth: docs/spec/flow.md#status (the
// bottleneck, step 2), docs/spec/api.md#res-status (`lag`); the ages written here, one ms at each side of the bound.
#[test]
fn a_lane_that_stands_still_says_so() {
    const CALM: &str = "Collect keeps up: a new event is stored 310 ms after it arrives.";
    let of = |open: Lanes<Option<i64>>, share: f32, alive: bool| {
        let mut part = part(NOW);
        part["lag"]["live_p95_s"] = json!(0.31);
        let mut g = governor(NOW, Some(part));
        g.l = Some(share);
        let mut rows = rows(g);
        rows.epochs = vec![Batch {
            epoch: NOW - 60_000,
            w: at(NOW - 60_000),
            ins: 0,
            rows: 1,
            chain_ms: 310,
        }];
        rows.open_epoch = open;
        if alive {
            let session = Some(at(NOW - 86_400_000));
            rows.sessions.live.insert("collect".to_owned(), session);
        }
        let v = build(&rows, &derived().limits(), NOW).unwrap();
        let i = alerts::inputs(&rows, &[], &derived(), &alerts::Beside::default(), NOW).unwrap();
        let holds: Vec<&str> = (alerts::RULES.iter())
            .filter(|r| (r.condition)(&i).is_some())
            .map(|r| r.name)
            .collect();
        let screen = text::collect(&v.collect_part().unwrap(), &PIPE);
        let answer = screen.lines().next().unwrap().to_owned();
        (v.doc.lag, answer, screen, holds)
    };
    let live = |age_ms| Lanes {
        live: Some(NOW - age_ms),
        bulk: None,
    };

    let (lag, answer, screen, holds) = of(live(40_000), 0.16, true);
    assert_eq!((lag.live_p95_s, lag.chain_s), (Some(40.0), Some(40.0)));
    assert!(
        answer.contains(
            "Collect is behind: a new event is stored 40 s after it arrives. The writes of the database take too long. \
             Mostly the disk is slow"
        ),
        "{answer}"
    );
    assert!(screen.ends_with("bottleneck now: chain.\n"), "{screen}");
    assert_eq!(holds, ["LiveLagHigh"]);
    for (age_ms, refused) in [(60_000, false), (60_001, true)] {
        let (_, answer, screen, _) = of(live(age_ms), 0.16, true);
        let takes = "take too long. One takes 1 min. When the database refuses it, collect sends it again by itself";
        assert_eq!(answer.contains(takes), refused, "{answer}");
        assert_eq!(answer.contains("faster disk"), !refused, "{answer}");
        let log = "docker compose logs collect --tail 50\n";
        assert_eq!(screen.contains(log), refused, "{screen}");
    }

    let bulk = Lanes {
        live: None,
        bulk: Some(NOW - 40_000),
    };
    let (lag, answer, screen, holds) = of(bulk, 2.0, true);
    assert_eq!((lag.live_p95_s, lag.chain_s), (Some(0.31), Some(0.31)));
    assert!(answer.contains(CALM), "{answer}");
    assert!(screen.ends_with("bottleneck now: chain.\n"), "{screen}");
    assert!(screen.contains("\nchain\thistory\t"), "{screen}");
    assert!(screen.contains("200 % of 10 s"), "{screen}");
    assert_eq!(holds, ["ChainSlow"]);

    for (open, alive) in [
        (live(5_000), true),
        (live(-3_600_000), true),
        (live(40_000), false),
    ] {
        let (lag, answer, _, holds) = of(open, 0.16, alive);
        assert_eq!((lag.live_p95_s, lag.chain_s), (Some(0.31), Some(0.31)));
        assert!(answer.contains(CALM), "{open:?}: {answer}");
        assert_eq!(holds, [""; 0], "{open:?}");
    }
    let (lag, ..) = of(live(5_001), 0.16, true);
    assert_eq!((lag.live_p95_s, lag.chain_s), (Some(5.001), Some(5.001)));
}

// status::a_late_live_has_one_reason_everywhere. Property: with live late, `bottleneck` of the document, the sentence of
// `status collect` and the value of `LiveLagHigh`, which every reader of the alerts shows, name one reason: the writes of
// the database when the governor cut history for them, and then no setting of the memory; the memory when the pool of
// live is full; none when the credit is low for another reason, or when the row does not say why. Source of truth:
// docs/spec/flow.md#late-stage; the numbers of staging, where the pool of history was full and that of live at 2 %.
#[test]
fn a_late_live_has_one_reason_everywhere() {
    let of = |live_bytes: u64, cut: Option<&str>| {
        let mut part = part(NOW);
        part["lag"]["live_p95_s"] = json!(9.7);
        part["sizes"]["live_pool_bytes"] = json!(25_000_000);
        part["stages"]["permits"] =
            json!({ "live_bytes": live_bytes, "history_bytes": 28_000_000 });
        let mut g = governor(NOW, Some(part));
        (g.credit, g.cap) = (30_000_000, 50_000_000);
        if let Some(cut) = cut {
            g.stages["store"]["credit_cut"] = json!(cut);
        }
        let rows = rows(g);
        let v = build(&rows, &derived().limits(), NOW).unwrap();
        let i = alerts::inputs(&rows, &[], &derived(), &alerts::Beside::default(), NOW).unwrap();
        let mut rules = alerts::RULES.iter();
        let rule = rules.find(|rule| rule.name == "LiveLagHigh").unwrap();
        let screen = text::collect(&v.collect_part().unwrap(), &PIPE);
        let word = v.doc.roles.collect.unwrap().bottleneck;
        (word, (rule.condition)(&i).unwrap(), screen)
    };
    let unknown = "Nothing here is at its limit, so the cause is not known. If it lasts: doctor looks at the rest.";
    let doctor = "more\tbigbrotr doctor";
    for (live_bytes, cut, word, value, says, next) in [
        (
            500_000,
            Some("database"),
            "chain",
            "live lag 9.70 s: the writes of the database take too long",
            "The writes of the database take too long. ",
            "more\tbigbrotr doctor --probe",
        ),
        (
            23_000_000,
            Some("start"),
            "permits",
            "live lag 9.70 s: the memory for the events on their way is full",
            "The memory for the events on their way is full. ",
            &*format!("fix\t{APPLY}"),
        ),
        (
            500_000,
            Some("start"),
            "sockets",
            "live lag 9.70 s",
            unknown,
            doctor,
        ),
        (
            500_000,
            Some("disk"),
            "sockets",
            "live lag 9.70 s",
            unknown,
            doctor,
        ),
        (
            500_000,
            Some("transfer"),
            "sockets",
            "live lag 9.70 s",
            unknown,
            doctor,
        ),
        (500_000, None, "sockets", "live lag 9.70 s", unknown, doctor),
    ] {
        let (found, alert, screen) = of(live_bytes, cut);
        assert_eq!((&*found, &*alert), (word, value), "{cut:?}");
        assert!(screen.contains(says), "{cut:?}: {screen}");
        assert_eq!(screen.lines().nth(1).unwrap(), next, "{cut:?}: {screen}");
        assert_eq!(
            screen.contains("a higher memory"),
            word == "permits",
            "{screen}"
        );
    }
}

// status::an_epoch_of_the_process_before_says_nothing. Property: a collect that starts after a kill finds the open epoch
// of the process before it, as old as the time that collect was off, and ends it before its first tick. It is the lag
// of no event of now: no number changes, whatever its age. An epoch that the new process sealed counts, and so does one
// that is older than the session of a collect that ticks: it took the schema lock again on a new connection. Source of
// truth: docs/spec/api.md#res-status (`lag`); the ages written here.
#[test]
fn an_epoch_of_the_process_before_says_nothing() {
    let lag = |tick_ms: i64, session_ms: i64, sealed_ms: i64| {
        let mut part = part(NOW - tick_ms);
        part["lag"]["live_p95_s"] = json!(0.31);
        let mut rows = rows(governor(NOW - tick_ms, Some(part)));
        rows.open_epoch.live = Some(NOW - sealed_ms);
        let session = Some(at(NOW - session_ms));
        rows.sessions.live.insert("collect".to_owned(), session);
        build(&rows, &derived().limits(), NOW)
            .unwrap()
            .doc
            .lag
            .live_p95_s
    };
    const NIGHT: i64 = 8 * 3_600_000;
    assert_eq!(lag(NIGHT, 4_000, NIGHT - 3_000), Some(0.31));
    assert_eq!(lag(12_000, 9_000, 10_000), Some(0.31));
    assert_eq!(lag(NIGHT, 20_000, 15_000), Some(15.0));
    assert_eq!(lag(2_000, 12_000, 60_000), Some(60.0));
}

// status::a_late_role_is_not_down. Property: at a fixed reading time, a collect whose process lives (its session holds
// the schema lock) and whose last tick is older than 30 s is `late` with the verdict `warn` and the stage that holds it;
// after 10 min the verdict is `RoleDown` with a restart as its fix, and no line starts a role that runs. One with no
// session is `stale` and down at 30 s, with its start as the fix.
// A session that is younger than the last tick is a role that has just started, and it is well. Source of truth:
// docs/spec/flow.md#late-role; the ages written here, one ms at each side of a bound.
#[test]
fn a_late_role_is_not_down() {
    let of = |age_ms: i64, session_ms: Option<i64>| {
        let mut rows = rows(governor(NOW, Some(part(NOW - age_ms))));
        rows.open_epoch.live = Some(NOW - age_ms);
        if let Some(age) = session_ms {
            rows.sessions
                .live
                .insert("collect".to_owned(), Some(at(NOW - age)));
        }
        build(&rows, &derived().limits(), NOW).unwrap().doc
    };
    let day = Some(86_400_000);
    for (age_ms, session, state, verdict, reason, value) in [
        (
            30_000,
            day,
            RoleState::Running,
            VerdictState::Ok,
            None,
            None,
        ),
        (
            30_001,
            day,
            RoleState::Late,
            VerdictState::Warn,
            Some("RoleLate"),
            Some("collect late 30 s: a write takes long"),
        ),
        (
            600_000,
            day,
            RoleState::Late,
            VerdictState::Warn,
            Some("RoleLate"),
            Some("collect late 10 min: a write takes long"),
        ),
        (
            600_001,
            day,
            RoleState::Late,
            VerdictState::Fail,
            Some("RoleDown"),
            Some("collect late 10 min: a write takes long"),
        ),
        (
            30_001,
            None,
            RoleState::Stale,
            VerdictState::Fail,
            Some("RoleDown"),
            Some("collect status row 30 s old"),
        ),
        (
            600_001,
            Some(20_000),
            RoleState::Running,
            VerdictState::Ok,
            None,
            None,
        ),
    ] {
        let case = format!("{age_ms} ms, session {session:?}");
        let doc = of(age_ms, session);
        let v = &doc.verdict;
        assert_eq!(
            (v.state, v.reason.as_deref(), v.value.as_deref()),
            (verdict, reason, value),
            "{case}"
        );
        let collect = doc.roles.collect.as_ref().unwrap();
        assert_eq!(collect.state, state, "{case}");
        // The epoch of the row is as old as the tick.
        let held = age_ms > 30_000;
        assert_eq!(
            collect.held_by.as_deref(),
            held.then_some("chain"),
            "{case}"
        );
        let fix = match (verdict, session) {
            (VerdictState::Fail, Some(_)) => "docker compose restart collect",
            (VerdictState::Fail, None) => "docker compose up -d --no-recreate collect",
            (VerdictState::Warn, _) => "bigbrotr status collect",
            _ => continue,
        };
        assert_eq!(v.fix[0], fix, "{case}");
        // A role that runs has no line that starts it.
        let text = text::status(&doc, &PIPE);
        assert_eq!(
            text.contains("up -d --no-recreate collect"),
            session.is_none(),
            "{case}: {text}"
        );
    }
}

// status::a_prune_has_collect_wait. Property: while a prune holds its pause and the process of collect lives, collect is
// `paused` and held by the prune at any age of its last tick, and the verdict is a warning that says so, with no reason
// and no command, for a start does nothing. A collect that died in the wait is down with its start as the fix, and one
// that gave no new sign for 10 min, before the prune or in it, hangs: it is down with its restart. When the pause is free,
// the session of the last look is at most a tick old, and so is collect, whatever the length of the prune.
// Source of truth: docs/spec/flow.md#late-role; docs/spec/collect.md#prune-pause; the ages by hand.
#[test]
fn a_prune_has_collect_wait() {
    const HOUR_MS: i64 = 3_600_000;
    let says = "collect waits for a prune: no relay is read until it ends";
    let start = "docker compose up -d --no-recreate collect";
    let restart = "docker compose restart collect";
    for (prunes, session, state, verdict, value, fix) in [
        (
            true,
            Some(5_000),
            RoleState::Paused,
            VerdictState::Warn,
            Some(says),
            None,
        ),
        (
            true,
            Some(600_000),
            RoleState::Paused,
            VerdictState::Warn,
            Some(says),
            None,
        ),
        (
            true,
            Some(600_001),
            RoleState::Late,
            VerdictState::Fail,
            Some("collect late 10 min"),
            Some(restart),
        ),
        (
            true,
            None,
            RoleState::Stale,
            VerdictState::Fail,
            Some("collect status row 3600 s old"),
            Some(start),
        ),
        (
            false,
            Some(10_000),
            RoleState::Running,
            VerdictState::Ok,
            None,
            None,
        ),
    ] {
        let mut rows = rows(governor(NOW - HOUR_MS, Some(part(NOW - HOUR_MS))));
        rows.roles = well(NOW);
        if prunes {
            rows.sessions
                .live
                .insert("prune_pause".to_owned(), Some(at(NOW - HOUR_MS)));
        }
        if let Some(ms) = session {
            rows.sessions
                .live
                .insert("collect".to_owned(), Some(at(NOW - ms)));
        }
        let doc = build(&rows, &derived().limits(), NOW).unwrap().doc;
        let (v, text) = (&doc.verdict, text::status(&doc, &PIPE));
        let collect = doc.roles.collect.as_ref().unwrap();
        assert_eq!(
            (collect.state, v.state, v.value.as_deref()),
            (state, verdict, value)
        );
        let waits = state == RoleState::Paused;
        assert_eq!(collect.held_by.as_deref(), waits.then_some("prune"));
        assert_eq!(
            text.contains("collect\tpaused\twaits for a prune"),
            waits,
            "{text}"
        );
        let down = verdict == VerdictState::Fail;
        assert_eq!(v.reason.as_deref(), down.then_some("RoleDown"));
        assert_eq!(v.fix.first().map(String::as_str), fix);
        assert_eq!(text.contains(start), fix == Some(start), "{text}");
    }
}

// status::a_removal_holds_the_daily_statistics. Property: while a removal of whole months runs, maintain names it for the
// daily statistics, in the document and on its line, also with no pause of collect, and the verdict stays `ok`; with none
// it says nothing. Source of truth: docs/spec/data.md#prune-stats, docs/spec/cli.md#status.
#[test]
fn a_removal_holds_the_daily_statistics() {
    for removes in [true, false] {
        let mut rows = rows(governor(NOW, Some(part(NOW))));
        if removes {
            rows.sessions.live.insert(REMOVAL.into(), Some(at(NOW)));
        }
        let doc = build(&rows, &derived().limits(), NOW).unwrap().doc;
        assert_eq!(doc.verdict.state, VerdictState::Ok);
        let held_by = doc
            .roles
            .maintain
            .as_ref()
            .unwrap()
            .statistics_held_by
            .as_deref();
        assert_eq!(held_by, removes.then_some("prune"));
        let text = text::status(&doc, &PIPE);
        assert_eq!(
            text.contains("daily statistics wait for a prune"),
            removes,
            "{text}"
        );
    }
}

// status::a_held_engine_is_no_role_down. Property: a collect that lives and gave no tick for 20 min is `RoleDown`, but
// while `EngineDown` fires, whose engine can hold its start, the verdict is that alert and collect is late, and one
// with no session is stale under the same verdict: its cause comes first. An alert that ended is no excuse. Source of
// truth: docs/spec/flow.md#late-role; the ages and the row of the alert written here.
#[test]
fn a_held_engine_is_no_role_down() {
    const LAST: i64 = NOW - 20 * 60_000;
    let fires = alert("EngineDown", Some(LAST), None, None);
    let ended = alert("EngineDown", Some(LAST), Some(NOW - 1_000), None);
    for (alerts, lives, state, reason) in [
        (vec![], true, RoleState::Late, "RoleDown"),
        (vec![ended], true, RoleState::Late, "RoleDown"),
        (vec![fires.clone()], true, RoleState::Late, "EngineDown"),
        (vec![fires], false, RoleState::Stale, "EngineDown"),
    ] {
        let mut rows = rows(governor(LAST, Some(part(LAST))));
        rows.roles = well(NOW);
        rows.alerts = alerts;
        if lives {
            rows.sessions
                .live
                .insert("collect".to_owned(), Some(at(LAST - 60_000)));
        }
        let doc = build(&rows, &derived().limits(), NOW).unwrap().doc;
        assert_eq!(doc.verdict.state, VerdictState::Fail);
        assert_eq!(doc.verdict.reason.as_deref(), Some(reason));
        assert_eq!(doc.roles.collect.unwrap().state, state);
    }
}

// status::a_stopped_collect. Property: a collect that its operator stopped reads `stopped` whatever its age, with no
// `RoleDown`, and the verdict is not `ok`: it says that no relay is read and names the start. A start after it ends the
// word, and one that gives no tick for more than 30 s is `stale` and down as any other. Source of truth:
// docs/spec/flow.md#alerts (`RoleDown`: "never a role whose row says `stopped`") and #status; the ages by hand.
#[test]
fn a_stopped_collect() {
    const HOUR_MS: i64 = 3_600_000;
    let of = |stopped: bool, started_ms: Option<i64>| {
        let mut part = part(NOW - HOUR_MS);
        if stopped {
            part["stopped"] = json!(true);
        }
        if let Some(ms) = started_ms {
            part["started_ms"] = json!(ms);
        }
        let mut rows = rows(governor(NOW - HOUR_MS, Some(part)));
        rows.roles = well(NOW);
        build(&rows, &derived().limits(), NOW).unwrap().doc
    };
    let up = "docker compose up -d --no-recreate collect";
    for (stopped, started_ms, state, verdict, reason, value) in [
        (
            true,
            None,
            RoleState::Stopped,
            VerdictState::Warn,
            None,
            Some("collect is stopped: no relay is read"),
        ),
        (
            false,
            Some(NOW - 30_000),
            RoleState::Running,
            VerdictState::Ok,
            None,
            None,
        ),
        (
            false,
            Some(NOW - 31_000),
            RoleState::Stale,
            VerdictState::Fail,
            Some("RoleDown"),
            Some("collect status row 31 s old"),
        ),
    ] {
        let doc = of(stopped, started_ms);
        let v = &doc.verdict;
        assert_eq!(doc.roles.collect.as_ref().unwrap().state, state);
        assert_eq!(
            (v.state, v.reason.as_deref(), v.value.as_deref()),
            (verdict, reason, value)
        );
        let starts = usize::from(verdict != VerdictState::Ok);
        assert_eq!(v.fix.iter().filter(|f| *f == up).count(), starts);
        // Under the verdict, and not a second time under the line of the role.
        let text = text::status(&doc, &PIPE);
        assert_eq!(text.matches(up).count(), starts, "{text}");
    }
}

// status::one_command_starts_every_stopped_role. Property: with maintain stopped the verdict names every role whose row
// says `stopped`, and its one command starts them all; no line of a role repeats a part of it. With every role stopped,
// as an `up` that is cut short leaves them, the command is that `up`, for `reader` is stopped too and has no row, and a
// change can be half done; so it is with a role that was killed meanwhile, which is down. Source of truth: docs/spec/deploy.md#cut-short and docs/spec/cli.md#repairs; the words by hand.
#[test]
fn one_command_starts_every_stopped_role() {
    let up = "docker compose up -d";
    // The document with the roles `stopped`, and with the census killed 40 s ago when `killed`.
    let of = |stopped: &[&str], killed: bool| {
        let mut part = part(NOW);
        part["stopped"] = json!(stopped.contains(&"collect"));
        let mut rows = rows(governor(NOW, Some(part)));
        rows.roles = well(NOW);
        for role in &mut rows.roles {
            if stopped.contains(&role.role.as_str()) {
                role.state = State::Stopped;
            } else if killed && role.role == Role::Census {
                role.at = at(NOW - 40_000);
            }
        }
        build(&rows, &derived().limits(), NOW).unwrap().doc
    };
    for (stopped, value, fix) in [
        (
            &["collect", "census", "maintain", "serve"][..],
            "collect, census, maintain and serve do not run",
            up.to_owned(),
        ),
        (
            &["census", "maintain", "serve"],
            "census, maintain and serve do not run",
            up.to_owned(),
        ),
        (
            &["collect", "maintain"],
            "collect and maintain do not run",
            format!("{up} --no-recreate collect maintain"),
        ),
        (
            &["maintain"],
            "maintain does not run",
            format!("{up} --no-recreate maintain"),
        ),
    ] {
        let doc = of(stopped, false);
        let v = &doc.verdict;
        assert_eq!(
            (v.state, v.value.as_deref(), &v.fix),
            (VerdictState::Unknown, Some(value), &vec![fix])
        );
        let text = text::status(&doc, &PIPE);
        assert_eq!(text.matches(up).count(), 1, "{text}");
    }

    let doc = of(&["collect", "maintain", "serve"], true);
    let (v, log) = (&doc.verdict, Service::Census.log());
    assert_eq!(v.value.as_deref(), Some("census status row 40 s old"));
    assert_eq!(v.fix, [up.to_owned(), log.clone()]);
    let text = text::status(&doc, &PIPE);
    assert_eq!(text.matches(up).count(), 1, "{text}");
    // Collect runs, so no `up` was cut short.
    let doc = of(&["maintain", "serve"], true);
    assert_eq!(doc.verdict.fix, [Service::Census.start(), log]);
}

// status::a_migrate_that_hangs. Property: while a `migrate` lives and collect is down or never started, the first
// screen gives the log of `migrate` as the one fix, and no start of a role; without it the start of collect. Source of
// truth: docs/spec/deploy.md#upgrade (the roles wait for `migrate`), docs/spec/cli.md#rules (a fix that can be done).
#[test]
fn a_migrate_that_hangs() {
    for migrates in [true, false] {
        let mut rows = rows(governor(NOW - 60_000, Some(part(NOW - 60_000))));
        rows.roles = well(NOW);
        if migrates {
            rows.sessions
                .live
                .insert("migrate".to_owned(), Some(at(NOW - 50_000)));
        }
        let doc = build(&rows, &derived().limits(), NOW).unwrap().doc;
        let (v, text) = (&doc.verdict, text::status(&doc, &PIPE));
        assert_eq!(
            (v.state, v.reason.as_deref()),
            (VerdictState::Fail, Some("RoleDown"))
        );
        let said = v.value.as_deref().unwrap();
        assert_eq!(said.ends_with(": the roles wait for migrate"), migrates);
        let fix = if migrates {
            Service::Migrate.log()
        } else {
            Service::Collect.start()
        };
        assert_eq!(v.fix[0], fix);
        assert_eq!(text.contains("docker compose up -d"), !migrates, "{text}");
    }
}

// status::maintain_waits_for_the_lock. Property: a maintain that ticks and gets no schema lock evaluates nothing, and
// the verdict says for what it waits, with the log of PostgreSQL; the same row without the wait says for how long
// nothing was checked. Source of truth: docs/spec/flow.md#who-watches; the row written here.
#[test]
fn maintain_waits_for_the_lock() {
    for waits in [true, false] {
        let mut rows = rows(governor(NOW, Some(part(NOW))));
        let maintain = rows.roles.iter_mut().find(|r| r.role == Role::Maintain);
        let fields = &mut maintain.unwrap().fields;
        fields.insert(EVALUATED.into(), json!(NOW - 120_000));
        fields.insert(WAITS.into(), json!(waits));
        let v = build(&rows, &derived().limits(), NOW).unwrap().doc.verdict;
        let (value, log) = if waits {
            let value = "maintain waits for the schema lock, which PostgreSQL has not given";
            (value, "docker compose logs postgres --tail 50")
        } else {
            let value = "maintain has checked nothing for 2 min";
            (value, "docker compose logs maintain --tail 50")
        };
        assert_eq!((v.state, v.reason), (VerdictState::Unknown, None));
        assert_eq!(v.value.as_deref(), Some(value));
        assert_eq!(v.fix, [log]);
    }
}

// status::a_role_with_no_row. Property: a census that never gave a tick is no fault for 2 min after the start of
// collect, and is down after them, with a line of its own on the first screen in both cases; where the file runs no
// collect, the 2 min are those of maintain. A collect with no row is starting for 2 min from the start of its session,
// then it is late, after 10 min it is down with a restart as its fix, and with no session it is down with its start.
// Source of truth: docs/spec/flow.md#alerts (`RoleDown`) and #late-role; the times written here.
#[test]
fn a_role_with_no_row() {
    for (age_ms, state, value) in [
        (120_000, VerdictState::Ok, None),
        (
            120_001,
            VerdictState::Fail,
            Some("census has no status row"),
        ),
    ] {
        let mut part = part(NOW);
        part["since_ms"] = json!(NOW - age_ms);
        let mut rows = rows(governor(NOW, Some(part)));
        rows.roles = well(NOW);
        rows.roles.retain(|r| r.role != Role::Census);
        let doc = build(&rows, &derived().limits(), NOW).unwrap().doc;
        assert_eq!(
            (doc.verdict.state, doc.verdict.value.as_deref()),
            (state, value),
            "{age_ms}"
        );
        let text = text::status(&doc, &PIPE);
        assert!(
            text.lines().any(|l| l.starts_with("census\tno state")),
            "{text}"
        );
    }

    // Where the file runs no collect, the census counts from the start of maintain; a collect that has no part of the row
    // counts from the start of its session, and with no session it is down.
    let verdict = |file: &Derived, since_ms: i64, session_ms: Option<i64>| {
        let mut rows = rows(governor(NOW, None));
        let mut maintain = ticked(Role::Maintain, NOW);
        maintain.since = at(since_ms);
        rows.roles = vec![maintain, ticked(Role::Serve, NOW)];
        if file.collects {
            rows.roles.push(ticked(Role::Census, NOW));
        }
        if let Some(ms) = session_ms {
            rows.sessions.live.insert("collect".into(), Some(at(ms)));
        }
        build(&rows, &file.limits(), NOW).unwrap().doc.verdict
    };
    let (none, some) = (monitor_only(), derived());
    let day = NOW - 86_400_000;
    for (file, since_ms, session_ms, state, value) in [
        (&none, NOW - 120_000, None, VerdictState::Ok, None),
        (
            &none,
            NOW - 120_001,
            None,
            VerdictState::Fail,
            Some("census has no status row"),
        ),
        (
            &some,
            day,
            Some(NOW - 120_000),
            VerdictState::Starting,
            Some("the first numbers of collect come in the first 2 min"),
        ),
        (
            &some,
            day,
            Some(NOW - 120_001),
            VerdictState::Warn,
            Some("collect late 2 min"),
        ),
        (
            &some,
            day,
            Some(NOW - 600_001),
            VerdictState::Fail,
            Some("collect late 10 min"),
        ),
        (
            &some,
            day,
            None,
            VerdictState::Fail,
            Some("collect has no status row"),
        ),
    ] {
        let v = verdict(file, since_ms, session_ms);
        assert_eq!((v.state, v.value.as_deref()), (state, value));
        // A start does nothing for a process that runs.
        if state == VerdictState::Fail {
            let (verb, role) = match session_ms {
                Some(_) => ("restart", "collect"),
                None if file.collects => ("up -d --no-recreate", "collect"),
                None => ("up -d --no-recreate", "census"),
            };
            assert_eq!(v.fix[0], format!("docker compose {verb} {role}"));
        }
    }
}

// status::never_ok_without_an_evaluation. Property: with every role well and no rule firing, the verdict is `ok` only
// when maintain evaluated the rules in the last 30 s; else it is `starting` for the first 30 s of maintain, and after
// them `unknown` and says since when, or that a clock was set
// back when the time is still to come, with the command that shows why, and no heartbeat is said to go; a maintain that
// its operator stopped does not evaluate, whatever its row says. A critical rule that fires keeps `fail` while maintain
// waits; the first start is no excuse. Source of truth: docs/spec/flow.md#who-watches; the
// times written here.
#[test]
fn never_ok_without_an_evaluation() {
    let maintain = |state: State, evaluated: Option<i64>| RoleStatus {
        state,
        fields: evaluated
            .map(|at| (EVALUATED.to_owned(), json!(at)))
            .into_iter()
            .collect(),
        ..ticked(Role::Maintain, NOW)
    };
    let started = |ago: u64, evaluated: Option<i64>| RoleStatus {
        since: UNIX_EPOCH + Duration::from_millis(u64::try_from(NOW).unwrap() - ago),
        ..maintain(State::Idle, evaluated)
    };
    let first = "the first check comes in the first 30 s";
    // maintain has no row yet, and collect started just now, or longer ago.
    for (ago, state) in [
        (30_000, VerdictState::Starting),
        (30_001, VerdictState::Unknown),
    ] {
        let mut part = part(NOW);
        part["since_ms"] = json!(NOW - ago);
        let mut rows = rows(governor(NOW, Some(part)));
        rows.roles.retain(|r| r.role != Role::Maintain);
        let doc = build(&rows, &derived().limits(), NOW).unwrap().doc;
        assert_eq!(doc.verdict.state, state, "{ago}");
    }
    let start = "docker compose up -d --no-recreate maintain";
    let log = "docker compose logs maintain --tail 50";
    for (row, value, fix) in [
        (Some(maintain(State::Idle, Some(NOW - 30_000))), None, None),
        (
            Some(maintain(State::Idle, Some(NOW - 47_000))),
            Some("maintain has checked nothing for 47 s"),
            Some(log),
        ),
        (Some(maintain(State::Idle, Some(NOW + 30_000))), None, None),
        (
            Some(maintain(State::Idle, Some(NOW + 30_001))),
            Some("the last check of maintain is later than now: a clock was set back"),
            Some(log),
        ),
        (
            Some(maintain(State::Idle, None)),
            Some("maintain has checked nothing yet"),
            Some(log),
        ),
        // Its last check was before this start.
        (Some(started(30_000, Some(NOW - 90_000))), Some(first), None),
        (Some(started(30_000, None)), Some(first), None),
        (
            Some(started(30_001, None)),
            Some("maintain has checked nothing yet"),
            Some(log),
        ),
        (
            Some(maintain(State::Stopped, Some(NOW - 1_000))),
            Some("maintain does not run"),
            Some(start),
        ),
        (None, Some("maintain does not run"), Some(start)),
    ] {
        let mut part = part(NOW);
        part["since_ms"] = json!(NOW - 60_000);
        let mut rows = rows(governor(NOW, Some(part)));
        rows.roles.retain(|r| r.role != Role::Maintain);
        rows.roles.extend(row.clone());
        let doc = build(&rows, &derived().limits(), NOW).unwrap().doc;
        let v = &doc.verdict;
        let state = match value {
            None => VerdictState::Ok,
            Some(value) if value == first => VerdictState::Starting,
            Some(_) => VerdictState::Unknown,
        };
        assert_eq!(
            (v.state, &v.reason, v.value.as_deref()),
            (state, &None, value),
            "{row:?}"
        );
        assert_eq!(v.fix.first().map(String::as_str), fix, "{row:?}");
        if let Some(value) = value.filter(|value| *value != first) {
            let mut doc = doc.clone();
            doc.heartbeat = Some(Delivery {
                on: true,
                last_sent_ms: Some(NOW - 60_000),
                last_error: None,
            });
            let first = text::status(&doc, &PIPE);
            assert!(
                first.starts_with(&format!("verdict\tunknown\t{value}\n")),
                "{first}"
            );
            assert!(first.contains("\theartbeat stopped\n"), "{first}");
        }
        rows.alerts = vec![alert("EngineDown", Some(NOW - 60_000), None, None)];
        let runs = row.is_some_and(|r| r.state != State::Stopped);
        let v = build(&rows, &derived().limits(), NOW).unwrap().doc.verdict;
        let want = if runs {
            VerdictState::Fail
        } else {
            VerdictState::Unknown
        };
        assert_eq!(v.state, want, "{value:?}");
    }
}

// status::the_first_row_comes. Property: with no `governor` row the verdict is `starting` for the first 2 min of the
// process that writes the first one: collect, or maintain where the file runs no collect; also for the first 2 min of the
// tables of the installation, whose roles have no session yet. It is never `ok` or `warn`, whatever maintain evaluated,
// and a critical rule that fires stays `fail`. After the 2 min, with no process of it on older tables, with one whose
// start is not known, and with a collect that waits for a prune, there is no status. What the row holds is not known,
// never 0, and no command starts a role that starts. Source of truth: docs/spec/flow.md#who-watches; the times written
// here.
#[test]
fn the_first_row_comes() {
    let of = |role: &str, started_ms: Option<i64>| {
        let mut rows = rows(governor(NOW, None));
        rows.governor = None;
        rows.sessions
            .live
            .insert(role.to_owned(), started_ms.map(at));
        rows
    };
    for (file, writer, other) in [
        (derived(), "collect", "maintain"),
        (monitor_only(), "maintain", "collect"),
    ] {
        let verdict = |rows: &Rows| {
            let view = build(rows, &file.limits(), NOW).map(|view| view.doc.verdict);
            view.map(|v| (v.state, v.reason, v.value, v.fix))
        };
        let words = format!("the first numbers of {writer} come in the first 2 min");
        let starting = Ok((VerdictState::Starting, None, Some(words), Vec::new()));
        for age_ms in [-30_000, 0, 10_000, 120_000] {
            let mut rows = of(writer, Some(NOW - age_ms));
            assert_eq!(verdict(&rows), starting, "{writer} {age_ms}");
            rows.alerts = vec![firing("BackupLate", "last backup 31 h ago")];
            assert_eq!(verdict(&rows), starting, "{writer} {age_ms}");
            rows.roles.clear();
            assert_eq!(verdict(&rows), starting, "{writer} {age_ms}");
        }
        for (role, started_ms) in [
            (writer, Some(NOW - 120_001)),
            (writer, Some(NOW + 30_001)),
            (writer, None),
            (other, Some(NOW - 10_000)),
        ] {
            let rows = of(role, started_ms);
            assert_eq!(verdict(&rows), Err(Unread::NoRow), "{role} {started_ms:?}");
        }
        // A new installation: its roles start when its tables are there, and have no session in their first moments.
        for (age_ms, comes) in [(0, true), (120_000, true), (120_001, false)] {
            for first in [None, Some("serve")] {
                let mut rows = of(other, None);
                rows.sessions.live.clear();
                let live = first.map(|role| (role.to_owned(), Some(at(NOW - 1_000))));
                rows.sessions.live.extend(live);
                rows.roles.clear();
                rows.ledger.made = Some(at(NOW - age_ms));
                let found = verdict(&rows);
                match comes {
                    true => assert_eq!(found, starting, "{writer} {age_ms} {first:?}"),
                    false => assert_eq!(found, Err(Unread::NoRow), "{writer} {age_ms}"),
                }
            }
        }

        // A job of maintain writes the row too: it says nothing of a collect that has not ticked.
        let mut rows = of(writer, Some(NOW - 10_000));
        rows.governor = Some(governor(NOW, None));
        let state = verdict(&rows).unwrap().0;
        assert_eq!(state == VerdictState::Starting, writer == "collect");

        let mut rows = of(writer, Some(NOW - 10_000));
        rows.alerts = vec![alert("EngineDown", Some(NOW - 60_000), None, None)];
        assert_eq!(verdict(&rows).unwrap().0, VerdictState::Fail, "{writer}");
    }

    let mut rows = of("collect", Some(NOW - 10_000));
    rows.roles.clear();
    let view = build(&rows, &derived().limits(), NOW).unwrap();
    let doc = serde_json::to_value(&view.doc).unwrap();
    assert_eq!(doc.get("disk"), Some(&Value::Null));
    assert!(doc["roles"].as_object().unwrap().is_empty(), "{doc}");
    let text = text::status(&view.doc, &PIPE);
    assert!(text.contains("\ndisk\tnot known yet\n"), "{text}");
    assert!(!text.contains("\nfix\t"), "{text}");
    rows.sessions
        .live
        .insert(PRUNE_PAUSE.to_owned(), Some(at(NOW - 60_000)));
    let prunes = build(&rows, &derived().limits(), NOW);
    assert_eq!(prunes.err(), Some(Unread::NoRow));
}

// status::the_file_says_who_comes. Property: a file that runs no collect, because it names no relay or stores no kind,
// never waits for one: on the rows of census, serve and maintain the verdict is `ok` in the first 2 min of the
// installation and after them, and before the first row the role that comes is maintain. The same rows under a file that
// runs a collect are `starting`, and after the 2 min `RoleDown`. Source of truth: docs/spec/flow.md#who-watches and
// #alerts ("Which roles `RoleDown` judges"); the times written here.
#[test]
fn the_file_says_who_comes() {
    let comes = |role: &str| format!("the first numbers of {role} come in the first 2 min");
    for (file, writer) in [
        (only_imports(), "maintain"),
        (monitor_only(), "maintain"),
        (derived(), "collect"),
    ] {
        for (age_ms, new) in [(0, true), (120_000, true), (120_001, false)] {
            let mut rows = rows(governor(NOW, None));
            rows.ledger.made = Some(at(NOW - age_ms));
            let v = build(&rows, &file.limits(), NOW).unwrap().doc.verdict;
            let want = match (writer, new) {
                ("maintain", _) => (VerdictState::Ok, None),
                (_, true) => (VerdictState::Starting, Some(comes("collect"))),
                (_, false) => {
                    let down = "collect has no status row".to_owned();
                    (VerdictState::Fail, Some(down))
                }
            };
            assert_eq!((v.state, v.value), want, "{writer} {age_ms}");

            rows.governor = None;
            rows.roles.clear();
            let v = build(&rows, &file.limits(), NOW).map(|view| view.doc.verdict.value);
            let want = if new {
                Ok(Some(comes(writer)))
            } else {
                Err(Unread::NoRow)
            };
            assert_eq!(v, want, "{writer} {age_ms}");
        }
    }
}

// status::a_value_says_when_it_is_an_alert. Property: a value whose rule holds and has not fired says for how long and
// when it fires; after it fired, the mark alone. Source of truth: docs/spec/cli.md#status (the relays, the lag and their
// texts); the row of maintain written here.
#[test]
fn a_value_says_when_it_is_an_alert() {
    let of = |pending: Value, live: u64| {
        let mut part = part(NOW);
        part["lag"]["live_p95_s"] = json!(16.8);
        part["relays"]["live"] = json!(live);
        let mut rows = rows(governor(NOW, Some(part)));
        rows.roles[1].fields.insert(PENDING.to_owned(), pending);
        let doc = build(&rows, &derived().limits(), NOW).unwrap().doc;
        assert_eq!(doc.verdict.state, VerdictState::Ok);
        text::status(&doc, &TTY)
    };
    let lag =
        json!([{ "name": "LiveLagHigh", "since_ms": NOW - 120_000, "fires_ms": NOW + 180_000 }]);
    let text = of(lag, 1642);
    assert!(
        text.contains("live 16.8 s behind for 2 min, an alert after 5 min !"),
        "{text}"
    );
    let none =
        json!([{ "name": "NothingLive", "since_ms": NOW - 40_000, "fires_ms": NOW + 560_000 }]);
    let text = of(none, 0);
    assert!(
        text.contains("no relay answers for 40 s, an alert after 10 min !"),
        "{text}"
    );
    let text = of(json!([]), 1642);
    assert!(
        text.contains("live 16.8 s behind !") && !text.contains("an alert after"),
        "{text}"
    );
}

// status::disk_growth. Property: with 8 daily readings that grow by 1.4 GB a day, `status disk` gives that growth, and
// the days left are the free space above the history guard over it; with none, or with readings that end a week ago,
// the line says that the growth is not known and the days are `null`. The readings go through PostgreSQL. Source of
// truth: docs/spec/flow.md#growth, docs/spec/flow.md#disk ("one rule": down to the history guard), and the division by
// hand here.
#[tokio::test]
async fn disk_growth() {
    let db = TempDb::postgres_only().await;
    let g = governor(NOW, Some(part(NOW)));
    let free = u64::try_from(g.disk_free).unwrap();
    row::upsert(db.postgres(), &g).await.unwrap();
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let shown = async |now: i64| {
        // The part of collect is of `NOW`: only the growth is of `now`.
        let v = view(
            &engines(&db.postgres_url()),
            &derived().limits(),
            no_file(),
            now,
        )
        .await
        .ok()
        .unwrap();
        let text = text::disk(&v.disk_part(DiskFreeMin::Auto).unwrap(), &PIPE);
        let line = text.lines().find(|l| l.starts_with("growth\t")).unwrap();
        (line.to_owned(), v.doc.disk.unwrap())
    };
    let (line, disk) = shown(NOW).await;
    assert_eq!(line, "growth\tnot known yet");
    assert_eq!(disk.days_to_history_guard, None);

    let day = 86_400_000;
    for n in 0..8 {
        let bytes = 400_000_000_000 + n * 1_400_000_000;
        let at = at(NOW - (7 - i64::try_from(n).unwrap()) * day);
        let row = Hour {
            at,
            tables: bytes,
            disk_free: None,
            memory: None,
            events: None,
            delay_ms: None,
        };
        assert!(c.put_hour(&row).await.unwrap());
    }
    let (line, disk) = shown(NOW).await;
    let days = (free - disk.history_guard_bytes) / 1_400_000_000;
    assert!(days > 0);
    assert_eq!(
        disk.days_to_history_guard,
        Some(u32::try_from(days).unwrap())
    );
    // 2,266 days.
    assert_eq!(
        line,
        "growth\tclickhouse +1.4 GB/day over 7 days\tabout 6 years left"
    );
    let (line, disk) = shown(NOW + 8 * day).await;
    assert_eq!(
        (line.as_str(), disk.days_to_history_guard),
        ("growth\tnot known yet", None)
    );
}

// status::backup_of_the_rows. Property: `backup` is `null` until maintain has written the kind of its target; its
// target is `null` with none, and then the line is left out; the cycle and the last failure are those of the rows.
// `status backup` gives the way on: maintain that never ran is started, no target is set up, a failed or missing backup
// is run, a failed verify is run again, and a whole one needs nothing. A backup that a check refuses, as after a restore,
// is a gap of the setup, so the first screen says that it is off, beside the last good one of the old host. Hostile: the
// error of a run prints inert. Source of truth: docs/spec/api.md#res-status (`backup`, "`\"target\": null` means read,
// and none"), docs/spec/cli.md#status (the table "Parts").
#[test]
fn backup_of_the_rows() {
    let of = |target: Option<Value>, backup: BackupStatus| {
        let mut row = maintain(Some(json!(setup_gaps(
            target != Some(Value::Null),
            true,
            true,
            true
        ))));
        if let Some(target) = target {
            row.fields.insert(BACKUP_TARGET.to_owned(), target);
        }
        let mut rows = rows(governor(NOW, Some(part(NOW))));
        rows.roles.retain(|r| r.role != Role::Maintain);
        rows.roles.push(row);
        rows.backup = backup;
        build(&rows, &derived().limits(), NOW).unwrap()
    };
    let line = |v: &View| {
        let text = text::status(&v.doc, &PIPE);
        let line = text.lines().find(|l| l.starts_with("backup\t"));
        line.map(str::to_owned)
    };
    let run = |by: &str, state: job::State, error: Option<&str>| BackupRun {
        by: by.to_owned(),
        id: Some("2027-05-12T0140Z".to_owned()),
        started: at(NOW - 7_200_000),
        ended: Some(at(NOW - 3_600_000)),
        state,
        error: error.map(str::to_owned),
        waits: None,
    };
    let never = build(
        &rows(governor(NOW, Some(part(NOW)))),
        &derived().limits(),
        NOW,
    )
    .unwrap();
    assert_eq!(never.doc.backup, None);
    let part = never.backup_part();
    assert_eq!(
        (part.target.as_deref(), &part.fix[..]),
        (None, &[Service::Maintain.start()][..])
    );
    let old = of(None, BackupStatus::default());
    assert_eq!((&old.doc.backup, line(&old)), (&None, None));

    let off = of(Some(Value::Null), BackupStatus::default());
    assert_eq!(off.doc.backup.as_ref().unwrap().target, None);
    assert_eq!(line(&off), None);
    let part = off.backup_part();
    assert_eq!(part.target.as_deref(), Some("none"));
    assert_eq!(part.fix.last().unwrap(), "docker compose up -d");

    let new = of(Some(json!("s3")), BackupStatus::default());
    assert_eq!(line(&new).as_deref(), Some("backup\ts3\tnone yet"));
    assert_eq!(new.backup_part().fix, ["bigbrotr backup run"]);

    let whole = BackupStatus {
        last_ok: Some((at(NOW - 3_600_000), Some("2027-05-12T0140Z".to_owned()))),
        runs: vec![
            run("backup run", job::State::Done, None),
            run("backup verify", job::State::Done, None),
        ],
        cycle: Some(job::Cycle {
            cycle: 3,
            done: 41,
            total: 112,
            unproven: 0,
            oldest_ms: NOW - 12 * 86_400_000,
            late: 0,
        }),
        ..BackupStatus::default()
    };
    let v = of(Some(json!("s3")), whole.clone());
    assert_eq!(
        line(&v).as_deref(),
        Some("backup\ts3\tlast ok 1 h ago\tlast proven 12 d ago")
    );
    assert_eq!(v.backup_part().fix, Vec::<String>::new());
    let ways = ["bigbrotr backup run --take-over".to_owned()];
    for (by, off) in [("backup run", true), ("backup verify", false)] {
        let refused = job::Refusal {
            by: by.to_owned(),
            at: at(NOW - 60_000),
            error: "the backup target holds the backups of another installation".to_owned(),
            fix: ways.to_vec(),
        };
        let backup = BackupStatus {
            refused: Some(refused),
            ..whole.clone()
        };
        let v = of(Some(json!("s3")), backup);
        let gaps = v.doc.setup.as_deref().unwrap();
        assert_eq!(gaps.first().map(|g| &g.fix[..]), off.then_some(&ways[..]));
        let first = text::status(&v.doc, &PIPE);
        assert_eq!(first.contains("setup\tbackup off\thow: "), off, "{first}");
        assert!(line(&v).unwrap().contains("last ok 1 h ago"));
    }

    // A partition with no room: the last verify ended, with every other partition proven, and the backup is not proven.
    // An alert of the proof marks the proof, and the backup made an hour ago is on time.
    let mut left = whole.clone();
    left.cycle = left.cycle.map(|c| job::Cycle { unproven: 1, ..c });
    let waits = "events/202704 needs 26.0 GB above the history guard (100.0 GB free, history stops at 86.0 GB)";
    left.runs[1].waits = Some(waits.to_owned());
    let mut v = of(Some(json!("s3")), left);
    let part = v.backup_part();
    assert_eq!(
        (part.last_proven_ms, &part.fix[..]),
        (None, &["bigbrotr status disk".to_owned()][..])
    );
    let text = text::backup_part(&part, &PIPE);
    for line in [
        "proven\t1 of 112 partitions not proven\n".to_owned(),
        format!("verify\tok ended 1 h ago\nwaits\t{waits}\n"),
    ] {
        assert!(text.contains(&line), "{line}: {text}");
    }
    v.doc.alerts = serde_json::from_value(json!([{
        "name": "BackupLate", "severity": "warn", "since_ms": NOW, "value": "", "fix": [], "doc": ""
    }]))
    .unwrap();
    assert_eq!(
        line(&v).as_deref(),
        Some("backup\ts3\tlast ok 1 h ago\t1 of 112 partitions not proven warning:")
    );
    assert_eq!(part.late_proof_ms, None);
    // 33 days with no proof, the age of that alert: the part says so, and has the way to a proof.
    let oldest_ms = NOW - 33 * 86_400_000;
    let cycle = v.backup.cycle.take();
    v.backup.cycle = cycle.map(|c| job::Cycle { oldest_ms, ..c });
    let part = v.backup_part();
    assert_eq!(part.late_proof_ms, Some(oldest_ms));
    assert_eq!(part.fix, ["bigbrotr status disk", "bigbrotr backup verify"]);

    let mut failed = whole;
    failed.runs = vec![
        run(
            "backup run",
            job::State::Failed,
            Some("no \u{1b}[31mroom\u{202e}"),
        ),
        run("backup verify", job::State::Failed, None),
    ];
    (failed.failures, failed.last_failure) = (1, Some(at(NOW - 3_600_000)));
    failed.failed = vec![job::FailedProof {
        tbl: "events".to_owned(),
        partition: "202705".to_owned(),
        backup: "2027-05-12T0140Z".to_owned(),
        at: at(NOW - 3_600_000),
        detail: Some("restore".to_owned()),
    }];
    let v = of(Some(json!("s3")), failed.clone());
    assert_eq!(
        v.doc.backup.as_ref().unwrap().verify.last_failure_ms,
        Some(NOW - 3_600_000)
    );
    let part = v.backup_part();
    assert_eq!(part.fix, ["bigbrotr backup run", "bigbrotr backup verify"]);
    let text = text::backup_part(&part, &PIPE);
    for line in [
        "error\tno \\u{001b}[31mroom\\u{202e}\n",
        "error\tits process ended before it wrote an error\n",
        "failed\tevents/202705\t2027-05-12T0140Z\trestore\n",
        "fix\tbigbrotr backup run\nfix\tbigbrotr backup verify\n",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }
    // While one of the two runs, another one only waits for its lock.
    failed.runs.push(BackupRun {
        ended: None,
        ..run("backup verify", job::State::Running, None)
    });
    let text = text::backup_part(&of(Some(json!("s3")), failed).backup_part(), &PIPE);
    let running = "running\tbackup verify\tstarted 2 h ago, no end yet\n";
    assert!(
        text.contains(running) && !text.contains("\nfix\t"),
        "{text}"
    );
}

mod health {
    use super::*;

    // health::installation_follows_the_verdict. Property: on the rows of a database at an injected time, `bigbrotr health`
    // with no role is ready while the verdict is `ok`, and while a rule of severity `warn` fires; it is not with a collect
    // that is 31 s old, with a critical rule that fires, with no maintain that evaluates, and with no PostgreSQL, and says
    // why in one line that starts with the name of the rule. Source of truth: docs/spec/cli.md#short-commands
    // (`health`), docs/spec/flow.md#alerts (the verdict), the rows written here.
    #[tokio::test]
    async fn installation_follows_the_verdict() {
        let db = TempDb::new().await;
        let c = Coordination::connect(&db.postgres_url()).await.unwrap();
        let judged = async |now_ms: i64| {
            installation(
                &engines(&db.postgres_url()),
                &derived(),
                Path::new("bigbrotr.toml"),
                now_ms,
            )
            .await
        };
        let why = judged(NOW).await.unwrap_err();
        assert!(
            why.starts_with("collect has written no status row yet"),
            "{why}"
        );

        row::upsert(db.postgres(), &governor(NOW, Some(part(NOW))))
            .await
            .unwrap();
        for role in [Role::Census, Role::Serve] {
            c.upsert_role_status(&ticked(role, NOW)).await.unwrap();
        }
        let why = judged(NOW).await.unwrap_err();
        assert_eq!(why, "RoleDown: maintain has no status row");
        let mut silent = ticked(Role::Maintain, NOW);
        silent.fields.insert(EVALUATED.into(), json!(NOW - 47_000));
        c.upsert_role_status(&silent).await.unwrap();
        let why = judged(NOW).await.unwrap_err();
        assert_eq!(why, "maintain has checked nothing for 47 s");
        c.upsert_role_status(&ticked(Role::Maintain, NOW))
            .await
            .unwrap();
        assert_eq!(judged(NOW).await, Ok(()));

        let fires = |alert: &str, severity| Alert {
            alert: alert.to_owned(),
            severity,
            state: alert_state::State::Firing,
            since: Some(at(NOW - 60_000)),
            value: Some("2 of them".to_owned()),
            resolved_at: None,
            notified_at: None,
            notify_error: None,
            reading: None,
        };
        let late = fires("BackupLate", alert_state::Severity::Warn);
        c.put_alerts(&[late]).await.unwrap();
        assert_eq!(judged(NOW).await, Ok(()));
        let broken = fires("RecordPartBroken", alert_state::Severity::Critical);
        c.put_alerts(&[broken]).await.unwrap();
        assert_eq!(
            judged(NOW).await.unwrap_err(),
            "RecordPartBroken: 2 of them"
        );

        let why = judged(NOW + 31_000).await.unwrap_err();
        assert!(
            why.starts_with("RoleDown: collect status row 31 s old"),
            "{why}"
        );
        let closed = "postgres://bigbrotr:bigbrotr@127.0.0.1:1/bigbrotr";
        let why = installation(
            &engines(closed),
            &derived(),
            Path::new("bigbrotr.toml"),
            NOW,
        )
        .await
        .unwrap_err();
        assert!(why.starts_with("PostgreSQL does not answer"), "{why}");
    }
}
