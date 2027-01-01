//! What an operator meets of serve : the login link of `bigbrotr login-link`, the warning of
//! `doctor`, the start and the stop of the role, and `health serve`, through the binary.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::fs::{self, Permissions};
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

use bigbrotr_store::migrations::SchemaLock;
use bigbrotr_store::testkit::TempDb;
use common::closed_port;
use common::proxy::Proxy;
use common::role::{
    Collect as Role, clickhouse_url, get, health, listening, postgres_url, wait_until,
};
use serde_json::{Value, json};

mod common;
#[path = "serve/nip85.rs"]
mod nip85;
#[path = "common/record.rs"]
mod record;
#[path = "serve/relay.rs"]
mod relay;
#[path = "../../query/tests/common/mod.rs"]
mod rows;
#[path = "serve/token.rs"]
mod token;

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

/// A server on a free port of this computer that answers every connection with `answer` and closes it: the port, and the
/// requests that came.
fn answering(answer: String) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&asked);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut head = [0; 4096];
            let n = stream.read(&mut head).unwrap_or(0);
            let head = String::from_utf8_lossy(&head[..n]).into_owned();
            seen.lock().unwrap().push(head);
            let _ = stream.write_all(answer.as_bytes());
        }
    });
    (port, asked)
}

fn http(body: &str) -> String {
    let length = body.len();
    format!("HTTP/1.1 200 OK\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}")
}

/// Property: where no serve answers `open` prints no link, exits 1 and names the command that starts serve: with a port
/// where nothing listens, and with one where another program answers, a page, a JSON of its own, or bytes that are no
/// HTTP. The question holds no secret, because another program can read it. Source of truth: the row of `open` in
/// docs/spec/cli.md#short-commands.
#[test]
fn open_needs_a_serve() {
    let folder = Folder::new("open-no-serve");
    let secret = "a1".repeat(24);
    let tokens = format!("ops bbt_{secret} unlimited ops\n");
    folder.write("secrets/serve_tokens", &tokens);
    let refused = |port: &str, title: &str, fix: &[&str]| {
        folder.write("bigbrotr.toml", &format!("[serve]\nport = {port}\n"));
        let (code, stdout, stderr) = folder.run(&["login-link"], &[]);
        assert_eq!((code, stdout.as_str()), (Some(1), ""), "{stderr}");
        assert!(stderr.starts_with(&format!("error: {title}")), "{stderr}");
        for line in fix {
            assert!(stderr.contains(line), "{stderr}");
        }
        let (code, stdout, stderr) = folder.run(&["login-link", "--json"], &[]);
        let doc: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(code, Some(1));
        assert_eq!(doc["type"], "/guide#serve-unavailable");
        assert!(doc["fix"][0].as_str().unwrap().starts_with(fix[0]), "{doc}");
        assert!(!format!("{stdout}{stderr}").contains(&secret[..8]));
    };
    let up = "docker compose up -d --no-recreate serve";
    refused(
        &closed_port().to_string(),
        "serve does not run",
        &[up, "docker compose logs serve"],
    );
    for other in [
        http("<h1>it works</h1>"),
        http("{\"format\": \"another/1\"}"),
        "SSH-2.0-OpenSSH_10.0\r\n".to_owned(),
    ] {
        let (port, asked) = answering(other);
        let title = format!("another program answers at 127.0.0.1:{port}");
        refused(&port, &title, &["set port in [serve]", "bigbrotr apply"]);
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 2);
        assert!(asked[0].starts_with("GET /v1 HTTP/1.1\r\n"), "{asked:?}");
        assert!(!asked.concat().contains(&secret[..8]), "{asked:?}");
    }
    // A port that Docker holds for a container in its start: the connection is taken and closed.
    refused(&answering(String::new()).0, "serve does not run", &[up]);
}

/// Property: `open` prints the login link of the token `ops`, or of the named one, and the command for another machine;
/// with an address and its certificate in `[serve]` also the link there; the port of 127.0.0.1 is that of `[serve]`. An unknown name exits 4 and prints no secret; a missing
/// or empty file, one that others can read and one with a bad line exit 2 and print no secret either. No log line holds
/// the secret, also with the most detail. Source of truth: the row of `open` in docs/spec/cli.md#short-commands, written
/// out here, and the session of docs/spec/api.md#access. The serve is the answer that `private` mode gives without a
/// token; the real one: `one_mode_for_tokens`.
#[test]
fn open_prints_login() {
    let folder = Folder::new("open");
    let (port, _) = answering(http(
        include_str!("../../core/tests/problems.jsonl")
            .lines()
            .next()
            .unwrap(),
    ));
    let settings =
        |serve: &str| folder.write("bigbrotr.toml", &format!("[serve]\nport = {port}\n{serve}"));
    settings("");
    let run = |args: &[&str]| folder.run(args, &[]);
    let (ops, read) = ("a1".repeat(24), "b2".repeat(24));
    let no_secret = |text: &str| {
        for secret in [&ops[..8], &read[..8]] {
            assert!(!text.contains(secret), "{text}");
        }
    };
    let missing = run(&["login-link"]);
    folder.write("secrets/serve_tokens", "# no token yet\n");
    let empty = run(&["login-link"]);
    for (code, stdout, stderr) in [missing, empty] {
        assert_eq!((code, stdout.as_str()), (Some(2), ""), "{stderr}");
        let first = "error: serve needs a tokens file with at least one token: secrets/serve_tokens is missing or empty\n";
        assert!(stderr.starts_with(first), "{stderr}");
    }

    let tokens = format!("ops bbt_{ops} unlimited ops\nlab bbt_{read} 200M read\n");
    folder.write("secrets/serve_tokens", &tokens);
    let two = |secret: &str| {
        format!(
            "on this machine:  http://127.0.0.1:{port}/login?token=bbt_{secret}\n\
             from another machine, first:  ssh -L {port}:127.0.0.1:{port} <this host>\n"
        )
    };
    let public = |secret: &str| {
        let link = format!("https://nostr.example.org/login?token=bbt_{secret}");
        format!("{}on its public name:  {link}\n", two(secret))
    };
    let (code, stdout, stderr) = run(&["login-link", "-vvv"]);
    assert_eq!((code, stdout), (Some(0), two(&ops)), "{stderr}");
    no_secret(&stderr);
    assert_eq!(run(&["login-link", "--token", "lab"]).1, two(&read));

    settings("url = \"https://nostr.example.org\"\nhttps = true\n");
    assert_eq!(run(&["login-link"]).1, public(&ops));
    let doc: Value = serde_json::from_str(&run(&["login-link", "--json"]).1).unwrap();
    assert_eq!(
        (&doc["format"], &doc["token"]),
        (&"bigbrotr.login_link/1".into(), &"ops".into())
    );
    assert_eq!(
        doc["public_link"],
        format!("https://nostr.example.org/login?token=bbt_{ops}")
    );

    let (code, stdout, stderr) = run(&["login-link", "--token", "nope", "--json"]);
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
    let (code, stdout, stderr) = run(&["login-link"]);
    assert_eq!((code, stdout.as_str()), (Some(2), ""));
    assert!(stderr.contains("line 3: rows per minute"), "{stderr}");
    no_secret(&stderr);
    folder.write("secrets/serve_tokens", &tokens);
    let file = folder.0.join("secrets/serve_tokens");
    fs::set_permissions(&file, Permissions::from_mode(0o640)).unwrap();
    let (code, stdout, stderr) = run(&["login-link"]);
    assert_eq!((code, stdout.as_str()), (Some(2), ""));
    assert!(
        stderr.contains("chmod 600 secrets/serve_tokens"),
        "{stderr}"
    );
    no_secret(&stderr);
}

/// Property: `doctor` warns `public mode without a proxy` for `access = "public"` with neither `https` nor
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
                "[collect]\nrelays = [\"wss://relay.example.com\"]\n[machine]\nmemory = \"11GB\"\n[serve]\n{serve}\n"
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
    // Each role runs: one that does not is a warning of its own.
    let mut running = Vec::new();
    for role in ["collect", "census", "maintain", "serve"] {
        let lock = SchemaLock::shared(db.store(), role).await.unwrap();
        running.push(lock.unwrap());
    }
    let public = "access = \"public\"";
    assert_eq!(doctor(public, &[], &[]), (Some(0), 1, 1.into()));
    assert_eq!(doctor(public, &["--strict"], &[]), (Some(3), 1, 1.into()));
    let none = (Some(0), 0, Value::from(0));
    let https = format!("{public}\nurl = \"https://nostr.example.org\"\nhttps = true");
    assert_eq!(doctor(&https, &["--strict"], &[]), none);
    let trusted = format!("{public}\ntrusted_proxies = [\"10.0.0.5\"]");
    assert_eq!(doctor(&trusted, &["--strict"], &[]), none);
    assert_eq!(doctor("access = \"private\"", &["--strict"], &[]), none);
}

/// The secret of the token of the tests, and the cookie key: neither may be in any output.
const SECRETS: [&str; 2] = ["a1b2c3d4", "c00c1ec0"];

fn clean(text: &str) {
    for secret in SECRETS {
        assert!(!text.contains(secret), "{text}");
    }
}

/// The secret of the token `ops`, and that of `lab`, which has the scope `read`.
fn ops() -> String {
    format!("bbt_{}", SECRETS[0].repeat(6))
}

fn lab() -> String {
    format!("bbt_{}", "0".repeat(48))
}

/// An installation with the table `[serve]` of `serve`, its secret files, and the environment of the role on the test
/// pair of `db`, on free ports of this computer.
async fn installed(db: &TempDb, serve: &str) -> (Folder, Vec<(&'static str, String)>) {
    let folder = Folder::new(db.name());
    folder.write(
        "bigbrotr.toml",
        &format!("[collect]\nrelays = [\"wss://relay.example.com\"]\n[machine]\nmemory = \"11GB\"\n[serve]\n{serve}\n"),
    );
    folder.write(
        "secrets/serve_tokens",
        &format!("ops {} unlimited ops\nlab {} 5M read\n", ops(), lab()),
    );
    folder.write(
        "secrets/serve_cookie_key",
        &format!("{}\n", SECRETS[1].repeat(8)),
    );
    // The role logs in with this name, and the test engine gives every user the password of its URL.
    db.real_user("reader_public").await;
    folder.write(
        "secrets/ch_reader_public",
        &format!("{}\n", db.clickhouse_password()),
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

/// The status, the head and the body of one GET of a surface, with the lines `headers`.
fn page(addr: SocketAddr, path: &str, headers: &[&str]) -> (u16, String, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    let headers: String = headers.iter().map(|line| format!("{line}\r\n")).collect();
    s.write_all(
        format!("GET {path} HTTP/1.1\r\nHost: serve\r\nConnection: close\r\n{headers}\r\n")
            .as_bytes(),
    )
    .unwrap();
    let mut bytes = Vec::new();
    s.read_to_end(&mut bytes).unwrap();
    // a font has no text
    let text = String::from_utf8_lossy(&bytes);
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    (
        head[9..12].parse().unwrap(),
        head.to_owned(),
        body.to_owned(),
    )
}

/// The status of one GET with the token `secret`.
fn status_of(addr: SocketAddr, path: &str, secret: &str) -> u16 {
    page(addr, path, &[&format!("Authorization: Bearer {secret}")]).0
}

/// The status row of serve: its state, its address, its access mode and the requests that it counts.
async fn status_row(db: &TempDb) -> Option<(String, String, String, i64)> {
    let sql = "SELECT state, fields->>'listen', fields->>'access_mode', (fields->>'requests')::bigint \
               FROM role_status WHERE role = 'serve'";
    let row = db.postgres().query_opt(sql, &[]).await.unwrap()?;
    Some((row.get(0), row.get(1), row.get(2), row.get(3)))
}

/// Property: `serve` starts from the file, the tokens and the cookie key of an installation; its start line names the
/// access mode and the tokens; it answers the API document on its address to a token and to nobody else, the bytes of `schema openapi`, and `/readyz`
/// and `health serve` say that it is ready. A surface that `[serve] surfaces` leaves out answers nothing. SIGTERM ends it
/// with exit 0 and SIGINT with 130, and no line of its log and no part of `/v1/config` or `/config` holds a secret. Its status row says
/// `running` with the address, the access mode and the requests while it runs, and `stopped` after both signals. Source
/// of truth: docs/spec/api.md#access (the session), docs/spec/deploy.md#monitoring (`/readyz`), docs/spec/config.md#serve
/// (`surfaces`), docs/spec/data.md#postgresql (`role_status`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_starts_and_stops() {
    let db = TempDb::new().await;
    for (serve, signal, exit, document) in
        [("", "TERM", 0, 200), ("doors = [\"web\"]", "INT", 130, 404)]
    {
        let (folder, env) = installed(&db, serve).await;
        let (role, addr, line) = serving(&env).await;
        assert_eq!(
            (&line["access"], &line["tokens"]),
            (&"private".into(), &"2 (ops, lab)".into())
        );
        assert_eq!(page(addr, "/openapi.json", &[]).0, 401);
        let bearer = format!("Authorization: Bearer {}", ops());
        let (status, _, body) = page(addr, "/openapi.json", &[&bearer]);
        assert_eq!(status, document, "{body}");
        if document == 200 {
            assert!(serde_json::from_str::<Value>(&body).unwrap()["openapi"].is_string());
            // the command reads no engine: it has no environment that names one
            let printed = folder.run(&["schema", "openapi"], &[]);
            assert_eq!(printed, (Some(0), body, String::new()));
        }
        assert_eq!(status_of(addr, "/v1/nothing", &ops()), 404);
        assert_eq!(status_of(addr, "/v1/meta", &ops()), document);
        if document == 200 {
            wait_until("the status row of serve", &role, || async {
                status_row(&db).await.is_some_and(|row| row.3 > 0)
            })
            .await;
            let (state, listen, access, _) = status_row(&db).await.unwrap();
            let shown = [state, listen, access].map(Value::from);
            assert_eq!(
                shown,
                ["running".into(), line["addr"].clone(), "private".into()]
            );
            {
                let (status, _, config) = page(addr, "/v1/config", &[&bearer]);
                assert_eq!(status, 200, "{config}");
                clean(&config);
                for file in fs::read_dir(folder.0.join("secrets")).unwrap() {
                    let text = fs::read_to_string(file.unwrap().path()).unwrap();
                    for word in text.split_whitespace().filter(|w| w.len() > 10) {
                        assert!(!config.contains(word), "{word}");
                    }
                }
            }
        }
        let port = listening(&role).await;
        wait_until("the first look at the engines", &role, || async {
            get(port, "/readyz").await.unwrap().0 == 200
        })
        .await;
        assert_eq!(health("serve", port), (Some(0), String::new()));
        let (status, log) = role.signal(signal).await;
        assert_eq!(status.code(), Some(exit), "{log}");
        assert_eq!(status_row(&db).await.unwrap().0, "stopped");
        clean(&log);
        assert!(!log.contains("\"level\":\"warn\""), "{log}");
    }
}

/// Property: a serve that finds no ClickHouse at its start, and one that loses it later, shows how the installation is, by
/// PostgreSQL alone, and says that the database of the events did not answer in time; once it answers, so does the page, and the
/// schema lock is held. Source of truth: a proxy that this test turns on and off.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_installation_is_shown_without_clickhouse() {
    let db = TempDb::new().await;
    record::governor(&db).await;
    let proxy = Proxy::to(db.clickhouse_addr().to_owned()).await;
    let (_folder, mut env) = installed(&db, "access = \"public\"").await;
    for (name, url) in &mut env {
        if *name == "BIGBROTR_CLICKHOUSE_URL" {
            *url = url.replace(db.clickhouse_addr(), &proxy.addr.to_string());
        }
    }
    proxy.set(false);
    let (role, addr, _) = serving(&env).await;
    let bearer = format!("Authorization: Bearer {}", ops());
    for is_up in [false, true, false, true] {
        proxy.set(is_up);
        let (status, _, body) = page(addr, "/v1/installation", &[&bearer]);
        assert_eq!(status, 200, "{body}");
        let doc: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(doc["record_answers"], is_up, "{body}");
        assert_eq!(doc["disk"]["free"], 900_000_000_000_u64);
        // of a visitor too
        let (status, _, html) = page(addr, "/installation", &[]);
        assert_eq!(
            (status, html.contains("did not answer in time")),
            (200, !is_up)
        );
    }
    wait_until("serve takes the lock", &role, || async {
        locks(&db).await == 1
    })
    .await;
}

/// Property: the page says what this installation signs and to whom that goes, by the settings, and shows no secret path of a
/// relay. Source of truth: the file written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_it_signs_is_what_the_settings_say() {
    let db = TempDb::new().await;
    let secret = "a1".repeat(32);
    let monitor = format!(
        "[monitor]\npublish = true\npublish_to = [\"wss://one.example.com\", \"wss://two.example.com/{secret}\"]\n\
         [rank]\npublish_to = [\"wss://one.example.com\"]"
    );
    let (_folder, env) = installed(&db, &monitor).await;
    let (_role, addr, _) = serving(&env).await;
    let bearer = format!("Authorization: Bearer {}", ops());
    let (status, _, body) = page(addr, "/v1/installation", &[&bearer]);
    assert_eq!(status, 200, "{body}");
    let doc: Value = serde_json::from_str(&body).unwrap();
    let signs = doc["signs"].as_array().unwrap().iter();
    let signs: Vec<_> = signs
        .map(|one| (&one["nip"], &one["is_on"], &one["also_sent_to"]))
        .collect();
    let to = json!(["wss://one.example.com", "wss://two.example.com/…"]);
    assert_eq!(
        signs,
        [
            (&json!("66"), &json!(true), &to),
            (&json!("85"), &json!(false), &json!([]))
        ]
    );
    assert!(!body.contains(&secret));
}

/// Property: `login-link` prints the link of a serve that runs, and the link logs in, in each access mode, with a seed list or
/// with none, and with the API off; once that serve has ended, it prints no link. A serve with no list that it can
/// read says so in its log, and `/v1/config` has no plan of collect, which are the rates of the list; every
/// other part stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_login_link_logs_in() {
    let db = TempDb::new().await;
    for (serve, seeds) in [
        ("", true),
        ("access = \"public\"", false),
        ("access = \"public\"\ndoors = [\"web\"]", false),
    ] {
        let (folder, mut env) = installed(&db, serve).await;
        if !seeds {
            // Not an empty value: a build can ship a list.
            env.push(("BIGBROTR_SEEDS", "/no-such-folder/seeds.txt".to_owned()));
        }
        let (role, addr, _) = serving(&env).await;
        folder.write(
            "bigbrotr.toml",
            &format!("[serve]\nport = {}\n", addr.port()),
        );
        let (code, link, stderr) = folder.run(&["login-link", "--json"], &[]);
        assert_eq!(code, Some(0), "{serve}: {stderr}");
        let link: Value = serde_json::from_str(&link).unwrap();
        let link = link["link"].as_str().unwrap();
        let path = link.strip_prefix(&format!("http://{addr}")).unwrap();
        let (status, head, _) = page(addr, path, &[]);
        assert_eq!(status, 303, "{head}");
        assert!(head.to_lowercase().contains("\nset-cookie: "), "{head}");

        let bearer = format!("Authorization: Bearer {}", ops());
        if !serve.contains("doors") {
            let (_, _, doc) = page(addr, "/v1/config", &[&bearer]);
            let doc: Value = serde_json::from_str(&doc).unwrap();
            assert_eq!(doc["collect"].is_null(), !seeds, "{doc}");
            for part in ["memory", "disk"] {
                assert!(doc[part].is_object(), "{part}: {doc}");
            }
        }
        let (status, log) = role.term().await;
        assert_eq!(status.code(), Some(0), "{log}");
        assert_eq!(log.contains("no seed list"), !seeds, "{log}");
        let (code, stdout, stderr) = folder.run(&["login-link"], &[]);
        assert_eq!((code, stdout.as_str()), (Some(1), ""), "{stderr}");
        assert!(stderr.starts_with("error: serve does not run"), "{stderr}");
    }
}

/// Property: serve refuses, before it listens: with exit 2 a missing or empty tokens file, one with a line that does
/// not parse, by its number, and a listen address that is none; with exit 1 an address that another process holds. The
/// refusal names the file or the variable and what to do, and holds no byte of a secret. Source of truth:
/// docs/spec/api.md#access ("refuses to start if a line does not parse").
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

    for (line, why) in [
        (format!("lab {} read", lab()), "a line has four fields"),
        (format!("lab {} 5M admin", lab()), "a scope is"),
    ] {
        folder.write(
            "secrets/serve_tokens",
            &format!(
                "# name secret quota scope\nops {} unlimited ops\n{line}\n",
                ops()
            ),
        );
        refused(&[], 2, &["secrets/serve_tokens", "line 3", why]);
    }
    folder.write("secrets/serve_tokens", "# none\n");
    let none = "serve needs a tokens file with at least one token";
    refused(&[], 2, &[none, "printf"]);
    fs::remove_file(folder.0.join("secrets/serve_tokens")).unwrap();
    refused(&[], 2, &[none]);
}

/// `key_file_rules` for the secret files of serve. Property: with a tokens file, a cookie key or a password of
/// `reader_public` that is missing, that others can read, that is a FIFO or larger than 4 KiB, or whose text is not what
/// it has to hold, serve exits 2 with the file, the reason and what to do, and prints no byte of the file; in `private`
/// mode it does not ask for the password of `reader_public`. Source of truth: docs/spec/security.md#secrets ("File
/// rules"), and the files written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn key_file_rules() {
    let db = TempDb::new().await;
    let (folder, env) = installed(&db, "access = \"public\"").await;
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let refused = |name: &str, why: &str| {
        let (exit, stdout, stderr) = folder.run(&["serve"], &env);
        assert_eq!((exit, stdout.as_str()), (Some(2), ""), "{name}: {stderr}");
        assert!(
            stderr.contains(&format!("secrets/{name}")),
            "{name}: {stderr}"
        );
        assert!(stderr.contains(why), "{name}: {why}: {stderr}");
        clean(&stderr);
    };
    let (key, secret) = (SECRETS[1], SECRETS[0]);
    for (name, bad, why) in [
        ("serve_tokens", format!("ops bbt_{secret} ops\n"), "line 1"),
        ("serve_cookie_key", key.repeat(7), "64 hex characters"),
        (
            "ch_reader_public",
            format!("{secret}\n{secret}\n"),
            "one line",
        ),
    ] {
        let path = folder.0.join("secrets").join(name);
        let good = fs::read_to_string(&path).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o640)).unwrap();
        refused(name, "chmod 600");
        folder.write(&format!("secrets/{name}"), &secret.repeat(513));
        refused(name, "more than 4096 bytes");
        folder.write(&format!("secrets/{name}"), &bad);
        refused(name, why);
        fs::remove_file(&path).unwrap();
        refused(name, "missing");
        let fifo = Command::new("mkfifo").arg("-m600").arg(&path).status();
        assert!(fifo.unwrap().success());
        refused(name, "a FIFO, not a regular file");
        fs::remove_file(&path).unwrap();
        folder.write(&format!("secrets/{name}"), &good);
    }

    fs::remove_file(folder.0.join("secrets/ch_reader_public")).unwrap();
    let toml = folder.0.join("bigbrotr.toml");
    let private = fs::read_to_string(&toml)
        .unwrap()
        .replace("public", "private");
    fs::write(&toml, private).unwrap();
    let env: Vec<(&str, String)> = env.iter().map(|(k, v)| (*k, (*v).to_owned())).collect();
    let (role, ..) = serving(&env).await;
    let (status, log) = role.term().await;
    assert_eq!(status.code(), Some(0), "{log}");
}

/// A connection of the archive relay in frames written and read here: a text of at most 125 bytes goes out, any comes in.
struct Socket(TcpStream);

impl Socket {
    fn open(addr: SocketAddr, secret: &str) -> Socket {
        let mut s = TcpStream::connect(addr).unwrap();
        let head = format!(
            "GET /relay HTTP/1.1\r\nHost: serve\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
             Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Authorization: Bearer {secret}\r\n\r\n"
        );
        s.write_all(head.as_bytes()).unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            s.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        let head = String::from_utf8(head).unwrap();
        assert!(head.starts_with("HTTP/1.1 101 "), "{head}");
        Socket(s)
    }

    /// Sends `text`, masked with zeros, and reads until a message starts with one of `ends`.
    fn ask(&mut self, text: &str, ends: &[&str]) -> String {
        let length = u8::try_from(text.len()).unwrap();
        assert!(length < 126);
        let frame = [&[0x81, 0x80 | length, 0, 0, 0, 0], text.as_bytes()].concat();
        self.0.write_all(&frame).unwrap();
        loop {
            let mut head = [0; 2];
            self.0.read_exact(&mut head).unwrap();
            let length = match head[1] {
                126 => {
                    let mut long = [0; 2];
                    self.0.read_exact(&mut long).unwrap();
                    usize::from(u16::from_be_bytes(long))
                }
                short => usize::from(short),
            };
            let mut body = vec![0; length];
            self.0.read_exact(&mut body).unwrap();
            let body = String::from_utf8_lossy(&body).into_owned();
            assert_ne!(head[0], 0x88, "closed: {body}");
            if ends.iter().any(|end| body.starts_with(end)) {
                return body;
            }
        }
    }
}

/// Property: the tokens of the file are in force by themselves, with no signal and no stop: a new token opens, one whose
/// line is gone does not, and a session of it neither; an open connection of the archive relay with it stays open, and
/// its next request is refused. A file that a start refuses changes nothing: the tokens in force stay, and one line of
/// the log names the file and the reason, also for one that is away or open to others. Source of truth:
/// docs/spec/api.md#access ("serve looks at the file") and docs/spec/security.md#public-mode (the end of a session).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tokens_file_is_read_by_itself() {
    let db = TempDb::new().await;
    let (folder, env) = installed(&db, "").await;
    let (role, addr, _) = serving(&env).await;
    let link = format!("/login?token={}", ops());
    let (status, head, _) = page(addr, &link, &[]);
    assert_eq!(status, 303, "{head}");
    let set = head
        .lines()
        .find_map(|l| l.strip_prefix("set-cookie: "))
        .unwrap();
    let cookie = format!("Cookie: {}", set.split(';').next().unwrap());
    let session = || page(addr, "/openapi.json", &[&cookie]).0;
    let open = |secret: &str| status_of(addr, "/openapi.json", secret);
    let phone = format!("bbt_{}", "7e".repeat(24));
    assert_eq!((open(&ops()), open(&phone), session()), (200, 401, 200));
    let mut relay = Socket::open(addr, &ops());
    let ask = r#"["REQ","s",{"kinds":[1],"limit":1}]"#;
    let ends = ["[\"EOSE\"", "[\"CLOSED\""];
    let answer = relay.ask(ask, &ends);
    assert!(answer.starts_with("[\"EOSE\""), "{answer}");

    let said = async |says: &str, times: usize| {
        wait_until(says, &role, || async { role.count(says) == times }).await;
    };
    let changed = async |text: &str, says: &str, times: usize| {
        folder.write("secrets/serve_tokens", text);
        said(says, times).await;
    };
    let again = "the tokens file is read again";
    changed(&format!("phone {phone} 5M read\n"), again, 1).await;
    assert_eq!((open(&ops()), open(&phone), session()), (401, 200, 401));
    let answer = relay.ask(ask, &ends);
    assert!(
        answer.starts_with("[\"CLOSED\",\"s\",\"auth-required: "),
        "{answer}"
    );

    let refused = "the tokens in force stay";
    let bad = format!("ops {} unlimited ops\nlab {}\n", ops(), lab());
    changed(&bad, refused, 1).await;
    changed("# none\n", refused, 2).await;
    let file = folder.0.join("secrets/serve_tokens");
    fs::remove_file(&file).unwrap();
    // Away and with no token are one refusal, so the log has said it.
    let good = format!("ops {} unlimited ops\n", ops());
    fs::write(&file, &good).unwrap();
    fs::set_permissions(&file, Permissions::from_mode(0o640)).unwrap();
    said(refused, 3).await;
    assert_eq!((open(&ops()), open(&phone), session()), (401, 200, 401));

    changed(&good, again, 2).await;
    assert_eq!((open(&ops()), open(&phone), session()), (200, 401, 200));
    let (status, log) = role.term().await;
    assert_eq!(status.code(), Some(0), "{log}");
    let bad: Vec<&str> = log.lines().filter(|l| l.contains(refused)).collect();
    assert!(bad.iter().all(|l| l.contains("serve_tokens")), "{bad:?}");
    assert!(bad[0].contains("line 2"), "{bad:?}");
    clean(&log);
    assert!(!log.contains(&phone), "{log}");
}

/// `secrets_not_logged` for serve. Property: at the most detail of the log no line holds a token, the cookie key, a
/// session cookie or a password, whatever a request sends: a good and a wrong token in the header, in the login link and
/// in a form, and the cookie. A token is in the log by its name. Source of truth: docs/spec/security.md#secrets, and the
/// secrets written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secrets_not_logged() {
    let db = TempDb::new().await;
    let (folder, env) = installed(&db, "access = \"public\"").await;
    // Not the password of the engines, a word that every log holds: serve cannot log in with it, and says so.
    let password = "9a55".repeat(8);
    let role = Role::role("serve", &env, &["-vvv"], Stdio::null());
    wait_until("serve listens", &role, || async {
        role.count("\"access\"") > 0
    })
    .await;
    let start = role.log();
    let line = start.lines().find(|l| l.contains("\"access\"")).unwrap();
    let line: Value = serde_json::from_str(line).unwrap();
    let addr: SocketAddr = line["addr"].as_str().unwrap().parse().unwrap();
    let wrong = "bbt_5ec4e75ec4e7";
    let link = format!("/login?token={}", ops());
    let (_, head, _) = page(addr, &link, &[]);
    let set = head
        .lines()
        .find_map(|l| l.strip_prefix("set-cookie: "))
        .unwrap();
    let session = set.split(';').next().unwrap().to_owned();
    assert_eq!(status_of(addr, "/openapi.json", &ops()), 200);
    assert_eq!(status_of(addr, "/openapi.json", wrong), 401);
    assert_eq!(page(addr, &format!("/login?token={wrong}"), &[]).0, 401);
    let cookie = format!("Cookie: {session}");
    assert_eq!(page(addr, "/openapi.json", &[&cookie]).0, 200);
    let (status, log) = role.term().await;
    assert_eq!(status.code(), Some(0), "{log}");
    clean(&log);
    let mac = session.rsplit('.').next().unwrap();
    for hidden in [&lab(), wrong, mac] {
        assert!(!log.contains(hidden), "{log}");
    }
    assert!(log.contains("\"token\":\"ops\""), "{log}");

    folder.write("secrets/ch_reader_public", &format!("{password}\n"));
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let (code, _, stderr) = folder.run(&["-vvv", "serve"], &env);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.contains("ClickHouse refused the login of reader_public"),
        "{stderr}"
    );
    // ClickHouse gets the password of the file at its next start, from what `apply` writes.
    let fix = "bigbrotr apply";
    assert!(stderr.contains(fix), "{stderr}");
    assert!(!stderr.contains(&password), "{stderr}");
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
    let proxied = format!("{open}\nurl = \"https://nostr.example.org\"\nhttps = true");
    for (serve, more, warns) in [
        (open, vec![], vec![public]),
        (&proxied, vec![], vec![]),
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

/// How many schema locks a serve holds on `db`.
async fn locks(db: &TempDb) -> i64 {
    let sql = "SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid WHERE l.locktype = 'advisory' \
               AND l.mode = 'ShareLock' AND l.granted AND a.application_name = 'bigbrotr serve' AND l.database = \
               (SELECT oid FROM pg_database WHERE datname = current_database())";
    db.postgres().query_one(sql, &[]).await.unwrap().get(0)
}

/// Property: while serve runs it holds the schema lock under its name; an announced migration takes the lock from it, and it
/// answers on and stays ready. On the database of a later release it exits 2. Source of truth: docs/spec/deploy.md#upgrade
/// (the start table, steps 1 and 2) and #ready.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_and_the_schema() {
    let db = TempDb::new().await;
    let (folder, env) = installed(&db, "").await;
    let (role, addr, _) = serving(&env).await;
    assert_eq!(locks(&db).await, 1);
    // A `migrate` that waits (step 1): its row, and its key "bbmigrat" held by a session that began before the row.
    db.postgres()
        .batch_execute(
            "SELECT pg_advisory_lock(x'62626d6967726174'::bigint); \
             INSERT INTO migration_announce (id, version, at) VALUES (1, '9999_next', now())",
        )
        .await
        .unwrap();
    wait_until("serve lets the lock go", &role, || async {
        locks(&db).await == 0
    })
    .await;
    assert_eq!(status_of(addr, "/openapi.json", &ops()), 200);
    let port = listening(&role).await;
    assert_eq!(health("serve", port), (Some(0), String::new()));
    db.postgres()
        .batch_execute("DELETE FROM migration_announce")
        .await
        .unwrap();
    wait_until("serve takes the lock again", &role, || async {
        locks(&db).await == 1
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
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let (code, _, stderr) = folder.run(&["serve"], &env);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.contains("schema is newer than this binary"),
        "{stderr}"
    );
}
