//! The coverage reads of collect's scheduler on `sessions FINAL` (docs/spec/collect.md#history-asks,
//! #recovery-windows, #sessions, #scheduler rule 3), as the ClickHouse user `collect`. The source of truth is a fold,
//! written here from those rules and from the merge rule of the table (`ReplacingMergeTree(ended)` on
//! `(relay, method, id)`: the row with the latest `ended` stays), of the rows that the test inserts with SQL.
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
#[derive(Clone, Debug)]
struct Row {
    id: u64,
    relay: u32,
    method: &'static str,
    filter: String,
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
        filter: String::new(),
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
         SELECT ?, ?, 'anon', ?, ?, ?, ?, fromUnixTimestamp64Milli(toInt64(?)), \
           fromUnixTimestamp64Milli(toInt64(?)), ?, 'none', ?",
    )
    .bind(r.id)
    .bind(r.relay)
    .bind(r.method)
    .bind(&r.filter)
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
            kept.insert(key, r.clone());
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

/// The `since` of a recovery's `filter`: a member of a JSON object whose value is a JSON integer, as collect writes
/// it (`net::msg::Filter::members`).
fn since(filter: &str) -> Option<u64> {
    let v: serde_json::Value = serde_json::from_str(filter).ok()?;
    v.as_object()?.get("since")?.as_u64()
}

/// Per relay, the asked windows `[since, t_to)` of the closed live recoveries, by `t_to`, `since`, id: a live recovery
/// is the `req` row whose `t_to` is above the second of its `started` (docs/spec/collect.md#live, "The session of a
/// recovery"); a row with no `since` below its `t_to` gives none (docs/spec/collect.md#recovery-windows).
fn recoveries(rows: &[Row]) -> BTreeMap<RelayId, Vec<Window>> {
    let mut out: BTreeMap<RelayId, Vec<(u64, u64, u64)>> = BTreeMap::new();
    for r in latest(rows) {
        let recovery =
            r.method == "req" && i128::from(r.t_to) > i128::from(r.started_ms.div_euclid(1000));
        if !recovery || r.status == "open" {
            continue;
        }
        if let Some(t_from) = since(&r.filter).filter(|s| *s < r.t_to) {
            out.entry(RelayId(r.relay))
                .or_default()
                .push((r.t_to, t_from, r.id));
        }
    }
    out.into_iter()
        .map(|(relay, mut v)| {
            v.sort_unstable();
            let windows = v
                .into_iter()
                .map(|(t_to, t_from, _)| Window { t_from, t_to })
                .collect();
            (relay, windows)
        })
        .collect()
}

/// The four reads of `store` against the fold of `rows`.
async fn check(store: &Store, rows: &[Row]) {
    assert_eq!(store.covered().await.unwrap(), covered(rows));
    assert_eq!(store.refused().await.unwrap(), refused(rows));
    assert_eq!(store.recoveries().await.unwrap(), recoveries(rows));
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

/// 2026-12-09 00:00:00 UTC, in seconds.
const AT_S: u64 = 1_796_774_400;

/// A live recovery of `relay` that asked `[since, until]` and ended `status`: collect starts it in the second
/// `until`, and its row has `t_from = t_to = until + 1` (docs/spec/collect.md#live, "The session of a recovery").
fn rec(id: u64, relay: u32, since: u64, until: u64, status: &'static str) -> Row {
    let started_ms = i64::try_from(until).unwrap() * 1000 + 250;
    Row {
        id,
        relay,
        method: "req",
        filter: format!(r#"{{"since":{since},"until":{until}}}"#),
        t_from: until + 1,
        t_to: until + 1,
        started_ms,
        ended_ms: started_ms + 1_000,
        bytes: 0,
        status,
    }
}

/// The open row of `r`.
fn opened(r: &Row) -> Row {
    Row {
        status: "open",
        ended_ms: 0,
        ..r.clone()
    }
}

/// The rows of the recovery cases: the in and out rows of the read, and odd values.
fn recovery_cases() -> Vec<Row> {
    let late = rec(4, 1, AT_S - 900, AT_S - 300, "interrupted");
    vec![
        rec(1, 1, AT_S - 600, AT_S - 10, "interrupted"),
        rec(2, 1, AT_S - 7_200, AT_S - 3_600, "refused_auth"),
        // Open, with no final row yet.
        opened(&rec(3, 1, AT_S - 500, AT_S - 5, "interrupted")),
        // The open row and its final row, written twice: a retried insert.
        opened(&late),
        late.clone(),
        late,
        // The same `t_to` as id 1: by `since`.
        rec(5, 1, AT_S - 100, AT_S - 10, "interrupted"),
        // A history `req` row that covered nothing, with a `since` in its filter.
        Row {
            filter: r#"{"since":900,"until":999}"#.to_owned(),
            ..req(6, 1, 1_000, 1_000, AT - H, "refused_auth")
        },
        // A live row and a `neg` row with the shape of a recovery.
        Row {
            method: "live",
            ..rec(7, 1, AT_S - 50, AT_S - 20, "ok")
        },
        Row {
            method: "neg",
            ..rec(8, 1, AT_S - 50, AT_S - 20, "ok")
        },
        // The same session id on another relay is another session.
        rec(1, 2, AT_S - 400, AT_S - 30, "interrupted"),
        // `t_to` at `u64::MAX`.
        Row {
            t_from: u64::MAX,
            t_to: u64::MAX,
            filter: r#"{"since":5}"#.to_owned(),
            ..rec(9, 2, 0, AT_S, "interrupted")
        },
        // Started at the last ms of its second: `t_to` one above is a recovery, `t_to` on it is history.
        Row {
            started_ms: 1_796_000_000_999,
            t_from: 1_796_000_001,
            t_to: 1_796_000_001,
            ..rec(10, 2, 1_795_999_000, 1_796_000_000, "interrupted")
        },
        Row {
            started_ms: 1_796_000_000_999,
            t_from: 1_796_000_000,
            t_to: 1_796_000_000,
            ..rec(11, 2, 1_795_999_000, 1_796_000_000, "interrupted")
        },
        // Started on the first ms of its second, with `t_to` on that second: history.
        Row {
            started_ms: 1_796_000_100_000,
            t_from: 1_796_000_100,
            t_to: 1_796_000_100,
            ..rec(14, 2, 1_795_999_000, 1_796_000_100, "interrupted")
        },
        // Started before 1970: its second is -2.
        Row {
            started_ms: -1_500,
            ended_ms: 1_000,
            t_from: 1,
            t_to: 1,
            filter: r#"{"since":0,"until":0}"#.to_owned(),
            ..rec(12, 2, 0, 0, "interrupted")
        },
        rec(13, u32::MAX, AT_S - 60, AT_S - 1, "interrupted"),
    ]
}

/// Inserts `rows` with merges stopped: each replaced row is still a part of its own.
async fn insert_unmerged(db: &TempDb, rows: &[Row]) {
    db.clickhouse()
        .query("SYSTEM STOP MERGES sessions")
        .execute()
        .await
        .unwrap();
    for r in rows {
        insert(db.clickhouse(), r).await;
    }
}

async fn optimize(db: &TempDb) {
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
}

// Property: per relay, the asked windows `[since, t_to)` of the closed live recoveries, sorted by `t_to`, equal the
// fold of the inserted rows: recoveries that ended `interrupted` and `refused_auth` are in; an open recovery, a history
// `req` row with `t_from = t_to`, a `live` row and a `neg` row are out; a final row written twice gives one window;
// the same id on two relays gives two; odd values (`t_to` at `u64::MAX`, a start at the first and at the last ms of
// its second, a start before 1970, relay `u32::MAX`) read as the fold says, before and after a merge. Source of
// truth: the fold above, from docs/spec/collect.md#live ("The session of a recovery") and #recovery-windows, and the
// merge rule of docs/spec/data.md#sessions.
#[tokio::test]
async fn reads_recoveries() {
    let db = TempDb::new().await;
    let rows = recovery_cases();
    insert_unmerged(&db, &rows).await;
    assert_eq!(db.store().recoveries().await.unwrap(), recoveries(&rows));

    // The fold names each case, so the read cannot pass empty.
    let w = |t_from, t_to| Window { t_from, t_to };
    let folded = recoveries(&rows);
    assert_eq!(
        folded[&RelayId(1)],
        [
            w(AT_S - 7_200, AT_S - 3_599),
            w(AT_S - 900, AT_S - 299),
            w(AT_S - 600, AT_S - 9),
            w(AT_S - 100, AT_S - 9),
        ]
    );
    assert_eq!(
        folded[&RelayId(2)],
        [
            w(0, 1),
            w(1_795_999_000, 1_796_000_001),
            w(AT_S - 400, AT_S - 29),
            w(5, u64::MAX),
        ]
    );
    assert_eq!(folded[&RelayId(u32::MAX)], [w(AT_S - 60, AT_S)]);

    optimize(&db).await;
    assert_eq!(db.store().recoveries().await.unwrap(), recoveries(&rows));
}

// Property (race): the open row of a recovery gives no window; its final row, inserted later, gives one, also while
// the open row is still in a part of its own; reads while final rows land, and while OPTIMIZE FINAL merges, each give
// the fold of the rows inserted before them, never an open row as closed. Source of truth: the fold of each prefix of
// the inserts, in the order of the test.
#[tokio::test]
async fn recovery_final_replaces_open() {
    let db = TempDb::new().await;
    let collect = db.store_as("collect").await;
    let last = rec(1, 1, AT_S - 600, AT_S - 10, "interrupted");
    let open = opened(&last);
    insert_unmerged(&db, std::slice::from_ref(&open)).await;
    assert_eq!(collect.recoveries().await.unwrap(), BTreeMap::new());
    insert(db.clickhouse(), &last).await;
    let parts: u64 = db
        .clickhouse()
        .query("SELECT count() FROM sessions")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(parts, 2, "the open row is not merged away");
    let one = BTreeMap::from([(
        RelayId(1),
        vec![Window {
            t_from: AT_S - 600,
            t_to: AT_S - 9,
        }],
    )]);
    assert_eq!(collect.recoveries().await.unwrap(), one);

    // Closed while read.
    let finals: Vec<Row> = (0..20)
        .map(|i| rec(100 + i, 3, AT_S - 1_000 - i, AT_S - 100 + i, "interrupted"))
        .collect();
    let mut rows = vec![open, last];
    rows.extend(finals.iter().map(opened));
    for r in &rows[2..] {
        insert(db.clickhouse(), r).await;
    }
    let write = async {
        for r in &finals {
            insert(db.clickhouse(), r).await;
        }
    };
    let read = async {
        let mut seen = Vec::new();
        loop {
            let got = collect.recoveries().await.unwrap();
            let n = got.get(&RelayId(3)).map_or(0, Vec::len);
            let mut prefix = rows.clone();
            prefix.extend_from_slice(&finals[..n]);
            assert_eq!(got, recoveries(&prefix));
            seen.push(n);
            if n == finals.len() {
                return seen;
            }
        }
    };
    let ((), seen) = tokio::join!(write, read);
    assert!(seen.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");
    rows.extend(finals);

    // Read while OPTIMIZE FINAL merges the open rows away.
    let want = recoveries(&rows);
    let merge = optimize(&db);
    let read = async {
        for _ in 0..20 {
            assert_eq!(collect.recoveries().await.unwrap(), want);
            tokio::task::yield_now().await;
        }
    };
    tokio::join!(merge, read);
    assert_eq!(collect.recoveries().await.unwrap(), want);
}

// Property (hostile): a recovery row whose `filter` has no `since`, a `since` that is no JSON integer (`"x"`, `"123"`,
// 1.5, 1e3, -5, true, null, 2^64), a `since` above or at its `t_to`, a `since` only in a nested object, or a `filter`
// that is no JSON object, gives no window; the other recoveries of the relay read; no window starts at 0. Source of
// truth: the fold above, with `serde_json` as the reader of the JSON.
#[tokio::test]
async fn recovery_bad_filter() {
    let db = TempDb::new().await;
    let until = AT_S - 10;
    let t_to = until + 1;
    let bad = [
        format!(r#"{{"until":{until}}}"#),
        format!(r#"{{"since":"x","until":{until}}}"#),
        r#"{"since":"123"}"#.to_owned(),
        r#"{"since":1.5}"#.to_owned(),
        r#"{"since":1e3}"#.to_owned(),
        r#"{"since":-5}"#.to_owned(),
        r#"{"since":true}"#.to_owned(),
        r#"{"since":null}"#.to_owned(),
        r#"{"since":18446744073709551616}"#.to_owned(),
        format!(r#"{{"since":{},"until":{until}}}"#, t_to + 5),
        format!(r#"{{"since":{t_to},"until":{until}}}"#),
        r#"{"f":{"since":5}}"#.to_owned(),
        r#"[{"since":5}]"#.to_owned(),
        r#"{"since":5"#.to_owned(),
        "not json".to_owned(),
        String::new(),
    ];
    let mut rows: Vec<Row> = bad
        .into_iter()
        .zip(1..)
        .map(|(filter, id)| Row {
            filter,
            ..rec(id, 1, 0, until, "interrupted")
        })
        .collect();
    rows.push(rec(100, 1, AT_S - 600, until, "interrupted"));
    rows.push(rec(101, 1, AT_S - 7_200, AT_S - 3_600, "refused_auth"));
    insert_unmerged(&db, &rows).await;
    let collect = db.store_as("collect").await;
    let got = collect.recoveries().await.unwrap();
    assert_eq!(got, recoveries(&rows));
    assert_eq!(
        got[&RelayId(1)],
        [
            Window {
                t_from: AT_S - 7_200,
                t_to: AT_S - 3_599
            },
            Window {
                t_from: AT_S - 600,
                t_to
            }
        ]
    );
    assert!(got.values().flatten().all(|w| w.t_from > 0), "{got:?}");
}

// Property (restricted): the read runs as the SQL user `collect`, with its grants of `migrations/`, and gives the
// windows of the fold and of the admin user. Source of truth: the fold above.
#[tokio::test]
async fn recovery_read_as_collect() {
    let db = TempDb::new().await;
    let rows = recovery_cases();
    insert_unmerged(&db, &rows).await;
    let collect = db.store_as("collect").await;
    let got = collect.recoveries().await.unwrap();
    assert_eq!(got, recoveries(&rows));
    assert_eq!(got, db.store().recoveries().await.unwrap());
    assert!(!got.is_empty());
}
