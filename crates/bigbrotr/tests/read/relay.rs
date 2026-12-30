//! How the `relay` commands name a relay, what a command that changes one asks, and every page of
//! its lists (docs/spec/cli.md#grammar, #relay, #output).

use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::SystemTime;

use bigbrotr_replay::{Config, Rate, Server};
use bigbrotr_store::pg::rows::governor::{self, Bulk, Governor, Guard, Live};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use super::common::role::{RELAYS_AT, hosts, urls};
use super::common::schema::validate;
use super::common::terminal;
use super::record::{self, Chk, DAY, HOUR, MIN, R};
use super::{bigbrotr, config, env, pages, problem, text};

/// The relays of the host `nos.lol`, each a relay of its own, and one of another host.
fn registry() -> [R; 4] {
    [
        R::active(17, "wss://nos.lol", 1, "up"),
        R::active(18, "wss://nos.lol:8080", 1, "up"),
        R::active(19, "wss://nos.lol/Inbox", 1, "up"),
        R::active(20, "wss://relay.example.com", 2, "up"),
    ]
}

/// A database with `registry` and rounds of the census, and the environment of a command on it. No census runs, so no
/// relay shows a health (docs/spec/api.md#conventions, "Relay words").
async fn installed() -> (TempDb, Vec<(&'static str, String)>) {
    let db = record::database().await;
    let now = record::now_ms();
    record::registry(&db, &registry(), now).await;
    record::rounds(&db, now - DAY, now).await;
    let file = config(&db, "relay", &["wss://nos.lol"], None);
    let env = env(&db, &file).await;
    (db, env)
}

/// The document that `args` prints with `--json`, without the time of its read.
fn document(args: &[&str], env: &[(&str, String)]) -> Value {
    let out = bigbrotr(&[args, &["--json"]].concat(), env, "");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{args:?}: {}",
        text(&out.stderr)
    );
    let mut doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    doc.as_object_mut().unwrap().remove("as_of_ms");
    doc
}

// Property: a relay that asks for a login in the place of an event is named so, and not as one that nobody checked; its
// refusals are counted by word, those of collect with those of the census. A login that was asked before the relay gave
// something is no wall. A session that is open is not counted yet, and is no 0.
// Source of truth: docs/spec/api.md#res-relay (`refused`, `received`), docs/spec/census.md#sentence and the rows written
// here.
#[tokio::test]
async fn login_wall_is_named() {
    let (db, env) = installed().await;
    let now = record::now_ms();
    let session = async |id: u32, relay: u32, ended: Option<i64>, status: &str, found: u32| {
        let at = |ms: i64| format!("fromUnixTimestamp64Milli({ms})");
        let end = ended.map_or("NULL".to_owned(), at);
        let row = format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, found, missing, status) \
             VALUES ({id}, {relay}, 'anon', 'req', '{{}}', 1, 2, {}, {end}, {found}, 0, '{status}')",
            at(ended.unwrap_or(now) - MIN)
        );
        record::ch(&db, &row).await;
    };
    // 17 asks each time; 18 asked once, and gave three events later; 20 is read now
    for (id, hours) in [(1, 50), (2, 5), (3, 1)] {
        session(id, 17, Some(now - hours * HOUR), "refused_auth", 0).await;
    }
    session(4, 17, Some(now - 9 * DAY), "refused_auth", 0).await;
    session(5, 18, Some(now - 5 * HOUR), "refused_auth", 0).await;
    session(6, 18, Some(now - 2 * HOUR), "ok", 3).await;
    session(7, 20, None, "open", 0).await;
    let rows = [
        record::Chk::census("read", 17, 1, now - 2 * HOUR, "fail").reason("auth-required"),
        record::Chk::census("read", 17, 1, now - 3 * HOUR, "fail").reason("payment-required"),
        record::Chk::census("open", 20, 2, now - 2 * HOUR, "fail")
            .reason("http")
            .http(403),
    ];
    record::checks(&db, &rows).await;

    let wall = document(&["relay", "show", "17"], &env);
    let by = serde_json::json!({ "login": 4, "rate": 0, "payment": 1, "blocked": 0 });
    assert_eq!(wall["refused"]["by"], by);
    assert_eq!(wall["refused"]["login_ms"], now - HOUR);
    let shown = pages::printed(&["relay", "show", "17"], &env);
    let answer = shown.lines().next().unwrap();
    assert!(answer.contains("asks for a login (NIP-42)"), "{shown}");
    assert!(!shown.contains("not checked yet"), "{shown}");
    assert!(shown.contains("in 7 d: login 4, payment 1"), "{shown}");

    let gave = document(&["relay", "show", "18"], &env);
    assert_eq!(gave["refused"]["login_ms"], Value::Null);
    assert_eq!(gave["refused"]["by"]["login"], 1);
    let gave = pages::printed(&["relay", "show", "18"], &env);
    assert!(!gave.contains("asks for a login"), "{gave}");

    let open = document(&["relay", "show", "20"], &env);
    assert_eq!(open["received"]["open_sessions"], 1);
    assert_eq!(open["refused"]["by"]["blocked"], 1);
    let open = pages::printed(&["relay", "show", "20"], &env);
    let received = open.lines().find(|l| l.starts_with("received")).unwrap();
    assert_eq!(received, "received\t1 session is open, not counted yet");
}

// relay::open_session_is_counted. Property: what a relay sent in a session that is still open counts, in the document
// and on the screen: 10 events of a session that ended and 5 of an open one are 15. Before collect wrote a number of the
// open session the count is 10, and the session is named as not counted. The number that the row still has of a session
// that ended counts nothing. Source of truth: the rows written here, and docs/spec/api.md#res-relay (`received`).
#[tokio::test]
async fn open_session_is_counted() {
    let (db, env) = installed().await;
    let now = record::now_ms();
    for (id, ended, status, found) in [(1, true, "ok", 10), (2, false, "open", 0)] {
        let at = |ms: i64| format!("fromUnixTimestamp64Milli({ms})");
        let row = format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, found, missing, status) \
             VALUES ({id}, 18, 'anon', 'live', '{{}}', 1, 0, {}, {}, {found}, 0, '{status}')",
            at(now - HOUR),
            if ended {
                at(now - MIN)
            } else {
                "NULL".to_owned()
            },
        );
        record::ch(&db, &row).await;
    }
    let received = || {
        let doc = document(&["relay", "show", "18"], &env)["received"].take();
        ["last_24h", "total", "open_sessions"].map(|key| doc[key].as_u64().unwrap())
    };
    let shown = || {
        let shown = pages::printed(&["relay", "show", "18"], &env);
        shown.contains("session is open, not counted yet")
    };
    assert_eq!((received(), shown()), ([10, 10, 1], true));
    let status = "INSERT INTO relay_status (relay, at, socket, attempts, open_found) \
                  VALUES (18, now(), 'connected', 0, '{\"1\": 7, \"2\": 5}') \
                  ON CONFLICT (relay) DO UPDATE SET open_found = EXCLUDED.open_found";
    record::pg(&db, status).await;
    assert_eq!((received(), shown()), ([15, 15, 0], false));
}

// Property: with `auth = "on"` a relay lets the identity key read: its live session behind the login is open, and
// the census, which has no key, is asked for a login at each round. The page does not say that nothing can be read, nor
// that the relay does not let the key read. Source of truth: the rows written here; docs/spec/api.md#res-relay
// (`login_ms`).
#[tokio::test]
async fn a_key_that_reads_is_no_wall() {
    let (db, mut env) = installed().await;
    let now = record::now_ms();
    for (id, access, method, started, ended, status) in [
        (
            1,
            "anon",
            "live",
            now - 5 * HOUR - 1_000,
            Some(now - 5 * HOUR),
            "refused_auth",
        ),
        (2, "auth", "live", now - 5 * HOUR, None, "open"),
    ] {
        let at = |ms: i64| format!("fromUnixTimestamp64Milli({ms})");
        let end = ended.map_or("NULL".to_owned(), at);
        let row = format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, found, missing, status) \
             VALUES ({id}, 17, '{access}', '{method}', '{{}}', 1, 2, {}, {end}, 0, 0, '{status}')",
            at(started)
        );
        record::ch(&db, &row).await;
    }
    let read = record::Chk::census("read", 17, 1, now - 10 * MIN, "fail").reason("auth-required");
    record::checks(&db, &[read]).await;
    let file = &mut env
        .iter_mut()
        .find(|(k, _)| *k == "BIGBROTR_CONFIG")
        .unwrap()
        .1;
    let text = std::fs::read_to_string(&*file).unwrap();
    let on = text.replacen("[collect]\n", "[collect]\nauth = \"on\"\n", 1);
    assert_ne!(on, text);
    *file = file.replace(".toml", "-auth.toml");
    std::fs::write(&*file, on).unwrap();
    let doc = document(&["relay", "show", "17"], &env);
    let shown = pages::printed(&["relay", "show", "17"], &env);
    assert_eq!(doc["refused"]["login_ms"], Value::Null, "{shown}");
    assert!(!shown.contains("nothing can be read without it"), "{shown}");
    assert!(!shown.contains("does not let read"), "{shown}");
}

// Property: a relay is named by its URL, its host (`host[:port][/path]`, read as `wss://`, the host in any case) or
// its number, and each form gives the document of the same relay, and names the same relay to `query`: another port or
// path is another relay, never a guess among the relays of a host. A number of no relay, one with more digits than a
// number can have, and the number of the pseudo relay of an import exit 4 as a URL of no relay does; a text of no form
// exits 2, and `://` in a path makes no scheme. `relay add` takes the bare host too. Source of truth:
// docs/spec/cli.md#grammar and #exit-codes, docs/spec/census.md#url-rules, and the rows written here.
#[tokio::test]
async fn reference_forms() {
    let (db, env) = installed().await;
    record::pg(
        &db,
        "INSERT INTO relay (id, url, norm_version, host, network, state, health, state_at, discovered_at, \
           discovered_source) OVERRIDING SYSTEM VALUE \
         VALUES (30, 'import:7', 1, NULL, 'import', 'active', 'unknown', now(), now(), 'import:7')",
    )
    .await;
    for (names, url, id) in [
        (
            &[
                "wss://nos.lol",
                "nos.lol",
                "NOS.lol/",
                " Nos.Lol:443 ",
                "17",
                " 17 ",
                "0017",
            ][..],
            "wss://nos.lol",
            17,
        ),
        (&["nos.lol:8080", "18"][..], "wss://nos.lol:8080", 18),
        (&["NOS.LOL/Inbox/", "19"][..], "wss://nos.lol/Inbox", 19),
    ] {
        let docs: Vec<Value> = names
            .iter()
            .map(|name| document(&["relay", "show", name], &env))
            .collect();
        assert_eq!(docs[0]["relay"], url);
        assert_eq!(docs[0]["relay_id"], id);
        for (doc, name) in docs.iter().zip(names) {
            assert_eq!(doc, &docs[0], "{name}");
            // the citation names the relay that `query` read
            let count = document(&["query", "--relay", name, "--count"], &env);
            let cite = count["cite"].as_str().unwrap();
            assert!(
                cite.contains(&format!(" · count on {url} · ")),
                "{name}: {cite}"
            );
        }
    }
    for name in [
        "999999",
        "0",
        "30",
        "99999999999999999999",
        "nos.lol/inbox",
        "nos.lol:8081",
        "ws://nos.lol",
    ] {
        for command in [["relay", "show"], ["relay", "unblock"]] {
            let out = bigbrotr(&[command[0], command[1], name, "--json"], &env, "");
            assert_eq!(out.status.code(), Some(4), "{command:?} {name}");
            assert_eq!(
                problem(&out),
                "/docs/problems#not-found",
                "{command:?} {name}"
            );
        }
    }
    for name in [
        "",
        " ",
        "https://nos.lol",
        "nos lol",
        "127.0.0.1",
        "nos.lol:99999",
    ] {
        let out = bigbrotr(&["relay", "show", "--json", "--", name], &env, "");
        assert_eq!(
            out.status.code(),
            Some(2),
            "{name:?}: {}",
            text(&out.stderr)
        );
        assert_eq!(problem(&out), "/docs/problems#relay-url", "{name:?}");
    }
    let doc = document(
        &["relay", "show", "nos.lol/Inbox?next=https://x.example"],
        &env,
    );
    assert_eq!(doc["relay_id"], 19);

    let out = bigbrotr(
        &["relay", "normalize", "nos.lol/Inbox/", "--json"],
        &env,
        "",
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["items"][0]["relay"], "wss://nos.lol/Inbox", "{doc}");
}

// Property: `relay show`, `relay block`, `relay unblock` and the question of `relay block` print the canonical URL and
// the number of the relay, for each way to name it, and `relay show` prints what collect does with the relay now: here
// its row says `connected`, and no collect has given a tick.
// Source of truth: docs/spec/cli.md#grammar ("the answer prints the canonical URL and the number") and the rows written
// here.
#[tokio::test]
async fn header_names_url_and_number() {
    let (db, _) = installed().await;
    let file = config(&db, "relay-header", &["wss://nos.lol:8080"], None);
    let env = env(&db, &file).await;
    record::status(&db, 18, ("connected", record::now_ms()), None, None).await;
    let first = |out: String| out.lines().next().unwrap_or_default().to_owned();
    let run = |args: &[&str], env: &[(&str, String)]| {
        let out = bigbrotr(args, env, "");
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
        text(&out.stdout)
    };
    for name in ["NOS.lol:8080/", "18"] {
        let show = run(&["relay", "show", name], &env);
        assert!(
            show.starts_with(
                "answer\tThis relay is not checked by this installation. Collect has not started yet: it reads no relay.\n\
                 fix\tdocker compose up -d --no-recreate collect\n"
            ),
            "{show}"
        );
        assert!(
            show.contains("\nrelay\twss://nos.lol:8080\t18\tclearnet"),
            "{show}"
        );
        assert!(show.contains("\nlive\tsocket connected\t"), "{show}");
        let (code, question) = terminal::run(&["relay", "block", name], "", |script| {
            script.envs(env.iter().map(|(k, v)| (*k, v)));
        });
        assert_eq!(code, Some(2), "{question}");
        assert_eq!(
            first(question),
            "Block wss://nos.lol:8080 (relay 18, active)?"
        );
    }
    let block = first(run(&["relay", "block", "18", "--confirm=nos.lol"], &env));
    assert_eq!(
        block,
        "ok wss://nos.lol:8080 · relay 18 · blocked (was active)"
    );
    // no role runs, so nothing checks it now
    let unblock = first(run(&["relay", "unblock", "18"], &env));
    assert_eq!(
        unblock,
        "ok wss://nos.lol:8080 · relay 18 · active · unblocked"
    );
    // the relay was active: nothing says that it gave no answer
    let show = run(&["relay", "show", "18"], &env);
    assert!(
        !show.contains("answer for days") && !show.contains("does not answer"),
        "{show}"
    );
}

/// Collect ticks now, or gave its last tick two minutes ago.
async fn collect(db: &TempDb, runs: bool) {
    let at = record::now_ms() - if runs { 0 } else { 2 * MIN };
    let row = Governor {
        at: SystemTime::now(),
        credit: 1,
        cap: 1,
        live: Live::Reading,
        bulk: Bulk::MayStart,
        guard: Guard::None,
        p: None,
        m: None,
        l: None,
        delayed: 0,
        rejected: 0,
        disk_free: 1,
        wanted: 0,
        reason: "calm".to_owned(),
        stages: json!({ "collect": { "at_ms": at } }),
    };
    governor::upsert(db.postgres(), &row).await.unwrap();
}

// Property: `relay unblock` says who asks the relay next, and only what is so: collect where it runs and the relay is
// active, else the census where it runs; with neither, or with the relay out of the list of `[collect] relays`, that
// nothing asks it. A relay that is not blocked has no next one. Source of truth: docs/spec/census.md#cadence
// ("Unblocked") and docs/spec/cli.md#relay; the rows written here.
#[tokio::test]
async fn unblock_says_who_asks() {
    let (db, _) = installed().await;
    let listed = ["wss://nos.lol:8080", "wss://relay.example.com"];
    let file = config(&db, "relay-unblock", &listed, None);
    let env = env(&db, &file).await;
    let unblocked = async |id: u32, was: &str| {
        let sql = format!(
            "UPDATE relay SET state = 'blocked' WHERE id = {id}; \
             INSERT INTO relay_state_log (relay, at, from_state, to_state, reason) \
             VALUES ({id}, now(), '{was}', 'blocked', 'relay-block')"
        );
        db.postgres().batch_execute(&sql).await.unwrap();
        let doc = document(&["relay", "unblock", &id.to_string()], &env);
        assert_eq!(
            (&doc["state"], &doc["changed"]),
            (&json!(was), &json!(true))
        );
        doc["next"].clone()
    };
    assert_eq!(unblocked(18, "active").await, "not_running");
    collect(&db, false).await;
    assert_eq!(unblocked(18, "active").await, "not_running");
    collect(&db, true).await;
    assert_eq!(unblocked(18, "active").await, "collect");
    // collect reads no dormant relay
    assert_eq!(unblocked(18, "dormant").await, "not_running");
    // a census that was killed leaves its row
    let killed = "INSERT INTO role_status VALUES ('census', now() - interval '1 hour', 'running', now(), '{}')";
    db.postgres().batch_execute(killed).await.unwrap();
    assert_eq!(unblocked(18, "dormant").await, "not_running");
    let runs = "UPDATE role_status SET at = now() WHERE role = 'census'";
    db.postgres().batch_execute(runs).await.unwrap();
    assert_eq!(unblocked(18, "dormant").await, "census");
    assert_eq!(unblocked(20, "active").await, "collect");
    collect(&db, false).await;
    assert_eq!(unblocked(20, "active").await, "census");
    assert_eq!(unblocked(19, "active").await, "not_listed");

    let again = document(&["relay", "unblock", "18"], &env);
    assert_eq!(
        (&again["changed"], &again["next"]),
        (&json!(false), &Value::Null)
    );
    let text = pages::printed(&["relay", "unblock", "18"], &env);
    assert!(
        text.contains("dormant, not blocked: nothing changed"),
        "{text}"
    );
}

// Property: `relay show` of a relay that collect does not read says why in its first sentence and exits 0; a URL that a
// discovery named and the census has not checked exits 4 with the command that checks it, not with the one that adds it.
// Such a URL can be blocked as one that nobody named: the plan and the question come before anything is written. Source of
// truth: docs/spec/cli.md#relay and docs/spec/census.md#life-cycle, and the rows written here.
#[tokio::test]
async fn show_says_why_a_relay_is_not_read() {
    let (db, env) = installed().await;
    let asleep = "INSERT INTO relay_state_log (relay, at, from_state, to_state, health, round_outcome, reason, round) \
                  VALUES (20, now() - interval '3 days', 'active', 'dormant', 'unknown', 'failed', 'down-7d', 1)";
    db.postgres().batch_execute(asleep).await.unwrap();
    for (id, change, says) in [
        (18, "state = 'blocked'", "blocked"),
        (19, "state = 'alias', alias_of = 17", "another address"),
        (20, "state = 'dormant'", "gave no answer for days"),
    ] {
        let sql = format!("UPDATE relay SET {change} WHERE id = {id}");
        db.postgres().batch_execute(&sql).await.unwrap();
        let out = bigbrotr(&["relay", "show", &id.to_string()], &env, "");
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        let show = text(&out.stdout);
        let answer = show.lines().next().unwrap();
        assert!(
            answer.starts_with("answer\t") && answer.contains(says) && !answer.contains("up -d"),
            "{answer}"
        );
    }
    // A user took it back, and no census measures it: it was checked before, for months.
    let back = "INSERT INTO relay_state_log (relay, at, from_state, to_state, health, reason) \
                VALUES (20, now() - interval '1 hour', 'blocked', 'dormant', 'unknown', 'relay-unblock')";
    db.postgres().batch_execute(back).await.unwrap();
    let show = text(&bigbrotr(&["relay", "show", "20"], &env, "").stdout);
    let answer = "answer\tThis relay is not checked by this installation.\n";
    assert!(show.starts_with(answer), "{show}");
    let url = "wss://added.example.org/e";
    let waits = "INSERT INTO candidate \
                   (url, network, discovered_at, discovered_source, last_mentioned_at, status) \
                 VALUES ($1, 'clearnet', now(), 'event', now(), 'waiting')";
    db.postgres().execute(waits, &[&url]).await.unwrap();
    for (of, says, fix) in [
        (url, "has not checked this URL yet", "check"),
        ("wss://added.example.org/f", "no relay with this URL", "add"),
    ] {
        let out = bigbrotr(&["relay", "show", of], &env, "");
        let said = text(&out.stderr);
        assert_eq!(
            (out.status.code(), text(&out.stdout).as_str()),
            (Some(4), "")
        );
        assert!(said.contains(says), "{said}");
        assert!(
            said.contains(&format!("\n    bigbrotr relay {fix} {of}\n")),
            "{said}"
        );
        let plan = document(&["relay", "block", of, "--dry-run"], &env);
        assert_eq!(
            (&plan["relay"], &plan["was"], &plan["relay_id"]),
            (&json!(of), &json!("unknown"), &Value::Null)
        );
        let (code, question) = terminal::run(&["relay", "block", of], "", |script| {
            script.envs(env.iter().map(|(k, v)| (*k, v)));
        });
        assert_eq!(code, Some(2), "{question}");
        let asks = format!("Block {of} (no relay of the registry)?");
        assert_eq!(question.lines().next(), Some(asks.as_str()), "{question}");
    }
}

// Property (`relay::the_rounds_agree`): the rows `limited` and `rounds` count the same rounds, those of the census: a new
// connection of collect that failed while its live socket got answers is in neither, and one of the census in both.
// Source of truth: docs/spec/api.md#res-relay (`limited`, `open_success`) and the rows written here.
#[tokio::test]
async fn the_rounds_agree() {
    let (db, env) = installed().await;
    let now = record::now_ms();
    let limited = |at: i64, method: u8| {
        let open = Chk::census("open", 17, 1, at + MIN, "fail").reason("timeout");
        let live = Chk::live(17, 1, at, at + 4 * MIN);
        [Chk { method, ..open }, live]
    };
    let rows = [
        limited(now - 9 * HOUR, 128),
        limited(now - 8 * HOUR, 128),
        limited(now - 7 * HOUR, 1),
    ];
    record::checks(&db, &rows.concat()).await;
    let doc = document(&["relay", "show", "17"], &env);
    let counts = |field: &str| doc[field]["limited"].clone();
    assert_eq!(doc["limited"]["count"], 1, "{}", doc["limited"]);
    assert_eq!(counts("open_success"), 1, "{}", doc["open_success"]);
    let shown = text(&bigbrotr(&["relay", "show", "17"], &env, "").stdout);
    let row = |label: &str| shown.lines().find(|l| l.starts_with(label)).unwrap();
    assert!(row("limited\t").contains("1 round in 24"), "{shown}");
    assert!(row("rounds\t").contains("\t1 limited"), "{shown}");
}

// Property: `relay check` of a replay relay finds its class: the text holds the class, `--json` prints
// `bigbrotr.relay.probe/1` with the number of the relay, or null for a URL of no relay, and the number names the relay
// too. The earlier name `relay probe` exits 2. Source of truth: docs/spec/collect.md#class (the class of a relay that
// answers `NEG-OPEN`), docs/spec/cli.md#rules ("no name has a second, hidden one"), and the relay that this test
// runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn check_replaces_probe() {
    let db = record::database().await;
    let net = Server::spawn_on(
        RELAYS_AT,
        Config {
            corpus: Vec::new(),
            relays: 1,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        },
    )
    .await
    .unwrap();
    let listed = urls(&net);
    let mut env = env(
        &db,
        &config(&db, "check", &["wss://listed.example.net"], None),
    )
    .await;
    env.push(("BB_TEST_HOSTS", hosts(&listed)));
    let doc = document(&["relay", "check", &listed[0]], &env);
    assert_eq!(doc["format"], "bigbrotr.relay.probe/1");
    assert_eq!(doc["class"], "nip77", "{doc}");
    assert_eq!(doc["relay_id"], Value::Null, "{doc}");

    let url = bigbrotr_core::url::canonical(&listed[0]).unwrap();
    record::registry(
        &db,
        &[R::active(7, url.as_str(), 1, "up")],
        record::now_ms(),
    )
    .await;
    let doc = document(&["relay", "check", "7"], &env);
    assert_eq!(
        (&doc["relay"], &doc["relay_id"]),
        (&url.as_str().into(), &7.into())
    );
    let out = bigbrotr(&["relay", "check", "7"], &env, "");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let shown = text(&out.stdout);
    assert!(
        shown.starts_with(&format!("{url}\t7\tclearnet\tnip77\t")),
        "{shown}"
    );

    let out = bigbrotr(&["relay", "probe", &listed[0]], &env, "");
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
}

/// The registry rows that `relay block` can write: each relay with its state and the time of its last change, and the
/// rows of the log and of the candidates.
async fn registry_rows(db: &TempDb) -> (Vec<(String, String, String)>, i64, i64) {
    let relays = db
        .postgres()
        .query(
            "SELECT url, state::text, state_at::text FROM relay ORDER BY id",
            &[],
        )
        .await
        .unwrap();
    let counts = db
        .postgres()
        .query_one(
            "SELECT (SELECT count(*) FROM relay_state_log), (SELECT count(*) FROM candidate)",
            &[],
        )
        .await
        .unwrap();
    (
        relays
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect(),
        counts.get(0),
        counts.get(1),
    )
}

// Property: outside a terminal `relay block` with no confirmation exits 2 and prints the whole command that goes on,
// with the canonical URL whatever named the relay; so does a confirmation that names another host. `--dry-run` prints
// what the block ends, with the open sockets and the copies of the relay, and like each refusal it changes no
// registry row. A URL of no relay is said to be one, and a URL that a shell would read is quoted. On a terminal the
// host typed at the prompt blocks. `--confirm` takes the URL too, with no ClickHouse. A second block changes nothing.
// Source of truth: docs/spec/cli.md#relay and #rules, the rows read here, and the sessions written here (2 open, 3
// copies in a closed one).
#[tokio::test]
async fn block_refusal_and_dry_run() {
    let (db, env) = installed().await;
    let now = record::now_ms();
    let columns =
        "INSERT INTO sessions (id, relay, started, ended, method, status, t_from, t_to, found)";
    for (id, method, status, found) in [
        (1, "live", "open", 0),
        (2, "req", "open", 0),
        (3, "req", "ok", 3),
    ] {
        record::ch(
            &db,
            &format!(
                "{columns} VALUES ({id}, 17, fromUnixTimestamp64Milli({}), {}, '{method}', '{status}', 0, 0, {found})",
                now - HOUR,
                if status == "open" {
                    "fromUnixTimestamp64Milli(0)".to_owned()
                } else {
                    format!("fromUnixTimestamp64Milli({})", now - HOUR / 2)
                },
            ),
        )
        .await;
    }
    let before = registry_rows(&db).await;
    let command = "bigbrotr relay block wss://nos.lol --confirm=nos.lol";
    for args in [
        &["wss://nos.lol"][..],
        &["nos.lol"],
        &["17"],
        &["wss://nos.lol", "--confirm=relay.example.com"],
        &["wss://nos.lol", "--confirm=wss://nos.lol/"],
        &["wss://nos.lol", "--confirm=17"],
    ] {
        let out = bigbrotr(&[&["relay", "block"], args].concat(), &env, "");
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let said = text(&out.stderr);
        assert!(
            said.lines().any(|l| l.trim() == command),
            "{args:?}: {said}"
        );
        assert_eq!(text(&out.stdout), "", "{args:?}");
        assert_eq!(registry_rows(&db).await, before, "{args:?}");
    }

    let out = bigbrotr(&["relay", "block", "17", "--dry-run"], &env, "");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "Block wss://nos.lol (relay 17, active)?\n\
         collect closes its 2 sockets at its next registry read.\n\
         census stops checking it; nothing new is stored from it.\n\
         Its 3 copies in all sessions stay in the record.\n\
         dry run: nothing was changed; to block it:\n  bigbrotr relay block wss://nos.lol\n"
    );
    let doc = document(&["relay", "block", "nos.lol", "--dry-run"], &env);
    assert_eq!(
        doc,
        serde_json::json!({
            "format": "bigbrotr.relay.block/1", "ok": true, "relay": "wss://nos.lol", "relay_id": 17, "was": "active",
            "changed": false, "dry_run": true, "plan": {"health": null, "sockets": 2, "received": 3}
        })
    );
    let out = bigbrotr(
        &["relay", "block", "new.example/$(id)", "--dry-run"],
        &env,
        "",
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "Block wss://new.example/$(id) (no relay of the registry)?\n\
         It enters the registry as blocked, so discovery skips it.\n\
         dry run: nothing was changed; to block it:\n  bigbrotr relay block 'wss://new.example/$(id)'\n"
    );
    assert_eq!(registry_rows(&db).await, before);

    let typed = |answer: &str| {
        terminal::run(&["relay", "block", "relay.example.com"], answer, |script| {
            script.envs(env.iter().map(|(k, v)| (*k, v)));
        })
    };
    let (code, said) = typed("nos.lol\n");
    assert_eq!(code, Some(2), "{said}");
    assert_eq!(registry_rows(&db).await, before);
    let (code, said) = typed("relay.example.com\n");
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("Type the host to confirm: "), "{said}");
    let postgres_alone: Vec<(&str, String)> = env
        .iter()
        .map(|(name, value)| match *name {
            // Nothing answers there.
            "BIGBROTR_CLICKHOUSE_URL" => (*name, "http://bigbrotr:bigbrotr@127.0.0.1:9".to_owned()),
            _ => (*name, value.clone()),
        })
        .collect();
    let block = ["relay", "block", "17", "--confirm=wss://nos.lol", "--json"];
    for (was, changed) in [("active", true), ("blocked", false)] {
        let out = bigbrotr(&block, &postgres_alone, "");
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            (&doc["was"], &doc["changed"]),
            (&was.into(), &changed.into())
        );
    }
    let states: Vec<(String, String)> = registry_rows(&db)
        .await
        .0
        .into_iter()
        .map(|(url, state, _)| (url, state))
        .collect();
    let state = |url: &str| states.iter().find(|(u, _)| u == url).unwrap().1.clone();
    assert_eq!(state("wss://nos.lol"), "blocked");
    assert_eq!(state("wss://relay.example.com"), "blocked");
    assert_eq!(state("wss://nos.lol:8080"), "active");
}

const INBOX: &str = "wss://nos.lol/Inbox";
const ROOT: &str = "wss://nos.lol";

// cli::alias_refusals. Property: each of these changes no registry row. Outside a terminal `relay alias` with no
// confirmation, or with one that names another host, exits 2 and prints the whole command that goes on. With it: a target
// on another host or port, the `ws` address of a `wss` one (the error line of the specification), the address itself, a
// target that is an alias, an address that is an alias already or is blocked, and `--none` of a relay that is no alias
// exit 2; an address or a target of no relay exits 4. With no ClickHouse nothing is written either. Source of truth:
// docs/spec/cli.md#relay and docs/spec/census.md#scheme-pair, the rows read here.
#[tokio::test]
async fn alias_refusals() {
    let (db, env) = installed().await;
    record::pg(
        &db,
        "UPDATE relay SET state = 'blocked', health = 'unknown' WHERE id = 20; \
         INSERT INTO relay (url, norm_version, host, network, state, health, state_at, discovered_at, discovered_source, \
           alias_of, alias_method, alias_at) \
         VALUES ('wss://nos.lol/copy', 1, 1, 'clearnet', 'alias', 'unknown', now(), now(), 'seed', 17, 'operator', now())",
    )
    .await;
    let before = registry_rows(&db).await;
    let copy = "wss://nos.lol/copy";
    let refused = |url: &str, to: &[&str], confirm: Option<&str>, env: &[(&str, String)]| {
        let confirm = confirm.map(|name| format!("--confirm={name}"));
        let mut args = vec!["relay", "alias", url];
        args.extend(to);
        args.extend(confirm.as_deref());
        let out = bigbrotr(&args, env, "");
        assert_eq!(text(&out.stdout), "", "{args:?}");
        (out.status.code().unwrap(), text(&out.stderr))
    };
    let whole = format!("    bigbrotr relay alias {INBOX} --of {ROOT} --confirm={INBOX}");
    for given in [None, Some("relay.example.com"), Some("19")] {
        let (code, said) = refused(INBOX, &["--of", ROOT], given, &env);
        assert_eq!(code, 2, "{given:?}: {said}");
        assert!(said.lines().any(|line| line == whole), "{said}");
    }
    let none = "wss://nos.lol/none";
    let port = "wss://nos.lol:8080";
    for (url, to, code, line) in [
        (
            INBOX,
            &["--of", "wss://relay.example.com"][..],
            2,
            "error: an alias and its target are on one scheme, host and port",
        ),
        (
            port,
            &["--of", ROOT],
            2,
            "error: an alias and its target are on one scheme, host and port",
        ),
        (
            ROOT,
            &["--of", "ws://nos.lol"],
            2,
            "error: in a scheme pair the target is the wss address: bigbrotr relay alias ws://nos.lol --of wss://nos.lol",
        ),
        (
            ROOT,
            &["--of", ROOT],
            2,
            "error: an address is no alias of itself",
        ),
        (
            INBOX,
            &["--of", copy],
            2,
            "error: the target is an alias itself",
        ),
        (
            copy,
            &["--of", ROOT],
            2,
            "error: the address is an alias already",
        ),
        (
            "wss://relay.example.com",
            &["--of", "wss://relay.example.com/x"],
            4,
            "error: not found: no relay with this URL in the registry",
        ),
        (INBOX, &["--none"], 2, "error: the address is no alias"),
        (
            none,
            &["--of", ROOT],
            4,
            "error: not found: no relay with this URL in the registry",
        ),
        (
            INBOX,
            &["--of", none],
            4,
            "error: not found: no relay with this URL in the registry",
        ),
        (
            none,
            &["--none"],
            4,
            "error: not found: no relay with this URL in the registry",
        ),
    ] {
        let (found, said) = refused(url, to, Some(url), &env);
        assert_eq!(
            (found, said.lines().next()),
            (code, Some(line)),
            "{url} {to:?}: {said}"
        );
        assert_eq!(registry_rows(&db).await, before, "{url} {to:?}");
    }
    record::pg(
        &db,
        "UPDATE relay SET url = 'wss://nos.lol/shut' WHERE id = 20",
    )
    .await;
    let before = registry_rows(&db).await;
    let shut = "wss://nos.lol/shut";
    let (code, said) = refused(shut, &["--of", ROOT], Some(shut), &env);
    assert_eq!(code, 2, "{said}");
    assert!(
        said.contains("wss://nos.lol/shut is blocked; nothing was changed"),
        "{said}"
    );
    let postgres_alone: Vec<(&str, String)> = env
        .iter()
        .map(|(name, value)| match *name {
            // Nothing answers there.
            "BIGBROTR_CLICKHOUSE_URL" => (*name, "http://bigbrotr:bigbrotr@127.0.0.1:9".to_owned()),
            _ => (*name, value.clone()),
        })
        .collect();
    let (code, said) = refused(INBOX, &["--of", ROOT], Some(INBOX), &postgres_alone);
    assert_eq!(code, 1, "{said}");
    assert_eq!(registry_rows(&db).await, before);
}

// Property: `relay alias --of` makes the address an alias with the reason `operator`, `--none` a relay of its own again;
// each says the version of the relay map that the next day pass writes, or, when the loaded map holds the decision
// already, that version. On a terminal the question names both relays and the copies of the address, the address typed
// goes on, and another word changes nothing. Source of truth: docs/spec/cli.md#relay, the log rows and the
// sessions written here (3 copies).
#[tokio::test]
async fn alias_and_undo() {
    let (db, env) = installed().await;
    let now = record::now_ms();
    record::ch(
        &db,
        &format!(
            "INSERT INTO sessions (id, relay, started, ended, method, status, t_from, t_to, found) \
             VALUES (1, 19, fromUnixTimestamp64Milli({}), fromUnixTimestamp64Milli({}), 'req', 'ok', 0, 0, 3)",
            now - HOUR,
            now - HOUR / 2
        ),
    )
    .await;
    let before = registry_rows(&db).await;
    let typed = |args: &[&str], answer: &str| {
        terminal::run(
            &[&["relay", "alias", INBOX], args].concat(),
            answer,
            |script| {
                script.envs(env.iter().map(|(k, v)| (*k, v)));
            },
        )
    };
    let (code, said) = typed(&["--of", ROOT], "wss://nos.lol/other\n");
    assert_eq!(code, Some(2), "{said}");
    assert_eq!(registry_rows(&db).await, before);
    // A line of the text ends between two words.
    let one = |said: String| said.split_whitespace().collect::<Vec<_>>().join(" ");
    let (code, said) = typed(&["--of", ROOT], &format!("{INBOX}\n"));
    let said = one(said);
    assert_eq!(code, Some(0), "{said}");
    for line in [
        "Make wss://nos.lol/Inbox (relay 19, active) an alias of wss://nos.lol (relay 17)?",
        "Its 3 copies in all sessions stay in the record and count under wss://nos.lol from the next relay map.",
        "Type the address to confirm: ",
        "wss://nos.lol/Inbox is an alias of wss://nos.lol now",
        "the counts say it from the next day pass · relay map version 1",
        "undo bigbrotr relay alias wss://nos.lol/Inbox --none",
    ] {
        assert!(said.contains(line), "{line}: {said}");
    }
    let (code, said) = typed(&["--none"], &format!("{INBOX}\n"));
    let said = one(said);
    assert_eq!(code, Some(0), "{said}");
    for line in [
        "Make wss://nos.lol/Inbox (relay 19, alias of wss://nos.lol) a relay of its own again?",
        // No day pass wrote the first decision.
        "wss://nos.lol/Inbox is a relay of its own again relay 19 · active",
        "the counts say it already · relay map version 0",
    ] {
        assert!(said.contains(line), "{line}: {said}");
    }
    let doc = document(
        &["relay", "alias", INBOX, "--of", ROOT, "--confirm=nos.lol"],
        &env,
    );
    assert_eq!(
        doc,
        serde_json::json!({
            "format": "bigbrotr.relay.alias/1", "ok": true, "relay": INBOX, "relay_id": 19, "state": "alias", "was": "active",
            "alias_of": ROOT, "map_version": 1, "map_loaded": false
        })
    );
    let log = "SELECT concat_ws(' ', from_state, to_state, alias_of, reason) FROM relay_state_log WHERE relay = 19 ORDER BY at";
    let log = db.postgres().query(log, &[]).await.unwrap();
    let log: Vec<String> = log.iter().map(|row| row.get(0)).collect();
    assert_eq!(
        log,
        [
            "active alias 17 operator",
            "alias active operator",
            "active alias 17 operator"
        ]
    );
}

// Property: `relay normalize` names each rule that changed a URL in words with its number, in rule order: the two of
// the example of the specification, and each other rule once. Source of truth: docs/spec/cli.md#relay
// and the table of docs/spec/census.md#url-rules; the canonical forms worked by hand.
#[test]
fn normalize_in_words() {
    for (url, line) in [
        (
            "wss://Relay.Example.org/",
            "wss://relay.example.org\tclearnet\tlower case (R2)\tno final slash (R7)",
        ),
        (
            "WSS://Relay.Example.COM:443//nostr/?token=abc#x",
            "wss://relay.example.com/nostr\tclearnet\tlower case (R2)\tno default port (R6)\tpath resolved (R7)\t\
             no query, no fragment (R8)",
        ),
        (
            " wss://relay.example.com./a/../b ",
            "wss://relay.example.com/b\tclearnet\tno outer spaces (R1)\thost in canonical form (R4)\tpath resolved (R7)",
        ),
        (
            "wss://nwc.example.com/k7v2q9m4x1z8c3b6n0p5r2t7w9y3ad/",
            "wss://nwc.example.com/k7v2q9m4x1z8c3b6n0p5r2t7w9y3ad\tclearnet\tno final slash (R7)\t\
             secret path, never published (R11)",
        ),
        ("wss://nos.lol", "wss://nos.lol\tclearnet"),
    ] {
        let out = bigbrotr(&["relay", "normalize", url], &[], "");
        assert_eq!(out.status.code(), Some(0), "{url}: {}", text(&out.stderr));
        assert_eq!(text(&out.stdout), format!("{line}\n"), "{url}");
    }
    let (code, shown) = terminal::run(
        &["relay", "normalize", "wss://Relay.Example.org/"],
        "",
        |_| {},
    );
    assert_eq!(code, Some(0), "{shown}");
    assert!(
        shown.contains("lower case (R2) · no final slash (R7)"),
        "{shown}"
    );
}

// Property: `relay list --all` gives each of 250 relays once: as URLs with `-q`, as 3 page documents with `--json
// --limit 100`, as rows in a pipe, and on a terminal as one table with one header and one footer. A count that is an
// exact multiple of the page has no empty page at the end, a list with no row is one page, and the `next` of a page of
// the walk is the cursor of the same page by hand. A cursor of another list exits 2. Source of truth:
// docs/spec/cli.md#output and docs/spec/api.md#pagination, and the 250 relays written here.
#[tokio::test]
async fn list_all_pages() {
    let (_db, env) = pages::installed(250, record::now_ms()).await;
    let urls: Vec<String> = pages::relays(250).into_iter().map(|r| r.url).collect();
    let list = ["relay", "list", "--sort", "relay"];

    let shown = pages::printed(&[&list[..], &["--all", "-q"]].concat(), &env);
    assert_eq!(shown.lines().collect::<Vec<_>>(), urls);
    let mut shown: Vec<String> = pages::printed(&["relay", "list", "--all", "-q"], &env)
        .lines()
        .map(str::to_owned)
        .collect();
    shown.sort();
    assert_eq!(shown, urls);

    let limit = |n: &'static str| [&list[..], &["--limit", n]].concat();
    let walk = pages::pages(&limit("100"), &env, "bigbrotr.relays/1");
    assert_eq!(pages::sizes(&walk), [100, 100, 50]);
    let listed: Vec<Value> = pages::items(&walk)
        .iter()
        .map(|i| i["relay"].clone())
        .collect();
    assert_eq!(listed, urls);
    assert_eq!(pages::items(&walk), pages::by_hand(&limit("100"), &env));
    assert_eq!(
        pages::sizes(&pages::pages(&limit("125"), &env, "bigbrotr.relays/1")),
        [125, 125]
    );
    let none = [&list[..], &["--state", "blocked"]].concat();
    assert_eq!(
        pages::sizes(&pages::pages(&none, &env, "bigbrotr.relays/1")),
        [0]
    );
    assert_eq!(
        pages::printed(&[&none[..], &["--all", "-q"]].concat(), &env),
        ""
    );

    let rows = pages::printed(&[&list[..], &["--all"]].concat(), &env);
    assert_eq!(rows.lines().count(), 250);
    for (row, url) in rows.lines().zip(&urls) {
        assert!(row.starts_with(&format!("{url}\tactive\t")), "{row}");
    }
    let args = [&list[..], &["--all"]].concat();
    let on_a_terminal = |args: &[&str]| {
        let (code, shown) = terminal::run(args, "", |c| {
            c.envs(env.iter().map(|(k, v)| (*k, v)));
        });
        assert_eq!(code, Some(0), "{shown}");
        shown
    };
    let shown = on_a_terminal(&args);
    let lines: Vec<&str> = shown.lines().collect();
    // The header, the rows, and the footer: no relay waits, refuses, is a candidate or an alias.
    assert_eq!(lines.len(), 254, "{shown}");
    assert!(lines[0].starts_with("RELAY "), "{shown}");
    assert!(
        lines[1].starts_with("wss://r001.example ")
            && lines[250].starts_with("wss://r250.example ")
    );
    assert_eq!(
        lines[251..],
        [
            "250 matching",
            "collected 250 · known 250",
            "more: bigbrotr relay list -v"
        ],
        "{shown}"
    );
    // With `-v` the counts of 0 and the addresses too: no check of these relays has ended.
    let shown = on_a_terminal(&[&args[..], &["-v"]].concat());
    let lines: Vec<&str> = shown.lines().collect();
    assert_eq!(
        lines[lines.len() - 4..],
        [
            "250 matching",
            "collected 250 on addresses that are not checked yet · known 250",
            "wait (rate limit) 0 · refuse this installation 0",
            "candidates 0 (--candidates) · aliases 0 (--scope known --state alias)"
        ],
        "{shown}"
    );

    let next = walk[0]["next"].as_str().unwrap();
    let out = bigbrotr(&["relay", "list", "--json", "--cursor", next], &env, "");
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert_eq!(problem(&out), "/docs/problems#cursor-filter-mismatch");
}

// Property: a walk reads its next page only when the reader took the one before, so a relay that enters while the
// reader holds the pipe is in the walk when its URL is after the cursor and not when it is before, and each relay that
// was there is in it once. A reader that closes the pipe ends the command with exit 0 and no word on stderr. Race: the
// new relays are written after the first page is read, when the walk cannot have ended, because its 250 pages do not
// fit the 64 KiB of a pipe. Source of truth: docs/spec/api.md#pagination (the cursor is the key of the last item) and
// pipe(7).
#[tokio::test]
async fn a_row_enters_between_two_pages() {
    let now = record::now_ms();
    let (db, env) = pages::installed(250, now).await;
    let args = [
        "relay", "list", "--scope", "known", "--sort", "relay", "--json", "--all", "--limit", "1",
    ];
    let walk = || {
        Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
            .args(args)
            .envs(env.iter().map(|(k, v)| (*k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let mut child = walk();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    out.read_line(&mut first).unwrap();
    let new = [
        R::active(900, "wss://a.example", 900, "up"),
        R::active(901, "wss://z.example", 901, "up"),
    ];
    record::registry(&db, &new, now).await;
    let mut rest = String::new();
    out.read_to_string(&mut rest).unwrap();
    assert!(first.len() + rest.len() > 2 * 64 * 1024);
    assert_eq!(child.wait().unwrap().code(), Some(0));
    let walked: Vec<Value> = std::iter::once(first.as_str())
        .chain(rest.lines())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let walked: Vec<Value> = pages::items(&walked)
        .iter()
        .map(|i| i["relay"].clone())
        .collect();
    let mut want: Vec<String> = pages::relays(250).into_iter().map(|r| r.url).collect();
    want.push("wss://z.example".to_owned());
    assert_eq!(walked, want);

    let mut child = walk();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    out.read_line(&mut first).unwrap();
    drop(out);
    let ended = child.wait_with_output().unwrap();
    assert_eq!(ended.status.code(), Some(0));
    assert_eq!(text(&ended.stderr), "");
}

// Property: `relay show <relay> --sessions --all` and `--checks --all` give every row once, in the order of the pages
// that a caller gets by hand, newest first, also when the last page is full. Source of truth: docs/spec/cli.md#relay,
// and the 4 sessions and the 6 checks written here.
#[tokio::test]
async fn sessions_and_checks_all() {
    let now = record::now_ms();
    let (db, env) = pages::installed(2, now).await;
    let day = u64::try_from(now / DAY).unwrap() * 86_400;
    for id in 1..=4u32 {
        let from = day - u64::from(id) * 86_400;
        let ended = now - i64::from(id) * HOUR;
        record::session(&db, id.into(), 1, (from, from + 86_400), ended).await;
    }
    record::session(&db, 9, 2, (day - 86_400, day), now - MIN).await;
    let checks: Vec<_> = (1..=3)
        .flat_map(|i| record::answered(1, 1, now - i * HOUR))
        .chain(record::answered(2, 2, now - MIN))
        .collect();
    record::checks(&db, &checks).await;

    for (flag, format, limit, want, key) in [
        ("--sessions", "bigbrotr.sessions/1", "2", vec![2, 2], "id"),
        ("--sessions", "bigbrotr.sessions/1", "3", vec![3, 1], "id"),
        ("--checks", "bigbrotr.checks/1", "4", vec![4, 2], "at_ms"),
        ("--checks", "bigbrotr.checks/1", "3", vec![3, 3], "at_ms"),
    ] {
        let args = ["relay", "show", "1", flag, "--limit", limit];
        let walk = pages::pages(&args, &env, format);
        assert_eq!(pages::sizes(&walk), want, "{args:?}");
        let rows = pages::items(&walk);
        assert_eq!(rows, pages::by_hand(&args, &env), "{args:?}");
        for (i, row) in rows.iter().enumerate() {
            assert!(!rows[..i].contains(row), "{args:?}: twice {row}");
        }
        if key == "id" {
            let ids: Vec<u64> = rows.iter().map(|r| r["id"].as_u64().unwrap()).collect();
            assert_eq!(ids, [1, 2, 3, 4], "{args:?}");
        } else {
            let at: Vec<i64> = rows.iter().map(|r| r["at_ms"].as_i64().unwrap()).collect();
            assert!(at.is_sorted_by(|a, b| a >= b), "{args:?}: {at:?}");
        }
        let text = pages::printed(&[&args[..], &["--all"]].concat(), &env);
        assert_eq!(text.lines().count(), rows.len(), "{args:?}: {text}");
    }
}

// Property: `relay show <relay> --checks --since 24h` page after page, each page a command of its own, gives every check
// of the window once: the span counts back from another instant at each command, and the cursor holds. The same cursor
// with another span exits 2 as a cursor of another filter. Source of truth: docs/spec/cli.md#relay (its example),
// docs/spec/api.md#pagination, and the checks written here.
#[tokio::test]
async fn checks_since_a_span() {
    let now = record::now_ms();
    let (db, env) = pages::installed(1, now).await;
    let times = [1, 5, 23, 25].map(|h| now - h * HOUR);
    let checks = times.map(|at| record::Chk::census("open", 1, 1, at, "ok"));
    record::checks(&db, &checks).await;
    let show = ["relay", "show", "1", "--checks", "--since"];
    let args = [&show[..], &["24h", "--limit", "1"]].concat();
    let at = |rows: Vec<Value>| -> Vec<i64> {
        rows.iter().map(|r| r["at_ms"].as_i64().unwrap()).collect()
    };
    assert_eq!(at(pages::by_hand(&args, &env)), times[..3]);
    let walk = pages::pages(&args, &env, "bigbrotr.checks/1");
    assert_eq!(at(pages::items(&walk)), times[..3]);

    let next = walk[0]["next"].as_str().unwrap();
    let out = bigbrotr(&[&show[..], &["23h", "--cursor", next]].concat(), &env, "");
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    let out = bigbrotr(
        &[&show[..], &["23h", "--json", "--cursor", next]].concat(),
        &env,
        "",
    );
    assert_eq!(problem(&out), "/docs/problems#cursor-filter-mismatch");
}

// Property (`meta::census_off_not_measured`): `/v1/meta` and the relay agree on a census that is off, before its first
// start and after its stop: `surfaces.census` is `off`, `health` is null with `not_measured`, no value of `--health`
// finds the relay, and the text says so with the command that starts the census. A census whose row is stale is not off:
// the relay is `unknown`. Source of truth: docs/spec/web.md#states ("Census off", "Census dead or behind").
#[tokio::test]
async fn census_off_not_measured() {
    let (db, env) = installed().await;
    let census = |state: &str, age: &str| {
        format!(
            "INSERT INTO role_status VALUES ('census', now() - interval '{age}', '{state}', now(), '{{}}') \
             ON CONFLICT (role) DO UPDATE SET at = EXCLUDED.at, state = EXCLUDED.state"
        )
    };
    let show = ["relay", "show", "nos.lol"];
    for (row, health, surface) in [
        (None, Value::Null, "off"),
        (Some(("running", "10 minutes")), "unknown".into(), "full"),
        (Some(("stopped", "0")), Value::Null, "off"),
    ] {
        if let Some((state, age)) = row {
            record::pg(&db, &census(state, age)).await;
        }
        let is_off = surface == "off";
        let meta = document(&["meta"], &env);
        assert_eq!(meta["surfaces"]["census"], surface, "{row:?}");
        let doc = document(&show, &env);
        assert_eq!(doc["health"], health, "{row:?}");
        let word = is_off.then_some("not_measured");
        assert_eq!(doc["missing"]["health"].as_str(), word, "{row:?}");
        let found = document(&["relay", "list", "--health", "unknown"], &env);
        assert_eq!(found["matching"] == 0, is_off, "{row:?}: {found}");
        let said = text(&bigbrotr(&show, &env, "").stdout);
        let why = "its health is not measured here: docker compose up -d --no-recreate census";
        assert_eq!(said.contains(why), is_off, "{row:?}: {said}");
        assert_eq!(said.contains("not known yet"), !is_off, "{row:?}: {said}");
    }
}

// Property: `relay show --json` prints the newest result of every census check type in `latest`, and `--checks --json`
// one item per row with the same facts, also with a file in which every kind is `skip`, so that no collect runs; each document is valid under the schema that `schema json` prints, and control
// characters of a relay reach the terminal only as JSON escapes. Source of truth: docs/spec/api.md#res-relay, and the
// one row of each type written here.
#[tokio::test]
async fn show_every_check() {
    let (db, env) = installed().await;
    let at = record::now_ms() - HOUR;
    let probe = format!("unhex('{}')", "0b".repeat(32));
    let cert = format!("unhex('{}')", "aa".repeat(32));
    // type, relay, port, HTTP status, server, a, cert, verify, address and edition, event, conformance
    let rows = [
        (
            "open",
            17,
            0,
            "NULL, NULL, [], NULL, '', toIPv6('192.0.2.1'), NULL, NULL, []",
        ),
        (
            "read",
            17,
            0,
            "NULL, NULL, [], NULL, '', NULL, NULL, NULL, []",
        ),
        (
            "write",
            17,
            0,
            &format!("NULL, NULL, [], NULL, '', NULL, NULL, {probe}, []"),
        ),
        (
            "stored",
            17,
            0,
            &format!("NULL, NULL, [], NULL, '', NULL, NULL, {probe}, []"),
        ),
        (
            "retained",
            17,
            0,
            &format!("NULL, NULL, [], NULL, '', NULL, NULL, {probe}, []"),
        ),
        (
            "nip11",
            17,
            0,
            "NULL, NULL, [], NULL, '', NULL, NULL, NULL, ['cors']",
        ),
        (
            "http",
            17,
            0,
            "101, 'nginx\\x1b[31m', [], NULL, '', NULL, NULL, NULL, []",
        ),
        (
            "dns",
            0,
            0,
            "NULL, NULL, ['192.0.2.1'], NULL, '', NULL, NULL, NULL, []",
        ),
        (
            "ssl",
            0,
            443,
            &format!("NULL, NULL, [], {cert}, 'ok', NULL, NULL, NULL, []"),
        ),
        (
            "net",
            0,
            0,
            "NULL, NULL, [], NULL, '', toIPv6('192.0.2.1'), '2026-12', NULL, []",
        ),
        (
            "geo",
            0,
            0,
            "NULL, NULL, [], NULL, '', toIPv6('192.0.2.1'), '2026-12', NULL, []",
        ),
    ]
    .map(|(kind, relay, port, facts)| {
        format!(
            "('{kind}', 1, {relay}, fromUnixTimestamp64Milli({at}), {port}, 7, 1, 1, 'ok', {facts})"
        )
    });
    for sql in [
        format!(
            "INSERT INTO checks (type, host, relay, at, port, round, monitor, method, status, http_status, server, a, \
               cert, verify, ip, ip_edition, probe_event, conformance) VALUES {}",
            rows.join(", ")
        ),
        format!(
            "INSERT INTO certs (fingerprint, issuer_org, not_after) VALUES ({cert}, 'Example CA', toDateTime(1801180799))"
        ),
        "INSERT INTO ip_info (ip, edition, asn, as_org, prefix, country) \
         VALUES (toIPv6('192.0.2.1'), '2026-12', 64500, 'Example Net', '192.0.2.0/24', 'DE')"
            .to_owned(),
    ] {
        record::ch(&db, &sql).await;
    }

    let relay = document(&["relay", "show", "wss://nos.lol"], &env);
    let page = document(&["relay", "show", "wss://nos.lol", "--checks"], &env);
    for (name, doc) in [("relay", &relay), ("checks", &page)] {
        let mut doc = doc.clone();
        doc["as_of_ms"] = 1.into();
        let schema = bigbrotr(&["schema", "json", name], &[], "");
        let schema: Value = serde_json::from_slice(&schema.stdout).unwrap();
        let mut errors = Vec::new();
        validate(&schema, &schema, &doc, name, &mut errors);
        assert_eq!(errors, Vec::<String>::new());
    }
    let latest = &relay["latest"];
    let probe = &latest["write"];
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 11);
    for item in items {
        let kind = item["type"].as_str().unwrap();
        let entry = match kind {
            "write" => &probe["accepted"],
            "stored" | "retained" => &probe[kind],
            _ => &latest[kind],
        };
        assert_eq!(entry["at_ms"], at, "{kind}");
        for (key, value) in entry.as_object().unwrap() {
            // the TCP outcome of each family is only in `latest.open`
            if !key.starts_with("tcp_") {
                assert_eq!(&item[key], value, "{kind} {key}");
            }
        }
    }
    // The answers of the census are the same where no collect runs.
    let file = env.iter().find(|(name, _)| *name == "BIGBROTR_CONFIG");
    let monitor = db.name().to_owned() + "-monitor.toml";
    let monitor = Path::new(&file.unwrap().1).with_file_name(monitor);
    let skip = "[collect]\nrelays = [\"wss://nos.lol\"]\ndefault = \"skip\"\n[collect.kinds]\n\
                encrypted = \"skip\"\n[resources]\nmemory = \"8GB\"\n";
    std::fs::write(&monitor, skip).unwrap();
    let mut alone = env.clone();
    alone.push(("BIGBROTR_CONFIG", monitor.display().to_string()));
    let shown = document(&["relay", "show", "wss://nos.lol"], &alone);
    assert_eq!(shown["latest"], *latest);
    assert_eq!(shown["collected"], false);
    let checks = document(&["relay", "show", "wss://nos.lol", "--checks"], &alone);
    assert_eq!(checks["items"], page["items"]);

    assert_eq!(probe["retained"]["probe_event"], "0b".repeat(32));
    assert_eq!(latest["nip11"]["conformance_errors"][0], "cors");
    assert_eq!(latest["http"]["server"], "nginx\u{1b}[31m");
    assert_eq!(latest["dns"]["a"][0], "192.0.2.1");
    assert_eq!(latest["ssl"]["issuer"], "Example CA");
    assert_eq!(latest["ssl"]["not_after_ms"], 1_801_180_799_000_i64);
    assert_eq!(latest["net"]["asn"], 64500);
    assert_eq!(latest["geo"]["country"], "DE");
    let raw = bigbrotr(&["relay", "show", "wss://nos.lol", "--json"], &env, "");
    assert!(
        !raw.stdout.contains(&0x1b),
        "an escape byte on the terminal"
    );
}
