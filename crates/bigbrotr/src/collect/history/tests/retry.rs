//! The 403 rule on the actors (docs/spec/collect.md#backoff, rule 7), through the runner and the rows of the role. The
//! pauses are written as the census writes them, and the sessions are read with the SQL of this file.

use bigbrotr_core::clock;
use bigbrotr_store::coordination::Coordination;

use super::relays::sockets;
use super::*;

const DAY: Duration = Duration::from_secs(86_400);

// Property: while the census holds a host by the 403 rule, its relay with no open socket has no actor and is counted as
// refused; the relay of the host whose live socket is open keeps it and delivers; a relay of another host is not
// touched. An answer that is no 403 gives the actor back, and it dials. A pause that only ends gives it back 1 h after
// its end, not before, also when the refusal of the daily check set its own pause and its round is not judged yet. A
// pause of 24 h that the relay asked for takes no actor. Source of truth: docs/spec/collect.md#backoff, rule 7; the
// writes of the census; the upgrades and the live subscriptions of the replay relays, the sessions by SQL. Race: the
// runner reads the registry between two reads of the rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocked_403_drops_actor() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
        relays: 3,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    net.kill(0).await;
    // Relays 0 and 1 are two relays of one host; 0 does not answer.
    let mut relays = Vec::new();
    for (i, host) in ["a", "a", "b"].iter().enumerate() {
        let port = net.addr(i).port();
        let url = canonical(&format!("ws://{host}.replay.test:{port}")).unwrap();
        relays.push((db.store().relay_id(&url, "operator").await.unwrap(), url));
    }
    let silent = relays[0].0;
    let wiring = Wiring {
        runner_starts: true,
        discovered: true,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, START_S, wiring).await;
    let live = || [1, 2].map(|i| net.live_subscriptions(i));
    role.until("two live subscriptions", || async { live() == [1, 1] })
        .await;
    let actors = Arc::clone(&role.actors);
    let running = || -> Vec<RelayId> { read_actors(&actors).keys().copied().collect() };
    let all: Vec<RelayId> = relays.iter().map(|(r, _)| *r).collect();
    assert_eq!(running(), all);

    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    let rows = Rows::start(
        Coordination::connect(&db.postgres_url()).await.unwrap(),
        (role.table.clone(), role.asks.clone()),
        role.board.clone(),
        Arc::clone(&role.actors),
        role.shares.clone(),
        role.cold.clone(),
    )
    .await;
    let census = db.store().census_lock().await.unwrap();
    let host: i32 = db
        .postgres()
        .query_one(
            "SELECT host FROM relay WHERE id = $1",
            &[&i32::try_from(silent.0).unwrap()],
        )
        .await
        .unwrap()
        .get(0);
    let host = u32::try_from(host).unwrap();
    let refused = async |at: SystemTime, wait: Duration| {
        let wait_s = i32::try_from(wait.as_secs()).unwrap();
        coordination
            .pause_host(silent, at, at + wait, wait_s)
            .await
            .unwrap();
    };

    // The relay asked for 24 h itself: it keeps its actor.
    refused(SystemTime::now(), DAY).await;
    rows.tick(SystemTime::now()).await;
    role.steps_on().await;
    assert_eq!(running(), all);

    census.pause_403(host, SystemTime::now()).await.unwrap();
    let seen = rows.tick(SystemTime::now()).await;
    assert_eq!(seen.paused.len(), 1, "{seen:?}");
    role.until("the relay with no open socket has no actor", || async {
        running() == all[1..]
    })
    .await;
    role.steps_on().await;
    assert_eq!(running(), all[1..]);
    assert_eq!(live(), [1, 1], "the open live sockets stay");
    let seen = rows.tick(SystemTime::now()).await;
    let paused = role.table.paused(&relays[0].1).unwrap();
    assert!(paused.wait_s >= 86_400, "{paused:?}");
    assert_eq!(
        (seen.hosts.len(), seen.paused.len()),
        (2, 1),
        "a relay with no actor still counts: {seen:?}"
    );
    let e = synthetic_at(1, u64::try_from(clock::now_ms() / 1_000).unwrap()).remove(0);
    net.publish(1, e.clone());
    role.until("the event of the paused host", || async {
        sighted(&db, relays[1].0)
            .await
            .contains(&hex::encode(e.id.0))
    })
    .await;

    // The relay answers the census: its actor comes back and dials.
    net.restart(0).await.unwrap();
    census.end_403(host, SystemTime::now()).await.unwrap();
    rows.tick(SystemTime::now()).await;
    assert_eq!(role.table.paused(&relays[0].1), None);
    role.until("the live subscription of the relay", || async {
        net.live_subscriptions(0) == 1
    })
    .await;
    assert_eq!(running(), all);
    assert_eq!(
        sockets(&role, &relays),
        [Some(Socket::Connected); 3],
        "no other relay lost its socket"
    );

    // The pause of a relay that is gone again: its end alone gives the actor back an hour later.
    net.kill(0).await;
    role.until("the live socket of the relay ended", || async {
        let actors = read_actors(&actors);
        actors[&silent].status().socket != Socket::Connected
    })
    .await;
    let now = SystemTime::now();
    census.pause_403(host, now).await.unwrap();
    let (until, minute) = (now + DAY, Duration::from_secs(60));
    for (at, has, refusal) in [
        (now, false, false),
        (until + 5 * minute, false, false),
        // The census dials the host, and the refusal waits for its judgement.
        (until + 6 * minute, false, true),
        (until + 59 * minute, false, false),
        (until + 61 * minute, true, false),
    ] {
        if refusal {
            refused(at, minute).await;
        }
        rows.tick(at).await;
        role.until("the actor follows the rule", || async {
            running().contains(&silent) == has
        })
        .await;
        role.steps_on().await;
        assert_eq!(running().contains(&silent), has, "{at:?}");
    }
    role.stop().await;
}
