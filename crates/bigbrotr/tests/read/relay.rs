//! How the `relay` commands and `status relay` name a relay, and what a command that changes one asks
//! (docs/spec/cli.md#grammar, docs/spec/cli.md#relay).

use bigbrotr_replay::{Config, Rate, Server};
use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use super::common::role::{RELAYS_AT, hosts, urls};
use super::common::terminal;
use super::record::{self, DAY, HOUR, R};
use super::{bigbrotr, config, env, problem, text};

/// The relays of the host `nos.lol`, each a relay of its own, and one of another host.
fn registry() -> [R; 4] {
    [
        R::active(17, "wss://nos.lol", 1, "up"),
        R::active(18, "wss://nos.lol:8080", 1, "up"),
        R::active(19, "wss://nos.lol/Inbox", 1, "up"),
        R::active(20, "wss://relay.example.com", 2, "flaky"),
    ]
}

/// A database with `registry` and rounds of the census, and the environment of a command on it.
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

// Property: a relay is named by its URL, its host (`host[:port][/path]`, read as `wss://`, the host in any case) or
// its number, and each form gives the document of the same relay: another port or path is another relay, never a guess
// among the relays of a host. A number of no relay, one with more digits than a number can have, and the number of the
// pseudo relay of an import exit 4 as a URL of no relay does; a text of no form exits 2, and `://` in a path makes no
// scheme. `relay add` judges a URL, so it refuses the bare host. Source of truth: docs/spec/cli.md#grammar and
// #exit-codes, docs/spec/census.md#url-rules, and the rows written here.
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
        assert_eq!(docs[0]["url"], url);
        assert_eq!(docs[0]["relay_id"], id);
        for (doc, name) in docs.iter().zip(names) {
            assert_eq!(doc, &docs[0], "{name}");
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
        for command in [["relay", "show"], ["status", "relay"], ["relay", "unblock"]] {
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

    let out = bigbrotr(&["relay", "add", "nos.lol", "--json"], &env, "");
    assert_eq!(out.status.code(), Some(3), "{}", text(&out.stderr));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["items"][0]["result"], "rejected", "{doc}");
}

// Property: the first line of the answer of `relay show`, of `status relay`, of `relay block`, of `relay unblock` and
// of the question of `relay block` holds the canonical URL and `relay <number>`, for each way to name the relay.
// `status relay` needs PostgreSQL alone, also to look a number up. Source of truth: docs/spec/cli.md#grammar ("the
// first line of the answer prints the canonical URL and the number") and the rows written here.
#[tokio::test]
async fn header_names_url_and_number() {
    let (db, env) = installed().await;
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
        first(text(&out.stdout))
    };
    let no_clickhouse: Vec<(&str, String)> = env
        .iter()
        .filter(|(name, _)| *name != "BIGBROTR_CLICKHOUSE_URL")
        .cloned()
        .collect();
    for name in ["NOS.lol:8080/", "18"] {
        let show = run(&["relay", "show", name], &env);
        assert!(show.starts_with("wss://nos.lol:8080\trelay 18\t"), "{show}");
        let status = run(&["status", "relay", name], &no_clickhouse);
        assert!(
            status.starts_with("wss://nos.lol:8080 · relay 18 · "),
            "{status}"
        );
        let (code, question) = terminal::run(&["relay", "block", name], "", |script| {
            script.envs(env.iter().map(|(k, v)| (*k, v)));
        });
        assert_eq!(code, Some(2), "{question}");
        assert_eq!(
            first(question),
            "Block wss://nos.lol:8080 (relay 18, active, up)?"
        );
    }
    let block = run(&["relay", "block", "18", "--confirm=nos.lol"], &env);
    assert_eq!(
        block,
        "ok wss://nos.lol:8080 · relay 18 · blocked (was active)"
    );
    let unblock = run(&["relay", "unblock", "18"], &env);
    assert!(
        unblock.starts_with("ok wss://nos.lol:8080 · relay 18 · dormant"),
        "{unblock}"
    );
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
        (&doc["url"], &doc["relay_id"]),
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
        "Block wss://nos.lol (relay 17, active, up)?\n\
         collect closes its 2 sockets at its next registry read.\n\
         census stops checking it; nothing new is stored from it.\n\
         Its 3 copies in all sessions stay in the record.\n\
         dry run: nothing was changed. To block it: bigbrotr relay block wss://nos.lol\n"
    );
    let doc = document(&["relay", "block", "nos.lol", "--dry-run"], &env);
    assert_eq!(
        doc,
        serde_json::json!({
            "format": "bigbrotr.relay.block/1", "ok": true, "url": "wss://nos.lol", "relay": 17, "was": "active",
            "changed": false, "dry_run": true, "plan": {"health": "up", "sockets": 2, "copies": 3}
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
         dry run: nothing was changed. To block it: bigbrotr relay block 'wss://new.example/$(id)'\n"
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

// Property: `relay normalize` names each rule that changed a URL in words with its number, in rule order: the two of
// the example of the specification, and each other rule once. Source of truth: docs/spec/cli.md#relay (the example)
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
