//! `bigbrotr collect` as a process against replay relays on loopback and the engines of compose.yaml, for the tests
//! of the role and of its logs. The relays listen on `RELAYS_AT`, not on 127.0.0.1: the dial guard of collect refuses
//! every address of the engines (docs/spec/collect.md#dial-guard), and the engines of the gate are on 127.0.0.1.
//! Every wait is on an event: a row in an engine, a line of the role's log, the exit of the process. A wait that never
//! ends fails the test at its deadline.

use std::io::{BufRead, BufReader};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bigbrotr_core::Event;
use bigbrotr_core::url::canonical;
use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_replay::{Config, Paths, Rate};
use bigbrotr_store::testkit::TempDb;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const CLICKHOUSE: &str = "http://bigbrotr:bigbrotr@127.0.0.1:18123";
const POSTGRES: &str = "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres";
/// The address of the replay relays: a loopback address that is no engine address of the gate.
pub(crate) const RELAYS_AT: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 2);
/// The deadline of a wait: far above what each wait takes, so only a lost event reaches it.
pub(crate) const DEADLINE: Duration = Duration::from_secs(180);
/// A clean stop ends within 30 s (docs/spec/collect.md#start-stop-crash).
pub(crate) const CLEAN_STOP: Duration = Duration::from_secs(30);

/// `n` events of the `n` seconds before now. Their months are the current and the previous one, which are always hot
/// (docs/spec/flow.md#epoch, "Hot and cold months"): no row of them waits 300 s in a cold buffer of collect.
pub(crate) fn recent(n: usize) -> Vec<Event> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    synthetic_at(n, now - u64::try_from(n).unwrap())
}

/// One `bigbrotr collect` process, or another role, with the lines of its stderr.
pub(crate) struct Collect {
    child: Child,
    log: Arc<Mutex<Vec<String>>>,
    /// The end of stderr: the process has ended.
    ended: Arc<AtomicBool>,
}

impl Collect {
    /// Starts collect on the test pair of `db` with the relays `urls`, stdout to null.
    pub(crate) fn start(db: &TempDb, urls: &[String]) -> Collect {
        Self::start_with(db, urls, &[], Stdio::null())
    }

    /// Starts collect live only (`since = "none"`) with the global options `args` and its stdout to `stdout`. With
    /// history on, a process starts history sessions at its first credit (docs/spec/flow.md#history-start), and its
    /// lines and rows would depend on the speed of the host.
    pub(crate) fn start_with(
        db: &TempDb,
        urls: &[String],
        args: &[&str],
        stdout: Stdio,
    ) -> Collect {
        Self::spawn(&env_of(db, urls, true), args, stdout)
    }

    /// Starts collect with the environment `env`, the global options `args` and its stdout to `stdout`.
    pub(crate) fn spawn(env: &[(&str, String)], args: &[&str], stdout: Stdio) -> Collect {
        Self::role("collect", env, args, stdout)
    }

    /// Starts the role `role` (`collect`, `census`) the same way: a census process is one of this type too.
    pub(crate) fn role(
        role: &str,
        env: &[(&str, String)],
        args: &[&str],
        stdout: Stdio,
    ) -> Collect {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bigbrotr"));
        command.args(args).arg(role);
        Self::run(command, env, stdout)
    }

    /// Starts a role by `command`, which ends as the role itself (`exec`).
    pub(crate) fn run(mut command: Command, env: &[(&str, String)], stdout: Stdio) -> Collect {
        let mut child = command
            .envs(env.iter().map(|(k, v)| (*k, v)))
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let lines = BufReader::new(child.stderr.take().unwrap()).lines();
        let ended = Arc::new(AtomicBool::new(false));
        let (sink, end) = (Arc::clone(&log), Arc::clone(&ended));
        std::thread::spawn(move || {
            for line in lines.map_while(Result::ok) {
                sink.lock().unwrap().push(line);
            }
            end.store(true, Ordering::Relaxed);
        });
        Collect { child, log, ended }
    }

    pub(crate) fn ended(&self) -> bool {
        self.ended.load(Ordering::Relaxed)
    }

    pub(crate) fn pid(&self) -> u32 {
        self.child.id()
    }

    pub(crate) fn log(&self) -> String {
        self.log.lock().unwrap().join("\n")
    }

    /// Lines of the log that hold `text`.
    pub(crate) fn count(&self, text: &str) -> usize {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.contains(text))
            .count()
    }

    /// Sends SIGTERM and waits for the exit. `start::sigterm_closes_history_at_w` alone judges the bound of a clean stop,
    /// `CLEAN_STOP`: a slow engine delays the last epoch, and a test of something else does not fail for it.
    pub(crate) async fn term(self) -> (ExitStatus, String) {
        self.signal("TERM").await
    }

    /// Sends the signal `name` (`TERM`, `INT`) and waits for the exit, as `term` does.
    pub(crate) async fn signal(self, name: &str) -> (ExitStatus, String) {
        self.signal_within(name, DEADLINE).await
    }

    /// Sends SIGTERM and waits for the exit, at most `bound`.
    pub(crate) async fn term_within(self, bound: Duration) -> (ExitStatus, String) {
        self.signal_within("TERM", bound).await
    }

    async fn signal_within(mut self, name: &str, bound: Duration) -> (ExitStatus, String) {
        let sent = Command::new("kill")
            .args([&format!("-{name}"), &self.pid().to_string()])
            .status()
            .unwrap();
        assert!(sent.success());
        let first = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                // The reader thread ends at the end of the pipe: every line is in once it has.
                while !self.ended() {
                    assert!(first.elapsed() < bound, "stderr stays open");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                return (status, self.log());
            }
            assert!(
                first.elapsed() < bound,
                "no exit {bound:?} after SIG{name}; log:\n{}",
                self.log()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// SIGKILL: the unclean stop of a crash.
    pub(crate) fn kill(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    /// The resident memory of the process, in kB (`VmRSS` of /proc).
    pub(crate) fn rss_kb(&self) -> u64 {
        let status = std::fs::read_to_string(format!("/proc/{}/status", self.pid())).unwrap();
        let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
        line.split_whitespace().nth(1).unwrap().parse().unwrap()
    }
}

impl Drop for Collect {
    fn drop(&mut self) {
        // A failed test leaves no process behind.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The environment of collect on the test pair of `db` with the relays `urls`. ClickHouse is reached as the user
/// `collect`, the writer user of an installation (docs/spec/code.md#isolation). The metrics endpoints listen on a
/// free port of 127.0.0.1, which the log line "metrics endpoints listen" names: tests run at once.
/// Its file has no `since`: history asks from the default, and a test of history writes its own `since` into it.
pub(crate) fn env(db: &TempDb, urls: &[String]) -> Vec<(&'static str, String)> {
    env_of(db, urls, false)
}

/// An earlier probe proved each relay of the registry and each that enters it, and no later one takes the proof back. A
/// replay relay with no event cannot prove itself: its live session would start with its first event
/// (docs/spec/collect.md#live-proof), which `live::an_empty_relay_is_no_fault` has. A database with no tables stays as it is.
const PROVEN: &str = "DO $do$ BEGIN \
     IF to_regclass('relay') IS NULL THEN RETURN; END IF; \
     CREATE OR REPLACE FUNCTION proven() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
       INSERT INTO relay_status (relay, at, socket, attempts, broad_filters_refused) \
         VALUES (NEW.id, now(), 'probe', 0, false) ON CONFLICT DO NOTHING; \
       RETURN NULL; END $$; \
     CREATE OR REPLACE TRIGGER proven AFTER INSERT ON relay FOR EACH ROW EXECUTE FUNCTION proven(); \
     INSERT INTO relay_status (relay, at, socket, attempts, broad_filters_refused) \
       SELECT id, now(), 'probe', 0, false FROM relay ON CONFLICT (relay) DO UPDATE \
       SET broad_filters_refused = coalesce(relay_status.broad_filters_refused, EXCLUDED.broad_filters_refused); \
     CREATE OR REPLACE FUNCTION still_proven() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
       NEW.broad_filters_refused := coalesce(NEW.broad_filters_refused, OLD.broad_filters_refused); \
       RETURN NEW; END $$; \
     CREATE OR REPLACE TRIGGER still_proven BEFORE UPDATE ON relay_status FOR EACH ROW EXECUTE FUNCTION still_proven(); \
     END $do$";

/// The database as an installation has it: no relay is proven but by what it answers.
pub(crate) fn nothing_proven(db: &TempDb) {
    db.postgres_now("DROP TRIGGER proven ON relay; DROP TRIGGER still_proven ON relay_status");
}

/// `env`; `live`: its file has `since = "none"`.
fn env_of(db: &TempDb, urls: &[String], live: bool) -> Vec<(&'static str, String)> {
    db.postgres_now(PROVEN);
    vec![
        ("BIGBROTR_METRICS_LISTEN", "127.0.0.1:0".into()),
        (
            "BIGBROTR_CONFIG",
            config(db, urls, live).display().to_string(),
        ),
        (
            "BIGBROTR_SEEDS",
            super::seeds(3_000_000).display().to_string(),
        ),
        ("BIGBROTR_CLICKHOUSE_URL", clickhouse_url(db, "collect")),
        ("BIGBROTR_POSTGRES_URL", postgres_url(db)),
        ("BB_TEST_HOSTS", hosts(urls)),
    ]
}

/// The URLs of the replay relays by names that the URL rules accept: relay `i` is `r<i>.replay.test` (RFC 6761
/// reserves `.test`), one host each, so the per-host budgets of `net::addr` hold one relay. A relay on a shared
/// listener keeps its path.
pub(crate) fn urls(net: &bigbrotr_replay::Handle) -> Vec<String> {
    (0..net.urls().len())
        .map(|i| {
            let url = net.url(i);
            let path = url
                .trim_start_matches("ws://")
                .find('/')
                .map_or("", |at| &url["ws://".len() + at..]);
            format!("ws://r{i}.replay.test:{}{path}", net.addr(i).port())
        })
        .collect()
}

/// `BB_TEST_HOSTS` for `urls`: each name at `RELAYS_AT`, where the replay server listens.
pub(crate) fn hosts(urls: &[String]) -> String {
    let names: Vec<String> = urls
        .iter()
        .map(|u| format!("{}={RELAYS_AT}", canonical(u).unwrap().host()))
        .collect();
    names.join(",")
}

/// A file with the relays and a memory whose collect share holds 20 relays, in the target folder of the tests. `live`:
/// it also has `since = "none"` (docs/spec/config.md#time-window), in a file of its own.
fn config(db: &TempDb, urls: &[String], live: bool) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("collect");
    std::fs::create_dir_all(&dir).unwrap();
    let list: Vec<String> = urls.iter().map(|u| format!("\"{u}\"")).collect();
    let (name, since) = if live {
        (
            format!("{}-live-only.toml", db.name()),
            "since = \"none\"\n",
        )
    } else {
        (format!("{}.toml", db.name()), "")
    };
    let path = dir.join(name);
    std::fs::write(
        &path,
        format!(
            "[collect]\nrelays = [{}]\n{since}\n[resources]\nmemory = \"8GB\"\n",
            list.join(", ")
        ),
    )
    .unwrap();
    path
}

/// The ClickHouse URL of the test pair as `TempDb::user(user)`, with the password of the engine URL
/// (docs/spec/code.md#isolation).
pub(crate) fn clickhouse_url(db: &TempDb, user: &str) -> String {
    let base = std::env::var("BB_TEST_CLICKHOUSE").unwrap_or_else(|_| CLICKHOUSE.to_owned());
    let (scheme, rest) = base.split_once("://").unwrap();
    let (_, at) = rest.split_once('@').unwrap();
    format!(
        "{scheme}://{}:{}@{}/{}",
        db.user(user),
        db.clickhouse_password(),
        at.trim_end_matches('/'),
        db.name()
    )
}

/// The ClickHouse URL of the test pair as the admin user of the engine URL.
pub(crate) fn clickhouse_admin_url(db: &TempDb) -> String {
    let ch = std::env::var("BB_TEST_CLICKHOUSE").unwrap_or_else(|_| CLICKHOUSE.to_owned());
    format!("{}/{}", ch.trim_end_matches('/'), db.name())
}

pub(crate) fn postgres_url(db: &TempDb) -> String {
    let pg = std::env::var("BB_TEST_POSTGRES").unwrap_or_else(|_| POSTGRES.to_owned());
    format!("{}/{}", pg.rsplit_once('/').unwrap().0, db.name())
}

/// Replay relays with no stored event and no live rate but `Handle::publish`, or `rate` a second each.
pub(crate) async fn replay(
    relays: usize,
    corpus: Vec<Event>,
    rate: Rate,
) -> bigbrotr_replay::Handle {
    replay_at(relays, corpus, rate, Vec::new()).await
}

/// `replay` with the listeners of `Server::spawn_with_paths_on`, on `RELAYS_AT`.
pub(crate) async fn replay_at(
    relays: usize,
    corpus: Vec<Event>,
    rate: Rate,
    ports: Vec<Paths>,
) -> bigbrotr_replay::Handle {
    bigbrotr_replay::Server::spawn_with_paths_on(
        RELAYS_AT,
        Config {
            corpus,
            relays,
            rate,
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        },
        ports,
    )
    .await
    .unwrap()
}

/// Polls `probe` until it holds; the deadline names `what`.
pub(crate) async fn wait_until<F, Fut>(what: &str, c: &Collect, mut probe: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let first = Instant::now();
    while !probe().await {
        assert!(
            !c.ended(),
            "collect ended before: {what}; log:\n{}",
            c.log()
        );
        assert!(
            first.elapsed() < DEADLINE,
            "not reached in {DEADLINE:?}: {what}; log:\n{}",
            c.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

pub(crate) async fn count(db: &TempDb, sql: &str) -> u64 {
    db.clickhouse().query(sql).fetch_one().await.unwrap()
}

pub(crate) async fn epochs(db: &TempDb) -> i64 {
    epochs_of(db, &["live", "bulk"]).await
}

/// How many epochs the lanes `lanes` of collect have acknowledged.
pub(crate) async fn epochs_of(db: &TempDb, lanes: &[&str]) -> i64 {
    db.postgres()
        .query_one(
            "SELECT count(*) FROM batch WHERE writer = ANY($1)",
            &[&lanes],
        )
        .await
        .unwrap()
        .get(0)
}

/// Every replay relay has its live session open in the record: the relay sent `EOSE`, so what it pushes from now
/// is a live copy (docs/spec/collect.md#live).
pub(crate) async fn live_open(db: &TempDb, c: &Collect, relays: u64) {
    wait_until("every relay has its live session open", c, || async {
        count(
            db,
            "SELECT count() FROM sessions FINAL WHERE method = 'live' AND status = 'open'",
        )
        .await
            == relays
    })
    .await;
}

/// One GET; `None` when the connection is refused or closed with no answer. A whole answer only: the body has
/// exactly the bytes of its `Content-Length`.
pub(crate) async fn get(addr: SocketAddr, path: &str) -> Option<(u16, String)> {
    let mut s = TcpStream::connect(addr).await.ok()?;
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: collect\r\n\r\n").as_bytes())
        .await
        .ok()?;
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw).await;
    if raw.is_empty() {
        return None;
    }
    let text = String::from_utf8(raw).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let length: usize = head
        .lines()
        .find_map(|l| l.strip_prefix("Content-Length: "))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(body.len(), length, "a cut answer: {text}");
    Some((head[9..12].parse().unwrap(), body.to_owned()))
}

/// `bigbrotr health <role>` in a process beside the role that listens at `at`, with no variable but that address, so it
/// can ask no engine: its exit code and its stderr. It prints nothing on stdout.
pub(crate) fn health(role: &str, at: SocketAddr) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["health", role])
        .env_clear()
        .env("BIGBROTR_METRICS_LISTEN", at.to_string())
        .output()
        .unwrap();
    assert!(out.stdout.is_empty(), "{out:?}");
    (out.status.code(), String::from_utf8(out.stderr).unwrap())
}

/// The exit code and the line of `health` when no role listens at `at`.
pub(crate) fn no_role_at(role: &str, at: SocketAddr) -> (Option<i32>, String) {
    let line = format!("{role} is not ready: no role answers at {at}\n");
    (Some(1), line)
}

/// The address of the endpoints, from the log line of the role.
pub(crate) async fn listening(c: &Collect) -> SocketAddr {
    wait_until("the endpoints listen", c, || async {
        c.count("metrics endpoints listen") > 0
    })
    .await;
    let log = c.log();
    let line = log
        .lines()
        .find(|l| l.contains("metrics endpoints listen"))
        .unwrap();
    let json: Value = serde_json::from_str(line).unwrap();
    json["addr"].as_str().unwrap().parse().unwrap()
}
