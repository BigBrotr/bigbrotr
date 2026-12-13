//! `bigbrotr config check` on files written here: the shares, the origins, the refusals (docs/spec/config.md).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::PathBuf;
use std::process::{Command, Output};

use serde_json::Value;

/// A file of its own under the target folder of the tests, never /tmp (AGENTS.md).
fn file(name: &str, text: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("config");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{name}.toml"));
    std::fs::write(&path, text).unwrap();
    path
}

fn check(path: &PathBuf, extra: &[&str]) -> (Output, Value) {
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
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

/// Property: the shipped first file passes `config check` and `--strict`, and every v0.2 value has its origin: the
/// line of the file for a written key, `default` for the others, a computation for `connections = "auto"`.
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
        ("collect.max_event_size", "default".to_owned()),
        ("resources.memory", line_of("memory =")),
        ("resources.disk_free_min", "default".to_owned()),
        ("resources.bandwidth", "default".to_owned()),
        ("resources.transfer_per_month", "default".to_owned()),
        (
            "resources.connections",
            "computed: listed relays, memory, bandwidth".to_owned(),
        ),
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
            format!("{head}provenance = \"all\"\n[resources]\nmemory = \"6GB\"\n"),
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
        let text_out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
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
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bigbrotr"));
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

fn value<'a>(doc: &'a Value, key: &str) -> &'a Value {
    &doc["values"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["key"] == key)
        .unwrap_or_else(|| panic!("no value {key}: {doc}"))["value"]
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

/// Property: `disk_free_min` as a size or a percent gives the four thresholds × 1, × 4/3, × 5/3, × 2; `"auto"` (v0.3),
/// a bare number and a percent outside 10 to 50 exit 2 with a message. Source of truth: docs/spec/flow.md#disk (the
/// factors, the "15%" column) and docs/spec/config.md#resources (the forms of v0.2); 200 GB computed by hand.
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

    // Without the key: the 10 GB floor of "auto", which v0.3 reads.
    let (_, doc) = check(&with("disk-default", "", ""), &[]);
    assert_eq!(doc["disk"]["refuse"]["bytes"], 10_000_000_000_u64);

    for (written, rule) in [
        ("\"auto\"", "later-release"),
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
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["config", "check"])
        .arg(&path)
        .output()
        .unwrap();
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
