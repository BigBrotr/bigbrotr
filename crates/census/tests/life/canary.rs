use std::collections::BTreeSet;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use bigbrotr_census::canary::{Canary, FIRST_SEEDS, POOL, PROBE};
use bigbrotr_census::cycle::{EVIDENCE_WAIT_MS, SLICE_MS};
use bigbrotr_census::installation::Installation;
use bigbrotr_census::validate::Outcome;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_replay::{Handle, Hostile, Over, Refusal, Server};
use bigbrotr_store::writer::CheckRow;
use tokio::net::{TcpSocket, TcpStream};
use tokio::task::{JoinHandle, JoinSet};

use crate::cycle::{replay, rounds, url};
use crate::world::*;

/// The upgrade requests that each relay of `net` got so far.
fn upgrades(net: &Handle, relays: usize) -> Vec<usize> {
    (0..relays)
        .map(|i| net.counters(i).upgrades.len())
        .collect()
}

/// The relays of `net` that got a connection since `before`.
fn dialled(net: &Handle, before: &[usize]) -> BTreeSet<usize> {
    upgrades(net, before.len())
        .into_iter()
        .zip(before)
        .enumerate()
        .filter(|(_, (now, before))| now > before)
        .map(|(i, _)| i)
        .collect()
}

/// Runs three rounds in a row with no check of a relay, and returns the relays of `nets` that the three probes dialled.
async fn probed(w: &mut World, nets: [(&Handle, usize); 2]) -> [BTreeSet<usize>; 2] {
    let before = nets.map(|(net, n)| upgrades(net, n));
    for _ in 0..3 {
        let end = w.clock.deadline().borrow().unwrap();
        w.judge(end).await;
    }
    [
        dialled(nets[0].0, &before[0]),
        dialled(nets[1].0, &before[1]),
    ]
}

// Property: until 7 days of rounds exist, three probes in a row ask 9 lines of the seed list. After them they
// ask the 9 relays on 9 hosts with the largest share of answered checks of the census: not one that only the sockets of collect
// answered for (it limits each fresh connection), not the second relay of a host, and not the relays that answered less.
// Source of truth: docs/spec/census.md#canary ("Canary relays"); the connections that the replay relays counted, in
// rounds with no check.
#[tokio::test]
async fn pool_from_fresh_answers() {
    let mut w = World::new().await;
    let seed_net = Server::spawn(replay(POOL + 2, Vec::new())).await.unwrap();
    let seeds: Vec<RelayUrl> = (0..POOL + 2)
        .map(|i| {
            let host = format!("seed{i}.test");
            w.hosts.set(&host, vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
            canonical(&url(&seed_net, i, &host)).unwrap()
        })
        .collect();
    let hosts = w.hosts.clone();
    w.canary = Some(Canary::new(
        &[],
        &seeds,
        Box::new(move || Ok(hosts.clone())),
    ));
    // 0 to 8 answer each check. 9 is on the host of 0 and answers each one too. 10 and 11 miss some. 12 answers only on
    // the socket of collect.
    let limits = Hostile::LimitConn {
        per_address: 1,
        over: Over::Http503,
    };
    let net = Server::spawn(replay(12, vec![limits])).await.unwrap();
    let mut relays = Vec::new();
    for i in 0..13 {
        let host = if i == 9 { 0 } else { i };
        let r = w
            .relay(&url(&net, i, &format!("r{host}.test")), 0, T0 - MIN)
            .await;
        relays.push(r);
    }
    let socket = relays[12].clone();
    let rows = w.collect.connect(&socket, T0 + 1_000).await;
    w.collect.write(rows, T0 + 1_000).await;
    w.socket(&socket, "connected").await;
    w.start().await;

    let nets = [(&seed_net, POOL + 2), (&net, 13)];
    let mut from = T0;
    for k in 1..=14 {
        for i in [10, 11] {
            if k == 3 {
                net.kill(i).await;
            } else if k == 6 {
                net.restart(i).await.unwrap();
            }
        }
        w.deliveries(&[&socket], from).await;
        if k == 13 {
            // The last rounds before the seventh day ends: 15 min in slices with no check.
            w.judge(from + SLICE_MS).await;
            let [seeds, relays] = probed(&mut w, nets).await;
            assert_eq!((seeds.len(), relays.len()), (POOL, 0));
        }
        from = T0 + k * 12 * HOUR;
        w.judge(from).await;
    }
    w.judge(from + SLICE_MS).await;
    assert_eq!(
        probed(&mut w, nets).await,
        [BTreeSet::new(), (0..POOL).collect()]
    );
    w.stop().await;
    assert!(rounds(&w).await.iter().all(|r| r.2 == "ok"));
}

/// The time from the first boundary to the probe there, and the seeds of 50, each on a host of its own, that the first
/// three probes of a new installation `of` asked.
async fn first_probes(of: Installation) -> (i64, BTreeSet<usize>) {
    let mut w = World::new().await;
    let net = Server::spawn(replay(FIRST_SEEDS, Vec::new()))
        .await
        .unwrap();
    let seeds: Vec<RelayUrl> = (0..FIRST_SEEDS)
        .map(|i| {
            let host = format!("seed{i}.test");
            w.hosts.set(&host, vec![V4]);
            canonical(&url(&net, i, &host)).unwrap()
        })
        .collect();
    let hosts = w.hosts.clone();
    w.canary = Some(Canary::new(
        &[],
        &seeds,
        Box::new(move || Ok(hosts.clone())),
    ));
    w.of = of;
    w.begin().await;
    let mut asked = w.clock.deadline();
    // With no relay to check, the census waits for the probe from the start of a round on.
    let probe = *asked.wait_for(Option::is_some).await.unwrap();
    let delay = probe.unwrap() - (T0 + SLICE_MS);
    for k in 1..=3 {
        let (end, before) = (T0 + SLICE_MS * i64::try_from(k).unwrap(), (k - 1) * PROBE);
        w.opened(end + delay).await;
        w.clock.set(end + delay - 1);
        let asked: usize = upgrades(&net, FIRST_SEEDS).iter().sum();
        assert_eq!(asked, before, "before the probe of round {k}");
        w.clock.set(end + delay);
        w.opened(end + EVIDENCE_WAIT_MS).await;
        let asked: usize = upgrades(&net, FIRST_SEEDS).iter().sum();
        assert_eq!(asked, before + PROBE, "after the probe of round {k}");
        w.clock.set(end + EVIDENCE_WAIT_MS);
    }
    w.opened(T0 + 4 * SLICE_MS + delay).await;
    w.stop().await;
    assert_eq!(
        rounds(&w)
            .await
            .iter()
            .map(|r| r.2.as_str())
            .collect::<Vec<_>>(),
        ["ok"; 3]
    );
    (delay, dialled(&net, &[0; FIRST_SEEDS]))
}

// Property: with no rounds yet, two installations with one seed list choose different pools of 9 among its first 50
// lines, and their probes start at different times, each at the boundary plus the delay of its value, at most 20 s:
// no canary relay is asked before. Source of truth: docs/spec/census.md#canary ("chosen by the installation value"; the
// probe "0 to 20 s after"); the connections that the replay relays counted at each time of the clock. The choice among
// lines that share a host: `canary::tests::first_pools`.
#[tokio::test]
async fn pool_takes_installation() {
    let [a, b] = [1, 2].map(Installation::new);
    let (delay_a, pool_a) = Box::pin(first_probes(a)).await;
    let (delay_b, pool_b) = Box::pin(first_probes(b)).await;
    assert_eq!((pool_a.len(), pool_b.len()), (POOL, POOL));
    assert_ne!(pool_a, pool_b);
    assert_eq!((delay_a, delay_b), (a.probe_delay_ms(), b.probe_delay_ms()));
    assert!((1..=20_000).contains(&delay_a) && (1..=20_000).contains(&delay_b));
    assert_ne!(delay_a, delay_b);
}

// Property: `[census] canary` is the pool, whatever the seed list says. Source of truth: docs/spec/census.md#canary
// ("sets the pool by hand"); the connections that the replay relays counted.
#[tokio::test]
async fn pool_by_hand() {
    let mut w = World::new().await;
    let seed_net = Server::spawn(replay(POOL, Vec::new())).await.unwrap();
    let seeds: Vec<RelayUrl> = (0..POOL)
        .map(|i| canonical(&url(&seed_net, i, &format!("seed{i}.test"))).unwrap())
        .collect();
    let canaries = w.canaries.clone();
    w.canary = Some(Canary::new(
        &canaries.urls[..3],
        &seeds,
        Box::new(move || Ok(Hosts::of(canaries.hosts.clone()))),
    ));
    w.start().await;
    let byhand = w.canaries.net.clone();
    let [seeded, listed] = probed(&mut w, [(&seed_net, POOL), (&byhand, POOL)]).await;
    w.stop().await;
    assert_eq!(seeded, BTreeSet::new());
    assert_eq!(listed, (0..3).collect());
}

/// A world whose `[census] canary` is `relays` relays of `net`, `list0.test` and so on, each with the addresses `ips`;
/// the registry has them, each `active` and `unknown`. Their check points are in slice 2 of each half hour, and the 6 h
/// of their next NIP-11 document (docs/spec/census.md#cadence) begin in the second hour.
async fn listed(net: &Handle, relays: usize, ips: &[IpAddr]) -> (World, Vec<Relay>) {
    let mut w = World::new().await;
    let mut list = Vec::new();
    for i in 0..relays {
        let host = format!("list{i}.test");
        let point = (HOUR + 2 * SLICE_MS, 6 * HOUR);
        list.push(w.relay_of(&url(net, i, &host), point, T0 - MIN).await);
        w.hosts.set(&host, ips.to_vec());
    }
    let urls: Vec<RelayUrl> = list.iter().map(|r| canonical(&r.url).unwrap()).collect();
    let hosts = w.hosts.clone();
    w.canary = Some(Canary::new(&urls, &[], Box::new(move || Ok(hosts.clone()))));
    (w, list)
}

/// The connections of the census to each relay, by its `open` and `nip11` rows, are inside the budget of a relay: in any
/// time at most 12 and one more for each 5 min of it.
async fn inside_the_budget(w: &World) {
    let rows: Vec<(u32, i64)> =
        w.db.clickhouse()
            .query(
                "SELECT relay_url_id, toUnixTimestamp64Milli(at) FROM checks \
                 WHERE type IN ('open', 'nip11') AND written_by < 128 ORDER BY relay_url_id, at",
            )
            .fetch_all()
            .await
            .unwrap();
    for (i, first) in rows.iter().enumerate() {
        let of_relay = rows[i..].iter().take_while(|r| r.0 == first.0);
        for (n, last) in (1..).zip(of_relay) {
            let most = 12 + (last.1 - first.1) / (5 * MIN);
            assert!(n <= most, "{n} connections from {first:?} to {last:?}");
        }
    }
}

/// Runs a world of `listed` with `relays` relays, the first `dead` of them stopped, for two hours and a round: every
/// round is judged and stored `ok`, with `families`, and no relay gets more connections than its budget has.
async fn two_hours(relays: usize, dead: usize, ips: &[IpAddr], families: &str) {
    let (net, mut v6, _closed) = beside_held(relays).await;
    let mut routes = Vec::new();
    if ips.iter().any(IpAddr::is_ipv6) {
        // A stopped relay answers over no family.
        routes.extend(v6.drain(dead..).map(Route6::open));
    }
    for i in 0..dead {
        net.kill(i).await;
    }
    let (mut w, _) = listed(&net, relays, ips).await;
    w.start().await;
    for k in 1..=25 {
        w.judge(T0 + k * SLICE_MS).await;
    }
    w.stop().await;
    let stored: Vec<(i64, String, String)> =
        w.db.clickhouse()
            .query(
                "SELECT toUnixTimestamp64Milli(finished), toString(status), toString(families) FROM rounds \
                 ORDER BY round",
            )
            .fetch_all()
            .await
            .unwrap();
    let want: Vec<_> = (1..=25)
        .map(|k| (T0 + k * SLICE_MS, "ok".to_owned(), families.to_owned()))
        .collect();
    assert_eq!(stored, want);
    inside_the_budget(&w).await;
}

const V4: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const V6: IpAddr = IpAddr::V6(Ipv6Addr::LOCALHOST);
const ONION: &str = "ws://2gzyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid.onion";
/// The address of a relay that does not answer over IPv4: `beside_held` holds its port there.
const CLOSED: IpAddr = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));

/// A socket bound to `port` of `ip`, not listening: a connection to it is refused, and no other socket of the host takes
/// the port.
fn hold(ip: IpAddr, port: u16) -> io::Result<TcpSocket> {
    let socket = match ip {
        IpAddr::V4(_) => TcpSocket::new_v4()?,
        IpAddr::V6(_) => TcpSocket::new_v6()?,
    };
    socket.bind((ip, port).into())?;
    Ok(socket)
}

/// `relays` relays on 127.0.0.1, and the sockets that hold the port of each on `V6` and on `CLOSED`. A test beside this
/// one can have a relay on any address of the host, those of collect are on 127.0.0.2: it would answer for a relay that
/// has none there. A network with a port that another socket has there already goes for a new one.
async fn beside_held(relays: usize) -> (Handle, Vec<TcpSocket>, Vec<TcpSocket>) {
    for _ in 0..16 {
        let net = Server::spawn(replay(relays, Vec::new())).await.unwrap();
        let on = |ip| -> io::Result<Vec<TcpSocket>> {
            (0..relays).map(|i| hold(ip, net.addr(i).port())).collect()
        };
        match on(V6).and_then(|v6| Ok((v6, on(CLOSED)?))) {
            Ok((v6, closed)) => return (net, v6, closed),
            Err(e) => assert_eq!(e.kind(), io::ErrorKind::AddrInUse, "{e}"),
        }
    }
    panic!("another socket had a port of each of 16 networks");
}

// Property: a short `[census] canary` list gives each round a verdict, inside the budget of each relay: over two hours of
// the clock every round is stored `ok`, with one relay, with three, and with two or three of which one stopped. No probe
// waits for a connection. Source of truth: docs/spec/census.md#canary ("Canary probe"), docs/spec/collect.md#limits (12
// new connections per relay, one back each 5 min); the rows read with SQL.
#[tokio::test]
async fn a_list_of_one() {
    Box::pin(two_hours(1, 0, &[V4], "v4")).await;
}

#[tokio::test]
async fn a_list_of_three() {
    Box::pin(two_hours(3, 0, &[V4], "v4")).await;
}

#[tokio::test]
async fn a_short_list_with_a_dead_relay() {
    Box::pin(two_hours(2, 1, &[V4], "v4")).await;
    Box::pin(two_hours(3, 1, &[V4], "v4")).await;
}

// Property: the same for relays with an address of each family. Three give each round both families, though a dial that
// finds IPv6 says nothing of IPv4. Two of which one stopped give it IPv6 alone: the one that answers is not asked a
// second time, over IPv4, as it has a probe each 5 min. Source of truth: docs/spec/census.md#canary ("Per family"), #pace
// (rule 2).
#[tokio::test]
async fn a_list_of_three_on_both_families() {
    Box::pin(two_hours(3, 0, &[V6, V4], "v4v6")).await;
}

#[tokio::test]
async fn a_list_of_two_on_both_families_with_a_dead_relay() {
    Box::pin(two_hours(2, 1, &[V6, V4], "v6")).await;
}

/// `families` of each stored round.
async fn families_stored(w: &World) -> Vec<String> {
    w.db.clickhouse()
        .query("SELECT toString(families) FROM rounds ORDER BY round")
        .fetch_all()
        .await
        .unwrap()
}

// Property: one relay of a list of 3 whose IPv4 address does not answer loses no family of this host: another relay is
// asked over IPv4, and `families` stays `v4v6`. When no relay answers over IPv4 the family is lost, also in a list that
// asks one relay first: `families` is `v6`, and a relay reachable only over IPv4 keeps its health, its failure
// `unknown` with `tcp_v4 = monitor`. The relays of the list keep theirs in both cases. Each connection of a probe, the
// second one to a relay too, is in the counters of the relay (`conns_day`, `requests_day`) and has its `open` row, as
// each `GET` has its `nip11` row and each `REQ` its `read` row. Source of truth: docs/spec/census.md#canary ("Per
// family"), #health-evidence ("Both address families"), docs/spec/data.md#postgresql ("Day counters"); the rows read
// with SQL.
#[tokio::test]
async fn the_ipv4_of_the_canary() {
    let (net, v6, _closed) = beside_held(3).await;
    let _routes: Vec<Route6> = v6.into_iter().map(Route6::open).collect();
    let (mut w, relays) = listed(&net, 3, &[V6, V4]).await;
    // Its check points: slices 1, 7 and 13.
    let (v4_only, _, _closed_too) = beside_held(1).await;
    let only = w.relay(&url(&v4_only, 0, "only.test"), 1, T0 - MIN).await;
    w.start().await;
    w.judge(T0 + SLICE_MS).await;
    // Each relay has the first turn of one of the next three probes.
    w.hosts.set("list0.test", vec![V6, CLOSED]);
    for k in 2..=4 {
        w.judge(T0 + k * SLICE_MS).await;
    }
    w.judge(T0 + HOUR).await;
    for host in ["list1.test", "list2.test", "only.test"] {
        let v6 = (host != "only.test").then_some(V6);
        w.hosts.set(host, v6.into_iter().chain([CLOSED]).collect());
    }
    for k in 13..=15 {
        w.judge(T0 + k * SLICE_MS).await;
    }
    w.stop().await;

    assert_eq!(
        families_stored(&w).await,
        ["v4v6", "v4v6", "v4v6", "v4v6", "v4v6", "v6", "v6", "v6"]
    );
    assert!(rounds(&w).await.iter().all(|r| r.2 == "ok"));
    assert_eq!(w.health(&only).await.1, "up");
    let last = families(&w, &only).await.pop().unwrap();
    let of_monitor = ["unknown", "monitor", "monitor", ""].map(str::to_owned);
    assert_eq!(<[String; 4]>::from(last), of_monitor);
    for r in &relays {
        assert_eq!(w.health(r).await.1, "up", "{}", r.url);
        assert!(w.log(r).await.iter().all(|l| l.2 == "up"), "{}", r.url);
        // The clock of the test stands from a probe to the checks after it, so only the rows of a probe have to differ
        // in time: those of a relay that answered it, which gets no check in that round.
        let rows: (u64, u64, u64, u64) =
            w.db.clickhouse()
                .query(
                    "SELECT countIf(type IN ('open', 'nip11')), countIf(type = 'read' AND status != 'skip'), \
                       countIf(type = 'open' AND status = 'ok'), uniqExactIf(at, type = 'open' AND status = 'ok') \
                     FROM checks WHERE relay_url_id = ? AND written_by < 128",
                )
                .bind(r.id.0)
                .fetch_one()
                .await
                .unwrap();
        let counted = day(&w, r).await;
        // The probe at the end of the last round has no stored row: its round is open at the stop.
        for (counted, rows) in [(counted.0, rows.0), (counted.1, rows.1)] {
            let of_open_round = counted - i64::try_from(rows).unwrap();
            assert!(
                (0..=2).contains(&of_open_round),
                "{counted} for {rows} rows"
            );
        }
        assert_eq!(rows.2, rows.3, "two answers of one time");
    }
}

/// The day counters of `r` after a tick: (`conns_day`, `requests_day`, `refusals_day`).
async fn day(w: &World, r: &Relay) -> (i64, i64, Option<String>) {
    w.tick().await;
    let row =
        w.db.postgres()
            .query_one(
                "SELECT conns_day::bigint, requests_day::bigint, refusals_day::text \
             FROM relay_status WHERE relay_url_id = $1",
                &[&r.id.0.cast_signed()],
            )
            .await
            .unwrap();
    (row.get(0), row.get(1), row.get(2))
}

// Property: no probe waits for a new connection: with the 12 of the one relay of the list used, its round is stored
// `unknown` with no connection, and the next probe, with one back, passes. The registry does not have the relay, so the
// budget rows count none of these connections, only the process does. Source of truth: docs/spec/census.md#canary
// ("Canary relays": a relay with no new connection left is left out; "Canary probe": a probe that can ask no relay fails),
// docs/spec/collect.md#limits (12, one back each 5 min); the upgrades that the relay counted, and the rows read with SQL.
#[tokio::test]
async fn a_spent_budget_holds_no_round() {
    let mut w = World::new().await;
    let net = Server::spawn(replay(1, Vec::new())).await.unwrap();
    let only = canonical(&url(&net, 0, "other.test")).unwrap();
    w.hosts.set("other.test", vec![V4]);
    let hosts = w.hosts.clone();
    let list = [only.clone()];
    w.canary = Some(Canary::new(&list, &[], Box::new(move || Ok(hosts.clone()))));
    // The probe of the start finds no TCP, so it takes nothing.
    net.kill(0).await;
    w.start().await;
    net.restart(0).await.unwrap();
    let refuse = Refusal::Upgrade {
        status: 404,
        retry_after_s: None,
        headers: Vec::new(),
    };
    net.set_hostile(0, Some(Hostile::Refuse(refuse))).unwrap();
    w.clock.set(T0 + SLICE_MS - MIN);
    for i in 0..12 {
        let made = w.attempt(&only).await;
        assert!(matches!(made, Outcome::Failed(_)), "{i}: {made:?}");
    }
    assert_eq!(w.attempt(&only).await, Outcome::Late);
    net.set_hostile(0, None).unwrap();
    w.judge(T0 + SLICE_MS).await;
    assert_eq!(upgrades(&net, 1), [12]);
    for k in 2..=3 {
        w.judge(T0 + k * SLICE_MS).await;
    }
    w.stop().await;
    let of: Vec<String> = rounds(&w).await.into_iter().map(|r| r.2).collect();
    assert_eq!(of, ["unknown", "ok", "ok"]);
    assert_eq!(upgrades(&net, 1), [14]);
}

/// Has `relays` without a new connection in the shared budget up to a minute after `until`, as another role that
/// dialled them leaves it.
async fn spent(w: &World, relays: &[Relay], until: i64) {
    for r in relays {
        w.db.postgres()
            .execute(
                "INSERT INTO relay_status (relay_url_id, at, socket, attempts, conns_full) VALUES ($1, $2, 'idle', 0, $3) \
                 ON CONFLICT (relay_url_id) DO UPDATE SET conns_full = excluded.conns_full",
                &[&r.id.0.cast_signed(), &at(w.clock.now()), &at(until + HOUR + MIN)],
            )
            .await
            .unwrap();
    }
}

// Property: a relay whose 12 connections are used, by collect too, gets none of a probe: the next relay of the list is
// asked, and with none left the round is `unknown`; when some are back the probes pass again. Source of truth:
// docs/spec/census.md#canary ("Canary relays"), #pace (rule 2: the budget that the roles share); the upgrades that the
// relays counted, and the rows read with SQL.
#[tokio::test]
async fn a_relay_at_its_ceiling_is_left_out() {
    let net = Server::spawn(replay(3, Vec::new())).await.unwrap();
    let (mut w, relays) = listed(&net, 3, &[V4]).await;
    w.start().await;
    let before = upgrades(&net, 3);
    spent(&w, &relays[..2], T0 + SLICE_MS).await;
    w.judge(T0 + SLICE_MS).await;
    let one = upgrades(&net, 3);
    assert_eq!(one, [before[0], before[1], before[2] + 1]);
    spent(&w, &relays, T0 + 2 * SLICE_MS).await;
    w.judge(T0 + 2 * SLICE_MS).await;
    assert_eq!(upgrades(&net, 3), one);
    w.judge(T0 + HOUR).await;
    w.stop().await;
    let of: Vec<String> = rounds(&w).await.into_iter().map(|r| r.2).collect();
    assert_eq!(of, ["ok", "unknown", "ok"]);
}

// Property: a canary relay that takes the `REQ` and never answers is judged as any relay, though each probe that it
// starts fails, as the next relay stopped: its `open` in such a probe is no result, so the round checks it at its check
// point, and once more in the next round that a passed probe starts, where the failure counts. Source of truth:
// docs/spec/census.md#canary ("Canary probe": no second check for a relay that has its result, "Checks taken back"),
// #health-evidence (no valid answer to the `REQ`: `failed`); the connections that the relay counted and the rows read
// with SQL.
#[tokio::test]
async fn a_silent_canary_relay_is_judged() {
    let net = Server::spawn(replay(3, Vec::new())).await.unwrap();
    let mut w = World::new().await;
    let mut relays = Vec::new();
    // The probes at the ends of rounds 1, 4 and 7 start with relay 0, and its check point is in round 5.
    for (i, slot) in [(0, 4), (1, 2), (2, 2)] {
        let of = url(&net, i, &format!("list{i}.test"));
        relays.push(w.relay(&of, slot, T0 - MIN).await);
    }
    let urls: Vec<RelayUrl> = relays.iter().map(|r| canonical(&r.url).unwrap()).collect();
    let hosts = w.hosts.clone();
    w.canary = Some(Canary::new(&urls, &[], Box::new(move || Ok(hosts.clone()))));
    w.start().await;
    for k in 1..=3 {
        w.judge(T0 + k * SLICE_MS).await;
    }
    let silent = &relays[0];
    assert_eq!(w.health(silent).await.1, "up");
    net.set_hostile(0, Some(Hostile::NoEose)).unwrap();
    net.kill(1).await;
    let before = upgrades(&net, 1)[0];
    w.judge_silent(T0 + 4 * SLICE_MS, silent).await;
    // The probe, then the check of the round that it starts.
    assert_eq!(upgrades(&net, 1)[0], before + 2);
    // Round 5 does not judge the relay: the probe that started it failed.
    w.judge_silent(T0 + 5 * SLICE_MS, silent).await;
    assert_eq!(w.health(silent).await.1, "up");
    w.judge(T0 + 6 * SLICE_MS).await;
    assert_eq!(w.health(silent).await.1, "up");
    assert_eq!(w.log(silent).await.pop().unwrap().3, "failed");
    w.stop().await;
    let of: Vec<String> = rounds(&w).await.into_iter().map(|r| r.2).collect();
    assert_eq!(of, ["ok", "ok", "ok", "unknown", "ok", "ok"]);
}

// Property: a list whose URLs are all on one host gives each round a verdict when one of them stopped and another one
// is silent: the others of the host are asked. No probe opens a connection to a host while it holds another one there:
// the silent relay takes the `REQ` and holds its connection for the 10 s of the read. Source of truth:
// docs/spec/census.md#canary ("Canary relays"), #pace (rule 2: at most 2 connections of the census to one host, with
// the one of a validation pass); `host_sockets` of the `open` rows, docs/spec/data.md#census-tables, read with SQL.
#[tokio::test]
async fn relays_of_one_host() {
    let net = Server::spawn(replay(6, Vec::new())).await.unwrap();
    net.kill(0).await;
    let mut w = World::new().await;
    let mut urls = Vec::new();
    for i in 0..6 {
        let r = w.relay(&url(&net, i, "one.test"), 5, T0 - MIN).await;
        urls.push(canonical(&r.url).unwrap());
    }
    let hosts = w.hosts.clone();
    w.canary = Some(Canary::new(&urls, &[], Box::new(move || Ok(hosts.clone()))));
    w.start().await;
    // The first relay of the second probe.
    net.set_hostile(2, Some(Hostile::NoEose)).unwrap();
    for k in 1..=4 {
        w.judge(T0 + k * SLICE_MS).await;
    }
    w.stop().await;
    assert!(rounds(&w).await.iter().all(|r| r.2 == "ok"));
    let probed: (u64, u16) =
        w.db.clickhouse()
            .query(
                "SELECT count(), max(host_sockets) FROM checks \
                 WHERE type = 'open' AND written_by < 128 AND at >= fromUnixTimestamp64Milli(?)",
            )
            .bind(T0 + SLICE_MS)
            .fetch_one()
            .await
            .unwrap();
    // The probes at the ends of rounds 1 to 3, with 2 relays each.
    assert_eq!(probed, (6, 0));
}

// Property: a canary relay that answers its check and then refuses the upgrade of a probe with 429 has that refusal in
// its day counters as a check has it: one `429`, with the connection counted and no request.
// Source of truth: docs/spec/collect.md#limits ("The refusal measure"); the row read with SQL.
#[tokio::test]
async fn a_refused_probe_is_counted() {
    let net = Server::spawn(replay(1, Vec::new())).await.unwrap();
    let (mut w, relays) = listed(&net, 1, &[V4]).await;
    w.start().await;
    // The probe of the start, and the NIP-11 `GET` of its check.
    assert_eq!(day(&w, &relays[0]).await, (2, 1, None));
    let refuse = Refusal::Upgrade {
        status: 429,
        retry_after_s: None,
        headers: Vec::new(),
    };
    net.set_hostile(0, Some(Hostile::Refuse(refuse))).unwrap();
    w.judge(T0 + SLICE_MS).await;
    let refused = Some(r#"{"429": 1}"#.to_owned());
    assert_eq!(day(&w, &relays[0]).await, (3, 1, refused));
    w.stop().await;
}

// Property: when the canary passes and 6 of the 10 relays that were `up` and had a round fail it, the round is `unknown`
// with `canary` `ok`, and no relay changes state or health: once by the checks of the census, once by connections of
// collect; and the 6 wait for their next check point. When the same 6 fail their fresh connections and deliver on the
// sockets of collect, the round is `ok` and they are `limited`. Source of truth: docs/spec/census.md#canary
// ("Mass-failure guard", "Checks taken back").
#[tokio::test]
async fn mass_failure_guard() {
    let mut w = World::new().await;
    let net = Server::spawn(replay(10, Vec::new())).await.unwrap();
    let mut relays = Vec::new();
    for i in 0..10 {
        let host = format!("mass{i}.test");
        relays.push(w.relay(&url(&net, i, &host), 0, T0 - MIN).await);
    }
    let (fail, answer) = relays.split_at(6);
    w.start().await;
    w.judge(T0 + SLICE_MS).await;
    up(&w).await;

    // Round 2: the connections of collect. Three failed ones of a relay are one failed round.
    for i in 0..6 {
        net.kill(i).await;
    }
    let mut rows = Vec::new();
    for r in fail {
        for k in 0..3 {
            rows.extend(
                w.collect
                    .connect(r, T0 + SLICE_MS + 5_000 + k * 10_000)
                    .await,
            );
        }
    }
    for r in answer {
        rows.extend(w.collect.connect(r, T0 + SLICE_MS + 5_000).await);
    }
    w.collect.write(rows, T0 + 2 * SLICE_MS).await;
    w.judge(T0 + 30 * MIN).await;
    up(&w).await;

    // Round 3: the checks of the census.
    w.judge(T0 + 35 * MIN).await;
    up(&w).await;
    for i in 0..6 {
        net.restart(i).await.unwrap();
    }
    // Round 4 opens a socket of collect to each of the 6, then they refuse each new connection.
    let mut rows = Vec::new();
    for r in fail {
        rows.extend(w.collect.connect(r, T0 + 36 * MIN).await);
    }
    w.collect.write(rows, T0 + 37 * MIN).await;
    for i in 0..6 {
        let down = Refusal::Upgrade {
            status: 500,
            retry_after_s: None,
            headers: Vec::new(),
        };
        net.set_hostile(i, Some(Hostile::Refuse(down))).unwrap();
    }
    w.judge(T0 + 60 * MIN).await;
    // Round 5: the checks again.
    let live: Vec<&Relay> = fail.iter().collect();
    w.deliveries(&live, T0 + 60 * MIN).await;
    w.judge(T0 + 65 * MIN).await;
    up(&w).await;
    w.stop().await;

    let of: Vec<(String, String)> = rounds(&w).await.into_iter().map(|r| (r.1, r.2)).collect();
    let word = |status: &str| ("ok".to_owned(), status.to_owned());
    assert_eq!(of, ["ok", "unknown", "unknown", "ok", "ok"].map(word));
    for r in fail {
        // The round after the guard does not check them again: no probe says that the fault is over.
        assert_eq!(families(&w, r).await.len(), 3);
        let outcomes: Vec<String> = w.log(r).await.into_iter().map(|l| l.3).collect();
        assert_eq!(outcomes, ["answered", "unknown", "answered", "limited"]);
    }
}

/// Every one of the ten relays of `mass_failure_guard` is `active` and `up`.
async fn up(w: &World) {
    let sql = "SELECT count(*) FROM relay_url WHERE state = 'active' AND health = 'up'";
    let n: i64 = w.db.postgres().query_one(sql, &[]).await.unwrap().get(0);
    assert_eq!(n, 10);
}

/// A TCP proxy on a port of `::1` to the same port of 127.0.0.1: the IPv6 route to the relay there.
struct Route6 {
    port: u16,
    task: JoinHandle<()>,
}

impl Route6 {
    /// Opens the route on the port of `::1` that `held` holds.
    fn open(held: TcpSocket) -> Route6 {
        let port = held.local_addr().unwrap().port();
        // The connections that this side closes first let `cut` take the port again.
        held.set_reuseaddr(true).unwrap();
        let listener = held.listen(1024).unwrap();
        let task = tokio::spawn(async move {
            // Its connections end with it.
            let mut open = JoinSet::new();
            while let Ok((mut from, _)) = listener.accept().await {
                open.spawn(async move {
                    let mut to = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
                    tokio::io::copy_bidirectional(&mut from, &mut to).await
                });
            }
        });
        Route6 { port, task }
    }

    /// Closes the route and holds its port, so a connection to it is refused.
    async fn cut(self) -> tokio::net::TcpSocket {
        self.task.abort();
        let _ = self.task.await;
        let hold = tokio::net::TcpSocket::new_v6().unwrap();
        // The connections that this side closed first still hold the port.
        hold.set_reuseaddr(true).unwrap();
        hold.bind(SocketAddr::from((Ipv6Addr::LOCALHOST, self.port)))
            .unwrap();
        hold
    }
}

/// `(status, reason, tcp_v4, tcp_v6)` of the census `open` rows of `r`, oldest first.
async fn families(w: &World, r: &Relay) -> Vec<(String, String, String, String)> {
    w.db.clickhouse()
        .query(
            "SELECT toString(status), toString(reason), ifNull(toString(tcp_v4), ''), ifNull(toString(tcp_v6), '') \
             FROM checks WHERE type = 'open' AND written_by < 128 AND relay_url_id = ? ORDER BY at",
        )
        .bind(r.id.0)
        .fetch_all()
        .await
        .unwrap()
}

// Property: when the IPv6 route of this host is lost, the IPv6 canary fails and the IPv4 one passes, so `families` of
// the round goes from `v4v6` to `v4` and the round counts: a relay with only an IPv6 address keeps its health, by its
// check (`unknown` `monitor` with `tcp_v6 = monitor`) and by three failed connections of collect; a relay with both
// addresses answers over IPv4, its IPv6 failure `monitor` too; and a relay with only an IPv4 address that stops in the
// same round has a failed round. A relay of the Tor network has no address family: three failed connections of collect
// are a failed round of it too, though the resolver of the test would give its name an IPv6 address. Source of truth:
// docs/spec/census.md#canary ("Per family"), #dial-guard (rule 1: an overlay name is never resolved),
// docs/spec/data.md#census-tables (`families`); the relays, reached over a proxy on `::1` that the test closes.
#[tokio::test]
async fn ipv6_route_lost() {
    let mut w = World::new().await;
    let (v4, v6) = (
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    );
    let net = Server::spawn(replay(3, Vec::new())).await.unwrap();
    let mut relays = Vec::new();
    for (i, host, ips) in [
        (0, "six.test", vec![v6]),
        (1, "both.test", vec![v6, v4]),
        (2, "four.test", vec![v4]),
    ] {
        relays.push(w.relay(&url(&net, i, host), 0, T0 - MIN).await);
        w.hosts.set(host, ips);
    }
    let [six, both, four] = &relays[..] else {
        panic!("three relays")
    };
    // No check of the census dials it.
    let onion = w.relay(ONION, 0, T0 - MIN).await;
    w.hosts.set(canonical(ONION).unwrap().host(), vec![v6]);
    w.db.postgres()
        .batch_execute(
            "UPDATE host SET network = 'tor' WHERE name LIKE '%.onion'; \
             UPDATE relay_url SET network = 'tor', health = 'up' WHERE url LIKE '%.onion'",
        )
        .await
        .unwrap();
    let mut routes = Vec::new();
    for i in 0..2 {
        routes.push(Route6::open(hold(v6, net.addr(i).port()).unwrap()));
    }
    let mut canaries = w.canaries.clone();
    for (i, url) in canaries.urls.iter().enumerate() {
        routes.push(Route6::open(hold(v6, canaries.net.addr(i).port()).unwrap()));
        canaries.hosts.insert(url.host().to_owned(), vec![v6, v4]);
    }
    w.canary = Some(canaries.canary(Hosts::of));
    w.start().await;
    w.judge(T0 + SLICE_MS).await;
    for r in &relays {
        assert_eq!(w.health(r).await.1, "up", "{}", r.url);
    }

    let mut held = Vec::new();
    for route in routes {
        held.push(route.cut().await);
    }
    net.kill(2).await;
    let mut rows = Vec::new();
    for k in 0..3 {
        rows.extend(
            w.collect
                .connect(six, T0 + SLICE_MS + 10_000 + k * 10_000)
                .await,
        );
    }
    assert!(rows.iter().all(|r| r.family.is_none()));
    // The rows of a collect that dials Tor, which the one of the test does not: those of `six`, for the onion relay.
    let of_onion: Vec<CheckRow> = rows
        .iter()
        .map(|r| CheckRow {
            relay: onion.id.0,
            host: onion.host,
            ..r.clone()
        })
        .collect();
    rows.extend(of_onion);
    w.collect.write(rows, T0 + 2 * SLICE_MS).await;
    w.judge(T0 + 30 * MIN).await;
    w.judge(T0 + 35 * MIN).await;
    w.stop().await;

    let stored: Vec<(String, String)> =
        w.db.clickhouse()
            .query("SELECT toString(families), toString(status) FROM rounds ORDER BY round")
            .fetch_all()
            .await
            .unwrap();
    let word = |families: &str| (families.to_owned(), "ok".to_owned());
    assert_eq!(stored, ["v4v6", "v4", "v4"].map(word));
    let want = |rows: &[(&str, &str, &str, &str)]| -> Vec<(String, String, String, String)> {
        rows.iter()
            .map(|r| (r.0.into(), r.1.into(), r.2.into(), r.3.into()))
            .collect()
    };
    assert_eq!(
        families(&w, six).await,
        want(&[("ok", "", "", "ok"), ("unknown", "monitor", "", "monitor")])
    );
    assert_eq!(
        families(&w, both).await,
        want(&[("ok", "", "not-tried", "ok"), ("ok", "", "ok", "monitor")])
    );
    assert_eq!(
        families(&w, four).await,
        want(&[
            ("ok", "", "ok", ""),
            ("fail", "port-closed", "port-closed", "")
        ])
    );
    let mut failed = Vec::new();
    for r in [six, both, four, &onion] {
        assert_eq!(w.health(r).await.1, "up", "{}", r.url);
        failed.push(w.log(r).await.last().is_some_and(|l| l.3 == "failed"));
    }
    assert_eq!(failed, [false, false, true, true]);
    let log = w.log(six).await;
    assert!(
        log.iter().all(|l| l.2 == "up" && l.3 != "failed"),
        "{log:?}"
    );
}
