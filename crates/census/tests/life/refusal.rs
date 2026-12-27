use bigbrotr_census::cycle::SLICE_MS;
use bigbrotr_replay::Server;

use crate::cycle::{http, http_after, replay, rounds, url};
use crate::world::*;

const HALF_DAY: i64 = 12 * HOUR;

// Property: a run of refusals begins at its first refused round, and keeps that time and its words over rounds stored
// `unknown` and over a restart of the census: after 8 days, a stop and a start, the line of each relay is the same, and
// the next HTTP 403 of a run of 403 alone renews the pause of 24 h. An answered round, a failed round and a `limited`
// round (a refused check while a socket of collect delivers) each end the run, and the next refused round begins
// another. Source of truth: docs/spec/census.md#refusals ("an unknown round neither ends nor clears the run"; the table
// of the words); `refused_since` and the pause read with SQL. The texts of the lines against the specification:
// `relay_lines::tests`.
#[tokio::test]
async fn run_rules() {
    let mut w = World::new().await;
    w.load_map().await;
    let net = Server::spawn(replay(4, Vec::new())).await.unwrap();
    let mut relays = Vec::new();
    for (i, host) in ["answers", "fails", "limits", "forbids"]
        .into_iter()
        .enumerate()
    {
        let url = url(&net, i, &format!("{host}.test"));
        relays.push(w.relay(&url, 0, T0 - MIN).await);
    }
    let [answers, fails, limits, forbids] = &relays[..] else {
        panic!("four relays")
    };
    let rows = w.collect.connect(limits, T0 - MIN).await;
    w.collect.write(rows, T0 - MIN).await;
    for i in 0..4 {
        let status = if i == 3 { 403 } else { 429 };
        net.set_hostile(i, Some(http(status))).unwrap();
    }
    w.start().await;
    w.judge(T0 + HALF_DAY).await;
    for r in &relays {
        assert_eq!(w.refused_since(r).await, Some(T0), "{}", r.url);
    }

    // The probe at the end of the open round fails.
    w.canaries.net.cut_all().await;
    w.judge(T0 + 2 * HALF_DAY).await;
    w.canaries.net.restore_all().await.unwrap();
    for k in 3..=16 {
        w.judge(T0 + k * HALF_DAY).await;
    }
    let unknown = rounds(&w).await.iter().filter(|r| r.2 == "unknown").count();
    assert_eq!(unknown, 1);
    let lines = async |w: &World| {
        let mut out = Vec::new();
        for r in &relays {
            assert_eq!(w.refused_since(r).await, Some(T0), "{}", r.url);
            out.push(w.refusal_line(r).await.unwrap());
        }
        out
    };
    let before = lines(&w).await;
    for line in &before[..3] {
        let since = format!("refuses this installation since {T0} (HTTP 429");
        assert!(line.starts_with(&since), "{line}");
    }
    let daily = format!("refuses this installation since {T0} (HTTP 403; one connection a day)");
    assert_eq!(before[3], daily);

    w.stop().await;
    w.start().await;
    assert_eq!(lines(&w).await[3], daily);
    // Its last 403 came 12 h or 24 h before; the next one is a check of the census that started again.
    let shut = net.counters(3).upgrades.len();
    let mut k = 16;
    while net.counters(3).upgrades.len() == shut {
        k += 1;
        assert!(k < 20, "no daily check");
        w.judge(T0 + k * HALF_DAY).await;
    }
    let refused = w.clock.now();
    w.judge(refused + SLICE_MS).await;
    let host = w.host(forbids).await;
    assert_eq!(
        (host.refused_until, host.refused_wait),
        (Some(at(refused + DAY)), Some(86_400))
    );
    assert_eq!(lines(&w).await[3], daily);

    // The three rounds that end a run, in the slice from `from` on.
    k += 1;
    let from = T0 + k * HALF_DAY;
    net.set_hostile(0, None).unwrap();
    net.kill(1).await;
    w.judge(from).await;
    w.deliveries(&[limits], from).await;
    w.judge(from + HALF_DAY).await;
    for r in [answers, fails, limits] {
        assert_eq!(w.refused_since(r).await, None, "{}", r.url);
        assert_eq!(w.refusal_line(r).await, None, "{}", r.url);
    }
    assert_eq!(w.refused_since(forbids).await, Some(T0));
    net.set_hostile(0, Some(http(429))).unwrap();
    net.restart(1).await.unwrap();
    w.judge(from + 2 * HALF_DAY).await;
    w.judge(from + 2 * HALF_DAY + SLICE_MS).await;
    w.stop().await;
    for r in [answers, fails, limits] {
        let since = w.refused_since(r).await.unwrap();
        assert!(since > from, "{}: {since}", r.url);
    }
}

// Property: a pause of 12 h or 24 h that a relay asked for with `Retry-After`, the longest being cut to 24 h, is one of
// its run of refusals: the next refusal, with no answer between, doubles the wait up to 6 h and never starts again at
// 60 s, as only the end of the 403 rule does. Source of truth: docs/spec/collect.md#backoff ("obeyed up to 24 h", "each
// further refusal in a row doubles the pause, up to 6 h", rule 7); the waits read with SQL, and the connections that
// the replay relays counted.
#[tokio::test]
async fn own_day_is_not_the_403_rule() {
    let mut w = World::new().await;
    let asked = [43_200, 86_400, 604_800];
    let net = Server::spawn(replay(3, Vec::new())).await.unwrap();
    let mut relays = Vec::new();
    for (i, s) in asked.into_iter().enumerate() {
        relays.push(
            w.relay(&url(&net, i, &format!("own{i}.test")), 0, T0 - MIN)
                .await,
        );
        net.set_hostile(i, Some(http_after(429, Some(s)))).unwrap();
    }
    w.start().await;
    w.judge(T0 + SLICE_MS).await;
    let waits = async |w: &World| {
        let mut out = Vec::new();
        for r in &relays {
            out.push(w.host(r).await.refused_wait.unwrap());
        }
        out
    };
    assert_eq!(waits(&w).await, [43_200, 86_400, 86_400]);

    for i in 0..3 {
        net.set_hostile(i, Some(http(429))).unwrap();
    }
    // Each step has one check point of each relay.
    let mut next = [None; 3];
    let mut k = 0;
    while next.contains(&None) {
        k += 1;
        assert!(k <= 60, "no check after the pause: {next:?}");
        w.judge(T0 + k * 30 * MIN).await;
        let now = waits(&w).await;
        for i in 0..3 {
            if net.counters(i).upgrades.len() == 2 {
                next[i].get_or_insert(now[i]);
            }
        }
    }
    w.stop().await;
    assert_eq!(next, [Some(21_600); 3]);
}
