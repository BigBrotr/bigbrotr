//! `bigbrotr relay check` against replay relays: its steps, its broad-filters flag, what it writes and what it counts
//! (docs/spec/collect.md#class, #limits).

use std::time::Duration;

use bigbrotr_core::url::canonical;
use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_replay::{Class, Config, Handle, Hostile, Rate, Refusal, Server};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use super::common::role::{RELAYS_AT, hosts, urls};
use super::common::terminal;
use super::record::{self, Ev, HOUR, R};
use super::{bigbrotr, config, env, socks, text};

/// The relay in the file of a check whose file does not matter: `relays` takes no empty list.
const OTHER: &str = "wss://listed.example.net";

/// One replay relay of `class` with `corpus`, playing `hostile` when given.
async fn relay(
    corpus: Vec<bigbrotr_core::Event>,
    class: Class,
    hostile: Option<Hostile>,
) -> Handle {
    let config = Config {
        corpus,
        relays: usize::from(hostile.is_none()),
        rate: Rate::off(),
        hostile: hostile.into_iter().collect(),
        classes: vec![class],
        served_log: None,
    };
    Server::spawn_on(RELAYS_AT, config).await.unwrap()
}

/// One replay relay that serves, the only well-known one of the file of `env`, on a host of its own.
async fn well_known(env: &mut [(&'static str, String)]) -> (String, Handle) {
    let net = relay(old(5), Class::Paged, None).await;
    let url = urls(&net)[0].replace("r0.", "known.");
    let url = canonical(&url).unwrap().to_string();
    let (_, names) = env.iter_mut().find(|(k, _)| *k == "BB_TEST_HOSTS").unwrap();
    names.push_str(&format!(",{}", hosts(std::slice::from_ref(&url))));
    let file = &env.iter().find(|(k, _)| *k == "BIGBROTR_CONFIG").unwrap().1;
    let mut text = std::fs::read_to_string(file).unwrap();
    text.push_str(&format!("[census]\ncanary = [\"{url}\"]\n"));
    std::fs::write(file, text).unwrap();
    (url, net)
}

/// `n` of the 12 connections that an hour gives relay `relay` are used now, and none comes back in the next 4 min.
async fn used(db: &TempDb, relay: u32, n: u32) {
    let sql = format!(
        "INSERT INTO relay_status (relay, at, socket, attempts, conns_full) \
         VALUES ({relay}, now(), 'connected', 0, now() + {n} * interval '5 minutes' - interval '30 seconds') \
         ON CONFLICT (relay) DO UPDATE SET conns_full = excluded.conns_full"
    );
    record::pg(db, &sql).await;
}

/// Events two hours old: below the `until` of step 3 and outside the last hour of step 2.
fn old(n: usize) -> Vec<bigbrotr_core::Event> {
    synthetic_at(n, seconds(record::now_ms() - 2 * HOUR))
}

fn seconds(ms: i64) -> u64 {
    u64::try_from(ms / 1_000).unwrap()
}

/// The canonical URL of relay 0 of `net`, and the environment of a command that dials it, with `listed` in the file.
async fn command_env(
    db: &TempDb,
    net: &Handle,
    name: &str,
    listed: &[&str],
) -> (String, Vec<(&'static str, String)>) {
    let all = urls(net);
    let mut env = env(db, &config(db, name, listed, None)).await;
    env.push(("BB_TEST_HOSTS", hosts(&all)));
    (canonical(&all[0]).unwrap().to_string(), env)
}

/// The document of `relay check <relay> --json`, off the runtime that serves the relay.
async fn check(relay: &str, env: &[(&'static str, String)], exit: i32) -> Value {
    let (relay, env) = (relay.to_owned(), env.to_vec());
    let out = tokio::task::spawn_blocking(move || {
        bigbrotr(&["relay", "check", &relay, "--json"], &env, "")
    })
    .await
    .unwrap();
    let said = [&out.stderr, &out.stdout].map(|s| text(s));
    assert_eq!(out.status.code(), Some(exit), "{said:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

/// The row of `relay` in `relay_status`, each column by its name.
async fn row(db: &TempDb, relay: i32) -> Value {
    db.postgres()
        .query_one(
            "SELECT to_jsonb(s)::text FROM relay_status s WHERE relay = $1",
            &[&relay],
        )
        .await
        .map(|r| serde_json::from_str(r.get::<_, &str>(0)).unwrap())
        .unwrap()
}

/// What `run` gives. With `closes`, relay 0 of `net` ends each `REQ` that stays open with a `CLOSED` until then.
async fn closing<T>(net: &Handle, closes: bool, run: impl Future<Output = T>) -> T {
    let mut run = std::pin::pin!(run);
    loop {
        tokio::select! {
            got = &mut run => return got,
            () = tokio::time::sleep(Duration::from_millis(5)), if closes => {
                net.notice(0, "note \u{1b}[31mof a stranger");
                net.closed(0, "error: \u{1b}[31mof a stranger");
            }
        }
    }
}

// Property: on a replay relay of each class the text of a terminal has one line for each step that went out, with its
// mark and its request, and the class line of the example with the class before; `--json` holds the same steps with
// their results. A relay that sends no `EOSE` and ends each `REQ` with a `CLOSED` that holds an escape sequence, after
// a `NOTICE` with one, gets the same lines, and no byte of its texts reaches either. Source of truth: the class each
// relay plays and its corpus, against the steps of docs/spec/collect.md#class, the requests that the relay parsed, and
// the texts written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steps_printed() {
    let db = record::database().await;
    record::registry(&db, &[R::active(7, "wss://other.example.net", 1, "up")], 0).await;
    let cases = [
        (
            old(5),
            Class::Nip77(Default::default()),
            None,
            "nip77",
            [true, true, true],
        ),
        (old(5), Class::Paged, None, "paged", [true, false, true]),
        (Vec::new(), Class::Paged, None, "live", [true, false, false]),
        (
            old(5),
            Class::Nip77(Default::default()),
            Some(Hostile::NoEose),
            "nip77",
            [false, true, true],
        ),
    ];
    for (corpus, class, hostile, word, passed) in cases {
        let closes = hostile.is_some();
        let created_at = corpus.iter().map(|e| e.created_at).max();
        let net = relay(corpus, class, hostile).await;
        let (url, env) = command_env(&db, &net, word, &[OTHER]).await;
        let doc = closing(&net, closes, check(&url, &env, 0)).await;
        assert!(!doc.to_string().contains("stranger"), "{doc}");
        assert_eq!(doc["class"], word, "{doc}");
        assert_eq!((&doc["was"], &doc["stored"]), (&Value::Null, &json!(false)));
        let steps = doc["steps"].as_array().unwrap();
        let of = |key: &str| -> Vec<Value> { steps.iter().map(|s| s[key].clone()).collect() };
        assert_eq!(of("step"), ["live", "nip77", "history"], "{doc}");
        assert_eq!(of("passed"), passed, "{doc}");
        // the `REQ` of the `read` check comes before those of the steps
        assert_eq!(steps.len() + 1, net.counters(0).requests.len());
        assert_eq!(steps[2]["created_at"], json!(created_at), "{doc}");
        assert!(steps.iter().all(|s| s["ms"].is_u64()), "{doc}");

        let (args, set) = (url.clone(), env.clone());
        let on_terminal = tokio::task::spawn_blocking(move || {
            terminal::run(&["relay", "check", &args], "", |script| {
                script
                    .envs(set)
                    .env("NO_COLOR", "1")
                    .env("LC_ALL", "C.UTF-8");
            })
        });
        let (code, shown) = closing(&net, closes, on_terminal).await.unwrap();
        assert_eq!(code, Some(0), "{shown}");
        assert!(
            !shown.contains('\u{1b}') && !shown.contains("stranger"),
            "{shown:?}"
        );
        let mark = |ok: bool| if ok { '✓' } else { '✗' };
        for (label, asked, ok) in [
            ("live    ", "REQ {\"limit\":0} → ", passed[0]),
            ("nip-77  ", "NEG-OPEN last 1 h, empty set → ", passed[1]),
            ("history ", "REQ until now−1h limit 1 → ", passed[2]),
        ] {
            let line = format!("  {label} {} {asked}", mark(ok));
            let found = shown.lines().filter(|l| l.starts_with(&line)).count();
            assert_eq!(found, 1, "{line:?} in {shown}");
        }
        let class = format!("  class    {word} · access anon · broad filters ");
        assert!(shown.contains(&class), "{shown}");
        assert!(shown.lines().all(|l| l.chars().count() <= 80), "{shown}");
    }
}

// Property (`relay::check_prints_not_stores`): on a relay of the registry the text of a terminal has one line for each
// check, in the order of the example, then the line of the canary and the "one-off check" line, and `--json` the same
// checks; a relay that closed its port gets the same lines and no class, exit 1. No row of `rounds`, `checks` or `docs`
// is written, and each connection that the relay counted is in `conns_day`. Source of truth: the example of
// docs/spec/census.md#checks, the document that the relay serves, and the counts of the relay and of the record.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn check_prints_not_stores() {
    let db = record::database().await;
    let net = relay(old(5), Class::Paged, None).await;
    let stated = json!({
        "software": "git+https://example.com/a/strfry.git", "version": "1.0.4", "supported_nips": [1, 11],
        "limitation": { "max_limit": 500 },
    });
    net.set_nip11(0, Some(stated));
    let (url, env) = command_env(&db, &net, "prints", &[OTHER]).await;
    record::registry(&db, &[R::active(7, &url, 1, "up")], record::now_ms()).await;
    let stored = async || -> (u64, u64, u64) {
        let of = async |table: &str| -> u64 {
            let sql = format!("SELECT count() FROM {table}");
            db.clickhouse().query(&sql).fetch_one().await.unwrap()
        };
        (of("rounds").await, of("checks").await, of("docs").await)
    };
    let before = stored().await;

    let doc = check("7", &env, 0).await;
    assert_eq!((&doc["ok"], &doc["class"]), (&json!(true), &json!("paged")));
    let of = |key: &str| -> Vec<Value> {
        let checks = doc["checks"].as_array().unwrap();
        checks.iter().map(|c| c[key].clone()).collect()
    };
    let types = [
        "open", "read", "write", "nip11", "http", "dns", "ssl", "net", "geo",
    ];
    assert_eq!(of("type"), types, "{doc}");
    // a `ws://` relay has no certificate, and the file names no address database
    let ended = ["ok", "ok", "skip", "ok", "ok", "ok", "skip", "skip", "skip"];
    assert_eq!(of("status"), ended, "{doc}");
    assert_eq!(of("declared_nips")[3], json!([1, 11]));
    // the open, the `GET` of the document, and the socket of the class probe
    let sent = net.counters(0).http.len();
    assert_eq!(row(&db, 7).await["conns_day"], json!(sent), "{doc}");

    let shown = async || {
        let set = env.clone();
        let run = move || {
            terminal::run(&["relay", "check", "7"], "", |script| {
                script
                    .envs(set)
                    .env("NO_COLOR", "1")
                    .env("LC_ALL", "C.UTF-8");
            })
        };
        tokio::task::spawn_blocking(run).await.unwrap()
    };
    let printed = |text: &str| -> Vec<String> {
        let labels = text.lines().filter_map(|l| l.strip_prefix("  "));
        let labels = labels.filter(|l| !l.starts_with(' '));
        labels
            .map(|l| l.split(' ').next().unwrap().to_owned())
            .collect()
    };
    let (code, text) = shown().await;
    assert_eq!(code, Some(0), "{text}");
    let lines = [&types[..], &["host", "live", "nip-77", "history", "class"]].concat();
    assert_eq!(printed(&text), lines, "{text}");
    assert!(
        text.contains("one-off check: printed, not stored"),
        "{text}"
    );
    assert!(text.contains("strfry 1.0.4 · declares NIPs 1 11"), "{text}");

    drop(net);
    let (code, text) = shown().await;
    assert_eq!(code, Some(1), "{text}");
    let lines = [&types[..], &["host", "class"]].concat();
    assert_eq!(printed(&text), lines, "{text}");
    assert!(text.contains("is not reached"), "{text}");
    assert!(text.contains("the fault can be one of this host"), "{text}");
    assert_eq!(stored().await, before);
}

// Property: a relay that answers every broad filter with an empty EOSE and serves ids is flagged: with a known id of
// the relay itself, and on a database with no sighting of it and ids held elsewhere, where it is no relay of the
// registry; with no id to ask the flag is null, and an imported or restricted id is none. Source of truth: the replay
// mode `EmptyAnswer` with its corpus, the sightings written here, and the ids of the `REQ`s that the relay parsed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn broad_filters_flag() {
    let corpus = old(3);
    let ids: Vec<String> = corpus.iter().map(|e| hex::encode(e.id.0)).collect();
    let net = relay(corpus.clone(), Class::Paged, Some(Hostile::EmptyAnswer)).await;
    let asked = || -> Vec<String> {
        let reqs = net.counters(0).reqs;
        let last = reqs.iter().rev().find_map(|r| r.filters[0].ids.clone());
        last.unwrap().iter().map(|id| hex::encode(id.0)).collect()
    };
    let seen = |i: usize, kind: u16| Ev {
        id: ids[i].clone(),
        pubkey: record::hex_of(1, 1),
        kind,
        created_at: corpus[i].created_at,
        tags: Vec::new(),
        content: String::new(),
    };

    let db = record::database().await;
    let (url, env) = command_env(&db, &net, "flag", &[OTHER]).await;
    let registry = [
        R::active(1, "wss://elsewhere.example.net", 1, "up"),
        R::active(7, &url, 2, "up"),
    ];
    record::registry(&db, &registry, record::now_ms()).await;
    let doc = check("7", &env, 0).await;
    assert_eq!(
        (&doc["class"], &doc["broad_filters_refused"]),
        (&json!("live"), &Value::Null)
    );
    // A restricted kind is no id to ask. The connections of the relay for an hour are not enough for three checks.
    let rested = || record::pg(&db, "UPDATE relay_status SET conns_full = NULL");
    rested().await;
    record::sighting(&db, &seen(1, 1059), 7, record::now_ms()).await;
    let doc = check("7", &env, 0).await;
    assert_eq!(doc["broad_filters_refused"], Value::Null, "{doc}");
    rested().await;
    record::sighting(&db, &seen(0, 1), 7, record::now_ms()).await;
    let doc = check("7", &env, 0).await;
    assert_eq!(doc["broad_filters_refused"], true, "{doc}");
    assert_eq!(asked(), [ids[0].clone()]);
    let last = doc["steps"].as_array().unwrap().last().unwrap();
    assert_eq!(
        (&last["step"], &last["asked"], &last["served"]),
        (&json!("ids"), &json!(1), &json!(1))
    );

    let fresh = record::database().await;
    let (url, env) = command_env(&fresh, &net, "fresh", &[OTHER]).await;
    record::registry(&fresh, &registry[..1], record::now_ms()).await;
    record::sighting(&fresh, &seen(2, 1), 1, record::now_ms()).await;
    let doc = check(&url, &env, 0).await;
    assert_eq!(doc["relay_id"], Value::Null, "{doc}");
    assert_eq!(doc["broad_filters_refused"], true, "{doc}");
    assert_eq!(asked(), [ids[2].clone()]);
}

// Property: a check by hand of a relay that answers asks no well-known relay: its answer shows that the network of this
// host works. A check of one that is silent, one that the registry does not hold, a `dormant`, a `blocked` and an `active`
// one, opens no connection to a well-known relay that has only the last 5 for its live socket, nor to one with one more,
// which is for the next probe of the census; with two more it opens one. What it did not ask it does not judge: the
// document says that no relay was asked, and the failure is `unknown`. Source of truth: the upgrades that the well-known
// relay counted, and docs/spec/collect.md#live-only and docs/spec/census.md#canary.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_well_known_relays_keep_their_connections() {
    let db = record::database().await;
    let net = relay(old(5), Class::Paged, None).await;
    let (url, mut env) = command_env(&db, &net, "keep", &[OTHER]).await;
    let (known, asked) = well_known(&mut env).await;
    let state = |id, state| R {
        state,
        health: "unknown",
        ..R::active(id, &url.replace("r0.", &format!("s{id}.")), id, "up")
    };
    let relays = [
        R::active(1, &known, 1, "up"),
        state(2, "dormant"),
        state(3, "blocked"),
        state(4, "active"),
    ];
    let (_, names) = env.iter_mut().find(|(k, _)| *k == "BB_TEST_HOSTS").unwrap();
    names.push_str(&format!(",{}", hosts(&relays.clone().map(|r| r.url))));
    record::registry(&db, &relays, record::now_ms()).await;
    let doc = check(&url, &env, 0).await;
    let canary = &doc["canary"];
    assert_eq!((&canary["ok"], &canary["asked"]), (&json!(true), &json!(0)));
    assert!(asked.counters(0).upgrades.is_empty(), "{doc}");
    drop(net);
    for (of, spent, goes) in [
        (url.as_str(), 7, 0),
        ("2", 7, 0),
        ("3", 7, 0),
        ("4", 7, 0),
        ("2", 6, 0),
        ("2", 5, 1),
    ] {
        used(&db, 1, spent).await;
        record::pg(
            &db,
            "UPDATE relay_status SET conns_full = NULL WHERE relay > 1",
        )
        .await;
        let before = asked.counters(0).upgrades.len();
        let doc = check(of, &env, 1).await;
        let went = asked.counters(0).upgrades.len() - before;
        assert_eq!(went, goes, "{of} with {spent} used: {doc}");
        assert_eq!(doc["canary"]["asked"], goes, "{doc}");
        let status = if goes == 0 { "unknown" } else { "fail" };
        assert_eq!(doc["checks"][0]["status"], status, "{doc}");
    }
}

// Property: checks by hand of a silent relay, one after the other, open no connection to a well-known relay that the
// registry does not hold: no row counts it, so nothing would bound them, and no row keeps its pause. The document says
// that no relay was asked.
// Source of truth: the requests that the well-known relay counted, and docs/spec/census.md#checks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_well_known_relay_that_nothing_counts_is_not_asked() {
    let db = record::database().await;
    let net = relay(old(5), Class::Paged, None).await;
    let (url, mut env) = command_env(&db, &net, "no-count", &[OTHER]).await;
    let (_, asked) = well_known(&mut env).await;
    drop(net);
    for _ in 0..2 {
        let doc = check(&url, &env, 1).await;
        assert_eq!(doc["canary"]["asked"], 0, "{doc}");
        assert_eq!(doc["checks"][0]["status"], "unknown", "{doc}");
    }
    assert!(asked.counters(0).http.is_empty());
}

// Property: with `relays = []` the command asks the relay that it names and no other one, and says that it does not know
// whose fault a failure is. Source of truth: the requests that a well-known relay of the file counted, and
// docs/spec/census.md#scope (no probe of the canary, which is a connection to a relay too).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_other_relay_is_asked_with_no_relays() {
    let db = record::database().await;
    let net = relay(old(5), Class::Paged, None).await;
    let (url, mut env) = command_env(&db, &net, "import-only", &[]).await;
    let (known, asked) = well_known(&mut env).await;
    // a relay that the budget would let it ask
    record::registry(&db, &[R::active(1, &known, 1, "up")], record::now_ms()).await;
    let doc = check(&url, &env, 0).await;
    assert_eq!(doc["class"], "paged", "{doc}");
    let canary = |doc: &Value| ["ok", "asked", "dns"].map(|key| doc["canary"][key].clone());
    assert_eq!(canary(&doc), [json!(true), json!(0), Value::Null]);
    drop(net);
    let doc = check(&url, &env, 1).await;
    assert_eq!(canary(&doc), [json!(false), json!(0), Value::Null]);
    assert_eq!(doc["checks"][0]["status"], "unknown", "{doc}");
    let why = doc["no_class"]["detail"].as_str().unwrap();
    assert!(why.contains("the fault can be one of this host"), "{why}");
    assert!(asked.counters(0).http.is_empty());
}

// Property: a relay that refuses the `read` of the checks gets no second connection and no second `REQ`, also when the
// registry holds no relay of its host, so no row has its pause; the problem says that it refused. Source of truth: the
// requests that the replay relay counted, and docs/spec/collect.md#limits (a refused answer pauses the host).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relay_that_refused_is_not_asked_again() {
    let db = record::database().await;
    let limited = Hostile::Refuse(Refusal::RateLimited { per_minute: 0 });
    let net = relay(old(5), Class::Paged, Some(limited)).await;
    let (url, env) = command_env(&db, &net, "no-row", &[OTHER]).await;
    let doc = check(&url, &env, 1).await;
    let counted = net.counters(0);
    assert_eq!(
        (counted.http.len(), counted.requests.len()),
        (1, 1),
        "{doc}"
    );
    let why = &doc["no_class"];
    assert_eq!(why["type"], "/docs/problems#relay-refused", "{doc}");
    let detail = why["detail"].as_str().unwrap();
    assert!(detail.contains("CLOSED rate-limited"), "{detail}");
}

// Property: a relay that answers the upgrade with an HTTP status answered, so the network of this host works: no other
// relay is asked, and the failure is one of the relay. Source of truth: the requests that the well-known relay counted,
// and docs/spec/census.md#checks, "One relay by hand".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refusal_is_an_answer() {
    let db = record::database().await;
    let refusal = Refusal::Upgrade {
        status: 403,
        retry_after_s: None,
        headers: Vec::new(),
    };
    let net = relay(old(5), Class::Paged, Some(Hostile::Refuse(refusal))).await;
    let (url, mut env) = command_env(&db, &net, "http-status", &[OTHER]).await;
    let (known, asked) = well_known(&mut env).await;
    record::registry(&db, &[R::active(1, &known, 1, "up")], record::now_ms()).await;
    let doc = check(&url, &env, 1).await;
    let canary = &doc["canary"];
    assert_eq!((&canary["ok"], &canary["asked"]), (&json!(true), &json!(0)));
    let open = &doc["checks"][0];
    assert_eq!(
        (&open["type"], &open["status"]),
        (&json!("open"), &json!("fail"))
    );
    assert!(asked.counters(0).http.is_empty(), "{doc}");
}

// Property: Ctrl-C in the middle of the checks ends the command with exit 130, and the `REQ` that went out is counted,
// also one that has no answer yet. Source of truth: the requests of the replay relay, `requests_day` of its row, and
// docs/spec/collect.md#limits, the refusal measure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_interrupted_check_counts_its_requests() {
    let db = record::database().await;
    // it sends no event and no end, so its `read` stays open
    let net = relay(Vec::new(), Class::Paged, Some(Hostile::NoEose)).await;
    let (url, env) = command_env(&db, &net, "stop", &[OTHER]).await;
    record::registry(&db, &[R::active(7, &url, 1, "up")], record::now_ms()).await;
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["relay", "check", "7"])
        .envs(env)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    while net.counters(0).requests.is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let sent = std::process::Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status();
    assert!(sent.unwrap().success());
    let out = tokio::task::spawn_blocking(move || child.wait_with_output().unwrap());
    let out = out.await.unwrap();
    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
    let row = row(&db, 7).await;
    let requests = net.counters(0).requests.len();
    assert_eq!(row["requests_day"], json!(requests));
    assert_eq!(row["conns_day"], json!(net.counters(0).http.len()));
}

// Property: with connections left for the checks and none for the probe, the document has the checks, no class, and the
// problem that says when the next connection is there and that none was opened for the class. A pipe has that problem in
// the record `class`, and `-q` has it on stderr. Source of truth: the 12
// new connections of a relay in an hour, the last 5 for its live socket (docs/spec/collect.md#limits), and the sockets
// that the relay counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn checks_without_room_for_the_class() {
    let db = record::database().await;
    let net = relay(old(5), Class::Paged, None).await;
    let (url, env) = command_env(&db, &net, "room", &[OTHER]).await;
    record::registry(&db, &[R::active(7, &url, 1, "up")], record::now_ms()).await;
    check("7", &env, 0).await;
    // two are left for a command: the `open` and the document
    let spent = "UPDATE relay_status SET conns_full = now() + interval '24 minutes 30 seconds'";
    record::pg(&db, spent).await;
    let before = net.counters(0).http.len();
    let doc = check("7", &env, 1).await;
    let of = |i: usize| (&doc["checks"][i]["type"], &doc["checks"][i]["status"]);
    assert_eq!(of(0), (&json!("open"), &json!("ok")), "{doc}");
    assert_eq!(of(3).0, &json!("nip11"), "{doc}");
    assert_eq!(net.counters(0).http.len(), before + 2, "{doc}");
    let why = &doc["no_class"];
    assert_eq!(
        (&doc["class"], &doc["was"], &why["type"]),
        (
            &Value::Null,
            &json!("paged"),
            &json!("/docs/problems#probe-limit")
        ),
        "{doc}"
    );
    let detail = why["detail"].as_str().unwrap();
    assert!(
        detail.contains("no socket was opened for the class"),
        "{detail}"
    );
    for (args, on_stderr) in [
        (&["relay", "check", "7"][..], false),
        (&["relay", "check", "7", "-q"], true),
    ] {
        record::pg(&db, spent).await;
        let (args, set) = (args.to_vec(), env.clone());
        let out = tokio::task::spawn_blocking(move || bigbrotr(&args, &set, ""));
        let out = out.await.unwrap();
        let (said, errors) = (text(&out.stdout), text(&out.stderr));
        assert_eq!(out.status.code(), Some(1), "{said}{errors}");
        let why = "has none of its 12 new connections left";
        if on_stderr {
            assert_eq!(said, "-\n");
            assert!(errors.contains(why), "{errors}");
        } else {
            let last = said.lines().last().unwrap();
            assert!(last.starts_with("class\t") && last.contains(why), "{said}");
            assert_eq!(errors, "");
        }
    }
}

// Property: with no collect the row of the relay gets the class that the document prints, the time of the probe, the
// access and the flag, and loses its page and its depth limit; every other column but the counters keeps its value; the
// next check says the class before. A URL that the registry does not hold leaves no row. Source of truth: the row as
// PostgreSQL gives it before and after, the class that the relay plays, and docs/spec/collect.md#class.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writes_without_collect() {
    let db = record::database().await;
    let net = relay(old(5), Class::Paged, None).await;
    let (url, env) = command_env(&db, &net, "writes", &[OTHER]).await;
    let (_, unknown) = (
        check(&url, &env, 0).await,
        db.postgres()
            .query("SELECT 1 FROM relay_status", &[])
            .await
            .unwrap(),
    );
    assert!(unknown.is_empty());
    record::registry(&db, &[R::active(7, &url, 1, "up")], record::now_ms()).await;
    record::pg(
        &db,
        "INSERT INTO relay_status (relay, at, socket, attempts, class, probed_at, page, depth_limit, auth_required, \
           broad_filters_refused, outcome, outcome_at, wanted, last_error, seen_on_no_other) \
         VALUES (7, '2026-01-01Z', 'backoff', 4, 'nip77', '2026-01-01Z', 300, 1700000000, true, true, 'failed', \
           '2026-01-01Z', 12, 'timeout', 0.5)",
    )
    .await;
    let before = row(&db, 7).await;
    let from = record::now_ms();
    let doc = check("7", &env, 0).await;
    assert_eq!(
        (&doc["class"], &doc["was"], &doc["stored"]),
        (&json!("paged"), &json!("nip77"), &json!(true))
    );
    let after = row(&db, 7).await;
    let probed: i64 = db
        .postgres()
        .query_one(
            "SELECT floor(extract(epoch FROM probed_at) * 1000)::bigint FROM relay_status WHERE relay = 7",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!((from..=record::now_ms()).contains(&probed), "{probed}");
    assert_eq!(doc["next_probe_ms"], probed + 7 * record::DAY, "{doc}");
    for (key, want) in [
        ("class", json!("paged")),
        ("page", Value::Null),
        ("auth_required", json!(false)),
        ("broad_filters_refused", json!(false)),
        ("history_filter", json!("all")),
        ("depth_limit", Value::Null),
    ] {
        assert_eq!(after[key], want, "{key}");
    }
    let counters = [
        "probed_at",
        "conns_full",
        "day",
        "conns_day",
        "requests_day",
    ];
    let written = [
        "class",
        "page",
        "auth_required",
        "broad_filters_refused",
        "history_filter",
        "depth_limit",
    ];
    for (key, value) in before.as_object().unwrap() {
        if !counters.contains(&key.as_str()) && !written.contains(&key.as_str()) {
            assert_eq!(&after[key], value, "{key}");
        }
    }
    assert_eq!(check("7", &env, 0).await["was"], "paged");
}

// Property: while another session holds the collect lock, a relay that the file lists keeps its row but for the counts,
// and the text says so, and so does each relay with "discovered", and with no file; a file with an error ends the
// command before it dials; a relay outside the list is written, and so is a blocked one of the list, which no collect
// reads. Source of truth: the lock taken here by its key, the
// row as PostgreSQL gives it, the upgrades that the relay counts, and docs/spec/collect.md#class.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_write_while_collect_uses() {
    let db = record::database().await;
    let net = relay(old(5), Class::Paged, None).await;
    let (url, listed) = command_env(&db, &net, "listed", &[&urls(&net)[0]]).await;
    record::registry(&db, &[R::active(7, &url, 1, "up")], record::now_ms()).await;
    let with_file = |body: &str| {
        let file =
            std::path::PathBuf::from(&listed[0].1).with_extension(format!("{}.toml", body.len()));
        std::fs::write(&file, body).unwrap();
        let mut env = listed.clone();
        env[0].1 = file.display().to_string();
        env
    };
    let discovered =
        with_file("[collect]\nrelays = \"discovered\"\n[resources]\nmemory = \"32GB\"\n");
    let broken = with_file("[collect]\nrelays = 5\n");
    let mut missing = broken.clone();
    missing[0].1 += ".missing";
    let class = async || row(&db, 7).await["class"].clone();

    let lock = db.store().collect_lock().await.unwrap();
    // Each check takes 3 of the 12 connections of the relay: this test makes more checks than an hour gives.
    let rested = || record::pg(&db, "UPDATE relay_status SET conns_full = NULL");
    for env in [&listed, &discovered, &missing] {
        rested().await;
        let doc = check("7", env, 0).await;
        assert_eq!(
            (&doc["class"], &doc["stored"], &doc["next_probe_ms"]),
            (&json!("paged"), &json!(false), &Value::Null)
        );
        assert_eq!(class().await, Value::Null, "{env:?}");
    }
    let dials = net.counters(0).upgrades.len();
    let problem = check("7", &broken, 2).await;
    assert_eq!(problem["type"], "/docs/problems#config", "{problem}");
    assert_eq!(net.counters(0).upgrades.len(), dials);
    rested().await;
    let set = listed.clone();
    let (code, shown) = tokio::task::spawn_blocking(move || {
        terminal::run(&["relay", "check", "7"], "", |script| {
            script
                .envs(set)
                .env("NO_COLOR", "1")
                .env("LC_ALL", "C.UTF-8");
        })
    })
    .await
    .unwrap();
    assert_eq!(code, Some(0), "{shown}");
    assert!(
        shown.contains("not written: a collect runs, and it probes this relay itself"),
        "{shown}"
    );
    assert_eq!(class().await, Value::Null);

    let (_, other) = command_env(&db, &net, "other", &[OTHER]).await;
    rested().await;
    let doc = check("7", &other, 0).await;
    assert_eq!(
        (&doc["class"], &doc["stored"]),
        (&json!("paged"), &json!(true))
    );
    assert_eq!(class().await, "paged");
    record::pg(&db, "UPDATE relay_status SET class = NULL; UPDATE relay SET state = 'blocked', health = 'unknown'").await;
    for env in [&listed, &discovered] {
        rested().await;
        let doc = check("7", env, 0).await;
        assert_eq!(
            (&doc["class"], &doc["stored"], &doc["next_probe_ms"]),
            (&json!("paged"), &json!(true), &Value::Null)
        );
        assert_eq!(class().await, "paged");
    }
    drop(lock);
}

// Property: each `REQ` and `NEG-OPEN` of a check adds 1 to `requests_day` of the relay, and each refused answer 1 to
// its word in `refusals_day`: a check of a relay that answers `rate-limited:` adds 1 and pauses its host, so the next
// one opens no socket; a check of one that refuses the upgrade adds 1 and no request. Neither gives a class. Source of
// truth: the requests in the log of the replay relay, its answers, and docs/spec/collect.md#limits, the refusal
// measure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn counts_requests_and_refusals() {
    // The day counters start again at 00:00 UTC: a run that meets it starts again.
    let day = || record::now_ms() / record::DAY;
    loop {
        let started = day();
        let counts = counts().await;
        if day() == started {
            let [served, limited, closed] = counts;
            // the `read` and the three steps
            assert_eq!(served, (4, json!(4), Value::Null));
            assert_eq!(limited, (1, json!(1), json!({ "rate-limited": 1 })));
            assert_eq!(closed, (0, json!(0), json!({ "429": 1 })));
            return;
        }
    }
}

/// The requests that the replay relay parsed, and `requests_day` and `refusals_day` of its row.
type Counts = (usize, Value, Value);

/// The counts of a relay that serves, after one check; of one that answers `rate-limited:`, after two; and of one that
/// answers HTTP 429, after one.
async fn counts() -> [Counts; 3] {
    let db = record::database().await;
    let served = relay(old(5), Class::Paged, None).await;
    let limited = Refusal::RateLimited { per_minute: 0 };
    let limited = relay(old(5), Class::Paged, Some(Hostile::Refuse(limited))).await;
    let closed = Refusal::Upgrade {
        status: 429,
        retry_after_s: None,
        headers: Vec::new(),
    };
    let closed = relay(old(5), Class::Paged, Some(Hostile::Refuse(closed))).await;
    let now = record::now_ms();
    let mut envs = Vec::new();
    let mut relays = Vec::new();
    for (i, net) in [&served, &limited, &closed].into_iter().enumerate() {
        // Each relay on a host of its own: `urls` gives relay 0 of each server the same name.
        let url = urls(net)[0].replace("r0.", &format!("s{i}."));
        let mut env = env(&db, &config(&db, &format!("count-{i}"), &[OTHER], None)).await;
        env.push(("BB_TEST_HOSTS", hosts(std::slice::from_ref(&url))));
        let id = u32::try_from(i).unwrap() + 1;
        relays.push(R::active(id, canonical(&url).unwrap().as_str(), id, "up"));
        envs.push(env);
    }
    record::registry(&db, &relays, now).await;
    let counts = async |relay: i32, net: &Handle| {
        let row = row(&db, relay).await;
        let of = |key: &str| row[key].clone();
        (
            net.counters(0).requests.len(),
            of("requests_day"),
            of("refusals_day"),
        )
    };

    check("1", &envs[0], 0).await;
    let doc = check("2", &envs[1], 1).await;
    assert_eq!(
        (&doc["ok"], &doc["class"]),
        (&json!(false), &Value::Null),
        "{doc}"
    );
    let doc = check("2", &envs[1], 1).await;
    assert_eq!(doc["type"], "/docs/problems#host-paused", "{doc}");
    let doc = check("3", &envs[2], 1).await;
    assert_eq!(
        (&doc["ok"], &doc["steps"]),
        (&json!(false), &json!([])),
        "{doc}"
    );
    assert_eq!(
        doc["no_class"]["type"], "/docs/problems#relay-refused",
        "{doc}"
    );
    [
        counts(1, &served).await,
        counts(2, &limited).await,
        counts(3, &closed).await,
    ]
}

/// `env` with `lines` under `[collect]` of its file.
fn with_lines(env: &mut [(&'static str, String)], lines: &str) {
    let file = &env.iter().find(|(k, _)| *k == "BIGBROTR_CONFIG").unwrap().1;
    let text = std::fs::read_to_string(file).unwrap();
    std::fs::write(
        file,
        text.replacen("[collect]\n", &format!("[collect]\n{lines}\n"), 1),
    )
    .unwrap();
}

/// The `key` of each step of `doc`.
fn of(doc: &Value, key: &str) -> Vec<Value> {
    let steps = doc["steps"].as_array().unwrap();
    steps.iter().map(|s| s[key].clone()).collect()
}

// Property: a relay that refuses a filter with no kinds is asked the known ones, once for the refused step and then for
// each next one, and gets the class of its answers. A relay that asks for a login is asked with the identity key when
// `auth = "on"`: it is `paged`, and its steps say `auth`; with `"off"` it has no class but `live`. The secret key is in
// no output. Source of truth: the replay modes `RefuseOpen` and `AuthReadOwn`, which checks the `AUTH`, and
// docs/spec/collect.md#class, "The second filter".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_steps_are_asked_again() {
    const SECRET: &str = "0202020202020202020202020202020202020202020202020202020202020202";
    let db = record::database().await;
    let nip77 = Class::Nip77(Default::default());
    let net = relay(old(5), nip77, Some(Hostile::RefuseOpen)).await;
    let (url, env) = command_env(&db, &net, "open", &[OTHER]).await;
    let doc = check(&url, &env, 0).await;
    assert_eq!(
        (&doc["class"], &doc["auth_required"]),
        (&json!("nip77"), &json!(false))
    );
    assert_eq!(
        of(&doc, "step"),
        ["live", "live", "nip77", "history"],
        "{doc}"
    );
    assert_eq!(
        of(&doc, "kinds"),
        ["all", "known", "known", "known"],
        "{doc}"
    );
    assert_eq!(of(&doc, "passed"), [false, true, true, true], "{doc}");

    let key = config(&db, "identity-key", &[OTHER], None);
    std::fs::write(&key, SECRET).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o600);
    std::fs::set_permissions(&key, mode).unwrap();
    for (auth, class, last) in [("off", "live", "anon"), ("on", "paged", "auth")] {
        let net = relay(old(5), nip77, Some(Hostile::AuthReadOwn)).await;
        let (url, mut env) = command_env(&db, &net, &format!("auth-{auth}"), &[OTHER]).await;
        with_lines(&mut env, &format!("auth = \"{auth}\""));
        env.push(("BIGBROTR_IDENTITY_KEY_FILE", key.display().to_string()));
        let doc = check(&url, &env, 0).await;
        assert_eq!(
            (&doc["class"], &doc["auth_required"]),
            (&json!(class), &json!(true)),
            "{doc}"
        );
        assert_eq!(of(&doc, "access").last(), Some(&json!(last)), "{doc}");
        // the relay answered, so its refusal is no fault of this host
        let read = &doc["checks"][1];
        assert_eq!(doc["canary"]["ok"], true, "{doc}");
        assert_eq!(
            (&read["type"], &read["status"], &read["reason"]),
            (&json!("read"), &json!("fail"), &json!("auth-required")),
            "{doc}"
        );
        let auths = net.counters(0).auths.len();
        assert_eq!(auths, usize::from(auth == "on"));
        assert!(!doc.to_string().contains(SECRET), "the secret key is shown");
    }
}

// Property: a Tor relay is checked over the proxy when `networks` has `"tor"`. Without it the command dials nothing,
// ends with exit 2 and says which line turns it on; with a proxy that is down it ends with exit 1 and names the proxy,
// not the relay, as the cause. When the relay is silent and there is no other one to ask, the document does not say that
// Tor fails. Source of truth: the port that nothing listens on, then the SOCKS5 server of the tests;
// docs/spec/collect.md#tor.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tor_relay_goes_through_the_proxy() {
    let db = record::database().await;
    let onion = format!("ws://{}d.onion", "a".repeat(55));
    let net = relay(old(5), Class::Paged, None).await;
    let (_, env) = command_env(&db, &net, "no-tor", &[OTHER]).await;
    let doc = check(&onion, &env, 2).await;
    assert!(
        doc["type"].as_str().unwrap().ends_with("#not-applicable"),
        "{doc}"
    );
    assert_eq!(
        doc["fix"],
        json!(["networks = [\"clearnet\", \"tor\"] in [collect]"])
    );

    let (_, mut env) = command_env(&db, &net, "tor", &[OTHER]).await;
    with_lines(&mut env, "networks = [\"clearnet\", \"tor\"]");
    let port = super::common::closed_port();
    env.push(("BIGBROTR_TOR_PROXY", format!("socks5h://127.0.0.1:{port}")));
    let doc = check(&onion, &env, 1).await;
    assert!(
        doc.to_string().contains("tor: proxy not reachable"),
        "{doc}"
    );
    assert!(
        doc["no_class"]["type"]
            .as_str()
            .unwrap()
            .ends_with("#relay-unreachable"),
        "{doc}"
    );
    let open = &doc["checks"][0];
    assert_eq!(
        (&open["type"], &open["status"], &open["reason"]),
        (&json!("open"), &json!("unknown"), &json!("monitor")),
        "{doc}"
    );
    let tor = |doc: &Value| {
        (
            doc["canary"]["tor"].clone(),
            doc["canary"]["tor_asked"].clone(),
        )
    };
    assert_eq!(tor(&doc), (json!(false), Value::Null), "{doc}");

    let proxy = socks::Proxy::to(net.addr(0)).await;
    env.push(("BIGBROTR_TOR_PROXY", proxy.url()));
    let doc = check(&onion, &env, 0).await;
    assert_eq!(doc["class"], "paged", "{doc}");
    assert_eq!(tor(&doc), (json!(true), Value::Null), "{doc}");
    assert!(
        proxy
            .requests()
            .iter()
            .all(|r| format!("ws://{}", r.name) == onion)
    );

    // Tor finds no way to the relay, and there is no other one on Tor to ask
    let mut unreachable = socks::CONNECTED.to_vec();
    unreachable[1] = 4;
    proxy.switch(socks::Play {
        greeting: socks::NO_AUTH.to_vec(),
        reply: Some(unreachable),
        then: socks::Then::Close,
    });
    let doc = check(&onion, &env, 1).await;
    assert_eq!(tor(&doc), (Value::Null, json!(0)), "{doc}");
    let why = &doc["no_class"];
    let detail = why["detail"].as_str().unwrap();
    assert!(
        detail.contains("it is not known whether Tor works"),
        "{detail}"
    );
    assert!(!why["fix"].to_string().contains("docker"), "{why}");
}
