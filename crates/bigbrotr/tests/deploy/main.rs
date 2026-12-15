//! The files of the dev Compose stack, the v0.1 tracer and the staging stack (docs/spec/deploy.md#services,
//! #staging, docs/EXIT.md#v0.1): the relay lists agree, the configurations are valid, the memory limits are the
//! shares, the dev ClickHouse has the storage policies and is healthy only on its real server, the healthcheck of
//! collect is the release form, staging binds 127.0.0.1 on its own cores, its size is the size rule, its install
//! builds on those cores and leaves a run alone, the image toolchain is the pinned one. Each file is read as text
//! here; the sources of truth are the spec rules each test names.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::process::Command;

use bigbrotr_core::url::canonical;

mod install;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// STAGING_KB of tools/longrun: the memory reserve of staging (the host-budget row of DECISIONS.md), in KiB.
fn staging_kb() -> u64 {
    read("tools/longrun")
        .lines()
        .find_map(|l| l.strip_prefix("STAGING_KB = "))
        .and_then(|l| l.split_whitespace().next())
        .expect("tools/longrun has STAGING_KB")
        .parse()
        .unwrap()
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
// formula computed here (shares).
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
    let (_, share, _) = shares(table["resources"]["memory"].as_str().unwrap());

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

/// The shares of docs/spec/config.md#shares for `memory = "<N>GB"` (GB = 10^9 bytes, the parser of config check), in
/// bytes: (ClickHouse, collect, PostgreSQL). fixed = census 1 GiB + maintain 1 GiB; each share rounds down.
fn shares(memory: &str) -> (u64, u64, u64) {
    let gb: u64 = memory.strip_suffix("GB").unwrap().parse().unwrap();
    let rest = gb * 1_000_000_000 - 2 * (1 << 30);
    (rest * 62 / 100, rest * 28 / 100, rest * 3 / 100)
}

// Property: the staging configuration collects the 20 relays of config/tracer-relays.txt, config check accepts it
// with the seed list that its collect reads, and its `memory` is the size rule of a stage: the need that config check
// computes for those relays x 1.25, rounded up to a whole GB (a smaller memory, as "6GB" or "7GB", fails here).
// Source of truth: docs/spec/deploy.md#staging (v0.1: the tracer relays; "Size per stage"), the host-budget row of
// DECISIONS.md, and the list file that the acceptance scripts count.
#[test]
fn staging_files_agree() {
    let table: toml::Table = read("deploy/staging/bigbrotr.toml").parse().unwrap();
    let relays: Vec<&str> = table["collect"]["relays"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        relays,
        tracer_lines(),
        "the staging relays are the tracer relays"
    );
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["config", "check", "--json"])
        .arg(root().join("deploy/staging/bigbrotr.toml"))
        .env("BIGBROTR_SEEDS", root().join("config/tracer-seeds.txt"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "config check: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let check: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let need = check["collect"]["need_bytes"].as_u64().unwrap();
    let memory = table["resources"]["memory"].as_str().unwrap();
    assert_eq!(
        memory,
        format!("{}GB", (need * 5).div_ceil(4_000_000_000)),
        "the staging memory for a need of {need} bytes"
    );
}

// Property: the staging stack as Compose merges it (compose.yaml, then deploy/staging/compose.override.yaml) is the
// project bigbrotr-staging with its own volumes, publishes only on 127.0.0.1 (ClickHouse 28123, PostgreSQL 25432),
// pins every service to the cores 24-27, gives each service the share of the staging memory, and its limits sum to at
// most STAGING_KB of tools/longrun. Sources of truth: docs/spec/deploy.md#staging, the formula of
// docs/spec/config.md#shares computed here (shares), and the STAGING_KB line that tools/profile reads.
#[test]
fn staging_limits_are_its_shares() {
    let out = Command::new("docker")
        .args([
            "compose",
            "-f",
            "compose.yaml",
            "-f",
            "deploy/staging/compose.override.yaml",
        ])
        .args(["config", "--format", "json"])
        .current_dir(root())
        .env("BIGBROTR_STAGING_SHA", "0".repeat(40))
        .env("BIGBROTR_STAGING_ADMIN_SHA256", "0".repeat(64))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "docker compose config: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["name"], "bigbrotr-staging");
    for (name, volume) in doc["volumes"].as_object().unwrap() {
        assert_eq!(volume["name"], format!("bigbrotr-staging_{name}"));
    }

    let table: toml::Table = read("deploy/staging/bigbrotr.toml").parse().unwrap();
    let (clickhouse, collect, postgres) = shares(table["resources"]["memory"].as_str().unwrap());
    let want: HashMap<&str, (u64, Option<&str>)> = HashMap::from([
        ("clickhouse", (clickhouse, Some("28123"))),
        ("postgres", (postgres, Some("25432"))),
        ("migrate", (collect, None)),
        ("collect", (collect, None)),
    ]);
    let services = doc["services"].as_object().unwrap();
    let names: BTreeSet<&str> = services.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        want.keys().copied().collect(),
        "the services of staging"
    );
    let mut sum = 0;
    for (name, service) in services {
        let (limit, port) = want[name.as_str()];
        assert_eq!(service["cpuset"], "24-27", "{name}: the staging cores");
        let got: u64 = service["mem_limit"].as_str().unwrap().parse().unwrap();
        assert_eq!(got, limit, "{name}: mem_limit is its share");
        sum += got;
        let ports: Vec<(&str, &str)> = service["ports"]
            .as_array()
            .map(|p| {
                p.iter()
                    .map(|p| {
                        (
                            p["host_ip"].as_str().unwrap_or(""),
                            p["published"].as_str().unwrap(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let want_ports: Vec<(&str, &str)> = port.map(|p| ("127.0.0.1", p)).into_iter().collect();
        assert_eq!(ports, want_ports, "{name}: published ports");
    }
    let staging_kb = staging_kb();
    assert!(
        sum <= staging_kb * 1024,
        "the limits sum to {sum} bytes, over STAGING_KB {staging_kb}"
    );
}

/// A Compose project of a test: compose.yaml with an override file of the test (no published port), its own name
/// (docs/spec/code.md#isolation), stopped with its volumes on drop, also when the test fails.
struct Project {
    name: String,
    overrides: PathBuf,
}

impl Project {
    fn new(overrides: &str) -> Self {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        let name = format!(
            "t_{}_{}{}",
            now.as_secs(),
            std::process::id(),
            now.subsec_nanos()
        );
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(&name);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("overrides.yaml");
        std::fs::write(&path, overrides).unwrap();
        Project {
            name,
            overrides: path,
        }
    }

    fn compose(&self, args: &[&str]) -> std::process::Output {
        Command::new("docker")
            .args(["compose", "-p", &self.name, "-f", "compose.yaml", "-f"])
            .arg(&self.overrides)
            .args(args)
            .current_dir(root())
            .output()
            .unwrap()
    }

    fn up_clickhouse(&self) {
        let up = self.compose(&["up", "-d", "--wait", "clickhouse"]);
        assert!(
            up.status.success(),
            "up: {}",
            String::from_utf8_lossy(&up.stderr)
        );
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = self.compose(&["down", "-v", "--remove-orphans"]);
    }
}

// Property: the ClickHouse of the dev compose.yaml, started as Compose starts it (a project of its own here, with no
// published port), has the storage policies record and derived, and a MergeTree table on each takes an insert and
// reads it back as the user of compose.yaml (with only the policy default, the CREATE fails with code 478). The first
// query comes right after up --wait, on a new volume, so the server that answered the healthcheck is the one that
// stays. Source of truth: docs/spec/data.md#conventions (every table names record or derived; one disk holds both)
// and ClickHouse's own system.storage_policies.
#[test]
fn dev_clickhouse_has_the_storage_policies() {
    let project = Project::new("services: {clickhouse: {ports: !override []}}\n");
    project.up_clickhouse();
    let query = |sql: &str| {
        let out = project.compose(&[
            "exec",
            "-T",
            "clickhouse",
            "clickhouse-client",
            "--user",
            "bigbrotr",
            "--password",
            "bigbrotr",
            "--multiquery",
            "-q",
            sql,
        ]);
        assert!(
            out.status.success(),
            "{sql}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    assert_eq!(
        query("SELECT policy_name FROM system.storage_policies ORDER BY policy_name"),
        "default\nderived\nrecord\n"
    );
    let got = query(
        "CREATE TABLE r (x UInt8) ENGINE = MergeTree ORDER BY x SETTINGS storage_policy = 'record';
         CREATE TABLE d (x UInt8) ENGINE = MergeTree ORDER BY x SETTINGS storage_policy = 'derived';
         INSERT INTO r VALUES (41); INSERT INTO d VALUES (42);
         SELECT name, storage_policy, (SELECT x FROM r) + 0, (SELECT x FROM d) + 0 FROM system.tables
         WHERE database = currentDatabase() ORDER BY name",
    );
    assert_eq!(got, "d\tderived\t41\t42\nr\trecord\t41\t42\n");
}

// Property: the healthcheck of ClickHouse in the dev compose.yaml fails on a server that answers only on 127.0.0.1,
// as the entrypoint's first server does on a new volume (CLICKHOUSE_DB), and a SELECT on localhost as the same user
// passes on that server; so up --wait never returns on the first server, which then stops. Source of truth: the
// entrypoint of clickhouse/clickhouse-server:26.8 (it runs that server with --listen_host=127.0.0.1) and the
// connection refusal of the server (code 210).
#[test]
fn dev_clickhouse_health_needs_the_container_address() {
    let config = Command::new("docker")
        .args([
            "compose",
            "-f",
            "compose.yaml",
            "config",
            "--format",
            "json",
        ])
        .current_dir(root())
        .output()
        .unwrap();
    assert!(config.status.success());
    let doc: serde_json::Value = serde_json::from_slice(&config.stdout).unwrap();
    let test = &doc["services"]["clickhouse"]["healthcheck"]["test"];
    assert_eq!(test[0], "CMD-SHELL", "a shell form, to read HOSTNAME");
    // Compose prints a literal $ as $$; Docker runs the command with one.
    let health = test[1].as_str().unwrap().replace("$$", "$");
    // The server of the entrypoint's first start, kept: loopback only, no init, healthy on a SELECT on localhost.
    let project = Project::new(
        "services:
  clickhouse:
    ports: !override []
    command: [\"--\", \"--listen_host=127.0.0.1\"]
    environment: {CLICKHOUSE_DB: \"\"}
    healthcheck:
      test: [\"CMD\", \"clickhouse-client\", \"--user\", \"bigbrotr\", \"--password\", \"bigbrotr\", \"-q\", \"SELECT 1\"]
",
    );
    project.up_clickhouse();
    let out = project.compose(&["exec", "-T", "clickhouse", "sh", "-c", &health]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "healthy on a loopback-only server");
    assert!(
        stderr.contains("Code: 210") && stderr.contains("Connection refused"),
        "the check fails by a refused connection, not another error: {stderr}"
    );
}
