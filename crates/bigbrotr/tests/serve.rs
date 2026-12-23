//! What an operator meets of serve (docs/spec/config.md#serve): the login link of `bigbrotr open`, the warning of
//! `doctor`, the start and the stop of the role, and `health serve`, through the binary.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::fs::{self, Permissions};
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use bigbrotr_store::testkit::TempDb;
use common::role::{Collect as Role, clickhouse_url, get, listening, postgres_url, wait_until};
use serde_json::Value;

mod common;

/// A folder of its own under the target folder, removed at the end of the test.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("serve_{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("secrets")).unwrap();
        Folder(dir)
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.0.join(name), text).unwrap();
        fs::set_permissions(self.0.join(name), Permissions::from_mode(0o600)).unwrap();
    }

    /// The binary with `args` in the folder, with the variables `env` only of those that it reads.
    fn command(&self, args: &[&str], env: &[(&str, &str)]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bigbrotr"));
        for (name, _) in std::env::vars() {
            if name.starts_with("BIGBROTR_") || name.starts_with("COMPOSE_") {
                cmd.env_remove(name);
            }
        }
        cmd.args(args)
            .current_dir(&self.0)
            .env("BIGBROTR_SEEDS", common::seeds(3_000_000))
            .env("BIGBROTR_SECRETS_DIR", "secrets")
            .envs(env.iter().copied())
            .stdin(Stdio::null());
        cmd
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> (Option<i32>, String, String) {
        let Output {
            status,
            stdout,
            stderr,
        } = self.command(args, env).output().unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (status.code(), text(stdout), text(stderr))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Property: `open` prints the login link of the token `ops`, or of the named one, and the command for another machine;
/// with the profile `proxy` on, from `.env` of the install folder or from the environment, also the link on the public
/// name. An unknown name exits 4 and prints no secret; a missing or empty file, one that others can read and one with a
/// bad line exit 2 and print no secret either. No log line holds the secret, also with the most detail. Source of truth:
/// the row of `open` in docs/spec/cli.md#short-commands, written out here, and the session of docs/spec/api.md#access.
#[test]
fn open_prints_login() {
    let folder = Folder::new("open");
    let (ops, read) = ("a1".repeat(24), "b2".repeat(24));
    let no_secret = |text: &str| {
        for secret in [&ops[..8], &read[..8]] {
            assert!(!text.contains(secret), "{text}");
        }
    };
    let missing = folder.run(&["open"], &[]);
    folder.write("secrets/serve_tokens", "# no token yet\n");
    let empty = folder.run(&["open"], &[]);
    for (code, stdout, stderr) in [missing, empty] {
        assert_eq!((code, stdout.as_str()), (Some(2), ""), "{stderr}");
        let first = "error: serve needs a tokens file with at least one token: secrets/serve_tokens is missing or empty\n";
        assert!(stderr.starts_with(first), "{stderr}");
    }

    let tokens = format!("ops bbt_{ops} unlimited ops\nlab bbt_{read} 200M read\n");
    folder.write("secrets/serve_tokens", &tokens);
    let two = |secret: &str| {
        format!(
            "on this machine:  http://127.0.0.1:7070/login?token=bbt_{secret}\n\
             from another machine, first:  ssh -L 7070:127.0.0.1:7070 <this host>\n"
        )
    };
    let public = |secret: &str| {
        let link = format!("https://nostr.example.org/login?token=bbt_{secret}");
        format!("{}on its public name:  {link}\n", two(secret))
    };
    let (code, stdout, stderr) = folder.run(&["open", "-vvv"], &[]);
    assert_eq!((code, stdout), (Some(0), two(&ops)), "{stderr}");
    no_secret(&stderr);
    assert_eq!(folder.run(&["open", "--token", "lab"], &[]).1, two(&read));

    let proxy = [
        ("COMPOSE_PROFILES", "proxy"),
        ("BIGBROTR_DOMAIN", "nostr.example.org"),
    ];
    assert_eq!(folder.run(&["open"], &proxy).1, public(&ops));
    assert_eq!(
        folder.run(&["open"], &proxy[..1]).1,
        two(&ops),
        "no name yet"
    );
    assert_eq!(folder.run(&["open"], &proxy[1..]).1, two(&ops), "no proxy");
    folder.write(
        ".env",
        "BIGBROTR_DATA=./data\nCOMPOSE_PROFILES=observe,proxy\nBIGBROTR_DOMAIN=nostr.example.org\n",
    );
    assert_eq!(folder.run(&["open"], &[]).1, public(&ops));
    let doc: Value = serde_json::from_str(&folder.run(&["open", "--json"], &[]).1).unwrap();
    assert_eq!(
        (&doc["format"], &doc["token"]),
        (&"bigbrotr.open/1".into(), &"ops".into())
    );
    assert_eq!(
        doc["public_link"],
        format!("https://nostr.example.org/login?token=bbt_{ops}")
    );

    let (code, stdout, stderr) = folder.run(&["open", "--token", "nope", "--json"], &[]);
    let problem: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        (code, &problem["what"]),
        (Some(4), &"token".into()),
        "{stdout}"
    );
    assert!(stderr.contains("its names: ops, lab"), "{stderr}");
    no_secret(&format!("{stdout}{stderr}"));

    folder.write(
        "secrets/serve_tokens",
        &format!("{tokens}phone bbt_{ops} 5 ops\n"),
    );
    let (code, stdout, stderr) = folder.run(&["open"], &[]);
    assert_eq!((code, stdout.as_str()), (Some(2), ""));
    assert!(stderr.contains("line 3: rows per minute"), "{stderr}");
    no_secret(&stderr);
    folder.write("secrets/serve_tokens", &tokens);
    let file = folder.0.join("secrets/serve_tokens");
    fs::set_permissions(&file, Permissions::from_mode(0o640)).unwrap();
    let (code, stdout, stderr) = folder.run(&["open"], &[]);
    assert_eq!((code, stdout.as_str()), (Some(2), ""));
    assert!(
        stderr.contains("chmod 600 secrets/serve_tokens"),
        "{stderr}"
    );
    no_secret(&stderr);
}

/// Property: `doctor` warns `public mode without a proxy` for `access = "public"` with neither the profile `proxy` nor
/// a trusted proxy, exit 0 and 3 with `--strict`; one of the two, or `private`, gives no warning. Source of truth:
/// docs/spec/cli.md#doctor.
#[tokio::test]
async fn public_without_proxy() {
    let db = TempDb::new().await;
    let folder = Folder::new(db.name());
    let base = |name: &str, default: &str| std::env::var(name).unwrap_or_else(|_| default.into());
    let ch = base(
        "BB_TEST_CLICKHOUSE",
        "http://bigbrotr:bigbrotr@127.0.0.1:18123",
    );
    let pg = base(
        "BB_TEST_POSTGRES",
        "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres",
    );
    let ch = format!("{}/{}", ch.trim_end_matches('/'), db.name());
    let pg = format!("{}/{}", pg.rsplit_once('/').unwrap().0, db.name());
    let doctor = |serve: &str, args: &[&str], more: &[(&str, &str)]| {
        folder.write(
            "bigbrotr.toml",
            &format!(
                "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"11GB\"\n[serve]\n{serve}\n"
            ),
        );
        let env = [
            ("BIGBROTR_CLICKHOUSE_URL", ch.as_str()),
            ("BIGBROTR_POSTGRES_URL", pg.as_str()),
            ("BIGBROTR_CONFIG", "bigbrotr.toml"),
        ];
        let args = [&["doctor", "--json"], args].concat();
        let (code, stdout, stderr) = folder.run(&args, &[&env, more].concat());
        let doc: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{e}: {stderr}"));
        let warns = doc["findings"].as_array().unwrap().iter().filter(|f| {
            f["key"] == "serve.access"
                && f["severity"] == "warning"
                && f["detail"]
                    .as_str()
                    .unwrap()
                    .starts_with("public mode without a proxy")
        });
        (code, warns.count(), doc["summary"]["warn"].clone())
    };
    let public = "access = \"public\"";
    assert_eq!(doctor(public, &[], &[]), (Some(0), 1, 1.into()));
    assert_eq!(doctor(public, &["--strict"], &[]), (Some(3), 1, 1.into()));
    let none = (Some(0), 0, Value::from(0));
    assert_eq!(
        doctor(
            public,
            &["--strict"],
            &[("COMPOSE_PROFILES", "observe,proxy")]
        ),
        none
    );
    let trusted = format!("{public}\ntrusted_proxies = [\"10.0.0.5\"]");
    assert_eq!(doctor(&trusted, &["--strict"], &[]), none);
    assert_eq!(doctor("access = \"private\"", &["--strict"], &[]), none);
    folder.write(
        ".env",
        "BIGBROTR_DATA=./data\nCOMPOSE_PROFILES=proxy\nBIGBROTR_DOMAIN=nostr.example.org\n",
    );
    assert_eq!(
        doctor(public, &["--strict"], &[]),
        none,
        "the profile of .env"
    );
}

/// The secret of the token of the tests, and the cookie key: neither may be in any output.
const SECRETS: [&str; 2] = ["a1b2c3d4", "c00c1ec0"];

fn clean(text: &str) {
    for secret in SECRETS {
        assert!(!text.contains(secret), "{text}");
    }
}

/// An installation with the table `[serve]` of `serve`, its tokens and its cookie key, and the environment of the role
/// on the test pair of `db`, on free ports of this computer.
async fn installed(db: &TempDb, serve: &str) -> (Folder, Vec<(&'static str, String)>) {
    let folder = Folder::new(db.name());
    folder.write(
        "bigbrotr.toml",
        &format!("[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"11GB\"\n[serve]\n{serve}\n"),
    );
    folder.write(
        "secrets/serve_tokens",
        &format!(
            "ops bbt_{} unlimited ops\nlab bbt_{} 5M read\n",
            SECRETS[0].repeat(6),
            "0".repeat(48)
        ),
    );
    folder.write(
        "secrets/serve_cookie_key",
        &format!("{}\n", SECRETS[1].repeat(8)),
    );
    let at = |name: &str| folder.0.join(name).display().to_string();
    let env = vec![
        ("BIGBROTR_CONFIG", at("bigbrotr.toml")),
        (
            "BIGBROTR_SEEDS",
            common::seeds(3_000_000).display().to_string(),
        ),
        ("BIGBROTR_SECRETS_DIR", at("secrets")),
        ("BIGBROTR_LISTEN", "127.0.0.1:0".to_owned()),
        ("BIGBROTR_METRICS_LISTEN", "127.0.0.1:0".to_owned()),
        (
            "BIGBROTR_CLICKHOUSE_URL",
            clickhouse_url(db, &db.reader().await),
        ),
        ("BIGBROTR_POSTGRES_URL", postgres_url(db)),
    ];
    (folder, env)
}

fn with(
    env: &[(&'static str, String)],
    more: &[(&'static str, &str)],
) -> Vec<(&'static str, String)> {
    let more = more
        .iter()
        .map(|(name, value)| (*name, (*value).to_owned()));
    env.iter().cloned().chain(more).collect()
}

/// The role once it serves, the address of its surfaces and its log line of the start.
async fn serving(env: &[(&'static str, String)]) -> (Role, SocketAddr, Value) {
    let role = Role::role("serve", env, &[], Stdio::null());
    wait_until("serve listens", &role, || async {
        role.count("\"access\"") > 0
    })
    .await;
    let log = role.log();
    let line = log.lines().find(|l| l.contains("\"access\"")).unwrap();
    let line: Value = serde_json::from_str(line).unwrap();
    let addr = line["addr"].as_str().unwrap().parse().unwrap();
    (role, addr, line)
}

/// The status and the body of one GET of a surface.
fn page(addr: SocketAddr, path: &str) -> (u16, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    s.write_all(
        format!("GET {path} HTTP/1.1\r\nHost: serve\r\nConnection: close\r\n\r\n").as_bytes(),
    )
    .unwrap();
    let mut text = String::new();
    s.read_to_string(&mut text).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    (head[9..12].parse().unwrap(), body.to_owned())
}

/// Property: `serve` starts from the file, the tokens and the cookie key of an installation; its start line names the
/// access mode and the tokens; it answers the API document on its address, and `/readyz` and `health serve` say that it
/// is ready. A surface that `[serve] surfaces` leaves out answers nothing. SIGTERM ends it with exit 0 and SIGINT with
/// 130, and no line of its log holds a secret. Source of truth: docs/spec/api.md#access (the session),
/// docs/spec/deploy.md#monitoring (`/readyz`), docs/spec/config.md#serve (`surfaces`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_starts_and_stops() {
    let db = TempDb::new().await;
    for (serve, signal, exit, document) in [
        ("", "TERM", 0, 200),
        ("surfaces = [\"web\"]", "INT", 130, 404),
    ] {
        let (folder, env) = installed(&db, serve).await;
        let (role, addr, line) = serving(&env).await;
        assert_eq!(
            (&line["access"], &line["tokens"]),
            (&"private".into(), &"2 (ops, lab)".into())
        );
        let (status, body) = page(addr, "/openapi.json");
        assert_eq!(status, document, "{body}");
        if document == 200 {
            assert!(serde_json::from_str::<Value>(&body).unwrap()["openapi"].is_string());
        }
        // No request has a caller yet, the one from this computer included.
        let data = if document == 200 { 401 } else { 404 };
        assert_eq!(page(addr, "/v1/events").0, data);
        assert_eq!(get(listening(&role).await, "/readyz").await.unwrap().0, 200);
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        assert_eq!(
            folder.run(&["health", "serve"], &env),
            (Some(0), String::new(), String::new())
        );
        let (status, log) = role.signal(signal).await;
        assert_eq!(status.code(), Some(exit), "{log}");
        clean(&log);
        assert!(!log.contains("\"level\":\"warn\""), "{log}");
    }
}

/// Property: serve refuses, before it listens: with exit 2 a missing or empty tokens file, a cookie key that is
/// missing, that others can read or that is not 64 hex characters, and a listen address that is none; with exit 1 an
/// address that another process holds. The refusal names the file or the variable and what to do, and holds no byte of
/// a secret. Source of truth: docs/spec/api.md#access, docs/spec/security.md#secrets (the file rules).
#[tokio::test]
async fn serve_refuses_to_start() {
    let db = TempDb::new().await;
    let (folder, env) = installed(&db, "").await;
    let refused = |more: &[(&'static str, &str)], code: i32, says: &[&str]| {
        let env = with(&env, more);
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let (exit, stdout, stderr) = folder.run(&["serve"], &env);
        assert_eq!((exit, stdout.as_str()), (Some(code), ""), "{stderr}");
        for text in says {
            assert!(stderr.contains(text), "{text}: {stderr}");
        }
        clean(&stderr);
    };
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = taken.local_addr().unwrap().to_string();
    refused(
        &[("BIGBROTR_LISTEN", &addr)],
        1,
        &[&addr, "set BIGBROTR_LISTEN to a free address"],
    );
    refused(
        &[("BIGBROTR_LISTEN", "localhost")],
        2,
        &[
            "BIGBROTR_LISTEN is not an address and port",
            "127.0.0.1:7070",
        ],
    );

    let key = folder.0.join("secrets/serve_cookie_key");
    fs::set_permissions(&key, Permissions::from_mode(0o644)).unwrap();
    refused(&[], 2, &["the key of the session cookie", "chmod 600"]);
    folder.write("secrets/serve_cookie_key", &SECRETS[1].repeat(7));
    refused(
        &[],
        2,
        &[
            "it is not one line of 64 hex characters",
            "bigbrotr init --secrets",
        ],
    );
    fs::remove_file(&key).unwrap();
    refused(
        &[],
        2,
        &["serve_cookie_key", "missing", "bigbrotr init --secrets"],
    );

    folder.write("secrets/serve_tokens", "# none\n");
    let none = "serve needs a tokens file with at least one token";
    refused(&[], 2, &[none, "printf"]);
    fs::remove_file(folder.0.join("secrets/serve_tokens")).unwrap();
    refused(&[], 2, &[none]);
}

/// Property: serve logs `public mode without a proxy` at its start for `access = "public"` with neither the profile
/// `proxy` nor a trusted proxy, and nothing with one of them. An address of this host that others reach gives the
/// warning of plain HTTP, but not in the release Compose, whose container address the host publishes on its loopback
/// address only. Source of truth: docs/spec/security.md#public-mode, docs/spec/api.md#access (the session).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_warns_what_stands_open() {
    let db = TempDb::new().await;
    let (public, plain) = (
        "public mode without a proxy",
        "plain HTTP on a non-loopback address",
    );
    let open = "access = \"public\"";
    let trusted = format!("{open}\ntrusted_proxies = [\"10.0.0.5\"]");
    let every = ("BIGBROTR_LISTEN", "0.0.0.0:0");
    let edge = ("BIGBROTR_EDGE_SUBNET", "172.31.255.0/28");
    let proxy = ("COMPOSE_PROFILES", "proxy");
    for (serve, more, warns) in [
        (open, vec![], vec![public]),
        (open, vec![proxy], vec![]),
        (&trusted, vec![], vec![]),
        ("", vec![every], vec![plain]),
        ("", vec![every, edge], vec![]),
        (open, vec![every, edge], vec![public]),
    ] {
        let (_folder, env) = installed(&db, serve).await;
        let (role, ..) = serving(&with(&env, &more)).await;
        let (status, log) = role.term().await;
        assert_eq!(status.code(), Some(0), "{log}");
        let said: Vec<&str> = [public, plain]
            .into_iter()
            .filter(|w| log.contains(w))
            .collect();
        assert_eq!(said, warns, "{serve} {more:?}\n{log}");
    }
}

/// Property: `health serve` exits 1 with one line when an engine does not answer, and on the database of a later release,
/// where serve exits 2. While it runs it holds the schema lock under its name; an announced migration takes the lock from it, and it
/// answers on. Source of truth: docs/spec/deploy.md#upgrade (the start table, steps 1 and 2) and #monitoring.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_and_the_schema() {
    let db = TempDb::new().await;
    let (folder, env) = installed(&db, "").await;
    let health = |more: &[(&'static str, &str)]| {
        let env = with(&env, more);
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let (code, stdout, stderr) = folder.run(&["health", "serve"], &env);
        assert_eq!(
            (stdout.as_str(), stderr.lines().count()),
            ("", 1),
            "{stderr}"
        );
        assert!(stderr.starts_with("serve is not ready: "), "{stderr}");
        code
    };
    let closed = "postgres://bigbrotr:bigbrotr@127.0.0.1:9/none";
    assert_eq!(health(&[("BIGBROTR_POSTGRES_URL", closed)]), Some(1));

    let (role, addr, _) = serving(&env).await;
    let held = async || {
        db.postgres()
            .query_one(
                "SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid WHERE l.locktype = 'advisory' \
                 AND l.mode = 'ShareLock' AND l.granted AND a.application_name = 'bigbrotr serve' AND l.database = \
                 (SELECT oid FROM pg_database WHERE datname = current_database())",
                &[],
            )
            .await
            .unwrap()
            .get::<_, i64>(0)
    };
    assert_eq!(held().await, 1);
    // A `migrate` that waits (step 1): its row, and its key "bbmigrat" held by a session that began before the row.
    db.postgres()
        .batch_execute(
            "SELECT pg_advisory_lock(x'62626d6967726174'::bigint); \
             INSERT INTO migration_announce (id, version, at) VALUES (1, '9999_next', now())",
        )
        .await
        .unwrap();
    wait_until("serve lets the lock go", &role, || async {
        held().await == 0
    })
    .await;
    assert_eq!(page(addr, "/openapi.json").0, 200);
    db.postgres()
        .batch_execute("DELETE FROM migration_announce")
        .await
        .unwrap();
    wait_until("serve takes the lock again", &role, || async {
        held().await == 1
    })
    .await;
    let (status, log) = role.term().await;
    assert_eq!(status.code(), Some(0), "{log}");

    db.clickhouse()
        .query(
            "INSERT INTO schema_migrations (version, name, sha256, applied) \
             VALUES (9999, 'from_a_later_release', repeat('0', 64), now64(3))",
        )
        .execute()
        .await
        .unwrap();
    assert_eq!(health(&[]), Some(1));
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let (code, _, stderr) = folder.run(&["serve"], &env);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.contains("schema is newer than this binary"),
        "{stderr}"
    );
}
