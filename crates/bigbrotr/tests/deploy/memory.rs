//! The memory of the release (docs/spec/config.md#shares): the stack that `init` writes from the answers of a new user,
//! with the memory that it proposes for them, on real containers beside replay relays. The sources of truth are the
//! kernel (`memory.events` in the cgroup of each container) and PostgreSQL itself.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bigbrotr_replay::Handle;
use bigbrotr_replay::fixtures::synthetic_at;
use serde_json::Value;

use super::serve::{curl, published};
use super::stack::{Release, recent, relays_of, replay_for_containers, text};
use super::{EXEC, until};

/// Every service that runs on after `up`.
const SERVICES: [&str; 7] = [
    "clickhouse",
    "postgres",
    "collect",
    "census",
    "maintain",
    "serve",
    "reader",
];

/// The events that every relay holds when the stack starts.
const HISTORY: usize = 5_000;

/// The cgroup of the running container of `service`. The image of the roles has no shell, so it is read on the host.
fn cgroup(release: &Release, service: &str) -> PathBuf {
    let pid = release.inspect(service)["State"]["Pid"].take();
    let of = fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap();
    let of = of.lines().find_map(|l| l.strip_prefix("0::")).unwrap();
    PathBuf::from(format!("/sys/fs/cgroup{of}"))
}

/// How many processes of the cgroup the kernel ended because its memory ran out.
fn oom_kills(cgroup: &Path) -> u64 {
    let events = fs::read_to_string(cgroup.join("memory.events")).unwrap();
    let kills = events.lines().find_map(|l| l.strip_prefix("oom_kill "));
    kills.unwrap().parse().unwrap()
}

/// The stack of `init --yes` for `urls`, with the memory `want` that it proposes, stores the history of its relays and
/// the events that they publish meanwhile, until 3 minutes after its start; no service runs out of memory or starts
/// again, and the reads answer.
fn runs_in_what_init_proposes(net: &Handle, urls: &[String], want: &str) {
    let flags: Vec<&str> = urls.iter().flat_map(|url| ["--relay", url]).collect();
    let release = Release::proposed(&flags, &relays_of(urls.len()));
    let file = fs::read_to_string(release.dir.join("bigbrotr.toml")).unwrap();
    assert!(file.contains(&format!("\nmemory = \"{want}\"")), "{file}");
    // The time counts from here, not from the end of `up`: a hosted run stops a test at 240 s.
    let first = Instant::now();
    release.up();

    let groups = SERVICES.map(|service| (service, cgroup(&release, service)));
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    let live = now();
    let count = |of: &str| -> usize {
        let rows = release.admin(&format!(
            "SELECT count() FROM bb.event WHERE created_at {of} {live}"
        ));
        rows.trim().parse().unwrap()
    };
    // One new event a pass on every relay. A pass runs a docker command, so the loop needs no pause.
    let mut stored = 0;
    while first.elapsed() < Duration::from_secs(180) {
        for relay in 0..urls.len() {
            net.publish(relay, synthetic_at(1, now()).remove(0));
        }
        stored = count(">=");
        for (service, group) in &groups {
            assert_eq!(oom_kills(group), 0, "{service} after {:?}", first.elapsed());
        }
    }
    assert!(stored > 0, "no live event is stored");
    assert_eq!(count("<"), HISTORY, "the history is stored");

    let tokens = fs::read_to_string(release.dir.join("secrets/serve_tokens")).unwrap();
    let bearer = format!(
        "authorization: Bearer {}",
        tokens.split(' ').nth(1).unwrap()
    );
    let address = published(&release, "serve", "7070");
    for path in ["/v1/status", "/v1/relays"] {
        let (status, body) = curl(&["-H", &bearer, &format!("http://{address}{path}")]);
        assert_eq!(status, "200", "{path}: {body}");
    }
    let found = release.bigbrotr(&["query", "{\"limit\":5}"]);
    assert_eq!(found.lines().count(), 5, "{found}");
    release.bigbrotr(&["doctor"]);
    for (service, group) in &groups {
        assert_eq!(oom_kills(group), 0, "{service} after the reads");
        assert_eq!(release.inspect(service)["RestartCount"], 0, "{service}");
    }
}

async fn beside(relays: usize, want: &'static str) {
    let (net, urls) = replay_for_containers(relays, recent(HISTORY), Vec::new()).await;
    tokio::task::spawn_blocking(move || runs_in_what_init_proposes(&net, &urls, want))
        .await
        .unwrap();
}

/// Property (#2774): `runs_in_what_init_proposes` with one relay, at the smallest supported memory. Source of truth:
/// `oom_kill` of each cgroup.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn memory_of_the_answers_for_one_relay() {
    beside(1, "3GB").await;
}

/// Property (#2774): the same with 100 relays. Source of truth: as above.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn memory_of_the_answers_for_100_relays() {
    beside(100, "4GB").await;
}

/// The answer of PostgreSQL to `sql`, one value; `None` while it takes no session.
fn postgres(release: &Release, sql: &str) -> Option<String> {
    let client = ["postgres", "psql", "-U", "bigbrotr", "-Atc", sql];
    let out = release.compose(&[&EXEC[..], &client].concat());
    out.status
        .success()
        .then(|| text(&out, sql).trim().to_owned())
}

/// Property (#2774): a backend that signal 9 ends, as the kernel does when the memory runs out, makes PostgreSQL end
/// every session and start again. After one such restart `status` shows no alert, after a second one within 10 minutes
/// one, which names the engine and the key of its memory. Source of truth: docs/spec/flow.md#alerts
/// (`PostgresRestarts`), the start of the checkpointer by SQL.
#[test]
fn killed_backends_are_one_alert() {
    const START: &str =
        "SELECT backend_start FROM pg_stat_activity WHERE backend_type = 'checkpointer'";
    let release = Release::new(&["--relay", "wss://relay.example.com"], &[]);
    release.up();
    let ticked = |start: &str| {
        // Two ticks later: the first can have begun before the restart.
        let sql = format!(
            "SELECT at > '{start}'::timestamptz + interval '20 s' FROM role_status WHERE role = 'maintain'"
        );
        until("maintain has seen the start", || {
            postgres(&release, &sql).as_deref() == Some("t")
        });
    };
    let mut start = postgres(&release, START).unwrap();
    ticked(&start);
    let mut alerts = Vec::new();
    for _ in 0..2 {
        let backend = "SELECT pid FROM pg_stat_activity WHERE backend_type = 'client backend' AND pid <> \
                       pg_backend_pid() LIMIT 1";
        let kill = format!("kill -9 {}", postgres(&release, backend).unwrap());
        let shell = ["postgres", "bash", "-c", &kill];
        text(&release.compose(&[&EXEC[..], &shell].concat()), &kill);
        let mut new = None;
        until("PostgreSQL started again", || {
            new = postgres(&release, START).filter(|at| !at.is_empty() && *at != start);
            new.is_some()
        });
        start = new.unwrap();
        ticked(&start);
        let status: Value = serde_json::from_str(&release.bigbrotr(&["status", "--json"])).unwrap();
        alerts.push(status["alerts"].as_array().unwrap().clone());
    }
    let named = |alerts: &[Value]| -> Vec<Value> {
        let own = |a: &&Value| a["name"] == "PostgresRestarts";
        alerts.iter().filter(own).cloned().collect()
    };
    assert!(named(&alerts[0]).is_empty(), "{:?}", alerts[0]);
    let [alert] = &named(&alerts[1])[..] else {
        panic!("{:?}", alerts[1]);
    };
    let value = "postgres started again 2 times in 10 min, most often for lack of memory: raise postgres in \
                 [resources.memory_parts]";
    assert_eq!(alert["value"], value);
    let said = release.bigbrotr(&["status"]);
    assert!(
        said.contains(&format!("PostgresRestarts: {value}")),
        "{said}"
    );
}
