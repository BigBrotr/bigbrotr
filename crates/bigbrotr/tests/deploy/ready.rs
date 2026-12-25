//! A role is healthy once it holds its lock and both engines answer it (docs/spec/deploy.md#ready): the first start of
//! an installation, on real containers with the health checks of the release.

use std::net::TcpListener;

use bigbrotr_replay::Hostile;
use serde_json::{Value, json};

use super::EXEC;
use super::stack::{Release, host_gateway, relays_of, replay_for_containers, text};

/// A new installation of `relays` is up in one command, which ends with 0. That no round of the census has ended is a
/// fact of `status` and `doctor`, and no fault: the verdict does not fail, and `doctor` has no finding.
fn is_up_in_one_command(relays: &[String]) -> Release {
    let flags: Vec<&str> = relays.iter().flat_map(|url| ["--relay", url]).collect();
    let release = Release::new(&flags, &relays_of(2));
    release.up();

    let doc = |args: &[&str]| -> Value { serde_json::from_str(&release.bigbrotr(args)).unwrap() };
    for role in ["collect", "census", "maintain", "serve"] {
        let health = release.inspect(role)["State"]["Health"]["Status"].take();
        assert_eq!(health, "healthy", "{role}");
    }
    // Each one, also before the first row of collect and of the census.
    super::until("collect and the census say their state", || {
        let status = doc(&["status", "--json"]);
        assert_ne!(status["verdict"]["state"], "fail", "{status}");
        let runs = |role: &str| status["roles"][role]["state"] == "running";
        runs("collect") && runs("census")
    });
    let said = release.bigbrotr(&["status"]);
    let doctor = doc(&["doctor", "--json"]);
    assert_eq!(doctor["findings"], json!([]), "{doctor}");
    // The clock of the host closes a round at each fifth minute, so one can have ended meanwhile.
    let last = &doctor["census"]["last_round_ms"];
    assert!(
        last.is_i64() || said.contains("no round has ended yet"),
        "{doctor}\n{said}"
    );
    release
}

/// Property: with an old value of collect that says one free byte, `status` gives the free space of the data disk as it
/// is, in the service `reader` and in a container of the `cli`. Source of truth: the row written here; a disk that
/// holds this stack has more than one byte.
fn the_free_space_is_of_now(release: &Release) {
    text(&release.compose(&["stop", "collect"]), "stop collect");
    // A row of less than 30 seconds can be of another disk, that of ClickHouse, and counts (docs/spec/flow.md#disk).
    let sql = "UPDATE governor SET disk_free = 1, at = now() - interval '1 minute'";
    let psql = ["postgres", "psql", "-U", "bigbrotr", "-Atc", sql];
    text(&release.compose(&[&EXEC[..], &psql].concat()), sql);
    let cli = ["run", "--rm", "-T", "cli", "status", "--json"];
    let cli = text(&release.compose(&cli), "cli status");
    for doc in [release.bigbrotr(&["status", "--json"]), cli] {
        let doc: Value = serde_json::from_str(&doc).unwrap();
        assert!(doc["disk"]["free_bytes"].as_u64() > Some(1), "{doc}");
    }
}

/// Property: `docker compose up -d --wait` on an empty installation ends with 0 beside relays that write one byte a
/// second. Source of truth: the exit code of Compose, the health that Docker gives for each container.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn up_beside_slow_relays() {
    let (net, urls) = replay_for_containers(2, Vec::new(), Vec::new()).await;
    for relay in 0..2 {
        let slow = Hostile::Slow { bytes_per_s: 1 };
        net.set_hostile(relay, Some(slow)).unwrap();
    }
    let up = tokio::task::spawn_blocking(move || is_up_in_one_command(&urls));
    drop(up.await.unwrap());
}

/// Property: the same with relays that never answer: one whose host takes the connection and says nothing, one whose
/// port is closed, and one whose name no resolver knows. Source of truth: as above. The free space of the disk is read
/// on the same stack.
#[test]
fn up_with_no_relay_that_answers() {
    let silent = TcpListener::bind((host_gateway(), 0)).unwrap();
    let closed = TcpListener::bind((host_gateway(), 0)).unwrap();
    let port = |l: &TcpListener| l.local_addr().unwrap().port();
    let urls = [
        format!("ws://r0.replay.test:{}", port(&silent)),
        format!("ws://r1.replay.test:{}", port(&closed)),
        "wss://relay.example.com".to_owned(),
    ];
    drop(closed);
    let release = is_up_in_one_command(&urls);
    the_free_space_is_of_now(&release);
}
