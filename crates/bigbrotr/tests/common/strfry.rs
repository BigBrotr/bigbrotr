//! A relay that this project did not write: the service `strfry` of compose.yaml (docs/spec/code.md#real-relay). The
//! commands of strfry itself publish the events (`upload`, a client on its socket) and tell what it keeps (`scan`), so
//! what a test compares the record with comes from no code of this repository.

use std::collections::BTreeSet;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use bigbrotr_core::Event;
use bigbrotr_store::testkit::fresh_name;

use super::proxy::Proxy;
use super::role::RELAYS_AT;

/// The variables of the configuration of strfry in compose.yaml.
type Habits = &'static [(&'static str, &'static str)];

/// One strfry of a test, behind a proxy on `RELAYS_AT`: it listens on 127.0.0.1, which the dial guard refuses to collect
/// as the address of the engines, and a start gives it another port.
pub(crate) struct Strfry {
    stack: Stack,
    /// The address where strfry listens, and where the proxy sends a new connection.
    at: Arc<Mutex<String>>,
    proxy: Proxy,
}

/// The Compose project of one strfry. It ends with its container and the database in it, also when the test fails.
struct Stack {
    project: String,
    habits: Habits,
}

impl Strfry {
    pub(crate) async fn start(habits: Habits) -> Strfry {
        let stack = Stack {
            project: fresh_name(),
            habits,
        };
        // Two relays of a test start at the same time.
        let (stack, at) = tokio::task::spawn_blocking(move || {
            let at = stack.up();
            (stack, at)
        })
        .await
        .unwrap();
        let at = Arc::new(Mutex::new(at));
        let proxy = Proxy::on(RELAYS_AT, Arc::clone(&at)).await;
        Strfry { stack, at, proxy }
    }

    /// The URL of the relay for collect, with a host name of its own (`common::role::hosts` gives its address).
    pub(crate) fn url(&self, name: &str) -> String {
        format!("ws://{name}.strfry.test:{}", self.proxy.addr.port())
    }

    /// Publishes `events`, with their `created_at` as it is; strfry answers `OK true` to each.
    pub(crate) fn publish(&self, events: &[Event]) {
        self.stack.publish(&self.at.lock().unwrap(), events);
    }

    /// The ids, in hex, of the events that strfry keeps for `filter`, a NIP-01 filter as JSON.
    pub(crate) fn keeps(&self, filter: &str) -> BTreeSet<String> {
        let out = self.stack.exec(&["/app/strfry", "scan", filter]);
        assert!(out.status.success(), "scan {filter}: {out:?}");
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(|l| {
                let event: serde_json::Value = serde_json::from_str(l).unwrap();
                event["id"].as_str().unwrap().to_owned()
            })
            .collect()
    }

    /// `strfry sync` from the relay at `url`, which strfry reaches itself: it reconciles the events of `filter` by NIP-77
    /// and takes those that it lacks. What it says of it.
    pub(crate) fn sync(&self, url: &str, filter: &str) -> String {
        let sync = [
            "/app/strfry",
            "sync",
            url,
            "--filter",
            filter,
            "--dir",
            "down",
        ];
        let out = self.stack.exec(&sync);
        let said = [out.stdout, out.stderr].concat();
        let said = String::from_utf8_lossy(&said).into_owned();
        assert!(out.status.success(), "sync {url}: {said}");
        said
    }

    /// The log of strfry.
    pub(crate) fn log(&self) -> String {
        let out = self.stack.compose(&["logs", "--no-color", "strfry"]);
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Stops strfry, which ends the socket of every client, and starts it again on the same database. It takes the
    /// events of `missed`, made after the stop, before a client reaches it: until then the proxy closes each
    /// connection.
    pub(crate) fn restart(&self, missed: impl FnOnce() -> Vec<Event>) -> Vec<Event> {
        let out = self.stack.compose(&["stop", "strfry"]);
        self.proxy.set(false);
        assert!(out.status.success(), "stop: {out:?}");
        let missed = missed();
        let at = self.stack.up();
        self.stack.publish(&at, &missed);
        *self.at.lock().unwrap() = at;
        self.proxy.set(true);
        missed
    }
}

impl Stack {
    fn compose(&self, args: &[&str]) -> Output {
        let file = concat!(env!("CARGO_MANIFEST_DIR"), "/../../compose.yaml");
        Command::new("docker")
            .args(["compose", "-p", &self.project, "-f", file])
            .args(args)
            .envs(self.habits.iter().copied())
            .output()
            .unwrap()
    }

    /// `docker compose exec` of a command that reads no stdin: the engine sometimes never ends the stdin of a command.
    fn exec(&self, command: &[&str]) -> Output {
        self.compose(&[&["exec", "-T", "--interactive=false", "strfry"], command].concat())
    }

    /// Starts strfry, or its stopped container again: the address where it listens.
    fn up(&self) -> String {
        let up = self.compose(&["up", "-d", "--wait", "--no-recreate", "strfry"]);
        assert!(
            up.status.success(),
            "up: {}",
            String::from_utf8_lossy(&up.stderr)
        );
        // Every socket of the host is in the list; only one of a process of this container has a name.
        let out = self.exec(&["netstat", "-tlnp"]);
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .find(|l| l.contains("/strfry"))
            .and_then(|l| l.split_whitespace().nth(3))
            .unwrap()
            .to_owned()
    }

    fn publish(&self, at: &str, events: &[Event]) {
        let url = format!("ws://{at}");
        let events: Vec<String> = (events.iter())
            .map(|e| String::from_utf8(e.to_json()).unwrap())
            .collect();
        let upload = r#"printf '%s\n' "$@" | /app/strfry upload "$0""#;
        let mut command = vec!["sh", "-c", upload, &url];
        command.extend(events.iter().map(String::as_str));
        let out = self.exec(&command);
        let said = String::from_utf8_lossy(&out.stderr);
        let n = events.len();
        assert!(
            said.contains(&format!("Sent {n} events, {n} accepted")),
            "upload of {n} events: {said}"
        );
    }
}

/// A project of a test that a kill ended before its `Drop`: its name says a start more than 30 minutes ago.
fn left(project: &str) -> bool {
    let started = (project.strip_prefix("t_"))
        .and_then(|name| name.split_once('_'))
        .and_then(|(unix, _)| unix.parse().ok());
    let age = started.map(|unix| (UNIX_EPOCH + Duration::from_secs(unix)).elapsed());
    age.is_some_and(|age| age.is_ok_and(|age| age > Duration::from_secs(1_800)))
}

impl Drop for Stack {
    fn drop(&mut self) {
        // `down` leaves a service of a profile that is off.
        let _ = self.compose(&["--profile", "*", "down", "-v", "-t", "0"]);
        // As `TempDb` does with the databases, only what is of this service; no failure of it fails a test.
        let of_strfry = [
            "ps",
            "-a",
            "--filter",
            "label=com.docker.compose.service=strfry",
        ];
        let project = r#"{{.Label "com.docker.compose.project"}}"#;
        let listed = (Command::new("docker").args(of_strfry))
            .args(["--format", project])
            .output();
        for project in String::from_utf8_lossy(&listed.map(|o| o.stdout).unwrap_or_default())
            .lines()
            .filter(|p| left(p))
        {
            let container = format!("{project}-strfry-1");
            let _ = Command::new("docker")
                .args(["rm", "-f", "-v", &container])
                .output();
        }
    }
}
