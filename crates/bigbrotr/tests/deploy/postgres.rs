//! The health check of PostgreSQL (docs/spec/deploy.md#compose-yaml): it passes only on the server that takes TCP
//! connections, never on the server of the image's first start, so `up --wait` returns when migrate can connect.
//! And what a restart of the cluster keeps: the value of the installation.

use std::process::{Command, Output};

use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::testkit::TempDb;

use super::{Project, read, root, until};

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

/// The `healthcheck:` line of the service `name` in a Compose text whose services are indented by two spaces.
fn healthcheck<'a>(text: &'a str, name: &str) -> &'a str {
    let service = text
        .split(&format!("\n  {name}:"))
        .nth(1)
        .unwrap_or_else(|| panic!("no service {name}"));
    // The lines of the service: up to the next line indented by less than four spaces.
    let line = service
        .lines()
        .skip(1)
        .take_while(|l| l.is_empty() || l.starts_with("    "))
        .map(str::trim)
        .find(|l| l.starts_with("healthcheck: {"))
        .unwrap_or_else(|| panic!("{name} has no one-line healthcheck"));
    &line[..=line.rfind('}').unwrap()]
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

/// The health state of the container `id`, as Docker keeps it (`State.Health`, with the last 5 checks).
fn health_state(id: &str) -> serde_json::Value {
    let out = Command::new("docker")
        .args(["inspect", "--format", "{{json .State.Health}}", id])
        .output()
        .unwrap();
    serde_json::from_str(&ok(&out, "inspect")).unwrap()
}

/// The part of an override file that holds the first server of `postgres` with an init script, until `end_hold`.
const HOLD: &str = "
    configs: [{source: hold, target: /docker-entrypoint-initdb.d/hold.sh}]
configs:
  hold:
    content: |
      mkfifo /tmp/hold
      read -r _ < /tmp/hold
";

/// The container of `postgres` and its health state after two more checks by Docker while `HOLD` holds the first
/// server, or once a check passed: of the two, the second started on that server.
fn checked_on_the_first_server(project: &Project) -> (String, serde_json::Value) {
    until("the init script holds the first server", || {
        project
            .exec(&["postgres", "test", "-p", "/tmp/hold"])
            .status
            .success()
    });
    let id = ok(&project.compose(&["ps", "-q", "postgres"]), "ps");
    let id = id.trim().to_owned();
    let streak = |h: &serde_json::Value| h["FailingStreak"].as_u64().unwrap();
    let held = streak(&health_state(&id));
    let mut state = serde_json::Value::Null;
    until("two health checks on the first server", || {
        state = health_state(&id);
        streak(&state) >= held + 2 || state["Status"] == "healthy"
    });
    (id, state)
}

/// Ends `HOLD`: the entrypoint stops the first server and starts the real one. As the owner of the FIFO: in /tmp the
/// kernel refuses root the open of a FIFO of another user (fs.protected_fifos, 1 on the development host).
fn end_hold(project: &Project) {
    let end = [
        "--user",
        "postgres",
        "postgres",
        "sh",
        "-c",
        "echo > /tmp/hold",
    ];
    ok(&project.exec(&end), "end the hold");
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
    let project = Project::new(&format!(
        "services:
  postgres:
    ports: !override []{HOLD}"
    ));
    let exec = |script: &str| project.exec(&["postgres", "sh", "-c", script]);
    ok(&project.compose(&["up", "-d", "postgres"]), "up");
    let (id, state) = checked_on_the_first_server(&project);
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
        end_hold(&project);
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
    let state = health_state(&id);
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

// Property: on a new volume, up --wait returns only when PostgreSQL takes TCP connections: the one-try connect of the
// product (Coordination::connect, as migrate opens PostgreSQL) right after it succeeds, on each of 6 stacks that start
// at once. An init script holds the first server until Docker has checked it, so each start is the hard case: a check
// that passes on that server (the socket form) ends up --wait there, where no connect can pass. With no hold that
// form failed 21 of 48 connects on the busy development host (measured), so only many starts would find it. The check
// runs every 100 ms here, for a short hold; 1,200 retries keep its 120 s before unhealthy. initdb does not sync its
// files: that wait comes before the first server, where no check can pass. Source of truth: the answer of the server
// to that connect, at the address that Compose published.
#[test]
fn tcp_answers_right_after_up_wait() {
    const STACKS: usize = 6;
    let failed: Vec<String> = std::thread::scope(|s| {
        let stacks: Vec<_> = (0..STACKS)
            .map(|stack| s.spawn(move || connect_after_up_wait().err().map(|e| (stack, e))))
            .collect();
        stacks
            .into_iter()
            .filter_map(|t| t.join().unwrap())
            .map(|(stack, e)| format!("stack {stack}: {e}"))
            .collect()
    });
    assert!(
        failed.is_empty(),
        "{} of {STACKS} connects failed: {failed:#?}",
        failed.len()
    );
}

/// The connect of the product right after `up --wait` of a stack of its own returns, on a new volume.
fn connect_after_up_wait() -> Result<(), String> {
    let project = Project::new(&format!(
        "services:
  postgres:
    ports: !override ['127.0.0.1::5432']
    environment: {{POSTGRES_INITDB_ARGS: --no-sync}}
    healthcheck: {{interval: 100ms, retries: 1200}}{HOLD}"
    ));
    std::thread::scope(|s| {
        let up = s.spawn(|| project.compose(&["up", "-d", "--wait", "postgres"]));
        let (_, state) = checked_on_the_first_server(&project);
        // A check that passed on the first server: up --wait returns with the hold on.
        if state["Status"] != "healthy" {
            end_hold(&project);
        }
        ok(&up.join().unwrap(), "up --wait");
    });
    let url = format!(
        "postgres://bigbrotr:bigbrotr@{}/bigbrotr",
        project.published("postgres", "5432")
    );
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(Coordination::connect(&url))
        .map(drop)
        .map_err(|e| e.to_string())
}

// Property: the value of the installation that the census reads (`Store::installation_value`, with a store of the
// ClickHouse user `census`) is the same before and after a restart of PostgreSQL, and the cluster of another
// installation, the shared one of the tests, has another. Source of truth: docs/spec/census.md#pace, rule 1 (the
// 64-bit `system_identifier` "differs between installations and stays the same across restarts"); `pg_controldata` in
// the container, which reads the file of the cluster.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn installation_value() {
    let db = TempDb::with_views().await;
    // The data on the volume that the image declares, not in the memory of compose.yaml, which a restart empties.
    let project = Project::new(
        "services:
  postgres:
    tmpfs: !override []
    ports: !override ['127.0.0.1::5432']
    environment: {POSTGRES_INITDB_ARGS: --no-sync}
    healthcheck: {interval: 100ms, retries: 1200}",
    );
    ok(
        &project.compose(&["up", "-d", "--wait", "postgres"]),
        "up --wait",
    );
    let value = async || {
        // Docker chooses the port again at each start.
        let at = project.published("postgres", "5432");
        let url = format!("postgres://bigbrotr:bigbrotr@{at}/bigbrotr");
        let store = db.store_on("census", &url).await;
        store.installation_value().await.unwrap()
    };
    let before = value().await;
    ok(&project.compose(&["restart", "postgres"]), "restart");
    ok(
        &project.compose(&["up", "-d", "--wait", "postgres"]),
        "up --wait after the restart",
    );
    assert_eq!(value().await, before);

    let control = project.exec(&["postgres", "sh", "-c", "pg_controldata \"$PGDATA\""]);
    let control = ok(&control, "pg_controldata");
    let line = control
        .lines()
        .find_map(|l| l.strip_prefix("Database system identifier:"));
    let written: u64 = line.unwrap().trim().parse().unwrap();
    assert_eq!(before.cast_unsigned(), written);
    let other = db.store_as("census").await.installation_value().await;
    assert_ne!(other.unwrap(), before);
}
