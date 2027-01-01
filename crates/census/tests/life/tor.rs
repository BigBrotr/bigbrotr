//! Tor relays through a proxy that stops, has no network, or reaches some relays and not others.

use bigbrotr_census::cycle::SLICE_MS;
use bigbrotr_net::dial::Guard;
use bigbrotr_net::socks::Proxy as Tor;
use bigbrotr_replay::Server;
use tokio::net::TcpListener;

use crate::cycle::{replay, rounds};
use crate::socks::{CONNECTED, NO_AUTH, Play, Proxy, Then};
use crate::world::*;

/// "Host unreachable" (RFC 1928, 6), the reply of a Tor that finds no relay, or that has no network.
const UNREACHABLE: &[u8] = &[5, 4, 0, 1, 0, 0, 0, 0, 0, 0];

fn play(reply: Option<&[u8]>, then: Then) -> Play {
    Play {
        greeting: NO_AUTH.to_vec(),
        reply: reply.map(<[u8]>::to_vec),
        then,
    }
}

/// `ws://<56 characters>.onion`.
fn onion(c: char) -> String {
    format!("ws://{}d.onion", c.to_string().repeat(55))
}

/// The `open` and `read` rows of `r` in `[from, to)`, oldest first: type, status, reason. On the clock of the test a
/// relay asked at the end of a round and its check in the next one have one time, so they are one row.
async fn checks(w: &World, r: &Relay, from: i64, to: i64) -> Vec<String> {
    w.db.clickhouse()
        .query(
            "SELECT concat(toString(type), ' ', toString(status), ' ', toString(reason)) \
             FROM (SELECT DISTINCT at, type, status, reason FROM checks WHERE relay_url_id = ? AND at >= fromUnixTimestamp64Milli(?) AND at < fromUnixTimestamp64Milli(?) \
             AND type IN ('open', 'read')) ORDER BY at, type",
        )
        .bind(r.id.0)
        .bind(from)
        .bind(to)
        .fetch_all()
        .await
        .unwrap()
}

// Property: over 2 h each failed `open` through a proxy that takes no connection, that says nothing after the greeting,
// and that finds no relay is `unknown` with reason `monitor`: no relay changes health, and the rounds stay `ok`, as the
// clearnet canary passes. Then the proxy works and one relay is gone: 3 failed rounds make it `down`, though no other
// Tor relay has a check in them, as the census asks the others, which answer. Source of truth: docs/spec/census.md
// #canary ("Tor"), #check-result ("Local faults") and #health-evidence (`down` after 3 failed rounds); the replies of
// RFC 1928; the rows read with SQL.
#[tokio::test]
async fn tor_proxy_down_is_monitor() {
    let net = Server::spawn(replay(1, Vec::new())).await.unwrap();
    let mut w = World::new().await;
    let proxy = Proxy::to(net.addr(0)).await;
    let addr = proxy.addr;
    w.guard = Guard::default().with_tor(Tor::parse(&proxy.url()).unwrap());
    // Every 15 min a check, in turn of the first two and of the third.
    let mut relays = Vec::new();
    for (c, slot) in [('a', 0), ('b', 0), ('c', 3)] {
        relays.push(w.relay(&onion(c), slot, T0 - MIN).await);
    }
    let [a, b, gone] = &relays[..] else { panic!() };
    let at = |k: i64| T0 + k * 3 * SLICE_MS;
    w.start().await;

    drop(proxy);
    for k in 1..=4 {
        w.judge(at(k)).await;
    }
    let proxy = Proxy::on(
        TcpListener::bind(addr).await.unwrap(),
        play(None, Then::Hold),
    );
    w.judge_silent(at(5), gone).await;
    proxy.switch(play(Some(UNREACHABLE), Then::Hold));
    for k in 6..=9 {
        w.judge(at(k)).await;
    }
    w.judge(at(9) + SLICE_MS).await;
    for r in &relays {
        assert_eq!(w.health(r).await.1, "up", "{}", r.url);
        let rows = checks(&w, r, at(1), at(10)).await;
        assert!(rows.len() >= 8, "{rows:?}");
        for row in rows.chunks(2) {
            assert_eq!(row, ["open unknown monitor", "read skip dependency"]);
        }
    }

    proxy.switch(play(Some(CONNECTED), Then::To(net.addr(0))));
    proxy.name(&onion('c')[5..], play(Some(UNREACHABLE), Then::Hold));
    for k in [10, 12, 14] {
        w.judge(at(k)).await;
        w.judge(at(k + 1)).await;
        w.judge(at(k + 1) + SLICE_MS).await;
    }
    w.stop().await;
    assert_eq!(w.health(gone).await.1, "down");
    let failed = ["open fail unreachable", "read skip dependency"];
    assert_eq!(checks(&w, gone, at(10), at(16)).await, failed.repeat(3));
    for r in [a, b] {
        assert_eq!(w.health(r).await.1, "up");
        // Its 3 checks, and those asked for the relay that is gone; the round of the last ones is not stored.
        assert_eq!(
            checks(&w, r, at(10), at(16)).await,
            ["open ok ", "read ok "].repeat(5)
        );
    }
    let rounds = rounds(&w).await;
    assert!(
        rounds.iter().all(|r| r.1 == "ok" && r.2 == "ok"),
        "{rounds:?}"
    );
}

// Property: the connections of collect to Tor relays that end in silence count only in a round in which Tor worked:
// over 30 min in which the proxy finds no relay no Tor relay changes health, though collect dials each three times a
// round. Then Tor is back and one relay is gone: with the connection of collect to another one as the proof, 3 failed
// rounds make it `down`, a check of the census and twice three connections of collect; those of the round in which Tor
// came back are none. Source of truth: docs/spec/census.md#canary ("Tor") and #health-evidence (`down` after 3 failed
// rounds); the replies of RFC 1928.
#[tokio::test]
async fn silent_tor_of_collect_is_no_failure() {
    let net = Server::spawn(replay(1, Vec::new())).await.unwrap();
    let mut w = World::new().await;
    let proxy = Proxy::to(net.addr(0)).await;
    w.guard = Guard::default().with_tor(Tor::parse(&proxy.url()).unwrap());
    w.collect.guard = w.guard.clone();
    let lives = w.relay(&onion('a'), 0, T0 - MIN).await;
    let gone = w.relay(&onion('b'), 0, T0 - MIN).await;
    proxy.switch(play(Some(UNREACHABLE), Then::Hold));
    w.start().await;
    let mut health = Vec::new();
    for k in 0..10 {
        let from = T0 + k * SLICE_MS;
        if k == 6 {
            proxy.switch(play(Some(CONNECTED), Then::To(net.addr(0))));
            proxy.name(&onion('b')[5..], play(Some(UNREACHABLE), Then::Hold));
        }
        let mut rows = w.collect.connect(&lives, from + MIN).await;
        for n in 2..5 {
            // Three failed connections of collect in a row are one failed round.
            rows.extend(w.collect.connect(&gone, from + n * MIN).await);
            if k < 6 {
                rows.extend(w.collect.connect(&lives, from + n * MIN).await);
            }
        }
        w.collect.write(rows, from + 4 * MIN).await;
        w.judge(from + SLICE_MS).await;
        health.push([w.health(&lives).await.1, w.health(&gone).await.1]);
    }
    w.stop().await;
    let mut want = vec![["unknown", "unknown"]; 6];
    want.extend([["up", "unknown"]; 2]);
    want.extend([["up", "down"]; 2]);
    let rows = checks(&w, &gone, T0, T0 + 10 * SLICE_MS).await;
    assert_eq!(health, want, "{rows:?}");
}

// Property: a proxy that does not answer is no result of a Tor relay: while it goes up and down (a container that
// starts again and again), and Tor finds no relay when it is up, no Tor relay becomes `down`. In each round collect
// dials one relay with no proxy and the other three times through a Tor with no network. Source of truth:
// docs/spec/census.md#canary ("Tor": "in which a Tor relay gave another result, to the census or to collect").
#[tokio::test]
async fn a_proxy_that_is_down_proves_no_tor() {
    let net = Server::spawn(replay(1, Vec::new())).await.unwrap();
    let mut w = World::new().await;
    let proxy = Proxy::to(net.addr(0)).await;
    w.guard = Guard::default().with_tor(Tor::parse(&proxy.url()).unwrap());
    w.collect.guard = w.guard.clone();
    let closed = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap()
    };
    let no_proxy = Guard::default().with_tor(Tor::parse(&format!("socks5h://{closed}")).unwrap());
    let a = w.relay(&onion('a'), 0, T0 - MIN).await;
    let b = w.relay(&onion('b'), 0, T0 - MIN).await;
    w.start().await;
    let mut health = Vec::new();
    for k in 0..8 {
        let from = T0 + k * SLICE_MS;
        if k == 2 {
            proxy.switch(play(Some(UNREACHABLE), Then::Hold));
        }
        let mut rows = Vec::new();
        if k < 2 {
            rows.extend(w.collect.connect(&a, from + MIN).await);
            rows.extend(w.collect.connect(&b, from + MIN).await);
        } else {
            let with = std::mem::replace(&mut w.collect.guard, no_proxy.clone());
            rows.extend(w.collect.connect(&a, from + MIN).await);
            w.collect.guard = with;
            for n in 2..5 {
                rows.extend(w.collect.connect(&b, from + n * MIN).await);
            }
        }
        w.collect.write(rows, from + 4 * MIN).await;
        w.judge(from + SLICE_MS).await;
        health.push([w.health(&a).await.1, w.health(&b).await.1]);
    }
    w.stop().await;
    let rows = checks(&w, &b, T0, T0 + 8 * SLICE_MS).await;
    assert!(health.iter().all(|h| h[1] != "down"), "{health:?} {rows:?}");
}
