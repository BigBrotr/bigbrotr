use bigbrotr_census::cycle::{self, SLICE_MS};
use bigbrotr_census::judge::Judge;
use bigbrotr_census::monitor::{Check, Open, Read, ReadEnd, Subject};
use bigbrotr_core::doc::CheckStatus;
use bigbrotr_core::pace::OwnHosts;
use bigbrotr_core::relay_state::{CheckReason, Outcome, Round};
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
    let mut judged = Judge::new(bigbrotr_core::pace::host_part(true), Default::default());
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

/// A check of `r` at `at_ms` that the pause of its host left out.
fn left_out(r: &Relay, at_ms: i64) -> [CheckRow; 1] {
    let mut row = check(r, at_ms, ReadEnd::Eose)[0].clone();
    (row.status, row.reason) = (CheckStatus::Skip, Some(CheckReason::Monitor));
    [row]
}

// judge::a_word_holds_three_intervals. Property: after a judged slice the word of a relay holds for 3 of its longest
// intervals from its newest evidence: 90 min for an answer on a host of its own; 18 h for one that is `down`. A check
// that a pause left out carries the word on by the same time from that check, and never past 3 days after the evidence.
// Hostile: a slice stored `unknown` moves nothing. Race: a relay that a user blocks between the judgement and the write
// keeps no word. Restricted: a relay with no row in the slice keeps its time. Source of truth:
// docs/spec/census.md#health-word; the times are worked out here by hand and read by SQL.
#[tokio::test]
async fn a_word_holds_three_intervals() {
    let w = World::new().await;
    let net = Server::spawn(replay(2, Vec::new())).await.unwrap();
    let up = w.relay(&url(&net, 0, "up.test"), 0, T0 - HOUR).await;
    let other = w.relay(&url(&net, 1, "other.test"), 0, T0 - HOUR).await;
    let store = w.db.store_as("census").await;
    let held = cycle::start(&store, &w.clock, w.of).await.unwrap();
    let mut judged = Judge::new(bigbrotr_core::pace::host_part(true), Default::default());
    let pg = w.db.postgres();
    // The word and its two times in ms, of a relay.
    let word = async |r: &Relay| -> (String, Option<i64>, Option<i64>) {
        let ms = |c: &str| format!("(extract(epoch FROM {c}) * 1000)::bigint");
        let sql = format!(
            "SELECT health, {}, {} FROM relay_url WHERE id = $1",
            ms("evidence_at"),
            ms("health_until")
        );
        let id = i32::try_from(r.id.0).unwrap();
        let row = pg.query_one(&sql, &[&id]).await.unwrap();
        (row.get(0), row.get(1), row.get(2))
    };
    let span = |from_ms: i64, unknown| Span {
        round: u32::try_from((from_ms - T0) / SLICE_MS + 1).unwrap(),
        from_ms,
        to_ms: from_ms + SLICE_MS,
        unknown,
    };
    let at = T0 + MIN;
    let rows = check(&up, at, ReadEnd::Eose);
    judge(&mut judged, &store, &held, span(T0, false), &rows).await;
    let answered = ("up".to_owned(), Some(at), Some(at + 90 * MIN));
    assert_eq!(word(&up).await, answered);
    assert_eq!(word(&other).await, ("unknown".to_owned(), None, None));

    let next = T0 + SLICE_MS;
    let rows = check(&up, next + MIN, ReadEnd::Eose);
    judge(&mut judged, &store, &held, span(next, true), &rows).await;
    assert_eq!(word(&up).await, answered, "a slice stored unknown");

    // A pause leaves out a check an hour later, and one on the third day.
    for (from, until) in [
        (T0 + HOUR, T0 + HOUR + MIN + 90 * MIN),
        (T0 + 71 * HOUR, at + 72 * HOUR),
    ] {
        let rows = left_out(&up, from + MIN);
        judge(&mut judged, &store, &held, span(from, false), &rows).await;
        assert_eq!(word(&up).await, ("up".to_owned(), Some(at), Some(until)));
    }

    // Three failed rounds make it `down`.
    let from = T0 + 80 * HOUR;
    for k in 0..3 {
        let from = from + k * SLICE_MS;
        let rows = check(&up, from + MIN, ReadEnd::Silent);
        judge(&mut judged, &store, &held, span(from, false), &rows).await;
    }
    let last = from + 2 * SLICE_MS + MIN;
    let down = ("down".to_owned(), Some(last), Some(last + 18 * HOUR));
    assert_eq!(word(&up).await, down);

    // A user blocks it while its slice is judged.
    let from = from + 3 * SLICE_MS;
    let rows = check(&up, from + MIN, ReadEnd::Eose);
    let found = judged
        .read(&store, &span(from, false), &rows)
        .await
        .unwrap();
    let decision = judged.decide(&span(from, false), &found);
    let block = "UPDATE relay_url SET state = 'excluded', health = 'unknown', state_at = now() WHERE id = $1";
    let id = i32::try_from(up.id.0).unwrap();
    pg.execute(block, &[&id]).await.unwrap();
    judged.write(held.lock(), decision).await.unwrap();
    assert_eq!(word(&up).await, ("unknown".to_owned(), down.1, down.2));
}

// judge::a_crowded_host_holds_longer. Property: the interval of a relay is that of its host, so with more `active`
// relays there its word holds longer, as no relay of it is checked before; a relay of another state counts for nothing.
// On a host of the user each relay is checked as if it stood alone, so its word holds no longer for the others.
// Source of truth: the table of docs/spec/census.md#host-part, with collect: 1 relay 30 min, 5 relays 60 min, 40 relays
// 7.5 h; three times each, by hand; docs/spec/collect.md#own-hosts.
#[tokio::test]
async fn a_crowded_host_holds_longer() {
    let w = World::new().await;
    let r = w.relay("wss://many.test/a", 0, T0 - HOUR).await;
    let store = w.db.store_as("census").await;
    let held = cycle::start(&store, &w.clock, w.of).await.unwrap();
    let part = bigbrotr_core::pace::host_part(true);
    let mut judged = Judge::new(part, Default::default());
    let id = i32::try_from(r.id.0).unwrap();
    for (n, more, state, holds) in [
        (0, 39, "dormant", 90 * MIN),
        (1, 4, "active", 3 * HOUR),
        (2, 35, "active", 1_350 * MIN),
        (3, 0, "active", 90 * MIN),
    ] {
        if n == 3 {
            judged = Judge::new(part, OwnHosts::new(["many.test".to_owned()]));
        }
        let add = format!(
            "INSERT INTO relay_url (url, norm_version, host, network, state, state_at, discovered_at, discovered_source) \
             SELECT 'wss://many.test/{n}-' || i, 1, r.host, r.network, '{state}', r.state_at, r.discovered_at, 'seed' \
             FROM relay_url r, generate_series(1, {more}) i WHERE r.id = {id}"
        );
        w.db.postgres().batch_execute(&add).await.unwrap();
        let from_ms = T0 + n * SLICE_MS;
        let span = Span {
            round: u32::try_from(n + 1).unwrap(),
            from_ms,
            to_ms: from_ms + SLICE_MS,
            unknown: false,
        };
        let rows = check(&r, from_ms + MIN, ReadEnd::Eose);
        judge(&mut judged, &store, &held, span, &rows).await;
        let sql = "SELECT (extract(epoch FROM health_until - evidence_at) * 1000)::bigint FROM relay_url WHERE id = $1";
        let row = w.db.postgres().query_one(sql, &[&id]).await.unwrap();
        assert_eq!(row.get::<_, i64>(0), holds, "{more} {state}");
    }
}
