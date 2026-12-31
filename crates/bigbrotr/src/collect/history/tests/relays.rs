//! Which relays collect reads and which of them hold a live socket (docs/spec/collect.md#relays), through the role: the
//! runner starts every actor from the registry, as with `relays = "discovered"`. The live subscriptions are those that
//! each replay relay counts; the sessions and the cursors are read with the SQL of this file.

use std::net::SocketAddr;
use std::sync::atomic::AtomicBool;

use bigbrotr_core::clock;
use bigbrotr_net::addr::OTHER_SOCKETS;
use bigbrotr_replay::fixtures;

use super::asks::write_class;
use super::neg::verdicts;
use super::*;
use crate::collect::flow::{Sample, Shares};
use crate::collect::share::Share;

/// `relays = "discovered"` with a live budget of `live` and the history floor.
pub(super) fn discovered(live: usize) -> Wiring {
    Wiring {
        follow: Sockets { live, history: 20 }.follow(),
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

// Property: a relay that refuses what live asks holds no live place: with places for two of three relays, the first of the
// seed list asks for a login, and the other two are live, also from the start of the next run, which sends it no live
// `REQ`. When it lets everybody read and its probe says so, it takes no place in use, and gets the first one that is
// free. Source of truth: docs/spec/collect.md#no-live and #relays, rules 1 and 2; the live subscriptions and the live
// `REQ`s that the replay relays count.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relay_that_refuses_live_gives_its_place() {
    use Socket::{Connected, Revisit};
    let db = TempDb::new().await;
    let net = replay(3, synthetic(20), ReplayClass::Paged).await;
    net.set_hostile(0, Some(Hostile::AuthRead)).unwrap();
    let relays = relays(&db, &net).await;
    let first = relays[0].0;
    let live = || [0, 1, 2].map(|i| net.live_subscriptions(i));
    let asked = || {
        let reqs = net.counters(0).reqs;
        reqs.iter().filter(|r| r.sub == "live").count()
    };
    let start = async || {
        let wiring = Wiring {
            seeds: relays.iter().map(|(_, url)| url.clone()).collect(),
            ..discovered(2)
        };
        Role::start_with(&db, &relays, NOV_1, wiring).await
    };
    let probe = async |sql: &str| {
        let id = i32::try_from(first.0).unwrap();
        db.postgres().query_opt(sql, &[&id]).await.unwrap()
    };
    let others = [Some(Revisit), Some(Connected), Some(Connected)];

    let mut role = start().await;
    role.until("the other two are live", || async { live() == [0, 1, 1] })
        .await;
    role.until("the first is probed", || async {
        let sql = "SELECT 1 FROM relay_status WHERE relay = $1 AND auth_required AND probed_at IS NOT NULL";
        probe(sql).await.is_some()
    })
    .await;
    role.steps_on().await;
    assert_eq!(sockets(&role, &relays), others);
    role.stop().await;
    let before = asked();

    let mut role = start().await;
    role.until("the other two are live again", || async {
        live() == [0, 1, 1]
    })
    .await;
    role.steps_on().await;
    assert_eq!(sockets(&role, &relays), others);
    assert_eq!(asked(), before, "a live REQ to a relay that refuses it");

    net.set_hostile(0, None).unwrap();
    probe("UPDATE relay_status SET probed_at = to_timestamp(0) WHERE relay = $1").await;
    let actors = Arc::clone(&role.actors);
    role.until("the probe takes the reason back", || async {
        let actors = read_actors(&actors);
        actors.get(&first).is_some_and(|a| {
            let s = a.status();
            s.no_live.is_none() && s.auth_required == Some(false)
        })
    })
    .await;
    role.steps_on().await;
    assert_eq!(sockets(&role, &relays), others);
    set_state(&db, relays[1].0, "dormant").await;
    role.until("the free place goes to it", || async {
        live() == [1, 0, 1]
    })
    .await;
    role.stop().await;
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
        follow: Sockets {
            live: 4,
            history: 1,
        }
        .follow(),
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

// Property: a relay that is down, with no class and the lowest id, does not hold the only history socket: its failed
// probe leaves the socket, and no probe goes while its live part is in backoff, so a relay that turns `active` later gets
// its probe and its history. Source of truth:
// docs/spec/collect.md#class (when a probe waits) and #backoff; the failed probes that the runner logged, the windows by
// SQL. Hostile: the relay refuses every connection. Restricted: a pool of one socket.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn down_relay_leaves_the_history_pool() {
    let db = TempDb::new().await;
    let net = replay(2, synthetic(20), ReplayClass::Paged).await;
    let relays = relays(&db, &net).await;
    let up = relays[1].0;
    net.kill(0).await;
    set_state(&db, up, "dormant").await;
    let wiring = Wiring {
        follow: Sockets {
            live: 2,
            history: 1,
        }
        .follow(),
        ..discovered(2)
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let steps = Arc::clone(&role.steps);
    role.until("20 steps with the relay down", || async {
        steps.load(Ordering::SeqCst) >= 20
    })
    .await;
    // At most those of the failure ladder (docs/spec/collect.md#backoff): with a step of 601 s, each of the first hour is
    // over at the next step, steps 1 to 6, then each takes 1 h less a fifth or more, so steps 12 and 17 have a dial too.
    let failed: Vec<(u64, u64)> = room::lines(&role, "relay not reached")
        .iter()
        .map(|(step, f)| (*step, f["failures"]))
        .collect();
    let dials = failed.iter().filter(|(step, _)| *step <= 20).count();
    assert!(dials <= 9, "{failed:?}");
    set_state(&db, up, "active").await;
    role.until("the history of the relay that is up", || async {
        written(&db).await.contains_key(&up.0)
    })
    .await;
    role.stop().await;
}

// Property: a request of a refetch that cannot go out now holds no place that another relay can use: 20 relays, each with
// a row and no new connection left, stop neither the body of one more relay nor the plan, and they get no work: no
// session opens on them. When their connections are back, their bodies come. Source of truth:
// docs/spec/collect.md#limits ("History sockets") and #refetch; the rows of `refetch` and the sessions by SQL, the
// requests by id that the replay relays count. Hostile: the relays with no connection left come first in every order.
// Race: the count of the other roles falls between two steps.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn spent_budgets_leave_the_refetch_to_the_others() {
    const SPENT: usize = 20;
    let db = TempDb::new().await;
    // Below the range of history: no walk brings them.
    let mut corpus = synthetic_at(SPENT + 1, NOV_1 - 86_400);
    let old = corpus.clone();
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
        follow: Sockets {
            live: SPENT + 1,
            history: OTHER_SOCKETS / 2,
        }
        .follow(),
        // A row that no relay is asked for goes after an hour of this clock.
        step_s: 1,
        ..discovered(SPENT + 1)
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let (table, actors) = (role.table.clone(), Arc::clone(&role.actors));
    let spend = || {
        for (_, url) in spent {
            // All are back in an hour: none is left now.
            table.told(url, clock::now_ms() + 3_600_000, 0);
        }
    };
    spend();
    for (relay, _) in &relays {
        set_state(&db, *relay, "active").await;
    }
    role.until("an actor of each relay", || async {
        spend();
        read_actors(&actors).len() == relays.len()
    })
    .await;
    for ((relay, _), e) in relays.iter().zip(&old) {
        refetch::ask(&db, *relay, std::slice::from_ref(e)).await;
    }
    role.until("the body and the history of the last relay", || async {
        spend();
        net.counters(SPENT).upgrades.len() > 1
            && refetch::refetch_rows(&db, last).await == 0
            && written(&db).await.contains_key(&last.0)
    })
    .await;
    for (i, (relay, _)) in spent.iter().enumerate() {
        assert_eq!(refetch::refetch_rows(&db, *relay).await, 1, "relay {i}");
        assert!(net.counters(i).upgrades.is_empty(), "relay {i}");
    }
    let opened: BTreeSet<RelayId> = {
        let t = role.tapped.lock().unwrap();
        t.opened.iter().map(|(r, _)| *r).collect()
    };
    assert_eq!(opened, BTreeSet::from([last]), "a session that only waits");
    role.until(
        "the bodies of the others, with their connections back",
        || async {
            for (_, url) in spent {
                table.told(url, 0, 0);
            }
            pg_count(&db, "SELECT count(*) FROM refetch WHERE $1 > 0", last).await == 0
        },
    )
    .await;
    role.stop().await;
}

// Property: with fewer history sockets than relays, history leaves each relay the 6 connections of its live part: a live
// socket that drops in minute 35 comes back, and history goes on. Source of truth: docs/spec/collect.md#limits (12 to a
// relay, one back each 5 min, and history opens while more than 6 are left), the upgrades and the live subscriptions
// that the replay relays count, on the clock of the plan: step 1 is 00:00 UTC and 120 steps are an hour. That live is
// back in the same hour is `history_dial::live_comes_back_beside_history` of net, on a clock that waits for the sockets.
// Restricted: 6 relays that refuse a range longer than a month, so that each has work at each step, and 2 sockets.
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
    let mut relays = Vec::new();
    for i in 0..6 {
        let port = front(net.addr(i), |text| {
            let number = |key| -> Option<u64> {
                let after = text.split_once(key)?.1;
                after.split([',', '}']).next()?.parse().ok()
            };
            let (since, until) = (number(r#""since":"#), number(r#""until":"#));
            match since.zip(until) {
                Some((since, until))
                    if text.starts_with(r#"["REQ""#) && until - since > 31 * 86_400 =>
                {
                    closed(text, "restricted: one month at most")
                }
                _ => Up::Pass(text.to_owned()),
            }
        })
        .await;
        let url = canonical(&format!("ws://r{i}.replay.test:{port}")).unwrap();
        let relay = db.store().relay_id(&url, "operator").await.unwrap();
        relays.push((relay, url));
    }
    let wiring = Wiring {
        step_s: 30,
        plan_net: true,
        follow: Sockets {
            live: 6,
            history: 2,
        }
        .follow(),
        ..discovered(6)
    };
    let mut role = Role::start_with(&db, &relays, SINCE, wiring).await;
    let steps = Arc::clone(&role.steps);
    let tapped = Arc::clone(&role.tapped);
    let step = || steps.load(Ordering::SeqCst);
    let last = || tapped.lock().unwrap().opened.last().map_or(0, |(_, n)| *n);
    role.until("minute 35", || async { step() > 70 }).await;
    net.kill(DROPS).await;
    net.restart(DROPS).await.unwrap();
    role.until("live again, and a session after minute 50", || async {
        step() > 100 && net.live_subscriptions(DROPS) == 1 && last() > 100
    })
    .await;
    let covered = &written(&db).await[&relays[DROPS].0.0];
    assert!(covered[0].0 > SINCE, "no month is left: {covered:?}");
    // Two steps a minute; a connection comes back each 5 min.
    let back = usize::try_from(step() / 10).unwrap() + 1;
    for i in 0..relays.len() {
        let upgrades = net.counters(i).upgrades.len();
        let live = if i == DROPS { 6 } else { 1 };
        assert!(upgrades <= live + 6 + back, "relay {i}: {upgrades}");
    }
    role.stop().await;
}

// Property: a relay that leaves the registry and comes back in the same run starts from the gap that its first actor
// left: its live `pos` is the end of the last live session, the first recovery asks from it − 120 s, and `pos` stays
// until that recovery gets its `EOSE`. Source of truth: docs/spec/collect.md#live ("Recovery after a gap", "A relay has
// one actor at a time"); the end of the live session and `cursor` by SQL, the `REQ` that the replay relay read.
// Hostile: at its return the relay answers no `REQ` with an `EOSE`. An earlier probe proved that it answers broad filters:
// it has no event, so no probe of this run could.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gap_of_a_relay_that_comes_back() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), ReplayClass::Paged).await;
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    write_class(&db, relay, Class::Paged).await;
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

// Property: a relay whose live end waits in the stage gets its next actor only once that end is read, so the events
// between the two are asked: the first recovery of the next actor asks from the end of the last live session − 120 s.
// Source of truth: docs/spec/collect.md#live ("Recovery after a gap"); the end of the live session by SQL, the `REQ`
// that the replay relay read. Race: the echo of the runner comes back on the channel of history while the live channel,
// with the end of the live session, is held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_live_end_comes_before_the_next_actor() {
    let db = TempDb::new().await;
    let net = replay(1, synthetic(1), ReplayClass::Paged).await;
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    let mut role = Role::start_with(&db, &relays, START_S, discovered(1)).await;
    role.until("the live session", || async {
        live_sessions(&db, relay).await.len() == 1 && net.live_subscriptions(0) == 1
    })
    .await;
    role.hold_live.send_replace(true);
    let tapped = Arc::clone(&role.tapped);
    set_state(&db, relay, "dormant").await;
    role.until("the echo behind the reports of history", || async {
        tapped.lock().unwrap().echoes == 1 && net.live_subscriptions(0) == 0
    })
    .await;
    set_state(&db, relay, "active").await;
    role.steps_on().await;
    role.hold_live.send_replace(false);

    role.until("the live session ended", || async {
        live_sessions(&db, relay).await[0].2 > 0
    })
    .await;
    let ended = live_sessions(&db, relay).await[0].2;
    let since = u64::try_from(ended / 1_000).unwrap() - 120;
    role.until("the recovery from the end of live", || async {
        net.counters(0)
            .reqs
            .iter()
            .flat_map(|r| &r.filters)
            .any(|f| f.since == Some(since))
    })
    .await;
    role.stop().await;
}

// Property: a relay has one actor at a time: one that leaves the registry and comes back at each read, while its
// sessions open, never has two live sessions at one time, and has one at the end. Source of truth:
// docs/spec/collect.md#live ("A relay has one actor at a time"); the live sessions by SQL. Race: the relay is `active`
// again before its actor has ended. The probe of an empty relay proves no live session, so an earlier one did.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_actor_at_a_time() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), ReplayClass::Paged).await;
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    write_class(&db, relay, Class::Paged).await;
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

// Property: a relay that sends stored events again gives nothing new, so its share is 0, where the one of a relay alone
// on its new events is 1. Source of truth:
// docs/spec/flow.md#seen-on-no-other; 1,000 events that a run before stored from a third relay, sent again by the first
// after the restart, when no map knows them, and 50 new ones of the second; the live subscriptions that the replay
// relays count.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stored_events_sent_again_have_no_share() {
    let db = TempDb::new().await;
    let net = replay(3, Vec::new(), ReplayClass::Paged).await;
    let relays = relays(&db, &net).await;
    let [again, alone] = [relays[0].0, relays[1].0];
    let now = u64::try_from(clock::now_ms() / 1_000).unwrap();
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
        [shares.of(clock::now_ms()), shares.week(clock::now_ms())]
            .map(|s| s.unwrap_or_default().get(&relay).copied().unwrap_or(0.0))
    };
    role.until("the shares", || async {
        (of(again), of(alone)) == ([0.0; 2], [1.0; 2])
    })
    .await;
    role.stop().await;
}

/// A set of host names that no limit per host or address holds for: the relays of a replay server share one address.
fn own_hosts(relays: &[(RelayId, RelayUrl)]) -> OwnHosts {
    OwnHosts::new(relays.iter().map(|(_, url)| url.host().to_owned()))
}

/// The share of collect of a file with room for `sockets`, and its parts at the sizes for `relays` relays.
fn share_for(sockets: u64, relays: u64) -> Share {
    let of = config::CollectShare {
        bytes: config::part_for(sockets),
        bandwidth: Some(5_000_000),
        connections: config::Connections::Auto,
    };
    let lists = bigbrotr_net::neg::ListRoom::of_rest(0);
    Share::new(
        of,
        of.split(Demand::of(relays)),
        (Pool::new(0, 0, 0), lists),
    )
}

// Property (#2955): the registry grows from 10 to 100 relays while collect runs, and with no restart each of the 100 is
// live, and history may use one connection for each: the share has room for 300. No live connection of the first ten ends
// for it, and every queue has the size that the new connections leave. Source of truth: the live subscriptions that the
// replay relays count, the live sessions by SQL, and the numbers of docs/spec/flow.md#permits by hand: 464 KiB for each
// of 180 more connections, of which an eighth goes from the live pool.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn registry_grows_while_collect_runs() {
    let db = TempDb::new().await;
    let net = replay(100, synthetic(5), ReplayClass::Paged).await;
    let relays = relays(&db, &net).await;
    for (relay, _) in &relays[10..] {
        set_state(&db, *relay, "dormant").await;
    }
    let share = share_for(300, 10);
    let at_first = share.sizes();
    let wiring = Wiring {
        follow: {
            let share = share.clone();
            Box::new(move |relays| share.follow(relays))
        },
        own_hosts: own_hosts(&relays),
        ..discovered(0)
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let live = |of: std::ops::Range<usize>| of.map(|i| net.live_subscriptions(i)).sum::<usize>();
    role.until("the first ten are live", || async { live(0..10) == 10 })
        .await;
    assert_eq!((live(10..100), share.sizes()), (0, at_first));
    for (relay, _) in &relays[10..] {
        set_state(&db, *relay, "active").await;
    }
    role.until("each of the hundred is live", || async {
        live(0..100) == 100
    })
    .await;
    // The row of an open session comes with an epoch.
    for (relay, _) in &relays[..10] {
        role.until("the row of its live session", || async {
            !live_sessions(&db, *relay).await.is_empty()
        })
        .await;
        let sessions = live_sessions(&db, *relay).await;
        assert!(
            matches!(&sessions[..], [(status, _, 0)] if status == "open"),
            "{sessions:?}"
        );
    }
    let now = share.sizes();
    assert_eq!((now.live_connections, now.history_connections), (100, 100));
    let less = at_first.live_pool_bytes - now.live_pool_bytes;
    assert!(less.abs_diff(180 * 464 * 1_024 / 8) <= 1, "{less}");
    assert_eq!(share.pool.size(PoolKind::Live), now.live_pool_bytes);
    assert_eq!(share.pool.size(PoolKind::History), 2 * now.live_pool_bytes);
    assert_eq!(share.wanted.credit().cap(), 2 * now.live_pool_bytes);
    assert_eq!(2 * share.cold_quota.get(), now.cold_quota_bytes);
    assert_eq!(
        share.lists.ids(),
        usize::try_from(now.live_pool_bytes / 40).unwrap()
    );
    role.stop().await;
}

// Property (#2955): a growth in the middle of the work, with a session open on each connection of a pool that gets
// smaller. No session is cut, no live place is taken back, and live gets the places that the pool leaves only as the
// sessions end: at no step are more connections in use than the share holds. Source of truth:
// docs/spec/flow.md#sizes-follow; a share of 6 connections by hand, one of them kept for history. The sessions wait for
// the answer of their check, which this test gives.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_smaller_pool_waits_for_its_sessions() {
    const MOST: u64 = 6;
    let db = TempDb::new().await;
    let net = replay(5, synthetic(5), ReplayClass::Paged).await;
    let relays = relays(&db, &net).await;
    for (relay, _) in &relays {
        asks::write_class(&db, *relay, Class::Paged).await;
    }
    for (relay, _) in &relays[3..] {
        set_state(&db, *relay, "dormant").await;
    }
    let first = &relays[..3];
    let (mut runner, mut reports) =
        asks::runner_over(&db, first, Some(OCT_1), Guard::default(), None).await;
    runner.setup.listed = None;
    runner.setup.clock = Arc::new(|| UNIX_EPOCH + Duration::from_secs(START_S));
    runner.parts.credit.set(CREDIT);
    let share = share_for(100, 1);
    runner.parts.follow = Box::new(move |relays| {
        let live = relays.live.min(MOST - 1).max(relays.live_held);
        config::Collect {
            live,
            history_pool: relays.history.min(MOST - live),
            most: MOST,
            ..share.follow(relays)
        }
    });
    runner.step().await;
    let table = runner.parts.table.clone();
    let mut checks = BTreeMap::new();
    while checks.len() < 3 {
        if let Report::Checkpoint { session, .. } = asks::next_report(&mut reports).await {
            checks.insert(runner.runs[&session].relay, session);
        }
    }
    assert_eq!((runner.placed.live.len(), table.history_sockets()), (3, 3));

    for (relay, _) in &relays[3..] {
        set_state(&db, *relay, "active").await;
    }
    for ended in 0..3 {
        runner.step().await;
        let running: BTreeSet<RelayId> = runner.runs.values().map(|r| r.relay).collect();
        assert_eq!(
            running,
            checks.keys().copied().collect(),
            "no session is cut"
        );
        let live = runner.placed.live.clone();
        assert_eq!(live.len(), [3, 4, 5][ended], "{ended} sessions ended");
        assert!(first.iter().all(|(r, _)| live.contains(r)));
        assert!(u64::try_from(live.len() + table.history_sockets()).unwrap() <= MOST);
        let left = runner.placed.revisit.values();
        assert!(left.clone().all(|r| *r == relays::Reason::LiveBudget));

        let (relay, of) = checks.pop_first().unwrap();
        let answer = || read_actors(&runner.parts.actors)[&relay].check(of, Vec::new());
        answer();
        let end = loop {
            match asks::next_report(&mut reports).await {
                Report::Checkpoint { session, .. } if session == of => answer(),
                Report::SessionEnd(e) if e.session == of => break Box::new(e),
                _ => {}
            }
        };
        assert_eq!(end.status, Status::Ok);
        let unserved = false;
        runner.toward(Toward::End { end, unserved }).await;
        // The connection of a pool that is too large closes as its work ends; the last one stays in it.
        while table.history_sockets() > (2 - ended).max(1) {
            tokio::task::yield_now().await;
        }
    }
}

// Property: the first live session of a relay asks the time since the walks of its history stopped: when the relay gets a live
// place in the run that met it, when collect starts again in between, and when a kill comes after the row of that session and
// before the answer of its recovery. Source of truth: the requests that the relay got; the top of the last walk and the start
// of the live session, read with SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_live_session_goes_on_where_the_walks_stopped() {
    for (restarts, killed) in [(false, false), (true, false), (false, true)] {
        let db = TempDb::new().await;
        let net = replay(2, synthetic(20), ReplayClass::Paged).await;
        // The second relay answers no recovery while it is mute.
        let mute = Arc::new(AtomicBool::new(killed));
        let is_mute = Arc::clone(&mute);
        let port = front(net.addr(1), move |text| {
            match text.starts_with(r#"["REQ","gap"#) && is_mute.load(Ordering::SeqCst) {
                true => Up::Later(Vec::new()),
                false => Up::Pass(text.to_owned()),
            }
        })
        .await;
        let mut relays = Vec::new();
        for port in [net.addr(0).port(), port] {
            let url = canonical(&format!("ws://r{port}.replay.test:{port}")).unwrap();
            relays.push((db.store().relay_id(&url, "operator").await.unwrap(), url));
        }
        let [a, out] = [0, 1].map(|i: usize| relays[i].0);
        let wiring = |first_step| Wiring {
            seeds: [0, 1].map(|i: usize| relays[i].1.clone()).to_vec(),
            plan_net: true,
            first_step,
            ..discovered(1)
        };
        let mut role = Role::start_with(&db, &relays, NOV_1, wiring(0)).await;
        role.until("history of the relay with no live place", || async {
            written(&db).await.contains_key(&out.0) && net.live_subscriptions(0) == 1
        })
        .await;
        role.steps_on().await;
        role.steps_on().await;
        assert!(live_sessions(&db, out).await.is_empty());
        if restarts {
            let first_step = role.steps();
            role.stop().await;
            set_state(&db, a, "dormant").await;
            role = Role::start_with(&db, &relays, NOV_1, wiring(first_step)).await;
        } else {
            set_state(&db, a, "dormant").await;
        }
        role.until("its first live session", || async {
            !live_sessions(&db, out).await.is_empty()
        })
        .await;
        if killed {
            let first_step = role.steps();
            role.kill().await;
            mute.store(false, Ordering::SeqCst);
            role = Role::start_with(&db, &relays, NOV_1, wiring(first_step)).await;
            role.until("its next live session", || async {
                live_sessions(&db, out).await.len() > 1
            })
            .await;
        }
        for _ in 0..3 {
            role.steps_on().await;
        }
        role.stop().await;
        let live = u64::try_from(live_sessions(&db, out).await[0].1).unwrap() / 1_000;
        let walks = &written(&db).await[&out.0];
        let top = walks
            .iter()
            .map(|w| w.1)
            .filter(|t| *t < live)
            .max()
            .unwrap();
        let counters = net.counters(1);
        let asked = counters.reqs.iter().flat_map(|r| &r.filters).any(|f| {
            f.limit != Some(0)
                && f.since.is_some_and(|s| s <= top)
                && f.until.is_none_or(|u| u >= live)
        });
        assert!(
            asked,
            "restarts {restarts}, killed {killed}: walks up to {top}, live from {live}"
        );
    }
}

// Property: a relay with no event waits for hours, and no live row covers a
// second of it. Its first event, of 2 h before the plan's first instant, is stored once, and one live session starts with
// it and counts it. The time before that session has no hole: a relay with NIP-77 is asked by its hourly windows, any other
// one from the probe that finds the event on, down to `since`. Source of truth: docs/spec/collect.md#live-proof; the
// windows of the closed sessions of history, by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_event_of_an_empty_relay() {
    for class in [ReplayClass::Paged, ReplayClass::Nip77(Nip77::default())] {
        let db = TempDb::new().await;
        let net = bigbrotr_replay::Server::spawn(Config {
            corpus: Vec::new(),
            relays: 1,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: vec![class],
            served_log: None,
        })
        .await
        .unwrap();
        let relays = relays(&db, &net).await;
        let relay = relays[0].0;
        // A window with no claim waits for a probe that is later than its session: both on one clock.
        let wiring = Wiring {
            plan_net: true,
            ..discovered(1)
        };
        let mut role = Role::start_with(&db, &relays, DEC_1, wiring).await;
        let steps = Arc::clone(&role.steps);
        role.until("the probe", || async {
            matches!(probe_row(&db, relay).await, Some((Some(_), Some(_))))
        })
        .await;
        let first = steps.load(Ordering::SeqCst);
        role.until("four hours with no event", || async {
            steps.load(Ordering::SeqCst) > first + 4 * 3_600 / STEP_S
        })
        .await;
        assert_eq!(live_sessions(&db, relay).await, []);
        assert_eq!(net.live_subscriptions(0), 1);

        net.publish(0, synthetic_at(1, START_S - 7_200).remove(0));
        let proof = START_S + (steps.load(Ordering::SeqCst) + 1) * STEP_S;
        role.until("history over the time before the proof", || async {
            let of = written(&db).await;
            of.get(&relay.0).is_some_and(|w| holds(w, DEC_1, proof))
        })
        .await;
        role.stop().await;
        let rows: Vec<(String, u64)> = db
            .clickhouse()
            .query("SELECT toString(status), found FROM sessions FINAL WHERE method = 'live'")
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(rows, [("ok".to_owned(), 1)]);
        let stored: u64 = db
            .clickhouse()
            .query("SELECT count() FROM events")
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(stored, 1);
    }
}
