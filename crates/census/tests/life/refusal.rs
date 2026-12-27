use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bigbrotr_census::cycle::SLICE_MS;
use bigbrotr_replay::tap::{Play, Tap, Up};
use bigbrotr_replay::{Hostile, Server};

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

// Property: a relay that closes each filter with no kinds with `blocked:` stays `up` for 30 days, with and without a
// collect that reads it, and has no run of refusals and no pause: the census asks with kinds. Source of truth: the
// policy of the replay mode `RefuseOpen`, the log and `refused_since` read with SQL; docs/spec/census.md#checks
// (`read`).
#[tokio::test]
async fn blocked_open_filter_is_an_answer() {
    let mut w = World::new().await;
    w.load_map().await;
    let open = vec![Hostile::RefuseOpen, Hostile::RefuseOpen];
    let net = Server::spawn(replay(0, open)).await.unwrap();
    let read = w.relay(&url(&net, 0, "read.test"), 0, T0 - MIN).await;
    let alone = w.relay(&url(&net, 1, "alone.test"), 0, T0 - MIN).await;
    let rows = w.collect.connect(&read, T0 - MIN).await;
    w.collect.write(rows, T0 - MIN).await;
    w.start().await;
    for k in 1..=60 {
        let next = T0 + k * HALF_DAY;
        w.judge(next).await;
        w.deliveries(&[&read], next).await;
        for r in [&read, &alone] {
            assert_eq!(w.health(r).await.1, "up", "{} at {k}", r.url);
        }
    }
    w.stop().await;
    for r in [&read, &alone] {
        assert_eq!(w.refused_since(r).await, None, "{}", r.url);
        assert_eq!(w.host(r).await.refused_until, None, "{}", r.url);
        assert_eq!(w.refused(r).await.by.blocked, 0, "{}", r.url);
    }
}

// Property: a relay that closes the `read` of the census with `blocked:`, a filter that names kinds, refuses this
// installation: its health stays as it was, each refusal pauses its host and counts under `blocked`, and after 7 days
// it reads "refuses this installation" with that word, and its host waits 24 h. An answer ends the run. Source of
// truth: the answers of the tap, the health and the pause read with SQL, the `REQ`s that came;
// docs/spec/census.md#refusals.
#[tokio::test]
async fn blocked_read_refuses_this_installation() {
    let mut w = World::new().await;
    w.load_map().await;
    let net = Server::spawn(replay(1, Vec::new())).await.unwrap();
    let says = Arc::new(AtomicBool::new(false));
    let mut play = Play::pass();
    let no = says.clone();
    play.up = Box::new(move |text| match text.split('"').nth(3) {
        Some(sub) if no.load(Ordering::Relaxed) && text.starts_with(r#"["REQ""#) => {
            Up::Answer(format!(r#"["CLOSED","{sub}","blocked: not this address"]"#))
        }
        _ => Up::Pass(text.to_owned()),
    });
    let tap = Tap::play(net.addr(0), play).await;
    let address = format!("ws://no.test:{}", tap.addr.port());
    let r = w.relay(&address, 0, T0 - MIN).await;
    w.start().await;
    w.judge(T0 + HALF_DAY).await;
    assert_eq!(w.health(&r).await.1, "up");
    assert_eq!(w.refused_since(&r).await, None);

    says.store(true, Ordering::Relaxed);
    let mut k = 1;
    let mut half_days = async |w: &mut World, n: i64| {
        for _ in 0..n {
            k += 1;
            w.judge(T0 + k * HALF_DAY).await;
        }
    };
    half_days(&mut w, 3).await;
    let since = w.refused_since(&r).await.unwrap();
    assert_eq!(w.host(&r).await.refused_wait, Some(240), "60 s, doubled");
    let line = w.refusal_line(&r).await.unwrap();
    assert!(
        line.starts_with("waiting (rate limit) until ") && line.ends_with(" (blocked)"),
        "{line}"
    );
    half_days(&mut w, 15).await;
    assert_eq!(w.health(&r).await.1, "up");
    assert_eq!(w.host(&r).await.refused_wait, Some(86_400));
    let daily = format!("refuses this installation since {since} (blocked; one connection a day)");
    assert_eq!(w.refusal_line(&r).await, Some(daily));
    let by = w.refused(&r).await.by;
    assert!((10..=14).contains(&by.blocked), "one each half day: {by:?}");
    assert_eq!((by.login, by.rate, by.payment), (0, 0, 0));

    says.store(false, Ordering::Relaxed);
    half_days(&mut w, 4).await;
    w.stop().await;
    assert_eq!(w.refused_since(&r).await, None);
    assert_eq!(w.health(&r).await.1, "up");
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
