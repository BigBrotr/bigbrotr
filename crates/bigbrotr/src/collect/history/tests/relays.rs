//! Which relays collect reads and which of them hold a live socket (docs/spec/collect.md#relays), through the role: the
//! runner starts every actor from the registry, as with `relays = "discovered"`. The live subscriptions are those that
//! each replay relay counts; the sessions and the cursors are read with the SQL of this file.

use std::net::SocketAddr;

use bigbrotr_net::addr::{CONNECTIONS_PER_RELAY, OTHER_SOCKETS, Reach};
use bigbrotr_replay::fixtures;

use super::neg::verdicts;
use super::*;
use crate::collect::flow::{Sample, Shares, Steer};
use crate::collect::governor::Live;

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
            "SELECT pos FROM cursor WHERE relay = $1",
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

// Property: 33 relays at one address, each on a host of the user, are all live, and they take none of the 32 places of
// the address: a relay of another host that comes to it is live too. Source of truth: docs/spec/collect.md#own-hosts;
// the live subscriptions that the replay relays count.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn own_hosts_are_all_live() {
    let db = TempDb::new().await;
    let net = replay(34, Vec::new(), ReplayClass::Paged).await;
    let relays = relays(&db, &net).await;
    let other = relays[33].0;
    set_state(&db, other, "dormant").await;
    let own = relays[..33].iter().map(|(_, url)| url.host().to_owned());
    let wiring = Wiring {
        own_hosts: OwnHosts::new(own),
        ..discovered(1_000)
    };
    let mut role = Role::start_with(&db, &relays, START_S, wiring).await;
    let live = || (0..34).filter(|&i| net.live_subscriptions(i) == 1).count();
    role.until("33 live relays", || async { live() == 33 })
        .await;
    set_state(&db, other, "active").await;
    role.until("the relay of another host too", || async { live() == 34 })
        .await;
    role.stop().await;
}

/// The open connections of the relays of `net`, as the kernel lists them: their ends at the relay, each with its peer.
/// The whole address counts: a relay of another test can have the same port on another loopback address. The kernel
/// gives its table in parts, so one listing can hold a socket that closed before the next one of it opened: only a
/// connection that two listings in a row both have was open between them, with every other such one.
fn open_sockets(net: &bigbrotr_replay::Handle, relays: usize) -> BTreeSet<String> {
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
    let (before, most) = (Mutex::new(BTreeSet::new()), Mutex::new(BTreeSet::new()));
    role.until("2023-11 of every relay", || async {
        let listed = open_sockets(&net, 4);
        {
            let before = std::mem::replace(&mut *before.lock().unwrap(), listed.clone());
            let open: BTreeSet<String> = listed.intersection(&before).cloned().collect();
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
    let reach = role.table.reach(&relays[0].1);
    assert!(matches!(reach, Reach::Dial(_)), "its hour is used up");
    set_state(&db, up, "active").await;
    role.until("the history of the relay that is up", || async {
        written(&db).await.contains_key(&up.0)
    })
    .await;
    role.stop().await;
}

// Property: a body request that cannot go out in this hour holds no place that another relay can use: more relays than the
// fetch has connections, each with a `wanted` row and no new connection of the hour left, stop neither the body of one
// more relay nor the plan, and they get no work: no session opens on them. When their hour has room again, their bodies
// come. Source of truth: docs/spec/collect.md#limits ("History sockets") and #nip77 (the bodies of other relays do not
// wait); the rows of `wanted` and the sessions by SQL, the requests by id that the replay relays count. Hostile: the
// relays with no connection left come first in every order (id, bytes served). Race: the count of the other roles falls
// in the middle of the hour.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn spent_hours_leave_the_fetch_to_the_others() {
    const SPENT: usize = FETCH_SLOTS + 4;
    let db = TempDb::new().await;
    // Below the range of history: no walk brings them.
    let mut corpus = synthetic_at(SPENT + 1, NOV_1 - 86_400);
    let ids: Vec<EventId> = corpus.iter().map(|e| e.id).collect();
    corpus.extend(synthetic(5));
    let net = replay(SPENT + 1, corpus, ReplayClass::Paged).await;
    let relays = relays(&db, &net).await;
    for (relay, _) in &relays {
        set_state(&db, *relay, "dormant").await;
    }
    let (last, spent) = (relays[SPENT].0, &relays[..SPENT]);
    // Of a class, so the plan has sessions for them.
    for (relay, _) in spent {
        asks::write_class(&db, *relay, Class::Paged).await;
    }
    let wiring = Wiring {
        // The relays share one address: the pool, not the cap of the address, makes the idle sockets close.
        sockets: Sockets {
            live: SPENT + 1,
            history: OTHER_SOCKETS / 2,
        },
        one_hour: true,
        ..discovered(SPENT + 1)
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let (table, actors) = (role.table.clone(), Arc::clone(&role.actors));
    let tell = |conns: usize| {
        for (_, url) in spent {
            table.others(url, i64::try_from(START_S * 1_000).unwrap(), conns, conns);
        }
    };
    tell(CONNECTIONS_PER_RELAY);
    for (relay, _) in &relays {
        set_state(&db, *relay, "active").await;
    }
    // The rows come after the actors: the sweep deletes those of a relay that collect does not read.
    role.until("an actor of each relay", || async {
        tell(CONNECTIONS_PER_RELAY);
        read_actors(&actors).len() == relays.len()
    })
    .await;
    for ((relay, _), id) in relays.iter().zip(&ids) {
        let id = std::slice::from_ref(id);
        db.store()
            .want(*relay, SystemTime::now(), id)
            .await
            .unwrap();
    }
    role.until("the body and the history of the last relay", || async {
        tell(CONNECTIONS_PER_RELAY);
        net.counters(SPENT).upgrades.len() > 1
            && neg::wanted_rows(&db, last).await == 0
            && written(&db).await.contains_key(&last.0)
    })
    .await;
    for (i, (relay, _)) in spent.iter().enumerate() {
        assert_eq!(neg::wanted_rows(&db, *relay).await, 1, "relay {i}");
        assert!(net.counters(i).upgrades.is_empty(), "relay {i}");
    }
    let opened: BTreeSet<RelayId> = {
        let t = role.tapped.lock().unwrap();
        t.opened.iter().map(|(r, _)| *r).collect()
    };
    assert_eq!(opened, BTreeSet::from([last]), "a session that only waits");
    role.until(
        "the bodies of the others, with room in their hour",
        || async {
            tell(0);
            all_wanted(&db).await == 0
        },
    )
    .await;
    role.stop().await;
}

// Property: a body request that waits behind a session of its own relay holds none of the 16 connections of the fetch and
// none of the 16 turns of the sweep, and its rows no page: while 16 of them wait, the bodies of the NEG session of one
// more relay come and those of its rows that only the sweep asks, and none of the 16 sessions has ended then. Source of
// truth: docs/spec/collect.md#history-reach; the rows of `wanted`, the sightings and the sessions by SQL. Hostile: 16
// relays that write one event in about 5 s, in walks that would take a quarter of an hour, one of them with more rows
// than a page.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requests_behind_a_walk_leave_the_fetch() {
    let db = TempDb::new().await;
    let bodies = synthetic_at(20, NOV_1 + 20 * 86_400);
    // Below the range of history: no session wants it.
    let old = synthetic_at(1, NOV_1 - 10 * 86_400).remove(0);
    let slow = Hostile::Slow { bytes_per_s: 100 };
    let (mut nets, mut relays) = (Vec::new(), Vec::new());
    for i in 0..=FETCH_SLOTS {
        let last = i == FETCH_SLOTS;
        let config = Config {
            corpus: match last {
                true => bodies.iter().chain([&old]).cloned().collect(),
                false => synthetic(200),
            },
            relays: usize::from(last),
            rate: Rate::off(),
            hostile: if last { Vec::new() } else { vec![slow.clone()] },
            classes: vec![match last {
                true => ReplayClass::Nip77(Nip77::default()),
                false => ReplayClass::Paged,
            }],
            served_log: None,
        };
        let net = bigbrotr_replay::Server::spawn_on(own_address(i), config)
            .await
            .unwrap();
        let url = canonical(&format!("ws://r{i}{OWN_ADDRESS}:{}", net.addr(0).port())).unwrap();
        let relay = db.store().relay_id(&url, "operator").await.unwrap();
        let class = if last { Class::Nip77 } else { Class::Paged };
        asks::write_class(&db, relay, class).await;
        nets.push(net);
        relays.push((relay, url));
    }
    let (last, slow) = (relays[FETCH_SLOTS].0, &relays[..FETCH_SLOTS]);
    set_state(&db, last, "dormant").await;
    let wiring = Wiring {
        sockets: Sockets {
            live: relays.len(),
            // Half of the pool has a turn of the sweep for each of the 16.
            history: 2 * FETCH_SLOTS + 1,
        },
        ..discovered(relays.len())
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    // The open walks of 2023-11, the month of the events.
    let walks = || async {
        db.clickhouse()
            .query(
                "SELECT uniqExact(relay) FROM sessions FINAL WHERE method = 'req' AND status = 'open' \
                 AND JSONExtractUInt(filter, 'since') = ?",
            )
            .bind(NOV_1)
            .fetch_one::<u64>()
            .await
            .unwrap()
    };
    let all = u64::try_from(FETCH_SLOTS).unwrap();
    role.until("the walks of the slow relays", || async {
        walks().await == all
    })
    .await;
    let below = synthetic_at(FETCH_SLOTS, NOV_1 - 86_400);
    for ((relay, _), e) in slow.iter().zip(&below) {
        db.store()
            .want(*relay, SystemTime::now(), &[e.id])
            .await
            .unwrap();
    }
    neg::want_made_up(&db, slow[0].0, 9_000).await;
    // The sweep reads the rows in a step, and the requests wait behind the sessions.
    role.steps_on().await;
    set_state(&db, last, "active").await;
    let mut want = hex_ids(&bodies);
    role.until("the bodies of the last relay", || async {
        sighted(&db, last).await == want
    })
    .await;
    db.store()
        .want(last, SystemTime::now(), &[old.id])
        .await
        .unwrap();
    want.insert(hex::encode(old.id.0));
    role.until("the body that only the sweep asks", || async {
        sighted(&db, last).await == want
    })
    .await;
    assert_eq!(walks().await, all, "a walk ended");
    let waiting = i64::try_from(FETCH_SLOTS).unwrap() + 9_000;
    // The last row of the last relay goes after its sighting comes, so it can still be there.
    let rows = "SELECT count(*) FROM wanted WHERE relay <> $1";
    assert_eq!(pg_count(&db, rows, last).await, waiting);
    role.stop().await;
}

// Property: a history socket serves the bodies of its relay before the socket of another relay takes its place: more
// relays than history sockets, each with `wanted` rows for several requests, take one connection each for all of them,
// beside those of live and of the probe. Source of truth: docs/spec/collect.md#sweep (the relays that a pass serves); the
// upgrades and the requests by id that the replay relays count, `wanted` by SQL. Restricted: 6 relays on 2 sockets; the
// rows of all relays are mixed in the order of the table.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_open_socket_serves_its_bodies() {
    const RELAYS: usize = 6;
    const EACH: usize = 2_000;
    let db = TempDb::new().await;
    let corpus = synthetic(RELAYS * EACH);
    let ids: Vec<EventId> = corpus.iter().map(|e| e.id).collect();
    let net = replay(RELAYS, corpus, ReplayClass::Paged).await;
    let relays = relays(&db, &net).await;
    for ((relay, _), ids) in relays.iter().zip(ids.chunks(EACH)) {
        db.store()
            .want(*relay, SystemTime::now(), ids)
            .await
            .unwrap();
    }
    let wiring = Wiring {
        sockets: Sockets {
            live: RELAYS,
            history: 2,
        },
        ..discovered(RELAYS)
    };
    // `since` is after the clock of the plan: the relays have no history to ask.
    let mut role = Role::start_with(&db, &relays, NOV_1 + 200 * 86_400, wiring).await;
    role.until("every body", || async { all_wanted(&db).await == 0 })
        .await;
    role.stop().await;
    for i in 0..RELAYS {
        let upgrades = net.counters(i).upgrades.len();
        let requests = asked_by_id(&net, i).len();
        assert!(
            requests >= EACH / fetch::IDS_PER_REQUEST,
            "relay {i}: {requests}"
        );
        assert!(
            upgrades <= 3,
            "relay {i}: {upgrades} upgrades, {requests} requests"
        );
    }
}

/// Every `wanted` row.
async fn all_wanted(db: &TempDb) -> i64 {
    let rows = "SELECT count(*) FROM wanted WHERE relay >= $1";
    pg_count(db, rows, RelayId(0)).await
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

// Property: a relay that sends stored events again gives nothing new, so its share is 0 and its live subscription stays
// open past the history guard, where the one of a relay alone on its new events closes. Source of truth:
// docs/spec/flow.md#seen-on-no-other; 1,000 events that a run before stored from a third relay, sent again by the first
// after the restart, when no map knows them, and 50 new ones of the second; the live subscriptions that the replay
// relays count.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stored_events_sent_again_keep_live_open() {
    let db = TempDb::new().await;
    let net = replay(3, Vec::new(), ReplayClass::Paged).await;
    let relays = relays(&db, &net).await;
    let [again, alone] = [relays[0].0, relays[1].0];
    let now = u64::try_from(now_ms() / 1_000).unwrap();
    let since = now + 86_400;
    // A live subscription takes events of now: 21 times 50, each time from another second.
    let mut stored: Vec<Event> = (0..21).flat_map(|k| synthetic_at(50, now + k)).collect();
    let new = stored.split_off(1_000);

    let mut before = Role::start(&db, &relays[2..], since).await;
    let live = |i| net.live_subscriptions(i) == 1;
    before
        .until("the live of the run before", || async { live(2) })
        .await;
    stored.iter().for_each(|e| net.publish(2, e.clone()));
    let admitted = before.verdicts.clone();
    before
        .until("the 1,000 events stored", || async {
            verdicts(&admitted, "new") == 1_000
        })
        .await;
    before.stop().await;

    let every = Sample { every: 1, floor: 1 };
    let wiring = Wiring {
        shares: Shares::new(every, every),
        ..Wiring::default()
    };
    let shares = wiring.shares.clone();
    let mut role = Role::start_with(&db, &relays[..2], since, wiring).await;
    role.until("both live", || async { live(0) && live(1) })
        .await;
    stored.iter().for_each(|e| net.publish(0, e.clone()));
    new.iter().for_each(|e| net.publish(1, e.clone()));
    let admitted = role.verdicts.clone();
    role.until("every verdict", || async {
        (verdicts(&admitted, "known"), verdicts(&admitted, "new")) == (1_000, 50)
    })
    .await;
    let of = |relay| {
        [shares.of(now_ms()), shares.week(now_ms())]
            .map(|s| s.unwrap_or_default().get(&relay).copied().unwrap_or(0.0))
    };
    role.until("the shares", || async {
        (of(again), of(alone)) == ([0.0; 2], [1.0; 2])
    })
    .await;

    let mut steer = Steer::new(
        role.pool.credit(),
        Pool::new(0, 1, 0).credit(),
        watch::channel(governor::State::START.neg).0,
        Arc::clone(&role.actors),
        shares,
        u64::MAX,
    );
    steer.live(Live::NoOtherClosed, now_ms());
    role.until(
        "the live of the relay alone on its events closed",
        || async { !live(1) },
    )
    .await;
    assert!(live(0));
    role.stop().await;
}
