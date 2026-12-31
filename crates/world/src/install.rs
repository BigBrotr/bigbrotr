//! An installation of the product in a world: its two databases on the engines of `compose.yaml`, its folder, its clock and
//! the processes of its roles. All of it goes at the end, also of a story that fails.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::Permissions;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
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
        let host = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let host = i64::try_from(host.as_millis()).unwrap_or(i64::MAX);
        self.tell(&format!("behind {}\n", host - at.0));
    }
}

/// Whether the installations of a world make backups: maintain makes the first one before it counts anything.
#[derive(Clone, Copy)]
pub(crate) enum Backup {
    OnS3,
    None,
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
    /// Where the backups go.
    backups: Option<String>,
}

impl Host {
    pub(crate) fn new(
        program: &Path,
        relays: Vec<String>,
        address: String,
        seen: Shared,
        backup: Backup,
    ) -> Host {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let name = format!("world-{}-{}", std::process::id(), now.as_micros());
        let folder = program.with_file_name("worlds").join(&name);
        std::fs::create_dir_all(&folder).unwrap_or_else(|e| panic!("a folder for the world: {e}"));
        let clock = Clock(folder.join("clock"));
        let server = std::env::var("BB_TEST_S3").unwrap_or_else(|_| S3.to_owned());
        let backups = match backup {
            Backup::OnS3 => Some(format!("s3://bigbrotr-test/{name}?endpoint={server}")),
            Backup::None => None,
        };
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
        let Some(backups) = &self.backups else { return };
        let target = Target::parse(backups, || Ok(S3_KEY.to_owned()));
        let target = target.unwrap_or_else(|e| panic!("{backups}: {e}"));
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
    /// An installation with two empty databases.
    pub(crate) async fn empty(host: &Arc<Host>) -> Installation {
        Installation::on(host, Box::pin(TempDb::unmigrated()).await)
    }

    /// An installation on the databases `db`, with the files that `init --secrets` and `config env` make of the settings of
    /// the world.
    pub(crate) fn on(host: &Arc<Host>, db: TempDb) -> Installation {
        let folder = host.folder.join(db.name());
        let write = |name: &str, text: &str| {
            let file = folder.join(name);
            let written = std::fs::create_dir_all(file.parent().unwrap_or(&folder))
                .and_then(|()| std::fs::write(&file, text))
                .and_then(|()| std::fs::set_permissions(&file, Permissions::from_mode(0o600)));
            written.unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        };
        let toml = |memory| {
            let relays = &host.relays;
            format!("[collect]\nrelays = {relays:?}\n[resources]\nmemory = \"{memory}\"\n")
        };
        write("bigbrotr.toml", &toml("8GB"));
        // A migration sets the limits of a user of the shared engine: those of a small installation would hold for others.
        write("migrate.toml", &toml("200GB"));
        // The census starts from the relays of the world, and finds no other: nothing here dials the network.
        write("seeds.txt", &seeds(&host.relays));
        let owner = std::fs::metadata(&folder).map(|m| (m.uid(), m.gid()));
        let (uid, gid) = owner.unwrap_or_else(|e| panic!("{}: {e}", folder.display()));
        write(
            ".env",
            &format!(
                "BIGBROTR_DATA=./data\nBIGBROTR_UID={uid}\nBIGBROTR_GID={gid}\nBIGBROTR_BACKUP_URL={}\n",
                host.backups.as_deref().unwrap_or_default()
            ),
        );
        let password = format!("{}\n", db.clickhouse_password());
        for user in USERS {
            write(&format!("secrets/ch_{user}"), &password);
        }
        write("secrets/pg_bigbrotr", "bigbrotr\n");
        write(
            "secrets/serve_tokens",
            &format!("ops {TOKEN} unlimited ops\n"),
        );
        write("secrets/backup_credentials", S3_KEY);
        for args in ["init --secrets", "config env -c bigbrotr.toml"] {
            let made = product(&host.program, &folder)
                .args(args.split(' '))
                .output();
            let made = made.unwrap_or_else(|e| panic!("{args}: {e}"));
            let said = String::from_utf8_lossy(&made.stderr);
            assert!(made.status.success(), "bigbrotr {args}: {said}");
        }
        Installation {
            roles: Mutex::default(),
            db,
            folder,
            host: Arc::clone(host),
        }
    }

    /// Runs `args`, which make the tables, and gives the databases users of their own.
    pub(crate) async fn made_by(mut self, args: &[&str]) -> Result<Installation, String> {
        self.run("migrate", args).await?;
        self.db = Box::pin(self.db.with_own_users()).await;
        Ok(self)
    }

    /// The binary with `args` as the role or the command `role`, with its own port to each engine.
    async fn command(&self, role: &'static str, args: &[&str]) -> Command {
        let user = match role {
            "collect" | "census" => self.db.user(role),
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
        let at = |file: &str| self.folder.join(file).display().to_string();
        let config = match role {
            "migrate" => at("migrate.toml"),
            _ => self.file_of(role).unwrap_or_else(|| at("bigbrotr.toml")),
        };
        let hosts = self.host.relays.iter().map(|url| {
            let rest = url.split("://").nth(1).unwrap_or(url);
            let name = rest.split([':', '/']).next().unwrap_or(rest);
            format!("{name}={}", self.host.address)
        });
        let hosts: Vec<String> = hosts.collect();
        let mut command = product(&self.host.program, &self.folder);
        command
            .args(args)
            .env("BIGBROTR_CONFIG", config)
            .env("BIGBROTR_SECRETS_DIR", at("secrets"))
            .env("BIGBROTR_SEEDS", at("seeds.txt"))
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
            .env(
                "BIGBROTR_BACKUP_URL",
                self.host.backups.as_deref().unwrap_or_default(),
            )
            .env(
                "BIGBROTR_BACKUP_CREDENTIALS_FILE",
                at("secrets/backup_credentials"),
            )
            .env("BB_TEST_CLOCK", &self.host.clock.0)
            .env("BB_TEST_HOSTS", hosts.join(","))
            .env("BB_TEST_TICK", "1");
        command
    }

    /// The file that `config env` made for the role, as its container has it.
    fn file_of(&self, role: &str) -> Option<String> {
        let files = std::fs::read_dir(self.folder.join("deploy/roles")).ok()?;
        let of_role = format!("{role}.");
        let mut files = files.flatten().map(|file| file.path());
        let file = files.find(|file| {
            let name = file.file_name().and_then(OsStr::to_str);
            name.is_some_and(|name| name.starts_with(&of_role))
        })?;
        Some(file.display().to_string())
    }

    /// What the command `args` prints, or how it failed.
    pub(crate) async fn run(&self, role: &'static str, args: &[&str]) -> Result<String, String> {
        let mut command = self.command(role, args).await;
        let ended = tokio::task::spawn_blocking(move || command.output()).await;
        let output = ended.map_err(std::io::Error::from).flatten();
        let output = output.unwrap_or_else(|e| panic!("run {args:?}: {e}"));
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let (out, err) = (text(&output.stdout), text(&output.stderr));
        if output.status.success() {
            Ok(out)
        } else {
            Err(format!(
                "bigbrotr {}: {}\n{out}{err}",
                args.join(" "),
                output.status
            ))
        }
    }

    /// The document of a command, or how it failed.
    pub(crate) async fn doc(&self, role: &'static str, args: &[&str]) -> Result<Value, String> {
        let text = self.run(role, &[args, &["--json"]].concat()).await?;
        serde_json::from_str(&text).map_err(|e| format!("bigbrotr {}: {e}: {text}", args.join(" ")))
    }

    /// Waits until maintain has counted the days up to `day`, and no count is left that is due: each job that counts is
    /// among the next ones, for later. One that runs is not among them.
    pub(crate) async fn counted(&self, day: &str) {
        let is_counted = async || {
            // Before the jobs: a count that begins between the two is no rest.
            let meta = self.doc("read", &["meta"]).await.unwrap_or_default();
            let status = self.doc("cli", &["status"]).await.unwrap_or_default();
            let next = status["roles"]["maintain"]["next"].as_array();
            let next = next.map_or(&[][..], Vec::as_slice);
            let at = |job: &str| next.iter().find(|next| next["job"] == job)?["at_ms"].as_i64();
            let counts = [at("statistics"), at("rebuilds"), at("monthly")];
            let first = counts.into_iter().min().flatten();
            if first.is_none() || first <= status["as_of_ms"].as_i64() {
                return false;
            }
            let is_counted = meta["statistics"]["complete_to"] == day;
            // Maintain looks for counts every five minutes. With no collect nobody listens, and the time can jump there.
            if let Some(first) = first
                && !is_counted
                && !lock(&self.roles).contains_key("collect")
            {
                self.host.clock.run(Moment(first));
            }
            is_counted
        };
        until(&format!("the statistics of {day}"), is_counted).await;
    }

    /// Changes ClickHouse past the product.
    pub(crate) async fn changes(&self, sql: &str) {
        let done = self.db.clickhouse().query(sql).execute().await;
        done.unwrap_or_else(|e| panic!("{sql}: {e}"));
    }

    /// The one text column of `sql`, asked of ClickHouse past the product.
    pub(crate) async fn rows(&self, sql: &str) -> Vec<String> {
        let rows = self.db.clickhouse().query(sql).fetch_all().await;
        rows.unwrap_or_else(|e| panic!("{sql}: {e}"))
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

    /// What a person needs to see of a story that failed: the end of each log, and the last statements.
    pub(crate) fn tell(&self) {
        for (role, of) in lock(&self.roles).iter() {
            let log = lock(&of.log);
            let said = log
                .iter()
                .filter(|line| !line.contains("\"level\":\"debug\""));
            let said: Vec<String> = said.cloned().collect();
            println_all(role, &said[said.len().saturating_sub(30)..]);
        }
        let seen = lock(&self.host.seen);
        let last = seen.statements.iter().rev().take(10).rev();
        let last: Vec<String> = last
            .map(|s| format!("{} {:?} {}", s.role, s.engine, short(&s.text)))
            .collect();
        println_all("the last statements", &last);
    }

    /// The body of `path` of serve, asked as a browser with the token `ops` would, or how serve refused it.
    pub(crate) async fn get(&self, path: &str) -> Result<String, String> {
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
        let bytes = answer().await.map_err(|e| format!("GET {path}: {e}"))?;
        let text = String::from_utf8_lossy(&bytes);
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        if head.starts_with("HTTP/1.1 200") {
            Ok(body.to_owned())
        } else {
            Err(format!("GET {path}: {head}\n{body}"))
        }
    }

    /// How many live sessions with `relay` collect has begun.
    pub(crate) fn sessions(&self, relay: usize) -> usize {
        let live = [
            ("session.method", "live".into()),
            ("session.relay_id", id(relay)),
        ];
        self.collect_said("session open", &live)
    }

    /// How many live sockets to `relay` collect has seen end.
    pub(crate) fn closed(&self, relay: usize) -> usize {
        self.collect_said("socket closed", &[("relay_id", id(relay))])
    }

    /// How many lines of its log have the message `msg` and `fields`.
    fn collect_said(&self, msg: &str, fields: &[(&str, Value)]) -> usize {
        let roles = lock(&self.roles);
        let log = roles.get("collect").map(|of| lock(&of.log));
        let is = |line: &&String| {
            let line = line
                .contains(msg)
                .then(|| serde_json::from_str::<Value>(line));
            let Some(Ok(line)) = line else { return false };
            line["msg"] == msg && fields.iter().all(|(name, value)| line[*name] == *value)
        };
        log.map_or(0, |log| log.iter().filter(is).count())
    }
}

/// The id of `relay`: the relays get theirs from 1 on, in the order of the configuration.
fn id(relay: usize) -> Value {
    Value::from(relay + 1)
}

/// The binary in the folder of an installation, with nothing of an installation of this machine.
fn product(program: &Path, folder: &Path) -> Command {
    let mut command = Command::new(program);
    for (variable, _) in std::env::vars() {
        if variable.starts_with("BIGBROTR_") {
            command.env_remove(variable);
        }
    }
    command.current_dir(folder).stdin(Stdio::null());
    command
}

/// The seed list of `relays` (docs/spec/census.md#seeds), each with the same share of a small network.
fn seeds(relays: &[String]) -> String {
    let mut text = "# date: 2026-03-01\n# network_rate: 1000\n# relays_per_event: 2\n".to_owned();
    for (n, url) in relays.iter().enumerate() {
        let share = (n + 1) * 1000 / relays.len();
        text.push_str(&format!(
            "{url}  # {}.{:03} 1\n",
            share / 1000,
            share % 1000
        ));
    }
    text
}

/// Waits until `is` holds; at the deadline it names `what`. It looks again after a millisecond, for a day of a story is
/// hundreds of such waits, and then after twice as long each time, up to a second.
pub(crate) async fn until(what: &str, mut is: impl AsyncFnMut() -> bool) {
    let (first, mut wait) = (Instant::now(), Duration::from_millis(1));
    while !is().await {
        assert!(first.elapsed() < DEADLINE, "not in {DEADLINE:?}: {what}");
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(Duration::from_secs(1));
    }
    let took = first.elapsed();
    if took > Duration::from_secs(1) {
        eprintln!("waited {:.1} s for {what}", took.as_secs_f64());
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
