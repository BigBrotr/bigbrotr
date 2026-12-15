//! The coverage reads of collect's scheduler on `sessions FINAL` (docs/spec/collect.md#history-asks, #sessions,
//! #scheduler rule 3), as the ClickHouse user `collect`. The source of truth is a fold, written here from those
//! rules and from the merge rule of the table (`ReplacingMergeTree(ended)` on `(relay, method, id)`: the row with the
//! latest `ended` stays), of the rows that the test inserts with SQL.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, UNIX_EPOCH};

use bigbrotr_core::session::Status;
use bigbrotr_core::{Method, RelayId, Window};
use bigbrotr_store::Store;
use bigbrotr_store::coverage::Refused;
use bigbrotr_store::testkit::TempDb;

/// The time of the reads: 2026-12-09 00:00:00 UTC, in ms.
const AT: i64 = 1_796_774_400_000;
const H: i64 = 3_600_000;
const DAY: i64 = 24 * H;

/// One stored row of `sessions`, with the columns that the reads look at.
#[derive(Clone, Copy, Debug)]
struct Row {
    id: u64,
    relay: u32,
    method: &'static str,
    t_from: u64,
    t_to: u64,
    started_ms: i64,
    ended_ms: i64,
    bytes: u64,
    status: &'static str,
}

/// A closed `req` row of `relay` on `[t_from, t_to)` that started 1 h before it ended.
fn req(id: u64, relay: u32, t_from: u64, t_to: u64, ended_ms: i64, status: &'static str) -> Row {
    Row {
        id,
        relay,
        method: "req",
        t_from,
        t_to,
        started_ms: ended_ms - H,
        ended_ms,
        bytes: 1_000 + id,
        status,
    }
}

async fn insert(ch: &clickhouse::Client, r: &Row) {
    ch.query(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, bytes, tls, status) \
         SELECT ?, ?, 'anon', ?, '', ?, ?, fromUnixTimestamp64Milli(toInt64(?)), \
           fromUnixTimestamp64Milli(toInt64(?)), ?, 'none', ?",
    )
    .bind(r.id)
    .bind(r.relay)
    .bind(r.method)
    .bind(r.t_from)
    .bind(r.t_to)
    .bind(r.started_ms)
    .bind(r.ended_ms)
    .bind(r.bytes)
    .bind(r.status)
    .execute()
    .await
    .unwrap();
}

/// The rows that the merge keeps: per (relay, method, id) the one with the latest `ended`, the later insert on a tie.
fn latest(rows: &[Row]) -> Vec<Row> {
    let mut kept: HashMap<(u32, &str, u64), Row> = HashMap::new();
    for r in rows {
        let key = (r.relay, r.method, r.id);
        if kept.get(&key).is_none_or(|k| r.ended_ms >= k.ended_ms) {
            kept.insert(key, *r);
        }
    }
    kept.into_values().collect()
}

/// A `req` or `neg` session that is history: a live recovery asks up to its start, so its `t_to` is above its started
/// second (docs/spec/collect.md#history-asks: a live recovery is no history session).
fn history(r: &Row) -> bool {
    matches!(r.method, "req" | "neg") && i128::from(r.t_to) * 1000 <= i128::from(r.started_ms)
}

fn covered(rows: &[Row]) -> BTreeMap<RelayId, Vec<Window>> {
    let mut out: BTreeMap<RelayId, Vec<Window>> = BTreeMap::new();
    for r in latest(rows) {
        if history(&r) && r.status != "open" && r.t_from < r.t_to {
            out.entry(RelayId(r.relay)).or_default().push(Window {
                t_from: r.t_from,
                t_to: r.t_to,
            });
        }
    }
    for w in out.values_mut() {
        w.sort_by_key(|w| (w.t_from, w.t_to));
    }
    out
}

fn refused(rows: &[Row]) -> BTreeMap<RelayId, Vec<Refused>> {
    let mut out: BTreeMap<RelayId, Vec<(u64, i64, u64, Refused)>> = BTreeMap::new();
    for r in latest(rows) {
        let status = match r.status {
            "refused_age" => Status::RefusedAge,
            "refused_auth" => Status::RefusedAuth,
            "refused_size" => Status::RefusedSize,
            _ => continue,
        };
        if !history(&r) {
            continue;
        }
        let method = if r.method == "req" {
            Method::Req
        } else {
            Method::Neg
        };
        out.entry(RelayId(r.relay)).or_default().push((
            r.t_to,
            r.started_ms,
            r.id,
            Refused {
                status,
                method,
                t_to: r.t_to,
                started_ms: r.started_ms,
                ended_ms: r.ended_ms,
            },
        ));
    }
    out.into_iter()
        .map(|(relay, mut v)| {
            v.sort_by_key(|(t_to, started, id, _)| (*t_to, *started, *id));
            (relay, v.into_iter().map(|(_, _, _, r)| r).collect())
        })
        .collect()
}

fn served(rows: &[Row], at_ms: i64) -> BTreeMap<RelayId, u64> {
    let mut out: BTreeMap<RelayId, u64> = BTreeMap::new();
    for r in latest(rows) {
        if r.status != "open" && (at_ms - DAY..=at_ms).contains(&r.ended_ms) {
            let sum = out.entry(RelayId(r.relay)).or_default();
            *sum = sum.saturating_add(r.bytes);
        }
    }
    out
}

/// The three reads of `store` against the fold of `rows`.
async fn check(store: &Store, rows: &[Row]) {
    assert_eq!(store.covered().await.unwrap(), covered(rows));
    assert_eq!(store.refused().await.unwrap(), refused(rows));
    let at = UNIX_EPOCH + Duration::from_millis(u64::try_from(AT).unwrap());
    assert_eq!(store.served(at).await.unwrap(), served(rows, AT));
}

/// The rows of the case table: the cases of each read, and rows that a relay or a stranger could leave with odd or
/// extreme values.
fn cases() -> Vec<Row> {
    let open = |mut r: Row| {
        r.status = "open";
        r.ended_ms = 0;
        r
    };
    let mut rows = vec![
        req(1, 1, 100, 200, AT - 9 * H, "ok"),
        // Open, with no final row yet.
        Row {
            method: "neg",
            ..open(req(2, 1, 300, 400, AT - H, "open"))
        },
        // An empty window covers nothing.
        Row {
            method: "neg",
            ..req(3, 1, 500, 500, AT - 2 * H, "ok")
        },
        // Replaced: the final row of a closed row covers nothing.
        req(4, 1, 600, 700, AT - 5 * H, "ok"),
        req(4, 1, 700, 700, AT - 4 * H, "violation"),
        // Replaced: the open row by its final row.
        open(req(5, 1, 800, 900, AT - 3 * H, "open")),
        req(5, 1, 800, 900, AT - 3 * H, "interrupted"),
        // A live session that ended, and one that runs.
        Row {
            method: "live",
            t_from: 0,
            t_to: 0,
            started_ms: AT - 23 * H,
            ..req(6, 1, 0, 0, AT - 1_000, "ok")
        },
        Row {
            method: "live",
            t_from: 0,
            t_to: 0,
            started_ms: AT - 2 * H,
            ..open(req(7, 1, 0, 0, 0, "open"))
        },
        // A live recovery refused: `t_to` is `until` + 1 above its started second.
        Row {
            t_from: 1_796_772_601,
            t_to: 1_796_772_601,
            started_ms: AT - 1_800_000,
            ..req(8, 1, 0, 0, AT - 1_799_000, "refused_auth")
        },
        req(9, 1, 1_000, 1_000, AT - 6 * H, "refused_auth"),
        Row {
            method: "neg",
            ..req(10, 1, 2_000, 2_000, AT - 7 * H, "refused_size")
        },
        Row {
            method: "neg",
            ..req(11, 1, 3_000, 3_000, AT - 8 * H, "refused_age")
        },
        // Ended 24 h and 1 s before the read, and exactly 24 h before it.
        req(12, 1, 4_000, 5_000, AT - DAY - 1_000, "ok"),
        req(13, 1, 5_000, 5_500, AT - DAY, "ok"),
        // `refused` covers the stretch walked; it is no stop of history.
        req(14, 1, 6_000, 6_500, AT - 10 * H, "refused"),
        Row {
            method: "neg",
            ..req(15, 1, 7_000, 8_000, AT - 11 * H, "saturated")
        },
        // Odd and extreme values.
        Row {
            bytes: u64::MAX,
            ..req(20, 2, 10, 20, AT - H, "ok")
        },
        Row {
            method: "neg",
            bytes: u64::MAX,
            ..req(21, 2, 20, 30, AT - 2 * H, "ok")
        },
        req(22, 2, 9_000, 8_000, AT - 3 * H, "ok"),
        req(23, 2, 0, u64::MAX, AT - 4 * H, "ok"),
        Row {
            started_ms: -1_000,
            ..req(24, 2, 40, 40, AT - 5 * H, "refused_age")
        },
        req(25, 2, 50, 60, AT + 1_000, "ok"),
        // The same session id on another relay is another session.
        Row {
            method: "neg",
            ..req(1, 2, 100, 150, AT - 6 * H, "ok")
        },
        req(30, u32::MAX, 10, 20, AT - H, "ok"),
        Row {
            method: "neg",
            ..req(31, u32::MAX, 30, 30, AT - H, "refused_size")
        },
    ];
    // A refused window asked again after a probe: the same top twice, by start.
    rows.push(req(16, 1, 1_000, 1_000, AT - 30 * H, "refused_auth"));
    rows
}

// Property: per relay, the written windows of the closed history sessions, the history sessions that ended
// `refused_age`, `refused_auth` or `refused_size`, and the bytes of the sessions that ended in the 24 h up to the read,
// equal the fold of the same rows: with open, empty-window and replaced rows, a live session that ended and one that
// runs, a `refused_auth` live recovery, a session that ended 24 h and 1 s before the read, and odd values (two sums
// past `u64::MAX`, `t_from` above `t_to`, a `t_to` of `u64::MAX`, a start before 1970, an end after the read, relay
// `u32::MAX`). Read as the user `collect`, with its real grants. Source of truth: the fold above, from
// docs/spec/collect.md#history-asks, #sessions and rule 3, and docs/spec/data.md#sessions.
#[tokio::test]
async fn reads_sessions() {
    let db = TempDb::new().await;
    let rows = cases();
    // No merge until the reads ran once: each replaced row is still a part of its own.
    db.clickhouse()
        .query("SYSTEM STOP MERGES sessions")
        .execute()
        .await
        .unwrap();
    for r in &rows {
        insert(db.clickhouse(), r).await;
    }
    let collect = db.store_as("collect").await;
    check(&collect, &rows).await;

    // The fold names each case, so the reads cannot pass empty.
    let windows = covered(&rows);
    assert_eq!(
        windows[&RelayId(1)],
        [
            (100, 200),
            (800, 900),
            (4_000, 5_000),
            (5_000, 5_500),
            (6_000, 6_500),
            (7_000, 8_000)
        ]
        .map(|(t_from, t_to)| Window { t_from, t_to })
    );
    let stops: Vec<(Status, u64)> = refused(&rows)[&RelayId(1)]
        .iter()
        .map(|r| (r.status, r.t_to))
        .collect();
    assert_eq!(
        stops,
        [
            (Status::RefusedAuth, 1_000),
            (Status::RefusedAuth, 1_000),
            (Status::RefusedSize, 2_000),
            (Status::RefusedAge, 3_000)
        ]
    );
    assert_eq!(served(&rows, AT)[&RelayId(2)], u64::MAX);

    // A merge changes no answer.
    db.clickhouse()
        .query("SYSTEM START MERGES sessions")
        .execute()
        .await
        .unwrap();
    db.clickhouse()
        .query("OPTIMIZE TABLE sessions FINAL")
        .execute()
        .await
        .unwrap();
    check(&collect, &rows).await;
}

// Property: a read while final rows land gives the fold of the rows inserted before it, never a part of one row and
// never an open row as closed; a read dropped after its first poll leaves the store working. Source of truth: the
// fold of each prefix of the inserts, in the order of the test.
#[tokio::test]
async fn reads_while_sessions_close() {
    let db = TempDb::new().await;
    let opens: Vec<Row> = (0..20)
        .map(|i| Row {
            status: "open",
            ended_ms: 0,
            ..req(100 + i, 3, i * 10, i * 10 + 5, AT - H, "open")
        })
        .collect();
    db.clickhouse()
        .query("SYSTEM STOP MERGES sessions")
        .execute()
        .await
        .unwrap();
    for r in &opens {
        insert(db.clickhouse(), r).await;
    }
    let finals: Vec<Row> = (0..20)
        .map(|i| req(100 + i, 3, i * 10, i * 10 + 5, AT - H, "ok"))
        .collect();
    let collect = db.store_as("collect").await;

    let write = async {
        for r in &finals {
            insert(db.clickhouse(), r).await;
        }
    };
    let read = async {
        let mut seen = Vec::new();
        loop {
            let got = collect.covered().await.unwrap();
            let n = got.get(&RelayId(3)).map_or(0, Vec::len);
            let mut rows = opens.clone();
            rows.extend_from_slice(&finals[..n]);
            assert_eq!(got, covered(&rows));
            seen.push(n);
            if n == finals.len() {
                return seen;
            }
        }
    };
    let ((), seen) = tokio::join!(write, read);
    assert!(seen.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");

    // Dropped after its first poll: the request may be on the wire.
    let dropped = collect.covered();
    tokio::pin!(dropped);
    tokio::select! {
        biased;
        r = &mut dropped => { r.unwrap(); }
        () = std::future::ready(()) => {}
    }
    let mut rows = opens.clone();
    rows.extend_from_slice(&finals);
    check(&collect, &rows).await;
}
