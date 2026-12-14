//! The files of the dev Compose stack and the v0.1 tracer (docs/spec/deploy.md#services, docs/EXIT.md#v0.1): the
//! two relay lists agree, the configuration is valid, the memory limit of collect is its share, the healthcheck of
//! collect is the release form, the image toolchain is the pinned one. Each file is read as text here; the sources of
//! truth are the spec rules each test names.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::process::Command;

use bigbrotr_core::url::canonical;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &str) -> String {
    std::fs::read_to_string(root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The `[collect] relays` of config/tracer.toml.
fn tracer_toml_relays() -> Vec<String> {
    let table: toml::Table = read("config/tracer.toml").parse().unwrap();
    table["collect"]["relays"]
        .as_array()
        .expect("[collect] relays is a list")
        .iter()
        .map(|v| v.as_str().expect("a URL string").to_owned())
        .collect()
}

/// The URL lines of config/tracer-relays.txt, as the acceptance scripts count them (`^wss\?://`).
fn tracer_lines() -> Vec<String> {
    read("config/tracer-relays.txt")
        .lines()
        .filter(|l| l.starts_with("ws://") || l.starts_with("wss://"))
        .map(str::to_owned)
        .collect()
}

// Property: config/tracer.toml collects exactly the 20 lines of config/tracer-relays.txt, in order, each already in
// its canonical form; they span at least 5 software families, and each of the first 4 (the relays of the live oracle)
// has one. Source of truth: the families of tests/acceptance/data/families.tsv (the test corpus, NIP-11 software) and
// the URL rules of docs/spec/census.md#url-rules; the counts of docs/EXIT.md#v0.1 and docs/spec/code.md#acceptance.
#[test]
fn tracer_files_agree() {
    let lines = tracer_lines();
    assert_eq!(lines.len(), 20, "config/tracer-relays.txt holds 20 relays");
    assert_eq!(
        tracer_toml_relays(),
        lines,
        "config/tracer.toml lists the same URLs"
    );
    for url in &lines {
        let canon = canonical(url).unwrap_or_else(|e| panic!("{url}: refused: {e:?}"));
        assert_eq!(canon.as_str(), url, "not in its canonical form");
    }
    let tsv = read("tests/acceptance/data/families.tsv");
    let families: HashMap<&str, &str> = tsv
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once('\t'))
        .collect();
    let family = |url: &str| families.get(url).copied();
    for url in &lines[..4] {
        assert!(
            family(url).is_some(),
            "{url}: an oracle relay without a family"
        );
    }
    let distinct: BTreeSet<&str> = lines.iter().filter_map(|u| family(u)).collect();
    assert!(
        distinct.len() >= 5,
        "at least 5 families, found {distinct:?}"
    );
}

// Property: config check accepts config/tracer.toml with the seed list that the stack gives it, and the mem_limit of
// collect in compose.yaml is the collect share of its memory. Source of truth: docs/spec/config.md#shares, the
// formula (memory − fixed) × 0.28 with fixed = census 1 GiB + maintain 1 GiB, computed here.
#[test]
fn collect_limit_is_its_share() {
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["config", "check", "--json"])
        .arg(root().join("config/tracer.toml"))
        .env("BIGBROTR_SEEDS", root().join("config/tracer-seeds.txt"))
        .output()
        .unwrap();
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(out.status.success(), "config check: {doc}");

    let table: toml::Table = read("config/tracer.toml").parse().unwrap();
    let memory = table["resources"]["memory"].as_str().unwrap();
    let gb: u64 = memory.strip_suffix("GB").unwrap().parse().unwrap();
    let share = (gb * 1_000_000_000 - 2 * (1 << 30)) * 28 / 100;

    let compose = read("compose.yaml");
    let collect = compose
        .split("\n  collect:\n")
        .nth(1)
        .expect("compose.yaml has a service collect");
    let block = collect.split("\n\n").next().unwrap();
    let limit: u64 = block
        .lines()
        .find_map(|l| l.trim().strip_prefix("mem_limit: "))
        .expect("collect has a mem_limit")
        .parse()
        .unwrap();
    assert_eq!(limit, share);
}

/// The `healthcheck:` line of the service `name` in a Compose text whose services are indented by two spaces.
fn healthcheck<'a>(text: &'a str, name: &str) -> &'a str {
    let service = text
        .split(&format!("\n  {name}:"))
        .nth(1)
        .unwrap_or_else(|| panic!("no service {name}"));
    // The lines of the service: up to the next line indented by less than four spaces.
    let line = service
        .lines()
        .skip(1)
        .take_while(|l| l.is_empty() || l.starts_with("    "))
        .map(str::trim)
        .find(|l| l.starts_with("healthcheck: {"))
        .unwrap_or_else(|| panic!("{name} has no one-line healthcheck"));
    &line[..=line.rfind('}').unwrap()]
}

// Property: the collect service of the dev compose.yaml has the healthcheck of the release form, and its command is
// one of this binary: run with engines that do not answer, it exits 1 (not ready) with one line, not 2 (a usage
// error), so a typo in the line cannot reach Compose. Its timeout is below the interval, so a check that hangs ends
// before the next one starts. Source of truth: the collect healthcheck of docs/spec/deploy.md#compose-yaml and the
// exit codes of docs/spec/cli.md#short-commands (`health <role>`: 0 ready; 1 not ready or not reachable).
#[test]
fn collect_healthcheck_is_the_release_form() {
    let compose = read("compose.yaml");
    let dev = healthcheck(&compose, "collect");
    let spec = read("docs/spec/deploy.md");
    let release = healthcheck(
        spec.split("<a id=\"compose-yaml\"></a>").nth(1).unwrap(),
        "collect",
    );
    assert_eq!(dev, release);

    let field = |key: &str| -> u64 {
        let value = dev.split(&format!("{key}: ")).nth(1).unwrap();
        let value = value.split([',', '}']).next().unwrap();
        value.strip_suffix('s').unwrap().parse().unwrap()
    };
    assert!(field("timeout") < field("interval"), "{dev}");

    let test = dev.split('[').nth(1).unwrap().split(']').next().unwrap();
    let args: Vec<&str> = test.split(", ").map(|a| a.trim_matches('"')).collect();
    assert_eq!(args[..2], ["CMD", "bigbrotr"], "{dev}");
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(&args[2..])
        .env(
            "BIGBROTR_CLICKHOUSE_URL",
            "http://collect:x@127.0.0.1:1/bigbrotr",
        )
        .env(
            "BIGBROTR_POSTGRES_URL",
            "postgres://bigbrotr:x@127.0.0.1:1/bigbrotr",
        )
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(out.stdout.is_empty());
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
}

// Property: config/ci-loopback.toml passes config check with the seed list that ci.yml gives it, and its one relay
// is wss://loopback.bigbrotr.test, a host name; so in the release-build job of ci.yml only the dial guard can refuse
// it, and only with blocked-address. Its copy with wss://127.0.0.1 is refused by the URL rules, exit 2.
// Source of truth: docs/spec/collect.md#dial-guard (the name and the reason), docs/spec/census.md#url-rules (R10).
#[test]
fn ci_loopback_config_reaches_the_guard() {
    let check = |path: &std::path::Path| {
        Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
            .args(["config", "check", "--json"])
            .arg(path)
            .env("BIGBROTR_SEEDS", root().join("config/tracer-seeds.txt"))
            .output()
            .unwrap()
    };
    let out = check(&root().join("config/ci-loopback.toml"));
    assert!(
        out.status.success(),
        "config check: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let text = read("config/ci-loopback.toml");
    let table: toml::Table = text.parse().unwrap();
    assert_eq!(
        table["collect"]["relays"].as_array().unwrap(),
        &[toml::Value::from("wss://loopback.bigbrotr.test")]
    );

    let dir = std::env::temp_dir().join(format!("ci-loopback-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let literal = dir.join("literal.toml");
    std::fs::write(
        &literal,
        text.replace("wss://loopback.bigbrotr.test", "wss://127.0.0.1"),
    )
    .unwrap();
    let out = check(&literal);
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(out.status.code(), Some(2));
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(doc.to_string().contains("url-rules"), "{doc}");
}

// Property: the image builds with the toolchain of rust-toolchain.toml, which the Dockerfile cannot read (rustup would
// fetch clippy and rustfmt into the build). Source of truth: the channel line of rust-toolchain.toml.
#[test]
fn image_toolchain_is_pinned() {
    let toolchain: toml::Table = read("rust-toolchain.toml").parse().unwrap();
    let channel = toolchain["toolchain"]["channel"].as_str().unwrap();
    let from = read("Dockerfile")
        .lines()
        .find(|l| l.starts_with("FROM rust:"))
        .expect("a build stage FROM rust:")
        .to_owned();
    assert!(
        from.starts_with(&format!("FROM rust:{channel}-alpine@sha256:")),
        "{from}: not rust:{channel}-alpine pinned by digest"
    );
}
