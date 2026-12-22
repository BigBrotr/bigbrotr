use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use bigbrotr_census::canary::{Canary, POOL};
use bigbrotr_census::cycle::SLICE_MS;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_replay::{Handle, Hostile, Over, Refusal, Server};
use tokio::net::{TcpListener, TcpStream};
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

// Property: until 7 days of rounds exist, three probes in a row ask the first 9 lines of the seed list. After them they
// ask the 9 relays on 9 hosts with the most answered checks of the census: not one that only the sockets of collect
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
    let first: BTreeSet<usize> = (0..POOL).collect();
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
            assert_eq!(probed(&mut w, nets).await, [first.clone(), BTreeSet::new()]);
        }
        from = T0 + k * 12 * HOUR;
        w.judge(from).await;
    }
    w.judge(from + SLICE_MS).await;
    assert_eq!(probed(&mut w, nets).await, [BTreeSet::new(), first]);
    w.stop().await;
    assert!(rounds(&w).await.iter().all(|r| r.2 == "ok"));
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
        &canaries.urls[..4],
        &seeds,
        Box::new(move || Ok(Hosts::of(canaries.hosts.clone()))),
    ));
    w.start().await;
    let byhand = w.canaries.net.clone();
    let [seeded, listed] = probed(&mut w, [(&seed_net, POOL), (&byhand, POOL)]).await;
    w.stop().await;
    assert_eq!(seeded, BTreeSet::new());
    assert_eq!(listed, (0..4).collect());
}

// Property: when the canary passes and 6 of the 10 relays that were `up` and had a round fail it, the round is `unknown`
// with `canary` `ok`, and no relay changes state or health: once by the checks of the census, once by connections of
// collect. When the same 6 fail their fresh connections and deliver on the sockets of collect, the round is `ok` and
// they are `limited`. Source of truth: docs/spec/census.md#canary ("Mass-failure guard").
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
        let outcomes: Vec<String> = w.log(r).await.into_iter().map(|l| l.3).collect();
        assert_eq!(outcomes, ["answered", "unknown", "answered", "limited"]);
    }
}

/// Every one of the ten relays of `mass_failure_guard` is `active` and `up`.
async fn up(w: &World) {
    let sql = "SELECT count(*) FROM relay WHERE state = 'active' AND health = 'up'";
    let n: i64 = w.db.postgres().query_one(sql, &[]).await.unwrap().get(0);
    assert_eq!(n, 10);
}

/// A TCP proxy on a port of `::1` to the same port of 127.0.0.1: the IPv6 route to the relay there.
struct Route6 {
    port: u16,
    task: JoinHandle<()>,
}

impl Route6 {
    async fn open(port: u16) -> Route6 {
        let listener = TcpListener::bind((Ipv6Addr::LOCALHOST, port))
            .await
            .unwrap();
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
             FROM checks WHERE type = 'open' AND method < 128 AND relay = ? ORDER BY at",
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
// same round is `flaky`. Source of truth: docs/spec/census.md#canary ("Per family"), docs/spec/data.md#census-tables
// (`families`); the relays, reached over a proxy on `::1` that the test closes.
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
    let mut routes = Vec::new();
    for i in 0..2 {
        routes.push(Route6::open(net.addr(i).port()).await);
    }
    let mut canaries = w.canaries.clone();
    for (i, url) in canaries.urls.iter().enumerate() {
        routes.push(Route6::open(canaries.net.addr(i).port()).await);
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
    let health: BTreeMap<&str, String> = BTreeMap::from([
        ("six", w.health(six).await.1),
        ("both", w.health(both).await.1),
        ("four", w.health(four).await.1),
    ]);
    assert_eq!(
        health,
        BTreeMap::from([
            ("six", "up".to_owned()),
            ("both", "up".to_owned()),
            ("four", "flaky".to_owned()),
        ])
    );
    let log = w.log(six).await;
    assert!(
        log.iter().all(|l| l.2 == "up" && l.3 != "failed"),
        "{log:?}"
    );
}
