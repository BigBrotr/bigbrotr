//! `bigbrotr config check` and the start of collect as processes: the command line, the exit codes and the file that
//! each reads (docs/spec/config.md#config-check). Every other check of a file runs in process: `tests/config/check.rs`.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_core::{Event, EventId, Kind};
use bigbrotr_replay::Rate;
use bigbrotr_replay::fixtures::{keys, signed};
use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

mod common;

use common::role::{Collect, count, get, listening, live_open, replay, urls, wait_until};

/// The binary with the seed list fixture at 3.0 M events a day and no setup variable of the host.
fn bin() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bigbrotr"));
    cmd.env("BIGBROTR_SEEDS", common::seeds(3_000_000));
    for name in [
        "BIGBROTR_BACKUP_URL",
        "BIGBROTR_NOTIFY_URL_FILE",
        "BIGBROTR_HEARTBEAT_URL_FILE",
    ] {
        cmd.env_remove(name);
    }
    cmd
}

/// A file of its own under the target folder of the tests, never /tmp (AGENTS.md).
fn file(name: &str, text: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("config");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{name}.toml"));
    std::fs::write(&path, text).unwrap();
    path
}

fn check(path: &PathBuf, extra: &[&str]) -> (Output, Value) {
    let out = bin()
        .args(["config", "check", "--json"])
        .arg(path)
        .args(extra)
        .output()
        .unwrap();
    let doc = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)));
    (out, doc)
}

/// A file named `bigbrotr.toml` in its own folder, as an origin names it (`bigbrotr.toml:9`).
fn named(case: &str, text: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("config-named")
        .join(case);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("bigbrotr.toml");
    std::fs::write(&path, text).unwrap();
    path
}

/// Property: a missing file and a TOML syntax error exit 2, and `-c` and `BIGBROTR_CONFIG` name the file when no
/// FILE is given. Source of truth: docs/spec/config.md#rules ("-c <file> or BIGBROTR_CONFIG names another").
#[test]
fn file_from_option_and_environment() {
    let good = file(
        "by-env",
        "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"7GB\"\n",
    );
    let run = |args: &[&str], env: Option<&PathBuf>| {
        let mut cmd = bin();
        cmd.args(args).env_remove("BIGBROTR_CONFIG");
        if let Some(p) = env {
            cmd.env("BIGBROTR_CONFIG", p);
        }
        cmd.output().unwrap()
    };
    let by_env = run(&["config", "check", "--json"], Some(&good));
    assert_eq!(by_env.status.code(), Some(0));
    let doc: Value = serde_json::from_slice(&by_env.stdout).unwrap();
    assert_eq!(doc["memory"]["memory_bytes"], 7_000_000_000_u64);
    let by_option = run(&["-c", good.to_str().unwrap(), "config", "check"], None);
    assert_eq!(by_option.status.code(), Some(0));

    let missing = run(
        &["config", "check", "--json", "/nonexistent/bigbrotr.toml"],
        None,
    );
    assert_eq!(missing.status.code(), Some(2));
    let syntax = file("syntax", "[collect\nrelays = [\n");
    let (out, doc) = check(&syntax, &[]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(doc["errors"][0]["rule"], "toml");
    assert_eq!(doc["errors"][0]["line"], 1);
}

/// A file of `n` distinct public relays with `memory`, and `connections` when given.
/// `bigbrotr collect --json` on `path`, with no engine URL: a file that the check passes gets as far as the engines
/// (`engine-url`); a refused one stops at the check (`config`). The problem document it prints.
fn collect_verdict(path: &PathBuf) -> (Option<i32>, Value) {
    let out = bin()
        .env("BIGBROTR_METRICS_LISTEN", "127.0.0.1:0")
        .env_remove("BIGBROTR_CLICKHOUSE_URL")
        .env_remove("BIGBROTR_POSTGRES_URL")
        .arg("--json")
        .arg("-c")
        .arg(path)
        .arg("collect")
        .output()
        .unwrap();
    let doc = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)));
    (out.status.code(), doc)
}

/// Property: `config check` and the start of collect give one verdict on each hostile file: a file the check refuses
/// makes collect exit 2 at its check with every error message of the check: an unknown key, a refused storage rule, a
/// value past each limit and a file that cannot be read; a file at each limit passes both, and so does one with no
/// relay list, which means every relay of the registry (`relays = "discovered"`); and a file changed after its check is
/// judged as it is when collect starts. Source of truth: docs/spec/config.md#config-check ("A role runs the same code
/// at start and never starts with a file that `config check` refuses"), and for the least memory, 2,866,489,088 bytes,
/// the needs of docs/spec/config.md#shares added by hand.
#[test]
fn check_and_collect_agree() {
    let relays = "[collect]\nrelays = [\"wss://relay.example.com\"]\n";
    let refused = [
        (
            "unknown-key",
            format!("{relays}relay = 1\n[resources]\nmemory = \"6GB\"\n"),
        ),
        (
            "ephemeral-lean",
            format!(
                "{relays}[collect.kinds]\n\"20001\" = \"lean\"\n[resources]\nmemory = \"6GB\"\n"
            ),
        ),
        (
            "event-size-past",
            format!("{relays}max_event_size = \"513KiB\"\n[resources]\nmemory = \"6GB\"\n"),
        ),
        (
            "memory-below",
            format!("{relays}[resources]\nmemory = \"2866MB\"\n"),
        ),
    ];
    for (name, text) in &refused {
        let path = named(&format!("agree-{name}"), text);
        let (out, doc) = check(&path, &[]);
        assert_eq!(out.status.code(), Some(2), "{name}: {doc}");
        let (code, problem) = collect_verdict(&path);
        assert_eq!(code, Some(2), "{name}: {problem}");
        assert_eq!(
            problem["type"], "/docs/problems#config",
            "{name}: {problem}"
        );
        for e in doc["errors"].as_array().unwrap() {
            let message = e["message"].as_str().unwrap();
            assert!(
                problem["detail"].as_str().unwrap().contains(message),
                "{name}: {message}: {problem}"
            );
        }
    }
    // At each limit, with no list, and with the keys of what collect and the census do beside the list: both pass;
    // collect goes on to the engines.
    let passed = [
        (
            "at-limits",
            format!("{relays}max_event_size = \"512KiB\"\n[resources]\nmemory = \"2867MB\"\n"),
        ),
        ("memory-only", "[resources]\nmemory = \"7GB\"\n".to_owned()),
        (
            "canary-and-pace",
            format!(
                "{relays}[resources]\nmemory = \"6GB\"\nconnections = 40\nnew_connections_per_second = 40\n\
                 [census]\ncanary = [\"wss://canary.example\"]\n"
            ),
        ),
        (
            "discovered",
            "[collect]\nrelays = \"discovered\"\n[resources]\nmemory = \"16GB\"\n".to_owned(),
        ),
    ];
    for (name, text) in &passed {
        let path = named(&format!("agree-{name}"), text);
        let (out, doc) = check(&path, &[]);
        assert_eq!(out.status.code(), Some(0), "{name}: {doc}");
        let (code, problem) = collect_verdict(&path);
        assert_eq!(
            (code, &problem["type"]),
            (Some(2), &"/docs/problems#engine-url".into()),
            "{name}: {problem}"
        );
    }

    // Changed after its check: collect judges the file it reads at its start.
    let changed = named("agree-at-limits", &passed[0].1);
    std::fs::write(&changed, &refused[0].1).unwrap();
    let (code, problem) = collect_verdict(&changed);
    assert_eq!(
        (code, &problem["type"]),
        (Some(2), &"/docs/problems#config".into()),
        "{problem}"
    );

    // A file that this user cannot read: both refuse it with the same error (as root the file stays readable).
    // A closed file of an earlier run cannot be written again: it goes first.
    let _ = std::fs::remove_file(
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("config-named/agree-closed/bigbrotr.toml"),
    );
    let closed = named(
        "agree-closed",
        &format!("{relays}[resources]\nmemory = \"6GB\"\n"),
    );
    std::fs::set_permissions(&closed, std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
    if std::fs::read(&closed).is_err() {
        let (out, doc) = check(&closed, &[]);
        assert_eq!(out.status.code(), Some(2), "{doc}");
        assert_eq!(doc["errors"][0]["rule"], "file");
        let (code, problem) = collect_verdict(&closed);
        assert_eq!(code, Some(2), "{problem}");
        let message = doc["errors"][0]["message"].as_str().unwrap();
        assert!(
            problem["detail"].as_str().unwrap().contains(message),
            "{problem}"
        );
    }
}

/// Property: a role with no file at its path exits 2 and logs the path and the one way to a file; one with an error in a
/// key that it reads exits 2 and logs the count, the path and each message, and names `config check`; no line holds the
/// login of a relay URL. Neither run asks an engine: none is set. `migrate`, a command, stops with the same words as a
/// problem. Source of truth: the log lines of
/// docs/spec/config.md#errors ("A role reads a file that `config env` checked"), by hand.
#[test]
fn role_with_no_valid_file_says_what_to_run() {
    let missing = "/nonexistent/bigbrotr.toml";
    let wrong = named(
        "role-start",
        "[collect]\nrelays = [\"wss://user:hunter2@relay.example.com\"]\n[resources]\nmemory = 6\n",
    );
    let wrong = wrong.to_str().unwrap();
    for (path, detail, fix) in [
        (
            missing,
            "no configuration file at /nonexistent/bigbrotr.toml",
            "bigbrotr config env && docker compose up -d",
        ),
        // Both errors, in the order of the file: the part of ClickHouse follows `memory` and whether collect runs.
        (
            wrong,
            "relays[0] = \"wss://…@relay.example.com\": credentials in a relay URL are refused; remove the part up to \"@\"; \
             memory = 6: a bare number has no unit",
            "bigbrotr config check",
        ),
    ] {
        let mut migrate = bin();
        migrate.args(["-c", path, "migrate", "--json"]);
        for url in ["BIGBROTR_CLICKHOUSE_URL", "BIGBROTR_POSTGRES_URL"] {
            migrate.env_remove(url);
        }
        let out = migrate.output().unwrap();
        assert_eq!(out.status.code(), Some(2), "migrate -c {path}");
        let problem: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(
            problem["detail"].as_str().unwrap().starts_with(detail),
            "{problem}"
        );
        assert_eq!(problem["fix"], serde_json::json!([fix]));
        assert!(!problem.to_string().contains("hunter2"), "{problem}");
    }
    for (role, errors) in [("collect", 2), ("census", 1), ("maintain", 2)] {
        let start = |path: &str| -> Vec<Value> {
            let out = bin()
                .args(["-c", path, role])
                .env("BIGBROTR_METRICS_LISTEN", "127.0.0.1:0")
                .env_remove("BIGBROTR_CLICKHOUSE_URL")
                .env_remove("BIGBROTR_POSTGRES_URL")
                .output()
                .unwrap();
            let log = String::from_utf8(out.stderr).unwrap();
            assert_eq!(out.status.code(), Some(2), "{role}: {log}");
            assert_eq!(String::from_utf8_lossy(&out.stdout), "", "{role}");
            assert!(!log.contains("hunter2"), "{role}: {log}");
            // collect serves its metrics before it reads its file.
            log.lines()
                .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{role}: {e}: {l}")))
                .filter(|l: &Value| l["msg"] != "metrics endpoints listen")
                .collect()
        };
        let said = |log: &[Value]| -> Vec<(String, String)> {
            let text = |v: &Value| v.as_str().unwrap().to_owned();
            log.iter()
                .map(|l| (text(&l["level"]), text(&l["msg"])))
                .collect()
        };
        let line = |level: &str, msg: &str| (level.to_owned(), msg.to_owned());
        assert_eq!(
            said(&start(missing)),
            [
                line("error", &format!("no configuration file at {missing}")),
                line(
                    "info",
                    "not started; run: bigbrotr config env && docker compose up -d"
                ),
            ],
            "{role}"
        );
        let log = start(wrong);
        assert_eq!(log[0]["errors"], errors, "{role}: {log:?}");
        assert_eq!(log[0]["file"], wrong, "{role}: {log:?}");
        let said = said(&log);
        assert_eq!(said[0], line("error", "configuration invalid"), "{role}");
        assert!(said[1].1.contains("credentials in a relay URL"), "{said:?}");
        assert_eq!(said.len(), 2 + errors, "{role}: {said:?}");
        assert_eq!(
            said[1 + errors],
            line("info", "not started; run: bigbrotr config check"),
            "{role}"
        );
    }
}

// Property: an alert target file that its variable names and that is group-readable, a FIFO, larger than 4 KiB, or
// holds no single http:// or https:// URL stops `bigbrotr maintain` with exit 2, before it reads `bigbrotr.toml` or
// asks an engine (none is set here), with a reason that names the variable and the file and holds no byte of the file.
// Source of truth: docs/spec/security.md#secrets ("File rules ... Anything else stops the role with exit 2 and the
// reason"; one `http://` or `https://` URL), the files written here.
#[test]
fn maintain_stops_on_a_broken_alert_file() {
    use std::os::unix::fs::PermissionsExt;
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("maintain-alert-files");
    std::fs::create_dir_all(&folder).unwrap();
    let write = |name: &str, text: &str, mode: u32| {
        let path = folder.join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(mode)).unwrap();
        path
    };
    let fifo = folder.join("fifo");
    if !fifo.exists() {
        assert!(
            Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::set_permissions(&fifo, PermissionsExt::from_mode(0o600)).unwrap();
    let url = "https://hooks.example.com/alert-marker\n";
    let cases = [
        write("group", url, 0o640),
        fifo,
        write("large", &"x".repeat(4097), 0o600),
        write("scheme", "ftp://hooks.example.com/alert-marker\n", 0o600),
    ];
    for variable in ["BIGBROTR_NOTIFY_URL_FILE", "BIGBROTR_HEARTBEAT_URL_FILE"] {
        for path in &cases {
            let out = bin()
                .arg("maintain")
                .env(variable, path)
                .env_remove("BIGBROTR_CLICKHOUSE_URL")
                .env_remove("BIGBROTR_POSTGRES_URL")
                .output()
                .unwrap();
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                out.status.code(),
                Some(2),
                "{variable} {}: {text}",
                path.display()
            );
            for part in [variable, path.to_str().unwrap()] {
                assert!(text.contains(part), "{text} lacks {part}");
            }
            assert!(!text.contains("alert-marker"), "{text}");
        }
    }
}

/// The kinds that each run of `not_applied_in_this_build` sends, one event each: 1 (the `default`), 7 (a kind rule), 4
/// (the encrypted group), 24133 (an ephemeral kind that no rule names) and 24134 (one that a rule may name).
const SENT: [u16; 5] = [1, 7, 4, 24133, 24134];

/// What one collect run did with a file, read from what it wrote and served: the level of the body of each kind of
/// `SENT` (`skip`: no body), the sightings of those bodies, `bb_store_disk_free_min_bytes` of its `/metrics`, and the
/// bytes of the month in its `governor` row at a tick after the bodies are stored (`None`: not read).
struct Done {
    levels: BTreeMap<u16, String>,
    sightings: u64,
    disk_free_min: u64,
    month_bytes: Option<i64>,
}

/// Property: with `"tor"` in `networks` and an active Tor relay, a proxy that does not answer is one warning of the key
/// `collect.networks` that counts the relays; there is none once something listens there, with no Tor relay, or with a
/// file that names clearnet alone. Source of truth: the registry written here, a port where nothing listens, then a
/// listener; docs/spec/config.md#config-check.
#[test]
fn a_tor_proxy_that_is_down_is_a_warning() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let db = runtime.block_on(TempDb::postgres_only());
    let listed = |url: String| {
        let relay = bigbrotr_core::url::canonical(&url).unwrap();
        runtime.block_on(async { db.store().relay_id(&relay, "operator").await.unwrap() });
    };
    listed("wss://a.example.com".to_owned());
    let with = |networks: &str, proxy: &str| -> Vec<(String, String)> {
        let text = format!(
            "[collect]\nrelays = \"discovered\"\n{networks}\n[resources]\nmemory = \"20GB\"\n"
        );
        let out = bin()
            .args(["config", "check", "--json"])
            .arg(named("tor-proxy", &text))
            .env("BIGBROTR_POSTGRES_URL", db.postgres_url())
            .env("BIGBROTR_TOR_PROXY", proxy)
            .output()
            .unwrap();
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        let of = doc["warnings"].as_array().unwrap().iter();
        of.filter(|w| w["rule"] == "tor-proxy")
            .map(|w| {
                (
                    w["key"].as_str().unwrap().to_owned(),
                    w["message"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    };
    let both = "networks = [\"clearnet\", \"tor\"]";
    let down = format!("socks5h://127.0.0.1:{}", common::closed_port());
    assert_eq!(with(both, &down), []);
    for n in ["a", "b"] {
        listed(format!("ws://{}d.onion", n.repeat(55)));
    }
    assert_eq!(
        with(both, &down),
        [(
            "collect.networks".to_owned(),
            "tor: proxy not reachable, 2 relays waiting".to_owned()
        )]
    );
    assert_eq!(with("", &down), []);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let up = format!("socks5h://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        while let Ok((mut client, _)) = listener.accept() {
            use std::io::{Read, Write};
            let mut greeting = [0; 3];
            if client.read_exact(&mut greeting).is_ok() {
                let _ = client.write_all(&[5, 0]);
            }
        }
    });
    assert_eq!(with(both, &up), []);
}

/// The row `key` of a `config check` document.
fn row<'a>(doc: &'a Value, key: &str) -> &'a Value {
    doc["values"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["key"] == key)
        .unwrap_or_else(|| panic!("no row {key}: {doc}"))
}

/// The level that `--kinds` gives `kind` in `doc`.
fn kind_level(doc: &Value, kind: u16) -> &str {
    doc["kinds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["kind"] == kind)
        .and_then(|k| k["level"].as_str())
        .unwrap_or_else(|| panic!("no kind {kind}: {doc}"))
}

/// `(kind, level)` of each body row of `ids`.
async fn levels(db: &TempDb, ids: &[EventId]) -> Vec<(u16, String)> {
    let list: Vec<String> = ids
        .iter()
        .map(|id| format!("unhex('{}')", hex::encode(id.0)))
        .collect();
    db.clickhouse()
        .query(&format!(
            "SELECT kind, toString(level) FROM events FINAL WHERE id IN ({})",
            list.join(", ")
        ))
        .fetch_all::<(u16, String)>()
        .await
        .unwrap()
}

/// `bb_store_disk_free_min_bytes` on the endpoints at `addr`; 0 before the governor sets it.
async fn disk_gauge(addr: SocketAddr) -> u64 {
    let (_, body) = get(addr, "/metrics").await.unwrap();
    body.lines()
        .find_map(|l| l.strip_prefix("bb_store_disk_free_min_bytes "))
        .map_or(0, |v| v.parse().unwrap())
}

/// Runs collect on the file `path`, whose check is `doc`, against the replay relay of `net` until it stores what the
/// check says, then stops it cleanly. Each run sends its own events (`round` is in their content). `tick`: wait for a
/// governor tick after the bodies are stored and read the bytes of the month.
async fn collect_with(
    db: &TempDb,
    net: &bigbrotr_replay::Handle,
    path: &Path,
    doc: &Value,
    round: usize,
    tick: bool,
) -> Done {
    let mut env = common::role::env(db, &urls(net));
    for (key, value) in &mut env {
        if *key == "BIGBROTR_CONFIG" {
            *value = path.display().to_string();
        }
    }
    let c = Collect::spawn(&env, &[], Stdio::null());
    let addr = listening(&c).await;
    live_open(db, &c, 1).await;
    let sent_at = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let events: Vec<Event> = SENT
        .iter()
        .map(|&k| {
            let content = format!("round {round}, kind {k}");
            signed(&keys()[0], sent_at.as_secs(), Kind(k), Vec::new(), content)
        })
        .collect();
    for e in &events {
        net.publish(0, e.clone());
    }
    // The bodies that the check says collect stores; one that it does not store fails the wait.
    let stored: Vec<EventId> = events
        .iter()
        .filter(|e| kind_level(doc, e.kind.0) != "skip")
        .map(|e| e.id)
        .collect();
    wait_until("a body for each kind that the check stores", &c, || async {
        levels(db, &stored).await.len() == stored.len()
    })
    .await;
    // A tick after this instant counts the bytes of the bodies.
    let stored_at = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    wait_until("the governor sets its disk threshold", &c, || async {
        disk_gauge(addr).await > 0
    })
    .await;
    let disk_free_min = disk_gauge(addr).await;
    let month = "SELECT (stages -> 'transfer' ->> 'used')::bigint FROM governor WHERE at > to_timestamp($1)";
    let after = stored_at.as_secs_f64();
    let month_bytes = if tick {
        wait_until(
            "a governor tick after the bodies are stored",
            &c,
            || async {
                db.postgres()
                    .query_opt(month, &[&after])
                    .await
                    .unwrap()
                    .is_some()
            },
        )
        .await;
        let row = db.postgres().query_one(month, &[&after]).await.unwrap();
        Some(row.get::<_, Option<i64>>(0).unwrap_or(0))
    } else {
        None
    };
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let ids: Vec<EventId> = events.iter().map(|e| e.id).collect();
    let mut levels: BTreeMap<u16, String> = SENT.iter().map(|&k| (k, "skip".into())).collect();
    levels.extend(self::levels(db, &ids).await);
    let list: Vec<String> = ids
        .iter()
        .map(|id| format!("unhex('{}')", hex::encode(id.0)))
        .collect();
    let sightings = count(
        db,
        &format!(
            "SELECT count() FROM sightings WHERE id IN ({})",
            list.join(", ")
        ),
    )
    .await;
    Done {
        levels,
        sightings,
        disk_free_min,
        month_bytes,
    }
}

// Property: `config check`, in `--json` and in the text, marks a row "not applied yet" exactly when collect
// of this build does not do what the row says, and `--kinds` names the level at which collect stores each kind; with
// `encrypted` below `full` the note "encrypted content is not stored" prints. Two files: every key at its default (the
// relays and `memory` aside), and other values of `since`, `provenance`, `default`, `encrypted`, two kind rules (one of
// an ephemeral kind), `disk_free_min`, `bandwidth` and `transfer_per_month`. The table of the test is what a collect
// process does with the same file: the level of the body of one event of each kind of `SENT` (`skip`: none), the
// sightings, its disk threshold on `/metrics`, and the bytes that its governor counts in the month. A mark that stays
// names the open issue that removes it. `since` and `bandwidth` show their effect only on history, after its first
// credit, and as a rate, and `new_connections_per_second` and `connections` in what one relay or one hour gets: their
// rows carry no mark, and the collect tests `collect::scheduler::plan::tests::overflow_edges` (the window from
// `since`), `collect::flow::tests::bandwidth_caps_history`, `collect::flow::tests::pace::start_paced` and
// `collect::relays::tests::live_budget_order` are their sources. Hostile: an ephemeral kind that no rule names comes
// on the live socket. Source of truth: the rows of the collect process by SQL and its `/metrics`; the events signed
// here; docs/spec/config.md#config-check (the note) and #kinds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn not_applied_in_this_build() {
    let db = TempDb::with_views().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let relays = format!("[collect]\nrelays = [\"{}\"]\n", urls(&net)[0]);
    let files = [
        (
            "defaults",
            format!("{relays}[resources]\nmemory = \"8GB\"\n"),
        ),
        (
            "other",
            format!(
                "{relays}since = \"30 days\"\nprovenance = \"off\"\ndefault = \"meta\"\n[collect.kinds]\n\
                 encrypted = \"meta\"\n\"7\" = \"lean\"\n\"24134\" = \"full\"\n[resources]\nmemory = \"8GB\"\n\
                 disk_free_min = \"1GB\"\nbandwidth = \"2MB/s\"\ntransfer_per_month = \"500GB\"\n"
            ),
        ),
    ];
    let asked = SENT.map(|k| k.to_string()).join(",");
    for (round, (name, text)) in files.iter().enumerate() {
        let path = named(&format!("applied-{name}"), text);
        let (out, doc) = check(&path, &["--kinds", &asked]);
        assert_eq!(out.status.code(), Some(0), "{name}: {doc}");
        let value = |key: &str| row(&doc, key)["value"].clone();
        let limit = value("resources.transfer_per_month") != 0;
        let done = collect_with(&db, &net, &path, &doc, round, limit).await;

        let level = |k: u16| done.levels[&k].clone();
        let mut applied: Vec<(String, bool)> = vec![
            (
                "collect.default".into(),
                value("collect.default") == level(1),
            ),
            (
                "collect.kinds.encrypted".into(),
                value("collect.kinds.encrypted") == level(4),
            ),
            (
                "ephemeral kinds".into(),
                value("ephemeral kinds") == level(24133),
            ),
            (
                "collect.provenance".into(),
                (value("collect.provenance") == "all") == (done.sightings > 0),
            ),
            (
                "resources.disk_free_min".into(),
                value("resources.disk_free_min") == done.disk_free_min,
            ),
            (
                "resources.transfer_per_month".into(),
                !limit || done.month_bytes.is_some_and(|b| b > 0),
            ),
        ];
        for k in [7, 24134] {
            let key = format!("collect.kinds.\"{k}\"");
            if doc["values"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["key"] == key)
            {
                applied.push((key.clone(), value(&key) == level(k)));
            }
        }
        let shown = String::from_utf8(
            bin()
                .args(["config", "check", "-v"])
                .arg(&path)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        for (key, applied) in &applied {
            let why = &row(&doc, key)["not_applied"];
            assert_eq!(why.is_null(), *applied, "{name}: {key}: {why}");
            let line = shown
                .lines()
                .find(|l| l.starts_with(&format!("{key}\t")))
                .unwrap_or_else(|| panic!("no line {key}: {shown}"));
            assert_eq!(
                line.contains(" · not applied yet: "),
                !applied,
                "{name}: {line}"
            );
        }
        for k in SENT {
            assert_eq!(kind_level(&doc, k), level(k), "{name}: --kinds {k}: {doc}");
        }
        for key in [
            "collect.since",
            "collect.keep",
            "resources.bandwidth",
            "resources.connections",
            "resources.new_connections_per_second",
            "resources.requests_per_minute",
            "resources.page_max",
        ] {
            assert!(row(&doc, key)["not_applied"].is_null(), "{name}: {key}");
        }
        for why in doc["values"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["not_applied"].as_str())
        {
            let issue = why.rsplit_once("(#").map(|(_, n)| n.trim_end_matches(')'));
            assert!(
                issue.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
                "{name}: a mark names no issue: {why}"
            );
        }
        let note =
            "encrypted content is not stored; to keep it: encrypted = \"full\" in [collect.kinds]";
        let lower = value("collect.kinds.encrypted") != "full";
        let notes = doc["notes"].as_array().unwrap();
        assert_eq!(notes.iter().any(|n| n == note), lower, "{name}: {doc}");
        assert_eq!(shown.contains(note), lower, "{name}: {shown}");
    }
}
