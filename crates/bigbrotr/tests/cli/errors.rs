//! What a person and a program read when an engine gives no connection or refuses a statement
//! (docs/spec/cli.md#errors), through the binary on the engines of compose.yaml.

use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use super::common::proxy::Proxy;
use super::common::role::clickhouse_url;
use super::{bigbrotr, closed_port, example, urls};

const EVENT: &str = "a095f20f9395650cf9380b8edb224a6b248a1e924e8fd0ae2e1a9492a3305f18";

/// The exit code, stdout and stderr of `bigbrotr <args>` with these engine URLs.
fn run(args: &[&str], ch: &str, pg: &str) -> (Option<i32>, String, String) {
    let out = bigbrotr(
        args,
        &[
            ("BIGBROTR_CLICKHOUSE_URL", ch),
            ("BIGBROTR_POSTGRES_URL", pg),
        ],
    );
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (out.status.code(), text(out.stdout), text(out.stderr))
}

/// `url` with the host and port `at`.
fn moved(url: &str, at: &str) -> String {
    let (head, rest) = url.rsplit_once('@').unwrap();
    let (_, database) = rest.split_once('/').unwrap();
    format!("{head}@{at}/{database}")
}

/// `line` without its number of seconds, which has to be at least the `waits` between the tries: a slow host adds to
/// it.
fn at_least(waits: u64, line: &str) -> String {
    let (tries, s) = line.rsplit_once(" in ").unwrap();
    let s: u64 = s.strip_suffix(" s.").unwrap().parse().unwrap();
    assert!(s >= waits, "{line}");
    tries.to_owned()
}

// Property: a command whose engine takes no connection says where it looked, why, that it tried 3 times in 6 s, or in 2
// s where the answer is that an engine is down, and three ways forward, each a whole command with what it shows, the
// start of that engine first; with ClickHouse down it says that PostgreSQL answers. The document has the same facts as
// fields, and no text of either holds the password. Source of truth: docs/spec/cli.md#errors, its text for people line
// by line; a port of this host where nothing listens.
#[tokio::test]
async fn engine_down_names_address_and_cause() {
    let db = TempDb::with_views().await;
    let (ch, pg) = urls(&db);
    let at = format!("127.0.0.1:{}", closed_port());
    let no_ch = format!("http://bigbrotr:pw-marker@{at}/{}", db.name());
    let no_pg = format!("postgres://bigbrotr:pw-marker@{at}/{}", db.name());
    let file = example();
    let status = ["status", "-c", file.as_str()];
    let event = ["event", EVENT, "-c", file.as_str()];
    std::thread::scope(|s| {
        for (args, ch, pg, engine, waits) in [
            (&event[..], &no_ch, &pg, "clickhouse", 6),
            (&["doctor"], &no_ch, &pg, "clickhouse", 2),
            // Status answers without ClickHouse.
            (&status, &ch, &no_pg, "postgres", 2),
        ] {
            let at = &at;
            s.spawn(move || {
                let (code, out, text) = run(args, ch, pg);
                assert_eq!((code, out.as_str()), (Some(1), ""), "{args:?}: {text}");
                assert!(!text.contains("pw-marker"), "{text}");
                let mut lines = text.lines();
                let (name, address) = match engine {
                    "clickhouse" => ("ClickHouse", format!("http://{at}")),
                    _ => ("PostgreSQL", at.clone()),
                };
                assert_eq!(
                    lines.next().unwrap(),
                    format!("error: cannot reach {name} at {address}")
                );
                let tries = at_least(waits, lines.next().unwrap());
                assert_eq!(tries, "connection refused, 3 tries");
                if engine == "clickhouse" {
                    assert_eq!(
                        lines.next(),
                        Some("PostgreSQL answers: bigbrotr status shows the roles.")
                    );
                }
                let ways = format!(
                    "ways forward:
    docker compose up -d --no-recreate {engine}
                      starts it when it does not run
    docker compose ps -a {engine}
                      running? restarting?
    docker compose logs {engine} --tail 50
                      the last error"
                );
                assert_eq!(lines.collect::<Vec<_>>().join("\n"), ways);
            });
            s.spawn(move || {
                let (code, out, text) = run(&[args, &["--json"]].concat(), ch, pg);
                assert_eq!(code, Some(1), "{args:?}: {text}");
                assert!(!out.contains("pw-marker"), "{out}");
                let doc: Value = serde_json::from_str(&out).unwrap();
                assert_eq!(doc["type"], "/docs/problems#store-unavailable", "{doc}");
                assert_eq!(
                    (&doc["status"], &doc["engine"]),
                    (&503.into(), &engine.into())
                );
                assert!(
                    doc["address"].as_str().unwrap().ends_with(at.as_str()),
                    "{doc}"
                );
                assert_eq!(
                    doc["fix"],
                    serde_json::json!([
                        format!("docker compose up -d --no-recreate {engine}"),
                        format!("docker compose ps -a {engine}"),
                        format!("docker compose logs {engine} --tail 50")
                    ])
                );
            });
        }
    });
}

// Property: an engine that takes its first connection and closes it, as one that restarts, costs a command one wait
// and no error. Source of truth: docs/spec/cli.md#errors (3 tries in 6 s); a proxy to each engine of compose.yaml that
// closes one connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_carries_a_short_restart() {
    let db = TempDb::with_views().await;
    let (ch, pg) = urls(&db);
    let through = async |url: &str| {
        let (_, rest) = url.rsplit_once('@').unwrap();
        let proxy = Proxy::to(rest.split_once('/').unwrap().0.to_owned()).await;
        proxy.close_next(1);
        (moved(url, &proxy.addr.to_string()), proxy)
    };
    let ((ch, _one), (pg, _other)) = (through(&ch).await, through(&pg).await);
    let (code, out, text) = run(&["reconcile"], &ch, &pg);
    assert_eq!((code, text.as_str()), (Some(0), ""), "{out}");
    assert!(
        out.starts_with("ok\t") && out.contains("\ncursors\t"),
        "{out}"
    );
}

// Property: a statement that ClickHouse refuses for its memory limit is `store-refused` with the code of the engine,
// exits 1, says what helps and sends nobody to a container. Source of truth: docs/spec/cli.md#errors; the engine of
// compose.yaml, which counts the memory of a user of this test that may use 1 MiB.
#[tokio::test]
async fn engine_refusal_is_store_refused() {
    let db = TempDb::with_views().await;
    let limit = format!(
        "ALTER USER {} SETTINGS max_memory_usage = 1048576",
        db.user("collect")
    );
    db.clickhouse().query(&limit).execute().await.unwrap();
    let (ch, pg) = (clickhouse_url(&db, "collect"), urls(&db).1);
    let (code, out, _) = run(&["doctor", "--json"], &ch, &pg);
    let doc: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(code, Some(1), "{doc}");
    assert_eq!(doc["type"], "/docs/problems#store-refused", "{doc}");
    assert_eq!(doc["status"], 503, "{doc}");
    assert!(
        doc["detail"].as_str().unwrap().starts_with("code 241: "),
        "{doc}"
    );
    assert_eq!(
        (&doc["engine"], &doc["address"]),
        (&Value::Null, &Value::Null)
    );
    let (code, _, text) = run(&["doctor"], &ch, &pg);
    assert_eq!(code, Some(1), "{text}");
    assert!(
        text.starts_with(
            "error: ClickHouse refused a statement: over its memory limit\ncode 241: "
        ),
        "{text}"
    );
    assert!(text.contains("\n    bigbrotr status collect\n"), "{text}");
    assert!(!text.contains("docker"), "{text}");
}

// Property: no text and no document of a command that failed at an engine URL holds the password of the URL: a name
// that no resolver knows, a refused login, a database that is not there, a URL that cannot be read. Source of truth:
// docs/spec/cli.md#output ("named with its address, without a password"); a marker as the password.
#[tokio::test]
async fn no_password_in_any_text() {
    let db = TempDb::with_views().await;
    let (ch, pg) = urls(&db);
    let host = |url: &str| {
        let (_, rest) = url.rsplit_once('@').unwrap();
        rest.split_once('/').unwrap().0.to_owned()
    };
    let (ch_at, pg_at, name) = (host(&ch), host(&pg), db.name());
    std::thread::scope(|s| {
        for (ch, pg, code, says) in [
            (
                format!("http://bigbrotr:pw-marker@nowhere.invalid:8123/{name}"),
                pg.clone(),
                1,
                "name not found, 3 tries",
            ),
            (
                format!("http://bigbrotr:pw-marker@{ch_at}/{name}"),
                pg.clone(),
                2,
                "ClickHouse refused the login",
            ),
            (
                ch.clone(),
                format!("postgres://bigbrotr:pw-marker@nowhere.invalid/{name}"),
                1,
                "name not found, 3 tries",
            ),
            (
                ch.clone(),
                format!("postgres://bigbrotr:pw-marker@{pg_at}/{name}"),
                2,
                "PostgreSQL refused the login",
            ),
            (
                ch.clone(),
                format!("postgres://bigbrotr:pw-marker@{pg_at}:x/{name}"),
                2,
                "an engine URL cannot be read",
            ),
        ] {
            s.spawn(move || {
                let (exit, out, text) = run(&["doctor", "--json"], &ch, &pg);
                assert_eq!(exit, Some(code), "{text}");
                assert!(text.contains(says), "{text}");
                assert!(!text.contains("pw-marker") && !out.contains("pw-marker"));
            });
        }
    });
}
