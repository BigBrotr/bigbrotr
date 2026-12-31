//! `bigbrotr config check` on files written here, in process: the shares, the origins, the refusals
//! (docs/spec/config.md). The module `check_tests` of `crates/bigbrotr/src/config/mod.rs`; the command line, its exit
//! codes and the start of collect are the process tests of `tests/config.rs`.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use clap::Parser;
use serde_json::{Value, json};

use crate::cli::{Cli, Command, ConfigCmd, Style};
use crate::config::seeds::Seeds;
use crate::doc::{ConfigCheckDoc, Source};
use crate::render::screens::Reference;

#[path = "../common/seed_list.rs"]
pub(crate) mod seed_list;

#[path = "outward.rs"]
mod outward;
#[path = "publish.rs"]
mod publish;
#[path = "rank.rs"]
mod rank;
#[path = "serve.rs"]
mod serve;

/// The host of a run: the seed list and the setup variables of docs/spec/config.md#setup-gaps that are set.
struct Host<'a> {
    /// `BIGBROTR_SEEDS`; `None`: the fixture at `rate` events a day.
    list: Option<&'a Path>,
    rate: u64,
    env: &'a [(&'a str, &'a Path)],
    /// The machine (`machine`); `None`: one with 1 TB of memory.
    root: Option<&'a Path>,
}

/// The seed list fixture at 3.0 M events a day and no setup variable.
const PLAIN: Host<'static> = Host {
    list: None,
    rate: 3_000_000,
    env: &[],
    root: None,
};

/// `bigbrotr config check [--json] PATH EXTRA` as `main` runs it: its exit code and what it prints on stdout. A usage
/// error exits 2, as `main::usage`.
fn run(path: &Path, extra: &[&str], json: bool, host: &Host<'_>) -> (u8, String) {
    let mut args: Vec<OsString> = ["bigbrotr", "config", "check"].map(OsString::from).into();
    if json {
        args.push("--json".into());
    }
    args.push(path.into());
    args.extend(extra.iter().map(OsString::from));
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(e) => return (2, e.to_string()),
    };
    let Command::Config(ConfigCmd::Check {
        file,
        strict,
        kinds,
    }) = cli.command
    else {
        panic!("not config check");
    };
    let seeds = match host.list {
        Some(list) => Seeds::load_from(Some(list.into())),
        None => Some(Ok(fixture(host.rate))),
    };
    let env = |name: &str| {
        let set = host.env.iter().find(|(key, _)| *key == name);
        set.map(|(_, value)| value.display().to_string())
    };
    let root = host.root.map_or_else(large_machine, Path::to_path_buf);
    let doc = crate::config_check(&file.unwrap(), seeds, env, &root, strict, &kinds);
    let shown = if json {
        serde_json::to_string(&doc).unwrap()
    } else {
        text(&doc, false)
    };
    (doc.exit(), shown)
}

/// The text of `doc` for people with every value (`-v`), on a terminal or in a pipe.
fn text(doc: &ConfigCheckDoc, tty: bool) -> String {
    let style = Style {
        tty,
        color: false,
        quiet: false,
        detail: true,
        cite: false,
        width: 80,
    };
    crate::render::config_check(doc, &style)
}

/// The document and the exit code of `config check PATH` with the kinds `kinds` on the host `PLAIN`, and its text on a
/// terminal, whose lines have at most the 80 columns of docs/spec/cli.md#first-screen.
fn on_terminal(path: &Path, kinds: &[u16]) -> (ConfigCheckDoc, String) {
    let seeds = Some(Ok(fixture(3_000_000)));
    let doc = crate::config_check(path, seeds, |_| None, &large_machine(), false, kinds);
    let text = text(&doc, true);
    for line in text.lines() {
        assert!(line.chars().count() <= 80, "{path:?}: {line}");
    }
    (doc, text)
}

/// The seed list fixture at `rate` events a day, parsed once per rate.
pub(crate) fn fixture(rate: u64) -> Seeds {
    static PARSED: Mutex<BTreeMap<u64, Seeds>> = Mutex::new(BTreeMap::new());
    let mut parsed = PARSED.lock().unwrap_or_else(PoisonError::into_inner);
    let seeds = parsed
        .entry(rate)
        .or_insert_with(|| crate::config::seeds::parse(&seed_list::text(rate)).unwrap());
    seeds.clone()
}

/// The folder of the files of this test process: `TMPDIR` holds it (no `CARGO_TARGET_TMPDIR` in a unit test).
fn dir() -> PathBuf {
    std::env::temp_dir().join(format!("bigbrotr-config-{}", std::process::id()))
}

/// Writes the file `path` whole, by a rename. Every test of the screens writes the files of `references`, in one process at
/// the same time, and a write in place leaves the file empty for a moment.
fn put(path: &Path, text: &str) {
    let part = path.with_extension(format!("{:?}", std::thread::current().id()));
    std::fs::write(&part, text).unwrap();
    std::fs::rename(&part, path).unwrap();
}

/// The root folder of a machine with `available` kB of `MemAvailable` and, in the cgroup of the process, `memory.max`.
/// A machine with `total` kB of RAM, half of it free, and the limit of the cgroup of this process.
fn machine(name: &str, total: u64, limit: Option<&str>) -> PathBuf {
    let root = dir().join(format!("machine-{name}"));
    let write = |path: &str, text: String| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        put(&path, &text);
    };
    let free = total / 2;
    let info = format!("MemTotal: {total} kB\nMemAvailable: {free} kB\n");
    write("proc/meminfo", info);
    write("proc/self/cgroup", "0::/\n".into());
    if let Some(limit) = limit {
        write("sys/fs/cgroup/memory.max", format!("{limit}\n"));
    }
    root
}

fn today() -> crate::date::Date {
    crate::date::Date::parse_day("2027-05-12").unwrap()
}

/// A machine that holds every `memory` of these tests.
pub(crate) fn large_machine() -> PathBuf {
    machine("large", 1_000_000_000, None)
}

fn file(name: &str, text: &str) -> PathBuf {
    let dir = dir().join("config");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{name}.toml"));
    std::fs::write(&path, text).unwrap();
    path
}

/// `config check --json` of `path`: its exit code and its document.
fn check(path: &Path, extra: &[&str]) -> (u8, Value) {
    let (code, json) = run(path, extra, true, &PLAIN);
    let doc = serde_json::from_str(&json).unwrap_or_else(|e| panic!("{e}: {json}"));
    (code, doc)
}

/// `config check` of `path` in the text for people: its exit code and its text.
fn shown(path: &Path, extra: &[&str]) -> (u8, String) {
    run(path, extra, false, &PLAIN)
}

pub(crate) fn spec(file: &str) -> String {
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
        .take_while(|cells: &Vec<String>| cells.len() == 9)
        .collect();
    let memories: Vec<&str> = rows.iter().map(|r| r[1].as_str()).collect();
    for wanted in ["`\"3GB\"`", "`\"7GB\"`", "`\"16GB\"`", "`\"32GB\"`"] {
        assert!(memories.contains(&wanted), "{wanted} not in {memories:?}");
    }
    for row in &rows {
        let memory = row[1].trim_matches(['`', '"']);
        let path = file(
            &format!("shares-{memory}"),
            &format!("[collect]\nrelays = \"discovered\"\n[resources]\nmemory = \"{memory}\"\n"),
        );
        let (code, doc) = check(&path, &[]);
        assert_eq!(code, 0, "{memory}: {doc}");
        let parts = doc["memory"]["parts"].as_array().unwrap();
        let services = [
            "clickhouse",
            "collect",
            "postgres",
            "serve",
            "census",
            "maintain",
        ];
        let names: Vec<&str> = parts
            .iter()
            .map(|p| p["service"].as_str().unwrap())
            .collect();
        assert_eq!(names, services, "{memory}");
        for (part, cell) in parts.iter().zip(&row[2..]) {
            let spec_gb: f64 = cell.trim_end_matches(" GB").parse().unwrap();
            #[allow(clippy::as_conversions)]
            let got_gb = part["bytes"].as_u64().unwrap() as f64 / 1e9;
            assert!(
                (got_gb - spec_gb).abs() <= 0.005 + 1e-9,
                "{memory} {part}: the table says {spec_gb} GB"
            );
            assert!(!part["why"].as_str().unwrap().is_empty(), "{part}");
        }
        // The parts are the whole of `memory`.
        let sum: u64 = parts.iter().map(|p| p["bytes"].as_u64().unwrap()).sum();
        let whole = doc["memory"]["memory_bytes"].as_u64().unwrap();
        assert!(whole - sum < 4, "{memory}: {sum} of {whole}");
    }
}

// Property: the most requests a minute to one host is 60 by default and the largest page 5,000 events; each is a whole
// number inside its bounds, and a value outside, a string or a float is one `type` error on the key (exit 2) that names
// them. The memory lowers the page: 1/16 of the history cap over the 2,500 B that an event reserves, never below 500, at the
// smallest memory of 6 GB and at a machine where nothing lowers it. Source of truth: docs/spec/config.md#resources (the rows
// of the keys), docs/spec/flow.md#permits (the cap that this document prints).
#[test]
fn pace_and_page_are_checked() {
    let head = |memory: &str| {
        format!(
            "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"{memory}\"\n"
        )
    };
    let value = |doc: &Value, key: &str| {
        let rows = doc["values"].as_array().unwrap();
        let row = rows.iter().find(|v| v["key"] == format!("resources.{key}"));
        row.unwrap()["value"].clone()
    };
    for (memory, most, page) in [
        ("6GB", 5_000, None),
        ("6GB", 500, Some(500)),
        ("64GB", 10_000, None),
    ] {
        let text = format!("{}page_max = {most}\n", head(memory));
        let (code, doc) = check(&file(&format!("page-{memory}-{most}"), &text), &[]);
        assert_eq!(code, 0, "{doc}");
        assert_eq!(value(&doc, "requests_per_minute"), 60);
        let cap = doc["collect"]["history_cap_bytes"].as_u64().unwrap();
        let of_memory = (cap / 16 / 2_500).clamp(500, most);
        assert_eq!(
            value(&doc, "page_max"),
            json!({"events": most, "at_this_memory": page.unwrap_or(of_memory)}),
            "{memory}"
        );
    }
    let (code, doc) = check(
        &file(
            "pace-30",
            &format!("{}requests_per_minute = 30\n", head("6GB")),
        ),
        &[],
    );
    assert_eq!((code, value(&doc, "requests_per_minute")), (0, json!(30)));
    assert_eq!(value(&doc, "page_max")["events"], 5_000);

    for (key, written, bounds) in [
        ("requests_per_minute", "0", "from 1 to 120"),
        ("requests_per_minute", "121", "from 1 to 120"),
        ("requests_per_minute", "\"60\"", "from 1 to 120"),
        ("page_max", "499", "from 500 to 10,000"),
        ("page_max", "10001", "from 500 to 10,000"),
        ("page_max", "1e3", "from 500 to 10,000"),
    ] {
        let (code, doc) = check(
            &file("bad-pace", &format!("{}{key} = {written}\n", head("6GB"))),
            &[],
        );
        let errors = doc["errors"].as_array().unwrap();
        assert_eq!((code, errors.len()), (2, 1), "{doc}");
        assert_eq!(errors[0]["key"], format!("resources.{key}"));
        assert!(
            errors[0]["message"].as_str().unwrap().contains(bounds),
            "{doc}"
        );
    }
}

/// The parts of `memory` in a document: the service, its bytes and its reason.
fn parts(doc: &Value) -> Vec<(String, u64, String)> {
    let parts = doc["memory"]["parts"].as_array().unwrap();
    let text = |part: &Value, key: &str| part[key].as_str().unwrap().to_owned();
    let of = |p: &Value| {
        (
            text(p, "service"),
            p["bytes"].as_u64().unwrap(),
            text(p, "why"),
        )
    };
    parts.iter().map(of).collect()
}

/// Property (#2774): a part of `[resources.memory_parts]` is kept to the byte and says that the file sets it, the other
/// services keep what they need, and what is left goes to ClickHouse and collect; in the text each part stands on a line
/// with its reason. The key prints with its line, and `"auto"` is the default. Source of truth:
/// docs/spec/config.md#shares, by hand: 8 GB less the needs without PostgreSQL and less its 1 GB.
#[test]
fn part_by_hand_is_kept() {
    let file = |parts: &str| {
        let head =
            "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"8GB\"\n";
        file("parts-by-hand", &format!("{head}{parts}"))
    };
    let auto = check(
        &file("memory_parts = { postgres = \"auto\" }\n"),
        &["--strict"],
    );
    let plain = check(&file(""), &["--strict"]);
    assert_eq!((auto.0, parts(&auto.1)), (0, parts(&plain.1)));

    let path = file("[resources.memory_parts]\npostgres = \"1GB\"\n");
    let (code, doc) = check(&path, &["--strict"]);
    assert_eq!(code, 0, "{doc}");
    let of = |service: &str| parts(&doc).into_iter().find(|p| p.0 == service).unwrap();
    let left = 8_000_000_000 - (2_866_489_088 - 268_435_456) - 1_000_000_000;
    assert_eq!(
        of("postgres"),
        (
            "postgres".into(),
            1_000_000_000,
            "set in [resources.memory_parts]".into()
        )
    );
    assert_eq!(of("clickhouse").1, 1_342_177_280 + left * 69 / 100);
    assert_eq!(of("collect").1, 786_114_304 + left * 31 / 100);
    assert_eq!(
        (of("serve").1, of("census").1, of("maintain").1),
        (256 << 20, 128 << 20, 64 << 20)
    );
    let value = doc["values"].as_array().unwrap().iter();
    let mut value = value.filter(|v| v["key"] == "resources.memory_parts.postgres");
    let value = value.next().unwrap();
    let origin = "parts-by-hand.toml:6";
    assert_eq!(
        (&value["value"], &value["origin"]),
        (&1_000_000_000.into(), &origin.into())
    );
    let (_, text) = on_terminal(&path, &[]);
    let set = |l: &str| l.contains("postgres ") && l.contains(" 1GB ") && l.ends_with(origin);
    assert!(text.lines().any(set), "{text}");
    for (service, _, why) in parts(&doc) {
        let on_a_line = |l: &str| l.contains(&format!(" {service} ")) && l.ends_with(&why);
        assert!(text.lines().any(on_a_line), "{service}: {text}");
    }

    // A part of maintain by hand has the ranking inside it: 200 MB less the 64 MiB of its jobs.
    let seeds =
        "[rank]\nseeds = [\"3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d\"]\n";
    let small = format!("[resources.memory_parts]\nmaintain = \"200MB\"\n{seeds}");
    let (_, doc) = check(&file(&small), &[]);
    assert_eq!(doc["memory"]["rank_bytes"], 200_000_000 - (64 << 20));
    let of = |service: &str| parts(&doc).into_iter().find(|p| p.0 == service).unwrap();
    assert_eq!(
        of("maintain").2,
        "set in [resources.memory_parts], 0.13 GB of it for the ranking"
    );

    // ClickHouse by hand: all of the rest is for collect, below its most.
    let (_, doc) = check(&file("memory_parts = { clickhouse = \"2GB\" }\n"), &[]);
    let of = |service: &str| parts(&doc).into_iter().find(|p| p.0 == service).unwrap();
    let left = 8_000_000_000 - (2_866_489_088 - 1_342_177_280) - 2_000_000_000;
    assert_eq!(
        (of("clickhouse").1, of("collect").1),
        (2_000_000_000, 786_114_304 + left)
    );
}

/// Property (#2774): the parts of the file and the needs of the other services together above `memory` are one error; it
/// names the memory that holds them, and the keys that the file sets where these are the cause. A part below the least of
/// its service, a number with no unit and an unknown service are errors on their keys. Source of truth:
/// docs/spec/config.md#shares, by hand.
#[test]
fn parts_above_the_memory_are_refused() {
    let of = |memory: &str, parts: &str| {
        let head = "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\n";
        let text = format!("{head}memory = \"{memory}\"\n[resources.memory_parts]\n{parts}\n");
        let (code, doc) = check(&file("parts-refused", &text), &[]);
        assert_eq!(code, 2, "{parts}: {doc}");
        let errors = doc["errors"].as_array().unwrap().clone();
        assert_eq!(errors.len(), 1, "{parts}: {errors:?}");
        let text = |key: &str| errors[0][key].as_str().unwrap().to_owned();
        (text("rule"), text("key"), text("message"))
    };
    let (rule, key, message) = of("6GB", "clickhouse = \"4GB\"\npostgres = \"1GB\"");
    assert_eq!(
        (rule.as_str(), key.as_str()),
        ("memory-parts", "resources.memory_parts.clickhouse")
    );
    // 4 + 1 GB and the needs of the four others, 1.26 GB
    for word in ["clickhouse", "postgres", "6GB", "\"7GB\""] {
        assert!(message.contains(word), "{word}: {message}");
    }
    let (rule, key, message) = of("2GB", "");
    assert_eq!(
        (rule.as_str(), key.as_str()),
        ("smallest-memory", "resources.memory")
    );
    assert!(message.contains("\"3GB\""), "{message}");
    for (parts, rule, name) in [
        ("postgres = \"100MB\"", "memory-part", "postgres"),
        ("postgres = 300", "unit", "postgres"),
        ("collect = \"500MB\"", "memory-part", "collect"),
    ] {
        let (got, key, message) = of("8GB", parts);
        assert_eq!(
            (got.as_str(), key),
            (rule, format!("resources.memory_parts.{name}")),
            "{message}"
        );
    }
    let (_, _, message) = of("8GB", "reader = \"300MB\"");
    assert!(
        message.contains("`reader` in [resources.memory_parts]"),
        "{message}"
    );
}

// Property (#1828): `[resources] new_connections_per_second` is 20 by default, a whole number from 1 to 1,000 from the
// file with its line as origin, and applied by this build; 0, a negative number, 1,001, a string and a float are each
// one `type` error on the key (exit 2). The collect plan holds the cold quota of
// one relay in a lane: 1/16 of the cold total. Source of truth: docs/spec/config.md#resources (the row of the key) and
// #defaults, docs/spec/flow.md#permits (row "cold per relay"), `bigbrotr_net::addr::NEW_CONNECTIONS_PER_SECOND` (the
// start value of the pace).
#[test]
fn new_connections_pace_is_checked() {
    let head = "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"6GB\"\n";
    let value = |doc: &Value| {
        doc["values"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["key"] == "resources.new_connections_per_second")
            .cloned()
            .unwrap()
    };
    let (code, doc) = check(&file("pace-default", head), &[]);
    assert_eq!(code, 0, "{doc}");
    let row = value(&doc);
    assert_eq!(
        row["value"]["per_second"],
        bigbrotr_net::addr::NEW_CONNECTIONS_PER_SECOND
    );
    assert_eq!(row["origin"], "default");
    assert!(row["not_applied"].is_null(), "{row}");
    let plan = &doc["collect"];
    let total = plan["cold_total_bytes"].as_u64().unwrap();
    assert_eq!(plan["cold_per_relay_bytes"].as_u64().unwrap(), total / 16);

    let (code, doc) = check(
        &named("pace-7", &format!("{head}new_connections_per_second = 7\n")),
        &[],
    );
    assert_eq!(code, 0, "{doc}");
    let row = value(&doc);
    assert_eq!(row["value"]["per_second"], 7);
    assert_eq!(row["origin"], "bigbrotr.toml:5");
    let (code, doc) = check(
        &file(
            "pace-1000",
            &format!("{head}new_connections_per_second = 1000\n"),
        ),
        &[],
    );
    assert_eq!(
        (code, value(&doc)["value"]["per_second"].as_u64()),
        (0, Some(1000)),
        "{doc}"
    );

    for (name, written) in [
        ("zero", "0"),
        ("negative", "-5"),
        ("above", "1001"),
        ("string", "\"20\""),
        ("float", "2.5"),
    ] {
        let (code, doc) = check(
            &file(
                &format!("pace-{name}"),
                &format!("{head}new_connections_per_second = {written}\n"),
            ),
            &[],
        );
        assert_eq!(code, 2, "{name}: {doc}");
        let errors = doc["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1, "{name}: {doc}");
        assert_eq!(errors[0]["key"], "resources.new_connections_per_second");
        assert_eq!(errors[0]["rule"], "type");
        assert_eq!(errors[0]["line"], 5);
    }
}

// Property: `[resources] cores`, `quiet_hour`, `arrivals` and `backups` have their defaults, take each form that
// docs/spec/config.md#resources names, and refuse every other text or number with one `type` error on the key and its
// line (exit 2). Source of truth: the row of each key there, #cores and #quiet-hour.
#[test]
fn cores_and_quiet_hour_are_checked() {
    let head = "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"6GB\"\n";
    let value = |doc: &Value, key: &str| {
        let values = doc["values"].as_array().unwrap();
        let row = values.iter().find(|v| v["key"] == key).unwrap();
        (row["value"].clone(), row["origin"].clone())
    };
    let (code, doc) = check(&named("machine-default", head), &[]);
    assert_eq!(code, 0, "{doc}");
    for (key, default) in [
        ("resources.cores", "auto"),
        ("resources.quiet_hour", "03:00"),
        ("resources.arrivals", "35 days"),
        ("resources.backups", "35 days"),
    ] {
        assert_eq!(value(&doc, key), (json!(default), json!("default")));
    }
    for (n, (key, written, read)) in [
        ("cores", "1", json!(1)),
        ("cores", "1024", json!(1024)),
        ("cores", "\"auto\"", json!("auto")),
        ("quiet_hour", "\"00:00\"", json!("00:00")),
        ("quiet_hour", "\"23:59-14:00\"", json!("23:59-14:00")),
        ("quiet_hour", "\"03:00+05:45\"", json!("03:00+05:45")),
        ("quiet_hour", "\"03:00+0900\"", json!("03:00+09:00")),
        ("quiet_hour", "\"03:00+00:00\"", json!("03:00")),
        ("arrivals", "\"7 days\"", json!("7 days")),
        ("backups", "\"33 days\"", json!("33 days")),
        ("backups", "\"3650 days\"", json!("3650 days")),
        // A host as the URL rules write it, once each.
        (
            "own_hosts",
            "[\"Relays.Example.com\", \"b.example.com\", \"relays.example.com\"]",
            json!(["b.example.com", "relays.example.com"]),
        ),
        ("own_hosts", "[]", json!([])),
    ]
    .into_iter()
    .enumerate()
    {
        let text = format!("{head}{key} = {written}\n");
        let (code, doc) = check(&named(&format!("machine-{n}"), &text), &[]);
        assert_eq!(code, 0, "{text}: {doc}");
        let line = json!("bigbrotr.toml:5");
        assert_eq!(
            value(&doc, &format!("resources.{key}")),
            (read, line),
            "{text}"
        );
    }
    for (n, (key, written)) in [
        ("cores", "0"),
        ("cores", "-1"),
        ("cores", "1025"),
        ("cores", "2.5"),
        ("cores", "\"4\""),
        ("quiet_hour", "3"),
        ("quiet_hour", "\"\""),
        ("quiet_hour", "\"24:00\""),
        ("quiet_hour", "\"03:60\""),
        ("quiet_hour", "\"3:00\""),
        ("quiet_hour", "\"03:00 UTC\""),
        ("quiet_hour", "\"03:00+15:00\""),
        ("quiet_hour", "\"03:00+é\""),
        ("quiet_hour", "\"03:00 Europe/Rome\""),
        ("arrivals", "\"6 days\""),
        ("backups", "\"32 days\""),
        ("backups", "\"3651 days\""),
        ("backups", "\"2 months\""),
        ("backups", "35"),
        ("own_hosts", "\"relays.example.com\""),
    ]
    .into_iter()
    .enumerate()
    {
        let text = format!("{head}{key} = {written}\n");
        let (code, doc) = check(&named(&format!("machine-wrong-{n}"), &text), &[]);
        assert_eq!(code, 2, "{text}: {doc}");
        let errors = doc["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1, "{text}: {doc}");
        let error = (&errors[0]["key"], &errors[0]["rule"], &errors[0]["line"]);
        let want = (
            &json!(format!("resources.{key}")),
            &json!("type"),
            &json!(5),
        );
        assert_eq!(error, want, "{text}");
    }
}

// Property: an entry of `[resources] own_hosts` that is more or less than the host of a relay URL (a URL, a port, a path,
// a wildcard, a name that the URL rules refuse, no text) is an error at its line that names the entry, and one good
// entry beside it does not hide it. Source of truth: the row of the key in docs/spec/config.md#resources.
#[test]
fn own_hosts_are_host_names() {
    let head = "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"6GB\"\n";
    for (n, wrong) in [
        "7",
        "\"\"",
        "\"wss://relays.example.com\"",
        "\"relays.example.com:7777\"",
        "\"relays.example.com/one\"",
        "\"me@relays.example.com\"",
        "\"*.example.com\"",
        "\"localhost\"",
    ]
    .into_iter()
    .enumerate()
    {
        let text = format!("{head}own_hosts = [\"b.example.com\", {wrong}]\n");
        let (code, doc) = check(&named(&format!("own-host-{n}"), &text), &[]);
        assert_eq!(code, 2, "{text}: {doc}");
        let errors = doc["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1, "{text}: {doc}");
        let error = (&errors[0]["key"], &errors[0]["rule"], &errors[0]["line"]);
        let want = (
            &json!("resources.own_hosts[1]"),
            &json!("own-host"),
            &json!(5),
        );
        assert_eq!(error, want, "{text}");
    }
}

// Property (#1828): the collect gap of `Derived` is ⌈4,000 / (3 × value)⌉ ms and its census gap ⌈4,000 / value⌉ ms of
// `[resources] new_connections_per_second`, and `config check` prints both on the row of the key, in `--json` and in
// the text. Source of truth: at 20 and at 1 the columns of the table of docs/spec/config.md#resources, read from the
// spec text (its `relay add` row has the census gap); at 5 and at 1,000 the formula by hand: 4,000 / 15 = 266.7, so
// 267, and 4,000 / 5 = 800; 4,000 / 3,000 = 1.3, so 2, and 4,000 / 1,000 = 4.
#[test]
fn pace_gaps_match_spec() {
    let text = spec("config.md");
    let part = text.split("<a id=\"resources\"></a>").nth(1).unwrap();
    let part = part.split("\n## ").nth(1).unwrap();
    let spec_row = |first: &str| -> Vec<&str> {
        let line = part
            .lines()
            .find(|l| l.starts_with(&format!("| {first} |")))
            .unwrap_or_else(|| panic!("no row {first:?} in config.md#resources"));
        line.split('|').map(str::trim).collect()
    };
    let header = spec_row("Process");
    // The cell of `process` in the column "At `value`", without its unit: "1,334".
    let cell = |process: &str, value: &str| -> String {
        let column = header
            .iter()
            .position(|h| *h == format!("At {value}"))
            .unwrap_or_else(|| panic!("no column \"At {value}\": {header:?}"));
        let census = spec_row("census")[column];
        assert_eq!(spec_row("`relay add` of more than one URL")[column], census);
        spec_row(process)[column]
            .strip_suffix(" ms")
            .unwrap()
            .to_owned()
    };
    let cases = [
        ("20", cell("collect", "20"), cell("census", "20")),
        ("1", cell("collect", "1"), cell("census", "1")),
        ("5", "267".to_owned(), "800".to_owned()),
        ("1,000", "2".to_owned(), "4".to_owned()),
    ];
    let ms = |shown: &str| -> u64 { shown.replace(',', "").parse().unwrap() };
    for (written, collect, census) in &cases {
        let path = file(
            &format!("pace-gaps-{}", ms(written)),
            &format!(
                "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"6GB\"\n\
                 new_connections_per_second = {}\n",
                ms(written)
            ),
        );
        let checked =
            crate::config::check(&path, crate::date::today(), Some(Ok(fixture(3_000_000))));
        let (_, derived) = checked.valid.unwrap();
        assert_eq!(
            (derived.collect_gap, derived.census_gap),
            (
                std::time::Duration::from_millis(ms(collect)),
                std::time::Duration::from_millis(ms(census))
            ),
            "at {written}"
        );
        let (code, doc) = check(&path, &[]);
        assert_eq!(code, 0, "{doc}");
        assert_eq!(
            value(&doc, "resources.new_connections_per_second"),
            &serde_json::json!({
                "per_second": ms(written),
                "collect_gap_ms": ms(collect),
                "census_gap_ms": ms(census),
            }),
            "at {written}"
        );
        let (_, shown) = shown(&path, &[]);
        let line = shown
            .lines()
            .find(|l| l.starts_with("resources.new_connections_per_second\t"))
            .unwrap_or_else(|| panic!("no row of the key: {shown}"));
        assert!(
            line.contains(&format!(
                "\t{written} → collect {collect} ms · census {census} ms between opens\t"
            )),
            "{line}"
        );
    }
}

// Property (#614, `key_file_rules` for the alert URL files): an alert target file that its variable names and that is
// group-readable, a FIFO or larger than 4 KiB makes `config check` exit 2 with a `secret-file` error that names the
// variable, the file and the rule, and never a byte of the file; a missing file is a target that is off (its setup
// gap, exit 0); the same file with mode 0600 turns its target on. Source of truth: docs/spec/security.md#secrets
// ("File rules ... Anything else stops the role with exit 2 and the reason"), docs/spec/deploy.md#secrets (maintain
// reads each alert file "only when its file exists"), the files written here.
#[test]
fn alert_files_follow_the_file_rules() {
    use std::os::unix::fs::PermissionsExt;
    let example = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../config/example.toml"
    ));
    let folder = dir().join("alert-files");
    std::fs::create_dir_all(&folder).unwrap();
    let url = "https://hooks.example.com/alert-marker\n";
    let write = |name: &str, text: &str, mode: u32| {
        let path = folder.join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(mode)).unwrap();
        path
    };
    let fifo = folder.join("fifo");
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(made.success());
    std::fs::set_permissions(&fifo, PermissionsExt::from_mode(0o600)).unwrap();
    let cases = [
        (write("group", url, 0o640), "mode 0640"),
        (fifo.clone(), "a FIFO"),
        (
            write("large", &"x".repeat(4097), 0o600),
            "more than 4096 bytes",
        ),
    ];
    for variable in ["BIGBROTR_NOTIFY_URL_FILE", "BIGBROTR_HEARTBEAT_URL_FILE"] {
        for (path, rule) in &cases {
            let env = [(variable, path.as_path())];
            let host = Host { env: &env, ..PLAIN };
            let (code, json) = run(&example, &[], true, &host);
            assert_eq!(code, 2, "{variable} {}: {json}", path.display());
            let doc: Value = serde_json::from_str(&json).unwrap();
            let errors = doc["errors"].as_array().unwrap();
            assert_eq!(errors.len(), 1, "{json}");
            assert_eq!(errors[0]["rule"], "secret-file");
            let message = errors[0]["message"].as_str().unwrap();
            for part in [variable, path.to_str().unwrap(), rule] {
                assert!(message.contains(part), "{message} lacks {part}");
            }
            assert!(!json.contains("alert-marker"), "{json}");
        }
        let gap = if variable.contains("NOTIFY") {
            "notify off"
        } else {
            "heartbeat off"
        };
        let good = write("good", url, 0o600);
        for (path, on) in [(good, true), (folder.join("missing"), false)] {
            let env = [(variable, path.as_path())];
            let host = Host { env: &env, ..PLAIN };
            let (code, json) = run(&example, &[], true, &host);
            assert_eq!(code, 0, "{json}");
            let doc: Value = serde_json::from_str(&json).unwrap();
            let off = doc["setup"].as_array().unwrap().iter().any(|g| g == gap);
            assert_eq!(off, !on, "{}: {json}", path.display());
        }
    }
    std::fs::remove_dir_all(&folder).unwrap();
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
        let (code, doc) = check(&path, strict);
        assert_eq!(code, 0, "{doc}");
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
        ("collect.keep", "default".to_owned()),
        ("collect.provenance", "default".to_owned()),
        ("collect.default", "default".to_owned()),
        ("collect.content_max", "default".to_owned()),
        ("collect.max_event_size", "default".to_owned()),
        ("collect.auth", "default".to_owned()),
        ("collect.kinds.encrypted", "default".to_owned()),
        ("ephemeral kinds", "default".to_owned()),
        ("census.canary", "default".to_owned()),
        ("census.publish.enabled", "default".to_owned()),
        ("rank.seeds", "default".to_owned()),
        ("rank.publish.enabled", "default".to_owned()),
        ("search.enabled", "default".to_owned()),
        ("search.kinds", "default".to_owned()),
        ("resources.memory", line_of("memory =")),
        ("resources.cores", "default".to_owned()),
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
        ("resources.new_connections_per_second", "default".to_owned()),
        ("resources.requests_per_minute", "default".to_owned()),
        ("resources.page_max", "default".to_owned()),
        ("resources.own_hosts", "default".to_owned()),
        ("resources.quiet_hour", "default".to_owned()),
        ("resources.arrivals", "default".to_owned()),
        ("resources.backups", "default".to_owned()),
        ("alerts.notify", "default".to_owned()),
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
            format!("{head}[resources]\nmemory = \"2866MB\"\n"),
            "smallest-memory",
            4,
        ),
        (
            "own-relay",
            format!("{head}[resources]\nmemory = \"6GB\"\n[serve]\nurl = \"wss://127.0.0.1/relay\"\n"),
            "url-rules",
            6,
        ),
        (
            "alert-target",
            format!("{head}[resources]\nmemory = \"6GB\"\nnotify_url = \"https://hooks.example.com/secret-path\"\n"),
            "alert-target",
            5,
        ),
        (
            "too-many-connections",
            format!("{head}[resources]\nmemory = \"6GB\"\nconnections = 3000\n"),
            "collect-share",
            5,
        ),
    ];
    for (name, text, rule, line) in cases {
        let (code, doc) = check(&file(name, text), &[]);
        assert_eq!(code, 2, "{name}: {doc}");
        assert_eq!(doc["ok"], false, "{name}");
        let errors = doc["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1, "{name}: {errors:#?}");
        assert_eq!(errors[0]["rule"], *rule, "{name}");
        assert_eq!(errors[0]["line"], *line, "{name}");
        // The text for people says where: file, line and column.
        let (code, shown) = shown(&file(name, text), &[]);
        assert_eq!(code, 2);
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
    let (code, doc) = check(&dup, &[]);
    assert_eq!(code, 0, "{doc}");
    assert_eq!(doc["warnings"][0]["rule"], "duplicate-relay");
    assert_eq!(doc["warnings"][0]["line"], 2);
    assert_eq!(doc["collect"]["relays"], 1);
    let (code, doc) = check(&dup, &["--strict"]);
    assert_eq!(code, 3, "{doc}");
    assert_eq!(doc["ok"], false);
}

/// Property: no message and no row of `config check` shows the secret path of a relay, in the text and in the document: in
/// a list that is right, a URL written twice, a list that is no list, an entry that is no text, an entry that the URL
/// rules refuse, whose path is not shown at all, and a URL in the place of a network or of a table. A token in a query or
/// a fragment is not shown either. A path that is no secret stays. Source of truth: rules R8 and R11 of
/// docs/spec/census.md#url-rules and "No message shows a credential" of docs/spec/config.md#errors; the token is
/// written here.
#[test]
fn secret_relay_path_is_not_shown() {
    const TOKEN: &str = "k7v2q9m4x1z8c3b6n0p5r2t7w9y3ad";
    let url = format!("wss://nwc.example.com/{TOKEN}");
    let hidden = "wss://nwc.example.com/…";
    for (name, relays, code, said) in [
        (
            "right",
            format!("[\"{url}\", \"wss://a.example.com/room\"]"),
            0,
            "wss://a.example.com/room",
        ),
        (
            "twice",
            format!("[\"{url}\", \"{url}/\"]"),
            0,
            "the second is ignored",
        ),
        ("text", format!("\"{url}\""), 2, "wrong type"),
        ("nested", format!("[[\"{url}\"]]"), 2, "wrong type"),
        ("table", format!("[{{ url = \"{url}\" }}]"), 2, "wrong type"),
        (
            "port",
            format!("[\"wss://nwc.example.com:99999/{TOKEN}\"]"),
            2,
            "port out of range",
        ),
        (
            "scheme",
            format!("[\"https://nwc.example.com/?key={TOKEN}\"]"),
            2,
            "scheme not allowed",
        ),
        (
            "login",
            format!("[\"wss://me:pw@nwc.example.com/{TOKEN}\"]"),
            2,
            "credentials",
        ),
        (
            "query",
            format!("[\"wss://a.example.com/room\", \"wss://a.example.com/room/?token={TOKEN}\"]"),
            0,
            "relays[1] = \"wss://a.example.com/room/…\" is relays[0]",
        ),
        (
            "fragment",
            format!("[\"wss://a.example.com\", \"wss://a.example.com#{TOKEN}\"]"),
            0,
            "relays[1] = \"wss://a.example.com/…\" is relays[0]",
        ),
        (
            "i2p",
            format!("[\"ws://{}.b32.i2p/?token={TOKEN}\"]", "a".repeat(52)),
            2,
            "network i2p comes with a later release",
        ),
        (
            "network",
            format!("[\"wss://a.example.com\"]\nnetworks = [\"{url}\"]"),
            2,
            "unknown network",
        ),
        (
            "kinds",
            format!("[\"wss://a.example.com\"]\nkinds = [\"{url}\"]"),
            2,
            "must be a table",
        ),
    ] {
        let path = file(
            &format!("secret-relay-{name}"),
            &format!("[collect]\nrelays = {relays}\n[resources]\nmemory = \"6GB\"\n"),
        );
        let (got, doc) = check(&path, &[]);
        assert_eq!(got, code, "{name}: {doc}");
        let all = format!("{doc}{}", shown(&path, &[]).1);
        assert!(all.contains(said), "{name}: {all}");
        assert!(
            !all.contains(TOKEN) && !all.contains("pw@"),
            "{name}: {all}"
        );
        if ["right", "twice", "text"].contains(&name) {
            assert!(all.contains(hidden), "{name}: {all}");
        }
    }
}

/// Property: phase one reports every error of the file at once. Source of truth: "All errors of a phase come out
/// together" (docs/spec/config.md#errors); three independent errors written here.
#[test]
fn every_error_of_a_phase_comes_out_together() {
    let path = file(
        "three-errors",
        "[collect]\nrelays = [\"wss://10.0.0.1\"]\nmax_event_size = \"0B\"\n[resources]\nmemory = \"32G\"\n",
    );
    let (code, doc) = check(&path, &[]);
    assert_eq!(code, 2);
    let rules: Vec<&str> = doc["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["rule"].as_str().unwrap())
        .collect();
    assert_eq!(rules, ["url-rules", "event-size", "unit"]);
    assert!(doc["memory"].is_null());
}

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

/// Property: a file is refused for its collect share only when `connections` is above the socket room, whatever the
/// relays and the memory; each fix that the error names passes once applied, and one socket more than the largest it
/// names does not. Source of truth: the socket room of docs/spec/config.md#shares, by hand for 6 GB (2,084) and
/// for the most of collect with one relay (10,199), and its rule for a `connections` number.
#[test]
fn connections_above_the_room_are_refused() {
    let pass = |name: &str, relays: usize, memory: &str, connections: Option<usize>| {
        let (code, doc) = check(&relays_file(name, relays, memory, connections), &[]);
        let case = format!("{relays} relays, {memory}, connections {connections:?}: {doc}");
        assert_eq!(code, 0, "{case}");
        doc
    };
    let refused = |relays: usize, memory: &str, n: usize| -> String {
        let (code, doc) = check(&relays_file("refused", relays, memory, Some(n)), &[]);
        assert_eq!(code, 2, "{relays} relays, {memory}, connections {n}: {doc}");
        assert_eq!(doc["errors"][0]["rule"], "collect-share", "{doc}");
        assert!(doc["collect"].is_null());
        doc["errors"][0]["message"].as_str().unwrap().to_owned()
    };
    // The number after `prefix` in the message, if the message names that fix.
    let named = |message: &str, prefix: &str| -> Option<String> {
        let rest = message.split(prefix).nth(1)?;
        Some(rest.chars().take_while(char::is_ascii_digit).collect())
    };
    let room = |message: &str| -> usize {
        named(message, "connections <= ")
            .unwrap_or_else(|| panic!("no connections fix: {message}"))
            .parse()
            .unwrap()
    };
    // The memory that the message names, or the part of collect by hand, holds `n` sockets.
    let pass_fixed = |message: &str, relays: usize, memory: &str, n: usize| {
        let named_memory = named(message, "memory >= \"").map(|gb| gb + "GB");
        let part = named(message, "collect = \"");
        assert!(
            named_memory.is_some() || part.is_some(),
            "no fix: {message}"
        );
        let path = relays_file(
            "memory",
            relays,
            named_memory.as_deref().unwrap_or(memory),
            Some(n),
        );
        if let Some(gb) = part {
            let text = std::fs::read_to_string(&path).unwrap();
            let part = format!("memory_parts = {{ collect = \"{gb}GB\" }}\n");
            std::fs::write(&path, text + &part).unwrap();
        }
        let (code, doc) = check(&path, &[]);
        assert_eq!(code, 0, "{message}: {doc}");
    };
    for (relays, memory, x) in [(1, "6GB", 2_084), (1, "64GB", 10_199)] {
        pass("room", relays, memory, Some(x));
        assert_eq!(room(&refused(relays, memory, x + 1)), x);
    }
    for memory in ["3GB", "9GB", "16GB"] {
        for relays in [1, 528, 4_000] {
            pass("auto", relays, memory, None);
            pass("few", relays, memory, Some(64));
            let m = refused(relays, memory, 12_000);
            let x = room(&m);
            pass("conn", relays, memory, Some(x));
            refused(relays, memory, x + 1);
            pass_fixed(&m, relays, memory, 12_000);
        }
    }
    // The need of these sockets is near `u64::MAX` bytes: the part named is exact, and passes.
    let n = 313_000_000_000;
    pass_fixed(&refused(6, "6GB", n), 6, "6GB", n);
    // 4 × 10^13 sockets need more than `u64::MAX` bytes: nothing holds them, so the error names no memory and no part.
    let m = refused(6, "16GB", 40_000_000_000_000);
    assert!(!m.contains("memory >=") && !m.contains("collect ="), "{m}");
    pass("room", 6, "16GB", Some(room(&m)));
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

/// Property: `since` takes "all", "none", a past date and a duration in its long or its short form, resolved to a date;
/// another word exits 2 with the forms, a future date exits 2. Source of truth: the grammar of
/// docs/spec/config.md#time-window and its table ("since in the future: error"); dates far from today, so the day the
/// test runs does not change the verdict.
#[test]
fn time_window_grammar() {
    for (written, want) in [
        ("all", Some("all")),
        ("none", Some("none")),
        ("2025-01-01", Some("2025-01-01")),
        ("180 days", None),
        ("180d", None),
        ("1 month", None),
        ("12m", None),
        ("2 years", None),
    ] {
        let (code, doc) = check(&with("since", &format!("since = \"{written}\"\n"), ""), &[]);
        assert_eq!(code, 0, "{written}: {doc}");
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
        ("7 weeks", "time-window", "\"180 days\""),
        ("2025-01", "time-window", "\"2025-01-01\""),
        ("2999-01-01", "since-future", "today is"),
        ("yesterday", "time-window", "\"180 days\""),
    ] {
        let (code, doc) = check(
            &with("since-bad", &format!("since = \"{written}\"\n"), ""),
            &[],
        );
        assert_eq!(code, 2, "{written}: {doc}");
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
    let (code, doc) = check(&with("disk-size", "", "disk_free_min = \"200GB\"\n"), &[]);
    assert_eq!(code, 0, "{doc}");
    let d = &doc["disk"];
    assert_eq!(d["refuse"]["bytes"], 200_000_000_000_u64);
    assert_eq!(d["collection_stop"]["bytes"], 266_666_666_666_u64);
    assert_eq!(d["history_stop"]["bytes"], 333_333_333_333_u64);
    assert_eq!(d["alert"]["bytes"], 400_000_000_000_u64);
    assert_eq!(value(&doc, "resources.disk_free_min"), 200_000_000_000_u64);

    let (code, doc) = check(&with("disk-percent", "", "disk_free_min = \"15%\"\n"), &[]);
    assert_eq!(code, 0, "{doc}");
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
        let (code, doc) = check(&with(name, "", line), &[]);
        assert_eq!(code, 0, "{name}: {doc}");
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
        let (code, doc) = check(
            &with("disk-bad", "", &format!("disk_free_min = {written}\n")),
            &[],
        );
        assert_eq!(code, 2, "{written}: {doc}");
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
/// `bandwidth` at 80 sockets per MB/s and never goes below the history floor, so the smallest `bandwidth` still gives
/// history its sockets, one per relay when there are fewer relays; expected live traffic above `transfer_per_month` is
/// a warning. Source of truth: docs/spec/config.md#resources, #shares and #constants ("History pool"), the 2.2 TB a
/// month of live at 3 M a day.
#[test]
fn network_limits() {
    let (code, doc) = check(
        &relays_file_with(
            "limits",
            500,
            "16GB",
            "bandwidth = \"1MB/s\"\ntransfer_per_month = \"0\"\n",
        ),
        &[],
    );
    assert_eq!(code, 0, "{doc}");
    assert_eq!(doc["collect"]["history_pool"], 80);
    assert!(doc["traffic"]["transfer_per_month_bytes"].is_null());
    let (code, doc) = check(
        &relays_file_with("no-bandwidth", 500, "16GB", "bandwidth = \"0\"\n"),
        &[],
    );
    assert_eq!(code, 0, "{doc}");
    assert_eq!(doc["collect"]["history_pool"], 500);
    assert!(doc["traffic"]["bandwidth_bytes_per_s"].is_null());
    // 10 KB/s feeds 0.8 of a socket.
    for (relays, pool) in [(500, 20), (3, 3)] {
        let path = relays_file_with("small", relays, "16GB", "bandwidth = \"10KB/s\"\n");
        let (code, doc) = check(&path, &[]);
        assert_eq!(code, 0, "{doc}");
        assert_eq!(doc["collect"]["history_pool"], pool, "{relays} relays");
    }

    let (code, doc) = check(
        &relays_file_with("transfer", 500, "16GB", "transfer_per_month = \"1TB\"\n"),
        &[],
    );
    assert_eq!(code, 0, "{doc}");
    assert_eq!(doc["warnings"][0]["rule"], "transfer");
    let live = doc["collect"]["live_month_bytes"].as_u64().unwrap();
    assert!(
        (2_150_000_000_000..2_250_000_000_000).contains(&live),
        "{live}"
    );
    // docs/spec/flow.md#live-cap: no relay is on the list, so each one counts as the largest, and all together as the
    // network, 2,209 GB: 4.42 GB each. Live and a tenth of the relays out of it take at most 900 GB:
    // 4.42 n + 0.442 (500 − n) ≤ 900 gives n = 170.
    assert_eq!(doc["traffic"]["live_relays"], 170);
    let sockets = [&doc["collect"]["live"], &doc["collect"]["history_pool"]];
    assert_eq!(sockets, [170, 400]);
    let message = doc["warnings"][0]["message"].as_str().unwrap();
    let said =
        "about 170 of the 500 relays are live, and the others are read each hour or each day";
    assert!(message.contains(said), "{message}");
    let path = relays_file_with("no-cut", 500, "16GB", "transfer_per_month = \"3TB\"\n");
    let (_, doc) = check(&path, &[]);
    assert!(doc["traffic"]["live_relays"].is_null(), "{doc}");
    assert_eq!(doc["warnings"], serde_json::json!([]));

    for (key, written, rule) in [
        ("bandwidth", "5", "unit"),
        ("bandwidth", "\"5MB\"", "unit"),
        ("bandwidth", "\"5\"", "unit"),
        ("transfer_per_month", "500", "unit"),
        ("transfer_per_month", "true", "type"),
    ] {
        let (code, doc) = check(&with("limit-bad", "", &format!("{key} = {written}\n")), &[]);
        assert_eq!(code, 2, "{key} = {written}: {doc}");
        assert_eq!(doc["errors"][0]["rule"], rule, "{key} = {written}");
    }
}

/// Property: a relay of the seed list counts at the share that it serves alone, wherever its line stands, so a limit that
/// its live traffic passes is a warning; the sizes of another choice than one relay or the first lines say "at most"; a
/// relay outside the list counts as the largest on it, and each text with that number says so. Source of truth: the
/// curve of the fixture by hand: (0.648 × 1.56 − 0.178) ÷ 19 = 0.0438 of 3.0 M events a day is what line 2 serves alone,
/// 9.99 GB of 2,500 B a copy in 30.4 days, and 0.178 is 40.58 GB.
#[test]
fn a_relay_of_the_list_counts_alone() {
    let url = seed_list::seed_url;
    let outside = "a relay that is not on the seed list counts as one of the largest";
    let (one, first) = ([url(2)], [url(1), url(2)]);
    let (choice, other) = ([url(2), url(7)], ["wss://outside.example.org".to_owned()]);
    for (relays, limit, live, size) in [
        (&one[..], 9, "9.99", "about "),
        (&first[..], 50, "50.58", "about "),
        (&choice[..], 19, "19.99", "at most "),
        (&other[..], 40, "40.58", ""),
    ] {
        let of = |limit: u64| {
            let text = format!(
                "[collect]\nrelays = {relays:?}\nsince = \"none\"\n[resources]\nmemory = \"6GB\"\n\
                 transfer_per_month = \"{limit}GB\"\n"
            );
            on_terminal(&named("alone", &text), &[])
        };
        let (doc, tty) = of(limit);
        let warned = |doc: &ConfigCheckDoc| -> Vec<String> {
            let transfer = doc.warnings.iter().filter(|w| w.rule == "transfer");
            transfer.map(|w| w.message.clone()).collect()
        };
        let [message] = &warned(&doc)[..] else {
            panic!("{relays:?} at {limit} GB: {tty}");
        };
        assert!(
            message.contains(&format!("about {live} GB a month")),
            "{message}"
        );
        assert_eq!(message.contains(outside), size.is_empty(), "{message}");
        // One relay stays live above the limit: there are no others.
        let others = message.contains("and the others are read");
        assert_eq!(others, relays.len() > 1, "{message}");
        let words = tty.split_whitespace().collect::<Vec<_>>().join(" ");
        let traffic = words.split(" traffic live ").nth(1).unwrap();
        let traffic = traffic.split(" history ").next().unwrap();
        assert_eq!(traffic.contains(outside), size.is_empty(), "{tty}");
        let estimate = words.split(" estimate about ").nth(1).unwrap();
        assert_eq!(
            estimate.contains(&format!(" B per event {size}")) && !size.is_empty(),
            !estimate.contains("size unknown until 24 h of collection"),
            "{tty}"
        );
        if !size.is_empty() {
            let large = "of kinds that people do not read: ";
            assert!(words.contains(&format!("{large}{size}")), "{tty}");
        }
        assert_eq!(warned(&of(limit + 1).0), [""; 0], "{relays:?}");
    }
}

/// Property: on the load test file `config check` prints 3,600 sockets as 2,000 live and a history pool of 1,600, and
/// exits 0. Source of truth: the setup of docs/spec/flow.md#load-test (`memory = "24GB"`,
/// 2,000 relays, `bandwidth = "20MB/s"`, `connections = "auto"`).
#[test]
fn load_test_file_gives_3600_sockets() {
    let path = relays_file_with("loadtest", 2000, "24GB", "bandwidth = \"20MB/s\"\n");
    let (code, text) = shown(&path, &[]);
    assert_eq!(code, 0);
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
    let dir = dir().join("config-named").join(case);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("bigbrotr.toml");
    put(&path, text);
    path
}

/// The lines of the first fenced block after `anchor` whose fence opens with `fence`.
pub(crate) fn block(text: &str, anchor: &str, fence: &str) -> String {
    let part = text
        .split(&format!("<a id=\"{anchor}\"></a>"))
        .nth(1)
        .unwrap();
    let start = part.find(fence).unwrap() + fence.len();
    let body = &part[start..];
    let body = &body[body.find('\n').unwrap() + 1..];
    body[..body.find("\n```").unwrap() + 1].to_owned()
}

/// Property: each kind gets the level, the rule, the origin and the class of the most specific rule, and a kept
/// ephemeral kind is asked from live only; partly overlapping ranges and `lean` for kind 20001 exit 2. Source of truth:
/// the precedence of docs/spec/config.md#kinds and the group of #encrypted, by hand; the rules sit on lines 4 to 8 of
/// the file written here.
#[test]
fn kind_precedence() {
    let path = named(
        "kind-precedence",
        "[collect]\nrelays = [\"wss://relay.example.com\"]\n[collect.kinds]\n\"7\" = \"meta\"\n\
         addressable = \"lean\"\n\"24133\" = \"full\"\n\"31000-31099\" = \"skip\"\n\"31000-31009\" = \"full\"\n\
         [resources]\nmemory = \"6GB\"\n",
    );
    let (code, doc) = check(
        &path,
        &["--kinds", "1,4,7,30023,30024,31005,31050,20001,24133,45000"],
    );
    assert_eq!(code, 0, "{doc}");
    let got: Vec<String> = doc["kinds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| {
            let cell = |key: &str| k[key].as_str().unwrap().to_owned();
            let [level, rule, origin, class] = ["level", "rule", "origin", "class"].map(cell);
            format!("{} | {level} | {rule} | {origin} | {class}", k["kind"])
        })
        .collect();
    assert_eq!(
        got,
        [
            "1 | full | default = \"full\" | default | regular",
            "4 | lean | encrypted = \"lean\" | default | regular",
            "7 | meta | \"7\" = \"meta\" | bigbrotr.toml:4 | regular",
            "30023 | lean | addressable = \"lean\" | bigbrotr.toml:5 | addressable",
            "30024 | lean | encrypted = \"lean\" | default | addressable",
            "31005 | full | \"31000-31009\" = \"full\" | bigbrotr.toml:8 | addressable",
            "31050 | skip | \"31000-31099\" = \"skip\" | bigbrotr.toml:7 | addressable",
            "20001 | skip | ephemeral: skip unless named | default | ephemeral",
            "24133 | full | \"24133\" = \"full\" (live only) | bigbrotr.toml:6 | ephemeral",
            "45000 | full | default = \"full\" | default | (none)",
        ]
    );
    assert_eq!(doc["filters"]["live_only"], serde_json::json!([24133]));
    let (_, text) = on_terminal(&path, &[24133]);
    // The words of docs/spec/config.md#filters.
    let words = "24133 is ephemeral: only live asks for it, history does not";
    assert!(
        spec("config.md").contains(words) && text.contains(words),
        "{text}"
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
        let (code, doc) = check(&path, &["--kinds", "20001"]);
        assert_eq!(code, 2, "{name}: {doc}");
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
            .map(|i| format!("\"{}\"", seed_list::seed_url(i)))
            .collect();
        format!("[{}]", urls.join(", "))
    } else if case.contains("outside the seed list") {
        "[\"wss://outside.example.org\"]".to_owned()
    } else {
        "\"discovered\"".to_owned()
    }
}

/// Property: each worked case gives its socket room, its live and history sockets and its computed need. Source of
/// truth: the worked-cases table of docs/spec/config.md#shares, read from the spec text, with the seed list fixture.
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
    assert_eq!(rows.len(), 6, "the worked cases: {rows:?}");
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
        let (case, memory, relays, room, split, need) = (&r[1], &r[2], &r[3], &r[4], &r[5], &r[6]);
        let memory = memory.trim_matches(['`', '"']);
        let path = file(
            "worked",
            &format!(
                "[collect]\nrelays = {}\n[resources]\nmemory = \"{memory}\"\n",
                relays_of(case)
            ),
        );
        let (code, doc) = check(&path, &[]);
        assert_eq!(code, 0, "{case}: {doc}");
        let c = &doc["collect"];
        assert_eq!(c["relays"].as_f64().unwrap(), number(relays), "{case}");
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
            assert_eq!(whole, need_bytes.div_ceil(1_000_000_000), "{case}");
        }
    }
}

/// Property: `config check` on `memory = "6GB"` with `relays = "discovered"` passes with a warning that says how many
/// relays get no live socket: the `config check` half of `relays::live_first_under_memory`. Source of truth: the row
/// "the smallest memory, discovered" of docs/spec/config.md#shares, and its computed need.
#[test]
fn live_first_under_memory() {
    let path = named(
        "smallest-discovered",
        "[collect]\nrelays = \"discovered\"\n[resources]\nmemory = \"3GB\"\n",
    );
    let (code, doc) = check(&path, &[]);
    assert_eq!(code, 0, "{doc}");
    let c = &doc["collect"];
    assert_eq!((&c["live"], &c["history_pool"]), (&107.into(), &20.into()));
    let (_, text) = shown(&path, &[]);
    for part in [
        "holds 127 sockets: 107 live and the history floor of 20",
        "1,705 of 1,812 active relays get no live socket",
        "write memory = \"7GB\" for every relay live",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
}

/// Property: `[identity] name` and `licence` are keys of this release: each prints with its line, and an empty or
/// absent one has no row; the row of a name carries no "not applied yet", because the posts of maintain hold
/// it; a name has at most 64 characters on one line; a licence is an identifier of the SPDX list, in its letters;
/// `contact` and `nip05` are refused with the release that reads them. Source of truth: the table, the `instance` field
/// and the Release line of docs/spec/config.md#identity; the identifiers it gives as examples, and four that
/// https://spdx.org/licenses/ marks as deprecated or does not have.
#[test]
fn identity_keys_of_v04() {
    let file = |identity: &str| {
        format!(
            "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"11GB\"\n{identity}"
        )
    };
    let row = |doc: &Value, key: &str| -> Option<(Value, String)> {
        doc["values"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["key"] == key)
            .map(|v| {
                let marked = key == "identity.name" && !v["not_applied"].is_null();
                assert!(!marked, "{v}");
                (v["value"].clone(), v["origin"].as_str().unwrap().to_owned())
            })
    };
    let longest = "é".repeat(64);
    for (name, identity, want_name, want_licence) in [
        ("no-table", String::new(), None, None),
        ("empty-table", "[identity]\n".into(), None, None),
        (
            "empty-keys",
            "[identity]\nname = \"\"\nlicence = \"\"\n".into(),
            None,
            None,
        ),
        (
            "both",
            "[identity]\nname = \"Example Observatory\"\nlicence = \"CC0-1.0\"\n".into(),
            Some("Example Observatory"),
            Some("CC0-1.0"),
        ),
        (
            "longest",
            format!("[identity]\nname = \"{longest}\"\nlicence = \"CC-BY-4.0\"\n"),
            Some(longest.as_str()),
            Some("CC-BY-4.0"),
        ),
    ] {
        let (code, doc) = check(&named(&format!("identity-{name}"), &file(&identity)), &[]);
        assert_eq!(code, 0, "{name}: {doc}");
        let at = |line: u32| format!("bigbrotr.toml:{line}");
        assert_eq!(
            row(&doc, "identity.name"),
            want_name.map(|v| (Value::from(v), at(6))),
            "{name}"
        );
        assert_eq!(
            row(&doc, "identity.licence"),
            want_licence.map(|v| (Value::from(v), at(7))),
            "{name}"
        );
        // `export` puts the licence into its manifest and its README
        let mut rows = doc["values"].as_array().unwrap().iter();
        assert_eq!(
            rows.find(|v| v["key"] == "identity.licence")
                .map(|v| &v["not_applied"]),
            want_licence.map(|_| &Value::Null),
            "{name}"
        );
    }
    for (name, line, rule, says) in [
        (
            "long",
            format!("name = \"{longest}x\""),
            "identity-name",
            "65 characters",
        ),
        (
            "two-lines",
            "name = \"a\\nb\"".into(),
            "identity-name",
            "one line",
        ),
        ("number", "name = 7".into(), "type", "in quotes"),
        (
            "cc0",
            "licence = \"cc0-1.0\"".into(),
            "licence",
            "did you mean \"CC0-1.0\"?",
        ),
        (
            "free-text",
            "licence = \"public domain\"".into(),
            "licence",
            "SPDX",
        ),
        (
            "deprecated",
            "licence = \"GPL-3.0\"".into(),
            "licence",
            "SPDX",
        ),
        (
            "expression",
            "licence = \"MIT OR Apache-2.0\"".into(),
            "licence",
            "SPDX",
        ),
        ("comment", "licence = \"# The\"".into(), "licence", "SPDX"),
        (
            "list",
            "licence = [\"CC0-1.0\"]".into(),
            "type",
            "in quotes",
        ),
        (
            "license",
            "license = \"CC0-1.0\"".into(),
            "unknown-key",
            "did you mean `licence`?",
        ),
    ] {
        let path = named(
            &format!("identity-refused-{name}"),
            &file(&format!("[identity]\n{line}\n")),
        );
        let (code, doc) = check(&path, &[]);
        assert_eq!(code, 2, "{name}: {doc}");
        let errors = doc["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1, "{name}: {doc}");
        assert_eq!(errors[0]["rule"], rule, "{name}: {doc}");
        assert_eq!(errors[0]["line"], 6, "{name}: {doc}");
        let message = errors[0]["message"].as_str().unwrap();
        assert!(message.contains(says), "{name}: {message}");
    }
}

/// `config check` of the default file in the install folder of docs/spec/config.md#config-check, whose registry has the
/// relays of the seed list.
fn installed() -> ConfigCheckDoc {
    let path = named("default", &default_file());
    let (mut doc, _) = on_terminal(&path, &[]);
    doc.registry_relays = Some(1812);
    let seeds = Some(Ok(fixture(3_000_000)));
    let (config, derived) = crate::config::check(&path, today(), seeds).valid.unwrap();
    doc.estimate = Some(crate::doc::EstimateDoc::of(
        &config,
        &derived,
        Some(3_600_000_000_000),
    ));
    doc.files = Some(crate::deploy::FilesPlan {
        generated_current: true,
        data: "./data".into(),
        uid: 1000,
        free_bytes: Some(3_600_000_000_000),
        not_mounted: Vec::new(),
    });
    doc
}

/// The screens of `config check`: the default file, one with warnings, one that is refused, and no file.
pub(crate) fn references() -> Vec<Reference> {
    let costly = "[collect]\nrelays = \"discovered\"\nprovenance = \"off\"\n[collect.kinds]\n\"30078\" = \"skip\"\n\
                  [resources]\nmemory = \"11GB\"\n";
    let of = |name: &str, text: &str, kinds: &[u16]| on_terminal(&named(name, text), kinds).0;
    let missing = Path::new("/etc/bigbrotr/bigbrotr.toml");
    [
        ("config/check", "", installed()),
        ("config/check-detail", " -v", installed()),
        (
            "config/check-kinds",
            " --kinds 1,4,20001",
            of("screen-kinds", &default_file(), &[1, 4, 20001]),
        ),
        (
            "config/check-warnings",
            "",
            of("screen-costly", costly, &[]),
        ),
        (
            "config/check-refused",
            "",
            of("screen-refused", REFUSED, &[]),
        ),
        ("config/check-missing", "", on_terminal(missing, &[]).0),
    ]
    .into_iter()
    .map(|(name, flags, doc)| screen(name, flags, doc))
    .collect()
}

/// The screen `name` of `config check` with `flags`, which prints `doc`.
pub(crate) fn screen(name: &'static str, flags: &str, doc: ConfigCheckDoc) -> Reference {
    let typed = format!("bigbrotr config check{flags}");
    Reference::fixed(name, typed, move |style| {
        // The screens of every command are of the release 0.5.0.
        let version = env!("CARGO_PKG_VERSION");
        let minor = version.rsplit_once('.').unwrap().0;
        crate::render::config_check(&doc, style)
            .replace(&format!("bigbrotr/{version}"), "bigbrotr/0.5.0")
            .replace(&format!("docs/{minor}/"), "docs/0.5/")
    })
}

/// The default file of docs/spec/config.md#example-default.
fn default_file() -> String {
    block(&spec("config.md"), "example-default", "```toml")
}

/// Property: the default file passes `--strict` with no warning. The text says so first; with no `-v` a terminal has none
/// of the values, with it every one. `-q` prints nothing. Source of truth: the default file
/// of docs/spec/config.md#example-default, which sets `relays` and `memory`, and docs/spec/config.md#config-check.
#[test]
fn default_example() {
    let (code, doc) = check(&named("default", &default_file()), &["--strict"]);
    assert_eq!(code, 0, "{doc}");
    assert_eq!(doc["warnings"], serde_json::json!([]));
    let keys = |style: Style| {
        let text = crate::render::config_check(&installed(), &style);
        let has = |key: &&str| {
            text.contains(&format!("\n  {key} ")) || text.contains(&format!(".{key}\t"))
        };
        let keys = ["relays", "memory", "networks", "provenance", "bandwidth"];
        (
            text.clone(),
            keys.into_iter().filter(has).collect::<Vec<_>>(),
        )
    };
    let style = Style {
        tty: true,
        color: false,
        quiet: false,
        detail: false,
        cite: false,
        width: 80,
    };
    let (text, short) = keys(style);
    assert!(
        text.starts_with("0 errors, 0 warnings in bigbrotr.toml. The file needs no change.\n"),
        "{text}"
    );
    assert!(short.is_empty(), "{text}");
    assert!(
        text.ends_with("\nmore: bigbrotr config check -v\n"),
        "{text}"
    );
    for tty in [true, false] {
        let (text, whole) = keys(Style {
            tty,
            detail: true,
            ..style
        });
        assert_eq!(whole.len(), 5, "{text}");
    }
    assert_eq!(
        keys(Style {
            quiet: true,
            ..style
        })
        .0,
        ""
    );
}

/// Property: `config check` says what the text index takes: the disk and the memory of the row that holds a month of
/// text, by the seed list; a `memory` below that of the row is a warning that names it, and none stops the file; a relay
/// that is not on the seed list has no numbers, and a file with search off no line. Source of truth: the table and the
/// cases of docs/spec/config.md#search-cost, and the arithmetic of the fixture (143 and 42 B of text an event, 311 and
/// 121 B of that of every kind, 91.2 M events a month at 3 M a day, 1.4 G events of history).
#[test]
fn search_cost() {
    let at = |rate: u64, name: &str, text: &str, strict: &[&str]| {
        let path = named(name, text);
        let (code, json) = run(&path, strict, true, &Host { rate, ..PLAIN });
        let doc: Value = serde_json::from_str(&json).unwrap();
        let (on_terminal, _) = on_terminal(&path, &[]);
        let warnings = doc["warnings"].as_array().unwrap().clone();
        let mine = |w: &serde_json::Value| w["rule"] == "search-memory";
        let warned = warnings.into_iter().find(mine);
        (
            code,
            doc["estimate"]["search"].clone(),
            warned,
            self::text(&on_terminal, true),
        )
    };
    let of = |name: &str, text: &str, strict: &[&str]| at(3_000_000, name, text, strict);
    let whole = |memory: &str| {
        format!("[collect]\nrelays = \"discovered\"\n[resources]\nmemory = \"{memory}\"\n")
    };
    let kinds = |kinds: &str, memory: &str| format!("{}[search]\nkinds = {kinds}\n", whole(memory));

    let month = 91_200_000_u64;
    for (name, text, plain, compressed, at_most) in [
        ("search-cost", whole("11GB"), 143, 42, false),
        ("search-all", kinds("\"all\"", "11GB"), 311, 121, false),
        (
            "search-list",
            kinds("[1, \"30000-30009\"]", "11GB"),
            311,
            121,
            true,
        ),
    ] {
        let (code, search, warned, text) = of(name, &text, &["--strict"]);
        assert_eq!((code, warned), (0, None), "{name}");
        assert_eq!(search["source"], "estimate");
        assert_eq!(search["month_bytes"], month * compressed * 204 / 100);
        let history = 1_400_000_000 * compressed * 204 / 100;
        assert_eq!(search["disk_bytes"], history, "{name}");
        assert_eq!(search["largest_text_bytes"], month * plain);
        assert_eq!(search["index_memory_bytes"], 650_000_000);
        assert_eq!(search["memory_bytes"], 3_000_000_000_u64);
        assert_eq!(
            (&search["at_least"], &search["at_most"]),
            (&json!(false), &json!(at_most))
        );
        let says = if at_most { "at most" } else { "about" };
        let says = format!("search      text index {says} ");
        assert!(text.contains(&says), "{text}");
    }

    let all = |memory: &str| kinds("\"all\"", memory);
    let (code, search, warned, _) = at(6_000_000, "search-below", &all("7GB"), &[]);
    assert_eq!(search["largest_text_bytes"], 2 * month * 311);
    assert_eq!(search["index_memory_bytes"], 2_140_000_000_u64);
    assert_eq!(search["memory_bytes"], 8_000_000_000_u64);
    let message = warned.unwrap()["message"].as_str().unwrap().to_owned();
    assert_eq!(code, 0, "{message}");
    for part in [
        "2.14 GB of memory",
        "memory = \"8GB\"",
        "enabled = false",
        "collection goes on",
    ] {
        assert!(message.contains(part), "{part}: {message}");
    }
    let strict = at(6_000_000, "search-strict", &all("7GB"), &["--strict"]);
    assert_eq!(strict.0, 3);

    let few = "[collect]\nrelays = [\"wss://seed1.example.net\"]\n[resources]\nmemory = \"3GB\"\n";
    let (code, search, warned, _) = of("search-few", few, &["--strict"]);
    assert_eq!((code, warned), (0, None));
    assert_eq!(search["index_memory_bytes"], 650_000_000);
    assert_eq!(search["memory_bytes"], 3_000_000_000_u64);

    let unknown =
        "[collect]\nrelays = [\"wss://relay.example.org\"]\n[resources]\nmemory = \"6GB\"\n";
    let (code, search, warned, text) = of("search-unknown", unknown, &[]);
    assert_eq!((code, warned), (0, None));
    assert_eq!(search["memory_bytes"], serde_json::Value::Null);
    let says = "search      the cost of the text index: unknown until 24 h of collection";
    assert!(text.contains(says), "{text}");

    let off = format!("{}[search]\nenabled = false\n", whole("11GB"));
    let (code, search, warned, text) = of("search-off", &off, &["--strict"]);
    assert_eq!((code, search, warned), (0, serde_json::Value::Null, None));
    assert!(!text.contains("text index"), "{text}");
}

/// `config::search_kinds`. Property: `[search] kinds` takes `"text"`, `"all"` and a list of kinds and ranges, which the
/// values print as the file has them; every other form is an error at its place; a listed kind that is stored without
/// its content is a warning that names it, and not with search off. Source of truth: docs/spec/config.md#search-kinds.
#[test]
fn search_kinds() {
    let of = |name: &str, collect: &str, search: &str| {
        let text = format!(
            "[collect]\nrelays = [\"wss://seed1.example.net\"]\n[resources]\nmemory = \"6GB\"\n{collect}[search]\n{search}\n"
        );
        check(&named(name, &text), &[]).1
    };
    let bare = |doc: &Value| -> Vec<String> {
        let found = doc["warnings"].as_array().unwrap().iter();
        let found = found.filter(|w| w["rule"] == "search-kinds");
        found
            .map(|w| w["message"].as_str().unwrap().to_owned())
            .collect()
    };
    for (written, value) in [
        ("\"text\"", json!("text")),
        ("\"all\"", json!("all")),
        (
            "[1, 30023, \"30000-30009\"]",
            json!([1, 30023, "30000-30009"]),
        ),
        ("[\"7\"]", json!([7])),
    ] {
        let doc = of("search-kinds", "", &format!("kinds = {written}"));
        assert_eq!(doc["errors"], json!([]), "{written}");
        let values = doc["values"].as_array().unwrap();
        let kinds = values.iter().find(|v| v["key"] == "search.kinds");
        assert_eq!(kinds.unwrap()["value"], value, "{written}");
        assert_eq!(bare(&doc), [""; 0], "{written}");
    }
    for (written, key) in [
        ("\"readable\"", "search.kinds"),
        ("1", "search.kinds"),
        ("true", "search.kinds"),
        ("[]", "search.kinds"),
        ("[1, 65536]", "search.kinds[1]"),
        ("[-1]", "search.kinds[0]"),
        ("[\"9-1\"]", "search.kinds[0]"),
        ("[\"regular\"]", "search.kinds[0]"),
        ("[1.5]", "search.kinds[0]"),
    ] {
        let doc = of("search-kinds-refused", "", &format!("kinds = {written}"));
        assert_eq!(doc["errors"][0]["key"], key, "{written}: {doc}");
        assert_eq!(doc["errors"][0]["line"], 6, "{written}: {doc}");
    }
    let lean = "[collect.kinds]\n\"7\" = \"lean\"\n";
    let found = bare(&of(
        "search-kinds-bare",
        lean,
        "kinds = [1, 7, \"1059-1060\"]",
    ));
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(
        found[0].contains("kind 7 is not stored with the content"),
        "{found:?}"
    );
    assert!(found[1].contains("kind 1059 is not stored"), "{found:?}");
    let off = of("search-kinds-off", lean, "enabled = false\nkinds = [7]");
    assert_eq!(bare(&off), [""; 0]);
}

/// Property: the `traffic` lines of `config check` give the download of history: the bytes, the days and what sets the
/// end, on a terminal, in a pipe and in `estimate.history_download` of `--json`; a low `bandwidth` is named as the
/// cause, no history has no line, and a seed list with no NIP-77 share says that it has none. Source of truth: the
/// words of docs/spec/config.md#config-check; the numbers have their own test (`estimate::history_download`).
#[test]
fn history_download_line() {
    let traffic = |text: &str| -> Vec<String> {
        let lines = text.lines().skip_while(|l| !l.starts_with("traffic"));
        let rest = |l: &&str| l.starts_with("traffic") || l.starts_with(' ');
        lines.take_while(rest).map(str::to_owned).collect()
    };
    let default = named("download", &default_file());
    let whole = traffic(&on_terminal(&default, &[]).1);
    assert!(
        whole.len() == 4 && whole[2].contains(" TB once, about 20 to 33 days"),
        "{whole:?}"
    );
    let (_, doc) = check(&default, &[]);
    let download = &doc["estimate"]["history_download"];
    assert_eq!(download["cause"], "largest-hosts");
    assert_eq!([&download["days_low"], &download["days_high"]], [20, 33]);
    assert_eq!(download["bytes_unknown"], Value::Null);
    let (_, pipe) = shown(&default, &[]);
    for key in ["bytes_low", "bytes_high", "days_low", "days_high"] {
        let row = format!(
            "\nestimate.history_download.{key}\t{}\tcomputed\n",
            download[key]
        );
        assert!(pipe.contains(&row), "{row}: {pipe}");
    }

    let of = |name: &str, collect: &str, bandwidth: &str| {
        named(
            name,
            &format!(
                "[collect]\nrelays = \"discovered\"\n{collect}\n[resources]\nmemory = \"11GB\"\nbandwidth = \"{bandwidth}\"\n"
            ),
        )
    };
    let slow = of("download-slow", "", "2MB/s");
    let lines = traffic(&on_terminal(&slow, &[]).1);
    assert_eq!(lines[3].trim(), "bandwidth can set the end (estimate)");
    assert_eq!(
        check(&slow, &[]).1["estimate"]["history_download"]["cause"],
        "bandwidth"
    );
    let none = of("download-none", "since = \"none\"", "5MB/s");
    assert_eq!(traffic(&on_terminal(&none, &[]).1).len(), 2);
    assert_eq!(
        check(&none, &[]).1["estimate"]["history_download"],
        Value::Null
    );

    let list = file("download-no-share", "").with_extension("txt");
    let text = seed_list::text(3_000_000);
    let without: String = text
        .lines()
        .filter(|l| !l.starts_with("# nip77_share"))
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(&list, without).unwrap();
    let host = Host {
        list: Some(&list),
        ..PLAIN
    };
    let seeds = Seeds::load_from(Some(list.clone().into()));
    let doc = crate::config_check(&default, seeds, |_| None, &large_machine(), false, &[]);
    let lines = traffic(&self::text(&doc, true));
    let says = "size not known (the seed list has no NIP-77 share), about 20 to 33 days, set by the largest hosts (estimate)";
    assert_eq!(
        lines[2..]
            .iter()
            .map(|l| l.trim())
            .collect::<Vec<_>>()
            .join(" "),
        says
    );
    assert!(lines.iter().all(|l| l.chars().count() <= 80), "{lines:?}");
    let doc: Value = serde_json::from_str(&run(&default, &[], true, &host).1).unwrap();
    let download = &doc["estimate"]["history_download"];
    assert_eq!(
        [&download["bytes_low"], &download["bytes_high"]],
        [&Value::Null; 2]
    );
}

/// A file with the lines `collect` in `[collect]` and room for every relay.
fn collecting(name: &str, collect: &str) -> PathBuf {
    file(
        name,
        &format!("[collect]\n{collect}\n[resources]\nmemory = \"20GB\"\n"),
    )
}

/// Property: the `estimate` line gives the bytes of an event, of history and of a month and the time to the history
/// guard by the header of the seed list, and what a backup target needs, on a line of its own; the data folder counts only
/// where it is known; a header line that does not parse, a relay that is not on the list and a disk without room each
/// say so. Source of truth: the arithmetic of docs/spec/config.md#init-files and docs/spec/deploy.md#target-room, done
/// here on the numbers of the header.
#[test]
fn estimate_line() {
    let list = seed_list::text(3_000_000);
    let header = |key: &str| -> u64 {
        let line = list.lines().find_map(|l| l.strip_prefix(key)).unwrap();
        line.split_whitespace().last().unwrap().parse().unwrap()
    };
    let (rate, total) = (header("# network_rate:"), header("# bytes: total"));
    // Without the large contents: the share of each group times the last number of its line.
    let of_group = |line: &str| -> Option<f64> {
        let line = line.strip_prefix("# bytes: ")?;
        let numbers: Vec<f64> = line
            .split(' ')
            .skip(1)
            .map(|n| n.parse().unwrap())
            .collect();
        (!line.starts_with("total")).then(|| numbers[0] * numbers[2])
    };
    let large = list.lines().filter_map(of_group).sum::<f64>().round();
    let low = total - format!("{large}").parse::<u64>().unwrap();
    let month = rate * 304 / 10 * total;
    let history = 1_400_000_000 * total;
    // A month of `events` is 282 B an event, and its search 2.04 × the 42 B of its text; the guard is 5/3 of 1.2 × that
    // month, in whole GB.
    let index = |events: u64| events * 42 * 204 / 100;
    let index_month = index(rate * 304 / 10);
    let partition = rate * 304 / 10 * 282 + index_month;
    let guard = (partition * 12 / 10).div_ceil(1_000_000_000) * 1_000_000_000 * 5 / 3;
    let estimate = |doc: &ConfigCheckDoc| -> String {
        let text = text(doc, true);
        assert!(text.lines().all(|l| l.chars().count() <= 80), "{text}");
        let lines = text.lines().skip_while(|l| !l.starts_with("estimate"));
        let own = |l: &&str| l.starts_with("estimate") || l.starts_with(' ');
        let words = lines.take_while(own).flat_map(str::split_whitespace);
        words.collect::<Vec<_>>().join(" ")
    };
    let default = named("estimate", &default_file());
    let (mut doc, _) = on_terminal(&default, &[]);
    let gb = |bytes: u64| (bytes + 500_000_000) / 1_000_000_000;
    let sizes = format!(
        "estimate about {low} to {total} B per event · history about {} to {} GB once then about {} to {} GB a month",
        gb(1_400_000_000 * low),
        gb(history),
        gb(rate * 304 / 10 * low),
        gb(month)
    );
    // The record, and the versions that one month had in the 35 days of a backup: 1.3 times the month. A disk is chosen by
    // the high end alone.
    let target = |history: u64| {
        let need = history + month * 13 / 10;
        format!(
            "a backup target needs about {} GB, then about {} GB a month",
            gb(need),
            gb(month)
        )
    };
    let date = "(estimate; seeds.txt 2027-01-20)";
    let with_target = format!("{} {date}", target(history));
    assert_eq!(estimate(&doc), format!("{sizes} {with_target}"));

    let folder = |doc: &mut ConfigCheckDoc, free: u64| {
        let (config, derived) =
            crate::config::check(&default, today(), Some(Ok(fixture(3_000_000))))
                .valid
                .unwrap();
        doc.estimate = Some(crate::doc::EstimateDoc::of(&config, &derived, Some(free)));
        doc.files = Some(crate::deploy::FilesPlan {
            generated_current: true,
            data: "./data".into(),
            uid: 1000,
            free_bytes: Some(free),
            not_mounted: Vec::new(),
        });
    };
    let free = 3_600_000_000_000;
    folder(&mut doc, free);
    let once = history + index(1_400_000_000);
    let years = (free - once - guard) / (month + index_month) / 12;
    assert_eq!(
        estimate(&doc),
        format!("{sizes} · history guard in about {years} years {with_target}")
    );
    folder(&mut doc, history);
    assert_eq!(
        estimate(&doc),
        format!("{sizes} · less free space than history needs {with_target}")
    );

    let of = |collect: &str| on_terminal(&collecting("estimate-of", collect), &[]).0;
    let none = estimate(&of("relays = \"discovered\"\nsince = \"none\""));
    assert_eq!(
        none,
        format!(
            "estimate about {low} to {total} B per event about {} to {} GB a month {} {date}",
            gb(rate * 304 / 10 * low),
            gb(month),
            target(0)
        )
    );
    let unknown = estimate(&of("relays = [\"wss://relay.example.org\"]"));
    assert!(
        unknown.contains(" B per event size unknown until 24 h of collection (estimate"),
        "{unknown}"
    );

    let wrong = list.replace("# bytes: social 0.764", "# bytes: social much");
    assert_ne!(wrong, list);
    let line = 1 + wrong.lines().position(|l| l.contains("much")).unwrap();
    let seeds = crate::config::seeds::parse(&wrong);
    let doc = crate::config_check(&default, Some(seeds), |_| None, &large_machine(), true, &[]);
    assert_eq!(doc.exit(), 0);
    let says = estimate(&doc);
    assert!(
        says.starts_with("estimate not read: ") && says.contains(&format!("line {line}")),
        "{says}"
    );
    assert!(text(&doc, false).contains("\nestimate\tnot read: "));
}

/// Property (#2955): with a registry the check prints the connections that collect takes for it, more than the seed list or
/// fewer, and a warning only where they are short; what the warning says to write is true: with it each active relay is in
/// the live budget and history has its full pool, also where `connections` or a part of `memory` by hand was the limit.
/// Source of truth: the row of 1,000 relays of docs/guide/requirements.md, and docs/spec/flow.md#permits by hand: 1,000
/// live, and 400 for history at 5 MB/s. Hostile: a registry of 100,000 relays.
#[test]
fn the_connections_follow_the_registry() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let db = runtime.block_on(bigbrotr_store::testkit::TempDb::postgres_only());
    let grow = |from: u32, to: u32| {
        let sql = format!(
            "INSERT INTO relay (url, norm_version, network, state, state_at, discovered_at, discovered_source) \
             SELECT 'wss://r' || g || '.example.com', 1, 'clearnet', 'active', now(), now(), 'event' \
             FROM generate_series({from}, {to}) g"
        );
        runtime.block_on(db.postgres().batch_execute(&sql)).unwrap();
    };
    let list = seed_list::text(3_000_000);
    let of = |relays: usize| {
        let lines = list.lines().filter(|l| l.starts_with('#')).chain(
            list.lines()
                .filter(|l| !l.starts_with('#') && !l.is_empty())
                .take(relays),
        );
        crate::config::seeds::parse(&lines.collect::<Vec<_>>().join("\n")).unwrap()
    };
    let url = Some(db.postgres_url());
    let check = |resources: &str, relays: usize, url: Option<String>| {
        let text = format!(
            "[collect]\nrelays = \"discovered\"\n[search]\nenabled = false\n[resources]\n{resources}\n"
        );
        let path = file("the-registry", &text);
        let env = |name: &str| url.clone().filter(|_| name == "BIGBROTR_POSTGRES_URL");
        let machine = large_machine();
        let doc = crate::config_check(&path, Some(Ok(of(relays))), env, &machine, false, &[]);
        assert_eq!(doc.exit(), 0, "{resources}");
        let short = doc.warnings.iter();
        let short = short
            .filter(|w| ["out-of-live", "history-pool", "transfer"].contains(&w.rule.as_str()));
        let short: Vec<String> = short.map(|w| w.message.clone()).collect();
        let doc = serde_json::to_value(&doc).unwrap();
        let connections = value(&doc, "resources.connections").clone();
        let plan = &doc["collect"];
        assert_eq!(connections["live"], plan["live"]);
        assert_eq!(connections["history"], plan["history_pool"]);
        let number = |key: &str| plan[key].as_u64().unwrap();
        (
            [number("relays"), number("live"), number("history_pool")],
            short,
        )
    };

    // A registry with no relay yet: the list says what comes.
    assert_eq!(check("memory = \"5GB\"", 20, url.clone()).0, [20, 20, 20]);
    let capped = "memory = \"5GB\"\nbandwidth = \"20MB/s\"\ntransfer_per_month = \"900GB\"";
    let (limit, whole) = (
        "memory = \"5GB\"\ntransfer_per_month = \"500GB\"",
        usize::MAX,
    );
    let ([listed, live, _], short) = check(limit, whole, url.clone());
    let (_, found) = check(capped, whole, url.clone());
    let says = "the 1,812 relays of the seed list stay below it, and with those that collect finds";
    assert!(found.iter().any(|w| w.contains(says)), "{found:?}");
    let others = format!("about {live} of the 1,812 relays are live, and the others");
    assert!(
        listed == 1_812 && (61..1_000).contains(&live) && short.iter().any(|w| w.contains(&others)),
        "{live}: {short:?}"
    );
    // Fewer relays than the limit leaves live of the list: none is out of live.
    grow(1, 60);
    let few = check(limit, whole, url.clone());
    assert_eq!(few, ([60, 60, 60], Vec::new()));
    grow(61, 1_000);
    let guide = spec("../guide/requirements.md");
    assert!(guide.contains("\n| 1,000 | 5 GB |"));
    for relays in [20, 300] {
        let (sizes, short) = check("memory = \"5GB\"", relays, url.clone());
        assert_eq!((sizes, short), ([1_000, 1_000, 400], Vec::new()));
    }
    for (resources, says, taken) in [
        (
            "memory = \"3GB\"",
            "write memory = \"5GB\" for every relay live",
            "memory = \"5GB\"",
        ),
        (
            "memory = \"3GB\"\nconnections = 100",
            "write connections = \"auto\" and memory = \"5GB\" for every relay live",
            "memory = \"5GB\"\nconnections = \"auto\"",
        ),
        (
            "memory = \"5GB\"\nconnections = 100",
            "write connections = \"auto\" for every relay live",
            "memory = \"5GB\"\nconnections = \"auto\"",
        ),
        (
            "memory = \"9GB\"\n[resources.memory_parts]\ncollect = \"1GB\"",
            "write collect = \"2GB\" in [resources.memory_parts] for every relay live",
            "memory = \"9GB\"\n[resources.memory_parts]\ncollect = \"2GB\"",
        ),
        // The larger part does not fit beside the others in the memory of the file.
        (
            "memory = \"4GB\"\n[resources.memory_parts]\ncollect = \"1GB\"",
            "the collect part needs 1.4 GB: write memory = \"5GB\" and collect = \"2GB\" in [resources.memory_parts] for \
             every relay live",
            "memory = \"5GB\"\n[resources.memory_parts]\ncollect = \"2GB\"",
        ),
    ] {
        for relays in [20, 300] {
            let ([active, live, _], short) = check(resources, relays, url.clone());
            assert!(active == 1_000 && live < 1_000, "{resources}: {live}");
            let [message] = &short[..] else {
                panic!("{resources}: {short:?}");
            };
            assert!(message.contains("1,000 active relays"), "{message}");
            assert!(message.contains(says), "{message}");
            let after = check(taken, relays, url.clone());
            assert_eq!(after, ([1_000, 1_000, 400], Vec::new()), "{taken}");
        }
    }
    // Every relay is live, and history has what is left of the room for 1,431: 800 is the number for the bandwidth.
    let (sizes, short) = check("memory = \"5GB\"\nbandwidth = \"10MB/s\"", 20, url.clone());
    assert_eq!(sizes, [1_000, 1_000, 431]);
    let says = "write memory = \"6GB\" for the full speed of history";
    assert!(short.len() == 1 && short[0].contains(says), "{short:?}");
    let after = check("memory = \"6GB\"\nbandwidth = \"10MB/s\"", 20, url.clone());
    assert_eq!(after, ([1_000, 1_000, 800], Vec::new()));

    // The part of the file has room for 1,121.
    let part = "memory = \"9GB\"\n[resources.memory_parts]\ncollect = \"1.3GB\"";
    let (sizes, short) = check(part, 20, url.clone());
    assert_eq!(sizes, [1_000, 1_000, 121]);
    let says = "is below the 1.4 GB that it needs; write collect = \"2GB\" in [resources.memory_parts] for the full";
    assert!(short.len() == 1 && short[0].contains(says), "{short:?}");

    // A cap leaves about half of them live: both warnings count the relays of the registry.
    let ([_, live, _], short) = check(capped, 500, url.clone());
    let says = "every relay that transfer_per_month leaves live gets a live socket";
    let counts = format!("about {live} of the 1,000 relays are live");
    assert!(
        live < 1_000
            && short.len() == 2
            && short[0].starts_with(says)
            && short[1].contains(&counts),
        "{live}: {short:?}"
    );

    // 900 refuse what live asks: 100 sockets of live and 400 of history are the need, 0.24 GB beside the fixed 0.77 GB
    // of collect. One that a limit keeps out of live can be live, so it counts.
    let refuse = "INSERT INTO relay_status (relay, at, socket, attempts, no_live) \
                  SELECT id, now(), 'revisit', 0, \
                    CASE n WHEN 1 THEN 'live_budget' WHEN 101 THEN 'blocked' WHEN 102 THEN 'auth_required' \
                      ELSE 'broad_filters_refused' END \
                  FROM (SELECT id, substring(url FROM '[0-9]+')::integer AS n FROM relay) AS r \
                  WHERE n = 1 OR n > 100";
    let sql = |text: &str| runtime.block_on(db.postgres().batch_execute(text)).unwrap();
    sql(refuse);
    let ([active, live, history], short) = check("memory = \"3GB\"", 20, url.clone());
    assert_eq!((active, live), (1_000, 100));
    let says = "write memory = \"4GB\" for the full speed of history";
    assert!(history < 400 && short.len() == 1, "{history}: {short:?}");
    assert!(short[0].contains(says), "{short:?}");
    let after = check("memory = \"4GB\"", 20, url.clone());
    assert_eq!(after, ([1_000, 100, 400], Vec::new()));
    sql("DELETE FROM relay_status");

    // Their 100,400 sockets need 48.5 GB, above the most of collect: the warning names the part by hand, and the memory
    // that holds it beside the 2.08 GB of the other services.
    grow(1_001, 100_000);
    let ([active, live, history], short) = check("memory = \"5GB\"", 300, url.clone());
    assert_eq!((active, history), (100_000, 20));
    let says = "write memory = \"52GB\" and collect = \"49GB\" in [resources.memory_parts] for every relay live";
    assert!(live < 100_000 && short[0].contains(says), "{short:?}");
    let written = "memory = \"52GB\"\n[resources.memory_parts]\ncollect = \"49GB\"";
    assert_eq!(
        check(written, 300, url),
        ([100_000, 100_000, 400], Vec::new())
    );
}

/// Property: with `clickhouse` by hand the memory that no service takes has a note that says how much it is and which key
/// gives it to whom; with every part `"auto"` there is none. Source of truth: docs/spec/config.md#shares, point 4, by
/// hand: 64 GB less 9 GB, less the 0.74 GB of the four other services, less the most of collect for one relay, 5.61 GB.
#[test]
fn memory_of_no_service_is_named() {
    let notes = |resources: &str| {
        let text = format!(
            "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"64GB\"\n{resources}"
        );
        let (code, doc) = check(&file("unused-memory", &text), &[]);
        assert_eq!(code, 0, "{doc}");
        let notes = doc["notes"].as_array().unwrap().clone();
        notes
            .into_iter()
            .filter(|n| n.as_str().unwrap().contains("go to no service"))
            .collect::<Vec<Value>>()
    };
    assert_eq!(notes(""), Vec::<Value>::new());
    let named = notes("memory_parts = { clickhouse = \"9GB\" }\n");
    let [Value::String(note)] = &named[..] else {
        panic!("{named:?}");
    };
    assert!(
        note.starts_with("48.65 GB of memory go to no service: clickhouse is set by hand")
            && note.contains("clickhouse = \"auto\""),
        "{note}"
    );
}

/// Property: with the registry readable the count is that of the active relays in the networks of the file, and a list
/// warns for its blocked, its dormant and its alias relay, never with a secret path; a listed relay that the registry
/// does not have is no warning; with PostgreSQL stopped the count is that of the seed list, a note says so and no line
/// holds the password. Source of truth: the rows that this test writes and docs/spec/config.md#which-relays.
#[test]
fn registry_relays() {
    use bigbrotr_core::url::canonical;
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let secret = format!("wss://dormant.example.com/{}", "ab12".repeat(8));
    let db = runtime.block_on(async {
        let db = bigbrotr_store::testkit::TempDb::postgres_only().await;
        for url in [
            "wss://a.example.com",
            "wss://b.example.com",
            "wss://blocked.example.com",
            "wss://alias.example.com",
            &secret,
            "ws://2gzyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid.onion",
        ] {
            db.store().relay_id(&canonical(url).unwrap(), "operator").await.unwrap();
        }
        let pg = db.postgres();
        for (state, host) in [("blocked", "blocked"), ("dormant", "dormant"), ("alias", "alias")] {
            let sql = format!(
                "UPDATE relay SET state = '{state}', \
                   alias_of = CASE WHEN '{state}' = 'alias' THEN (SELECT id FROM relay WHERE url LIKE 'wss://a.%') END \
                 WHERE url LIKE 'wss://{host}.%'"
            );
            assert_eq!(pg.execute(&sql, &[]).await.unwrap(), 1);
        }
        db
    });
    let checked = |path: PathBuf, url: &str| {
        let env = |name: &str| (name == "BIGBROTR_POSTGRES_URL").then(|| url.to_owned());
        let doc = crate::config_check(
            &path,
            Some(Ok(fixture(3_000_000))),
            env,
            &large_machine(),
            true,
            &[],
        );
        let text = text(&doc, true);
        (doc, text)
    };
    let check = |collect: &str, url: &str| checked(collecting("registry", collect), url);
    let url = db.postgres_url();
    let (doc, text) = check("relays = \"discovered\"", &url);
    assert!(text.contains("discovered → 2 active relays "), "{text}");
    assert_eq!((doc.registry_relays, doc.exit()), (Some(2), 0));
    let list = format!(
        "relays = [\"wss://a.example.com\", \"wss://new.example.com\", \"wss://blocked.example.com\", \
         \"{secret}\", \"wss://alias.example.com\"]"
    );
    let (doc, _) = check(&list, &url);
    let warnings: Vec<&str> = doc.warnings.iter().map(|w| w.message.as_str()).collect();
    assert_eq!(
        warnings,
        [
            "wss://blocked.example.com is blocked in the registry, so collect does not read it",
            "wss://dormant.example.com/… is dormant in the registry, so collect does not read it",
            "wss://alias.example.com is an alias of another relay in the registry, so collect does not read it",
        ]
    );
    assert!(
        doc.warnings
            .iter()
            .all(|w| w.key == "collect.relays" && w.line == Some(2))
    );
    assert_eq!((doc.registry_relays, doc.exit()), (Some(2), 3));
    // A host of the user with no relay, blocked or not, is a warning: a name with a mistake lifts no limit.
    let own = "[resources]\nmemory = \"20GB\"\nown_hosts = [\"blocked.example.com\", \"a.exmaple.com\"]\n";
    let (doc, _) = checked(file("registry-own", own), &url);
    let warnings: Vec<_> = doc
        .warnings
        .iter()
        .map(|w| (w.key.as_str(), w.message.as_str()))
        .collect();
    let none = "own_hosts: no relay of the registry is on a.exmaple.com, so nothing changes";
    assert_eq!(warnings, [("resources.own_hosts", none)]);

    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let stopped = format!("postgres://reader:hunter2@127.0.0.1:{port}/bigbrotr");
    let (doc, text) = check("relays = \"discovered\"", &stopped);
    assert!(
        text.contains("discovered → 1,812 relays (seed list) "),
        "{text}"
    );
    assert_eq!((doc.registry_relays, doc.exit()), (None, 0));
    assert!(
        doc.notes
            .iter()
            .any(|n| n.starts_with("the registry is not read: PostgreSQL ")),
        "{:?}",
        doc.notes
    );
    assert!(!text.contains("hunter2"), "{text}");
}

/// The first line of `doc` that starts with the label `keep`, with the lines under it.
fn keep_block(text: &str) -> Vec<String> {
    let lines = text.lines().skip_while(|l| !l.starts_with("keep "));
    let rest = |l: &&str| l.starts_with("keep ") || l.starts_with(' ');
    lines
        .take_while(rest)
        .map(|l| l.trim_end().to_owned())
        .collect()
}

/// Property: `keep` takes "off", months, years and a size, and prints as the file writes it; days, a short form, a bare
/// number, another word and a duration below the 3 newest months exit 2 with one error each at the line of the key, and
/// the last names the floor. A `since` older than the duration is no warning, as history asks no month that `keep` does
/// not keep. Source of truth: docs/spec/config.md#keep, #time-window and #errors.
#[test]
fn keep_values() {
    let file = |keep: &str, since: &str| {
        collecting(
            "keep-values",
            &format!("relays = \"discovered\"\nkeep = {keep}\nsince = \"{since}\""),
        )
    };
    for (written, value) in [
        ("off", "off"),
        ("18 months", "18 months"),
        ("3 months", "3 months"),
        ("1 year", "1 year"),
        ("1 years", "1 year"),
        ("18m", "18 months"),
        ("390GB", "390GB"),
        ("0.5TB", "500GB"),
    ] {
        let (code, doc) = check(&file(&format!("\"{written}\""), "none"), &["--strict"]);
        assert_eq!(
            (code, &doc["errors"]),
            (0, &serde_json::json!([])),
            "{written}: {doc}"
        );
        let row = row(&doc, "collect.keep");
        let line = row["origin"].as_str().unwrap().rsplit_once(':').unwrap().1;
        assert_eq!((&row["value"], line), (&value.into(), "3"), "{written}");
        assert!(row["not_applied"].is_null(), "{row}");
        assert_eq!(doc["keep"].is_null(), written == "off");
    }
    for (written, rule, says) in [
        (
            "\"2 months\"",
            "keep-floor",
            "keep = \"2 months\": the 3 newest months are never removed; write \"3 months\"",
        ),
        (
            "\"0 years\"",
            "keep-floor",
            "the 3 newest months are never removed",
        ),
        (
            "\"2m\"",
            "keep-floor",
            "the 3 newest months are never removed",
        ),
        (
            "\"90 days\"",
            "time-window",
            "keep removes whole months; write months or years",
        ),
        (
            "\"90d\"",
            "time-window",
            "keep removes whole months; write months or years",
        ),
        (
            "18",
            "unit",
            "a bare number has no unit; write \"18 months\" or \"18GB\"",
        ),
        (
            "\"400\"",
            "unit",
            "a bare number has no unit; write \"400 months\" or \"400GB\"",
        ),
        ("\"-3 months\"", "unit", "write \"off\", a duration such as"),
        ("\"all\"", "unit", "write \"off\", a duration such as"),
        ("\"\"", "unit", "write \"off\", a duration such as"),
        ("true", "type", "write \"off\", a duration such as"),
    ] {
        let (code, doc) = check(&file(written, "none"), &[]);
        let errors = doc["errors"].as_array().unwrap();
        assert_eq!((code, errors.len()), (2, 1), "{written}: {doc}");
        assert_eq!(
            (&errors[0]["rule"], &errors[0]["line"]),
            (&rule.into(), &3.into()),
            "{written}: {doc}"
        );
        assert!(
            errors[0]["message"].as_str().unwrap().contains(says),
            "{written}: {doc}"
        );
    }

    for since in ["all", "19 months", "18 months", "none"] {
        for keep in ["\"18 months\"", "\"390GB\""] {
            let (_, doc) = check(&file(keep, since), &["--strict"]);
            assert_eq!(doc["warnings"], serde_json::json!([]), "{since} {keep}");
        }
    }
}

/// Twenty events in each of the 6 newest months.
async fn six_months(db: &bigbrotr_store::testkit::TempDb) {
    use bigbrotr_core::permit::{Pool, PoolKind};
    use bigbrotr_core::{KindPolicy, Level, Method, Received, SessionId, url::canonical};
    use bigbrotr_store::dedupe::Seen;
    use bigbrotr_store::testkit::{epoch, seal};

    let relay = canonical("wss://relay.example.com").unwrap();
    let relay = db.store().relay_id(&relay, "operator").await.unwrap();
    let mut writer = db.writer().await;
    let mut epoch = epoch(1);
    let w = bigbrotr_core::clock::now_ms() - 60_000;
    for back in 0..6 {
        let month = crate::date::today().months_ago(back).month_start();
        let start = u64::try_from(month.start_ms() / 1_000).unwrap();
        for event in bigbrotr_replay::fixtures::synthetic_at(20, start) {
            let raw = event.to_json();
            let len = u64::try_from(raw.len()).unwrap();
            let received = Received {
                relay,
                session: SessionId(1),
                method: Method::Req,
                access: bigbrotr_core::Access::Anon,
                raw: raw.into(),
                recv_ms: w - 1_000,
                permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
            };
            let policy = KindPolicy::all(Level::Full);
            let admitted = bigbrotr_core::verify::admit(&received, &policy, 1 << 20, |_| None);
            epoch.push(admitted.unwrap(), Seen::New);
        }
    }
    seal(&mut epoch, w + 50_000, w);
    writer.commit(&epoch).await.unwrap();
}

/// The URLs of ClickHouse and PostgreSQL that `config check` reads `db` with.
fn engines(db: &bigbrotr_store::testkit::TempDb) -> (String, String) {
    let clickhouse = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
    let clickhouse = format!("{}/{}", clickhouse.trim_end_matches('/'), db.name());
    (clickhouse, db.postgres_url())
}

/// Property: before the archive has text the cost of the text index is that of the seed list, and a `memory` below the
/// row of a month is a warning; with text the archive gives its own numbers, those of the kinds of the search by their
/// share of the bytes, whose first row fits the same `memory`, so the warning goes; engines that do not answer are a
/// note, and the seed list stays. Source of truth: the sizes of the column as `system.columns` of ClickHouse counts
/// them, the bytes per kind written here, and docs/spec/config.md#search-cost.
#[test]
fn search_cost_of_the_archive() {
    use bigbrotr_store::testkit::TempDb;

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let db = runtime.block_on(TempDb::with_views());
    let urls = engines(&db);
    let of = |kinds: &str| {
        let head =
            "[collect]\nrelays = \"discovered\"\n[resources]\nmemory = \"7GB\"\n[search]\nkinds = ";
        file("search-archive", &format!("{head}{kinds}\n"))
    };
    let all = of("\"all\"");
    let check = |path: &Path, postgres: &str| {
        let env = |name: &str| match name {
            "BIGBROTR_CLICKHOUSE_URL" => Some(urls.0.clone()),
            "BIGBROTR_POSTGRES_URL" => Some(postgres.to_owned()),
            _ => None,
        };
        let list = Some(Ok(fixture(6_000_000)));
        let doc = crate::config_check(path, list, env, &large_machine(), false, &[]);
        let search = doc.estimate.as_ref().unwrap().search.clone().unwrap();
        let warned = doc.warnings.iter().any(|w| w.rule == "search-memory");
        (doc, search, warned)
    };

    let (_, search, warned) = check(&all, &urls.1);
    assert_eq!((search.source, warned), (Source::Estimate, true));

    let wide =
        "ALTER TABLE events MODIFY SETTING min_bytes_for_wide_part = 0, min_rows_for_wide_part = 0";
    runtime.block_on(async {
        db.clickhouse().query(wide).execute().await.unwrap();
        six_months(&db).await;
        // A kind that is not stored at `full` brings no text to the column.
        let days = "INSERT INTO kind_day (day, kind, ins, n, bytes) VALUES \
                    ('2026-01-01', 1, 1, 1, 100), ('2026-01-01', 1, 2, 1, 150), ('2026-01-01', 7, 1, 1, 750), \
                    ('2026-01-01', 4, 1, 1, 9000)";
        db.clickhouse().query(days).execute().await.unwrap();
    });
    let (compressed, plain): (u64, u64) = runtime.block_on(async {
        db.clickhouse()
            .query(
                "SELECT data_compressed_bytes, data_uncompressed_bytes FROM system.columns \
                 WHERE database = currentDatabase() AND table = 'events' AND name = 'content'",
            )
            .fetch_one()
            .await
            .unwrap()
    });
    let (doc, search, warned) = check(&all, &urls.1);
    assert_eq!((search.source, warned), (Source::Archive, false));
    assert_eq!(search.disk_bytes, Some(compressed * 204 / 100));
    assert_eq!(search.month_bytes, None);
    let largest = search.largest_text_bytes.unwrap();
    assert!(largest >= plain / 6 && largest < plain, "{largest} {plain}");
    assert_eq!(search.memory_bytes, Some(3_000_000_000));
    let text = text(&doc, true);
    assert!(text.contains("in the largest part"), "{text}");
    assert!(text.contains("(archive)"), "{text}");

    for (kinds, share) in [("\"text\"", 4), ("[1]", 4), ("[7, 1]", 1)] {
        let (_, search, _) = check(&of(kinds), &urls.1);
        let of_kinds = Some(compressed / share * 204 / 100);
        assert_eq!(
            (search.disk_bytes, search.at_most),
            (of_kinds, false),
            "{kinds}"
        );
        assert_eq!(search.largest_text_bytes, Some(largest / share), "{kinds}");
    }

    let all = of("\"all\"");
    let (doc, search, warned) = check(&all, "postgres://nobody:secret@127.0.0.1:1/none");
    assert_eq!((search.source, warned), (Source::Estimate, true));
    let notes = doc.notes.join("\n");
    assert!(
        notes.contains("the text of the record is not read"),
        "{notes}"
    );
    assert!(!notes.contains("secret"), "{notes}");
}

/// Property: on a record of six months with `keep = "4 months"` `config check` prints the first month kept and the next
/// one that goes with its day, as `keep::plan` gives them, and the limit of the entity tables, on a terminal, in a pipe
/// and in `--json`; a size below the 3 newest months warns and removes none, one above the data warns only when the free
/// space it leaves is below the history guard; with `"off"` there is no such line, and a record that cannot be read is
/// a note with no password in it. `config check` writes nothing: no month is announced. Source of truth: the
/// calendar (`Date`), `keep::plan` on the same record, and docs/spec/config.md#keep.
#[test]
fn keep_lines() {
    use bigbrotr_store::testkit::TempDb;

    use crate::date::Date;

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let month = |back: u32| crate::date::today().months_ago(back).month_start();
    let name = |date: Date| date.to_string()[..7].to_owned();
    let db = runtime.block_on(async {
        let db = TempDb::with_views().await;
        six_months(&db).await;
        db
    });
    let urls = engines(&db);
    let check = |keep: &str, (clickhouse, postgres): (&str, &str)| {
        let path = collecting(
            "keep-lines",
            &format!("relays = \"discovered\"\nsince = \"none\"\nkeep = \"{keep}\""),
        );
        // A guard that every disk of a test engine is above.
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, format!("{text}disk_free_min = \"1GB\"\n")).unwrap();
        let env = |name: &str| match name {
            "BIGBROTR_CLICKHOUSE_URL" => Some(clickhouse.to_owned()),
            "BIGBROTR_POSTGRES_URL" => Some(postgres.to_owned()),
            _ => None,
        };
        let list = Some(Ok(fixture(3_000_000)));
        crate::config_check(&path, list, env, &large_machine(), true, &[])
    };
    let live = (urls.0.as_str(), urls.1.as_str());

    let before = Date::from_days(crate::date::today().days() + 1);
    let doc = check("4 months", live);
    let after = Date::from_days(crate::date::today().days() + 1);
    let keep = doc.keep.as_ref().unwrap();
    let plan = runtime.block_on(async {
        let job = bigbrotr_jobs::stats::run::Job {
            store: db.store(),
            postgres_url: &urls.1,
            disk_free_min: bigbrotr_store::disk::DiskFreeMin::Auto,
            turns: None,
        };
        let four = bigbrotr_jobs::io::keep::Keep {
            written: "4 months".into(),
            limit: bigbrotr_jobs::io::keep::Limit::Months(4),
        };
        bigbrotr_jobs::io::keep::plan(job, &four, std::time::SystemTime::now())
            .await
            .unwrap()
    });
    let next = keep.next.as_ref().unwrap();
    assert_eq!(keep.first_kept, Some(name(month(4))));
    assert_eq!(keep.first_kept, plan.first_kept.map(|m| m.to_string()));
    assert_eq!(next.month, name(month(5)));
    assert_eq!(next.month, plan.next.unwrap().month.to_string());
    assert!(
        plan.next.unwrap().at_ms - next.at_ms < 60_000,
        "{keep:?} {plan:?}"
    );
    let day = Date::from_days(next.at_ms.div_euclid(86_400_000));
    assert!(day == before || day == after, "{day}");
    assert_eq!(
        keep_block(&text(&doc, true)),
        [
            format!(
                "keep        4 months → {} is the first month kept",
                name(month(4))
            ),
            "            history asks no month before it, whatever since says,".to_owned(),
            "            but for the newest profiles, contact and relay lists".to_owned(),
            format!("            {} goes on {day}", name(month(5))),
            "            after a rebuild relay_span, author_kind and".to_owned(),
            "            author_relay cover only the months still in the record".to_owned(),
        ]
    );
    let pipe = text(&doc, false);
    for row in [
        format!("\nkeep.first_kept\t{}\tcomputed\n", name(month(4))),
        format!("\nkeep.next_month\t{}\tcomputed\n", name(month(5))),
        format!("\nkeep.next_at_ms\t{}\tcomputed\n", next.at_ms),
    ] {
        assert!(pipe.contains(&row), "{row}: {pipe}");
    }
    assert_eq!(doc.exit(), 0);
    assert!(check("off", live).keep.is_none());

    // Not full yet: the oldest month goes on the day after the duration has passed for all of it.
    let doc = check("6 months", live);
    let keep = doc.keep.as_ref().unwrap();
    let next = keep.next.as_ref().unwrap();
    assert_eq!(
        (keep.first_kept.clone(), &next.month),
        (Some(name(month(6))), &name(month(5)))
    );
    assert!(next.at_ms > bigbrotr_core::clock::now_ms(), "{keep:?}");

    let doc = check("1KB", live);
    let keep = doc.keep.as_ref().unwrap();
    assert!(
        keep.newest_bytes.unwrap() > 1_000 && keep.next.is_none(),
        "{keep:?}"
    );
    let warned: Vec<(&str, _)> = doc
        .warnings
        .iter()
        .map(|w| (w.rule.as_str(), w.line))
        .collect();
    assert_eq!(warned, [("keep-size", Some(4))], "{:?}", doc.warnings);
    assert!(
        doc.warnings[0]
            .message
            .contains("keep = \"1KB\" is below the 3 newest months")
    );
    assert_eq!(doc.exit(), 3);

    // No disk of this host has 900 PB: history stops long before the data reaches the size.
    let doc = check("900000TB", live);
    let keep = doc.keep.as_ref().unwrap();
    assert_eq!((keep.free_at_size_bytes, keep.above_bytes), (Some(0), None));
    assert_eq!(doc.warnings.len(), 1, "{:?}", doc.warnings);
    assert!(
        doc.warnings[0]
            .message
            .contains("0 MB of the disk is free, and history stops at"),
        "{:?}",
        doc.warnings
    );

    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let stopped = format!("http://reader:hunter2@127.0.0.1:{port}/bigbrotr");
    let doc = check("4 months", (&stopped, live.1));
    let shown = text(&doc, true);
    assert!(
        shown.contains("the first month kept is not known here"),
        "{shown}"
    );
    assert!(shown.contains("the record is not read: "), "{shown}");
    assert!(
        !shown.contains("hunter2") && !doc_json(&doc).contains("hunter2"),
        "{shown}"
    );
    assert_eq!(doc.exit(), 0);

    let announced = runtime.block_on(async {
        let rows = db
            .postgres()
            .query("SELECT 1 FROM job WHERE name = 'keep'", &[]);
        rows.await.unwrap().len()
    });
    assert_eq!(announced, 0);
}

/// Property: a `memory` above the RAM of the machine is a warning with both values, at it and below it there is none;
/// neither the free part of the RAM nor the limit of the container of this command counts; without `/proc/meminfo`
/// there is a note. Source of truth: docs/spec/config.md#detection; the files of the machine are written by hand.
#[test]
fn memory_above_ram() {
    // 20,000,000,000 B = 19,531,250 kB.
    let cases = [
        ("total", machine("total", 19_531_250, None), Some("20.0 GB")),
        (
            "limit",
            machine("limit", 19_531_250, Some("300000000")),
            Some("20.0 GB"),
        ),
        (
            "no-limit",
            machine("no-limit", 19_531_250, Some("max")),
            Some("20.0 GB"),
        ),
        ("none", dir().join("machine-none"), None),
    ];
    for (name, root, says) in &cases {
        let of = |memory: &str| {
            let path = file(
                &format!("memory-{name}"),
                &format!(
                    "[collect]\nrelays = \"discovered\"\n[resources]\nmemory = \"{memory}\"\n"
                ),
            );
            let (code, json) = run(
                &path,
                &["--strict"],
                true,
                &Host {
                    root: Some(root),
                    ..PLAIN
                },
            );
            (code, serde_json::from_str::<Value>(&json).unwrap())
        };
        let (code, doc) = of("20GB");
        assert_eq!(
            (code, &doc["warnings"]),
            (0, &serde_json::json!([])),
            "{name}"
        );
        let (code, doc) = of("21GB");
        let Some(available) = says else {
            assert_eq!(code, 0);
            assert!(
                doc["notes"]
                    .to_string()
                    .contains("/proc/meminfo cannot be read"),
                "{doc}"
            );
            continue;
        };
        assert_eq!(code, 3, "{name}: {doc}");
        let warning = &doc["warnings"][0];
        assert_eq!(
            (&warning["rule"], &warning["line"]),
            (&"machine-memory".into(), &4.into())
        );
        let message = warning["message"].as_str().unwrap();
        assert!(
            message.contains("\"21GB\"") && message.contains(available),
            "{message}"
        );
    }
}

/// Property: the default file, a file with 200 relays and each example file print at most 80 columns, a list as its
/// count and its first three items, and `--json` and a pipe hold every relay; so do a relay URL and a file name that
/// are longer than their columns, whose line number stays, and a refused URL and a missing path that are longer than a
/// line, whole on the lines that hold them. Source of truth: rule 1 of docs/spec/cli.md#first-screen
/// and the files of docs/spec/config.md#examples, read from the spec text without the lines of later releases.
#[test]
fn text_fits_80_columns() {
    let spec = spec("config.md");
    for anchor in [
        "examples",
        "example-default",
        "example-small-disk",
        "example-kinds",
        "example-shared",
        "example-relay",
    ] {
        let text: String = block(&spec, anchor, "```toml")
            .lines()
            .filter(|l| !l.starts_with("keep = ")) // from v0.4
            .map(|l| format!("{l}\n"))
            .collect();
        let (doc, shown) = on_terminal(&named(anchor, &text), &[]);
        assert!(doc.errors.is_empty(), "{anchor}: {shown}");
    }

    let many = relays_file("many", 200, "16GB", None);
    let (_, shown) = on_terminal(&many, &[]);
    let url = |i: usize| format!("wss://r{i}.example.com");
    let row = shown
        .split("\n[")
        .nth(1)
        .unwrap()
        .replace("\n                ", " ");
    for part in ["200 relays: ", &url(0), &url(1), &url(2), "… 197 more"] {
        assert!(row.contains(part), "{part}: {row}");
    }
    assert!(!row.contains(&url(3)), "{row}");
    let (_, doc) = check(&many, &[]);
    assert_eq!(value(&doc, "collect.relays").as_array().unwrap().len(), 200);
    let (_, pipe) = self::shown(&many, &[]);
    assert!((0..200).all(|i| pipe.contains(&url(i))), "{pipe}");

    let long = format!("wss://relay.example.com/{}", "a".repeat(200));
    let path = file(
        "a-file-name-that-is-longer-than-the-column-of-the-origins",
        &format!(
            "[collect]\nrelays = [\"{long}\"]\nsince = \"180 days\"\n[resources]\nmemory = \"6GB\"\n"
        ),
    );
    let (doc, shown) = on_terminal(&path, &[1]);
    assert!(doc.errors.is_empty(), "{shown}");
    let (_, shown) = on_terminal(&path, &[]);
    let since = shown.lines().find(|l| l.starts_with("  since")).unwrap();
    assert!(
        since.contains("180 days → from ") && since.ends_with(".toml:3"),
        "{since}"
    );

    // A finding is cut nowhere: the pieces of a word that is wider than a line are the word.
    let refused = format!(
        "https://{}example.com",
        format!("{}.", "a".repeat(44)).repeat(4)
    );
    let wide = named(
        "wide",
        &format!("[collect]\nrelays = [\"{refused}\"]\n[resources]\nmemory = \"6GB\"\n"),
    );
    let missing = PathBuf::from(format!("/nonexistent/{}/bigbrotr.toml", "b".repeat(148)));
    for (path, word) in [
        (&wide, refused.as_str()),
        (&missing, missing.to_str().unwrap()),
    ] {
        let (doc, tty) = on_terminal(path, &[]);
        assert_eq!(doc.exit(), 2);
        assert!(tty.replace("\n  ", "").contains(word), "{tty}");
        let (_, pipe) = self::shown(path, &[]);
        let error = pipe.lines().find(|l| l.starts_with("error: ")).unwrap();
        assert!(error.contains(word), "{pipe}");
    }
}

/// Property: a name in any script that fits its column stands on one line, a longer one breaks between its words, and the
/// origin starts at its own column. Source of truth: rule 1 of docs/spec/cli.md#first-screen; the columns are counted by
/// hand: a value has 40, two spaces come before the origin, a character of a wide script and a wide picture
/// have two.
#[test]
fn names_in_any_script_break_between_words() {
    let ideographs = "観".repeat(20);
    for (name, columns, lines) in [
        ("Обсерватория Nostr", 18, vec!["Обсерватория Nostr"]),
        (
            "Nœud d'observation Nostr de Genève",
            34,
            vec!["Nœud d'observation Nostr de Genève"],
        ),
        ("日本のノストル観測所", 20, vec!["日本のノストル観測所"]),
        ("⚡ Nostr ☕", 11, vec!["⚡ Nostr ☕"]),
        (
            "Независимая обсерватория ретрансляторов Nostr",
            39,
            vec!["Независимая обсерватория ретрансляторов", "Nostr"],
        ),
        (&"観".repeat(41), 40, vec![&ideographs, &ideographs, "観"]),
    ] {
        let path = named(
            "script",
            &format!(
                "[collect]\nrelays = [\"wss://relay.example.com\"]\n[identity]\nname = \"{name}\"\n\
                 [resources]\nmemory = \"6GB\"\n"
            ),
        );
        let (_, shown) = on_terminal(&path, &[]);
        let mut rows = shown
            .lines()
            .skip_while(|line| !line.starts_with("  name  "));
        let gap = " ".repeat(42 - columns);
        assert_eq!(
            rows.next().unwrap(),
            format!("  name          {}{gap}bigbrotr.toml:4", lines[0])
        );
        for line in &lines[1..] {
            assert_eq!(rows.next(), Some(&*format!("{:16}{line}", "")), "{shown}");
        }
    }
}

/// A file with five errors.
const REFUSED: &str = "[collect]\nrelays = [\"wss://relay.example.com\", \"wss://user:pw@relay.example.com\"]\nrelay = 1\n\
                       since = \"7 weeks\"\n[resources]\nmemory = \"32G\"\nbandwidth = 60\n";

/// Property: a refused file prints the count of its findings and them, and nothing that the file would have decided,
/// exit 2. Source of truth: docs/spec/config.md#errors, and the lines and columns of the file written here.
#[test]
fn refused_file_prints_only_errors() {
    let path = named("refused", REFUSED);
    let (doc, tty) = on_terminal(&path, &[]);
    assert_eq!(doc.exit(), 2);
    let (_, pipe) = shown(&path, &[]);
    for (text, head, file) in [
        (&tty, "", "bigbrotr.toml".to_owned()),
        (&pipe, "answer\t", path.display().to_string()),
    ] {
        let (count, findings) = text.split_at(text.find("error: ").unwrap());
        assert_eq!(
            count.trim_end().replace('\n', " "),
            format!(
                "{head}5 errors, 0 warnings in {file}. Checks across keys did not run. Nothing was started."
            )
        );
        let places: Vec<&str> = findings
            .lines()
            .filter(|l| !l.starts_with(' '))
            .map(|l| {
                l.strip_prefix("error: ")
                    .map_or(l, |l| l.split(": ").next().unwrap())
            })
            .collect();
        let want = ["2:38", "3:1", "4:9", "6:10", "7:13"].map(|at| format!("{file}:{at}"));
        assert_eq!(places, want, "{text}");
        assert!(!text.contains("user") && !text.contains("pw@"), "{text}");
    }
    assert!(!doc_json(&doc).contains("pw@"));

    // An error of the checks across keys: phase two ran, so the count does not say that it did not.
    let small = named(
        "refused-share",
        "[resources]\nmemory = \"6GB\"\nconnections = 3000\n",
    );
    let (_, tty) = on_terminal(&small, &[]);
    assert!(
        tty.starts_with(
            "1 error, 0 warnings in bigbrotr.toml. Nothing was started.\n\
             error: bigbrotr.toml:3:15: connections = 3000 needs"
        ),
        "{tty}"
    );

    // A secret file that breaks a file rule beside a valid file: the checks ran. Beside an error of a key they did not.
    use std::os::unix::fs::PermissionsExt;
    let open = file("refused-secret", "https://example.com/hook\n");
    std::fs::set_permissions(&open, PermissionsExt::from_mode(0o644)).unwrap();
    let env: &[(&str, &Path)] = &[("BIGBROTR_NOTIFY_URL_FILE", &open)];
    let valid = "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = ";
    for (case, memory, count) in [
        ("valid", "\"6GB\"", "1 error, 0 warnings"),
        ("type", "6", "2 errors, 0 warnings"),
    ] {
        let path = named(
            &format!("refused-secret-{case}"),
            &format!("{valid}{memory}\n"),
        );
        let (code, text) = run(&path, &[], false, &Host { env, ..PLAIN });
        let skipped = if case == "valid" {
            ""
        } else {
            " Checks across keys did not run."
        };
        let first = format!(
            "answer\t{count} in {}.{skipped} Nothing was started.",
            path.display()
        );
        assert_eq!(
            (code, text.lines().next()),
            (2, Some(first.as_str())),
            "{text}"
        );
    }
}

fn doc_json(doc: &ConfigCheckDoc) -> String {
    serde_json::to_string(doc).unwrap()
}

/// Property: a path with no file is one error, exit 2, with the two ways to name a file and no count, on a terminal and
/// in a pipe, also when a secret file is broken; a folder at the path is an error that says why it cannot be read.
/// Source of truth: docs/spec/config.md#config-check.
#[test]
fn missing_file_is_one_error() {
    let want = "error: no configuration file at /etc/bigbrotr/bigbrotr.toml\n  \
                in an install folder: ./bigbrotr config check\n  \
                another file:         bigbrotr config check <FILE>\n";
    let missing = Path::new("/etc/bigbrotr/bigbrotr.toml");
    assert!(!missing.exists(), "this host has an installation");
    let (doc, tty) = on_terminal(missing, &[]);
    assert_eq!((doc.exit(), doc.errors.len()), (2, 1));
    assert_eq!(tty, want);
    let env: &[(&str, &Path)] = &[("BIGBROTR_NOTIFY_URL_FILE", Path::new("/dev/null"))];
    let (code, pipe) = run(missing, &[], false, &Host { env, ..PLAIN });
    assert_eq!((code, pipe.as_str()), (2, want));

    let folder = named("folder", "").parent().unwrap().to_owned();
    let (code, doc) = check(&folder, &[]);
    assert_eq!(code, 2);
    assert_eq!(doc["errors"][0]["rule"], "file");
    let message = doc["errors"][0]["message"].as_str().unwrap();
    assert!(message.starts_with("cannot read "), "{message}");
}

/// Property: a size, a rate, a duration and a percent print as the file writes them, on a terminal and in a pipe, a
/// limit of 0 as `no limit`, and an estimate with two digits. Source of truth: the values written here and
/// docs/spec/cli.md#first-screen ("in the unit that the configuration file writes for it", `about 2.2 TB`): one listed
/// relay outside the seed list takes the rate of its first line, 0.178 of 3.0 M events a day, and 2,500 B a copy over
/// 30.4 days are 41 GB (docs/spec/deploy.md#sizing).
#[test]
fn values_print_as_written() {
    let path = named(
        "as-written",
        "[collect]\nrelays = [\"wss://outside.example.org\"]\nmax_event_size = \"512KiB\"\nsince = \"none\"\n\
         [resources]\nmemory = \"6GB\"\nbandwidth = \"5MB/s\"\ntransfer_per_month = \"10TB\"\n\
         disk_free_min = \"15%\"\nconnections = 30\n",
    );
    let (doc, tty) = on_terminal(&path, &[]);
    assert!(doc.errors.is_empty(), "{tty}");
    let (_, pipe) = shown(&path, &[]);
    for (key, written, line) in [
        ("collect.max_event_size", "512KiB", 3),
        ("collect.since", "none", 4),
        ("resources.memory", "6GB", 6),
        ("resources.bandwidth", "5MB/s", 7),
        ("resources.transfer_per_month", "10TB", 8),
        ("resources.disk_free_min", "15%", 9),
    ] {
        let row = format!("{key}\t{written}\tbigbrotr.toml:{line}");
        assert!(pipe.lines().any(|l| l == row), "{row}: {pipe}");
        let value = format!("{:16}{written:42}bigbrotr.toml:{line}", "");
        let on_key = tty.lines().any(|l| l.get(16..) == value.get(16..));
        assert!(on_key, "{key}: {tty}");
    }
    assert!(
        tty.contains("  connections   2 → 1 live + 1 history "),
        "{tty}"
    );
    let live = "traffic     live about 41 GB a month (estimate)\n";
    assert!(tty.contains(live), "{tty}");
    assert!(
        tty.contains("history at most 5MB/s, in what live leaves of 10TB a month"),
        "{tty}"
    );
    let unlimited = named(
        "unlimited",
        "[collect]\nrelays = [\"wss://outside.example.org\"]\n[resources]\nmemory = \"6GB\"\nbandwidth = \"0\"\n",
    );
    let (_, tty) = on_terminal(&unlimited, &[]);
    assert!(
        tty.contains("  bandwidth     no limit                                  bigbrotr.toml:5\n"),
        "{tty}"
    );
}

/// Property: `--kinds 1,4,20001` explains each kind of the list and prints no value; `--kind 1` is a usage error.
/// Source of truth: the defaults of docs/spec/config.md#kinds, by hand, on the default file.
#[test]
fn kinds_flag() {
    let path = named("kinds-flag", &default_file());
    let (_, text) = shown(&path, &["--kinds", "1,4,20001"]);
    for row in [
        "\n1\tfull\tdefault = \"full\"\tdefault\tregular\n",
        "\n4\tlean\tencrypted = \"lean\"\tdefault\tregular\n",
        "\n20001\tskip\tephemeral: skip unless named\tdefault\tephemeral\n",
    ] {
        assert!(text.contains(row), "{row}: {text}");
    }
    assert!(!text.contains("collect.networks"), "{text}");
    let (code, doc) = check(&path, &["--kinds", "1,4,20001"]);
    assert_eq!((code, doc["kinds"].as_array().unwrap().len()), (0, 3));
    let (code, usage) = run(&path, &["--kind", "1"], false, &PLAIN);
    assert_eq!(code, 2);
    assert!(usage.contains("--kinds"), "{usage}");
}

/// Property: the `setup` line names only the open gaps and the page that closes them, and is not there when all are
/// closed; `relays_see` is the
/// `User-Agent` of net with no operator contact; the default file passes `--strict` (exit 0), and with `provenance =
/// "off"` it exits 3; with a seed the default `memory` is too small for every relay live: the check says that the ranking
/// takes 2/16 of it, and names the memory that is enough. Source of truth: docs/spec/config.md#setup-gaps and
/// #config-check (`--strict`), the default file of #example-default, `bigbrotr_net::USER_AGENT`.
#[test]
fn setup_line_names_the_page() {
    let file_text = default_file();
    let path = named("setup-gaps", &file_text);
    let (code, doc) = check(&path, &["--strict"]);
    assert_eq!(code, 0, "{doc}");
    assert_eq!(
        doc["setup"],
        serde_json::json!([
            "backup none",
            "notify off",
            "heartbeat off",
            "ranking off: set [rank] seeds, for example your own key"
        ])
    );
    assert_eq!(
        doc["relays_see"],
        format!("{}, no operator contact", bigbrotr_net::USER_AGENT)
    );

    // Seeds, a backup target and notify_url set: only the heartbeat is named; all four set: no setup line.
    let seed = "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d";
    let seeds = file_text.replace("# seeds = []", &format!("seeds = [\"{seed}\"]"));
    let seeds = seeds.replace("memory = \"7GB\"", "memory = \"6GB\"");
    // The ranking takes 2/16 of `memory`, so the file with a seed gets the memory that the check names for it.
    let (code, doc) = check(&named("setup-short", &seeds), &["--strict"]);
    let warning = doc["warnings"][0]["message"].as_str().unwrap();
    // 6 GB × 2 / 16
    for part in [
        "memory 6.00 GB (0.75 GB of it for the ranking) holds",
        "write memory = \"8GB\" for every relay live, or list fewer relays, or set no [rank] seeds",
    ] {
        assert!(warning.contains(part), "{part}: {warning}");
    }
    assert_eq!((code, &doc["warnings"][1]), (3, &Value::Null));
    let seeds = seeds.replace("\"6GB\"", "\"8GB\"");
    let path = named("setup-seeds", &seeds);
    let secret = dir().join("config-named/notify_url");
    std::fs::write(&secret, "https://hooks.example.com/secret-path\n").unwrap();
    // The file rules of docs/spec/security.md#secrets: mode 0600.
    std::fs::set_permissions(&secret, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let run = |heartbeat: bool| {
        let backup = Path::new("file:///backup");
        let mut env = vec![
            ("BIGBROTR_BACKUP_URL", backup),
            ("BIGBROTR_NOTIFY_URL_FILE", secret.as_path()),
        ];
        if heartbeat {
            env.push(("BIGBROTR_HEARTBEAT_URL_FILE", secret.as_path()));
        }
        let host = Host { env: &env, ..PLAIN };
        let (code, json) = run(&path, &["--strict"], true, &host);
        assert_eq!(code, 0, "{json}");
        let (_, shown) = run(&path, &[], false, &host);
        let doc: Value = serde_json::from_str(&json).unwrap();
        (doc["setup"].clone(), shown)
    };
    let (setup, shown) = run(false);
    assert_eq!(setup, serde_json::json!(["heartbeat off"]));
    let line = shown.lines().find(|l| l.starts_with("setup")).unwrap();
    let version = env!("CARGO_PKG_VERSION").rsplit_once('.').unwrap().0;
    assert_eq!(
        line,
        format!("setup\theartbeat off · how: https://bigbrotr.com/docs/{version}/setup")
    );
    let alerts = |shown: &str| {
        let line = shown.lines().find_map(|l| l.strip_prefix("alerts\t"));
        line.map(str::to_owned)
    };
    assert_eq!(alerts(&shown).as_deref(), Some("notify on · heartbeat off"));
    assert!(!shown.contains("secret-path"), "{shown}");
    let (setup, shown) = run(true);
    assert_eq!(setup, serde_json::json!([]));
    assert!(!shown.lines().any(|l| l.starts_with("setup")), "{shown}");
    assert_eq!(alerts(&shown).as_deref(), Some("notify on · heartbeat on"));
    assert!(!shown.contains("secret-path"), "{shown}");

    // provenance = "off": a warning, so --strict exits 3.
    let off = named(
        "provenance-off",
        &file_text.replace("# provenance = \"all\"", "provenance = \"off\""),
    );
    let (code, doc) = check(&off, &["--strict"]);
    assert_eq!(code, 3, "{doc}");
    assert_eq!(doc["warnings"][0]["rule"], "provenance");
    let (code, _) = check(&off, &[]);
    assert_eq!(code, 0);
}

/// Property: each v0.3 error row of the error table exits 2 with the file, the line, the key and one fix, and an
/// `[alerts]` table with a URL never prints the URL. Source of truth: the rows of docs/spec/config.md#errors that a
/// v0.3 binary reads (the `.env` and bind source rows: tests/deploy/config_env.rs; later keys: one row each), one
/// file per row written here, the line counted in its text.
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
            "`marked` in [collect]; remove it",
            collect("marked = \"meta\"\n"),
            "unknown-key",
            3,
            "marked",
        ),
        (
            "write it in [census]",
            collect("write_probe = true\n"),
            "unknown-key",
            3,
            "write_probe",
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
            "unknown duration",
            collect("since = \"7 weeks\"\n"),
            "time-window",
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
            "below the smallest memory",
            format!("[collect]\n{relays}[resources]\nmemory = \"2GB\"\n"),
            "smallest-memory",
            4,
            "resources.memory",
        ),
        (
            "connections",
            format!("[collect]\n{relays}{res}connections = 3000\n"),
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
            6,
            "alerts.notify_url",
        ),
        (
            "alert target of another name",
            format!(
                "[collect]\n{relays}{res}[alerts]\nurl = \"https://hooks.example.com/secret-path\"\n"
            ),
            "alert-target",
            6,
            "alerts.url",
        ),
        (
            "alert target as the name of a key",
            format!(
                "[collect]\n{relays}{res}[alerts]\n\"https://hooks.example.com/secret-path\" = \"all\"\n"
            ),
            "alert-target",
            6,
            "alerts.…",
        ),
        (
            "alerts as a line",
            format!("alerts = \"https://hooks.example.com/secret-path\"\n[collect]\n{relays}{res}"),
            "alert-target",
            1,
            "alerts",
        ),
        (
            "alert target as the word of notify",
            format!(
                "[collect]\n{relays}{res}[alerts]\nnotify = \"https://hooks.example.com/secret-path\"\n"
            ),
            "type",
            6,
            "alerts.notify",
        ),
        (
            "own relay",
            format!("[collect]\n{relays}{res}[serve]\nurl = \"wss://127.0.0.1/relay\"\n"),
            "url-rules",
            6,
            "serve.url",
        ),
    ];
    let fixes = ["write", "remove", "split", "did you mean", "keep", "list"];
    for (name, text, rule, line, key) in cases {
        let path = named(&name.replace(' ', "-"), &text);
        let (code, doc) = check(&path, &[]);
        assert_eq!(code, 2, "{name}: {doc}");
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
        let (_, shown) = shown(&path, &[]);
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

/// Property: each file that stores an event and has kind 5 or 62 below `full` gets one warning, which names the rule that
/// decides, what is lost at that level and the lines that end it; a file with both at `full`, or with no event, gets
/// none. Source of truth: docs/spec/config.md#filters, by hand.
#[test]
fn requests_below_full_warn() {
    const BOTH: &str = "deletion and vanish requests (kinds 5 and 62)";
    const ADD: &str = "add \"5\" = \"full\" and \"62\" = \"full\"";
    const LIVE: &str = "deleted and vanished events show as live";
    const PROOF: &str = "a request without its content proves nothing in another installation";
    let whole = "\"5\" = \"full\"\n\"62\" = \"full\"\n";
    let both = |rule: &str, why: &str| {
        Some(format!(
            "{rule} does not keep the {BOTH} whole: {why}; {ADD}"
        ))
    };
    let lean = "default = \"lean\"";
    for (n, (default, kinds, says)) in [
        (lean, String::new(), both(lean, PROOF)),
        (lean, whole.to_owned(), None),
        (
            lean,
            "\"5\" = \"full\"\n".to_owned(),
            Some(format!(
                "{lean} does not keep the vanish requests (kind 62) whole: {PROOF}; add \"62\" = \"full\""
            )),
        ),
        (
            "default = \"full\"",
            "\"5\" = \"meta\"\n\"62\" = \"lean\"\n".to_owned(),
            both("\"5\" = \"meta\"", LIVE),
        ),
        ("default = \"meta\"", String::new(), both("default = \"meta\"", LIVE)),
        (
            "default = \"skip\"",
            "encrypted = \"skip\"\n\"1\" = \"full\"\n".to_owned(),
            both("default = \"skip\"", LIVE),
        ),
        ("default = \"skip\"", "encrypted = \"skip\"\n".to_owned(), None),
    ]
    .into_iter()
    .enumerate()
    {
        let file = named(
            &format!("requests-{n}"),
            &format!(
                "[collect]\nrelays = [\"wss://relay.example.com\"]\n{default}\n[collect.kinds]\n{kinds}[resources]\nmemory = \"6GB\"\n"
            ),
        );
        let (_, doc) = check(&file, &[]);
        let warnings = doc["warnings"].as_array().unwrap().iter();
        let found: Vec<&str> = warnings
            .filter(|w| w["rule"] == "deletions")
            .map(|w| w["message"].as_str().unwrap())
            .collect();
        assert_eq!(found, Vec::from_iter(says.as_deref()), "{default} {kinds}");
    }
}

/// Property: a kind list without kinds 5 and 62 warns and proposes `full`, a `skip` inside an
/// open default warns and proposes `meta`, the filters list the kept kinds with at most 64 of them, whatever the
/// default is, and with `encrypted` below `full` the note says that encrypted content is not stored, in `--json` and in
/// the text, with no mark on the `encrypted` row. Source of truth: the bullets and the example warning of
/// docs/spec/config.md#filters, and the note of #config-check.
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
    let (code, doc) = check(&list, &[]);
    assert_eq!(code, 0, "{doc}");
    let w = &doc["warnings"][0];
    assert_eq!(w["rule"], "deletions");
    assert_eq!(w["line"], 3);
    let message = w["message"].as_str().unwrap();
    assert!(
        message.starts_with("default = \"skip\" does not keep the deletion"),
        "{message}"
    );
    assert!(
        message.ends_with("add \"5\" = \"full\" and \"62\" = \"full\""),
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
    let note =
        "encrypted content is not stored; to keep it: encrypted = \"full\" in [collect.kinds]";
    assert_eq!(doc["notes"], serde_json::json!([note]), "{doc}");
    assert!(
        row(&doc, "collect.kinds.encrypted")["not_applied"].is_null(),
        "{doc}"
    );
    let (_, text) = shown(&list, &[]);
    assert!(text.contains(note), "{text}");
    // The two lines that `init --kinds` writes end the warning.
    let honest = file(
        "kind-list-honest",
        "default = \"skip\"\n",
        "encrypted = \"skip\"\n\"0\" = \"full\"\n\"5\" = \"full\"\n\"62\" = \"full\"\n",
    );
    let (code, doc) = check(&honest, &["--strict"]);
    assert_eq!(code, 0, "{doc}");

    let open = file(
        "open-skip",
        "",
        "encrypted = \"full\"\n\"30078\" = \"skip\"\n",
    );
    let (code, doc) = check(&open, &[]);
    assert_eq!(code, 0, "{doc}");
    let w = &doc["warnings"][0];
    assert_eq!(w["rule"], "skip-refetch");
    assert_eq!(w["line"], 5);
    assert!(
        w["message"].as_str().unwrap().contains("consider \"meta\""),
        "{w}"
    );
    assert!(doc["filters"]["live_kinds"].is_null());
    assert_eq!(doc["filters"]["live_known"], true, "{doc}");
    assert_eq!(doc["notes"], serde_json::json!([]));

    // More than 64 kept kinds under `default = "skip"`: the filter asks for all kinds.
    let wide = file("wide", "default = \"skip\"\n", "\"1000-1064\" = \"meta\"\n");
    let (code, doc) = check(&wide, &[]);
    assert_eq!(code, 0, "{doc}");
    assert!(doc["filters"]["live_kinds"].is_null(), "{doc}");
    assert_eq!(doc["filters"]["live_known"], false, "{doc}");

    // An open default whose rules skip all but one stored and one ephemeral kind lists them, as the actor does.
    let narrow = file(
        "open-narrow",
        "",
        "encrypted = \"skip\"\n\"0-65535\" = \"skip\"\n\"1\" = \"full\"\n\"20001\" = \"full\"\n",
    );
    let (code, doc) = check(&narrow, &[]);
    assert_eq!(code, 0, "{doc}");
    assert_eq!(doc["filters"]["live_kinds"], serde_json::json!([1, 20001]));
    assert_eq!(doc["filters"]["history_kinds"], serde_json::json!([1]));

    // 64 stored kinds and an ephemeral one: live asks for all kinds, history lists the 64.
    let bound = file(
        "bound",
        "default = \"skip\"\n",
        "encrypted = \"skip\"\n\"1000-1063\" = \"meta\"\n\"20001\" = \"full\"\n",
    );
    let (code, doc) = check(&bound, &[]);
    assert_eq!(code, 0, "{doc}");
    assert!(doc["filters"]["live_kinds"].is_null(), "{doc}");
    let kinds: Vec<u16> = (1000..=1063).collect();
    assert_eq!(doc["filters"]["history_kinds"], serde_json::json!(kinds));

    // Only ephemeral kinds kept: relays do not keep them, so history sends no request, and the text never shows
    // `kinds []`, which a relay can read as all kinds.
    let ephemeral = file(
        "only-ephemeral",
        "default = \"skip\"\n",
        "encrypted = \"skip\"\n\"20001\" = \"full\"\n",
    );
    let (code, doc) = check(&ephemeral, &[]);
    assert_eq!(code, 0, "{doc}");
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
    let bad = dir().join("bad-seeds.txt");
    std::fs::write(&bad, "# date: 2027-01-20\nwss://a.example.com\n").unwrap();
    for (list, part) in [
        (PathBuf::from("/nonexistent/seeds.txt"), "cannot read"),
        (bad, "line 2"),
    ] {
        let host = Host {
            list: Some(&list),
            ..PLAIN
        };
        let (code, json) = run(&path, &[], true, &host);
        assert_eq!(code, 2);
        let doc: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(doc["errors"][0]["rule"], "seeds");
        assert!(
            doc["errors"][0]["message"].as_str().unwrap().contains(part),
            "{doc}"
        );
    }
    for rate in [3_000_000_u64, 10_000_000] {
        let (_, json) = run(&path, &[], true, &Host { rate, ..PLAIN });
        let doc: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(doc["estimate"]["events_per_day"], rate, "{doc}");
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
        let (code, doc) = check(&path, &[]);
        assert_eq!(code, 2, "{name}: {doc}");
        assert!(
            doc["errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["rule"] == "alert-target" && e["key"] == key),
            "{name}: {doc}"
        );
        let (code, shown) = shown(&path, &[]);
        assert_eq!(code, 2, "{name}");
        for s in [doc.to_string(), shown] {
            assert!(
                !s.contains("SECRET1") && !s.contains("hooks.example.com"),
                "{name}: {s}"
            );
        }
    }
}

/// Property: `--kinds` gives one line per kind asked, in the order asked and a kind asked twice twice, at each end of 0
/// to 65535 and of the ephemeral range, with the level of the most specific rule; a kind past 65535 is a usage error
/// (exit 2); a rule written twice is refused by the TOML reader (exit 2); the same path rewritten between two checks
/// gives the level of the file at each check. Source of truth: the rules of each file by hand and the precedence of
/// docs/spec/config.md#kinds (a number, the narrowest range, the encrypted group, a class, the ephemeral rule,
/// `default`).
#[test]
fn kind_lines_at_the_edges() {
    let head = "[resources]\nmemory = \"6GB\"\n[collect]\nrelays = [\"wss://relay.example.com\"]\n\
                default = \"meta\"\n[collect.kinds]\n";
    let path = named(
        "kind-edges",
        &format!(
            "{head}\"19000-21000\" = \"skip\"\n\"29999-30000\" = \"full\"\n\"13\" = \"lean\"\n"
        ),
    );
    // 4 by the encrypted group at its default `lean`, 13 by its number, 24133 by the ephemeral rule.
    let asked: [(u16, &str); 9] = [
        (0, "meta"),
        (65535, "meta"),
        (19999, "skip"),
        (20000, "skip"),
        (24133, "skip"),
        (29999, "full"),
        (4, "lean"),
        (13, "lean"),
        (0, "meta"),
    ];
    let list: Vec<String> = asked.iter().map(|(k, _)| k.to_string()).collect();
    let (code, doc) = check(&path, &["--kinds", &list.join(",")]);
    assert_eq!(code, 0, "{doc}");
    let got: Vec<(u64, &str)> = doc["kinds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| (k["kind"].as_u64().unwrap(), k["level"].as_str().unwrap()))
        .collect();
    let want: Vec<(u64, &str)> = asked.iter().map(|&(k, l)| (u64::from(k), l)).collect();
    assert_eq!(got, want, "{doc}");
    let (code, _) = run(&path, &["--kinds", "65536"], true, &PLAIN);
    assert_eq!(code, 2, "a kind past 65535");

    let twice = named(
        "kind-twice",
        &format!("{head}\"24133\" = \"full\"\n\"24133\" = \"meta\"\n"),
    );
    let (code, doc) = check(&twice, &[]);
    assert_eq!(code, 2, "{doc}");
    assert_eq!(doc["errors"][0]["rule"], "toml", "{doc}");

    for (rules, level) in [
        ("\"30000\" = \"lean\"\n", "lean"),
        ("\"30000\" = \"skip\"\n", "skip"),
        ("", "meta"),
    ] {
        std::fs::write(&path, format!("{head}{rules}")).unwrap();
        let (code, doc) = check(&path, &["--kinds", "30000"]);
        assert_eq!(code, 0, "{rules}: {doc}");
        assert_eq!(doc["kinds"][0]["level"], level, "{rules}: {doc}");
    }
}

/// The block `exposed` of a text on a terminal.
fn exposed(text: &str) -> String {
    let block = text.lines().skip_while(|l| *l != "exposed");
    let rest = |(i, l): &(usize, &str)| *i == 0 || l.starts_with(' ');
    block
        .enumerate()
        .take_while(rest)
        .map(|(_, l)| format!("{l}\n"))
        .collect()
}

/// The file `name` with the table `[serve]` of these lines.
fn serving(name: &str, serve: &str) -> PathBuf {
    let text = format!(
        "[collect]\nrelays = \"discovered\"\n\n[serve]\n{serve}\n\n[resources]\nmemory = \"11GB\"\n"
    );
    named(&format!("exposed-{name}"), &text)
}

const PUBLIC: &str = "access = \"public\"";

/// Property: in `private` mode the block says that nobody reads without a token, names no limit of an anonymous reader,
/// and has a line of what goes out only when something does. Source of truth: docs/spec/config.md#config-check.
#[test]
fn exposed_block_private() {
    let (doc, text) = on_terminal(&named("exposed-default", &default_file()), &[]);
    let only = "exposed\n  pages, api    with a token only\n  relay         with a token only\n                no url in \
                [serve]: a Nostr client cannot log in with its key, so\n                no key of the tokens file opens \
                the relay, and nobody gets\n                direct messages and private app data (kinds 4, 78, 1059, 30078)\n";
    assert!(exposed(&text).starts_with(only), "{text}");
    let json = serde_json::to_value(&doc).unwrap();
    assert_eq!(json["exposed"]["access"], "private");
    assert_eq!(json["exposed"]["anonymous"], Value::Null);
    assert_eq!(json["exposed"]["proxy"], Value::Null);

    let (mut doc, _) = on_terminal(&serving("api", "surfaces = [\"api\"]"), &[]);
    let api = "exposed\n  api           with a token only\n";
    assert_eq!(exposed(&self::text(&doc, true)), api);
    for (nip66, nip85, says) in [
        (true, false, "NIP-66 on"),
        (false, true, "NIP-85 on"),
        (true, true, "NIP-66 on · NIP-85 on"),
    ] {
        let block = doc.exposed.as_mut().unwrap();
        (block.publishes_nip66, block.publishes_nip85) = (nip66, nip85);
        let says = format!("{api}  published     {says}\n");
        assert_eq!(exposed(&self::text(&doc, true)), says);
    }
    let pipe = self::text(&doc, false);
    assert!(
        pipe.contains("\nexposed\tapi\twith a token only\n"),
        "{pipe}"
    );
}

/// Property: the file of the example prints its block, line by line, with no warning, also under `--strict`; what
/// stands in front is named as it is, with `!` when nothing gives HTTPS; one surface is named alone. Source of truth: the
/// second example of docs/spec/config.md#config-check, read from the spec text.
#[test]
fn exposed_block_public() {
    let spec = spec("config.md");
    let part = spec
        .split("Example, the change to public mode")
        .nth(1)
        .unwrap();
    let example = part.split("```").nth(1).unwrap();
    let url = "url = \"wss://observatory.example.org/relay\"";
    let path = serving("public", &format!("{PUBLIC}\n{url}"));
    let (code, doc) = check(&path, &["--strict"]);
    assert_eq!(
        (code, &doc["warnings"]),
        (0, &serde_json::json!([])),
        "{doc}"
    );

    let (mut doc, _) = on_terminal(&path, &[]);
    let mut with = |profile, domain, trusted_proxies| {
        let proxy = crate::config::exposed::ProxyPlan {
            profile,
            domain,
            trusted_proxies,
        };
        doc.exposed.as_mut().unwrap().proxy = Some(proxy);
        let text = text(&doc, true);
        assert!(text.lines().all(|l| l.chars().count() <= 80), "{text}");
        exposed(&text)
    };
    assert_eq!(with(true, true, 0), exposed(example));
    let last = |block: String| block.lines().last().unwrap().to_owned();
    for (block, says) in [
        (with(false, false, 0), "  proxy         ! none, so no HTTPS"),
        (
            with(true, false, 0),
            "  proxy         ! COMPOSE_PROFILES holds proxy · BIGBROTR_DOMAIN is empty",
        ),
        (with(false, false, 2), "  proxy         ✓ your own"),
    ] {
        assert!(last(block.clone()).starts_with(says), "{block}");
    }

    let api = serving("public-api", &format!("{PUBLIC}\nsurfaces = [\"api\"]"));
    let block = exposed(&on_terminal(&api, &[]).1);
    assert!(
        block.starts_with("exposed\n  api           to anyone, read-only"),
        "{block}"
    );
    assert!(!block.contains("pages"), "{block}");
    let off = "  relay         off: \"relay\" is not in [serve] surfaces\n";
    assert!(block.contains(off), "{block}");

    // The relay alone, with no url that names it.
    let relay = serving("public-relay", &format!("{PUBLIC}\nsurfaces = [\"relay\"]"));
    let (doc, text) = on_terminal(&relay, &[]);
    let rules: Vec<&str> = doc.warnings.iter().map(|w| w.rule.as_str()).collect();
    assert_eq!(rules, ["relay-url"]);
    assert!(
        exposed(&text).starts_with("exposed\n  one request "),
        "{text}"
    );
    let none = "nobody gets direct messages and private app data (kinds 4, 78, 1059, 30078)";
    let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(words(exposed(&text).as_str()).contains(none), "{text}");
    let message = &doc.warnings[0].message;
    assert!(
        message.contains(none) && message.contains("cannot log in with its key"),
        "{message}"
    );

    // With one, a key opens the relay in private mode, and these events in both.
    let url = "url = \"wss://b.example.com/relay\"";
    let party = "only to their author and to the keys that they name, after a login with that key";
    for (case, access, who) in [
        ("public-url", PUBLIC, "to anyone, read-only:"),
        (
            "private-url",
            "",
            "with a token, or after a login with a key of the tokens file (NIP-42)",
        ),
    ] {
        let (_, text) = on_terminal(&serving(case, &format!("{access}\n{url}")), &[]);
        let block = words(&exposed(&text));
        assert!(block.contains(&format!("relay {who}")), "{block}");
        assert!(
            block.contains(party) && !block.contains("no url"),
            "{block}"
        );
    }
}

/// Property: each number of the block is the one that is enforced: the limits of one request and the requests at once
/// are those that ClickHouse holds for `reader_public`, the others those of the quotas of serve, whose window is a
/// minute; the paths behind a token are the ones that the router marks, all of them of the two resources that the text
/// names. Source of truth: the settings of `reader_public` on the engine, `Limits::START` and the marks of the router.
#[tokio::test]
async fn exposed_limits_are_those_of_serve() {
    use bigbrotr_core::doc::RouteAccess;
    use bigbrotr_serve::http::Limits;
    let (doc, _) = on_terminal(&serving("limits", PUBLIC), &[]);
    let block = doc.exposed.unwrap();
    let plan = block.anonymous.unwrap();

    let db = bigbrotr_store::testkit::TempDb::with_views().await;
    let sql = "SELECT toUInt64(getSetting('max_rows_to_read')), toUInt64(getSetting('max_execution_time')), \
               toUInt64(getSetting('max_memory_usage')), toUInt64(getSetting('max_concurrent_queries_for_user'))";
    let public = db.clickhouse_as(&db.reader_public().await);
    let held: (u64, u64, u64, u64) = public.query(sql).fetch_one().await.unwrap();
    let said = (
        plan.request_rows,
        plan.request_s,
        plan.request_memory_bytes,
        u64::try_from(plan.requests).unwrap(),
    );
    assert_eq!(said, held);

    let serve = Limits::START;
    assert_eq!(serve.window, std::time::Duration::from_secs(60));
    assert_eq!(
        (
            plan.address_rows_per_minute,
            plan.address_requests,
            plan.rows_per_minute,
            plan.waiting
        ),
        (
            serve.address_rows,
            serve.address_open,
            serve.anonymous_rows,
            serve.waiting
        )
    );

    let marks = bigbrotr_serve::marks(&bigbrotr_serve::settings::Surface::ALL);
    let ops = |mark: RouteAccess| mark == RouteAccess::Ops;
    let marked: Vec<String> = marks
        .into_iter()
        .filter(|m| ops(m.1))
        .map(|m| m.0)
        .collect();
    assert_eq!(block.needs_ops, marked);
    let named = [
        "/status",
        "/config",
        "/v1/status",
        "/v1/status/hours",
        "/v1/config",
    ];
    assert!(
        marked.iter().all(|path| named.contains(&path.as_str())),
        "{marked:?}"
    );
}

/// Property: with `access = "public"` the line `events` says that a marked event is served as it is stored and which
/// command takes its content out, in the text and in `--json`, as its schema has it. Source of truth: the
/// second example of docs/spec/config.md#config-check.
#[test]
fn public_says_marked() {
    let line = |block: &str| -> String {
        let lines = block.lines().skip_while(|l| !l.starts_with("  events "));
        let own = |(i, l): &(usize, &str)| *i == 0 || l.starts_with("   ");
        let words = lines
            .enumerate()
            .take_while(own)
            .flat_map(|(_, l)| l.split_whitespace());
        words.skip(1).collect::<Vec<_>>().join(" ")
    };
    let spec = spec("config.md");
    let part = spec
        .split("Example, the change to public mode")
        .nth(1)
        .unwrap();
    let path = serving("marked", PUBLIC);
    let says = line(&exposed(&on_terminal(&path, &[]).1));
    assert_eq!(says, line(&exposed(part.split("```").nth(1).unwrap())));
    let (_, json) = check(&path, &[]);
    assert_eq!(json["exposed"]["events"], Value::String(says));
    // The block has the keys of its schema and no other, and the field is a text or `null`.
    let schema = serde_json::to_value(schemars::schema_for!(ConfigCheckDoc)).unwrap();
    let schema = &schema["$defs"]["ExposedDoc"]["properties"];
    let keys = |value: &Value| {
        value
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(keys(&json["exposed"]), keys(schema));
    assert_eq!(
        schema["events"]["type"],
        serde_json::json!(["string", "null"])
    );
}

/// Property: in `private` mode the text has no line `events`, and its field is `null`. Source of truth: the box of the
/// line in docs/spec/config.md#config-check ("in `public` mode only").
#[test]
fn private_says_nothing() {
    let path = serving("private", "access = \"private\"");
    assert!(!on_terminal(&path, &[]).1.contains("deleted, vanished"));
    assert_eq!(check(&path, &[]).1["exposed"]["events"], Value::Null);
}
