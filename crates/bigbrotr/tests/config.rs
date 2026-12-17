//! `bigbrotr config check` on files written here: the shares, the origins, the refusals (docs/spec/config.md).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::PathBuf;
use std::process::{Command, Output};

use serde_json::Value;

mod common;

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

fn spec(file: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/../../docs/spec/{file}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

/// Property: the memory split of `config check` equals the rows of the shares table to 0.01 GB.
/// Source of truth: the table of docs/spec/config.md#shares, read from the spec text.
#[test]
fn shares_match_spec() {
    let text = spec("config.md");
    let table = text.split("<a id=\"shares\"></a>").nth(1).unwrap();
    let rows: Vec<Vec<String>> = table
        .lines()
        .filter(|l| l.starts_with("| `\""))
        .map(|l| l.split('|').map(|c| c.trim().to_owned()).collect())
        .take_while(|cells: &Vec<String>| cells.len() == 8)
        .collect();
    let memories: Vec<&str> = rows.iter().map(|r| r[1].as_str()).collect();
    for wanted in ["`\"6GB\"`", "`\"11GB\"`", "`\"16GB\"`", "`\"32GB\"`"] {
        assert!(memories.contains(&wanted), "{wanted} not in {memories:?}");
    }
    for row in &rows {
        let memory = row[1].trim_matches(['`', '"']);
        let path = file(
            &format!("shares-{memory}"),
            &format!(
                "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"{memory}\"\n"
            ),
        );
        let (out, doc) = check(&path, &[]);
        assert_eq!(out.status.code(), Some(0), "{memory}: {doc}");
        let m = &doc["memory"];
        for (cell, key) in [
            (2, "fixed_bytes"),
            (3, "clickhouse_bytes"),
            (4, "collect_bytes"),
            (5, "serve_bytes"),
            (6, "postgres_bytes"),
        ] {
            let spec_gb: f64 = row[cell].trim_end_matches(" GB").parse().unwrap();
            #[allow(clippy::as_conversions)]
            let got_gb = m[key].as_u64().unwrap() as f64 / 1e9;
            assert!(
                (got_gb - spec_gb).abs() <= 0.005 + 1e-9,
                "{memory} {key}: {got_gb} GB, the table says {spec_gb} GB"
            );
        }
        // The shares split the rest whole.
        let parts: u64 = [
            "clickhouse_bytes",
            "collect_bytes",
            "serve_bytes",
            "postgres_bytes",
        ]
        .iter()
        .map(|k| m[k].as_u64().unwrap())
        .sum();
        let rest = m["memory_bytes"].as_u64().unwrap() - m["fixed_bytes"].as_u64().unwrap();
        assert!(rest - parts < 4, "{memory}: {parts} of {rest}");
    }
}

/// Property: the shipped first file passes `config check` and `--strict`, and every v0.3 value has its origin: the
/// line of the file for a written key, `default` for the others, a computation for `connections` and
/// `disk_free_min` (docs/spec/config.md#config-check).
/// Source of truth: config/example.toml, whose lines the test finds by their text.
#[test]
fn example_file_passes_with_origins() {
    let path = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../config/example.toml"
    ));
    let text = std::fs::read_to_string(&path).unwrap();
    let line_of = |prefix: &str| {
        text.lines()
            .position(|l| l.starts_with(prefix))
            .map(|i| format!("example.toml:{}", i + 1))
            .unwrap()
    };
    for strict in [&[][..], &["--strict"][..]] {
        let (out, doc) = check(&path, strict);
        assert_eq!(out.status.code(), Some(0), "{doc}");
        assert_eq!(doc["ok"], true);
    }
    let (_, doc) = check(&path, &[]);
    let origins: Vec<(String, String)> = doc["values"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            (
                v["key"].as_str().unwrap().to_owned(),
                v["origin"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let want = [
        ("collect.relays", line_of("relays =")),
        ("collect.networks", "default".to_owned()),
        ("collect.since", "default".to_owned()),
        ("collect.provenance", "default".to_owned()),
        ("collect.default", "default".to_owned()),
        ("collect.kinds.encrypted", "default".to_owned()),
        ("ephemeral kinds", "default".to_owned()),
        ("collect.max_event_size", "default".to_owned()),
        ("census.canary", "default".to_owned()),
        ("resources.memory", line_of("memory =")),
        (
            "resources.connections",
            "computed: listed relays, bandwidth".to_owned(),
        ),
        (
            "resources.disk_free_min",
            "computed: auto, the 10 GB floor (no partition yet)".to_owned(),
        ),
        ("resources.bandwidth", "default".to_owned()),
        ("resources.transfer_per_month", "default".to_owned()),
    ];
    let want: Vec<(String, String)> = want
        .iter()
        .map(|(k, o)| ((*k).to_owned(), o.clone()))
        .collect();
    assert_eq!(origins, want);
    assert_eq!(doc["collect"]["max_event_size_bytes"], 512 * 1024);
    assert_eq!(doc["collect"]["message_limit_bytes"], 513 * 1024);
    // Two relays: one live socket each, and a history pool of one per relay.
    assert_eq!(doc["collect"]["live"], 2);
    assert_eq!(doc["collect"]["history_pool"], 2);
    assert_eq!(doc["collect"]["sockets"], 4);
}

/// Property: each refusal of docs/spec/config.md#errors exits 2 and names its line and rule; a duplicate relay after
/// normalization is a warning (exit 0, 3 with `--strict`). Source of truth: the error table of config.md#errors and
/// the URL rules R5 and R10 of census.md#url-rules; each line number is counted in the file text here.
#[test]
fn refusals_exit_2() {
    let head = "[collect]\nrelays = [\"wss://relay.example.com\"]\n";
    let cases: &[(&str, String, &str, u32)] = &[
        (
            "unknown-key",
            format!("{head}relay = [\"wss://a.example.com\"]\n[resources]\nmemory = \"6GB\"\n"),
            "unknown-key",
            3,
        ),
        (
            "bare-memory",
            format!("{head}[resources]\nmemory = 6\n"),
            "unit",
            4,
        ),
        (
            "event-size",
            format!("{head}max_event_size = \"513KiB\"\n[resources]\nmemory = \"6GB\"\n"),
            "event-size",
            3,
        ),
        (
            "credentials",
            "[collect]\nrelays = [\n  \"wss://relay.example.com\",\n  \"wss://alice:x@relay.example.com\",\n]\n[resources]\nmemory = \"6GB\"\n".to_owned(),
            "credentials",
            4,
        ),
        (
            "private",
            "[resources]\nmemory = \"6GB\"\n[collect]\nrelays = [\"wss://10.0.0.1\"]\n".to_owned(),
            "url-rules",
            4,
        ),
        (
            "small-memory",
            format!("{head}[resources]\nmemory = \"5999MB\"\n"),
            "smallest-memory",
            4,
        ),
        (
            "later-key",
            format!("{head}keep = \"18 months\"\n[resources]\nmemory = \"6GB\"\n"),
            "later-release",
            3,
        ),
        (
            "alert-target",
            format!("{head}[resources]\nmemory = \"6GB\"\nnotify_url = \"https://hooks.example.com/secret-path\"\n"),
            "alert-target",
            5,
        ),
        (
            "too-many-connections",
            format!("{head}[resources]\nmemory = \"6GB\"\nconnections = 600\n"),
            "collect-share",
            5,
        ),
    ];
    for (name, text, rule, line) in cases {
        let (out, doc) = check(&file(name, text), &[]);
        assert_eq!(out.status.code(), Some(2), "{name}: {doc}");
        assert_eq!(doc["ok"], false, "{name}");
        let errors = doc["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1, "{name}: {errors:#?}");
        assert_eq!(errors[0]["rule"], *rule, "{name}");
        assert_eq!(errors[0]["line"], *line, "{name}");
        // The text for people says where: file, line and column.
        let text_out = bin()
            .args(["config", "check"])
            .arg(file(name, text))
            .output()
            .unwrap();
        assert_eq!(text_out.status.code(), Some(2));
        let shown = String::from_utf8(text_out.stdout).unwrap();
        assert!(
            shown.contains(&format!("{name}.toml:{line}:")),
            "{name}: {shown}"
        );
        // An alert target is a credential: its value is never printed.
        assert!(!shown.contains("secret-path"), "{name}: {shown}");
        assert!(!doc.to_string().contains("secret-path"), "{name}");
    }

    let dup = file(
        "duplicate",
        "[collect]\nrelays = [\"wss://relay.example.com\", \"WSS://Relay.Example.com:443/\"]\n[resources]\nmemory = \"6GB\"\n",
    );
    let (out, doc) = check(&dup, &[]);
    assert_eq!(out.status.code(), Some(0), "{doc}");
    assert_eq!(doc["warnings"][0]["rule"], "duplicate-relay");
    assert_eq!(doc["warnings"][0]["line"], 2);
    assert_eq!(doc["collect"]["relays"], 1);
    let (out, doc) = check(&dup, &["--strict"]);
    assert_eq!(out.status.code(), Some(3), "{doc}");
    assert_eq!(doc["ok"], false);
}

/// Property: phase one reports every error of the file at once. Source of truth: "All errors of a phase come out
/// together" (docs/spec/config.md#errors); three independent errors written here.
#[test]
fn every_error_of_a_phase_comes_out_together() {
    let path = file(
        "three-errors",
        "[collect]\nrelays = [\"wss://10.0.0.1\"]\nmax_event_size = \"0B\"\n[resources]\nmemory = \"32G\"\n",
    );
    let (out, doc) = check(&path, &[]);
    assert_eq!(out.status.code(), Some(2));
    let rules: Vec<&str> = doc["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["rule"].as_str().unwrap())
        .collect();
    assert_eq!(rules, ["url-rules", "event-size", "unit"]);
    assert!(doc["memory"].is_null());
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
fn relays_file(name: &str, n: usize, memory: &str, connections: Option<usize>) -> PathBuf {
    let urls: Vec<String> = (0..n)
        .map(|i| format!("\"wss://r{i}.example.com\""))
        .collect();
    let mut text = format!(
        "[collect]\nrelays = [{}]\n[resources]\nmemory = \"{memory}\"\n",
        urls.join(", ")
    );
    if let Some(c) = connections {
        text.push_str(&format!("connections = {c}\n"));
    }
    file(name, &text)
}

/// Property: the socket room subtracts the dedupe map, sized before the seed list for each listed relay at the rate
/// of the first line and for all of them at most at the network rate; so a file that the formula refuses exits 2.
/// Source of truth: the worked cases of docs/spec/config.md#shares, read from the spec text (case, memory, relays,
/// socket room), whose rates are the bound of "Before the seed list"; the failing input of the review of #1076.
#[test]
fn socket_room_holds_the_dedupe_map() {
    let text = spec("config.md");
    let shares = text.split("<a id=\"shares\"></a>").nth(1).unwrap();
    let case = |name: &str| -> (String, usize, Option<u64>) {
        let row: Vec<&str> = shares
            .lines()
            .find(|l| l.starts_with(&format!("| {name} |")))
            .unwrap_or_else(|| panic!("no case \"{name}\" in config.md#shares"))
            .split('|')
            .map(str::trim)
            .collect();
        let memory = row[2].trim_matches(['`', '"']).to_owned();
        let relays = row[3]
            .split(' ')
            .next()
            .unwrap()
            .replace(',', "")
            .parse()
            .unwrap();
        let room = row[4].replace(',', "").parse().ok();
        (memory, relays, room)
    };
    for name in [
        "one relay outside the seed list",
        "the default",
        "a shared machine, discovered",
        "the smallest memory, discovered",
    ] {
        let (memory, relays, room) = case(name);
        let (out, doc) = check(&relays_file("room", relays, &memory, None), &[]);
        match room {
            Some(room) => {
                assert_eq!(out.status.code(), Some(0), "{name}: {doc}");
                assert_eq!(doc["collect"]["socket_room"], room, "{name}");
            }
            None => {
                assert_eq!(out.status.code(), Some(2), "{name}: {doc}");
                assert_eq!(doc["errors"][0]["rule"], "collect-share", "{name}");
            }
        }
    }

    // The review input: 528 relays and 528 sockets at "6GB" left no room for the map, and exited 0.
    let (out, doc) = check(&relays_file("review", 528, "6GB", Some(528)), &[]);
    assert_eq!(out.status.code(), Some(2), "{doc}");
    assert_eq!(doc["errors"][0]["rule"], "collect-share");
    assert!(doc["collect"].is_null());

    // Every fix that a collect-share error names passes once applied, with `connections` below, at and above the
    // relay count (round 2 of the review of #1076: 528 relays, "6GB", connections = 900 named "8GB", which failed).
    let pass = |name: &str, relays: usize, memory: &str, connections: Option<usize>| {
        let (out, doc) = check(&relays_file(name, relays, memory, connections), &[]);
        let case = format!("{relays} relays, {memory}, connections {connections:?}: {doc}");
        assert_eq!(out.status.code(), Some(0), "{case}");
        doc
    };
    let mut refused = 0;
    for memory in ["6GB", "8GB", "11GB", "16GB"] {
        for relays in [1, 5, 6, 528, 4000] {
            for connections in [None, Some(1), Some(64), Some(900), Some(12000)] {
                let (out, doc) = check(&relays_file("sweep", relays, memory, connections), &[]);
                if out.status.code() != Some(2) {
                    continue;
                }
                refused += 1;
                assert_eq!(doc["errors"][0]["rule"], "collect-share", "{doc}");
                let message = doc["errors"][0]["message"].as_str().unwrap();
                // The number after `prefix` in the message, if the message names that fix.
                let named = |prefix: &str| -> Option<usize> {
                    let rest = message.split(prefix).nth(1)?;
                    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
                    Some(
                        digits
                            .parse()
                            .unwrap_or_else(|_| panic!("{prefix}: {message}")),
                    )
                };
                if let Some(x) = named("connections <= ") {
                    assert!(
                        message.contains(&format!("connections <= {x}, \"auto\", or memory")),
                        "{message}"
                    );
                    pass("conn", relays, memory, Some(x));
                    pass("auto", relays, memory, None);
                    let (out, _) = check(&relays_file("conn+1", relays, memory, Some(x + 1)), &[]);
                    assert_eq!(out.status.code(), Some(2), "{x} + 1: {message}");
                }
                if let Some(k) = named("List at most ") {
                    assert!(k < relays, "{message}");
                    let doc = pass("list", k, memory, connections);
                    if connections.is_none() {
                        // "auto": every listed relay gets a live socket.
                        assert_eq!(doc["collect"]["live"], k, "{message}");
                    } else {
                        let (out, _) =
                            check(&relays_file("list+1", k + 1, memory, connections), &[]);
                        assert_eq!(out.status.code(), Some(2), "{k} + 1: {message}");
                    }
                }
                let gb =
                    named("memory >= \"").unwrap_or_else(|| panic!("no memory fix: {message}"));
                pass("memory", relays, &format!("{gb}GB"), connections);
            }
        }
    }
    assert!(refused >= 20, "the sweep refused only {refused} files");

    // Round 3 of the review of #1076: 6 relays, "6GB", connections = 313000000000 named memory >= "658812291GB",
    // the u64 bound of a saturated need, which exits 2 again. The fix named is the exact need, and it passes.
    let message = |relays: usize, memory: &str, n: usize| -> String {
        let (out, doc) = check(&relays_file("huge", relays, memory, Some(n)), &[]);
        assert_eq!(out.status.code(), Some(2), "{doc}");
        assert_eq!(doc["errors"][0]["rule"], "collect-share", "{doc}");
        doc["errors"][0]["message"].as_str().unwrap().to_owned()
    };
    let fix = |message: &str, prefix: &str| -> Option<String> {
        let rest = message.split(prefix).nth(1)?;
        Some(rest.chars().take_while(char::is_ascii_digit).collect())
    };
    let n = 313_000_000_000;
    let m = message(6, "6GB", n);
    let gb = fix(&m, "memory >= \"").unwrap_or_else(|| panic!("no memory fix: {m}"));
    assert_ne!(gb, "658812291", "{m}");
    pass("memory", 6, &format!("{gb}GB"), Some(n));
    // 10^13 sockets need more than u64::MAX bytes: no memory holds them, so the error names only a smaller
    // `connections` (floor held) or "auto" with its memory (floor not held), and each passes.
    let n = 10_000_000_000_000;
    let m = message(6, "16GB", n);
    assert!(!m.contains("memory >="), "{m}");
    let room = fix(&m, "connections <= ").unwrap_or_else(|| panic!("no connections fix: {m}"));
    pass("room", 6, "16GB", Some(room.parse().unwrap()));
    let m = message(4000, "6GB", n);
    let gb = fix(&m, "connections = \"auto\" and memory >= \"")
        .unwrap_or_else(|| panic!("no auto fix: {m}"));
    pass("auto memory", 4000, &format!("{gb}GB"), None);
}

/// A file of the one relay of `head` with `lines` added to `[collect]` and `[resources]`.
fn with(name: &str, collect: &str, resources: &str) -> PathBuf {
    file(
        name,
        &format!(
            "[collect]\nrelays = [\"wss://relay.example.com\"]\n{collect}[resources]\nmemory = \"6GB\"\n{resources}"
        ),
    )
}

/// The row of `key` in `values`.
fn row<'a>(doc: &'a Value, key: &str) -> &'a Value {
    doc["values"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["key"] == key)
        .unwrap_or_else(|| panic!("no value {key}: {doc}"))
}

fn value<'a>(doc: &'a Value, key: &str) -> &'a Value {
    &row(doc, key)["value"]
}

/// Property: `since` takes "all", "none", a past date and a duration in its long form, resolved to a date; a short
/// form exits 2 and proposes the long form; a future date exits 2. Source of truth: the grammar of
/// docs/spec/config.md#time-window and its table ("since in the future: error"); dates far from today, so the day the
/// test runs does not change the verdict.
#[test]
fn time_window_grammar() {
    for (written, want) in [
        ("all", Some("all")),
        ("none", Some("none")),
        ("2025-01-01", Some("2025-01-01")),
        ("180 days", None),
        ("1 month", None),
        ("2 years", None),
    ] {
        let (out, doc) = check(&with("since", &format!("since = \"{written}\"\n"), ""), &[]);
        assert_eq!(out.status.code(), Some(0), "{written}: {doc}");
        let got = value(&doc, "collect.since").as_str().unwrap();
        match want {
            Some(w) => assert_eq!(got, w),
            // A duration resolves to a day before today.
            None => assert!(
                got.len() == 10 && got < "9999" && got > "2000",
                "{written}: {got}"
            ),
        }
    }
    for (written, rule, proposal) in [
        ("7d", "short-duration", "\"7 days\""),
        ("12m", "short-duration", "\"12 months\""),
        ("2 day", "time-window", "\"2 days\""),
        ("2025-01", "time-window", "\"2025-01-01\""),
        ("2999-01-01", "since-future", "today is"),
        ("yesterday", "time-window", "\"180 days\""),
    ] {
        let (out, doc) = check(
            &with("since-bad", &format!("since = \"{written}\"\n"), ""),
            &[],
        );
        assert_eq!(out.status.code(), Some(2), "{written}: {doc}");
        assert_eq!(doc["errors"][0]["rule"], rule, "{written}");
        assert_eq!(doc["errors"][0]["line"], 3, "{written}");
        let message = doc["errors"][0]["message"].as_str().unwrap();
        assert!(message.contains(proposal), "{written}: {message}");
    }
}

/// Property: `disk_free_min` as a size or a percent gives the four thresholds × 1, × 4/3, × 5/3, × 2; `"auto"`, the
/// default from v0.3, gives the 10 GB floor with a computed origin; a bare number and a percent outside 10 to 50 exit 2
/// with a message. Source of truth: docs/spec/flow.md#disk (the factors, the "15%" column) and
/// docs/spec/config.md#resources (the forms, the floor of "auto"); 200 GB computed by hand.
#[test]
fn disk_free_min_forms() {
    let (out, doc) = check(&with("disk-size", "", "disk_free_min = \"200GB\"\n"), &[]);
    assert_eq!(out.status.code(), Some(0), "{doc}");
    let d = &doc["disk"];
    assert_eq!(d["refuse"]["bytes"], 200_000_000_000_u64);
    assert_eq!(d["collection_stop"]["bytes"], 266_666_666_666_u64);
    assert_eq!(d["history_stop"]["bytes"], 333_333_333_333_u64);
    assert_eq!(d["alert"]["bytes"], 400_000_000_000_u64);
    assert_eq!(value(&doc, "resources.disk_free_min"), 200_000_000_000_u64);

    let (out, doc) = check(&with("disk-percent", "", "disk_free_min = \"15%\"\n"), &[]);
    assert_eq!(out.status.code(), Some(0), "{doc}");
    let d = &doc["disk"];
    for (key, percent) in [
        ("refuse", 15.0),
        ("collection_stop", 20.0),
        ("history_stop", 25.0),
        ("alert", 30.0),
    ] {
        assert_eq!(d[key]["percent"], percent, "{key}");
    }

    // Without the key and written: the 10 GB floor of "auto" on a new installation, computed.
    for (name, line) in [
        ("disk-default", ""),
        ("disk-auto", "disk_free_min = \"auto\"\n"),
    ] {
        let (out, doc) = check(&with(name, "", line), &[]);
        assert_eq!(out.status.code(), Some(0), "{name}: {doc}");
        assert_eq!(doc["disk"]["refuse"]["bytes"], 10_000_000_000_u64);
        assert_eq!(doc["disk"]["history_stop"]["bytes"], 16_666_666_666_u64);
        let origin = doc["values"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["key"] == "resources.disk_free_min")
            .unwrap()["origin"]
            .clone();
        assert_eq!(origin, "computed: auto, the 10 GB floor (no partition yet)");
    }

    for (written, rule) in [
        ("200", "unit"),
        ("\"200\"", "unit"),
        ("\"5%\"", "disk-free-min"),
        ("\"51%\"", "disk-free-min"),
        ("\"15.5%\"", "disk-free-min"),
    ] {
        let (out, doc) = check(
            &with("disk-bad", "", &format!("disk_free_min = {written}\n")),
            &[],
        );
        assert_eq!(out.status.code(), Some(2), "{written}: {doc}");
        assert_eq!(doc["errors"][0]["rule"], rule, "{written}");
        assert_eq!(doc["errors"][0]["line"], 5, "{written}");
        let message = doc["errors"][0]["message"].as_str().unwrap();
        assert!(
            message.contains("\"15%\"") || message.contains("%\""),
            "{written}: {message}"
        );
    }
}

/// Property: `bandwidth` and `transfer_per_month` take their unit or "0" for no limit; the history pool follows
/// `bandwidth` at 80 sockets per MB/s; expected live traffic above `transfer_per_month` is a warning. Source of truth:
/// docs/spec/config.md#resources and #constants ("History pool"), the 2.2 TB a month of live at 3 M a day.
#[test]
fn network_limits() {
    let (out, doc) = check(
        &relays_file_with(
            "limits",
            500,
            "16GB",
            "bandwidth = \"1MB/s\"\ntransfer_per_month = \"0\"\n",
        ),
        &[],
    );
    assert_eq!(out.status.code(), Some(0), "{doc}");
    assert_eq!(doc["collect"]["history_pool"], 80);
    assert!(doc["traffic"]["transfer_per_month_bytes"].is_null());
    let (out, doc) = check(
        &relays_file_with("no-bandwidth", 500, "16GB", "bandwidth = \"0\"\n"),
        &[],
    );
    assert_eq!(out.status.code(), Some(0), "{doc}");
    assert_eq!(doc["collect"]["history_pool"], 500);
    assert!(doc["traffic"]["bandwidth_bytes_per_s"].is_null());

    let (out, doc) = check(
        &relays_file_with("transfer", 500, "16GB", "transfer_per_month = \"1TB\"\n"),
        &[],
    );
    assert_eq!(out.status.code(), Some(0), "{doc}");
    assert_eq!(doc["warnings"][0]["rule"], "transfer");
    let live = doc["traffic"]["live_month_bytes"].as_u64().unwrap();
    assert!(
        (2_150_000_000_000..2_250_000_000_000).contains(&live),
        "{live}"
    );

    for (key, written, rule) in [
        ("bandwidth", "5", "unit"),
        ("bandwidth", "\"5MB\"", "unit"),
        ("bandwidth", "\"5\"", "unit"),
        ("transfer_per_month", "500", "unit"),
        ("transfer_per_month", "true", "type"),
    ] {
        let (out, doc) = check(&with("limit-bad", "", &format!("{key} = {written}\n")), &[]);
        assert_eq!(out.status.code(), Some(2), "{key} = {written}: {doc}");
        assert_eq!(doc["errors"][0]["rule"], rule, "{key} = {written}");
    }
}

/// Property: on the load test file `config check` prints 3,600 sockets as 2,000 live and a history pool of 1,600, and
/// exits 0. Source of truth: docs/EXIT.md#v0.2 row 1 and the setup of docs/spec/flow.md#load-test (`memory = "24GB"`,
/// 2,000 relays, `bandwidth = "20MB/s"`, `connections = "auto"`).
#[test]
fn load_test_file_gives_3600_sockets() {
    let path = relays_file_with("loadtest", 2000, "24GB", "bandwidth = \"20MB/s\"\n");
    let out = bin().args(["config", "check"]).arg(&path).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains("3,600 → 2,000 live + 1,600 history"),
        "{text}"
    );
}

fn relays_file_with(name: &str, n: usize, memory: &str, resources: &str) -> PathBuf {
    let path = relays_file(name, n, memory, None);
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push_str(resources);
    std::fs::write(&path, text).unwrap();
    path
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

/// The lines of the first fenced block after `anchor` whose fence opens with `fence`.
fn block(text: &str, anchor: &str, fence: &str) -> String {
    let part = text
        .split(&format!("<a id=\"{anchor}\"></a>"))
        .nth(1)
        .unwrap();
    let start = part.find(fence).unwrap() + fence.len();
    let body = &part[start..];
    let body = &body[body.find('\n').unwrap() + 1..];
    body[..body.find("\n```").unwrap() + 1].to_owned()
}

/// Property: every row of the `--kind` example gets its level, its rule, its origin and its class, and the two filter
/// lines are those of the example; partly overlapping ranges and `lean` for kind 20001 exit 2. Source of truth: the
/// `--kind` example of docs/spec/config.md#filters, read from the spec text; the three rules sit on lines 14 to 16 of
/// the file written here, the lines its origin column names.
#[test]
fn kind_precedence() {
    let example = block(&spec("config.md"), "filters", "```");
    let mut lines = example.lines();
    let command = lines.next().unwrap();
    let asked: Vec<&str> = command.split("--kind ").skip(1).map(|k| k.trim()).collect();
    let header = lines.by_ref().find(|l| l.starts_with("kind ")).unwrap();
    let at = |word: &str| header.find(word).unwrap();
    let columns = [0, at("level"), at("rule"), at("origin"), at("NIP-01")];
    let mut rows = Vec::new();
    let mut filters = Vec::new();
    for l in lines {
        if let Some(rest) = l.strip_prefix("live filter") {
            filters.push(rest.trim().to_owned());
        } else if let Some(rest) = l.strip_prefix("history filter") {
            filters.push(rest.trim().to_owned());
        } else {
            let cell = |i: usize| {
                let end = columns.get(i + 1).copied().unwrap_or(l.len()).min(l.len());
                l[columns[i]..end].trim().to_owned()
            };
            rows.push([cell(0), cell(1), cell(2), cell(3), cell(4)]);
        }
    }
    assert_eq!(rows.len(), asked.len(), "{rows:?}");
    let mut text = "[collect]\nrelays = [\"wss://relay.example.com\"]\n".to_owned();
    while text.lines().count() < 12 {
        text.push_str("# a line so the rules sit where the example says\n");
    }
    text.push_str(
        "[collect.kinds]\n\"7\" = \"meta\"\naddressable = \"lean\"\n\"24133\" = \"full\"\n[resources]\nmemory = \"6GB\"\n",
    );
    let path = named("kind-precedence", &text);
    let mut args = Vec::new();
    for k in &asked {
        args.extend(["--kind", k]);
    }
    let (out, doc) = check(&path, &args);
    assert_eq!(out.status.code(), Some(0), "{doc}");
    let got: Vec<[String; 5]> = doc["kinds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| {
            [
                k["kind"].to_string(),
                k["level"].as_str().unwrap().to_owned(),
                k["rule"].as_str().unwrap().to_owned(),
                k["origin"].as_str().unwrap().to_owned(),
                k["class"].as_str().unwrap().to_owned(),
            ]
        })
        .collect();
    assert_eq!(got, rows);
    assert_eq!(
        [
            doc["filters"]["live"].clone(),
            doc["filters"]["history"].clone()
        ],
        [filters[0].as_str(), filters[1].as_str()]
    );

    for (name, rules, rule) in [
        (
            "overlap",
            "\"1000-2000\" = \"lean\"\n\"1500-2500\" = \"meta\"\n",
            "overlap",
        ),
        ("ephemeral-lean", "\"20001\" = \"lean\"\n", "ephemeral-lean"),
    ] {
        let path = named(
            name,
            &format!(
                "[collect]\nrelays = [\"wss://relay.example.com\"]\n[collect.kinds]\n{rules}[resources]\nmemory = \"6GB\"\n"
            ),
        );
        let (out, doc) = check(&path, &["--kind", "20001"]);
        assert_eq!(out.status.code(), Some(2), "{name}: {doc}");
        assert_eq!(doc["errors"][0]["rule"], rule, "{name}");
        assert_eq!(doc["errors"][0]["line"], 4, "{name}");
    }
}

/// The relays of a worked case, as a file writes them: `"discovered"`, the first N URLs of the seed list for
/// `seeds:N`, or one URL that the list does not hold.
fn relays_of(case: &str) -> String {
    if let Some(n) = case.split("seeds:").nth(1).map(|r| {
        r.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
    }) {
        let urls: Vec<String> = (1..=n.parse::<usize>().unwrap())
            .map(|i| format!("\"{}\"", common::seed_url(i)))
            .collect();
        format!("[{}]", urls.join(", "))
    } else if case.contains("outside the seed list") {
        "[\"wss://outside.example.org\"]".to_owned()
    } else {
        "\"discovered\"".to_owned()
    }
}

/// Property: each worked case gives its socket room, its live and history sockets and its computed need, the one
/// without room the error that names `seeds:20`. Source of truth: the worked-cases table of
/// docs/spec/config.md#shares, read from the spec text, with the seed list fixture at the network rate of its row
/// (3.0 M, and 10 M for the planning rate).
#[test]
fn shares_worked_cases() {
    let text = spec("config.md");
    let part = text.split("<a id=\"shares\"></a>").nth(1).unwrap();
    let rows: Vec<Vec<String>> = part
        .lines()
        .filter(|l| l.starts_with("| ") && l.matches('|').count() == 7)
        .map(|l| l.split('|').map(|c| c.trim().to_owned()).collect())
        .filter(|r: &Vec<String>| r[2].starts_with("`\""))
        .collect();
    assert_eq!(rows.len(), 8, "the worked cases: {rows:?}");
    let number = |cell: &str| -> f64 {
        cell.chars()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == ',')
            .filter(|c| *c != ',')
            .collect::<String>()
            .trim_end_matches('.')
            .parse()
            .unwrap()
    };
    for r in &rows {
        let (case, memory, load, room, split, need) = (&r[1], &r[2], &r[3], &r[4], &r[5], &r[6]);
        let memory = memory.trim_matches(['`', '"']);
        let rate = if load.contains(" 10 M") {
            10_000_000
        } else {
            3_000_000
        };
        let path = file(
            "worked",
            &format!(
                "[collect]\nrelays = {}\n[resources]\nmemory = \"{memory}\"\n",
                relays_of(case)
            ),
        );
        let out = bin()
            .env("BIGBROTR_SEEDS", common::seeds(rate))
            .args(["config", "check", "--json"])
            .arg(&path)
            .output()
            .unwrap();
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        if room.starts_with("none") {
            assert_eq!(out.status.code(), Some(2), "{case}: {doc}");
            assert_eq!(doc["errors"][0]["rule"], "collect-share", "{case}");
            let named = need.split('`').nth(1).unwrap();
            let message = doc["errors"][0]["message"].as_str().unwrap();
            assert!(message.contains(&format!("({named},")), "{case}: {message}");
            continue;
        }
        // Collect of this build reads only a list (#1410): `"discovered"` is the one error, and the plan is printed.
        if relays_of(case).contains("discovered") {
            assert_eq!(out.status.code(), Some(2), "{case}: {doc}");
            assert_eq!(doc["errors"].as_array().unwrap().len(), 1, "{case}: {doc}");
            assert_eq!(doc["errors"][0]["rule"], "this-build", "{case}");
        } else {
            assert_eq!(out.status.code(), Some(0), "{case}: {doc}");
        }
        let c = &doc["collect"];
        assert_eq!(c["socket_room"].as_f64().unwrap(), number(room), "{case}");
        let sockets = format!("{} + {} = {}", c["live"], c["history_pool"], c["sockets"]);
        let want = split.split(';').next().unwrap().replace(',', "");
        assert_eq!(sockets, want, "{case}");
        #[allow(clippy::as_conversions)]
        let got = c["need_bytes"].as_u64().unwrap() as f64 / 1e9;
        assert!(
            (got - number(need)).abs() <= 0.05,
            "{case}: need {got} GB, the table says {need}"
        );
        if let Some(written) = need.split("→ `\"").nth(1) {
            let whole: u64 = written.split("GB").next().unwrap().parse().unwrap();
            let need_bytes = c["need_bytes"].as_u64().unwrap();
            assert_eq!(whole, need_bytes.div_ceil(1_000_000_000).max(6), "{case}");
        }
    }
}

/// Property: `config check` on `memory = "6GB"` with `relays = "discovered"` exits 2 and names `seeds:20`, in the
/// text for people too: the `config check` half of `relays::live_first_under_memory`. Source of truth:
/// docs/spec/config.md#shares (the test sentence) and the error example of docs/spec/config.md#errors.
#[test]
fn live_first_under_memory() {
    let path = named(
        "smallest-discovered",
        "[collect]\nrelays = \"discovered\"\n[resources]\nmemory = \"6GB\"\n",
    );
    let out = bin().args(["config", "check"]).arg(&path).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains("bigbrotr.toml:4:10: memory = \"6GB\" gives collect 1.08 GB"),
        "{text}"
    );
    for part in [
        "1,812 active relays, 3.0 M events a day",
        "its fixed parts need 1.16 GB",
        "Write memory >= \"7GB\" (331 of 1,812 relays live), memory >= \"11GB\" (every relay live), or relays = \
         the first 20 URLs of config/seeds.txt (seeds:20, need 5.9 GB)",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
}

/// Property: on the default file every value has the origin of the example, the `setup` line names only the open
/// gaps and none when all are closed, `--strict` exits 0, and with `provenance = "off"` `--strict` exits 3; its
/// `relays = "discovered"` is the one error, `this-build`, as collect of this build reads only a list (#1410), so the
/// exit codes are read on the same file with one listed relay. Source of truth: the default file of
/// docs/spec/config.md#example-default and the output of the example of docs/spec/config.md#config-check, read from
/// the spec text; keys of later releases in the example (`keep`, `auth`, `[census.publish]`, `[rank]`) are named here
/// and must be the only ones missing.
#[test]
fn check_origins() {
    let text = spec("config.md");
    let file_text = block(&text, "example-default", "```toml");
    let output = block(&text, "config-check", "```");
    let mut rows = Vec::new();
    let mut setup_line = None;
    for l in output
        .lines()
        .skip_while(|l| !l.starts_with("key "))
        .skip(1)
    {
        if l.starts_with("filters") {
            break;
        }
        let cells: Vec<&str> = l
            .split("  ")
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .collect();
        rows.push((cells[0].to_owned(), (*cells.last().unwrap()).to_owned()));
    }
    for l in output.lines() {
        if let Some(rest) = l.strip_prefix("setup") {
            setup_line = Some(rest.trim().to_owned());
        }
    }
    assert!(rows.len() >= 15, "{rows:?}");
    let path = named("default", &file_text);
    let (out, doc) = check(&path, &["--strict"]);
    assert_eq!(out.status.code(), Some(2), "{doc}");
    let rules: Vec<&Value> = doc["errors"].as_array().unwrap().iter().collect();
    assert_eq!(rules.len(), 1, "{doc}");
    assert_eq!(rules[0]["rule"], "this-build");
    assert_eq!(rules[0]["line"], 9);
    assert_eq!(doc["warnings"], serde_json::json!([]));
    let listed_text = file_text.replace(
        "relays = \"discovered\"",
        "relays = [\"wss://relay.example.com\"]",
    );
    let listed = named("default-listed", &listed_text);
    let (out, doc_listed) = check(&listed, &["--strict"]);
    assert_eq!(out.status.code(), Some(0), "{doc_listed}");
    let got: Vec<(String, String)> = doc["values"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            (
                v["key"].as_str().unwrap().to_owned(),
                v["origin"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let mut later = Vec::new();
    for (key, origin) in &rows {
        match got.iter().find(|(k, _)| k == key) {
            Some((_, o)) => assert_eq!(o, origin, "{key}"),
            None => later.push(key.as_str()),
        }
    }
    assert_eq!(
        later,
        [
            "collect.keep",
            "collect.auth",
            "census.publish.enabled",
            "rank.seeds",
            "rank.publish.enabled"
        ]
    );
    // Every gap open: the line of the example.
    assert_eq!(
        doc["setup"],
        serde_json::json!(["backup none", "notify off", "heartbeat off"])
    );
    let shown = String::from_utf8(
        bin()
            .args(["config", "check"])
            .arg(&path)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let setup_line = setup_line.unwrap();
    assert!(shown.contains(&format!("setup\t{setup_line}")), "{shown}");

    // A backup target and notify_url set: only the heartbeat is named; all three set: no setup line.
    let secret = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("config-named/notify_url");
    std::fs::write(&secret, "https://hooks.example.com/secret-path\n").unwrap();
    let run = |heartbeat: bool| {
        let mut cmd = bin();
        cmd.env("BIGBROTR_BACKUP_URL", "file:///backup")
            .env("BIGBROTR_NOTIFY_URL_FILE", &secret);
        if heartbeat {
            cmd.env("BIGBROTR_HEARTBEAT_URL_FILE", &secret);
        }
        let json = cmd
            .args(["config", "check", "--json", "--strict"])
            .arg(&listed)
            .output()
            .unwrap();
        assert_eq!(json.status.code(), Some(0));
        let mut cmd = bin();
        cmd.env("BIGBROTR_BACKUP_URL", "file:///backup")
            .env("BIGBROTR_NOTIFY_URL_FILE", &secret);
        if heartbeat {
            cmd.env("BIGBROTR_HEARTBEAT_URL_FILE", &secret);
        }
        let shown = String::from_utf8(
            cmd.args(["config", "check"])
                .arg(&listed)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        let doc: Value = serde_json::from_slice(&json.stdout).unwrap();
        (doc["setup"].clone(), shown)
    };
    let (setup, shown) = run(false);
    assert_eq!(setup, serde_json::json!(["heartbeat off"]));
    let line = shown.lines().find(|l| l.starts_with("setup")).unwrap();
    assert_eq!(
        line,
        "setup\theartbeat off (secret file heartbeat_url: deploy.md#monitoring)"
    );
    assert!(!shown.contains("secret-path"), "{shown}");
    let (setup, shown) = run(true);
    assert_eq!(setup, serde_json::json!([]));
    assert!(!shown.lines().any(|l| l.starts_with("setup")), "{shown}");

    // provenance = "off": a warning, so --strict exits 3.
    let off = named(
        "provenance-off",
        &listed_text.replace("# provenance = \"all\"", "provenance = \"off\""),
    );
    let (out, doc) = check(&off, &["--strict"]);
    assert_eq!(out.status.code(), Some(3), "{doc}");
    assert_eq!(doc["warnings"][0]["rule"], "provenance");
    let (out, _) = check(&off, &[]);
    assert_eq!(out.status.code(), Some(0));
}

/// Property: each v0.3 error row of the error table exits 2 with the file, the line, the key and one fix, and an
/// `[alerts]` table with a URL never prints the URL. Source of truth: the rows of docs/spec/config.md#errors that a
/// v0.3 binary reads (the `.env` and bind source rows: #v03-deploy-config-env; later keys: one row each), one file
/// per row written here, the line counted in its text.
#[test]
fn errors_v03() {
    let relays = "relays = [\"wss://relay.example.com\"]\n";
    let res = "[resources]\nmemory = \"6GB\"\n";
    let kinds = |rules: &str| format!("[collect]\n{relays}[collect.kinds]\n{rules}{res}");
    let collect = |line: &str| format!("[collect]\n{relays}{line}{res}");
    let cases: Vec<(&str, String, &str, u32, &str)> = vec![
        (
            "unknown key",
            collect("relay = [\"wss://a.example.com\"]\n"),
            "unknown-key",
            3,
            "relay",
        ),
        (
            "wrong type",
            format!("[collect]\nrelays = 5\n{res}"),
            "type",
            2,
            "collect.relays",
        ),
        (
            "missing unit",
            format!("[collect]\n{relays}[resources]\nmemory = 6\n"),
            "unit",
            4,
            "resources.memory",
        ),
        (
            "unknown unit",
            format!("[collect]\n{relays}[resources]\nmemory = \"32G\"\n"),
            "unit",
            4,
            "resources.memory",
        ),
        (
            "empty relays",
            format!("[collect]\nrelays = []\n{res}"),
            "empty-relays",
            2,
            "collect.relays",
        ),
        (
            "credentials",
            format!("[collect]\nrelays = [\"wss://alice:pw@relay.example.com\"]\n{res}"),
            "credentials",
            2,
            "collect.relays[0]",
        ),
        (
            "url rules",
            format!("[collect]\nrelays = [\"wss://10.0.0.1\"]\n{res}"),
            "url-rules",
            2,
            "collect.relays[0]",
        ),
        (
            "since future",
            collect("since = \"2999-01-01\"\n"),
            "since-future",
            3,
            "collect.since",
        ),
        (
            "short duration",
            collect("since = \"7d\"\n"),
            "short-duration",
            3,
            "collect.since",
        ),
        (
            "unknown level",
            kinds("\"7\" = \"header\"\n"),
            "level",
            4,
            "collect.kinds.\"7\"",
        ),
        (
            "lean for ephemeral",
            kinds("\"20001\" = \"lean\"\n"),
            "ephemeral-lean",
            4,
            "collect.kinds.\"20001\"",
        ),
        (
            "class rule for ephemeral",
            kinds("ephemeral = \"full\"\n"),
            "ephemeral-class",
            4,
            "collect.kinds.ephemeral",
        ),
        (
            "kind out of range",
            kinds("\"70000\" = \"full\"\n"),
            "kind",
            4,
            "collect.kinds.\"70000\"",
        ),
        (
            "partly overlapping",
            kinds("\"1000-2000\" = \"lean\"\n\"1500-2500\" = \"meta\"\n"),
            "overlap",
            4,
            "collect.kinds.\"1000-2000\"",
        ),
        (
            "every kind skip",
            format!(
                "[collect]\n{relays}default = \"skip\"\n[collect.kinds]\nencrypted = \"skip\"\n{res}"
            ),
            "all-skip",
            3,
            "collect.default",
        ),
        (
            "below the smallest memory",
            format!("[collect]\n{relays}[resources]\nmemory = \"5GB\"\n"),
            "smallest-memory",
            4,
            "resources.memory",
        ),
        (
            "collect share",
            "[collect]\nrelays = \"discovered\"\n[resources]\nmemory = \"6GB\"\n".to_owned(),
            "collect-share",
            4,
            "resources.memory",
        ),
        (
            "connections",
            format!("[collect]\n{relays}{res}connections = 600\n"),
            "collect-share",
            5,
            "resources.connections",
        ),
        (
            "alert target",
            format!(
                "[collect]\n{relays}{res}[alerts]\nnotify_url = \"https://hooks.example.com/secret-path\"\n"
            ),
            "alert-target",
            5,
            "alerts",
        ),
        (
            "later network",
            collect("networks = [\"clearnet\", \"tor\"]\n"),
            "later-release",
            3,
            "collect.networks[1]",
        ),
        (
            "later key",
            collect("auth = \"on\"\n"),
            "later-release",
            3,
            "auth in [collect]",
        ),
        (
            "later table",
            format!("[collect]\n{relays}{res}[identity]\nname = \"ops\"\n"),
            "later-release",
            5,
            "[identity]",
        ),
        (
            "later census key",
            format!("[collect]\n{relays}{res}[census]\nwrite_probe = true\n"),
            "later-release",
            6,
            "write_probe in [census]",
        ),
    ];
    let fixes = ["write", "remove", "split", "did you mean", "keep", "list"];
    for (name, text, rule, line, key) in cases {
        let path = named(&name.replace(' ', "-"), &text);
        let (out, doc) = check(&path, &[]);
        assert_eq!(out.status.code(), Some(2), "{name}: {doc}");
        let e = &doc["errors"].as_array().unwrap()[..];
        assert!(!e.is_empty(), "{name}");
        let e = e
            .iter()
            .find(|e| e["rule"] == rule)
            .unwrap_or_else(|| panic!("{name}: {doc}"));
        assert_eq!(e["line"], line, "{name}: {e}");
        assert_eq!(e["key"], key, "{name}: {e}");
        let message = e["message"].as_str().unwrap().to_lowercase();
        assert!(
            fixes.iter().any(|f| message.contains(f)),
            "{name}: no fix in {message}"
        );
        let shown = String::from_utf8(
            bin()
                .args(["config", "check"])
                .arg(&path)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        assert!(
            shown.contains(&format!("bigbrotr.toml:{line}:")),
            "{name}: {shown}"
        );
        assert!(
            !shown.contains("secret-path") && !doc.to_string().contains("secret-path"),
            "{name}"
        );
    }
}

/// Property: a kind list keeps current state honest only with kinds 5 and 62 at `lean` or richer, a `skip` inside an
/// open default warns and proposes `meta`, the filters list the kept kinds only with `default = "skip"` and at most
/// 64 of them, and no note says that encrypted content is not stored while collect of this build stores it (#1410):
/// the `encrypted` row says so. Source of truth: the bullets and the example warning of docs/spec/config.md#filters,
/// and the note of #config-check.
#[test]
fn level_warnings_and_filters() {
    let file = |name: &str, collect: &str, kinds: &str| {
        named(
            name,
            &format!(
                "[collect]\nrelays = [\"wss://relay.example.com\"]\n{collect}[collect.kinds]\n{kinds}[resources]\nmemory = \"6GB\"\n"
            ),
        )
    };
    let list = file(
        "kind-list",
        "default = \"skip\"\n",
        "encrypted = \"skip\"\n\"0\" = \"full\"\n\"3\" = \"full\"\n\"10002\" = \"full\"\n",
    );
    let (out, doc) = check(&list, &[]);
    assert_eq!(out.status.code(), Some(0), "{doc}");
    let w = &doc["warnings"][0];
    assert_eq!(w["rule"], "deletions");
    assert_eq!(w["line"], 3);
    let message = w["message"].as_str().unwrap();
    assert!(
        message
            .starts_with("default = \"skip\" keeps replaceable or addressable kinds 0, 3, 10002"),
        "{message}"
    );
    assert!(
        message.ends_with("add \"5\" = \"lean\" and \"62\" = \"lean\""),
        "{message}"
    );
    assert_eq!(
        doc["filters"]["live_kinds"],
        serde_json::json!([0, 3, 10002])
    );
    assert_eq!(
        doc["filters"]["history_kinds"],
        serde_json::json!([0, 3, 10002])
    );
    assert_eq!(doc["notes"], serde_json::json!([]), "{doc}");
    assert!(
        row(&doc, "collect.kinds.encrypted")["not_applied"]
            .as_str()
            .unwrap()
            .contains("#644"),
        "{doc}"
    );
    // The two lines that `init --kinds` writes end the warning.
    let honest = file(
        "kind-list-honest",
        "default = \"skip\"\n",
        "encrypted = \"skip\"\n\"0\" = \"full\"\n\"5\" = \"lean\"\n\"62\" = \"lean\"\n",
    );
    let (out, doc) = check(&honest, &["--strict"]);
    assert_eq!(out.status.code(), Some(0), "{doc}");

    let open = file(
        "open-skip",
        "",
        "encrypted = \"full\"\n\"30078\" = \"skip\"\n",
    );
    let (out, doc) = check(&open, &[]);
    assert_eq!(out.status.code(), Some(0), "{doc}");
    let w = &doc["warnings"][0];
    assert_eq!(w["rule"], "skip-refetch");
    assert_eq!(w["line"], 5);
    assert!(
        w["message"].as_str().unwrap().contains("consider \"meta\""),
        "{w}"
    );
    assert!(doc["filters"]["live_kinds"].is_null());
    assert_eq!(doc["notes"], serde_json::json!([]));

    // More than 64 kept kinds: the filter asks for all kinds.
    let wide = file("wide", "default = \"skip\"\n", "\"1000-1064\" = \"meta\"\n");
    let (out, doc) = check(&wide, &[]);
    assert_eq!(out.status.code(), Some(0), "{doc}");
    assert!(doc["filters"]["live_kinds"].is_null(), "{doc}");

    // Only ephemeral kinds kept: relays do not keep them, so history sends no request, and the text never shows
    // `kinds []`, which a relay can read as all kinds.
    let ephemeral = file(
        "only-ephemeral",
        "default = \"skip\"\n",
        "encrypted = \"skip\"\n\"20001\" = \"full\"\n",
    );
    let (out, doc) = check(&ephemeral, &[]);
    assert_eq!(out.status.code(), Some(0), "{doc}");
    assert_eq!(doc["filters"]["live_kinds"], serde_json::json!([20001]));
    assert_eq!(doc["filters"]["history_kinds"], serde_json::json!([]));
    let history = doc["filters"]["history"].as_str().unwrap();
    assert!(history.starts_with("no request"), "{history}");
    assert!(!history.contains("[]"), "{history}");
}

/// Property: the rates come from the seed list, so a list that cannot be read refuses the file and names the list;
/// the rate of the header moves the dedupe map. Source of truth: docs/spec/census.md#seeds ("What reads it": no
/// estimate uses a constant of the code) and the map of docs/spec/config.md#shares (2 days × events a day × 64 B).
#[test]
fn seed_list_is_read() {
    let path = file(
        "seeds-read",
        "[collect]\nrelays = \"discovered\"\n[resources]\nmemory = \"16GB\"\n",
    );
    let bad = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("seeds/bad.txt");
    std::fs::write(&bad, "# date: 2027-01-20\nwss://a.example.com\n").unwrap();
    for (list, part) in [
        (PathBuf::from("/nonexistent/seeds.txt"), "cannot read"),
        (bad, "line 2"),
    ] {
        let out = bin()
            .env("BIGBROTR_SEEDS", &list)
            .args(["config", "check", "--json"])
            .arg(&path)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["errors"][0]["rule"], "seeds");
        assert!(
            doc["errors"][0]["message"].as_str().unwrap().contains(part),
            "{doc}"
        );
    }
    for rate in [3_000_000_u64, 10_000_000] {
        let out = bin()
            .env("BIGBROTR_SEEDS", common::seeds(rate))
            .args(["config", "check", "--json"])
            .arg(&path)
            .output()
            .unwrap();
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["collect"]["events_per_day"], rate, "{doc}");
        assert_eq!(doc["collect"]["dedupe_map_bytes"], 2 * rate * 64);
        assert_eq!(doc["collect"]["relays"], 1812);
    }
}

/// Property: a key `notify_url` or `heartbeat_url` in any table, also a table inside an array, is an `alert-target`
/// error, and no message of the run prints its value, in text or JSON, on stdout or stderr. Source of truth: the
/// alert target row of docs/spec/config.md#errors ("in any table", "never prints the value"); the inputs are the
/// failing cases of the review of #1130.
#[test]
fn alert_target_in_any_table_is_never_printed() {
    let relays = "[collect]\nrelays = [\"wss://relay.example.com\"]\n";
    let cases = [
        (
            "inline-table",
            format!(
                "{relays}[resources]\nmemory = {{notify_url = \"https://hooks.example.com/SECRET1\"}}\n"
            ),
            "resources.memory.notify_url",
        ),
        (
            "canary-array",
            format!(
                "{relays}[resources]\nmemory = \"6GB\"\n[census]\ncanary = [{{notify_url = \"https://hooks.example.com/SECRET1\"}}]\n"
            ),
            "census.canary[0].notify_url",
        ),
        (
            "networks-array",
            format!(
                "{relays}networks = [{{heartbeat_url = \"https://hooks.example.com/SECRET1\"}}]\n[resources]\nmemory = \"6GB\"\n"
            ),
            "collect.networks[0].heartbeat_url",
        ),
        (
            "nested-array",
            format!(
                "{relays}relays_extra = [[{{x = {{heartbeat_url = \"https://hooks.example.com/SECRET1\"}}}}]]\n[resources]\nmemory = \"6GB\"\n"
            ),
            "collect.relays_extra[0][0].x.heartbeat_url",
        ),
    ];
    for (name, text, key) in cases {
        let path = named(&format!("alert-{name}"), &text);
        let (json, doc) = check(&path, &[]);
        assert_eq!(json.status.code(), Some(2), "{name}: {doc}");
        assert!(
            doc["errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["rule"] == "alert-target" && e["key"] == key),
            "{name}: {doc}"
        );
        let text_run = bin().args(["config", "check"]).arg(&path).output().unwrap();
        assert_eq!(text_run.status.code(), Some(2), "{name}");
        for out in [&json, &text_run] {
            for stream in [&out.stdout, &out.stderr] {
                let s = String::from_utf8_lossy(stream);
                assert!(
                    !s.contains("SECRET1") && !s.contains("hooks.example.com"),
                    "{name}: {s}"
                );
            }
        }
    }
}

/// The keys that collect of this build reads but does not apply, and the value that it does apply of each, read from
/// the collect role (`crates/bigbrotr/src/collect/mod.rs`: the actors get `KindPolicy::all(Level::Full)`, one socket
/// per listed relay, live only, a sighting of every copy, no governor; no census role) and measured in #1410 (92% of
/// the ephemeral events and the content of the encrypted kinds stored). `None`: no value of the key is applied.
const NOT_APPLIED: &[(&str, Option<&str>)] = &[
    ("collect.since", Some("\"none\"")),
    ("collect.provenance", Some("\"all\"")),
    ("collect.default", Some("\"full\"")),
    ("collect.kinds.encrypted", Some("\"full\"")),
    ("collect.kinds.\"7\"", Some("\"full\"")),
    ("ephemeral kinds", None),
    ("census.canary", None),
    ("resources.connections", None),
    ("resources.disk_free_min", None),
    ("resources.bandwidth", None),
    ("resources.transfer_per_month", None),
];

/// Property: each key that collect of this build does not apply is printed as not applied in this build, in the JSON
/// (`not_applied`) and in the text (its origin column), and only those; written with the value that collect applies,
/// a key is applied; the note "encrypted content is not stored" never prints, as collect stores it. Source of truth:
/// `NOT_APPLIED`, read from the collect role, and the acceptance of #1410.
#[test]
fn not_applied_in_this_build() {
    let applied: Vec<&str> = vec![
        "collect.relays",
        "collect.networks",
        "collect.max_event_size",
        "resources.memory",
    ];
    let other = |value: &str| match value {
        "\"none\"" => "\"30 days\"",
        "\"all\"" => "\"off\"",
        _ => "\"lean\"",
    };
    let write = |name: &str, pick: &dyn Fn(&str) -> String| {
        let value = |key: &str| {
            let (_, v) = NOT_APPLIED.iter().find(|(k, _)| *k == key).unwrap();
            pick(v.unwrap())
        };
        named(
            name,
            &format!(
                "[collect]\nrelays = [\"wss://relay.example.com\"]\nsince = {}\nprovenance = {}\ndefault = {}\n\
                 [collect.kinds]\nencrypted = {}\n\"7\" = {}\n[census]\ncanary = [\"wss://canary.example.com\"]\n\
                 [resources]\nmemory = \"6GB\"\nconnections = 30\ndisk_free_min = \"20GB\"\nbandwidth = \"2MB/s\"\n\
                 transfer_per_month = \"500GB\"\n",
                value("collect.since"),
                value("collect.provenance"),
                value("collect.default"),
                value("collect.kinds.encrypted"),
                value("collect.kinds.\"7\""),
            ),
        )
    };
    let unapplied = write("not-applied", &|v| other(v).to_owned());
    let applied_values = write("applied-values", &|v| v.to_owned());
    for (path, values_applied) in [(&unapplied, false), (&applied_values, true)] {
        let (out, doc) = check(path, &[]);
        assert_eq!(out.status.code(), Some(0), "{doc}");
        let text = String::from_utf8(
            bin()
                .args(["config", "check"])
                .arg(path)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        for (key, value) in NOT_APPLIED {
            let expected = !(values_applied && value.is_some());
            let why = &row(&doc, key)["not_applied"];
            assert_eq!(why.is_string(), expected, "{key} {why}: {doc}");
            let line = text
                .lines()
                .find(|l| l.starts_with(&format!("{key}\t")))
                .unwrap_or_else(|| panic!("no line {key}: {text}"));
            assert_eq!(
                line.contains("· not applied in this build: "),
                expected,
                "{line}"
            );
            if let Some(why) = why.as_str() {
                assert!(line.ends_with(why), "{line}");
            }
        }
        for key in &applied {
            assert!(row(&doc, key)["not_applied"].is_null(), "{key}: {doc}");
        }
        assert_eq!(doc["notes"], serde_json::json!([]), "{doc}");
        assert!(!text.contains("encrypted content is not stored"), "{text}");
    }
}

/// The level at which collect of this build stores `kind`: every kind `full`, every ephemeral kind (20000 to 29999)
/// `skip` (`crates/bigbrotr/src/collect/mod.rs`, #1291; docs/spec/collect.md#verification).
fn collect_level(kind: u32) -> &'static str {
    if (20000..=29999).contains(&kind) {
        "skip"
    } else {
        "full"
    }
}

/// `config check` of `path` in JSON and in text, with no engine URL: it needs no database user.
fn check_alone(path: &PathBuf, extra: &[&str]) -> (Option<i32>, Value, String) {
    let run = |json: bool| {
        let mut cmd = bin();
        cmd.env_remove("BIGBROTR_CLICKHOUSE_URL")
            .env_remove("BIGBROTR_POSTGRES_URL")
            .args(["config", "check"]);
        if json {
            cmd.arg("--json");
        }
        cmd.arg(path).args(extra).output().unwrap()
    };
    let json = run(true);
    let text = run(false);
    assert_eq!(json.status.code(), text.status.code());
    let doc = serde_json::from_slice(&json.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&json.stdout)));
    (
        json.status.code(),
        doc,
        String::from_utf8(text.stdout).unwrap(),
    )
}

/// Property: a rule of `[collect.kinds]` is marked not applied in this build exactly when collect of this build does
/// not store each of its kinds at its level, in `--json` and in the text; a rule that names an ephemeral kind at
/// `full` or `meta` (one kind, a range, a range that crosses either end of 20000-29999, a range nested in another, a
/// kind at each end) has the reason "collect of this build skips ephemeral kinds", a rule wholly outside keeps the
/// mark it had, `--kind 24133` says that kind is not stored at `full` in this build, and `--kind` marks each kind
/// outside 20000-29999 that the file gives a level other than `full` (the encrypted group with its own reason). The
/// check reads only the file:
/// with no engine URL, and the same path rewritten between two checks gives the verdict of the file at each check.
/// Source of truth: `collect_level`, the policy that collect gives its actors (#1291), and the acceptance of #1509.
#[test]
fn ephemeral_rules_not_applied() {
    const SKIPS: &str = "collect of this build skips ephemeral kinds";
    const SKIPS_FULL: &str =
        "collect of this build skips ephemeral kinds and stores every other kind at full";
    const FULL: &str = "collect of this build stores every kind at full";
    let head = "[resources]\nmemory = \"6GB\"\n[collect]\nrelays = [\"wss://relay.example.com\"]\n[collect.kinds]\n";
    let cases: [(&str, &str, Option<&str>); 16] = [
        ("24133", "full", Some(SKIPS)),
        ("20000", "full", Some(SKIPS)),
        ("29999", "meta", Some(SKIPS)),
        ("19999", "meta", Some(FULL)),
        ("19999", "full", None),
        ("30000", "full", None),
        ("20000-29999", "meta", Some(SKIPS)),
        ("20000-29999", "full", Some(SKIPS)),
        ("19999-20000", "full", Some(SKIPS)),
        ("29999-30000", "meta", Some(SKIPS_FULL)),
        ("0-65535", "meta", Some(SKIPS_FULL)),
        ("20000-29999", "skip", None),
        ("24133-24133", "skip", None),
        ("19000-21000", "skip", Some(FULL)),
        ("10000-19999", "meta", Some(FULL)),
        ("30000-39999", "skip", Some(FULL)),
    ];
    for (i, (kinds, level, why)) in cases.into_iter().enumerate() {
        let (a, b) = kinds
            .split_once('-')
            .map_or((kinds, kinds), |(a, b)| (a, b));
        let (a, b): (u32, u32) = (a.parse().unwrap(), b.parse().unwrap());
        assert_eq!(
            why.is_none(),
            (a..=b).all(|k| collect_level(k) == level),
            "the table disagrees with collect: {kinds}"
        );
        let path = named(
            &format!("ephemeral-rule-{i}"),
            &format!("{head}\"{kinds}\" = \"{level}\"\n"),
        );
        let (code, doc, text) = check_alone(&path, &[]);
        assert_eq!(code, Some(0), "{kinds}: {doc}");
        let key = format!("collect.kinds.\"{kinds}\"");
        assert_eq!(row(&doc, &key)["not_applied"].as_str(), why, "{key}");
        let line = text
            .lines()
            .find(|l| l.starts_with(&format!("{key}\t")))
            .unwrap_or_else(|| panic!("no line {key}: {text}"));
        let origin = "bigbrotr.toml:6";
        match why {
            Some(why) => assert!(
                line.ends_with(&format!("{origin} · not applied in this build: {why}")),
                "{line}"
            ),
            None => assert!(line.ends_with(&format!("\t{origin}")), "{line}"),
        }
    }

    // A kind inside a range: each rule names ephemeral kinds, so both are marked.
    let nested = named(
        "ephemeral-nested",
        &format!("{head}\"20000-29999\" = \"meta\"\n\"24133\" = \"full\"\n"),
    );
    let (code, doc, _) = check_alone(&nested, &["--kind", "24133", "--kind", "24134"]);
    assert_eq!(code, Some(0), "{doc}");
    for key in ["collect.kinds.\"20000-29999\"", "collect.kinds.\"24133\""] {
        assert_eq!(row(&doc, key)["not_applied"], SKIPS, "{key}");
    }
    for (k, level) in [(0, "full"), (1, "meta")] {
        assert_eq!(doc["kinds"][k]["level"], level, "{doc}");
        assert_eq!(doc["kinds"][k]["not_applied"], SKIPS, "{doc}");
    }

    // The same key twice is refused by the TOML reader, so nothing is marked.
    let twice = named(
        "ephemeral-twice",
        &format!("{head}\"24133\" = \"full\"\n\"24133\" = \"meta\"\n"),
    );
    let (code, doc, _) = check_alone(&twice, &[]);
    assert_eq!(code, Some(2), "{doc}");
    assert_eq!(doc["errors"][0]["rule"], "toml", "{doc}");

    // `--kind` on the file of #1509: the kind at `full` by the file is skipped by collect; an ephemeral kind that no
    // rule names and a kind outside are stored at the level they print.
    let path = named("ephemeral-kind", &format!("{head}\"24133\" = \"full\"\n"));
    let asked = ["--kind", "24133", "--kind", "24134", "--kind", "1"];
    let (code, doc, text) = check_alone(&path, &asked);
    assert_eq!(code, Some(0), "{doc}");
    let expected = [
        ("24133", "full", Some(SKIPS)),
        ("24134", "skip", None),
        ("1", "full", None),
    ];
    for (i, (kind, level, why)) in expected.into_iter().enumerate() {
        let line = &doc["kinds"][i];
        assert_eq!(line["kind"].to_string(), kind, "{doc}");
        assert_eq!(line["level"], level, "{doc}");
        assert_eq!(line["not_applied"].as_str(), why, "{doc}");
        let row = text
            .lines()
            .find(|l| l.starts_with(&format!("{kind}\t")))
            .unwrap_or_else(|| panic!("no line {kind}: {text}"));
        assert_eq!(
            row.ends_with(&format!("ephemeral · not applied in this build: {SKIPS}")),
            why.is_some(),
            "{row}"
        );
    }

    // `--kind` outside 20000-29999: collect stores the kind at `full` whatever level the file gives it (the review's
    // file of #1526), so each kind at another level is marked; a kind of the encrypted group by that group gets the
    // group's reason. Edge kinds, a kind asked twice, and a kind past 65535 (refused, exit 2).
    const GROUP: &str =
        "collect of this build stores every kind at full (the encrypted group: #644)";
    let outside = named(
        "ephemeral-kind-outside",
        "[resources]\nmemory = \"6GB\"\n[collect]\nrelays = [\"wss://relay.example.com\"]\n\
         default = \"meta\"\n[collect.kinds]\n\"7\" = \"lean\"\n\"19000-21000\" = \"skip\"\n\
         \"30000\" = \"full\"\n\"13\" = \"meta\"\n",
    );
    // (kind, level by the file, reason): 4 and 30024 by the encrypted group (default `lean`), 13 named by a number,
    // 24133 by the ephemeral default `skip`.
    let expected: [(u32, &str, Option<&str>); 12] = [
        (7, "lean", Some(FULL)),
        (1, "meta", Some(FULL)),
        (0, "meta", Some(FULL)),
        (65535, "meta", Some(FULL)),
        (19500, "skip", Some(FULL)),
        (20500, "skip", None),
        (30000, "full", None),
        (4, "lean", Some(GROUP)),
        (30024, "lean", Some(GROUP)),
        (13, "meta", Some(FULL)),
        (24133, "skip", None),
        (7, "lean", Some(FULL)),
    ];
    let asked: Vec<String> = expected
        .iter()
        .flat_map(|(k, _, _)| ["--kind".to_owned(), k.to_string()])
        .collect();
    let asked: Vec<&str> = asked.iter().map(String::as_str).collect();
    let (code, doc, text) = check_alone(&outside, &asked);
    assert_eq!(code, Some(0), "{doc}");
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| {
            l.split('\t')
                .next()
                .is_some_and(|k| k.parse::<u32>().is_ok())
        })
        .collect();
    assert_eq!(
        doc["kinds"].as_array().unwrap().len(),
        expected.len(),
        "{doc}"
    );
    for (i, (kind, level, why)) in expected.into_iter().enumerate() {
        assert_eq!(
            why.is_none(),
            collect_level(kind) == level,
            "the table disagrees with collect: {kind}"
        );
        let line = &doc["kinds"][i];
        assert_eq!(line["kind"], kind, "{doc}");
        assert_eq!(line["level"], level, "{doc}");
        assert_eq!(line["not_applied"].as_str(), why, "{kind}: {doc}");
        let row = lines
            .iter()
            .find(|l| l.starts_with(&format!("{kind}\t")))
            .unwrap_or_else(|| panic!("no line {kind}: {text}"));
        match why {
            Some(why) => assert!(
                row.ends_with(&format!(" · not applied in this build: {why}")),
                "{row}"
            ),
            None => assert!(!row.contains("not applied"), "{row}"),
        }
    }
    let (code, _, _) = check_alone(&outside, &["--kind", "65536"]);
    assert_eq!(code, Some(2), "a kind past 65535");

    // The file changes under a running collect: each check reads the file as it is then.
    for (text, why) in [
        (format!("{head}\"30000\" = \"full\"\n"), None),
        (format!("{head}\"24133\" = \"full\"\n"), Some(SKIPS)),
        (format!("{head}\"30000\" = \"full\"\n"), None),
    ] {
        std::fs::write(&path, &text).unwrap();
        let (code, doc, _) = check_alone(&path, &[]);
        assert_eq!(code, Some(0), "{doc}");
        let marked: Vec<&str> = doc["values"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| {
                v["key"].as_str().unwrap().starts_with("collect.kinds.\"")
                    && v["not_applied"].is_string()
            })
            .map(|v| v["not_applied"].as_str().unwrap())
            .collect();
        assert_eq!(marked, why.into_iter().collect::<Vec<_>>(), "{text}");
    }
    // collect starts on the same check: the file passes and collect goes on to the engines.
    std::fs::write(&path, format!("{head}\"24133\" = \"full\"\n")).unwrap();
    let (code, doc) = collect_verdict(&path);
    assert_eq!(
        (code, &doc["type"]),
        (Some(2), &"/docs/problems#engine-url".into()),
        "{doc}"
    );
}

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
/// makes collect exit 2 at its check with every error message of the check, among them a file with no relay list
/// (collect's line "collect of this build reads only a list of relays"), an unknown key, a refused storage rule, a
/// value past each limit and a file that cannot be read; a file at each limit passes both; and a file changed after
/// its check is judged as it is when collect starts. Source of truth: docs/spec/config.md#config-check ("A role runs
/// the same code at start and never starts with a file that `config check` refuses") and the acceptance of #1410.
#[test]
fn check_and_collect_agree() {
    let relays = "[collect]\nrelays = [\"wss://relay.example.com\"]\n";
    let refused = [
        ("memory-only", "[resources]\nmemory = \"7GB\"\n".to_owned()),
        (
            "discovered",
            "[collect]\nrelays = \"discovered\"\n[resources]\nmemory = \"16GB\"\n".to_owned(),
        ),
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
            format!("{relays}[resources]\nmemory = \"5GB\"\n"),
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
    let path = named("agree-memory-only", &refused[0].1);
    let (_, doc) = check(&path, &[]);
    assert_eq!(doc["errors"][0]["rule"], "this-build", "{doc}");
    assert!(
        doc["errors"][0]["message"]
            .as_str()
            .unwrap()
            .starts_with("collect of this build reads only a list of relays"),
        "{doc}"
    );
    let shown = String::from_utf8(
        bin()
            .args(["config", "check"])
            .arg(&path)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert!(
        shown.contains(": collect of this build reads only a list of relays"),
        "{shown}"
    );
    assert!(!shown.contains("did not run"), "{shown}");

    // At each limit: both pass; collect goes on to the engines.
    let at_limits = named(
        "agree-at-limits",
        &format!("{relays}max_event_size = \"512KiB\"\n[resources]\nmemory = \"6GB\"\n"),
    );
    let (out, doc) = check(&at_limits, &[]);
    assert_eq!(out.status.code(), Some(0), "{doc}");
    let (code, problem) = collect_verdict(&at_limits);
    assert_eq!(
        (code, &problem["type"]),
        (Some(2), &"/docs/problems#engine-url".into()),
        "{problem}"
    );

    // Changed after its check: collect judges the file it reads at its start.
    std::fs::write(&at_limits, &refused[0].1).unwrap();
    let (code, problem) = collect_verdict(&at_limits);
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
