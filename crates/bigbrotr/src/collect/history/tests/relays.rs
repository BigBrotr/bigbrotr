//! Which relays collect reads and which of them hold a live socket (docs/spec/collect.md#relays), through the role: the
//! runner starts every actor from the registry, as with `relays = "discovered"`. The live subscriptions are those that
//! each replay relay counts; the sessions and the cursors are read with the SQL of this file.

use std::net::SocketAddr;

use bigbrotr_net::addr::CONNECTIONS_PER_RELAY;
use bigbrotr_replay::fixtures;

use super::*;

/// `relays = "discovered"` with a live budget of `live` and the history floor.
fn discovered(live: usize) -> Wiring {
    Wiring {
        sockets: Sockets { live, history: 20 },
        runner_starts: true,
        discovered: true,
        ..Wiring::default()
    }
}

/// `relays` replay relays of `class` with `corpus`.
async fn replay(relays: usize, corpus: Vec<Event>, class: ReplayClass) -> bigbrotr_replay::Handle {
    bigbrotr_replay::Server::spawn(Config {
        corpus,
        relays,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![class; relays],
        served_log: None,
    })
    .await
    .unwrap()
}

/// The state of `relay` in the registry, as the census or the user sets it.
pub(super) async fn set_state(db: &TempDb, relay: RelayId, state: &str) {
    db.postgres()
        .execute(
            &format!("UPDATE relay SET state = '{state}' WHERE id = $1"),
            &[&i32::try_from(relay.0).unwrap()],
        )
        .await
        .unwrap();
}

/// The socket state of each of `relays`; `None`: no actor.
pub(super) fn sockets(role: &Role, relays: &[(RelayId, RelayUrl)]) -> Vec<Option<Socket>> {
    let actors = read_actors(&role.actors);
    relays
        .iter()
        .map(|(r, _)| actors.get(r).map(|a| a.status().socket))
        .collect()
}

impl Role {
    /// Waits for 3 more steps: the state that the first of them read holds in the two after it.
    pub(super) async fn steps_on(&mut self) {
        let (steps, from) = (Arc::clone(&self.steps), self.steps());
        self.until("3 more steps", || async {
            steps.load(Ordering::SeqCst) >= from + 3
        })
        .await;
    }
}

/// The live sessions of `relay`, oldest first: status, start and end in Unix ms (0: open).
pub(super) async fn live_sessions(db: &TempDb, relay: RelayId) -> Vec<(String, i64, i64)> {
    db.clickhouse()
        .query(
            "SELECT toString(status), toUnixTimestamp64Milli(started), \
             if(status = 'open', 0, toUnixTimestamp64Milli(ended)) \
             FROM sessions FINAL WHERE relay = ? AND method = 'live' ORDER BY id",
        )
        .bind(relay.0)
        .fetch_all()
        .await
        .unwrap()
}

/// The live `pos` of `relay`: the start of its gap; `None`: none.
async fn live_pos(db: &TempDb, relay: RelayId) -> Option<i64> {
    db.postgres()
        .query_opt(
            "SELECT pos FROM cursor WHERE relay = $1 AND stream = 'live'",
            &[&i32::try_from(relay.0).unwrap()],
        )
        .await
        .unwrap()
        .and_then(|r| r.get(0))
}

// Property: with more active relays than live places, the places go in the order of the seed list, and nothing
// rotates: a relay that enters later takes no place in use, whatever its line; the place of a relay that leaves goes to
// the next one in the order; and that relay, back again, finds no place. A relay with no place is in socket state
// `revisit`, has no live subscription and gets its history. Source of truth: docs/spec/collect.md#relays, rules 1 to 3;
// the live subscriptions that the replay relays count and the sessions by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_rotation() {
    use Socket::{Connected, Revisit};
    let db = TempDb::new().await;
    let net = replay(4, synthetic(20), ReplayClass::Paged).await;
    let relays = relays(&db, &net).await;
    let [a, out, b, later] = [0, 1, 2, 3].map(|i: usize| relays[i].0);
    set_state(&db, later, "dormant").await;
    let wiring = Wiring {
        seeds: [2, 0, 3].map(|i: usize| relays[i].1.clone()).to_vec(),
        ..discovered(2)
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let live = || [0, 1, 2, 3].map(|i| net.live_subscriptions(i));
    role.until("the two places in use", || async { live() == [1, 0, 1, 0] })
        .await;
    assert_eq!(
        sockets(&role, &relays),
        [Some(Connected), Some(Revisit), Some(Connected), None]
    );
    role.until("the history of the relay with no live socket", || async {
        written(&db).await.contains_key(&out.0)
    })
    .await;

    // The first line of the seed list is no reason to take a place in use.
    set_state(&db, later, "active").await;
    role.steps_on().await;
    let full = [
        Some(Connected),
        Some(Revisit),
        Some(Connected),
        Some(Revisit),
    ];
    assert_eq!(sockets(&role, &relays), full);
    assert_eq!(live(), [1, 0, 1, 0]);

    set_state(&db, a, "dormant").await;
    role.until(
        "the free place goes to the next line of the list",
        || async { live() == [0, 0, 1, 1] },
    )
    .await;
    set_state(&db, a, "active").await;
    role.steps_on().await;
    assert_eq!(
        sockets(&role, &relays),
        [
            Some(Revisit),
            Some(Revisit),
            Some(Connected),
            Some(Connected)
        ]
    );
    assert_eq!(live(), [0, 0, 1, 1]);
    role.stop().await;
    let rows = live_sessions(&db, b).await;
    assert_eq!(rows.len(), 1, "a live socket that nothing took: {rows:?}");
    assert!(live_sessions(&db, out).await.is_empty());
}

// Property: a relay whose address has its 32 live sockets gets none, whatever the budget: it is in socket state
// `revisit`; a live place that ends on the address goes to it. Source of truth: docs/spec/collect.md#limits (32 live
// sockets of one address that is no CDN) and #relays, rule 3 (`address cap`); the live subscriptions that the replay
// relays count.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_address_waits_for_a_place() {
    let db = TempDb::new().await;
    let net = replay(33, Vec::new(), ReplayClass::Paged).await;
    let relays = relays(&db, &net).await;
    // No history: `since` is the clock of the plan.
    let mut role = Role::start_with(&db, &relays, START_S, discovered(1_000)).await;
    let live = || -> BTreeSet<usize> {
        (0..33)
            .filter(|&i| net.live_subscriptions(i) == 1)
            .collect()
    };
    let actors = Arc::clone(&role.actors);
    let waiting = || {
        let actors = read_actors(&actors);
        actors.values().filter(|a| !a.has_live()).count()
    };
    role.until("32 live and one with no live part", || async {
        live().len() == 32 && waiting() == 1
    })
    .await;
    let all = sockets(&role, &relays);
    let last = all
        .iter()
        .position(|s| *s == Some(Socket::Revisit))
        .unwrap();
    assert!(!live().contains(&last));
    role.steps_on().await;
    assert!(!live().contains(&last) && live().len() == 32);

    let leaves = *live().first().unwrap();
    set_state(&db, relays[leaves].0, "blocked").await;
    role.until("the relay takes the place that ended", || async {
        let live = live();
        live.contains(&last) && live.len() == 32 && !live.contains(&leaves)
    })
    .await;
    role.stop().await;
}

/// The open connections of the relays of `net`, as the kernel lists them: their ends at the relay, each with its peer.
/// The whole address counts: a relay of another test can have the same port on another loopback address.
fn open_sockets(net: &bigbrotr_replay::Handle, relays: usize) -> Vec<String> {
    let relays: Vec<String> = (0..relays)
        .map(|i| match net.addr(i) {
            SocketAddr::V4(a) => {
                let ip = u32::from_ne_bytes(a.ip().octets());
                format!("{ip:08X}:{:04X}", a.port())
            }
            SocketAddr::V6(a) => panic!("a relay on {a}"),
        })
        .collect();
    let tcp = std::fs::read_to_string("/proc/self/net/tcp").unwrap();
    tcp.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace().skip(1);
            let (local, peer, state) = (fields.next()?, fields.next()?, fields.next()?);
            (state == "01" && relays.iter().any(|r| r == local)).then(|| format!("{local} {peer}"))
        })
        .collect()
}

// Property: with a history pool of one socket, one relay at a time has a probe or a history session, every relay gets
// its history, and at most one history socket is open beside the live ones: the idle socket of a relay closes when the
// next relay needs its place. Source of truth: docs/spec/flow.md#permits (the sockets of the history pool are those
// that the share holds); the sessions by SQL: none starts before the one before it ended; the open connections in the
// table of the kernel. Restricted: the smallest pool.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_history_socket_serves_all() {
    let db = TempDb::new().await;
    let net = replay(4, synthetic(20), ReplayClass::Paged).await;
    let relays = relays(&db, &net).await;
    let wiring = Wiring {
        sockets: Sockets {
            live: 4,
            history: 1,
        },
        ..discovered(4)
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let nov_14 = fixtures::SYNTHETIC_BASE;
    let most = Mutex::new(Vec::new());
    role.until("2023-11 of every relay", || async {
        let open = open_sockets(&net, 4);
        {
            let mut most = most.lock().unwrap();
            if open.len() > most.len() {
                *most = open;
            }
        }
        let windows = written(&db).await;
        relays.iter().all(|(r, _)| {
            windows
                .get(&r.0)
                .is_some_and(|w| w.iter().any(|(f, t)| *f <= nov_14 && nov_14 < *t))
        })
    })
    .await;
    role.stop().await;
    let most = most.into_inner().unwrap();
    assert_eq!(most.len(), 5, "4 live places and a pool of 1: {most:?}");
    let rows: Vec<(u32, i64, i64)> = db
        .clickhouse()
        .query(
            "SELECT relay, toUnixTimestamp64Milli(started), toUnixTimestamp64Milli(ended) FROM sessions FINAL \
             WHERE method = 'req' ORDER BY started, ended",
        )
        .fetch_all()
        .await
        .unwrap();
    assert!(rows.len() >= 8, "{rows:?}");
    for pair in rows.windows(2) {
        assert!(pair[0].2 <= pair[1].1, "two at once: {pair:?}");
    }
}

// Property: a relay that is down, with no class and the lowest id, does not hold the only history socket until its new
// connections of the hour are over: its failed probe leaves the socket, and no probe goes while its live part is in
// backoff, so a relay that turns `active` later gets its probe and its history. Source of truth:
// docs/spec/collect.md#class (when a probe waits) and #backoff; the connections that the table of the process counts,
// the windows by SQL. Hostile: the relay refuses every connection. Restricted: a pool of one socket.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn down_relay_leaves_the_history_pool() {
    let db = TempDb::new().await;
    let net = replay(2, synthetic(20), ReplayClass::Paged).await;
    let relays = relays(&db, &net).await;
    let up = relays[1].0;
    net.kill(0).await;
    set_state(&db, up, "dormant").await;
    let wiring = Wiring {
        sockets: Sockets {
            live: 2,
            history: 1,
        },
        ..discovered(2)
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    // More steps than the relay has new connections in an hour: a probe at each step uses them all.
    let steps = Arc::clone(&role.steps);
    role.until("20 steps with the relay down", || async {
        steps.load(Ordering::SeqCst) >= 20
    })
    .await;
    assert!(!role.table.unconnected(&relays[0].1), "its hour is used up");
    set_state(&db, up, "active").await;
    role.until("the history of the relay that is up", || async {
        written(&db).await.contains_key(&up.0)
    })
    .await;
    role.stop().await;
}

// Property: work that waits for the new connections of the hour holds no history socket: a relay with none left, which
// can wait for the rest of the hour, leaves the only one to the next relay. Source of truth:
// docs/spec/collect.md#limits ("History sockets"), the windows by SQL. Race: both relays turn `active` in one step, the
// one that waits first. Restricted: a pool of one socket and no connection left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn spent_hour_holds_no_history_socket() {
    let db = TempDb::new().await;
    let net = replay(2, synthetic(20), ReplayClass::Paged).await;
    let relays = relays(&db, &net).await;
    for (relay, _) in &relays {
        set_state(&db, *relay, "dormant").await;
    }
    let wiring = Wiring {
        sockets: Sockets {
            live: 2,
            history: 1,
        },
        ..discovered(2)
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let (table, spent) = (role.table.clone(), relays[0].1.clone());
    // The census took the new connections of this hour, and of the next one if the test meets its start.
    let spend = || {
        let now = now_ms();
        let all = CONNECTIONS_PER_RELAY;
        table.others(&spent, now - now.rem_euclid(3_600_000), all, all);
    };
    spend();
    for (relay, _) in &relays {
        set_state(&db, *relay, "active").await;
    }
    role.until("the probe that waits for the hour", || async {
        spend();
        table.unconnected(&spent)
    })
    .await;
    role.until("the history of the other relay", || async {
        spend();
        written(&db).await.contains_key(&relays[1].0.0)
    })
    .await;
    assert!(table.unconnected(&spent), "it still waits");
    role.stop().await;
}

// Property: with fewer history sockets than relays, history opens at most 4 connections in an hour to each relay: a live
// socket that drops in minute 35 comes back, and history goes on. Source of truth: docs/spec/collect.md#limits (12 an
// hour, 6 of them of live, 2 of the census), the upgrades and the live subscriptions that the replay relays count, on
// the clock of the plan: step 1 is 00:00 UTC and 120 steps are an hour. That live is back in the same hour is
// `history_dial::live_comes_back_beside_history` of net, on a clock that waits for the sockets. Restricted: 6 relays with
// work at each step and 2 sockets.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn history_leaves_live_its_connections() {
    const SINCE: u64 = 1_577_836_800; // 2020-01-01
    const DROPS: usize = 3;
    let db = TempDb::new().await;
    let events = (SINCE..NOV_1)
        .step_by(10 * 86_400)
        .flat_map(|at| synthetic_at(3, at + 3_600))
        .collect();
    let net = replay(6, events, ReplayClass::Paged).await;
    let relays = relays(&db, &net).await;
    let wiring = Wiring {
        step_s: 30,
        plan_net: true,
        sockets: Sockets {
            live: 6,
            history: 2,
        },
        ..discovered(6)
    };
    let mut role = Role::start_with(&db, &relays, SINCE, wiring).await;
    let (steps, table) = (Arc::clone(&role.steps), role.table.clone());
    let tapped = Arc::clone(&role.tapped);
    // The part of the census in the first hour, as `collect::budget` tells it at each of its reads; the step that runs.
    let step = || {
        let hour_ms = i64::try_from(START_S * 1_000).unwrap();
        for (_, url) in &relays {
            table.others(url, hour_ms, 2, 10);
        }
        steps.load(Ordering::SeqCst)
    };
    let last = || tapped.lock().unwrap().opened.last().map_or(0, |(_, n)| *n);
    role.until("minute 35", || async { step() > 70 }).await;
    net.kill(DROPS).await;
    net.restart(DROPS).await.unwrap();
    role.until("live again, and a session after minute 50", || async {
        step() > 100 && net.live_subscriptions(DROPS) == 1 && last() > 100
    })
    .await;
    // A slow run ends in a later hour, whose census part nobody tells: history has 6 there.
    let later = usize::try_from(step().saturating_sub(1) / 120).unwrap();
    for i in 0..relays.len() {
        let upgrades = net.counters(i).upgrades.len();
        let live = if i == DROPS { 6 } else { 1 };
        assert!(upgrades <= live + 4 + 6 * later, "relay {i}: {upgrades}");
    }
    role.stop().await;
}

// Property: a relay that leaves the registry and comes back in the same run starts from the gap that its first actor
// left: its live `pos` is the end of the last live session, the first recovery asks from it − 120 s, and `pos` stays
// until that recovery gets its `EOSE`. Source of truth: docs/spec/collect.md#live ("Recovery after a gap", "A relay has
// one actor at a time"); the end of the live session and `cursor` by SQL, the `REQ` that the replay relay read.
// Hostile: at its return the relay answers no `REQ` with an `EOSE`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gap_of_a_relay_that_comes_back() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), ReplayClass::Paged).await;
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    let mut role = Role::start_with(&db, &relays, START_S, discovered(1)).await;
    role.until("the live session", || async {
        live_sessions(&db, relay).await.len() == 1 && net.live_subscriptions(0) == 1
    })
    .await;
    set_state(&db, relay, "dormant").await;
    role.until("the live session ended, with its gap", || async {
        live_pos(&db, relay).await.is_some()
    })
    .await;
    let rows = live_sessions(&db, relay).await;
    let [(status, _, ended)] = &rows[..] else {
        panic!("{rows:?}");
    };
    assert_eq!(status, "interrupted");
    let pos = live_pos(&db, relay).await;
    assert_eq!(pos, Some(*ended));
    assert_eq!(net.live_subscriptions(0), 0);

    net.set_hostile(0, Some(Hostile::NoEose)).unwrap();
    set_state(&db, relay, "active").await;
    let since = u64::try_from(ended / 1_000).unwrap() - 120;
    let asked = || {
        net.counters(0)
            .reqs
            .iter()
            .flat_map(|r| &r.filters)
            .filter(|f| f.since == Some(since))
            .count()
    };
    role.until("the recovery from the gap", || async { asked() == 1 })
        .await;
    role.steps_on().await;
    assert_eq!(live_pos(&db, relay).await, pos, "no answer clears no gap");
    // The recovery that got no answer ends with its socket; the next one asks the same gap.
    net.set_hostile(0, None).unwrap();
    net.kill(0).await;
    net.restart(0).await.unwrap();
    role.until("the gap answered", || async {
        live_pos(&db, relay).await.is_none()
    })
    .await;
    assert!(
        asked() >= 2,
        "every recovery asks from the start of the gap"
    );
    role.stop().await;
}

// Property: a relay has one actor at a time: one that leaves the registry and comes back at each read, while its
// sessions open, never has two live sessions at one time, and has one at the end. Source of truth:
// docs/spec/collect.md#live ("A relay has one actor at a time"); the live sessions by SQL. Race: the relay is `active`
// again before its actor has ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_actor_at_a_time() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), ReplayClass::Paged).await;
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    let mut role = Role::start_with(&db, &relays, START_S, discovered(1)).await;
    let actors = Arc::clone(&role.actors);
    let runs = || read_actors(&actors).contains_key(&relay);
    for round in 0..4 {
        role.until("the actor runs", || async { runs() }).await;
        if round == 3 {
            break;
        }
        set_state(&db, relay, "blocked").await;
        while runs() {
            tokio::task::yield_now().await;
        }
        set_state(&db, relay, "active").await;
    }
    role.until("the live subscription", || async {
        net.live_subscriptions(0) == 1
    })
    .await;
    role.stop().await;
    let rows = live_sessions(&db, relay).await;
    assert!(!rows.is_empty());
    for pair in rows.windows(2) {
        assert!(pair[0].2 <= pair[1].1, "two at once: {pair:?}");
    }
}
