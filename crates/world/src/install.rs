//! An installation of the product in a world: its two databases on the engines of `compose.yaml`, its folder, its clock and
//! the processes of its roles. All of it goes at the end, also of a story that fails.

use std::collections::BTreeMap;
use std::fs::Permissions;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bigbrotr_store::migrations::users::USERS;
use bigbrotr_store::ops::backup::target::Target;
use bigbrotr_store::testkit::TempDb;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::proxy::{Engine, Shared, lock, open};
use crate::script::Moment;

const CLICKHOUSE: &str = "http://bigbrotr:bigbrotr@127.0.0.1:18123";
const POSTGRES: &str = "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres";
/// The S3 server of the tests in `compose.yaml`, and its one key.
const S3: &str = "http://127.0.0.1:18333";
const S3_KEY: &str = "bigbrotr-test bigbrotr-test-secret\n";
/// Far above what any wait takes, so only a thing that never comes reaches it.
pub(crate) const DEADLINE: Duration = Duration::from_secs(600);
/// The secret of the token `ops` of serve.
pub(crate) const TOKEN: &str = "bbt_0123456789abcdef0123456789abcdef0123456789abcdef";

/// The time of every process of a world (`core::clock`): the file that they read at each call.
pub(crate) struct Clock(PathBuf);

impl Clock {
    /// The time of the product now.
    pub(crate) fn now(&self) -> Moment {
        let text = std::fs::read_to_string(&self.0).unwrap_or_default();
        let (word, ms) = text.trim().split_once(' ').unwrap_or_default();
        let ms = ms
            .parse::<i64>()
            .unwrap_or_else(|e| panic!("the time {text:?}: {e}"));
        Moment(if word == "at" { ms } else { host_ms() - ms })
    }

    fn tell(&self, text: &str) {
        let next = self.0.with_extension("next");
        let told = std::fs::write(&next, text).and_then(|()| std::fs::rename(&next, &self.0));
        told.unwrap_or_else(|e| panic!("tell the time {text:?}: {e}"));
    }

    /// The time is `at` and stays there.
    pub(crate) fn stand(&self, at: Moment) {
        self.tell(&format!("at {}\n", at.0));
    }

    /// The time is `at` now, and runs from there.
    pub(crate) fn run(&self, at: Moment) {
        self.tell(&format!("behind {}\n", host_ms() - at.0));
    }
}

fn host_ms() -> i64 {
    let host = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(host.as_millis()).unwrap_or(i64::MAX)
}

/// What the installations of a world have in common.
pub(crate) struct Host {
    program: PathBuf,
    /// The folder of the world: the clock, and a folder for each installation.
    folder: PathBuf,
    pub(crate) clock: Clock,
    pub(crate) seen: Shared,
    /// The URL of each relay, and the address of all.
    relays: Vec<String>,
    address: String,
    backups: String,
}

impl Host {
    pub(crate) fn new(
        program: &Path,
        relays: Vec<String>,
        address: String,
        at: Moment,
        seen: Shared,
    ) -> Host {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let name = format!("world-{}-{}", std::process::id(), now.as_micros());
        let folder = program.with_file_name("worlds").join(&name);
        std::fs::create_dir_all(&folder).unwrap_or_else(|e| panic!("a folder for the world: {e}"));
        let clock = Clock(folder.join("clock"));
        clock.run(at);
        let server = std::env::var("BB_TEST_S3").unwrap_or_else(|_| S3.to_owned());
        let backups = format!("s3://bigbrotr-test/{name}?endpoint={server}");
        Host {
            program: program.to_owned(),
            folder,
            clock,
            seen,
            relays,
            address,
            backups,
        }
    }

    /// Removes what the backups of the world have left on the S3 server of the tests.
    pub(crate) async fn clear(&self) {
        let target = Target::parse(&self.backups, || Ok(S3_KEY.to_owned()));
        let target = target.unwrap_or_else(|e| panic!("{}: {e}", self.backups));
        for file in target.files("").await.unwrap_or_default().keys() {
            let _ = target.delete(file).await;
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

/// The process of a role. It dies with this value.
struct Role {
    child: Child,
    log: Arc<Mutex<Vec<String>>>,
}

impl Drop for Role {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(crate) struct Installation {
    // Dropped in this order: no process writes into a database that goes.
    roles: Mutex<BTreeMap<&'static str, Role>>,
    pub(crate) db: TempDb,
    pub(crate) folder: PathBuf,
    pub(crate) host: Arc<Host>,
}

impl Installation {
    /// The files and two empty databases, as `init` leaves them.
    pub(crate) async fn empty(host: &Arc<Host>) -> Installation {
        let db = TempDb::unmigrated().await;
        let folder = host.folder.join(db.name());
        for part in ["secrets", "deploy/config"] {
            std::fs::create_dir_all(folder.join(part)).unwrap_or_else(|e| panic!("{part}: {e}"));
        }
        let write = |name: &str, text: &str| {
            let file = folder.join(name);
            let written = std::fs::write(&file, text)
                .and_then(|()| std::fs::set_permissions(&file, Permissions::from_mode(0o600)));
            written.unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        };
        let relays: Vec<String> = host.relays.iter().map(|url| format!("{url:?}")).collect();
        let relays = relays.join(", ");
        let toml = |memory| {
            format!("[collect]\nrelays = [{relays}]\n[resources]\nmemory = \"{memory}\"\n")
        };
        write("bigbrotr.toml", &toml("8GB"));
        // The copies that `config env` leaves for a backup.
        write("deploy/config/bigbrotr.toml", &toml("8GB"));
        write("deploy/config/env", "");
        // A migration sets the limits of a user of the shared engine: those of a small installation would hold for others.
        write("migrate.toml", &toml("200GB"));
        for user in USERS {
            write(
                &format!("secrets/ch_{user}"),
                &format!("{}\n", db.clickhouse_password()),
            );
        }
        write(
            "secrets/serve_tokens",
            &format!("ops {TOKEN} unlimited ops\n"),
        );
        write(
            "secrets/serve_cookie_key",
            &format!("{}\n", "0123456789abcdef".repeat(4)),
        );
        write("secrets/backup_credentials", S3_KEY);
        Installation {
            roles: Mutex::default(),
            db,
            folder,
            host: Arc::clone(host),
        }
    }

    /// The file asks for events from `day` on, `2026-03-01`, and for none before.
    pub(crate) fn collects_since(&self, day: &str) {
        for file in ["bigbrotr.toml", "deploy/config/bigbrotr.toml"] {
            let file = self.folder.join(file);
            let written = std::fs::read_to_string(&file).and_then(|text| {
                let since = format!("[collect]\nsince = \"{day}\"");
                std::fs::write(&file, text.replacen("[collect]", &since, 1))
            });
            written.unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        }
    }

    /// Runs `args`, which make the tables, and gives the databases users of their own.
    pub(crate) async fn made_by(mut self, args: &[&str]) -> Installation {
        self.runs("migrate", args).await;
        self.db = self.db.with_own_users().await;
        self
    }

    /// The binary with `args` as the role or the command `role`, with its own port to each engine.
    async fn command(&self, role: &'static str, args: &[&str]) -> Command {
        let user = match role {
            "collect" => self.db.user("collect"),
            "serve" | "read" => self.db.reader().await,
            _ => "bigbrotr".to_owned(),
        };
        let engine =
            |name, default: &str| std::env::var(name).unwrap_or_else(|_| default.to_owned());
        let clickhouse = engine("BB_TEST_CLICKHOUSE", CLICKHOUSE);
        let postgres = engine("BB_TEST_POSTGRES", POSTGRES);
        let place = |url: &str| -> String {
            let at = url.rsplit('@').next().unwrap_or(url);
            at.split('/').next().unwrap_or(at).to_owned()
        };
        let ch = open(
            Engine::ClickHouse,
            &place(&clickhouse),
            role,
            &self.host.seen,
        )
        .await;
        let pg = open(Engine::Postgres, &place(&postgres), role, &self.host.seen).await;
        let login = |url: &str| -> String {
            let rest = url.split("://").nth(1).unwrap_or(url);
            rest.split('@').next().unwrap_or(rest).to_owned()
        };
        let (name, password) = (self.db.name(), self.db.clickhouse_password());
        let config = if role == "migrate" {
            "migrate.toml"
        } else {
            "bigbrotr.toml"
        };
        let at = |file: &str| self.folder.join(file).display().to_string();
        let hosts = self.host.relays.iter().map(|url| {
            let rest = url.split("://").nth(1).unwrap_or(url);
            let name = rest.split([':', '/']).next().unwrap_or(rest);
            format!("{name}={}", self.host.address)
        });
        let hosts: Vec<String> = hosts.collect();
        let mut command = Command::new(&self.host.program);
        for (variable, _) in std::env::vars() {
            if variable.starts_with("BIGBROTR_") {
                command.env_remove(variable);
            }
        }
        command
            .args(args)
            .current_dir(&self.folder)
            .env("BIGBROTR_CONFIG", at(config))
            .env("BIGBROTR_SECRETS_DIR", at("secrets"))
            .env("BIGBROTR_LISTEN", "127.0.0.1:0")
            .env("BIGBROTR_METRICS_LISTEN", "127.0.0.1:0")
            .env(
                "BIGBROTR_CLICKHOUSE_URL",
                format!("http://{user}:{password}@{ch}/{name}"),
            )
            .env(
                "BIGBROTR_POSTGRES_URL",
                format!("postgres://{}@{pg}/{name}", login(&postgres)),
            )
            .env("BIGBROTR_BACKUP_URL", &self.host.backups)
            .env(
                "BIGBROTR_BACKUP_CREDENTIALS_FILE",
                at("secrets/backup_credentials"),
            )
            .env("BB_TEST_CLOCK", &self.host.clock.0)
            .env("BB_TEST_HOSTS", hosts.join(","))
            .env("BB_TEST_TICK", "1")
            .stdin(Stdio::null());
        command
    }

    /// Runs a command of the product to its end.
    pub(crate) async fn run(&self, role: &'static str, args: &[&str]) -> Ended {
        let mut command = self.command(role, args).await;
        let ended = tokio::task::spawn_blocking(move || command.output()).await;
        let output = ended.map_err(std::io::Error::from).flatten();
        let output = output.unwrap_or_else(|e| panic!("run {args:?}: {e}"));
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        Ended {
            success: output.status.success(),
            out: text(&output.stdout),
            err: text(&output.stderr),
        }
    }

    /// `run` of a command that has to end well: what it printed.
    pub(crate) async fn runs(&self, role: &'static str, args: &[&str]) -> String {
        let ended = self.run(role, args).await;
        assert!(
            ended.success,
            "bigbrotr {}: {}{}",
            args.join(" "),
            ended.out,
            ended.err
        );
        ended.out
    }

    /// The document of a command.
    pub(crate) async fn doc(&self, role: &'static str, args: &[&str]) -> Value {
        let text = self.runs(role, &[args, &["--json"]].concat()).await;
        serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("bigbrotr {}: {e}: {text}", args.join(" ")))
    }

    /// Starts the role `role`, which logs to its stderr.
    pub(crate) async fn start(&self, role: &'static str) {
        // With the lines of each session (`-v`): they tell when a role has seen what a relay did.
        let mut command = self.command(role, &["-v", role]).await;
        let child = command.stdout(Stdio::null()).stderr(Stdio::piped()).spawn();
        let mut child = child.unwrap_or_else(|e| panic!("start {role}: {e}"));
        let log = Arc::new(Mutex::new(Vec::new()));
        if let Some(lines) = child.stderr.take() {
            let log = Arc::clone(&log);
            std::thread::spawn(move || {
                for line in BufReader::new(lines).lines().map_while(Result::ok) {
                    lock(&log).push(line);
                }
            });
        }
        lock(&self.roles).insert(role, Role { child, log });
    }

    /// Ends the role as Compose does, and waits for its end.
    pub(crate) async fn stop(&self, role: &'static str) {
        let Some(mut ending) = lock(&self.roles).remove(role) else {
            return;
        };
        let pid = ending.child.id().to_string();
        let sent = Command::new("kill").args(["-TERM", &pid]).status();
        assert!(sent.is_ok_and(|s| s.success()), "{role} takes no signal");
        until(&format!("the end of {role}"), async || {
            ending.child.try_wait().ok().flatten().is_some()
        })
        .await;
    }

    /// Ends the role as a loss of power does.
    pub(crate) fn kill(&self, role: &'static str) {
        drop(lock(&self.roles).remove(role));
    }

    /// What a person needs to see of a story that failed: the end of each log, and the last statements.
    pub(crate) fn tell(&self) {
        for (role, of) in lock(&self.roles).iter() {
            let log = lock(&of.log);
            println_all(role, &log[log.len().saturating_sub(30)..]);
        }
        let seen = lock(&self.host.seen);
        let last = seen.statements.iter().rev().take(10).rev();
        let last: Vec<String> = last
            .map(|s| format!("{} {:?} {}", s.role, s.engine, short(&s.text)))
            .collect();
        println_all("the last statements", &last);
    }

    /// The body of `path` of serve, asked as a browser with the token `ops` would.
    pub(crate) async fn get(&self, path: &str) -> String {
        let listens = |line: &String| {
            let line: Value = serde_json::from_str(line).ok()?;
            let addr = (line["msg"] == "listening").then(|| line["addr"].as_str())?;
            addr.map(str::to_owned)
        };
        let addr = lock(&lock(&self.roles)["serve"].log)
            .iter()
            .find_map(listens);
        let addr = addr.unwrap_or_else(|| panic!("serve does not say where it listens"));
        let ask = format!(
            "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
        );
        let answer = async || -> std::io::Result<Vec<u8>> {
            let mut to = TcpStream::connect(&addr).await?;
            to.write_all(ask.as_bytes()).await?;
            let mut bytes = Vec::new();
            to.read_to_end(&mut bytes).await?;
            Ok(bytes)
        };
        let bytes = answer().await.unwrap_or_else(|e| panic!("GET {path}: {e}"));
        let text = String::from_utf8_lossy(&bytes);
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        assert!(
            head.starts_with("HTTP/1.1 200"),
            "GET {path}: {head}\n{body}"
        );
        body.to_owned()
    }

    /// How many lines of the log of `role` hold `text`.
    pub(crate) fn logged(&self, role: &str, text: &str) -> usize {
        let roles = lock(&self.roles);
        let lines = roles.get(role).map(|of| lock(&of.log));
        lines.map_or(0, |log| {
            log.iter().filter(|line| line.contains(text)).count()
        })
    }
}

/// How a command of the product ended.
pub(crate) struct Ended {
    pub(crate) success: bool,
    pub(crate) out: String,
    pub(crate) err: String,
}

/// Waits until `is` holds; at the deadline it names `what`.
pub(crate) async fn until(what: &str, is: impl AsyncFnMut() -> bool) {
    until_each(Duration::from_millis(20), what, is).await;
}

/// `until`, which looks again after `wait`.
pub(crate) async fn until_each(wait: Duration, what: &str, mut is: impl AsyncFnMut() -> bool) {
    let first = Instant::now();
    while !is().await {
        assert!(first.elapsed() < DEADLINE, "not in {DEADLINE:?}: {what}");
        tokio::time::sleep(wait).await;
    }
}

fn short(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    words.join(" ").chars().take(160).collect()
}

fn println_all(title: &str, lines: &[String]) {
    eprintln!("--- {title}");
    for line in lines {
        eprintln!("{line}");
    }
}
