use bigbrotr_census::cycle::{self, SLICE_MS};
use bigbrotr_census::judge::Judge;
use bigbrotr_census::monitor::{Check, Open, Read, ReadEnd, Subject};
use bigbrotr_core::relay_state::{Outcome, Round};
use bigbrotr_replay::Server;
use bigbrotr_store::Store;
use bigbrotr_store::evidence::Span;
use bigbrotr_store::writer::CheckRow;

use crate::cycle::{replay, url};
use crate::world::*;

/// The `open` and `read` rows of a census check of `r` at `at_ms` whose read ended with `end`.
fn check(r: &Relay, at_ms: i64, end: ReadEnd) -> [CheckRow; 2] {
    let subject = Subject {
        relay: r.id,
        host: r.host,
        at_ms,
    };
    let read = Read {
        end,
        ms: Some(1),
        events: 0,
        auth_challenge: false,
    };
    [
        Check::Open(Open::default()).row(subject),
        Check::Read(Some(read)).row(subject),
    ]
}

/// Judges the slice of `round` from `from` with `rows`, the checks of the census in it.
async fn judge(
    judge: &mut Judge,
    store: &Store,
    held: &cycle::Held,
    span: Span,
    rows: &[CheckRow],
) {
    let found = judge.read(store, &span, rows).await.unwrap();
    let decision = judge.decide(&span, &found);
    judge.write(held.lock(), decision).await.unwrap();
}

// Property: the last judged round of a relay has the time of its evidence. Only `live` rows of collect: the newest
// `last_at` of them, not the start of the slice, where the round starts; an answered check of the census beside a `live`
// row, or only an answered connection of collect: the `at` of that connection; no row: no round. In the next slice a
// check that gets no answer, beside a `live` row, is `limited`, and a relay with no row keeps its last round, as does
// each relay in a slice stored `unknown` with no row of it. Source of truth: docs/spec/nip66.md#rules (G1), docs/spec/
// census.md#health-evidence; the rows are stored in ClickHouse as collect writes them, with times written here.
#[tokio::test]
async fn evidence_time() {
    let mut w = World::new().await;
    let net = Server::spawn(replay(4, Vec::new())).await.unwrap();
    let mut relays = Vec::new();
    for (i, host) in ["live.test", "both.test", "dialed.test", "silent.test"]
        .iter()
        .enumerate()
    {
        relays.push(w.relay(&url(&net, i, host), 0, T0 - HOUR).await);
    }
    let [live, both, dialed, silent] = &relays[..] else {
        panic!("four relays");
    };
    for r in [live, both] {
        let rows = w.collect.connect(r, T0 - MIN).await;
        w.collect.write(rows, T0 - MIN).await;
    }
    let mut rows = w.collect.connect(dialed, T0 + 90_000).await;
    for r in [live, both] {
        let row = w.collect.live(r, T0).await.unwrap();
        let mut second = row.clone();
        (second.at_ms, second.last_at_ms) = (T0 + 30_000, Some(T0 + 200_000));
        rows.extend([row, second]);
    }
    w.collect.write(rows, T0 + SLICE_MS).await;

    let store = w.db.store_as("census").await;
    let held = cycle::start(&store, &w.clock, w.of).await.unwrap();
    let mut judged = Judge::default();
    let span = |round: u32, unknown| {
        let from_ms = T0 + i64::from(round - 1) * SLICE_MS;
        Span {
            round,
            from_ms,
            to_ms: from_ms + SLICE_MS,
            unknown,
        }
    };
    let round = |at_ms, outcome, evidence_ms| {
        Some(Round {
            at_ms,
            outcome,
            evidence_ms,
        })
    };
    let answered = |at_ms, evidence_ms| round(at_ms, Outcome::Answered, evidence_ms);

    let checks = check(both, T0 + 60_000, ReadEnd::Eose);
    judge(&mut judged, &store, &held, span(1, false), &checks).await;
    // The `live` row of the stand-in ends 20 s before its slice.
    assert_eq!(judged.last(live.id), answered(T0, T0 + SLICE_MS - 20_000));
    assert_eq!(judged.last(both.id), answered(T0 + 60_000, T0 + 60_000));
    assert_eq!(judged.last(dialed.id), answered(T0 + 90_000, T0 + 90_000));
    assert_eq!(judged.last(silent.id), None);

    let next = T0 + SLICE_MS;
    let row = w.collect.live(live, next).await.unwrap();
    w.collect.write(vec![row], next + SLICE_MS).await;
    let checks = check(live, next + 60_000, ReadEnd::Silent);
    judge(&mut judged, &store, &held, span(2, false), &checks).await;
    let limited = round(next + 60_000, Outcome::Limited, next + 60_000);
    assert_eq!(judged.last(live.id), limited);
    judge(&mut judged, &store, &held, span(3, true), &[]).await;
    assert_eq!(judged.last(live.id), limited);
    assert_eq!(judged.last(both.id), answered(T0 + 60_000, T0 + 60_000));
}
