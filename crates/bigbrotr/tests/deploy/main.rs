//! The files of the dev Compose stack (docs/spec/deploy.md#compose-yaml): the relays of the live oracle are canonical, the
//! configuration of the loopback check is valid, the dev ClickHouse has the storage policies and is healthy only on its
//! real server, the image toolchain is the pinned one, and a command that a test runs in a container reads no stdin. Each file is read as text here; the
//! sources of truth are the spec rules each test names. The staging installer and its restore drill: install.rs. The image and the static binary that the Dockerfile builds: image.rs; the guard of its release tests:
//! release.rs; the system logs of the release ClickHouse: logs.rs; the health check of PostgreSQL: postgres.rs; the
//! `cli` service of an install folder: cli.rs, `./bigbrotr` and the service `reader`: reader.rs, and the paths that `import` and `export` take in it: io.rs; the files
//! that `config env` generates: config_env.rs, and on real containers: generated.rs; the completion scripts:
//! completions.rs; the folder that `init` writes, with its wrapper: init.rs; the script of the short line: one_line.rs; the release compose.yaml, and its stack on
//! real containers: stack.rs, its first start: ready.rs, the memory that `init` proposes for it: memory.rs, the repairs that
//! its screens print: fixes.rs, how an edit reaches its roles: apply.rs, its backup on a full disk: backup.rs, its
//! network: network.rs, and what each role of it sends and logs: security_run.rs; the scripts of the builds of hosted CI:
//! builds.rs; the rules of the shipped seed
//! list: seeds.rs.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::process::Command;

use bigbrotr_core::url::canonical;
use bigbrotr_store::testkit::fresh_name;
use serde_json::json;

mod apply;
mod backup;
mod builds;
mod cli;
#[path = "../common/mod.rs"]
mod common;
mod completions;
mod config_env;
mod example;
mod fixes;
mod generated;
mod image;
mod init;
mod install;
mod io;
mod logs;
mod memory;
mod moves;
mod network;
mod one_line;
mod postgres;
mod reader;
mod ready;
mod relay_map;
mod release;
mod security_run;
mod seeds;
mod serve;
mod services;
mod stack;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Calls `probe` until it holds. Each probe is a docker command, so the loop needs no pause; the deadline of 200 s only
/// ends a test that hangs. It is below the 240 s at which a hosted run stops a test (docs/spec/code.md#test-runner): a
/// test that is stopped says nothing.
fn until(what: &str, mut probe: impl FnMut() -> bool) {
    let first = std::time::Instant::now();
    while !probe() {
        assert!(
            first.elapsed() < std::time::Duration::from_secs(200),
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

/// The URL lines of config/tracer-relays.txt, as the acceptance scripts count them (`^wss\?://`).
fn tracer_lines() -> Vec<String> {
    read("config/tracer-relays.txt")
        .lines()
        .filter(|l| l.starts_with("ws://") || l.starts_with("wss://"))
        .map(str::to_owned)
        .collect()
}

// Property: config/tracer-relays.txt has 20 relays, each already in its canonical form; they span at least 5 software
// families, and each of the first 4 (the relays of the live oracle) has one. Source of truth: the families of tests/acceptance/data/families.tsv (the test corpus, NIP-11 software) and
// the URL rules of docs/spec/census.md#url-rules; the counts of docs/spec/code.md#acceptance.
#[test]
fn listed_relays_are_canonical() {
    let lines = tracer_lines();
    assert_eq!(lines.len(), 20, "config/tracer-relays.txt holds 20 relays");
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

/// The cores of this process, as the `cpuset` of a service: the containers of a test stay on them too, because the others
/// can be those of another stack of the host (docs/spec/deploy.md, "Cores").
fn cores() -> String {
    let status = read("/proc/self/status");
    let list = |l: &str| Some(l.strip_prefix("Cpus_allowed_list:")?.trim().to_owned());
    status.lines().find_map(list).unwrap()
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
        let engines = json!({"cpuset": cores()});
        let own = json!({"services": {"clickhouse": engines, "postgres": engines}});
        std::fs::write(project.cpusets(), own.to_string()).unwrap();
        project
    }

    /// The file that keeps the engines on the cores of this process.
    fn cpusets(&self) -> PathBuf {
        self.overrides.with_file_name("cores.yaml")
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
            .arg(self.cpusets())
            .arg("-f")
            .arg(&self.overrides)
            .args(args)
            .current_dir(root())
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
// nextest stopped the test. Hostile: `cat`, which reads stdin to its end, ends at once with no byte.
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
