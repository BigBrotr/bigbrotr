//! The start of many actors at the pace of collect (docs/spec/collect.md#limits, "New connections of the host").

use super::*;
use crate::turns::Turns;

/// 2026-12-09 22:30:00 UTC, so no run of a test crosses the UTC hour of the connection budget.
const HALF_HOUR: i64 = 1_796_855_400_000;
const RELAYS: usize = 60;

/// Starts one actor on each of `RELAYS` replay relays at once, each on an address of its own, on the `Shared` of the
/// role with the collect gap of `new_connections_per_second = key`, and gives the instants of the upgrades that the
/// relays counted, in ms from the start, sorted. The paused clock moves to the next turn only when each relay waits for
/// one or has upgraded and answered its live `REQ`, so each upgrade is at the instant of its open.
async fn upgrades(key: usize) -> Vec<i64> {
    let derived = config_with(&format!(
        "memory = \"6GB\"\nnew_connections_per_second = {key}"
    ));
    let mut nets = Vec::new();
    for i in 0..RELAYS {
        let config = Config {
            corpus: Vec::new(),
            relays: 1,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        };
        nets.push(
            bigbrotr_replay::Server::spawn_on(relay_ip(i), config)
                .await
                .unwrap(),
        );
    }
    // A blocking task that runs keeps the runtime from moving the clock by itself (tokio::time::pause).
    let (hold, held) = std::sync::mpsc::channel::<()>();
    let blocker = tokio::task::spawn_blocking(move || {
        let _ = held.recv();
    });
    tokio::time::pause();
    let turns = Arc::new(Turns::new(HALF_HOUR));
    let mut shared = super::super::super::shared(
        Arc::new(ByName),
        Guard::default(),
        Counter::from(0),
        (
            (
                Limits::start(512 << 10),
                Arc::new(KindPolicy::all(Level::Full)),
            ),
            None,
        ),
        admit::fingerprints(&admit::SharedMap::default()),
        // No bandwidth budget: its refill would sleep on this clock beside the dials.
        (
            None,
            derived.collect_gap,
            true,
            bigbrotr_net::neg::ListRoom::of_rest(1 << 30),
        ),
        (turns.clone(), &NetMetrics::default()),
    );
    // Only the dials wait on the clock of the table: the actors keep their timers on a clock of their own, and with no
    // evidence a connected relay does not wait for the end of its delivery bucket.
    shared.clock = Arc::new(TokioClock::default());
    shared.evidence = false;
    let pool = Pool::new(64 << 20, 64 << 20, 64 << 20);
    let (sink, mut reports) = mpsc::channel(512);
    let drain = tokio::spawn(async move { while reports.recv().await.is_some() {} });
    let actors: Vec<_> = nets
        .iter()
        .enumerate()
        .map(|(i, net)| {
            let url = canonical(&format!("ws://r{i}.replay.test:{}", net.addr(0).port())).unwrap();
            actor::spawn(
                RelayId(u32::try_from(i).unwrap()),
                url,
                actor::Stored::default(),
                shared.clone(),
                pool.clone(),
                one_sink(sink.clone()),
            )
        })
        .collect();
    drop((sink, shared));
    let mut polls = 0;
    loop {
        // tokio polls the sockets once in 61 polls of tasks: so many for one read of the counters of every relay.
        for _ in 0..61 {
            tokio::task::yield_now().await;
        }
        let (upgraded, eoses) = nets.iter().fold((0, 0), |(u, e), n| {
            let c = n.counters(0);
            (u + c.upgrades.len(), e + usize::try_from(c.eoses).unwrap())
        });
        if upgraded == RELAYS {
            break;
        }
        let (waiting, next) = turns.waiting();
        polls += 1;
        assert!(
            polls < 10_000,
            "no turn comes: {upgraded} upgraded, {eoses} EOSE, {waiting} waiting"
        );
        if let Some(next) = next
            && upgraded == eoses
            && waiting + upgraded == RELAYS
        {
            Turns::reach(next).await;
            polls = 0;
        }
    }
    let mut at: Vec<i64> = nets
        .iter()
        .flat_map(|n| n.counters(0).upgrades)
        .map(|at| turns.unix_ms(at) - HALF_HOUR)
        .collect();
    at.sort_unstable();
    for a in actors {
        a.stop(Stop::Clean);
        a.join().await;
    }
    drain.await.unwrap();
    drop(hold);
    blocker.await.unwrap();
    at
}

// Property: a start of 60 relays on 60 addresses opens one connection at a time, at the collect part of the key: at 20
// at least 67 ms apart and at most 15 in any second, at 1 at least 1,334 ms apart; and each of the 60 gets its socket.
// Source of truth: docs/spec/collect.md#limits (⌈4,000 / (3 × 20)⌉ = 67 and ⌈4,000 / (3 × 1)⌉ = 1,334, by hand) and the
// upgrade instants that the replay relays counted. Restricted: the key 1, the smallest that `config check` takes.
#[tokio::test]
async fn start_paced() {
    for (key, gap) in [(20, 67), (1, 1_334)] {
        let at = upgrades(key).await;
        assert_eq!(at.len(), RELAYS, "{at:?}");
        for pair in at.windows(2) {
            assert!(pair[1] - pair[0] >= gap, "key {key}: {at:?}");
        }
        for (i, first) in at.iter().enumerate() {
            let second = at[i..].iter().take_while(|t| **t - first < 1_000).count();
            assert!(second <= 15, "key {key}: {second} from {first} ms: {at:?}");
        }
        tokio::time::resume();
    }
}
