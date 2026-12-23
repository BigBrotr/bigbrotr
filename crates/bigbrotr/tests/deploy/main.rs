//! The files of the dev Compose stack, the v0.1 tracer and the v0.2 staging stack (docs/spec/deploy.md#services,
//! #staging, docs/EXIT.md#v0.1): the relay lists agree, the configurations are valid, the memory limits are the
//! shares, the dev ClickHouse has the storage policies and is healthy only on its real server, the healthcheck of
//! collect is the release form, staging binds 127.0.0.1 on its own cores, its size is the size rule, its install
//! builds on those cores and leaves a run alone, the image toolchain is the pinned one, and a command that a test runs
//! in a container reads no stdin. Each file is read as text here; the sources of truth are the spec rules each test
//! names. The image and the static binary that the Dockerfile builds: image.rs; the guard of its release tests:
//! release.rs; the system logs of the release ClickHouse: logs.rs; the health check of PostgreSQL: postgres.rs; the
//! `cli` service of an install folder: cli.rs, and the paths that `import` and `export` take in it: io.rs; the files
//! that `config env` generates: config_env.rs, and on real containers: generated.rs; the completion scripts:
//! completions.rs; the folder that `init` writes, with its wrapper: init.rs; the release compose.yaml, and its stack on
//! real containers: stack.rs; the scripts of the builds of hosted CI: builds.rs.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::process::Command;

use bigbrotr_core::url::canonical;
use bigbrotr_store::testkit::fresh_name;

mod builds;
mod cli;
mod completions;
mod config_env;
mod example;
mod generated;
mod image;
mod init;
mod install;
mod io;
mod logs;
mod network;
mod postgres;
mod release;
mod security_run;
mod stack;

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

/// Calls `probe` until it holds. Each probe is a docker command, so the loop needs no pause; the deadline of 300 s only
/// ends a test that hangs.
fn until(what: &str, mut probe: impl FnMut() -> bool) {
    let first = std::time::Instant::now();
    while !probe() {
        assert!(
            first.elapsed() < std::time::Duration::from_secs(300),
            "not reached: {what}"
        );
    }
}

/// `docker compose exec` of a command that gets no stdin (it reads /dev/null). By default (the hidden flag
/// --interactive) Compose passes the stdin of this process to the command, and the engine sometimes never gives the
/// command the end of it, also of an empty stdin: `cat` never ended in 3 of 3,600 runs, and in 0 of 3,600 with no stdin
/// (Docker 29.10.1, Compose 5.8.1, 2026-12-21). clickhouse-client reads stdin to its end after the rows of an INSERT ...
/// VALUES, so such a query waited until nextest stopped the test.
const EXEC: [&str; 3] = ["exec", "-T", "--interactive=false"];

/// Removes a folder of a test, with all it holds, when it goes: also when the test fails.
struct Removed(PathBuf);

impl Drop for Removed {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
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

/// The staging `memory` of a need (docs/spec/deploy.md#staging, "Size per stage"): need x 1.25, rounded up to a whole
/// GB; an error when the limits of that memory (ClickHouse, PostgreSQL, migrate and collect) do not fit in the staging
/// reserve of `staging_kb` KiB: then the size rule and the host budget disagree, a spec conflict, never a smaller margin.
fn staging_memory(need: u64, staging_kb: u64) -> Result<String, String> {
    let memory = format!("{}GB", (need * 5).div_ceil(4_000_000_000));
    let (clickhouse, collect, postgres) = shares(&memory);
    let sum = clickhouse + 2 * collect + postgres;
    if sum > staging_kb * 1024 {
        return Err(format!(
            "{memory} for a need of {need} B: its limits sum to {sum} B, over STAGING_KB {staging_kb}"
        ));
    }
    Ok(memory)
}

/// The faults of a staging relay list (one URL per line, `#` comments, one comment `# nip77: URL ...`) against the
/// software families of the test corpus: each URL clearnet, wss, a host name (no IP literal), no port and no path, in
/// its canonical form, one per host and with a family; 200 lines; at least 5 families of at least 10 relays; 5 marked
/// NIP-77 relays of the list, strfry and one other family among them. Empty: the list is good.
fn relay_list_faults(text: &str, families: &HashMap<&str, &str>) -> Vec<String> {
    let mut faults = Vec::new();
    let mut hosts = BTreeSet::new();
    let mut per_family: HashMap<&str, usize> = HashMap::new();
    let urls: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
    for &url in &urls {
        match canonical(url) {
            Err(e) => faults.push(format!("{url}: refused by the URL rules: {e:?}")),
            Ok(c) if c.as_str() != url => {
                faults.push(format!("{url}: not canonical, {}", c.as_str()))
            }
            Ok(c) if !c.tls() || c.ip().is_some() || c.port() != 443 || !c.path().is_empty() => {
                faults.push(format!("{url}: not a wss host name with no port or path"));
            }
            Ok(c) if c.network().as_str() != "clearnet" => {
                faults.push(format!("{url}: not clearnet"))
            }
            Ok(c) if !hosts.insert(c.host().to_owned()) => {
                faults.push(format!("{url}: a second URL of its host"))
            }
            Ok(_) => {}
        }
        match families.get(url) {
            Some(f) => *per_family.entry(f).or_default() += 1,
            None => faults.push(format!("{url}: no family in families.tsv")),
        }
    }
    if urls.len() != 200 {
        faults.push(format!("{} relays, not 200", urls.len()));
    }
    let wide = per_family.values().filter(|&&n| n >= 10).count();
    if wide < 5 {
        faults.push(format!(
            "{wide} families of at least 10 relays, not 5: {per_family:?}"
        ));
    }
    let marked: Vec<&str> = text
        .lines()
        .filter_map(|l| l.strip_prefix("# nip77: "))
        .flat_map(str::split_whitespace)
        .collect();
    let marked_families: BTreeSet<&str> = marked
        .iter()
        .filter_map(|u| families.get(u).copied())
        .collect();
    if marked.len() != 5 || marked.iter().any(|u| !urls.contains(u)) {
        faults.push(format!(
            "the nip77 line names {marked:?}, not 5 relays of the list"
        ));
    }
    if !marked_families.contains("strfry") || marked_families.len() < 2 {
        faults.push(format!(
            "the nip77 relays are of {marked_families:?}, not strfry and one other family"
        ));
    }
    faults
}

fn corpus_families(tsv: &str) -> HashMap<&str, &str> {
    tsv.lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once('\t'))
        .collect()
}

// Property: deploy/staging/v0.2-relays.txt is 200 alive-at-selection clearnet relays, one per host, each canonical,
// of at least 5 families of at least 10 relays, with 5 marked NIP-77 relays of strfry and another family; v0.2.toml
// collects exactly that list with history from the start, and its first 4 lines are the 4 relays that the live
// oracle of v0.2-run.sh listens to (the first lines of config/tracer-relays.txt). Source of truth: the families of
// tests/acceptance/data/families.tsv (the test corpus, NIP-11 software), docs/spec/census.md#url-rules,
// docs/EXIT.md#v0.2 rows 4 to 6 and the issue's counts.
#[test]
fn staging_v02_relays() {
    let text = read("deploy/staging/v0.2-relays.txt");
    let tsv = read("tests/acceptance/data/families.tsv");
    let families = corpus_families(&tsv);
    assert_eq!(relay_list_faults(&text, &families), Vec::<String>::new());
    let lines: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
    let table: toml::Table = read("deploy/staging/v0.2.toml").parse().unwrap();
    let relays: Vec<&str> = table["collect"]["relays"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(relays, lines, "v0.2.toml collects the list, in order");
    assert_eq!(table["collect"]["since"].as_str(), Some("all"));
    assert_eq!(
        lines[..4],
        tracer_lines()[..4],
        "the relays of the live oracle"
    );
}

// Property: a hostile or broken line in a staging relay list is a fault, and config check refuses a private address
// in the staging configuration itself, so no list of this kind reaches the stack: a private, loopback or link-local
// address, a local name, an onion, userinfo, a path that can hold a secret, a port, ws://, a name not in its
// canonical form, two URLs of one host, a URL with no family. Source of truth: docs/spec/census.md#url-rules (the
// address blocks) and the rules of relay_list_faults.
#[test]
fn staging_list_refuses_hostile_lines() {
    let text = read("deploy/staging/v0.2-relays.txt");
    let tsv = read("tests/acceptance/data/families.tsv");
    let families = corpus_families(&tsv);
    let good: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
    let header: String = text
        .lines()
        .filter(|l| l.starts_with('#'))
        .map(|l| format!("{l}\n"))
        .collect();
    // Each hostile line takes the place of the last good one, with its family (but the last case), so the count and
    // the families stay and the only fault is the line itself.
    let last = good[199];
    for (hostile, family) in [
        ("wss://10.0.0.1", true),
        ("wss://127.0.0.1", true),
        ("wss://[::1]", true),
        ("wss://169.254.169.254", true),
        ("wss://localhost", true),
        ("wss://user:pass@nos.lol", true),
        ("wss://nos.lol/0123456789abcdef0123456789abcdef01", true),
        ("wss://nos.lol:8443", true),
        ("ws://nostr.mom", true),
        ("wss://NOSTR.MOM", true),
        ("wss://nos.lol", true),
        (
            "wss://22gqcvl3hf42j3galf4vl6pilbrb3qjk5qpbzrjphrr5xxybtmknvnid.onion",
            true,
        ),
        ("wss://relay.example.invalid", false),
    ] {
        let mut families = families.clone();
        if family {
            families.insert(hostile, families[last]);
        }
        let list = format!("{header}{}\n{hostile}\n", good[..199].join("\n"));
        let faults = relay_list_faults(&list, &families);
        assert!(
            !faults.is_empty() && faults.iter().all(|f| f.starts_with(hostile)),
            "{hostile}: {faults:?}"
        );
    }
    let missing = good[..199].join("\n");
    assert!(
        relay_list_faults(&format!("{header}{missing}\n"), &families)
            .iter()
            .any(|f| f.contains("not 200")),
        "199 relays"
    );
    assert!(
        relay_list_faults(&good.join("\n"), &families)
            .iter()
            .any(|f| f.contains("nip77")),
        "no nip77 line"
    );

    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("staging-hostile");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("bigbrotr.toml");
    let toml = read("deploy/staging/v0.2.toml").replacen(
        "relays = [\n",
        "relays = [\n  \"wss://10.0.0.1\",\n",
        1,
    );
    std::fs::write(&file, toml).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["config", "check"])
        .arg(&file)
        .env("BIGBROTR_SEEDS", root().join("config/tracer-seeds.txt"))
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "config check of a private address"
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("private address"));
}

// Property: config check accepts deploy/staging/v0.2.toml with the seed list that its collect reads, with 200 relays,
// 200 live sockets and a history pool of 200, and its `memory` is the size rule of a stage: the need that config
// check computes for those relays x 1.25, rounded up to a whole GB (a smaller memory, as "8GB", fails here), whose
// limits fit in STAGING_KB. Source of truth: docs/spec/deploy.md#staging ("Size per stage"), the host-budget row of
// DECISIONS.md.
#[test]
fn staging_size_is_its_need() {
    let table: toml::Table = read("deploy/staging/v0.2.toml").parse().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["config", "check", "--json"])
        .arg(root().join("deploy/staging/v0.2.toml"))
        .env("BIGBROTR_SEEDS", root().join("config/tracer-seeds.txt"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "config check: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let check: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(check["collect"]["live"], 200, "live sockets");
    assert_eq!(check["collect"]["history_pool"], 200, "history pool");
    let need = check["collect"]["need_bytes"].as_u64().unwrap();
    let memory = table["resources"]["memory"].as_str().unwrap();
    assert_eq!(
        Ok(memory.to_owned()),
        staging_memory(need, staging_kb()),
        "the staging memory for a need of {need} bytes"
    );
}

// Property: the size rule rounds up at the GB edge and refuses a memory whose limits leave the staging reserve: a
// need of exactly 8 GB gives "10GB", one byte more "11GB"; a need whose memory has limits over STAGING_KB is an error,
// never a smaller memory. Source of truth: docs/spec/deploy.md#staging ("Size per stage"), the host-budget row of
// DECISIONS.md, and the share formula of docs/spec/config.md#shares (shares).
#[test]
fn staging_size_rule_holds_the_budget() {
    let kb = staging_kb();
    assert_eq!(staging_memory(7_101_192_448, kb), Ok("9GB".to_owned()));
    assert_eq!(staging_memory(8_000_000_000, kb), Ok("10GB".to_owned()));
    assert_eq!(staging_memory(8_000_000_001, kb), Ok("11GB".to_owned()));
    // The largest memory whose limits fit, then one GB more (from 3 GB: the fixed part of the shares is 2 GiB).
    let fits = (3..100u64)
        .take_while(|gb| staging_memory(gb * 800_000_000, kb).is_ok())
        .last()
        .unwrap();
    let over = staging_memory((fits + 1) * 800_000_000, kb).unwrap_err();
    assert!(over.contains("over STAGING_KB"), "{over}");
    let (clickhouse, collect, postgres) = shares(&format!("{}GB", fits + 1));
    assert!(clickhouse + 2 * collect + postgres > kb * 1024);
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

    let table: toml::Table = read("deploy/staging/v0.2.toml").parse().unwrap();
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

// Property: a container of the staging stack has an interface MTU no larger than the MTU of the device of the host's
// route to the internet. So the full-size packets that a relay server sends to the MSS that the container announces
// pass the tunnel of the development host (tailscale0, MTU 1280), also from a server that does no path-MTU discovery
// (6 relays of v0.2-relays.txt, #1385). The container runs on the network of the merged staging files (compose.yaml,
// then deploy/staging/compose.override.yaml), in a project of the test; the network has no IPv6 (no enable_ipv6), so
// the route of IPv4 is the one path. Source of truth: the kernel: /sys/class/net/eth0/mtu in the container that
// Compose starts on that network, and /sys/class/net/<dev>/mtu of the device that `ip route get` gives.
#[test]
fn staging_network_fits_the_host_path() {
    let project = Project::of(
        &["compose.yaml", "deploy/staging/compose.override.yaml"],
        "services: {mtu: {image: 'busybox:1.37', command: [cat, /sys/class/net/eth0/mtu]}}\n",
    );
    let out = project.compose(&["run", "--rm", "--no-deps", "mtu"]);
    assert!(
        out.status.success(),
        "run: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mtu: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
    let out = Command::new("ip")
        .args(["-o", "route", "get", "1.1.1.1"])
        .output()
        .unwrap();
    let route = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "ip route get: {route}");
    let mut words = route.split_whitespace();
    let dev = words
        .find(|w| *w == "dev")
        .and_then(|_| words.next())
        .unwrap_or_else(|| panic!("ip route get: no device in {route}"));
    let host: u32 = std::fs::read_to_string(format!("/sys/class/net/{dev}/mtu"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        mtu <= host,
        "the staging network has MTU {mtu}, the host's route ({dev}) {host}"
    );
}

/// A Compose project of a test: the Compose files `files`, then an override file of the test (no published port), its
/// own name (docs/spec/code.md#isolation), stopped with its volumes on drop, also when the test fails.
struct Project {
    name: String,
    files: &'static [&'static str],
    overrides: PathBuf,
}

impl Project {
    /// The dev stack: compose.yaml and the overrides of the test.
    fn new(overrides: &str) -> Self {
        Self::of(&["compose.yaml"], overrides)
    }

    fn of(files: &'static [&'static str], overrides: &str) -> Self {
        let name = fresh_name();
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(&name);
        std::fs::create_dir_all(&dir).unwrap();
        let project = Project {
            name,
            files,
            overrides: dir.join("overrides.yaml"),
        };
        project.set_overrides(overrides);
        project
    }

    /// Replace the overrides of the test: the next `up` starts the services as the files now say, on the same volumes.
    fn set_overrides(&self, overrides: &str) {
        std::fs::write(&self.overrides, overrides).unwrap();
    }

    fn compose(&self, args: &[&str]) -> std::process::Output {
        let mut cmd = Command::new("docker");
        cmd.args(["compose", "-p", &self.name]);
        for file in self.files {
            cmd.args(["-f", file]);
        }
        cmd.arg("-f")
            .arg(&self.overrides)
            .args(args)
            .current_dir(root())
            // The values of the .env that deploy/staging/install writes; compose.yaml alone reads neither.
            .env("BIGBROTR_STAGING_SHA", "0".repeat(40))
            .env("BIGBROTR_STAGING_ADMIN_SHA256", "0".repeat(64))
            .output()
            .unwrap()
    }

    fn up(&self, services: &[&str]) {
        let up = self.compose(&[&["up", "-d", "--wait"], services].concat());
        assert!(
            up.status.success(),
            "up: {}",
            String::from_utf8_lossy(&up.stderr)
        );
    }

    /// `docker compose exec` with `args`: the options of exec, the service, then the command, which gets no stdin.
    fn exec(&self, args: &[&str]) -> std::process::Output {
        self.compose(&[&EXEC, args].concat())
    }

    /// The address that Compose published for `port` of `service`, as `127.0.0.1:<port>`.
    fn published(&self, service: &str, port: &str) -> String {
        let out = self.compose(&["port", service, port]);
        assert!(
            out.status.success(),
            "port {service} {port}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    /// The answer of ClickHouse to `sql`, run in its container as the admin user of compose.yaml.
    fn query(&self, sql: &str) -> String {
        let out = self.exec(&[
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
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        // Every profile: `down` leaves a service of a profile that is off running, with its network (s3 of the profile
        // `test`, which a test starts by name; measured).
        let _ = self.compose(&["--profile", "*", "down", "-v", "--remove-orphans"]);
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
    project.up(&["clickhouse"]);
    assert_eq!(
        project.query("SELECT policy_name FROM system.storage_policies ORDER BY policy_name"),
        "default\nderived\nrecord\n"
    );
    let got = project.query(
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
    project.up(&["clickhouse"]);
    let out = project.exec(&["clickhouse", "sh", "-c", &health]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "healthy on a loopback-only server");
    assert!(
        stderr.contains("Code: 210") && stderr.contains("Connection refused"),
        "the check fails by a refused connection, not another error: {stderr}"
    );
}

// Property: a command that a deploy test runs in a container with `EXEC` reads /dev/null as its stdin, never
// a pipe that the engine has to end. With the stdin of the caller passed on, the engine sometimes never ended that
// pipe, and clickhouse-client, which reads stdin to its end after the rows of an INSERT ... VALUES, then waited until
// nextest stopped the test (#2043). Hostile: `cat`, which reads stdin to its end, ends at once with no byte.
// Restricted: the same as an unprivileged user (exec --user, as postgres.rs runs it). Sources of truth: the file of
// descriptor 0 in the kernel's table of the command (/proc/self/fd/0), the user that `id` names, and the bytes and the
// exit code of `cat`.
#[test]
fn exec_gives_the_command_no_stdin() {
    // No engine: the image of postgres with a command that only waits; init ends it at the stop.
    let project = Project::new(
        "services: {box: {image: \"postgres:18\", entrypoint: [sleep, infinity], init: true, mem_limit: 64m}}\n",
    );
    project.up(&["box"]);
    for (options, user) in [(&[][..], "root"), (&["--user", "postgres"][..], "postgres")] {
        let script = "readlink /proc/self/fd/0; id -un; cat";
        let out = project.exec(&[options, &["box", "sh", "-c", script]].concat());
        assert_eq!(
            (out.status.code(), String::from_utf8_lossy(&out.stdout)),
            (Some(0), format!("/dev/null\n{user}\n").into()),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// The stack of the Compose files `files` as Compose resolves it, with the values of the .env that
/// deploy/staging/install writes (compose.yaml alone needs none): the uid and gid are 4242 and 4343.
fn stack(files: &[&str]) -> serde_json::Value {
    let mut cmd = Command::new("docker");
    cmd.arg("compose");
    for file in files {
        cmd.args(["-f", file]);
    }
    let out = cmd
        .args(["config", "--format", "json"])
        .current_dir(root())
        .env("BIGBROTR_STAGING_SHA", "0".repeat(40))
        .env("BIGBROTR_STAGING_ADMIN_SHA256", "0".repeat(64))
        .env("BIGBROTR_UID", "4242")
        .env("BIGBROTR_GID", "4343")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "docker compose config: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// The password of an engine URL `<scheme>://<user>:<password>@<host>...`.
fn url_password(url: &str) -> &str {
    url.split_once("://")
        .and_then(|(_, rest)| rest.split_once('@'))
        .and_then(|(auth, _)| auth.split_once(':'))
        .map(|(_, password)| password)
        .unwrap_or_else(|| panic!("{url}: no password"))
}

/// The password that a secret file holds: its one line, with or without the newline that ends it.
fn secret_password(text: &str) -> Option<&str> {
    let line = text.strip_suffix('\n').unwrap_or(text);
    (!line.is_empty() && !line.contains('\n')).then_some(line)
}

/// A new folder with a copy of each file of config/dev-secrets under the file rules of docs/spec/security.md#secrets:
/// owned by this uid, mode 0600. The files of a checkout have the mode of its umask, so a test reads this copy.
fn dev_secrets() -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "dev-secrets_{}_{}{}",
        now.as_secs(),
        std::process::id(),
        now.subsec_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    for entry in std::fs::read_dir(root().join("config/dev-secrets")).unwrap() {
        let entry = entry.unwrap();
        let copy = dir.join(entry.file_name());
        std::fs::copy(entry.path(), &copy).unwrap();
        std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    dir
}

// Property: in the dev stack and in the staging stack (compose.yaml, then deploy/staging/compose.override.yaml) the
// service migrate runs as BIGBROTR_UID:BIGBROTR_GID, the uid that owns its secret files, and gets one Compose secret
// /run/secrets/ch_<user> for each SQL user of the user step, and no other; each file holds, as its one line, the
// password that the stack already gives that user: the one of the URL of migrate, which a migration gives a user it
// creates, the admin password of the engine, which every test URL carries, and for collect the one of the URL of
// collect. So the user step changes no login on the shared engine. Sources of truth: USERS of the user step, the file
// format and the file rules of docs/spec/security.md#secrets (owned by the running uid), and the files that Compose
// resolves.
#[test]
fn migrate_gets_the_secret_files() {
    use bigbrotr_store::migrations::users::USERS;
    // The check refuses a file of two lines and an empty one.
    assert_eq!(secret_password("pw\n"), Some("pw"));
    assert_eq!(secret_password("pw\n\n"), None);
    assert_eq!(secret_password("\n"), None);

    for files in [
        &["compose.yaml"][..],
        &["compose.yaml", "deploy/staging/compose.override.yaml"],
    ] {
        let doc = stack(files);
        let services = &doc["services"];
        let env = |service: &str, key: &str| -> String {
            services[service]["environment"][key]
                .as_str()
                .unwrap_or_else(|| panic!("{files:?}: {service} has no {key}"))
                .to_owned()
        };
        let migrate_url = env("migrate", "BIGBROTR_CLICKHOUSE_URL");
        let admin = env("clickhouse", "CLICKHOUSE_PASSWORD");
        let collect_url = env("collect", "BIGBROTR_CLICKHOUSE_URL");
        assert_eq!(
            services["migrate"]["user"], "4242:4343",
            "{files:?}: migrate runs as BIGBROTR_UID:BIGBROTR_GID"
        );

        let mut got: Vec<(String, String)> = services["migrate"]["secrets"]
            .as_array()
            .unwrap_or_else(|| panic!("{files:?}: migrate has no secrets"))
            .iter()
            .map(|s| {
                let source = s["source"].as_str().unwrap().to_owned();
                (source, s["target"].as_str().unwrap().to_owned())
            })
            .collect();
        got.sort();
        let mut want: Vec<(String, String)> = USERS
            .iter()
            .map(|user| (format!("ch_{user}"), format!("/run/secrets/ch_{user}")))
            .collect();
        want.sort();
        assert_eq!(got, want, "{files:?}: the secrets of migrate");

        for user in USERS {
            let name = format!("ch_{user}");
            let file = doc["secrets"][&name]["file"]
                .as_str()
                .unwrap_or_else(|| panic!("{files:?}: the secret {name} is no file"));
            let text = std::fs::read_to_string(file).unwrap_or_else(|e| panic!("{file}: {e}"));
            let password = secret_password(&text).unwrap_or_else(|| panic!("{file}: not one line"));
            // No value in a message: a test log shows no password.
            assert!(
                password == url_password(&migrate_url),
                "{file}: not the password of the URL of migrate"
            );
            assert!(
                password == admin,
                "{file}: not the admin password of the engine"
            );
            if user == "collect" {
                assert!(
                    password == url_password(&collect_url),
                    "{file}: not the password of the URL of collect"
                );
            }
        }
    }
}
