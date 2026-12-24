//! A role is healthy once it holds its lock and both engines answer it (docs/spec/deploy.md#ready): the first start of
//! an installation, on real containers with the health checks of the release.

use std::net::TcpListener;
use std::time::Instant;

use bigbrotr_replay::Hostile;
use serde_json::Value;

use super::stack::{Release, host_gateway, relays_of, replay_for_containers};

/// A new installation of `relays` is up in one command: it ends with 0, and before the 5 minutes that a round of the
/// census can take. That no round has ended is a fact of `status` and `doctor`, and no fault: the verdict does not fail,
/// and `doctor` has no finding.
fn is_up_in_one_command(relays: &[String]) {
    let flags: Vec<&str> = relays.iter().flat_map(|url| ["--relay", url]).collect();
    let release = Release::new(&flags, &relays_of(2));
    let from = Instant::now();
    release.up();
    assert!(from.elapsed().as_secs() < 180, "{:?}", from.elapsed());

    let json = |args: &[&str]| -> Value { serde_json::from_str(&release.bigbrotr(args)).unwrap() };
    for role in ["collect", "census", "maintain", "serve"] {
        let health = release.inspect(role)["State"]["Health"]["Status"].take();
        assert_eq!(health, "healthy", "{role}");
    }
    let status = json(&["status", "--json"]);
    assert_ne!(status["verdict"]["state"], "fail", "{status}");
    assert_eq!(status["roles"]["census"]["state"], "running", "{status}");
    let doctor = json(&["doctor", "--json"]);
    assert_eq!(doctor["findings"], serde_json::json!([]), "{doctor}");
    // The clock of the host closes a round at each fifth minute, so one can have ended meanwhile.
    if doctor["census"]["last_round_ms"].is_null() {
        let first = "no round has ended yet";
        for command in ["status", "doctor"] {
            let said = release.bigbrotr(&[command]);
            assert!(said.contains(first), "{command}: {said}");
        }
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
    tokio::task::spawn_blocking(move || is_up_in_one_command(&urls))
        .await
        .unwrap();
}

/// Property: the same with relays that never answer: one whose host takes the connection and says nothing, one whose
/// port is closed, and one whose name no resolver knows. Source of truth: as above.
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
    is_up_in_one_command(&urls);
}
