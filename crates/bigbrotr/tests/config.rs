//! `bigbrotr config check` and the start of collect as processes: the command line, the exit codes and the file that
//! each reads (docs/spec/config.md#config-check). Every other check of a file runs in process: `tests/config/check.rs`.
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

    // A rule that the check marks not applied in this build (an ephemeral kind at `full`) passes both.
    let ephemeral = named(
        "agree-ephemeral-full",
        &format!("[resources]\nmemory = \"6GB\"\n{relays}[collect.kinds]\n\"24133\" = \"full\"\n"),
    );
    let (out, doc) = check(&ephemeral, &[]);
    assert_eq!(out.status.code(), Some(0), "{doc}");
    let values = doc["values"].as_array().unwrap();
    let marked = values
        .iter()
        .any(|v| v["key"] == "collect.kinds.\"24133\"" && v["not_applied"].is_string());
    assert!(marked, "{doc}");
    let (code, problem) = collect_verdict(&ephemeral);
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

// key_file_rules (#622): the start of maintain. Property: an alert target file that its variable names and that is
// group-readable, a FIFO, larger than 4 KiB, or holds no single http:// or https:// URL stops `bigbrotr maintain` with
// exit 2, before it reads `bigbrotr.toml` or asks an engine (none is set here), with a reason that names the variable
// and the file and holds no byte of the file. Source of truth: docs/spec/security.md#secrets ("File rules ... Anything
// else stops the role with exit 2 and the reason"; one `http://` or `https://` URL), the files written here.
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
