//! `bigbrotr notify test` through the binary (docs/spec/cli.md#short-commands, docs/spec/deploy.md#monitoring): local
//! receivers stand for the two targets.

use std::path::{Path, PathBuf};
use std::process::Command;

use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use super::common::role::clickhouse_admin_url;
use super::{receiver, secret};

/// A folder of the test `name`, which holds nothing.
fn folder(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("notify-{}-{name}", std::process::id()));
    std::fs::create_dir_all(dir.join("secrets")).unwrap();
    dir
}

/// A target URL with `marker` in each part that is a secret.
fn url(port: u16, marker: &str) -> String {
    format!(
        "http://user-{marker}:word-{marker}@127.0.0.1:{port}/path-{marker}?token=query-{marker}"
    )
}

/// `bigbrotr notify test` in the folder `dir` with `env` alone: the exit code, stdout and stderr.
fn notify_test(dir: &Path, env: &[(&str, &str)], json: bool) -> (Option<i32>, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bigbrotr"));
    cmd.args(["notify", "test"]).current_dir(dir).env_clear();
    if json {
        cmd.arg("--json");
    }
    let out = cmd.envs(env.iter().copied()).output().unwrap();
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    (out.status.code(), text(out.stdout), text(out.stderr))
}

/// The line of a target without its time: `notify     ok 200`.
fn answer(line: &str) -> &str {
    let (answer, time) = line.split_once(" in ").unwrap();
    let seconds = time.strip_suffix(" s").unwrap();
    assert!(seconds.parse::<f64>().unwrap() >= 0.0, "{line}");
    answer
}

// notify::test_reaches_both_targets. Property: with the two files named by the variables of maintain, and with
// `BIGBROTR_SECRETS_DIR` alone, as the `cli` service runs, the receiver of `notify_url` gets one post, a
// `bigbrotr.notify/1` of type `test` with no `since`, and that of `heartbeat_url` one GET with no body; the text is one
// line per target with 200, exit 0, and `--json` says the same. Source of truth: docs/spec/cli.md#short-commands, the
// requests that the receivers read.
#[test]
fn test_reaches_both_targets() {
    let dir = folder("both");
    let secrets = dir.join("secrets");
    let (hook, posts) = receiver(200);
    let (dead_man, beats) = receiver(204);
    let notify = secret(&secrets, "notify_url", &url(hook, "5d2b81e0"));
    let heartbeat = secret(&secrets, "heartbeat_url", &url(dead_man, "7f3a9c1e"));
    let variables = [
        ("BIGBROTR_NOTIFY_URL_FILE", notify.as_str()),
        ("BIGBROTR_HEARTBEAT_URL_FILE", heartbeat.as_str()),
        ("BIGBROTR_INSTANCE", "attic"),
    ];
    let folder = [
        ("BIGBROTR_SECRETS_DIR", "secrets"),
        ("BIGBROTR_INSTANCE", "attic"),
    ];
    for env in [&variables[..], &folder] {
        let (code, text, log) = notify_test(&dir, env, false);
        assert_eq!(code, Some(0), "{text}{log}");
        let lines: Vec<&str> = text.lines().map(answer).collect();
        assert_eq!(lines, ["notify     ok 200", "heartbeat  ok 204"]);
        let post = posts.lock().unwrap().split_off(0);
        let [post] = &post[..] else {
            panic!("{post:?}");
        };
        let (line, body) = post.split_once("\r\n").unwrap();
        assert_eq!(line, "POST /path-5d2b81e0?token=query-5d2b81e0 HTTP/1.1");
        let body: Value = serde_json::from_str(body).unwrap();
        for (key, value) in [
            ("format", "bigbrotr.notify/1"),
            ("type", "test"),
            ("alert", "Test"),
            ("instance", "attic"),
        ] {
            assert_eq!(body[key], value, "{body}");
        }
        assert_eq!(body.get("since"), None);
        assert!(
            body["text"]
                .as_str()
                .unwrap()
                .starts_with("[attic] test · Test: ")
        );
        assert_eq!(body["text"], body["content"]);
        let beat = beats.lock().unwrap().split_off(0);
        assert_eq!(
            beat,
            ["GET /path-7f3a9c1e?token=query-7f3a9c1e HTTP/1.1\r\n"]
        );
    }
    let (code, text, _) = notify_test(&dir, &folder, true);
    let doc: Value = serde_json::from_str(&text).unwrap();
    assert_eq!((code, &doc["ok"]), (Some(0), &json!(true)));
    assert_eq!(doc["format"], "bigbrotr.notify.test/1");
    let targets = doc["targets"].as_array().unwrap();
    for (target, (name, http)) in targets.iter().zip([("notify", 200), ("heartbeat", 204)]) {
        assert_eq!(target["name"], name);
        assert_eq!(
            (&target["state"], &target["http"]),
            (&json!("ok"), &json!(http))
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

// notify::test_names_a_dead_target. Property: a receiver that answers 404 or sends the client elsewhere, and a port on
// which nobody listens, each give exit 1 and a line with what came back, while the other target is still tried; a
// target that is off has its line, with the file. A file that others can read is exit 2 with its name, and no request
// goes out. No line, no document and no log holds a byte of a URL. Source of truth: docs/spec/cli.md#short-commands,
// docs/spec/security.md#secrets, the markers written here.
#[test]
fn test_names_a_dead_target() {
    let dir = folder("dead");
    let secrets = dir.join("secrets");
    let env = [("BIGBROTR_SECRETS_DIR", "secrets")];
    let (dead_man, beats) = receiver(200);
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let nobody = closed.local_addr().unwrap().port();
    drop(closed);
    let mut texts = Vec::new();
    for (port, says) in [
        (receiver(404).0, "notify     error: 404"),
        (receiver(302).0, "notify     error: 302"),
        (nobody, "notify     error: no answer"),
    ] {
        secret(&secrets, "notify_url", &url(port, "5d2b81e0"));
        secret(&secrets, "heartbeat_url", &url(dead_man, "7f3a9c1e"));
        for json in [true, false] {
            let (code, text, log) = notify_test(&dir, &env, json);
            assert_eq!(code, Some(1), "{text}{log}");
            assert_eq!(beats.lock().unwrap().split_off(0).len(), 1);
            texts.push((port, format!("{text}{log}")));
        }
        let (_, text) = texts.last().unwrap();
        assert!(text.starts_with(says), "{text}");
        assert!(text.contains("\nheartbeat  ok 200 in "), "{text}");
    }
    std::fs::remove_file(secrets.join("heartbeat_url")).unwrap();
    let (code, text, _) = notify_test(&dir, &env, false);
    assert_eq!(code, Some(1));
    let off = "\nheartbeat  off: secrets/heartbeat_url is missing\n";
    assert!(text.ends_with(off), "{text}");

    let (hook, posts) = receiver(200);
    let open = secret(&secrets, "notify_url", &url(hook, "5d2b81e0"));
    std::fs::set_permissions(&open, std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
    let (code, text, log) = notify_test(&dir, &env, false);
    assert_eq!(code, Some(2), "{text}{log}");
    assert!(log.contains("secrets/notify_url"), "{log}");
    assert!(posts.lock().unwrap().is_empty());
    texts.push((hook, format!("{text}{log}")));
    for (port, text) in &texts {
        for marker in ["5d2b81e0", "7f3a9c1e", "127.0.0.1", &port.to_string()] {
            assert!(!text.contains(marker), "{marker} in {text}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

// notify::test_with_no_target. Property: with both files missing, and with one that holds no line, no target is on:
// exit 2, the text names the two files and what each one lacks, and gives the steps that turn a target on. Source of
// truth: docs/spec/cli.md#short-commands, the files made here.
#[test]
fn test_with_no_target() {
    let dir = folder("none");
    let env = [("BIGBROTR_SECRETS_DIR", "secrets")];
    let (code, text, log) = notify_test(&dir, &env, false);
    assert_eq!((code, text.as_str()), (Some(2), ""));
    let both = "secrets/notify_url is missing; secrets/heartbeat_url is missing";
    assert!(log.contains(both), "{log}");
    assert!(log.contains("bigbrotr config env"), "{log}");
    secret(&dir.join("secrets"), "notify_url", "");
    let (code, problem, _) = notify_test(&dir, &env, true);
    let problem: Value = serde_json::from_str(&problem).unwrap();
    assert_eq!(code, Some(2));
    let detail = "secrets/notify_url is empty; secrets/heartbeat_url is missing";
    assert_eq!(problem["detail"], detail);
    std::fs::remove_dir_all(dir).unwrap();
}

// notify::test_writes_no_alert_state. Property: `alert_state` has the same rows, with the same `xmin`, before and after a
// test that reaches one target and not the other, also with the engines of the installation in the environment. Source of
// truth: docs/spec/flow.md#alerts, the rows read here.
#[tokio::test]
async fn test_writes_no_alert_state() {
    let db = TempDb::with_views().await;
    let sql = "INSERT INTO alert_state (alert, severity, state, since, value, notified_at) \
               VALUES ('BackupLate', 'warn', 'firing', now(), 'last backup 31 h ago', now()), \
                      ('heartbeat', 'warn', 'resolved', NULL, NULL, now())";
    db.postgres().batch_execute(sql).await.unwrap();
    let rows = async || -> Vec<String> {
        let sql = "SELECT xmin::text || ' ' || a::text FROM alert_state AS a ORDER BY alert";
        let rows = db.postgres().query(sql, &[]).await.unwrap();
        rows.iter().map(|r| r.get(0)).collect()
    };
    let before = rows().await;
    assert_eq!(before.len(), 2);
    let dir = folder("state");
    let secrets = dir.join("secrets");
    secret(&secrets, "notify_url", &url(receiver(500).0, "5d2b81e0"));
    secret(&secrets, "heartbeat_url", &url(receiver(200).0, "7f3a9c1e"));
    let env = [
        ("BIGBROTR_SECRETS_DIR", "secrets"),
        ("BIGBROTR_POSTGRES_URL", &db.postgres_url()),
        ("BIGBROTR_CLICKHOUSE_URL", &clickhouse_admin_url(&db)),
    ];
    let (code, text, log) = notify_test(&dir, &env, false);
    assert_eq!(code, Some(1), "{text}{log}");
    assert_eq!(rows().await, before);
    std::fs::remove_dir_all(dir).unwrap();
}
