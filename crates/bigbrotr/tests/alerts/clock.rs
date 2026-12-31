//! The clock of the host from the census to the alert (docs/spec/census.md#clock, docs/spec/flow.md#alerts): the checks
//! of a census on replay relays that say a time, its `role_status` row, `bigbrotr maintain` and `bigbrotr status`.

use std::collections::HashMap;
use std::net::IpAddr;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering::SeqCst};
use std::time::Duration;

use bigbrotr_census::checks::{Checks, Net};
use bigbrotr_census::status::role_fields;
use bigbrotr_core::url::canonical;
use bigbrotr_net::addr::Table;
use bigbrotr_net::dial::{Dns, Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_replay::{Config, Rate, Server};
use bigbrotr_store::Store;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::lookup::Relays;
use bigbrotr_store::testkit::{Manual, TempDb};
use serde_json::{Map, Value, json};

use crate::common::role::{Collect, RELAYS_AT, env, wait_until};
use crate::hosts_clock::{Going, STILL, Virtual};
use crate::{governor_ticks, receiver, secret, unix_ms};

const HALF: i64 = 1_800_000;

#[derive(Clone, Default)]
struct Hosts(HashMap<String, IpAddr>);

impl Resolve for Hosts {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        Ok(vec![*self.0.get(host).ok_or(Dns::NoName)?])
    }
}

/// The `role_status` row of a census that runs now, with these fields.
async fn census_ticks(db: &TempDb, fields: &Map<String, Value>) {
    let sql = "INSERT INTO role_status (role, at, state, since, fields) VALUES ('census', now(), 'running', now(), $1::text::jsonb) \
               ON CONFLICT (role) DO UPDATE SET at = excluded.at, fields = excluded.fields";
    let fields = Value::Object(fields.clone()).to_string();
    db.postgres().execute(sql, &[&fields]).await.unwrap();
}

/// The state and the value of the row of `ClockOffset`.
async fn alert(db: &TempDb) -> Option<(String, Option<String>)> {
    let sql = "SELECT state, value FROM alert_state WHERE alert = 'ClockOffset'";
    let row = db.postgres().query_opt(sql, &[]).await.unwrap()?;
    Some((row.get(0), row.get(1)))
}

fn status(env: &[(&'static str, String)], args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .arg("status")
        .args(args)
        .envs(env.iter().map(|(k, v)| (*k, v)))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap()
}

// Property: a clock that is 90 s ahead is found from the times that 30 hosts say, 3 of them a wrong one: `ClockOffset`
// fires and is posted, and `status` names the stop of the signing with the offset. The times of 9 hosts give none:
// `status` says so, and no alert fires. Once the hosts of the next 6 h agree with the clock, the alert ends and
// `status` names nothing. Source of truth: docs/spec/census.md#clock, docs/spec/nip66.md#enable ("The clock"),
// docs/spec/flow.md#alerts (`ClockOffset`); the times that the replay relays say.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn offset_from_dates() {
    const RELAYS: usize = 30;
    const YEAR_S: i64 = 31_536_000;
    let db = TempDb::with_views().await;
    let config = Config {
        corpus: Vec::new(),
        relays: RELAYS,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    };
    let replay = Server::spawn_on(RELAYS_AT, config).await.unwrap();
    let t0 = unix_ms().div_euclid(HALF) * HALF;
    let clock = Manual::new(t0);
    let ahead_s = Arc::new(AtomicI64::new(90));
    let mut hosts = Hosts::default();
    for i in 0..RELAYS {
        hosts.0.insert(format!("h{i}.test"), IpAddr::V4(RELAYS_AT));
        replay.set_nip11(i, Some(json!({"supported_nips": [1]})));
        let (clock, ahead_s) = (clock.clone(), Arc::clone(&ahead_s));
        let wrong_s = if i % 10 == 9 { YEAR_S } else { 0 };
        let says = move || (clock.now() / 1_000 - ahead_s.load(SeqCst) - wrong_s).cast_unsigned();
        replay.set_date(i, Some(Arc::new(says)));
    }
    let register = async |relays: std::ops::Range<usize>| {
        for i in relays {
            let host = format!("h{i}.test");
            let url = canonical(&format!("ws://{host}:{}", replay.addr(i).port())).unwrap();
            let sql = "WITH h AS (INSERT INTO host (name, network) VALUES ($1, 'clearnet') RETURNING id) \
                 INSERT INTO relay (url, norm_version, host, network, state, health, state_at, discovered_at, \
                   discovered_source) \
                 SELECT $2, 1, h.id, 'clearnet', 'active', 'up', now(), now(), 'seed' FROM h";
            db.postgres()
                .execute(sql, &[&host, &url.as_str()])
                .await
                .unwrap();
        }
    };
    let time = Arc::new(Virtual::new(&clock).a_minute_at_most());
    let net = Net::new(
        Guard::default(),
        hosts,
        Table::new(time.clone(), &NetMetrics::default()),
        time.clone(),
        Coordination::connect(&db.postgres_url()).await.unwrap(),
        Duration::from_millis(200),
    );
    let store: Store = db.store_as("census").await;
    let mut checks = Checks::new(&net, STILL, None);
    let mut from = t0;
    // The checks of `n` half hours: a relay gives its document with the first one of each 6 h. The fields of the role
    // row then.
    let mut measured = async |n: usize| {
        for _ in 0..n {
            clock.set(from);
            let to = from + HALF;
            let checked = checks.round(&store, &Going(&clock), from, to).await;
            let mut checked = checked.unwrap();
            checks.settle(&store, &mut checked).await.unwrap();
            checks.stored(checked.seen);
            from = to;
        }
        let offset = net.clock_offset_s();
        let fields = role_fields(
            &store,
            (&Relays::Discovered, &bigbrotr_core::url::Network::ALL),
            (Some(from), Some(from)),
            offset,
        );
        fields.await.unwrap()
    };

    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("clock")
        .join(db.name());
    std::fs::create_dir_all(&dir).unwrap();
    let (hook, posts) = receiver(200);
    let mut env = env(&db, &["wss://relay.example.org".to_owned()]);
    let hook = format!("http://127.0.0.1:{hook}/hook");
    env.push((
        "BIGBROTR_NOTIFY_URL_FILE",
        secret(&dir, "notify_url", &hook),
    ));
    governor_ticks(&db).await;
    let maintain = Collect::role("maintain", &env, &[], Stdio::null());
    let ticks = async |fields: &Map<String, Value>| {
        governor_ticks(&db).await;
        census_ticks(&db, fields).await;
    };

    register(0..9).await;
    let nine = measured(1).await;
    assert_eq!(nine["clock_offset_s"], Value::Null);
    ticks(&nine).await;
    let told = unix_ms();
    wait_until(
        "the rules read the row of the census",
        &maintain,
        || async {
            ticks(&nine).await;
            let sql =
                "SELECT (fields->>'evaluated_ms')::bigint FROM role_status WHERE role = 'maintain'";
            let row = db.postgres().query_opt(sql, &[]).await.unwrap();
            row.and_then(|r| r.get::<_, Option<i64>>(0))
                .is_some_and(|ms| ms > told)
        },
    )
    .await;
    assert!(alert(&db).await.is_none_or(|(state, _)| state != "firing"));
    let text = status(&env, &[]);
    assert!(text.contains("clock offset unknown"), "{text}");

    register(9..RELAYS).await;
    let off = measured(1).await;
    assert_eq!(off["clock_offset_s"], 90);
    wait_until("the alert fires", &maintain, || async {
        ticks(&off).await;
        let fires =
            alert(&db).await == Some(("firing".to_owned(), Some("clock offset 90 s".to_owned())));
        fires
            && posts
                .lock()
                .unwrap()
                .iter()
                .any(|p| p.contains("clock offset 90 s"))
    })
    .await;
    let text = status(&env, &[]);
    assert!(
        text.contains("clock off by 90 s: nothing is signed"),
        "{text}"
    );
    let doc: Value = serde_json::from_str(&status(&env, &["--json"])).unwrap();
    assert_eq!(doc["roles"]["census"]["clock_offset_s"], 90);
    let alerts = doc["alerts"].as_array().unwrap();
    let told = alerts.iter().find(|a| a["name"] == "ClockOffset").unwrap();
    assert_eq!(
        (&told["severity"], &told["value"]),
        (&json!("warn"), &json!("clock offset 90 s"))
    );

    ahead_s.store(0, SeqCst);
    let right = measured(12).await;
    assert_eq!(right["clock_offset_s"], 0);
    wait_until("the alert ends", &maintain, || async {
        ticks(&right).await;
        alert(&db)
            .await
            .is_some_and(|(state, _)| state == "resolved")
    })
    .await;
    let text = status(&env, &[]);
    assert!(!text.contains("clock off"), "{text}");
    let (ended, log) = maintain.term().await;
    assert_eq!(ended.code(), Some(0), "{log}");
}
