//! The health check of PostgreSQL (docs/spec/deploy.md#compose-yaml): it passes only on the server that takes TCP
//! connections, never on the server of the image's first start, so `up --wait` returns when migrate can connect.

use std::process::{Command, Output};
use std::time::{Duration, Instant};

use bigbrotr_store::coordination::Coordination;

use super::{Project, healthcheck, read, root};

/// The longest wait for a fact of a start; it only ends a test that hangs.
const DEADLINE: Duration = Duration::from_secs(300);

/// The `test` of the PostgreSQL healthcheck of the dev compose.yaml, as Compose reads it.
fn dev_health() -> Vec<String> {
    let out = Command::new("docker")
        .args([
            "compose",
            "-f",
            "compose.yaml",
            "config",
            "--format",
            "json",
        ])
        .current_dir(root())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    serde_json::from_value(doc["services"]["postgres"]["healthcheck"]["test"].clone()).unwrap()
}

/// The `test` of the PostgreSQL healthcheck of the release compose.yaml in docs/spec/deploy.md#compose-yaml.
fn release_health() -> Vec<String> {
    let spec = read("docs/spec/deploy.md");
    let line = healthcheck(
        spec.split("<a id=\"compose-yaml\"></a>").nth(1).unwrap(),
        "postgres",
    );
    let list = line
        .split("test: [")
        .nth(1)
        .and_then(|t| t.split(']').next());
    list.unwrap()
        .split(", ")
        .map(|a| a.trim_matches('"').to_owned())
        .collect()
}

fn ok(out: &Output, what: &str) -> String {
    assert!(
        out.status.success(),
        "{what}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout.clone()).unwrap()
}

/// Calls `probe` until it holds. Each probe is a docker command, so the loop needs no pause.
fn until(what: &str, mut probe: impl FnMut() -> bool) {
    let first = Instant::now();
    while !probe() {
        assert!(first.elapsed() < DEADLINE, "not reached: {what}");
    }
}

/// The health state of the container `id`, as Docker keeps it (`State.Health`, with the last 5 checks).
fn health_state(id: &str) -> serde_json::Value {
    let out = Command::new("docker")
        .args(["inspect", "--format", "{{json .State.Health}}", id])
        .output()
        .unwrap();
    serde_json::from_str(&ok(&out, "inspect")).unwrap()
}

// Property: on a new volume, while the entrypoint's first server runs (socket only), every health check of
// compose.yaml fails with "no response" and the container is not healthy, though pg_isready on the socket passes on
// that server. An init script holds that server for as long as the test needs, so any slow init is in the case. The
// check, run again and again through the stop of that server and the start of the real one, passes first on a server
// that takes a TCP connection at once and listens on every address. Then up --wait returns. The check is the release
// form, the exec form with only an address, a port and the user bigbrotr: no option can carry a password, Docker
// records only the pg_isready state as its output, and the server logs no failed login for it (a check as root logs
// `FATAL: role "root" does not exist` at each try, measured). Sources of truth: the entrypoint of postgres:18 (its
// first server runs with listen_addresses '' and runs /docker-entrypoint-initdb.d), the output and exit codes of
// pg_isready, Docker's health log, and the server's own listen_addresses.
#[test]
fn health_fails_on_the_init_server() {
    let health = dev_health();
    assert_eq!(
        health,
        release_health(),
        "the dev check is the release form"
    );
    assert_eq!(health[..2], ["CMD", "pg_isready"], "the exec form");
    let options: Vec<(&str, &str)> = health[2..]
        .chunks(2)
        .map(|p| (p[0].as_str(), p[1].as_str()))
        .collect();
    assert_eq!(
        options,
        [("-h", "127.0.0.1"), ("-p", "5432"), ("-U", "bigbrotr")],
        "the address in the container and the user, nothing else"
    );
    let check = health[1..].join(" ");

    // No published port: the check runs in the container, as on the release stack, which publishes none.
    let project = Project::new(
        "services:
  postgres:
    ports: !override []
    configs: [{source: hold, target: /docker-entrypoint-initdb.d/hold.sh}]
configs:
  hold:
    content: |
      mkfifo /tmp/hold
      read -r _ < /tmp/hold
",
    );
    let exec = |script: &str| project.compose(&["exec", "-T", "postgres", "sh", "-c", script]);
    ok(&project.compose(&["up", "-d", "postgres"]), "up");
    let id = ok(&project.compose(&["ps", "-q", "postgres"]), "ps");
    let id = id.trim();
    until("the init script holds the first server", || {
        exec("test -p /tmp/hold").status.success()
    });

    // Two more checks by Docker, or one that passes: the second started while the first server held.
    let streak = |h: &serde_json::Value| h["FailingStreak"].as_u64().unwrap();
    let held = streak(&health_state(id));
    let mut state = serde_json::Value::Null;
    until("two health checks on the first server", || {
        state = health_state(id);
        streak(&state) >= held + 2 || state["Status"] == "healthy"
    });
    assert_eq!(state["Status"], "starting", "{state}");
    for entry in state["Log"].as_array().unwrap() {
        assert_eq!(entry["ExitCode"], 2, "{entry}");
        assert_eq!(entry["Output"], "127.0.0.1:5432 - no response\n");
    }
    let socket = exec("pg_isready -U bigbrotr");
    assert_eq!(
        ok(&socket, "the check on the socket"),
        "/var/run/postgresql:5432 - accepting connections\n",
        "the first server answers on its socket"
    );

    // The check of compose.yaml, run until it passes, through the end of the first server and the start of the real
    // one; it writes /tmp/tried after its first failure, and then the hold ends. The timeout only ends a hang.
    let listen = std::thread::scope(|s| {
        let listen = s.spawn(|| {
            exec(&format!(
                "timeout 120 sh -c 'until {check} > /dev/null 2>&1; do touch /tmp/tried; done' && \
                 psql -h 127.0.0.1 -p 5432 -U bigbrotr -d bigbrotr -Atc 'SHOW listen_addresses'"
            ))
        });
        until("a failed check in the loop", || {
            exec("test -e /tmp/tried").status.success()
        });
        // As the owner of the FIFO: in /tmp the kernel refuses root the open of a FIFO of another user
        // (fs.protected_fifos, 1 on the development host).
        let end = [
            "exec",
            "-T",
            "--user",
            "postgres",
            "postgres",
            "sh",
            "-c",
            "echo > /tmp/hold",
        ];
        ok(&project.compose(&end), "end the hold");
        listen.join().unwrap()
    });
    assert_eq!(
        ok(&listen, "the check, then a TCP connection"),
        "*\n",
        "the server that passed the check listens on TCP"
    );

    ok(
        &project.compose(&["up", "-d", "--wait", "postgres"]),
        "up --wait",
    );
    let state = health_state(id);
    assert_eq!(state["Status"], "healthy");
    for entry in state["Log"].as_array().unwrap() {
        let output = entry["Output"].as_str().unwrap();
        assert!(
            output == "127.0.0.1:5432 - no response\n"
                || output == "127.0.0.1:5432 - rejecting connections\n"
                || output == "127.0.0.1:5432 - accepting connections\n",
            "only the pg_isready state: {entry}"
        );
    }
    let log = ok(
        &project.compose(&["logs", "--no-log-prefix", "postgres"]),
        "logs",
    );
    assert!(log.contains("ready to accept connections"), "{log}");
    // A try in the start of the real server gets "the database system is starting up": a state, not a login.
    let logins: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("FATAL") && !l.contains("the database system is starting up"))
        .collect();
    assert!(
        logins.is_empty(),
        "a check logged a failed login: {logins:#?}"
    );
}

fn docker(args: &[&str]) -> Output {
    Command::new("docker").args(args).output().unwrap()
}

/// The address that Compose published for port 5432 of postgres, as `127.0.0.1:<port>`.
fn published(project: &Project) -> String {
    ok(&project.compose(&["port", "postgres", "5432"]), "port")
        .trim()
        .to_owned()
}

// Property: on a new volume, up --wait returns only when PostgreSQL takes TCP connections: the one-try connect of the
// product (Coordination::connect, as migrate opens PostgreSQL) right after it succeeds, 20 times in a row on each of 6
// stacks that start at once. The check of compose.yaml runs every 100 ms here, so that it meets the first server: at
// its own 2 s that server had ended before the first check on the development host, and the check on the socket failed
// 0 of 120 connects (measured); here it fails 107 of 120. 1,200 retries keep its 120 s before unhealthy. initdb does
// not sync its files: that wait comes before the first server, where no check can pass, and made a round 3 times
// slower on the busy disk (measured). Source of truth: the answer of the server to that connect, at the address that
// Compose published.
#[test]
fn tcp_answers_right_after_up_wait() {
    const STACKS: usize = 6;
    const ROUNDS: usize = 20;
    let failed: Vec<String> = std::thread::scope(|s| {
        let stacks: Vec<_> = (0..STACKS)
            .map(|stack| {
                s.spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .unwrap();
                    let project = Project::new(
                        "services:
  postgres:
    ports: !override ['127.0.0.1::5432']
    environment: {POSTGRES_INITDB_ARGS: --no-sync}
    healthcheck: {interval: 100ms, retries: 1200}
",
                    );
                    let mut failed = Vec::new();
                    for round in 0..ROUNDS {
                        ok(
                            &project.compose(&["up", "-d", "--wait", "postgres"]),
                            "up --wait",
                        );
                        let url = format!(
                            "postgres://bigbrotr:bigbrotr@{}/bigbrotr",
                            published(&project)
                        );
                        if let Err(e) = rt.block_on(Coordination::connect(&url)) {
                            failed.push(format!("stack {stack}, round {round}: {e}"));
                        }
                        // The container and its volume go, so the next round starts on a new volume; the network of
                        // the project stays (a down of each round took about 2 s more under the 6 stacks, measured).
                        ok(
                            &project.compose(&["rm", "--stop", "--force", "postgres"]),
                            "rm",
                        );
                        let volume = format!("{}_postgres", project.name);
                        ok(&docker(&["volume", "rm", &volume]), "volume rm");
                    }
                    failed
                })
            })
            .collect();
        stacks.into_iter().flat_map(|t| t.join().unwrap()).collect()
    });
    assert!(
        failed.is_empty(),
        "{} of {} connects failed: {failed:#?}",
        failed.len(),
        STACKS * ROUNDS
    );
}
