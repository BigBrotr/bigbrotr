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
use super::stack::{Hosts, Release, recent, replay_on, text};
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
/// The relays of one address: below the 30 new live sockets that it has in an hour (docs/spec/collect.md#limits).
const PER_ADDRESS: usize = 25;
/// The events of the first import.
const IMPORTED: usize = 150_000;
/// The most until every relay is live and the history is stored: a hosted run stops a test at 240 s, with no word.
const READY: Duration = Duration::from_secs(150);
/// How long the stack works after that.
const STEADY: Duration = Duration::from_secs(30);

/// The cgroup of the running container of `service`. The image of the roles has no shell, so it is read on the host.
fn cgroup(release: &Release, service: &str) -> PathBuf {
    let pid = release.inspect(service)["State"]["Pid"].take();
    let of = fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap();
    let of = of.lines().find_map(|l| l.strip_prefix("0::")).unwrap();
    PathBuf::from(format!("/sys/fs/cgroup{of}"))
}

/// How many processes of the cgroup the kernel ended because its memory ran out; `None`: the container has ended, and its
/// cgroup with it.
fn oom_kills(cgroup: &Path) -> Option<u64> {
    let events = fs::read_to_string(cgroup.join("memory.events")).ok()?;
    let kills = events.lines().find_map(|l| l.strip_prefix("oom_kill "))?;
    kills.parse().ok()
}

/// The stack of `init --yes` for `urls`, with the memory `want` that it proposes, stores the history of its relays, and
/// then for `STEADY` the events that every one of them publishes live, while a person reads; no service runs out of
/// memory or starts again, and the commands of a person answer.
fn runs_in_what_init_proposes(net: &Handle, relays: &[String], urls: &[String], want: &str) {
    let flags: Vec<&str> = urls.iter().flat_map(|url| ["--relay", url]).collect();
    let release = Release::proposed(&flags, relays);
    let file = fs::read_to_string(release.dir.join("bigbrotr.toml")).unwrap();
    assert!(file.contains(&format!("\nmemory = \"{want}\"")), "{file}");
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
            "SELECT count() FROM bb.events WHERE created_at {of} {live}"
        ));
        rows.trim().parse().unwrap()
    };
    let tokens = fs::read_to_string(release.dir.join("secrets/serve_tokens")).unwrap();
    let bearer = format!(
        "authorization: Bearer {}",
        tokens.split(' ').nth(1).unwrap()
    );
    let address = published(&release, "serve", "7070");
    let read = |path: &str| -> Value {
        let (status, body) = curl(&["-H", &bearer, &format!("http://{address}{path}")]);
        assert_eq!(status, "200", "{path}: {body}");
        serde_json::from_str(&body).unwrap()
    };
    // One new event a pass on every relay. A pass runs a docker command, so the loop needs no pause. `steady`: since when
    // every relay is live and the history is stored, with the live events of that moment.
    let (first, mut steady) = (Instant::now(), None::<(Instant, usize)>);
    while steady.is_none_or(|(since, _)| since.elapsed() < STEADY) {
        for relay in 0..urls.len() {
            net.publish(relay, synthetic_at(1, now()).remove(0));
        }
        for (service, group) in &groups {
            assert_eq!(oom_kills(group), Some(0), "{service}, steady: {steady:?}");
        }
        let status = read("/v1/status");
        read("/v1/relays");
        if steady.is_none() {
            let (of, stored) = (&status["roles"]["collect"]["relays"], count("<"));
            if of["live"] == urls.len() && stored == HISTORY {
                steady = Some((Instant::now(), count(">=")));
            }
            assert!(first.elapsed() < READY, "{of}, {stored} stored");
        }
    }
    let (_, before) = steady.unwrap();
    assert!(count(">=") > before, "no live event is stored");
    let found = release.bigbrotr(&["query", "{\"limit\":5}"]);
    assert_eq!(found.lines().count(), 5, "{found}");
    release.bigbrotr(&["doctor"]);
    for (service, group) in &groups {
        assert_eq!(oom_kills(group), Some(0), "{service} after the reads");
        assert_eq!(release.inspect(service)["RestartCount"], 0, "{service}");
    }
}

/// The first import into a new stack of `init --yes` for one relay, while the stack reads the history of that relay:
/// every event of the file is stored, and no service runs out of memory or starts again.
fn imports_in_what_init_proposes(url: &str, relays: &[String]) {
    // A time that no event of the relay has. Four threads sign, each the events of seconds of its own.
    const FROM: u64 = 1_750_000_000;
    let release = Release::proposed(&["--relay", url], relays);
    let part = IMPORTED / 4;
    let lines = |i: usize| -> Vec<u8> {
        let from = FROM + u64::try_from(i * part).unwrap();
        let events = synthetic_at(part, from).into_iter();
        events
            .flat_map(|e| [e.to_json(), vec![b'\n']].concat())
            .collect()
    };
    let file: Vec<Vec<u8>> = std::thread::scope(|s| {
        let threads: Vec<_> = (0..4).map(|i| s.spawn(move || lines(i))).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    fs::write(release.dir.join("events.jsonl"), file.concat()).unwrap();
    release.up();

    let groups = SERVICES.map(|service| (service, cgroup(&release, service)));
    release.bigbrotr(&["import", "events.jsonl", "--source", "test"]);
    for (service, group) in &groups {
        assert_eq!(oom_kills(group), Some(0), "{service}");
        assert_eq!(release.inspect(service)["RestartCount"], 0, "{service}");
    }
    let stored = release.admin(&format!(
        "SELECT uniqExact(id) FROM bb.events WHERE created_at BETWEEN {FROM} AND {FROM} + {IMPORTED}"
    ));
    assert_eq!(stored.trim(), IMPORTED.to_string());
}

async fn beside(relays: usize, want: &'static str) {
    let hosts = Hosts::new(relays.div_ceil(PER_ADDRESS));
    let (net, urls) = replay_on(&hosts.addresses, relays, recent(HISTORY), Vec::new()).await;
    let names = hosts.relays(relays);
    tokio::task::spawn_blocking(move || runs_in_what_init_proposes(&net, &names, &urls, want))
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

/// Property (#2774): `imports_in_what_init_proposes`. Source of truth: `oom_kill` of each cgroup, and the events of the
/// file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn memory_of_the_first_import() {
    let hosts = Hosts::new(1);
    let (net, urls) = replay_on(&hosts.addresses, 1, recent(HISTORY), Vec::new()).await;
    let names = hosts.relays(1);
    tokio::task::spawn_blocking(move || {
        imports_in_what_init_proposes(&urls[0], &names);
        drop(net);
    })
    .await
    .unwrap();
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
    // A session that kills its own backend, so the backend is there until the signal: one of a role can end between a
    // read of its pid and the kill. The last statement finds no server.
    const KILL: &str = r"psql -U bigbrotr -Atq <<'SQL'
SELECT pg_backend_pid() AS pid \gset
\setenv BACKEND :pid
\! kill -9 $BACKEND
SELECT 1;
SQL
";
    // The exit code of psql for a connection that is lost.
    const LOST: i32 = 2;
    const START: &str =
        "SELECT backend_start FROM pg_stat_activity WHERE backend_type = 'checkpointer'";
    let release = Release::new(&["--relay", "wss://relay.example.com"], &[]);
    release.up();
    // maintain counts from the first start that it reads, and the installation is ready before its first evaluation.
    let evaluated = |start: &str| {
        let sql = format!(
            "SELECT (fields ->> 'evaluated_ms')::bigint > extract(epoch FROM '{start}'::timestamptz) * 1000 \
             FROM role_status WHERE role = 'maintain'"
        );
        until("maintain has seen the start", || {
            postgres(&release, &sql).as_deref() == Some("t")
        });
    };
    let mut start = postgres(&release, START).unwrap();
    evaluated(&start);
    let mut alerts = Vec::new();
    for _ in 0..2 {
        let shell = ["postgres", "bash", "-c", KILL];
        let killed = release.compose(&[&EXEC[..], &shell].concat());
        assert_eq!(killed.status.code(), Some(LOST), "{killed:?}");
        let mut new = None;
        until("PostgreSQL started again", || {
            new = postgres(&release, START).filter(|at| !at.is_empty() && *at != start);
            new.is_some()
        });
        start = new.unwrap();
        evaluated(&start);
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
