//! `bigbrotr status` through the binary on the engines of compose.yaml (docs/spec/cli.md#status,
//! docs/spec/flow.md#status): the document against its committed schema, PostgreSQL alone, and the problems when the
//! rows cannot answer.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::io::{BufRead, BufReader};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bigbrotr_core::asks::Asks;
use bigbrotr_core::pace::RELAY_CONNS;
use bigbrotr_core::refusal::Refusal;
use bigbrotr_core::service::Service;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{RelayId, unix_ms};
use bigbrotr_replay::Rate;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::governor::go_ahead;
use bigbrotr_store::pg::rows::alert_state::{self, Alert, Severity};
use bigbrotr_store::pg::rows::collect_stop;
use bigbrotr_store::pg::rows::governor::{self as row, Bulk, Governor, Guard, Live};
use bigbrotr_store::pg::rows::job;
use bigbrotr_store::pg::rows::relay_status::{self, NoLive, ReqFilter, Socket, Tick};
use bigbrotr_store::pg::rows::role_status::{Role, RoleStatus, State};
use bigbrotr_store::testkit::{OwnClickHouse, TempDb};
use serde_json::{Value, json};

#[path = "status/applied.rs"]
mod applied;
#[path = "status/changes.rs"]
mod changes;
mod common;
#[path = "common/record.rs"]
mod record;
#[path = "status/verdict.rs"]
mod verdict;

use common::closed_port;
use common::role::{
    Collect, DEADLINE, health, listening, live_open, no_role_at, recent, replay, urls, wait_until,
};

fn example() -> String {
    format!("{}/../../config/example.toml", env!("CARGO_MANIFEST_DIR"))
}

/// A run of the binary with `-c example.toml`, the seed list fixture and only the variables of `env`.
fn bigbrotr(args: &[&str], env: &[(&str, &str)]) -> Output {
    with_file(&example(), args, env)
}

/// `bigbrotr` with `-c config`.
fn with_file(config: &str, args: &[&str], env: &[(&str, &str)]) -> Output {
    command(config, args, env).output().unwrap()
}

fn command(config: &str, args: &[&str], env: &[(&str, &str)]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bigbrotr"));
    cmd.arg("-c")
        .arg(config)
        .args(args)
        .env_remove("BIGBROTR_CLICKHOUSE_URL")
        .env_remove("BIGBROTR_POSTGRES_URL")
        .env_remove("BIGBROTR_CONFIG")
        .env("BIGBROTR_SEEDS", common::seeds(3_000_000));
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd
}

fn ms(t: SystemTime) -> i64 {
    i64::try_from(t.duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap()
}

/// The part of collect at `at_ms`, in the shape of `status::stages::Collect`.
fn part(at_ms: i64) -> Value {
    json!({
        "at_ms": at_ms, "since_ms": at_ms - 600_000,
        "relays": { "live": 18, "beyond_live_budget": 0, "beyond_traffic": 0, "no_live": { "auth_required": 0, "blocked": 0, "broad_filters_refused": 0 }, "connecting": 1, "first_dial": 0, "first_dial_s": null, "spent": 0, "backoff": 1, "paused": 0,
                    "refusing": 0, "history": 19, "history_done": 0, "history_begun": 7 },
        "ingest": { "events_per_s": 6.4, "received_per_s": 43.1, "dedupe_hit_share": 0.997,
                    "repeated_bodies_share": 0.0125 },
        "lag": { "admit_s": 0.03, "derived_s": 0.9, "live_p95_s": 1.8 },
        "memory": { "used_bytes": 402_653_184u64, "limit_bytes": 1_638_924_288u64 },
        "history": { "since": "all", "months": 85, "months_done": 7,
                     "received": { "events": 1_204_113, "bytes": 1_911_402_733u64 },
                     "bytes_per_s_1h": 1.0e6, "reached": "2026-11-01",
                     "waits": { "asked": 4, "host_pace": 12, "host_pace_at_key": 1, "hourly_connections": 0,
                                "relay_wait": 0, "memory": 0, "sockets": 3, "credit": 0, "own_fault": 0, "own_fault_clock": 0, "own_fault_path": 0 },
                     "ends": { "slowest": { "host": "relay.example.org", "days": 3.2 }, "all_days": 1.1 } },
        "sizes": { "live_connections": 19, "history_connections": 19, "live_pool_bytes": 16000000,
                   "cold_quota_bytes": 16000000, "cold_per_relay_bytes": 2097152 },
        "stages": {
            "sockets": { "live": 18, "live_bytes_per_s": 1.0e5, "read_pause_s": 0.0, "out_of_live": 0,
                         "history": 19, "history_requests": 19, "history_bytes_per_s": 1.0e6, "history_bytes_60s": 60_000_000u64 },
            "hosts": { "paused": 0, "refusing_24h": 0, "hosts": 17, "holding": 0 },
            "permits": { "live_bytes": 1_000_000u64, "history_bytes": 10_000_000u64 },
            "admission": { "queue_bytes": 1000u64, "oldest_ms": 3, "received_per_s": 43.1, "new_share": 0.15,
                           "verify_busy_share": 0.01 },
            "dedupe": { "waiting": 0, "oldest_ms": 0 },
            "writer": { "oldest_ms": 900, "cold_bytes": 0u64, "cold_holds": false },
            "wanted": { "oldest_ms": 0u64, "fetch_per_s": 0.0 },
            "derived": { "tables": [], "oldest_ms": 0 }
        }
    })
}

/// Writes the governor row at `at`, with the part of collect at `at_ms`, and the row of one relay.
async fn rows(db: &TempDb, at: SystemTime, at_ms: i64) {
    let g = Governor {
        at,
        credit: 1 << 29,
        cap: 1 << 30,
        live: Live::Reading,
        bulk: Bulk::MayStart,
        guard: Guard::None,
        p: Some(7.0),
        m: Some(0.03),
        l: Some(0.04),
        delayed: 0,
        rejected: 0,
        disk_free: 212_118_002_176,
        wanted: 1204,
        reason: "calm: credit up".to_owned(),
        stages: json!({ "transfer": {}, "store": { "tables_bytes": 312_004_118u64, "volume_bytes": 500_000_000_000u64,
                                                   "disk_free_min_bytes": 10_000_000_000u64 },
                        "collect": part(at_ms) }),
    };
    row::upsert(db.postgres(), &g).await.unwrap();
    let url = canonical("wss://relay.example.org").unwrap();
    let id = db.store().relay_id(&url, "operator").await.unwrap().0;
    let tick = Tick {
        socket: Socket::Connected,
        live_rate: Some(412.0),
        live_filter: Some(ReqFilter::Public),
        seen_on_no_other: Some(0.31),
        ..Tick::new(i32::try_from(id).unwrap())
    };
    relay_status::upsert_changed(db.postgres(), at, &[tick])
        .await
        .unwrap();
}

/// The rows of a census with no round yet, of a serve, and of an idle maintain that evaluated the rules at `at`, with
/// an `s3` backup target; and the alert rows of a `BackupLate` that fires, of a rule that ended `ended_h` hours ago for
/// each, and of a sent alert.
async fn other_roles(db: &TempDb, at: SystemTime, ended_h: [(&str, u64); 2]) {
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let hours = |h: u64| at - Duration::from_secs(h * 3_600);
    let next = json!([ { "job": "backup", "at_ms": ms(at) + 7_800_000 } ]);
    let gap = json!([ { "id": "heartbeat", "state": "off", "fix": ["docker compose up -d"] } ]);
    for (role, state, fields) in [
        (Role::Census, State::Running, json!({})),
        (
            Role::Serve,
            State::Running,
            json!({ "listen": "0.0.0.0:7070", "access_mode": "private", "requests": 0 }),
        ),
        (
            Role::Maintain,
            State::Idle,
            json!({ "next": next, "setup": gap, "backup_target": "s3", "evaluated_ms": ms(at) }),
        ),
    ] {
        c.upsert_role_status(&RoleStatus {
            role,
            at,
            state,
            since: hours(9),
            fields: fields.as_object().unwrap().clone(),
        })
        .await
        .unwrap();
    }
    let alert = |name: &str, since, resolved_at: Option<SystemTime>, value: &str| Alert {
        alert: name.to_owned(),
        severity: Severity::Warn,
        state: if resolved_at.is_none() {
            alert_state::State::Firing
        } else {
            alert_state::State::Resolved
        },
        since: Some(since),
        value: Some(value.to_owned()),
        resolved_at,
        notified_at: None,
        notify_error: None,
        reading: None,
    };
    let mut alerts = vec![alert("BackupLate", hours(5), None, "last backup 31 h ago")];
    alerts.extend(ended_h.map(|(name, h)| alert(name, hours(h + 1), Some(hours(h)), "x")));
    c.put_alerts(&alerts).await.unwrap();
}

fn stdout(out: &Output) -> String {
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout.clone()).unwrap()
}

/// The errors of `doc` under the committed `crates/core/schemas/status-1.json`.
fn schema_errors(doc: &Value) -> Vec<String> {
    let schema: Value = serde_json::from_str(
        &std::fs::read_to_string(format!(
            "{}/../core/schemas/status-1.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap(),
    )
    .unwrap();
    let mut errors = Vec::new();
    common::schema::validate(&schema, &schema, doc, "$", &mut errors);
    errors
}

/// `doc` is valid under the committed schema.
fn assert_valid(doc: &Value) {
    let errors = schema_errors(doc);
    assert!(errors.is_empty(), "{errors:#?}\n{doc:#}");
}

// Property: `status --json` on written `governor` and `relay_status` rows is valid under the committed
// `bigbrotr.status/1` schema and holds the ingest shares, the relay counts and the governor values of the row; the
// bottleneck is a name of the rule. Source of truth: crates/core/schemas/status-1.json (committed, settled) and the
// values written here.
#[tokio::test]
async fn document_from_rows() {
    let db = TempDb::postgres_only().await;
    let now = SystemTime::now();
    rows(&db, now, ms(now)).await;
    let pg = db.postgres_url();
    let out = bigbrotr(&["status", "--json"], &[("BIGBROTR_POSTGRES_URL", &pg)]);
    let doc: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_valid(&doc);
    let collect = &doc["roles"]["collect"];
    assert_eq!(collect["ingest"], part(0)["ingest"]);
    assert_eq!(collect["relays"], part(0)["relays"]);
    assert_eq!(collect["governor"]["wanted"], 1204);
    assert_eq!(collect["governor"]["credit_share"], 0.5);
    // The most relays with history left wait for the pace of their host.
    assert_eq!(collect["bottleneck"], "hosts");
    let (history, of) = (&collect["history"], &part(0)["history"]);
    assert_eq!(
        (&history["held_by"], &history["days_left"], &history["end"]),
        (&json!("host_pace"), &json!(3), &json!("relay.example.org"))
    );
    assert_eq!(history["received_events"], of["received"]["events"]);
    assert_eq!(history["received_bytes"], of["received"]["bytes"]);
    for key in ["bytes_per_s_1h", "reached", "waits"] {
        assert_eq!(history[key], of[key], "{key}");
    }
    assert_eq!(doc["disk"]["used_bytes"], 312_004_118u64);
    assert_eq!(doc["memory"]["collect"]["used_bytes"], 402_653_184u64);
    assert_eq!(doc["disk"]["free_bytes"], 212_118_002_176u64);
    assert_eq!(collect["ingest"]["received_per_s"], 43.1);
    assert_eq!(doc["disk"]["days_to_history_guard"], Value::Null);
    for (role, whole) in [("census", "alerts"), ("maintain", "warnings")] {
        assert_eq!(
            (&doc["roles"][role], &doc[whole]),
            (&Value::Null, &Value::Null)
        );
    }

    // Every role, and the alerts of maintain.
    other_roles(&db, now, [("RefusedHigh", 23), ("DiskLow", 25)]).await;
    let env = [("BIGBROTR_POSTGRES_URL", pg.as_str())];
    let doc: Value = serde_json::from_str(&stdout(&bigbrotr(&["status", "--json"], &env))).unwrap();
    assert_valid(&doc);
    assert_eq!(
        doc["verdict"],
        json!({ "state": "warn", "reason": "BackupLate", "value": "last backup 31 h ago",
                "fix": ["bigbrotr backup run", "bigbrotr backup list", "bigbrotr status backup"] })
    );
    assert_eq!(doc["alerts"][0]["name"], "BackupLate");
    let ended = doc["alerts_ended"].as_array().unwrap();
    assert_eq!((ended.len(), &ended[0]["name"]), (1, &json!("RefusedHigh")));
    let census = &doc["roles"]["census"];
    assert_eq!(
        (&census["state"], &census["last_check_ms"]),
        (&json!("running"), &Value::Null)
    );
    // A census that runs measures the relays of the registry, and has judged none.
    assert_eq!(census["relays"]["up"], 0);
    assert_eq!(doc["backup"]["target"], "s3");
    let quiet = stdout(&bigbrotr(&["status", "-q"], &env));
    let since = quiet.strip_prefix("verdict\twarn\tBackupLate: last backup 31 h ago\tsince ");
    assert!(since.is_some_and(|at| at.ends_with(" UTC\n")), "{quiet}");

    rows(&db, now, ms(now) - 31_000).await;
    let doc: Value = serde_json::from_str(&stdout(&bigbrotr(&["status", "--json"], &env))).unwrap();
    assert_valid(&doc);
    assert_eq!(doc["roles"]["collect"]["state"], "stale");
    assert_eq!(
        (&doc["verdict"]["state"], &doc["verdict"]["reason"]),
        (&json!("fail"), &json!("RoleDown"))
    );
}

// status::relays_and_backup_parts. Property: `status relays` names a relay out of live, a paused host with the
// answer that refused, and a relay in backoff with its last error, each in its own group, and `status backup` the error
// of the last backup beside the one that is complete; both read PostgreSQL alone, in a session that may only read. A
// relay with a live socket is in no group, nor is one whose network is off, whatever its row says from before, and with
// an explicit list in `[collect] relays` only its relays are. The relays of a paused host are under that host alone,
// whatever their own socket says: in the revisit, in backoff, and one that joined the host after the pause; they are in
// their own group again when the pause has ended. Hostile: a stored error with control characters prints inert. Source of
// truth: docs/spec/cli.md#status (the table "Parts") and the rows written here.
#[tokio::test]
async fn relays_and_backup_parts() {
    let db = TempDb::postgres_only().await;
    let now = SystemTime::now();
    rows(&db, now, ms(now)).await;
    other_roles(&db, now, [("RefusedHigh", 23), ("DiskLow", 25)]).await;
    let pg = db.postgres();
    let tick = async |url: &str, socket: Socket| {
        let id = db
            .store()
            .relay_id(&canonical(url).unwrap(), "operator")
            .await;
        let id = i32::try_from(id.unwrap().0).unwrap();
        let backoff = socket == Socket::Backoff;
        Tick {
            socket,
            attempts: if backoff { 4 } else { 0 },
            next_attempt: backoff.then(|| now + Duration::from_secs(3_600)),
            last_error: backoff.then(|| "time\u{1b}[31mout\u{202e}".to_owned()),
            no_live: (url == "wss://small.example.net").then_some(NoLive::AddressCap),
            ..Tick::new(id)
        }
    };
    let mut ticks = Vec::new();
    let onion = format!("ws://{}.onion", "a".repeat(56));
    for (url, socket) in [
        ("wss://small.example.net", Socket::Revisit),
        ("wss://down.example.net", Socket::Backoff),
        ("wss://paused.example.net", Socket::Refused),
        ("wss://paused.example.net/revisit", Socket::Revisit),
        ("wss://paused.example.net/backoff", Socket::Backoff),
        ("wss://over.example.net", Socket::Revisit),
        (&*onion, Socket::Backoff),
    ] {
        ticks.push(tick(url, socket).await);
    }
    relay_status::upsert_changed(pg, now, &ticks).await.unwrap();
    let paused = ticks[2].relay;
    // one pause that lasts, and one that has ended
    for (relay, from, to) in [(paused, 0, 7_200), (ticks[5].relay, 7_200, 3_600)] {
        let host: i32 = pg
            .query_one("SELECT host FROM relay WHERE id = $1", &[&relay])
            .await
            .unwrap()
            .get(0);
        let from = now - Duration::from_secs(from);
        relay_status::pause_host(pg, host, from, from + Duration::from_secs(to), 60)
            .await
            .unwrap();
    }
    let late = tick("wss://paused.example.net/late", Socket::Backoff).await;
    relay_status::upsert_changed(pg, now, &[late])
        .await
        .unwrap();
    let asks = Asks::default();
    let paused = RelayId(u32::try_from(paused).unwrap());
    asks.refusal(paused, unix_ms(now), Refusal::Http(429));
    relay_status::add_asked(pg, now, &asks.take())
        .await
        .unwrap();
    let run = json!({ "by": job::BACKUP_RUN, "id": "2027-05-12T0140Z" });
    for (hours, error) in [(31, None), (7, Some("no room at the target"))] {
        let at = now - Duration::from_secs(hours * 3_600);
        let id = job::start(pg, job::BACKUP, &run, at).await.unwrap();
        let end = job::BackupEnd {
            error: error.map(|text| job::BackupError {
                text,
                fix: &[],
                refused: false,
            }),
            ..job::BackupEnd::default()
        };
        job::end_backup(pg, id, at, &end).await.unwrap();
    }

    let read_only = format!(
        "{}&options=-c%20default_transaction_read_only%3Don",
        db.postgres_url()
    );
    let env = [("BIGBROTR_POSTGRES_URL", read_only.as_str())];
    let file = |name: &str, relays: &str| {
        let path = format!("{}/{}-{name}.toml", env!("CARGO_TARGET_TMPDIR"), db.name());
        std::fs::write(
            &path,
            format!("[collect]\nrelays = {relays}\n[resources]\nmemory = \"8GB\"\n"),
        )
        .unwrap();
        path
    };
    let discovered = file("discovered", "\"discovered\"");
    let listed = file("listed", "[\"wss://down.example.net\"]");
    let document = |name: &str| -> Value {
        let doc = stdout(&with_file(&discovered, &["status", name, "--json"], &env));
        let schema = stdout(&bigbrotr(
            &["schema", "json", &format!("status.{name}")],
            &[],
        ));
        let doc: Value = serde_json::from_str(&doc).unwrap();
        let schema: Value = serde_json::from_str(&schema).unwrap();
        let mut errors = Vec::new();
        common::schema::validate(&schema, &schema, &doc, "$", &mut errors);
        assert!(errors.is_empty(), "{name}: {errors:#?}\n{doc:#}");
        doc
    };
    let doc = document("relays");
    let revisit: Vec<&Value> = doc["revisit"].as_array().unwrap().iter().collect();
    let urls: Vec<&Value> = revisit.iter().map(|r| &r["relay"]).collect();
    assert_eq!(urls, ["wss://small.example.net", "wss://over.example.net"]);
    let reasons: Vec<&Value> = revisit.iter().map(|r| &r["reason"]).collect();
    assert_eq!(reasons, [&json!("address_cap"), &Value::Null]);
    assert_eq!(doc["paused"].as_array().unwrap().len(), 1);
    assert_eq!(
        doc["paused"][0]["relays"],
        json!([
            "wss://paused.example.net",
            "wss://paused.example.net/revisit",
            "wss://paused.example.net/backoff",
            "wss://paused.example.net/late"
        ])
    );
    assert_eq!(doc["paused"][0]["host"], "paused.example.net");
    assert_eq!(doc["paused"][0]["reasons"], json!(["429"]));
    assert_eq!(doc["backoff"].as_array().unwrap().len(), 1);
    assert_eq!(doc["backoff"][0]["attempts"], 4);
    let text = stdout(&with_file(&discovered, &["status", "relays"], &env));
    for line in [
        "not live\twss://small.example.net\tover the limit of live relays at one address\n",
        "waiting\tpaused.example.net\twaits (rate limit)\t429\tends in ",
        "backoff\twss://down.example.net\ttime\\u{001b}[31mout\\u{202e}\t4 attempts failed\t",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }
    assert!(!text.contains("wss://relay.example.org"), "{text}");
    assert!(!text.contains(".onion"), "{text}");
    let tor = file("tor", "\"discovered\"\nnetworks = [\"clearnet\", \"tor\"]");
    let text = stdout(&with_file(&tor, &["status", "relays"], &env));
    assert!(text.contains(&format!("\nbackoff\t{onion}\t")), "{text}");

    let text = stdout(&with_file(&listed, &["status", "relays"], &env));
    assert!(
        text.contains("\nbackoff\twss://down.example.net\t"),
        "{text}"
    );
    for none in ["\nnot live\t", "\nwaiting\t", "\nspent\t"] {
        assert!(!text.contains(none), "{none}: {text}");
    }

    let doc = document("backup");
    assert_eq!(doc["target"], "s3");
    assert_eq!(doc["last_ok"], "2027-05-12T0140Z");
    assert_eq!(
        (&doc["run"]["state"], &doc["run"]["error"]),
        (&json!("failed"), &json!("no room at the target"))
    );
    assert_eq!(doc["fix"], json!(["bigbrotr backup run"]));
    let text = stdout(&bigbrotr(&["status", "backup"], &env));
    assert!(text.contains("\nerror\tno room at the target\n"), "{text}");
    // While a run holds the job lock another one would only wait for it, so the way forward is not to start one.
    job::start(pg, job::BACKUP, &run, now).await.unwrap();
    let doc = document("backup");
    assert_eq!(doc["running"]["command"], "backup run");
    assert_eq!(
        (&doc["run"]["state"], &doc["fix"]),
        (&json!("failed"), &json!([]))
    );
    for path in [&discovered, &listed] {
        std::fs::remove_file(path).unwrap();
    }
}

// status::spent_budget_is_named. Property: a relay whose live socket waits for a new connection stands in `status relays`
// in a group of its own, with what it waits for and when that ends: the time that the shared budget of the relay gives,
// 5 min after its 12 connections went. Source of truth: docs/spec/collect.md#limits (12, one back each 5 min) and
// docs/spec/cli.md#status (the table "Parts"); the twelve connections counted here as another role counts them. What
// `relay show`, `relay check` and the first screen say of it: the screens `relay/show-spent` and `status/unknown`, and
// `cli_in_budget`.
#[tokio::test]
async fn spent_budget_is_named() {
    let db = TempDb::postgres_only().await;
    let now = SystemTime::now();
    rows(&db, now, ms(now)).await;
    let (pg, url) = (db.postgres(), db.postgres_url());
    let coordination = Coordination::connect(&url).await.unwrap();
    let name = canonical("wss://spent.example.net").unwrap();
    let relay = db.store().relay_id(&name, "operator").await.unwrap();
    for _ in 0..12 {
        coordination.count_connection(relay, now).await.unwrap();
    }
    let (row, _) = coordination.url_host(&name, now).await.unwrap().unwrap();
    let next = RELAY_CONNS.room_at(row.conns_full, now, 0).unwrap_err();
    assert_eq!(next, now + Duration::from_secs(300));
    let id = i32::try_from(relay.0).unwrap();
    let tick = Tick {
        socket: Socket::Spent,
        next_attempt: Some(next),
        ..Tick::new(id)
    };
    relay_status::upsert_changed(pg, now, &[tick])
        .await
        .unwrap();
    let path = format!("{}/{}-spent.toml", env!("CARGO_TARGET_TMPDIR"), db.name());
    let file = "[collect]\nrelays = \"discovered\"\n[resources]\nmemory = \"8GB\"\n";
    std::fs::write(&path, file).unwrap();
    let env = [("BIGBROTR_POSTGRES_URL", url.as_str())];
    let doc = stdout(&with_file(&path, &["status", "relays", "--json"], &env));
    let doc: Value = serde_json::from_str(&doc).unwrap();
    let want = json!([{ "relay": name.as_str(), "relay_id": id, "next_attempt_ms": ms(next) }]);
    assert_eq!(doc["spent"], want, "{doc}");
    assert_eq!(doc["backoff"], json!([]), "{doc}");
    let text = stdout(&with_file(&path, &["status", "relays"], &env));
    let line = "\nspent\twss://spent.example.net\tthe shared budget of new connections is spent\tnext attempt in ";
    assert!(text.contains(line), "{text}");
    std::fs::remove_file(&path).unwrap();
}

// Property: with a file in which every kind is `skip`, a missing `governor` row names maintain, which writes it. With the
// row, `status` answers with no collect and the verdict `ok`, and `status backup` and `status relays` answer too; the rows that a collect of an earlier file left (a relay in
// the revisit, one in backoff) are no work of now, and a paused host stays. Each document is valid under its schema.
// Source of truth: docs/spec/cli.md#status ("Where every kind of the file is `skip`"), docs/spec/flow.md#governor, and
// the rows written here.
#[tokio::test]
async fn an_installation_with_no_collect() {
    let db = TempDb::postgres_only().await;
    a_day_old(&db).await;
    let now = SystemTime::now();
    let (pg, url) = (db.postgres(), db.postgres_url());
    let env = [("BIGBROTR_POSTGRES_URL", url.as_str())];
    let path = format!("{}/{}-monitor.toml", env!("CARGO_TARGET_TMPDIR"), db.name());
    let file = "[collect]\nrelays = \"discovered\"\ndefault = \"skip\"\n[collect.kinds]\nencrypted = \"skip\"\n\
                [resources]\nmemory = \"8GB\"\n";
    std::fs::write(&path, file).unwrap();
    let run = |args: &[&str]| with_file(&path, args, &env);
    let refused = |args: &[&str]| -> Value {
        let out = run(&[args, &["--json"]].concat());
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["type"], "/docs/problems#no-status");
        doc
    };
    for part in [
        &["status"][..],
        &["status", "backup"],
        &["status", "relays"],
    ] {
        let doc = refused(part);
        assert_eq!(doc["title"], "maintain has written no status row yet");
        let fix = [Service::Maintain.start(), Service::Maintain.log()];
        assert_eq!(doc["fix"], json!(fix));
    }

    let mut ticks = Vec::new();
    for (url, socket) in [
        ("wss://small.example.net", Socket::Revisit),
        ("wss://down.example.net", Socket::Backoff),
        ("wss://paused.example.net", Socket::Refused),
    ] {
        let url = canonical(url).unwrap();
        let id = db.store().relay_id(&url, "operator").await.unwrap().0;
        ticks.push(Tick {
            socket,
            ..Tick::new(i32::try_from(id).unwrap())
        });
    }
    relay_status::upsert_changed(pg, now, &ticks).await.unwrap();
    let sql = "SELECT host FROM relay WHERE id = $1";
    let host = pg.query_one(sql, &[&ticks[2].relay]).await.unwrap().get(0);
    let end = now + Duration::from_secs(7_200);
    relay_status::pause_host(pg, host, now, end, 60)
        .await
        .unwrap();
    row::upsert(pg, &unread_row(now, None)).await.unwrap();
    other_roles(&db, now, [("RefusedHigh", 23), ("DiskLow", 25)]).await;
    pg.execute("DELETE FROM alert_state WHERE alert = 'BackupLate'", &[])
        .await
        .unwrap();
    let document = |args: &[&str], name: &str| -> Value {
        let doc = stdout(&run(&[args, &["--json"]].concat()));
        let schema = stdout(&bigbrotr(&["schema", "json", name], &[]));
        let doc: Value = serde_json::from_str(&doc).unwrap();
        let schema: Value = serde_json::from_str(&schema).unwrap();
        let mut errors = Vec::new();
        common::schema::validate(&schema, &schema, &doc, "$", &mut errors);
        assert!(errors.is_empty(), "{name}: {errors:#?}\n{doc:#}");
        doc
    };
    // Nothing of an installation waits for a collect that its file does not run, also not in its first moments.
    for ago in ["0 seconds", "1 day"] {
        made(&db, ago).await;
        let doc = document(&["status"], "status");
        assert_eq!(
            (&doc["verdict"]["state"], &doc["collects"]),
            (&json!("ok"), &json!(false)),
            "{ago}: {doc:#}"
        );
        assert_eq!(doc["roles"]["collect"], Value::Null);
    }
    assert_eq!(
        document(&["status", "backup"], "status.backup")["target"],
        "s3"
    );
    let doc = document(&["status", "relays"], "status.relays");
    for group in ["revisit", "spent", "backoff"] {
        assert_eq!(doc[group], json!([]), "{group}");
    }
    assert_eq!(doc["paused"][0]["host"], "paused.example.net");
    let text = stdout(&run(&["status", "relays"]));
    let head = "answer\tCollect does not run: the file names no relay, or stores no kind. Nothing to do.\n\
                waiting\tpaused.example.net\t";
    assert!(text.starts_with(head), "{text}");
    let text = stdout(&run(&["status"]));
    assert!(!text.contains("collect\t"), "{text}");
    std::fs::remove_file(&path).unwrap();
}

// Property: with `relays = []` an installation that only imports has the verdict `ok` before and after its first import,
// in the first moments of the installation as a day later, and `status` shows the last one with what it stored and the
// number of the stored events, and that no census is to run; the same rows under a file that names a relay are a
// collect that comes, and a day later one that is down. Source of truth: docs/spec/cli.md#status,
// docs/spec/flow.md#who-watches, docs/spec/config.md#which-relays, and the 500 events and 1 line that is no event in
// the file made here.
#[tokio::test]
async fn installation_that_only_imports() {
    let db = TempDb::with_views().await;
    let now = SystemTime::now();
    let (ch, pg) = (common::role::clickhouse_admin_url(&db), db.postgres_url());
    row::upsert(db.postgres(), &unread_row(now, None))
        .await
        .unwrap();
    other_roles(&db, now, [("RefusedHigh", 23), ("DiskLow", 25)]).await;
    db.postgres()
        .execute("DELETE FROM alert_state WHERE alert = 'BackupLate'", &[])
        .await
        .unwrap();
    let home = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("only_imports_{}", db.name()));
    std::fs::create_dir_all(&home).unwrap();
    let file = |name: &str, relays: &str| {
        let path = home.join(name);
        let text = format!(
            "[collect]\nrelays = [{relays}]\n[resources]\nmemory = \"8GB\"\ndisk_free_min = \"1GB\"\n"
        );
        std::fs::write(&path, text).unwrap();
        path.to_str().unwrap().to_owned()
    };
    let (none, one) = (
        file("none.toml", ""),
        file("one.toml", "\"wss://relay.example.com\""),
    );
    let run = |config: &str, args: &[&str]| {
        let env = [
            ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
            ("BIGBROTR_POSTGRES_URL", pg.as_str()),
        ];
        command(config, args, &env)
            .current_dir(&home)
            .output()
            .unwrap()
    };
    let document = |config: &str| -> Value {
        let doc: Value =
            serde_json::from_str(&stdout(&run(config, &["status", "--json"]))).unwrap();
        let schema = stdout(&bigbrotr(&["schema", "json", "status"], &[]));
        let schema: Value = serde_json::from_str(&schema).unwrap();
        let mut errors = Vec::new();
        common::schema::validate(&schema, &schema, &doc, "$", &mut errors);
        assert!(errors.is_empty(), "{errors:#?}\n{doc:#}");
        doc
    };
    let first = document(&none);
    assert_eq!(first["verdict"]["state"], "ok", "{first:#}");
    assert_eq!(
        (&first["collects"], &first["imported"]),
        (&json!(false), &Value::Null)
    );

    let mut lines: Vec<String> = common::role::recent(500)
        .iter()
        .map(|e| String::from_utf8(e.to_json()).unwrap())
        .collect();
    lines.push("no event".to_owned());
    std::fs::write(home.join("mine.jsonl"), lines.join("\n")).unwrap();
    let out = run(&none, &["import", "mine.jsonl", "--source", "mine"]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");

    let doc = document(&none);
    assert_eq!(doc["verdict"]["state"], "ok", "{doc:#}");
    let i = &doc["imported"];
    assert_eq!(
        (&i["import_id"], &i["source"], &i["events"], &i["ok"]),
        (&json!(1), &json!("jsonl:mine"), &json!(500), &json!(false)),
        "{i:#}"
    );
    assert!(i["ended_ms"].as_i64() >= i["started_ms"].as_i64(), "{i:#}");
    let text = stdout(&run(&none, &["status"]));
    assert!(
        text.contains(
            "\nimport\trun 1 of jsonl:mine\t500 new events\trows were left out warning:\t"
        ),
        "{text}"
    );
    assert!(text.contains("\nstored\t500 events\t"), "{text}");
    for word in ["\ncollect\t", "\ncensus\t", "nothing yet", "first start"] {
        assert!(!text.contains(word), "{word}: {text}");
    }
    // nothing is there to measure or to send, so no census is to run, and none is said to be on its way
    assert_eq!(
        (&doc["runs_census"], &doc["roles"]["census"], &doc["stored"]),
        (&json!(false), &Value::Null, &json!(500))
    );
    let text = stdout(&run(&none, &["status", "census"]));
    let says =
        "answer\tThe census has nothing to do here: the file names no relay. Nothing to do.\n";
    assert!(text.starts_with(says), "{text}");
    assert!(!text.contains(" yet"), "{text}");
    // An author whose removal has not ended: the status says so, and never who it is.
    assert_eq!(doc["prune"], Value::Null);
    let removed = |state: &str, version: i64| {
        let key = "ab".repeat(32);
        format!(
            "INSERT INTO prune_log VALUES (1, fromUnixTimestamp64Milli({0}), 'author', '\"{key}\"', ['events'], \
             '{state}', 3, 0, fromUnixTimestamp64Milli({0} + {version}))",
            ms(SystemTime::now()) - 180_000
        )
    };
    db.clickhouse()
        .query(&removed("running", 1))
        .execute()
        .await
        .unwrap();
    let doc = document(&none);
    assert_eq!(doc["prune"]["what"], "author", "{doc:#}");
    assert!(!doc.to_string().contains("abab"), "{doc:#}");
    let text = stdout(&run(&none, &["status"]));
    let says = "\nprune\tauthor\tnot ended, started 3 min ago warning:\tan answer can still hold what it removes\t";
    assert!(text.contains(says) && !text.contains("abab"), "{text}");
    db.clickhouse()
        .query(&removed("done", 2))
        .execute()
        .await
        .unwrap();
    assert_eq!(document(&none)["prune"], Value::Null);
    made(&db, "0 seconds").await;
    assert_eq!(document(&none)["verdict"]["state"], "ok");
    assert_eq!(document(&one)["verdict"]["state"], "starting");
    a_day_old(&db).await;
    assert_eq!(document(&none)["verdict"]["state"], "ok");
    let doc = document(&one);
    assert_eq!(
        (&doc["verdict"]["state"], &doc["verdict"]["reason"]),
        (&json!("fail"), &json!("RoleDown")),
        "{doc:#}"
    );
    std::fs::remove_dir_all(&home).unwrap();
}

// Property: each part of `status` prints its own document, `bigbrotr.status.<part>/1`, valid under the schema that
// `schema json status.<part>` prints, and `status` prints the values of the same rows as the parts: the governor and
// the free space of the first screen are those of `status collect`, `status history` and `status disk`. Source of
// truth: docs/spec/cli.md#status ("each part prints its own document") and the rows written here.
#[tokio::test]
async fn parts_print_their_documents() {
    let db = TempDb::with_views().await;
    let now = SystemTime::now();
    rows(&db, now, ms(now)).await;
    let pg = db.postgres_url();
    let ch = common::role::clickhouse_admin_url(&db);
    let env = [
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
    ];
    let part = |args: &[&str]| -> Value {
        let doc: Value =
            serde_json::from_str(&stdout(&bigbrotr(&[args, &["--json"]].concat(), &env))).unwrap();
        let name = format!("status.{}", args[1]);
        assert_eq!(doc["format"], format!("bigbrotr.{name}/1"));
        let schema = bigbrotr(&["schema", "json", &name], &[]);
        let schema: Value = serde_json::from_str(&stdout(&schema)).unwrap();
        let mut errors = Vec::new();
        common::schema::validate(&schema, &schema, &doc, "$", &mut errors);
        assert!(errors.is_empty(), "{name}: {errors:#?}\n{doc:#}");
        doc
    };
    let collect = part(&["status", "collect"]);
    assert_eq!(collect["collect"]["relays"]["live"], 18);
    assert_eq!(collect["collect"]["governor"]["wanted"], 1204);
    assert_eq!(collect["collect"]["bottleneck"], "hosts");
    let history = part(&["status", "history"]);
    assert_eq!(
        (&history["wanted"], &history["parts_max"]),
        (&json!(1204), &json!(7))
    );
    assert_eq!(history["disk_free_bytes"], 212_118_002_176u64);
    let disk = part(&["status", "disk"]);
    assert_eq!(disk["free_bytes"], 212_118_002_176u64);
    assert_eq!(disk["used_bytes"], 312_004_118u64);
    assert_eq!(disk["disk_free_min"]["setting"], "auto");
    let census = part(&["status", "census"]);
    assert_eq!(
        (&census["ok"], &census["round"]),
        (&json!(false), &Value::Null)
    );
}

// Property: `status` answers without ClickHouse: with its address at a closed port, or not set, every variant
// exits 0 and prints the last state of a collect that died (stale); only `status census`,
// whose counts are in ClickHouse, exits 1 with `store-unavailable`. It runs in a
// read-only session (`default_transaction_read_only`), so it writes nothing, and the rows are as written after it.
// Source of truth: docs/spec/cli.md#status ("it works when ClickHouse is down") and docs/spec/flow.md#status ("shows
// the last state when collect is stopped").
#[tokio::test]
async fn works_without_clickhouse() {
    let db = TempDb::postgres_only().await;
    let now = SystemTime::now();
    let stopped = ms(now) - 600_000;
    rows(&db, now - Duration::from_secs(300), stopped).await;
    other_roles(&db, now, [("RefusedHigh", 23), ("DiskLow", 25)]).await;
    let before = db
        .postgres()
        .query_one("SELECT stages::text, at FROM governor", &[])
        .await
        .unwrap();
    let read_only = format!(
        "{}&options=-c%20default_transaction_read_only%3Don",
        db.postgres_url()
    );
    let closed = format!("http://bigbrotr:bigbrotr@127.0.0.1:{}", closed_port());
    for env in [
        vec![("BIGBROTR_POSTGRES_URL", read_only.as_str())],
        vec![
            ("BIGBROTR_POSTGRES_URL", read_only.as_str()),
            ("BIGBROTR_CLICKHOUSE_URL", closed.as_str()),
        ],
    ] {
        let text = stdout(&bigbrotr(&["status"], &env));
        assert!(text.contains("\ncollect\tstale\t"), "{text}");
        // Each line of the table but those of a condition: no cap, no memory at its limit, no migration.
        for line in [
            "setup", "bigbrotr", "census", "maintain", "stored", "history", "disk", "backup",
            "alerts", "notify",
        ] {
            let head = |l: &str| l.split(['\t', ' ']).next() == Some(line);
            assert!(text.lines().any(head), "{line}: {text}");
        }
        // 18 live, 1 connecting, 1 in backoff.
        assert!(text.contains("\t18 of 20 relays answer\t"), "{text}");
        assert!(
            text.contains("\nhistory\t0 of 20 relays done, 7 begun\tabout 3 days left\n"),
            "{text}"
        );
        let json: Value =
            serde_json::from_str(&stdout(&bigbrotr(&["status", "--json"], &env))).unwrap();
        assert_eq!(json["roles"]["collect"]["state"], "stale");
        assert_eq!(json["roles"]["collect"]["since_ms"], stopped - 600_000);
        for (part, first) in [
            ("collect", "collect\tstale\t"),
            ("history", "history\t0 of 20 relays done, 7 begun"),
            ("disk", "disk\t212 GB free of 500 GB"),
        ] {
            let text = stdout(&bigbrotr(&["status", part], &env));
            assert!(text.contains(&format!("\n{first}")), "{part}: {text}");
            let down = "verdict\tfail\tRoleDown: collect status row ";
            assert!(text.starts_with(down), "{part}: {text}");
            assert!(text.contains("\nanswer\t"), "{part}: {text}");
            assert!(
                text.contains("\nfix\tdocker compose up -d --no-recreate collect\n"),
                "{part}: {text}"
            );
        }
    }
    // The counts of the census checks are in ClickHouse: that part alone says that the engine does not answer.
    let env = [
        ("BIGBROTR_POSTGRES_URL", read_only.as_str()),
        ("BIGBROTR_CLICKHOUSE_URL", closed.as_str()),
    ];
    let (code, kind, _) = problem(&["status", "census"], &env);
    assert_eq!(
        (code, kind.as_str()),
        (Some(1), "/docs/problems#store-unavailable")
    );
    let after = db
        .postgres()
        .query_one("SELECT stages::text, at FROM governor", &[])
        .await
        .unwrap();
    assert_eq!(
        (before.get::<_, String>(0), before.get::<_, SystemTime>(1)),
        (after.get::<_, String>(0), after.get::<_, SystemTime>(1))
    );
}

/// The tables of `db` are a day old: a role that has written nothing does not start for the first time.
async fn a_day_old(db: &TempDb) {
    made(db, "1 day").await;
}

/// The tables of `db` were made `ago`.
async fn made(db: &TempDb, ago: &str) {
    let sql = format!("UPDATE schema_migrations SET applied = now() - interval '{ago}'");
    db.postgres().batch_execute(&sql).await.unwrap();
}

/// The exit code, the problem type and the document of `args` with `--json`.
fn problem(args: &[&str], env: &[(&str, &str)]) -> (Option<i32>, String, Value) {
    let mut all = args.to_vec();
    all.push("--json");
    let out = bigbrotr(&all, env);
    let doc: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{args:?}: {e}: {}", String::from_utf8_lossy(&out.stderr)));
    (
        out.status.code(),
        doc["type"].as_str().unwrap_or("").to_owned(),
        doc,
    )
}

// Property: when the rows cannot answer, `status` prints a problem and no state: no governor row yet (exit 1), a part
// of collect that no collect writes (exit 1, its cause named), a PostgreSQL that answers and refuses the connection
// (exit 1), no PostgreSQL address (exit 2). Source of truth: docs/spec/cli.md#exit-codes and the types of
// docs/spec/api.md#problems.
#[tokio::test]
async fn problems_when_rows_cannot_answer() {
    let db = TempDb::postgres_only().await;
    a_day_old(&db).await;
    let pg = db.postgres_url();
    let env = [("BIGBROTR_POSTGRES_URL", pg.as_str())];
    let (code, kind, _) = problem(&["status"], &env);
    assert_eq!((code, kind.as_str()), (Some(1), "/docs/problems#no-status"));

    let mut bad = part(0);
    bad["relays"]["history_done"] = json!("twenty");
    let g = Governor {
        at: SystemTime::now(),
        credit: 0,
        cap: 1,
        live: Live::Reading,
        bulk: Bulk::MayStart,
        guard: Guard::None,
        p: None,
        m: None,
        l: None,
        delayed: 0,
        rejected: 0,
        disk_free: 0,
        wanted: 0,
        reason: "start".to_owned(),
        stages: json!({ "collect": bad }),
    };
    row::upsert(db.postgres(), &g).await.unwrap();
    let (code, kind, doc) = problem(&["status"], &env);
    assert_eq!(
        (code, kind.as_str()),
        (Some(1), "/docs/problems#status-row")
    );
    assert!(
        doc["detail"]
            .as_str()
            .unwrap()
            .contains("stages.collect: invalid type: string \"twenty\""),
        "{doc}"
    );

    db.allow_connections(false).await;
    let (code, kind, _) = problem(&["status"], &env);
    assert_eq!(
        (code, kind.as_str()),
        (Some(1), "/docs/problems#store-refused")
    );
    db.allow_connections(true).await;
    let (code, kind, _) = problem(&["status"], &[]);
    assert_eq!(
        (code, kind.as_str()),
        (Some(2), "/docs/problems#engine-url")
    );
}

// status::no_engine_address_text. Property: with no address of an engine a command exits 2 and says that it needs a
// running installation, and the command to run there; no text says how to set a variable. Source of truth: the text of
// docs/spec/cli.md#errors, written here.
#[test]
fn no_engine_address_text() {
    let out = bigbrotr(&["status"], &[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "error: this command needs a running installation\nBIGBROTR_POSTGRES_URL is not set; ./bigbrotr sets it\nways forward:\n    \
         in the install folder: ./bigbrotr status\n"
    );
    let pg = closed_postgres();
    let out = bigbrotr(&["event", "17"], &[("BIGBROTR_POSTGRES_URL", &pg)]);
    let text = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(2), "{text}");
}

// status::slow_is_not_down. Property: while a write of `relay_status` is held for longer than 30 s, a collect that
// lives goes on with its heartbeat: every reading of `status` is `running`, with no reason in the verdict. While PostgreSQL holds every write
// of collect, the verdict is never `RoleDown`: after 30 s it is `RoleLate`, with the stage that holds collect, and
// collect is `late`; when the writes go on, it goes away by itself. With collect killed, the first reading of a last
// tick older than 30 s is `RoleDown` with the command that starts it. No reading in all of this is `ok`: no maintain
// runs. Source of truth: docs/spec/flow.md#late-role; the locks taken here on the tables that collect writes, and the
// signal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_is_not_down() {
    let db = TempDb::with_views().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let collect = Collect::start(&db, &urls(&net));
    let pg = db.postgres_url();
    // The status document, with the age of the last tick, the state of collect, and the reason and the value of the
    // verdict.
    let read = || {
        let out = bigbrotr(&["status", "--json"], &[("BIGBROTR_POSTGRES_URL", &pg)]);
        let doc: Value = serde_json::from_str(&stdout(&out)).unwrap();
        assert_ne!(doc["verdict"]["state"], "ok", "{doc}");
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let c = &doc["roles"]["collect"];
        let (age, state) = (c["heartbeat_age_s"].as_u64().unwrap(), text(&c["state"]));
        let (reason, value) = (
            text(&doc["verdict"]["reason"]),
            text(&doc["verdict"]["value"]),
        );
        (age, state, reason, value, doc)
    };
    live_open(&db, &collect, 1).await;
    for role in [Role::Census, Role::Maintain] {
        let c = Coordination::connect(&pg).await.unwrap();
        c.upsert_role_status(&RoleStatus {
            role,
            at: SystemTime::now(),
            state: State::Stopped,
            since: SystemTime::now(),
            fields: serde_json::Map::new(),
        })
        .await
        .unwrap();
    }

    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE relay_status IN EXCLUSIVE MODE")
        .await
        .unwrap();
    let sql = "SELECT at > now() + interval '31 s' FROM governor";
    wait_until("ticks for 31 s beside the held rows", &collect, || async {
        let (_, state, reason, _, doc) = read();
        assert_eq!((state.as_str(), reason.as_str()), ("running", ""), "{doc}");
        // `now()` of the transaction is the time of its start.
        db.postgres().query_one(sql, &[]).await.unwrap().get(0)
    })
    .await;
    db.postgres().batch_execute("ROLLBACK").await.unwrap();

    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE governor, batch IN EXCLUSIVE MODE")
        .await
        .unwrap();
    net.publish(0, recent(1)[0].clone());
    wait_until("a stall of every write", &collect, || async {
        let (age, state, reason, value, doc) = read();
        // The age is in whole seconds: 30 is on either side of the bound.
        if age <= 30 {
            let well = (state.as_str(), reason.as_str()) == ("running", "");
            assert!(well || age == 30, "{doc}");
            return false;
        }
        assert_eq!(
            (state.as_str(), reason.as_str()),
            ("late", "RoleLate"),
            "{doc}"
        );
        assert_eq!(doc["verdict"]["state"], "warn");
        let held = doc["roles"]["collect"]["held_by"] == "chain";
        assert_eq!(held, value.ends_with(": a write takes long"), "{doc}");
        held
    })
    .await;
    db.postgres().batch_execute("ROLLBACK").await.unwrap();
    wait_until("collect ticks again", &collect, || async {
        let (_, state, reason, _, _) = read();
        reason.is_empty() && state == "running"
    })
    .await;

    collect.kill();
    let first = Instant::now();
    loop {
        let (age, state, reason, value, doc) = read();
        if age > 30 {
            assert_eq!(
                (state.as_str(), reason.as_str()),
                ("stale", "RoleDown"),
                "{doc}"
            );
            assert!(value.starts_with("collect status row "), "{doc}");
            assert_eq!(doc["verdict"]["state"], "fail");
            assert_eq!(
                doc["verdict"]["fix"][0],
                "docker compose up -d --no-recreate collect"
            );
            break;
        }
        assert!(reason.is_empty() || age == 30, "{doc}");
        assert!(first.elapsed() < DEADLINE, "{doc}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

// health::late_is_ready. Property: a collect whose writes stand still is ready: with the acknowledgement of every epoch
// held, the lag of live grows past the 30 s of a last look, and `health collect` answers 0 at each reading, because the
// ticks go on and both engines answer. With the process gone it answers 1. Source of truth: docs/spec/deploy.md#ready
// ("Ready asks for no work"); the lock taken here on the table of the acknowledgements; the lag that `status` prints.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn late_is_ready() {
    let db = TempDb::with_views().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let collect = Collect::start(&db, &urls(&net));
    let at = listening(&collect).await;
    live_open(&db, &collect, 1).await;
    let ready = (Some(0), String::new());
    wait_until("collect is ready", &collect, || async {
        health("collect", at) == ready
    })
    .await;

    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE batch IN EXCLUSIVE MODE")
        .await
        .unwrap();
    net.publish(0, recent(1)[0].clone());
    let pg = db.postgres_url();
    wait_until("live is 40 s behind", &collect, || async {
        assert_eq!(health("collect", at), ready);
        let out = bigbrotr(&["status", "--json"], &[("BIGBROTR_POSTGRES_URL", &pg)]);
        let doc: Value = serde_json::from_str(&stdout(&out)).unwrap();
        doc["lag"]["live_p95_s"].as_f64().is_some_and(|s| s > 40.0)
    })
    .await;
    db.postgres().batch_execute("ROLLBACK").await.unwrap();
    collect.kill();
    assert_eq!(health("collect", at), no_role_at("collect", at));
}

// Property: a collect whose ticks are older than 30 s is `stale`, the verdict fails with `RoleDown`, and the command that
// starts it stands once, under the verdict; the mark of the start repair (`collect_stop`) changes nothing,
// because it stays while each start after a clean stop fails (a wrong file, another schema). Source of truth: docs/spec/flow.md#status ("older
// than 3 ticks (30 s) is stale") and docs/spec/code.md#errors ("the alert fires", for a fatal error at start).
#[tokio::test]
async fn a_collect_that_does_not_come_back() {
    let db = TempDb::postgres_only().await;
    let now = SystemTime::now();
    rows(&db, now, ms(now) - 600_000).await;
    other_roles(&db, now, [("RefusedHigh", 23), ("DiskLow", 25)]).await;
    let pg = db.postgres_url();
    let env = [("BIGBROTR_POSTGRES_URL", pg.as_str())];
    for clean in [false, true] {
        collect_stop::write(db.postgres(), clean).await.unwrap();
        let doc: Value =
            serde_json::from_str(&stdout(&bigbrotr(&["status", "--json"], &env))).unwrap();
        assert_valid(&doc);
        assert_eq!(doc["roles"]["collect"]["state"], "stale", "clean {clean}");
        assert_eq!(doc["verdict"]["state"], "fail", "clean {clean}");
        assert_eq!(doc["verdict"]["reason"], "RoleDown", "clean {clean}");
        let text = stdout(&bigbrotr(&["status"], &env));
        assert!(text.starts_with("verdict\tfail\tRoleDown"), "{text}");
        let fix = "\nfix\tdocker compose up -d --no-recreate collect\n";
        assert_eq!(text.matches(fix).count(), 1, "{text}");
    }
}

// Property: `--watch --json` prints one document per reading, one on a line, until its end; a reading that fails after
// one that did not prints its problem, and the next one is tried: no engine for a while does not end the watch. Before
// the first document a problem ends the command with its exit code. Source of truth: docs/spec/cli.md#status
// ("`--watch`") and #json-contract. No time is measured: each step waits for the line that it expects.
#[tokio::test]
async fn watch_goes_on() {
    let db = TempDb::postgres_only().await;
    a_day_old(&db).await;
    let pg = db.postgres_url();
    let env = [("BIGBROTR_POSTGRES_URL", pg.as_str())];
    let (code, kind, _) = problem(&["status", "--watch"], &env);
    assert_eq!((code, kind.as_str()), (Some(1), "/docs/problems#no-status"));

    let now = SystemTime::now();
    rows(&db, now, ms(now)).await;
    let mut watch = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["-c", &example(), "status", "disk", "--watch", "--json"])
        .env_remove("BIGBROTR_CLICKHOUSE_URL")
        .env("BIGBROTR_POSTGRES_URL", &pg)
        .env("BIGBROTR_SEEDS", common::seeds(3_000_000))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(watch.stdout.take().unwrap()).lines();
    let mut format = || -> String {
        let doc: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        doc["format"].as_str().unwrap().to_owned()
    };
    let (disk, problem) = ("bigbrotr.status.disk/1", "bigbrotr.problem/1");
    assert_eq!((format(), format()), (disk.to_owned(), disk.to_owned()));
    db.allow_connections(false).await;
    while format() != problem {}
    db.allow_connections(true).await;
    while format() != disk {}
    watch.kill().unwrap();
    watch.wait().unwrap();
}

/// `status disk --watch` with `more` on `db`, with collect at its tick.
fn watched(more: &[&str], db: &TempDb) -> Command {
    let args = [&["status", "disk", "--watch"], more].concat();
    command(
        &example(),
        &args,
        &[("BIGBROTR_POSTGRES_URL", &db.postgres_url())],
    )
}

/// Locks the table that every reading of `watched` reads, and waits until a reading waits for it.
async fn hold_a_reading(db: &TempDb) {
    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE governor IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let waits = "SELECT EXISTS (SELECT FROM pg_locks l JOIN pg_class c ON c.oid = l.relation \
                 WHERE c.relname = 'governor' AND NOT l.granted \
                   AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database()))";
    let first = Instant::now();
    while !db
        .postgres()
        .query_one(waits, &[])
        .await
        .unwrap()
        .get::<_, bool>(0)
    {
        assert!(first.elapsed() < DEADLINE, "no reading waits for the lock");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Every environment variable that `command` sets.
fn set_as(script: &mut Command, command: &Command) {
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => script.env(name, value),
            None => script.env_remove(name),
        };
    }
}

// status::watch_ends_on_ctrl_c. Property: Ctrl-C ends `status --watch` with exit 130, in the wait between two readings
// and in the middle of a reading that PostgreSQL holds, with stdout a pipe (SIGINT) and on a pseudo-terminal (the key).
// Source of truth: docs/spec/cli.md#status ("until Ctrl-C (exit 130)") and #exit-codes; the lock that this test holds.
#[tokio::test]
async fn watch_ends_on_ctrl_c() {
    let db = TempDb::postgres_only().await;
    let now = SystemTime::now();
    rows(&db, now, ms(now)).await;
    for reads in [false, true] {
        let mut watch = watched(&["--json"], &db)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(watch.stdout.take().unwrap()).lines();
        let doc: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(doc["format"], "bigbrotr.status.disk/1", "{doc}");
        if reads {
            hold_a_reading(&db).await;
        }
        let pid = watch.id().to_string();
        let sent = Command::new("kill").args(["-INT", &pid]).status().unwrap();
        assert!(sent.success());
        assert_eq!(
            watch.wait().unwrap().code(),
            Some(130),
            "in a reading: {reads}"
        );
        db.postgres().batch_execute("ROLLBACK").await.unwrap();

        let of = watched(&[], &db);
        let args: Vec<&str> = of.get_args().map(|a| a.to_str().unwrap()).collect();
        let mut open = common::terminal::Open::new(&args, |script| set_as(script, &of));
        open.until("\n");
        if reads {
            hold_a_reading(&db).await;
        }
        let (code, shown) = open.typed("\x03");
        assert_eq!(code, Some(130), "in a reading: {reads}: {shown}");
        db.postgres().batch_execute("ROLLBACK").await.unwrap();
    }
}

// status::watch_second_frame. Property: on a terminal each reading takes the place of the one before: the bytes between
// two frames go to the first cell and erase the whole display, so the second frame is the screen, and it is what one
// `status disk` prints then, also when it has fewer lines than the first. Source of truth: ECMA-48 (CUP `ESC [ H`, ED
// `ESC [ 2 J`), and the output of the command with no `--watch`.
#[tokio::test]
async fn watch_second_frame() {
    const CLEAR: &str = "\u{1b}[H\u{1b}[2J";
    let db = TempDb::postgres_only().await;
    // An hour ahead, so no frame says how old the row is.
    let at = SystemTime::now() + Duration::from_secs(3_600);
    rows(&db, at, ms(at)).await;
    let calm = row::read(db.postgres()).await.unwrap().unwrap();
    let full = Governor {
        guard: Guard::Collection,
        disk_free: 1,
        ..calm.clone()
    };
    row::upsert(db.postgres(), &full).await.unwrap();
    let of = watched(&[], &db);
    let args: Vec<&str> = of.get_args().map(|a| a.to_str().unwrap()).collect();
    let mut open = common::terminal::Open::new(&args, |script| set_as(script, &of));
    assert_eq!(open.until(CLEAR), CLEAR);
    let first = open.until(CLEAR);
    row::upsert(db.postgres(), &calm).await.unwrap();
    let second = loop {
        let frame = open.until(CLEAR);
        if frame != first {
            break frame;
        }
    };
    assert_eq!(open.typed("\x03").0, Some(130));
    assert!(
        second.lines().count() < first.lines().count(),
        "{first}{second}"
    );
    let frame = second.strip_suffix(CLEAR).unwrap();
    let once: Vec<&str> = args.iter().copied().filter(|a| *a != "--watch").collect();
    let mut alone = common::terminal::Open::new(&once, |script| set_as(script, &of));
    assert_eq!(alone.until(frame), frame);
    assert_eq!(alone.typed("").0, Some(0));
}

// Property: `bigbrotr health` prints nothing and exits 0 on an installation that is ready; on one whose collect is older
// than 30 s it exits 1 with one line on stderr that has the reason, and with no file it exits 2. A build with no seed
// list has the same answer: no estimate decides it. Source of truth: docs/spec/cli.md#short-commands (`health`),
// docs/spec/cli.md#exit-codes, docs/spec/census.md#seeds.
#[tokio::test]
async fn health_of_the_installation() {
    let db = TempDb::with_views().await;
    let pg = db.postgres_url();
    let now = SystemTime::now();
    let health = |config: &str, seeds: &str| {
        let env = [
            ("BIGBROTR_POSTGRES_URL", pg.as_str()),
            ("BIGBROTR_SEEDS", seeds),
        ];
        let out = with_file(config, &["health"], &env);
        let err = String::from_utf8(out.stderr).unwrap();
        (out.status.code(), out.stdout.len(), err)
    };
    let (list, none) = (
        common::seeds(3_000_000).display().to_string(),
        "/nonexistent/seeds.txt",
    );
    rows(&db, now, ms(now)).await;
    other_roles(&db, now, [("DiskLow", 3), ("ClockOffset", 5)]).await;
    for seeds in [list.as_str(), none] {
        assert_eq!(
            health(&example(), seeds),
            (Some(0), 0, String::new()),
            "{seeds}"
        );
    }
    rows(&db, now, ms(now) - 40_000).await;
    let (code, stdout, err) = health(&example(), none);
    assert_eq!(
        (code, stdout, err.lines().count()),
        (Some(1), 0, 1),
        "{err}"
    );
    let line = "the installation is not ready: RoleDown: collect status row ";
    assert!(err.starts_with(line), "{err}");
    let (code, _, err) = health("/nonexistent/bigbrotr.toml", &list);
    assert_eq!(code, Some(2), "{err}");
}

/// A PostgreSQL address that refuses each connection: a command that reads before its check ends with exit 1.
fn closed_postgres() -> String {
    format!(
        "postgres://bigbrotr:bigbrotr@127.0.0.1:{}/bigbrotr",
        closed_port()
    )
}

// Property: a relay URL that breaks the URL rules is the failure `relay-url` of `relay show`, exit 2, before anything
// is read (PostgreSQL is at a closed port); the text, which prints no type, is the title, the detail and the fix of the
// same document. Source of truth: docs/spec/api.md#errors (`relay-url`: 400, exit 2).
#[test]
fn relay_url_type() {
    let pg = closed_postgres();
    let ch = format!("http://bigbrotr:bigbrotr@127.0.0.1:{}", closed_port());
    let env = [
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
    ];
    for url in ["https://x\u{202e}.org", "ws://abc.onion"] {
        let args = ["relay", "show", url];
        let (code, kind, doc) = problem(&args, &env);
        assert_eq!(
            (code, kind.as_str()),
            (Some(2), "/docs/problems#relay-url"),
            "{doc}"
        );

        let text = bigbrotr(&args, &env);
        assert_eq!(text.status.code(), Some(2), "{doc}");
        assert!(text.stdout.is_empty(), "{doc}");
        let stderr = String::from_utf8(text.stderr).unwrap();
        for part in [&doc["title"], &doc["detail"], &doc["fix"][0]] {
            assert!(stderr.contains(part.as_str().unwrap()), "{part}: {stderr}");
        }

        // With no address of an engine the same: nothing was read.
        assert_eq!(problem(&args, &[]).2, doc);
    }
}

// Property: `relay check` and `relay show` give one document and exit code for the same bad relay URL;
// the document names the rule, and neither it nor the text on stderr holds the input. Source of truth: the two `relay`
// commands, and the rules of docs/spec/census.md#url-rules.
#[test]
fn relay_url_same_as_relay_commands() {
    let pg = closed_postgres();
    let ch = format!("http://bigbrotr:bigbrotr@127.0.0.1:{}", closed_port());
    let env = [
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
    ];
    // Each URL holds `zzzz`, which no message has; beside it a word of its rule.
    for (url, rule) in [
        ("https://zzzz.example.org".to_owned(), "scheme"),
        (format!("ws://{}.onion", "z".repeat(55)), "onion"),
        (format!("wss://{}", "z".repeat(9_994)), "longer"),
        (
            "wss://zzzz\u{1b}[31m\u{202e}.example.org".to_owned(),
            "host",
        ),
    ] {
        let run = |command: [&str; 2]| {
            let out = bigbrotr(&[command[0], command[1], &url, "--json"], &env);
            for text in [&out.stdout, &out.stderr] {
                let text = String::from_utf8_lossy(text);
                assert!(!text.contains("zzzz"), "{command:?}: {text}");
            }
            let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
            (out.status.code(), doc)
        };
        let show = run(["relay", "show"]);
        assert_eq!(show.0, Some(2), "{}", show.1);
        assert!(
            show.1["detail"].as_str().unwrap().contains(rule),
            "{}",
            show.1
        );
        assert_eq!(show, run(["relay", "check"]));
    }
}

/// A governor row at `at` that read nothing of the engine (`p`, `m` and `l` NULL) with a history cap of 0, and
/// `collect` as its part.
fn unread_row(at: SystemTime, collect: Option<Value>) -> Governor {
    let mut stages = json!({ "transfer": {},
                             "store": { "tables_bytes": 312_004_118u64, "volume_bytes": 500_000_000_000u64,
                                        "disk_free_min_bytes": 10_000_000_000u64 } });
    if let Some(c) = collect {
        stages["collect"] = c;
    }
    Governor {
        at,
        credit: 0,
        cap: 0,
        live: Live::Reading,
        bulk: Bulk::MayStart,
        guard: Guard::None,
        p: None,
        m: None,
        l: None,
        delayed: 0,
        rejected: 0,
        disk_free: 212_118_002_176,
        wanted: 0,
        reason: "start".to_owned(),
        stages,
    }
}

/// The values that no v0.2 source gives: `null` on every row (docs/spec/api.md#res-status).
const NEVER_READ: &[&str] = &[
    "/setup",
    "/config_hash",
    "/config_applied",
    "/config_fix",
    "/generated_current",
    "/backup",
    "/notify",
    "/heartbeat",
    "/alerts",
    "/warnings",
];

/// Each path of `paths` is a key of `doc` with the value `null`.
fn null_at(doc: &Value, paths: &[&str]) {
    for path in paths {
        let (parent, key) = path.rsplit_once('/').unwrap();
        let object = doc
            .pointer(parent)
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("{path}: no object {parent}: {doc:#}"));
        assert_eq!(object.get(key), Some(&Value::Null), "{path}: {doc:#}");
    }
}

// Property: a value that `status` did not read is a key with `null`, never 0, false, "" or []: on a governor row
// that could not read the engine (`p`, `m`, `l` NULL), with a cap of 0 and no `batch` row, the governor values and
// `lag.chain_s` are null; without `stages.collect` the lags of collect and the memory reading of collect are null too;
// the values with no v0.2 source are null on both; the document is valid under the committed schema, which refuses
// it without one of these keys, and `status history` says "not read" for the same values. A `store` part without
// `tables_bytes`, `volume_bytes` or `disk_free_min_bytes` exits 1 with `status-row` and its title, never
// `disk.used_bytes` 0 nor the thresholds of the file. Source of truth:
// docs/spec/api.md#res-status ("Not read is null"), the `DECISIONS.md` row of "not read", and the title as the binary
// gave it before #1671 (a change with no change of behavior).
#[tokio::test]
async fn not_read_is_null() {
    let now = SystemTime::now();
    let json = |db: &TempDb| -> Value {
        let pg = db.postgres_url();
        let env = [("BIGBROTR_POSTGRES_URL", pg.as_str())];
        let doc: Value =
            serde_json::from_str(&stdout(&bigbrotr(&["status", "--json"], &env))).unwrap();
        assert_valid(&doc);
        doc
    };
    let history = |db: &TempDb| -> String {
        let pg = db.postgres_url();
        stdout(&bigbrotr(
            &["status", "history", "-v"],
            &[("BIGBROTR_POSTGRES_URL", pg.as_str())],
        ))
    };

    let with_part = TempDb::postgres_only().await;
    row::upsert(with_part.postgres(), &unread_row(now, Some(part(ms(now)))))
        .await
        .unwrap();
    let doc = json(&with_part);
    null_at(&doc, NEVER_READ);
    null_at(
        &doc,
        &[
            "/roles/collect/governor/credit_share",
            "/roles/collect/governor/parts_max",
            "/roles/collect/governor/merge_pool_share",
            "/roles/collect/governor/delayed_inserts",
            "/lag/chain_s",
        ],
    );
    assert_eq!(doc["lag"]["live_p95_s"], 1.8);
    assert_eq!(doc["memory"]["collect"]["used_bytes"], 402_653_184u64);
    let text = history(&with_part);
    for input in ["parts", "merges", "writes", "slowed"] {
        let line = text.lines().find(|l| l.starts_with(input)).unwrap();
        assert!(line.contains("\tnot read\t"), "{input}: {text}");
    }

    let no_part = TempDb::postgres_only().await;
    row::upsert(no_part.postgres(), &unread_row(now, None))
        .await
        .unwrap();
    let doc = json(&no_part);
    null_at(&doc, NEVER_READ);
    null_at(
        &doc,
        &[
            "/lag/admit_s",
            "/lag/chain_s",
            "/lag/derived_s",
            "/lag/live_p95_s",
            "/memory/collect/used_bytes",
        ],
    );
    assert!(doc["roles"].get("collect").is_none(), "{doc:#}");
    // The key of a value not read stays: the committed schema refuses a document without it.
    for path in NEVER_READ
        .iter()
        .chain(&["/lag/chain_s", "/memory/collect/used_bytes"])
    {
        let (parent, key) = path.rsplit_once('/').unwrap();
        let mut without = doc.clone();
        let object = if parent.is_empty() {
            without.as_object_mut()
        } else {
            without.pointer_mut(parent).and_then(Value::as_object_mut)
        };
        object.unwrap().remove(key);
        assert!(!schema_errors(&without).is_empty(), "{path}");
    }
    assert_eq!(doc["lag"]["epoch_s"], 2.0);
    let text = history(&no_part);
    let line = "\nhistory\tcollect has not given a first tick yet\n";
    assert!(text.contains(line), "{text}");

    for key in ["tables_bytes", "volume_bytes", "disk_free_min_bytes"] {
        let db = TempDb::postgres_only().await;
        let mut g = unread_row(now, Some(part(ms(now))));
        g.stages["store"].as_object_mut().unwrap().remove(key);
        row::upsert(db.postgres(), &g).await.unwrap();
        let pg = db.postgres_url();
        let out = bigbrotr(
            &["status", "--json"],
            &[("BIGBROTR_POSTGRES_URL", pg.as_str())],
        );
        let problem: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            (out.status.code(), problem["type"].as_str()),
            (Some(1), Some("/docs/problems#status-row")),
            "{key}: {problem}"
        );
        assert_eq!(
            problem["title"], "the part of the store in the governor row cannot be read",
            "{key}"
        );
        assert!(
            problem["detail"].as_str().unwrap().contains(key),
            "{problem}"
        );
    }
}

// Property: `status` prints the thresholds of the row that a governor wrote on the engines, not those of the file, which
// says "auto" (the shipped example file): 180 GB gives the first column of the table, and "auto" on a database with no
// partition above 8.3 GB its floor. `status disk` has the threshold of the alert too.
// A row of an older build (no `disk_free_min_bytes`) exits 1 until the next governor tick writes it.
// Source of truth: the table of docs/spec/flow.md#disk (180, 240, 300 and 360 GB) and its 10 GB floor, x 4/3, x 5/3
// and x 2 by hand; docs/spec/api.md#res-status (`status-row`).
#[tokio::test]
async fn thresholds_a_governor_wrote() {
    let db = TempDb::with_views().await;
    let pg = db.postgres_url();
    let env = [("BIGBROTR_POSTGRES_URL", pg.as_str())];
    let mut old = unread_row(SystemTime::now(), None);
    let store = old.stages["store"].as_object_mut().unwrap();
    store.remove("disk_free_min_bytes");
    row::upsert(db.postgres(), &old).await.unwrap();
    let (code, kind, _) = problem(&["status"], &env);
    assert_eq!(
        (code, kind.as_str()),
        (Some(1), "/docs/problems#status-row")
    );
    for (min, [refuse, collection, history, alert]) in [
        (
            DiskFreeMin::Bytes(180_000_000_000),
            [
                180_000_000_000_u64,
                240_000_000_000,
                300_000_000_000,
                360_000_000_000,
            ],
        ),
        (
            DiskFreeMin::Auto,
            [
                10_000_000_000,
                13_333_333_333,
                16_666_666_666,
                20_000_000_000,
            ],
        ),
    ] {
        go_ahead(db.store(), min).await;
        let doc: Value =
            serde_json::from_str(&stdout(&bigbrotr(&["status", "--json"], &env))).unwrap();
        assert_valid(&doc);
        assert_eq!(
            [
                &doc["disk"]["refuse_bytes"],
                &doc["disk"]["collection_guard_bytes"],
                &doc["disk"]["history_guard_bytes"]
            ],
            [refuse, collection, history],
            "{min:?}"
        );
        let disk = stdout(&bigbrotr(&["status", "disk"], &env));
        assert!(
            disk.contains(&format!("\nbelow\t{alert}\tnothing yet: the alert fires\t")),
            "{min:?}: {disk}"
        );
    }
}

/// The number of the last file of `migrations/postgres/`, read from the folder.
fn last_postgres_migration() -> u64 {
    let dir = format!("{}/../../migrations/postgres", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| {
            let name = e.unwrap().file_name().into_string().unwrap();
            name.split('_').next().and_then(|n| n.parse().ok())
        })
        .max()
        .unwrap()
}

// Property: `schema.postgres` is the version of the last PostgreSQL migration, read from the ledger; a user without
// the grant on the ledger gets `null` there and the rest of the document; a ledger read that fails for another
// cause prints no document (exit 1), never a version. `memory` has `collect`, `clickhouse` and `postgres`, the last two with
// `limit_bytes` alone, the shares that `config check --json` gives for the same file. Source of truth:
// the files of migrations/postgres/, the output of `bigbrotr config check --json`, docs/spec/api.md#res-status.
#[tokio::test]
async fn schema_and_memory_keys() {
    let db = TempDb::postgres_only().await;
    let now = SystemTime::now();
    rows(&db, now, ms(now)).await;
    let pg = db.postgres_url();
    let doc: Value = serde_json::from_str(&stdout(&bigbrotr(
        &["status", "--json"],
        &[("BIGBROTR_POSTGRES_URL", &pg)],
    )))
    .unwrap();
    assert_eq!(
        doc["schema"],
        json!({ "postgres": last_postgres_migration() })
    );
    let check: Value =
        serde_json::from_str(&stdout(&bigbrotr(&["config", "check", "--json"], &[]))).unwrap();
    let memory = doc["memory"].as_object().unwrap();
    assert_eq!(
        memory.keys().map(String::as_str).collect::<Vec<_>>(),
        ["clickhouse", "collect", "postgres"]
    );
    for service in ["clickhouse", "postgres"] {
        let parts = check["memory"]["parts"].as_array().unwrap();
        let part = parts.iter().find(|p| p["service"] == service).unwrap();
        let limit = &part["bytes"];
        assert_eq!(
            memory[service],
            json!({ "limit_bytes": limit }),
            "{service}"
        );
    }

    // A login that reads the rows of the roles and not the ledger.
    let user = format!("{}_ro", db.name());
    db.postgres()
        .batch_execute(&format!(
            "CREATE ROLE {user} LOGIN PASSWORD 'ro'; GRANT SELECT ON ALL TABLES IN SCHEMA public TO {user}; \
             REVOKE SELECT ON schema_migrations FROM {user}"
        ))
        .await
        .unwrap();
    // The URL of the tests with this login in place of its user: `scheme://user:password@rest`.
    let (scheme, rest) = pg.split_once("://").unwrap();
    let restricted = format!("{scheme}://{user}:ro@{}", rest.split_once('@').unwrap().1);
    let out = bigbrotr(
        &["status", "--json"],
        &[("BIGBROTR_POSTGRES_URL", &restricted)],
    );
    db.postgres()
        .batch_execute(&format!("DROP OWNED BY {user}; DROP ROLE {user}"))
        .await
        .unwrap();
    let doc: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_valid(&doc);
    assert_eq!(doc["schema"]["postgres"], Value::Null, "{doc:#}");
    assert_eq!(doc["roles"]["collect"]["relays"]["live"], 18);

    // A ledger read that fails for another cause than the grant (here SQLSTATE 42P01: no ledger table) prints no
    // document and no version.
    db.postgres()
        .batch_execute("DROP TABLE schema_migrations")
        .await
        .unwrap();
    let out = bigbrotr(&["status", "--json"], &[("BIGBROTR_POSTGRES_URL", &pg)]);
    let problem: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(1), "{problem}");
    assert_eq!(problem["format"], "bigbrotr.problem/1", "{problem}");
    assert!(
        problem["detail"]
            .as_str()
            .unwrap()
            .contains("read the PostgreSQL schema version"),
        "{problem}"
    );
}

// Property: the delayed inserts of the last governor tick are null when `stages.store` has no `delayed_inserts` key
// (the first tick of a governor, a tick that could not read the counter) and when the value is no count, never a
// false 0: `status collect -v` prints `delayed inserts —`, `status history -v` "not read", `--json` has
// `roles.collect.governor.delayed_inserts` null (the key stays: the committed schema refuses the document without it),
// and its bottleneck is not `engine` for them. The key 0 prints 0, and the key 3 prints 3, is 3 in `--json` and makes
// the engine the bottleneck. The rows are
// changed by SQL on the table, not by the governor code. Source of truth: docs/spec/flow.md#status (`delayed_inserts`:
// "no key at the first tick ... so no reader takes an unmeasured 0"; the engine is hot at "a delayed insert in the last
// tick") and docs/spec/api.md#res-status ("Not read is null").
#[tokio::test]
async fn delayed_inserts_not_read_without_key() {
    let db = TempDb::postgres_only().await;
    let now = SystemTime::now();
    rows(&db, now, ms(now)).await;
    let pg = db.postgres_url();
    let env = [("BIGBROTR_POSTGRES_URL", pg.as_str())];
    let line = |args: &[&str], start: &str| -> String {
        let text = stdout(&bigbrotr(args, &env));
        text.lines()
            .find(|l| l.starts_with(start))
            .unwrap_or_else(|| panic!("no line {start}: {text}"))
            .to_owned()
    };
    // The bottleneck and `delayed_inserts` of the governor that `--json` prints.
    let json = || -> (Value, Value) {
        let doc: Value =
            serde_json::from_str(&stdout(&bigbrotr(&["status", "--json"], &env))).unwrap();
        assert_valid(&doc);
        let mut without = doc.clone();
        let governor = without["roles"]["collect"]["governor"]
            .as_object_mut()
            .unwrap();
        assert!(governor.remove("delayed_inserts").is_some(), "{doc:#}");
        assert!(
            !schema_errors(&without).is_empty(),
            "the schema requires delayed_inserts"
        );
        let collect = &doc["roles"]["collect"];
        (
            collect["bottleneck"].clone(),
            collect["governor"]["delayed_inserts"].clone(),
        )
    };
    let pg_client = db.postgres();
    let set = |value: Option<&'static str>| async move {
        let sql = match value {
            None => "UPDATE governor SET stages = stages #- '{store,delayed_inserts}'".to_owned(),
            Some(v) => format!(
                "UPDATE governor SET stages = jsonb_set(stages, '{{store,delayed_inserts}}', '{v}'::jsonb)"
            ),
        };
        assert_eq!(pg_client.execute(sql.as_str(), &[]).await.unwrap(), 1);
    };

    for value in [None, Some("\"3\""), Some("-1")] {
        set(value).await;
        let engine = line(&["status", "collect", "-v"], "engine");
        assert!(engine.ends_with("delayed inserts —"), "{value:?}: {engine}");
        let delayed = line(&["status", "history", "-v"], "slowed");
        assert!(delayed.contains("\tnot read\t"), "{value:?}: {delayed}");
        assert_eq!(json(), (json!("hosts"), Value::Null), "{value:?}");
    }

    set(Some("0")).await;
    assert!(line(&["status", "collect", "-v"], "engine").ends_with("delayed inserts 0"));
    assert!(line(&["status", "history", "-v"], "slowed").contains("0 writes in the last tick"));
    assert_eq!(json(), (json!("hosts"), json!(0)));

    set(Some("3")).await;
    assert!(line(&["status", "collect", "-v"], "engine").ends_with("delayed inserts 3"));
    assert!(line(&["status", "history", "-v"], "slowed").contains("3 writes in the last tick"));
    assert_eq!(json(), (json!("engine"), json!(3)));
}

// Property (#2955): `status collect` says how many connections of live and of history are open, and how many there may be
// for the relays of now, as text, under `-v` and in the document: a history pool that is full is told from one with room.
// Source of truth: docs/spec/flow.md#sizes-follow and the numbers written here.
#[tokio::test]
async fn connections_open_and_most() {
    let db = TempDb::postgres_only().await;
    let now = SystemTime::now();
    rows(&db, now, ms(now)).await;
    let sql = "UPDATE governor SET stages = jsonb_set(jsonb_set(jsonb_set(stages, \
               '{collect,sizes,live_connections}', '1560'), '{collect,sizes,history_connections}', '400'), \
               '{collect,stages,sockets,history}', '397')";
    assert_eq!(db.postgres().execute(sql, &[]).await.unwrap(), 1);
    let pg = db.postgres_url();
    let env = [("BIGBROTR_POSTGRES_URL", pg.as_str())];
    let text = stdout(&bigbrotr(&["status", "collect"], &env));
    let line = text.lines().find(|l| l.starts_with("open"));
    assert_eq!(
        line,
        Some("open\t18 of 1560 connections for live\t397 of 400 for history"),
        "{text}"
    );
    let text = stdout(&bigbrotr(&["status", "collect", "-v"], &env));
    for part in ["at most 1560", "397 history", "at most 400"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    let doc = stdout(&bigbrotr(&["status", "collect", "--json"], &env));
    let doc: Value = serde_json::from_str(&doc).unwrap();
    assert_eq!(
        (
            &doc["sizes"]["live_connections"],
            &doc["sizes"]["history_connections"],
            &doc["stages"]["sockets"]["live"],
            &doc["stages"]["sockets"]["history"],
        ),
        (&json!(1_560), &json!(400), &json!(18), &json!(397))
    );
}

// Property: `status collect -v` shows the global pace of new connections of the file (20 by default, 7 when the
// file says 7), and `relay show` the cold quota of one relay that collect had at its last tick, whatever the file says;
// `config check` derives it: 1/16 of the cold total, at least 2 MiB. A file whose pace breaks its rule is a problem of
// exit 2 for `status`, and `relay show` answers and names it. Source of truth: docs/spec/flow.md#permits (row "cold per
// relay") and #sizes-follow, docs/spec/config.md#resources (the key and its default), docs/spec/cli.md#file-with-an-error,
// the row written here.
#[tokio::test]
async fn shows_pace_and_relay_quota() {
    let db = record::database().await;
    let now = SystemTime::now();
    rows(&db, now, ms(now)).await;
    let pg = db.postgres_url();
    let ch = common::role::clickhouse_admin_url(&db);
    let env = [
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
        ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
    ];
    let listed = r#"relays = ["wss://relay.damus.io", "wss://nos.lol"]"#;
    let text = std::fs::read_to_string(example())
        .unwrap()
        .replace(listed, "relays = [\"wss://relay.example.org\"]");
    let default = format!("{}/pace-20.toml", env!("CARGO_TARGET_TMPDIR"));
    std::fs::write(&default, &text).unwrap();
    let paced = format!("{}/pace-7.toml", env!("CARGO_TARGET_TMPDIR"));
    std::fs::write(
        &paced,
        text.replace(
            "[resources]\n",
            "[resources]\nnew_connections_per_second = 7\n",
        ),
    )
    .unwrap();
    let broken = format!("{}/pace-0.toml", env!("CARGO_TARGET_TMPDIR"));
    std::fs::write(
        &broken,
        text.replace(
            "[resources]\n",
            "[resources]\nnew_connections_per_second = 0\n",
        ),
    )
    .unwrap();
    for (config, pace) in [(default, 20), (paced, 7)] {
        let stages = stdout(&with_file(&config, &["status", "collect", "-v"], &env));
        let hosts = stages.lines().find(|l| l.starts_with("hosts")).unwrap();
        assert!(
            hosts.ends_with(&format!("at most {pace} connections/s")),
            "{hosts}"
        );

        let checked: Value = serde_json::from_str(&stdout(&with_file(
            &config,
            &["config", "check", &config, "--json"],
            &env,
        )))
        .unwrap();
        let total = checked["collect"]["cold_total_bytes"].as_u64().unwrap();
        let per_relay = checked["collect"]["cold_per_relay_bytes"].as_u64().unwrap();
        assert_eq!(per_relay, (total / 16).clamp(2 << 20, 32_000_000));
        let relay: Value = serde_json::from_str(&stdout(&with_file(
            &config,
            &["relay", "show", "wss://relay.example.org", "--json"],
            &env,
        )))
        .unwrap();
        assert_eq!(
            relay["now"]["cold_per_relay_bytes"],
            part(0)["sizes"]["cold_per_relay_bytes"]
        );
    }
    // `relay show` reads the databases alone, so there the error is a line of its log.
    for (args, code) in [
        (&["status", "collect"][..], 2),
        (&["relay", "show", "wss://relay.example.org"], 0),
    ] {
        let out = with_file(&broken, args, &env);
        assert_eq!(out.status.code(), Some(code), "{args:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(
            stderr.contains("new_connections_per_second = 0"),
            "{stderr}"
        );
    }
}

/// `seen` of `bigbrotr status --json` on the PostgreSQL of `db`, with a ClickHouse that does not answer.
fn seen(db: &TempDb) -> Value {
    let closed = format!("http://bigbrotr:bigbrotr@127.0.0.1:{}", closed_port());
    let pg = db.postgres_url();
    let env = [
        ("BIGBROTR_POSTGRES_URL", pg.as_str()),
        ("BIGBROTR_CLICKHOUSE_URL", closed.as_str()),
    ];
    let doc: Value = serde_json::from_str(&stdout(&bigbrotr(&["status", "--json"], &env))).unwrap();
    doc["seen"].clone()
}

/// The events, the sightings and the relays with a sighting in the record.
async fn record_counts(db: &TempDb) -> (u64, u64, u64) {
    let one = async |sql: &str| common::role::count(db, sql).await;
    (
        one("SELECT uniqExact(id) FROM events").await,
        one("SELECT count() FROM sightings FINAL").await,
        one("SELECT uniqExact(relay) FROM sightings").await,
    )
}

/// Publishes `events`, event `k` on every relay of `net` but relay `k` modulo their number, and waits until the
/// acknowledged epochs hold `all` events and the record `sightings` sightings.
async fn publish(
    db: &TempDb,
    c: &common::role::Collect,
    net: &bigbrotr_replay::Handle,
    events: &[bigbrotr_core::Event],
    (all, sightings): (i64, u64),
) {
    let relays = net.urls().len();
    for (k, e) in events.iter().enumerate() {
        for r in (0..relays).filter(|r| *r != k % relays) {
            net.publish(r, e.clone());
        }
    }
    common::role::wait_until("the epochs of the copies are acknowledged", c, || async {
        let events = "SELECT coalesce(sum(events) >= $1::bigint, false) FROM seen";
        let row = db.postgres().query_one(events, &[&all]).await.unwrap();
        row.get(0) && record_counts(db).await.1 >= sightings
    })
    .await;
}

// Property: after at least 3 epochs with 1,000 new events, each on 4 of 5 relays, `seen` has 1,000 events and 5 relays,
// the counts of the record, and all are of the days since the first epoch. Source of truth: the events published here
// and the SQL of `record_counts` on the record.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn seen_counts() {
    let db = TempDb::with_views().await;
    let net = common::role::replay(5, Vec::new(), Rate::off()).await;
    let started = ms(SystemTime::now());
    let c = common::role::Collect::start(&db, &common::role::urls(&net));
    common::role::live_open(&db, &c, 5).await;
    let events = common::role::recent(1_000);
    let mut sent = 0;
    for part in events.chunks(334) {
        sent += i64::try_from(part.len()).unwrap();
        publish(&db, &c, &net, part, (sent, sent.cast_unsigned() * 4)).await;
    }
    assert!(common::role::epochs_of(&db, &["live"]).await >= 3);
    let seen = seen(&db);
    let n = |key: &str| seen[key].as_u64().unwrap();
    assert_eq!((n("events"), n("relays")), (1_000, 5));
    assert_eq!(record_counts(&db).await, (1_000, 4_000, 5));
    assert_eq!(n("events_today") + n("events_yesterday"), 1_000, "{seen}");
    let since = seen["since_ms"].as_i64().unwrap();
    assert!(started <= since && since <= ms(SystemTime::now()), "{seen}");
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "{log}");
}

// Property: a collect that starts again goes on from the stored counts and keeps `since_ms`; between the two, and with
// ClickHouse stopped, `status` prints the line of the last acknowledged epoch. The second process asks for what came
// while none ran, so it reads the events of the first one again: new sightings (`req`), no new events. Source of truth:
// the events published here, the SQL of `record_counts`, docs/spec/cli.md#status (the line `seen`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn seen_survives_restart() {
    let db = TempDb::with_views().await;
    let net = common::role::replay(2, Vec::new(), Rate::off()).await;
    let events = common::role::recent(30);
    let mut since = None;
    for (run, part) in events.chunks(20).enumerate() {
        let c = common::role::Collect::start(&db, &common::role::urls(&net));
        // The sessions of the run before are closed.
        common::role::live_open(&db, &c, 2).await;
        let all = i64::try_from(run * 20 + part.len()).unwrap();
        publish(&db, &c, &net, part, (all, all.cast_unsigned())).await;
        let (status, log) = c.term().await;
        assert_eq!(status.code(), Some(0), "{log}");
        let seen = seen(&db);
        let n = |key: &str| seen[key].as_u64().unwrap();
        let (events, _, relays) = record_counts(&db).await;
        assert_eq!((n("events"), n("relays")), (events, relays));
        assert_eq!((events, relays), (all.cast_unsigned(), 2));
        let first = seen["since_ms"].as_i64().unwrap();
        assert_eq!(*since.get_or_insert(first), first);
        let pg = db.postgres_url();
        let text = stdout(&bigbrotr(&["status"], &[("BIGBROTR_POSTGRES_URL", &pg)]));
        let line = format!("\nstored\t{all} events on 2 relays\t");
        assert!(text.contains(&line), "{text}");
    }
}

// Property: engines that `migrate` just made have no row `seen`, so `seen` is null and the text says "nothing yet" with
// the commands of the first hours; an import of 500 events makes no row, and changes no count of one that is there.
// Source of truth: docs/spec/cli.md#first-start, docs/spec/api.md#res-status (`seen`), the events written here. (That
// `restore` finds such engines empty: `restore::refuses_non_empty` of the store.)
#[tokio::test]
async fn seen_nothing_yet_and_no_import() {
    let db = TempDb::with_views().await;
    let now = SystemTime::now();
    rows(&db, now, ms(now)).await;
    let pg = db.postgres_url();
    let text = || stdout(&bigbrotr(&["status"], &[("BIGBROTR_POSTGRES_URL", &pg)]));
    assert_eq!(seen(&db), Value::Null);
    let first = text();
    assert!(first.contains("\nstored\tnothing yet\t"), "{first}");
    assert_eq!(first.matches("\ntry\t").count(), 3, "{first}");

    let home =
        std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("seen_{}", db.name()));
    std::fs::create_dir_all(&home).unwrap();
    let config = home.join("bigbrotr.toml");
    std::fs::write(
        &config,
        "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"8GB\"\ndisk_free_min = \"1GB\"\n",
    )
    .unwrap();
    // Without the lock of collect the import needs no go-ahead of its governor row.
    db.postgres()
        .batch_execute("DELETE FROM governor")
        .await
        .unwrap();
    let events = common::role::recent(1_000);
    let ch = common::role::clickhouse_admin_url(&db);
    for (n, part) in events.chunks(500).enumerate() {
        let dump = home.join(format!("dump{n}.jsonl"));
        let lines: Vec<String> = part
            .iter()
            .map(|e| String::from_utf8(e.to_json()).unwrap())
            .collect();
        std::fs::write(&dump, lines.join("\n")).unwrap();
        // `import` writes its rejected lines under the folder it runs in.
        let out = command(
            config.to_str().unwrap(),
            &["import", dump.to_str().unwrap(), "--source", "x", "--json"],
            &[
                ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
                ("BIGBROTR_POSTGRES_URL", pg.as_str()),
            ],
        )
        .current_dir(&home)
        .output()
        .unwrap();
        let doc: Value = serde_json::from_str(&stdout(&out)).unwrap();
        assert_eq!(doc["events"]["new"], 500, "{doc}");
        let count = "SELECT count(*), coalesce(max(events), 0) FROM seen";
        let row = db.postgres().query_one(count, &[]).await.unwrap();
        let want: (i64, i64) = if n == 0 { (0, 0) } else { (1, 7) };
        assert_eq!((row.get(0), row.get(1)), want);
        if n == 0 {
            let one = "INSERT INTO seen VALUES ('live', 7, '{1}', now(), 20000, 7, 0)";
            db.postgres().batch_execute(one).await.unwrap();
        }
    }
    std::fs::remove_dir_all(&home).unwrap();
}
