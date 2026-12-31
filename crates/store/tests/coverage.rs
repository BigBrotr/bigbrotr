//! The coverage that collect's scheduler reads once from `sessions FINAL` (docs/spec/collect.md#history-asks,
//! #recovery-windows, #sessions, #scheduler rule 3) and what history received (docs/spec/flow.md#history-progress), as the
//! ClickHouse user `collect`. The source of truth is a fold, written here from those rules and from the merge rule of
//! the table (`ReplacingMergeTree(ended)` on the month of `started` and `(relay, method, id)`: the row with the latest
//! `ended` stays), of the rows that the test inserts with SQL.
#![allow(clippy::unwrap_used, clippy::panic)]

mod chain_common;
#[path = "../../replay/tests/common/rounds.rs"]
mod rounds;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::policy::Removed;
use bigbrotr_core::session::Status;
use bigbrotr_core::time::Partition;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{Access, EventId, Kind, Method, PubKey, RelayId, SessionId, Window};
use bigbrotr_store::Store;
use bigbrotr_store::coverage::{Closed, Coverage, GivenBefore, History, Refused};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::writer::SessionMethod;
use sha2::{Digest, Sha256};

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
    found: u64,
    missing: u64,
    bytes: u64,
    pages: u32,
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
        found: 10 + id,
        missing: 0,
        bytes: 1_000 + id,
        pages: u32::try_from(id % 1_000).unwrap() + 1,
        status,
    }
}

async fn insert(ch: &clickhouse::Client, r: &Row) {
    ch.query(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, found, missing, bytes, \
           pages, tls, status) \
         SELECT ?, ?, 'anon', ?, ?, ?, ?, fromUnixTimestamp64Milli(toInt64(?)), \
           fromUnixTimestamp64Milli(toInt64(?)), ?, ?, ?, ?, 'none', ?",
    )
    .bind(r.id)
    .bind(r.relay)
    .bind(r.method)
    .bind(&r.filter)
    .bind(r.t_from)
    .bind(r.t_to)
    .bind(r.started_ms)
    .bind(r.ended_ms)
    .bind(r.found)
    .bind(r.missing)
    .bind(r.bytes)
    .bind(r.pages)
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

/// The relay said something of its history: the session covers a window, or it ended by an answer of the relay
/// (docs/spec/collect.md#recovery-windows, "the first history session with an answer").
fn tells(r: &Row) -> bool {
    let answers = [
        "refused_age",
        "refused_auth",
        "refused_size",
        "violation",
        "inconsistent",
    ];
    r.t_from < r.t_to || answers.contains(&r.status)
}

/// A `req` or `neg` session that is history: a live recovery asks up to its start, so its `t_to` is above its started
/// second (docs/spec/collect.md#history-asks: a live recovery is no history session).
fn history(r: &Row) -> bool {
    matches!(r.method, "req" | "neg") && i128::from(r.t_to) * 1000 <= i128::from(r.started_ms)
}

/// The windows as one set of seconds: sorted, with no two that touch.
fn union(mut windows: Vec<Window>) -> Vec<Window> {
    windows.sort_by_key(|w| (w.t_from, w.t_to));
    let mut out: Vec<Window> = Vec::new();
    for w in windows {
        match out.last_mut() {
            Some(last) if w.t_from <= last.t_to => last.t_to = last.t_to.max(w.t_to),
            _ => out.push(w),
        }
    }
    out
}

/// What the coverage of one relay says.
#[derive(Debug, PartialEq)]
struct Said {
    covered: Vec<Window>,
    /// The windows of the sessions that asked the present state of people alone.
    present: Vec<Window>,
    /// The refused tops, each with its status and the newest start.
    refused: BTreeMap<(u8, u64), i64>,
    revisited: Option<u64>,
    /// What the revisits and the live recoveries owe.
    owed: Vec<Window>,
    top: Option<u64>,
}

impl From<History> for Said {
    fn from(h: History) -> Said {
        let of = |r: &Refused| ((u8::from(r.status), r.top), r.started_ms);
        Said {
            refused: h.refused.iter().map(of).collect(),
            top: h.top(),
            covered: h.covered(None, false),
            present: h.present(None, false),
            owed: h.owed(u64::MAX, None, false).1,
            revisited: h.revisited,
        }
    }
}

/// The fold of the rows of one relay. A row with `t_to` 0 is the end that a start gives to a session that a crash cut
/// (docs/spec/collect.md#start-stop-crash): it says nothing.
fn said(rows: &[Row], relay: u32) -> Said {
    let closed = |r: &Row| r.relay == relay && r.status != "open" && r.t_to > 0;
    let rows: Vec<Row> = latest(rows).into_iter().filter(closed).collect();
    let (present, every): (Vec<&Row>, Vec<&Row>) =
        (rows.iter().filter(|r| history(r))).partition(|r| r.filter.contains(r#""present":true"#));
    let (revisits, asks): (Vec<&Row>, Vec<&Row>) =
        (every.iter()).partition(|r| r.filter.contains(r#""revisit":true"#));
    let covers = |r: &&Row| {
        (r.t_from < r.t_to).then_some(Window {
            t_from: r.t_from,
            t_to: r.t_to,
        })
    };
    let covered = union(asks.iter().chain(&revisits).filter_map(covers).collect());
    let mut refused = BTreeMap::new();
    for r in asks.iter().chain(&present) {
        if r.filter.contains(r#""retry":true"#) {
            continue;
        }
        let status = match r.status {
            "refused_age" => Status::RefusedAge,
            "refused_auth" => Status::RefusedAuth,
            "refused_size" => Status::RefusedSize,
            _ => continue,
        };
        let newest = refused
            .entry((u8::from(status), r.t_to))
            .or_insert(r.started_ms);
        *newest = r.started_ms.max(*newest);
    }
    let first = asks
        .iter()
        .filter(|r| tells(r) && !r.filter.contains(r#""sync":true"#))
        .min_by_key(|r| (r.started_ms, r.id));
    Said {
        refused,
        revisited: revisits
            .iter()
            .filter(|r| r.t_from < r.t_to || r.filter.contains(r#""unclaimed":["#))
            .map(|r| r.t_to)
            .max(),
        owed: owed(&rows),
        top: first.map(|r| r.t_to),
        covered,
        present: union(present.iter().filter_map(covers).collect()),
    }
}

/// The seconds that a revisit or a live recovery asked, and that neither it nor a session that began after it claimed
/// (docs/spec/collect.md#owed): each second against each of `rows`, the closed ones of one relay. An audit, a walk of joined
/// kinds and a session of the present state owe nothing. A place that no session claims waits for the next probe.
fn owed(rows: &[Row]) -> Vec<Window> {
    let is = |r: &Row, note: &str| r.filter.contains(note);
    // Of two that began in the same millisecond the one with the higher id began later.
    let mut asked: Vec<(Window, (i64, u64))> = Vec::new();
    let (mut claimed, mut waits) = (Vec::new(), Vec::new());
    for r in rows {
        let began = (r.started_ms, r.id);
        let every = history(r) && !is(r, r#""present":true"#);
        let revisit = every
            && is(r, r#""revisit":true"#)
            && !is(r, r#""audit":true"#)
            && !is(r, r#""joined":"#);
        if let Some(t_from) = since(&r.filter).filter(|_| revisit || recovers(r)) {
            let t_to = r.t_to;
            asked.push((Window { t_from, t_to }, began));
        }
        if every {
            let (t_from, t_to) = (r.t_from, r.t_to);
            claimed.push((Window { t_from, t_to }, began));
            let filter: serde_json::Value = serde_json::from_str(&r.filter).unwrap_or_default();
            if let Some([t_from, t_to]) = filter["unclaimed"].as_array().map(Vec::as_slice) {
                let at = |v: &serde_json::Value| v.as_u64().unwrap();
                let (t_from, t_to) = (at(t_from), at(t_to));
                waits.push(Window { t_from, t_to });
            }
        }
    }
    let ends = asked.iter().chain(&claimed).map(|(w, _)| w).chain(&waits);
    let bounds: BTreeSet<u64> = ends.flat_map(|w| [w.t_from, w.t_to]).collect();
    let bounds: Vec<u64> = bounds.into_iter().collect();
    let last = |of: &[(Window, (i64, u64))], s| {
        let of = of.iter().filter(|(w, _)| w.contains(s));
        of.map(|(_, began)| *began).max()
    };
    let parts = bounds.windows(2).filter(|p| {
        last(&asked, p[0]) > last(&claimed, p[0]) && !waits.iter().any(|w| w.contains(p[0]))
    });
    let parts = parts.map(|p| Window {
        t_from: p[0],
        t_to: p[1],
    });
    union(parts.collect())
}

/// A live recovery is the `req` row whose `t_to` is above the second of its `started` (docs/spec/collect.md#live, "The
/// session of a recovery").
fn recovers(r: &Row) -> bool {
    r.method == "req" && i128::from(r.t_to) > i128::from(r.started_ms.div_euclid(1000))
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

/// The coverage that `store` reads at `AT`.
async fn coverage(store: &Store) -> Coverage {
    store.coverage(time(AT)).await.unwrap()
}

/// `coverage` against the fold of `rows`: of each relay of the rows, and of one that has none, and the bytes served up
/// to `at_ms` and to 2 s after it. The later time is asked of a copy: an answer drops the sessions that have left its day,
/// as the clock of collect goes forward, and the next step of a test asks `at_ms` again.
fn agrees(coverage: &mut Coverage, rows: &[Row], at_ms: i64) {
    holds(coverage, rows, at_ms);
    for relay in rows.iter().map(|r| r.relay).collect::<BTreeSet<u32>>() {
        let got = Said::from(coverage.of(RelayId(relay), []));
        assert_eq!(got.owed, said(rows, relay).owed, "relay {relay}");
    }
}

/// As `agrees`, for a coverage that got its sessions as they ended and not as they began: more can be owed, never less.
fn holds(coverage: &mut Coverage, rows: &[Row], at_ms: i64) {
    let relays: BTreeSet<u32> = rows.iter().map(|r| r.relay).chain([9_999]).collect();
    for relay in relays {
        let got = Said::from(coverage.of(RelayId(relay), []));
        let mut want = said(rows, relay);
        for w in std::mem::take(&mut want.owed) {
            let has = |o: &Window| o.t_from <= w.t_from && w.t_to <= o.t_to;
            assert!(got.owed.iter().any(has), "relay {relay}: {w:?} of {got:?}");
        }
        let owed = Vec::new();
        assert_eq!(Said { owed, ..got }, want, "relay {relay}");
    }
    assert_eq!(coverage.served(time(at_ms)), served(rows, at_ms));
    let after = at_ms + 2_000;
    assert_eq!(coverage.clone().served(time(after)), served(rows, after));
}

/// The coverage that `store` reads against the fold of `rows`.
async fn check(store: &Store, rows: &[Row]) {
    agrees(&mut coverage(store).await, rows, AT);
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
    // Refused before a login that asks the same window again: it stops nothing.
    rows.push(Row {
        filter: r#"{"since":1400,"until":1499,"retry":true}"#.to_owned(),
        ..req(17, 1, 1_500, 1_500, AT - 5 * H, "refused_auth")
    });
    // The present state of people: apart from what the others covered, but a refusal counts as any other.
    let present = |r: Row| Row {
        filter: r#"{"kept":[[0,0],[3,3],[10002,10002]],"present":true}"#.to_owned(),
        ..r
    };
    rows.extend([
        present(req(18, 1, 10, 90, AT - 40 * H, "ok")),
        present(req(19, 1, 90, 120, AT - 3 * H, "ok")),
        present(req(32, 1, 5, 5, AT - 4 * H, "refused_age")),
        present(req(33, 3, 10, 20, AT - 4 * H, "ok")),
    ]);
    // A window that the operator asked, before history asked its first one: a part of the history of the relay, but not
    // its top.
    rows.push(Row {
        filter: r#"{"sync":true}"#.to_owned(),
        ..req(34, 6, 200, 300, AT - 6 * H, "ok")
    });
    rows.push(req(35, 6, 700, 800, AT - 5 * H, "ok"));
    rows
}

// Property: per relay, the union of the written windows of the closed history sessions, apart from it that of those that
// asked the present state of people alone (`"present":true`), which give the relay no top, the tops that `refused_age`,
// `refused_auth` or `refused_size` ended, each with its newest start, but for a refusal whose window is asked again
// with a key (`"retry":true`), what its revisits owe, the top of the first history session with an answer that is no window
// of the operator (`"sync":true`), and the bytes of the sessions that ended in the 24 h up to the read and to 2 s after it, equal the fold of the same rows: with open, empty-window and
// replaced rows, a live session that ended and one that runs, a `refused_auth` live recovery, a session that ended 24 h
// and 1 s before the read, and odd values (two sums past `u64::MAX`, `t_from` above `t_to`, a `t_to` of `u64::MAX`, a
// start before 1970, an end after the read, relay `u32::MAX`). Read as the user `collect`, with its real grants. Source
// of truth: the fold above, from docs/spec/collect.md#history-asks, #auth, #sessions and rule 3, and
// docs/spec/data.md#sessions.
#[tokio::test]
async fn reads_sessions() {
    let db = TempDb::new().await;
    let mut rows = cases();
    // A revisit that claimed nothing and a session that claims what it asked began in one millisecond. The higher id began
    // later, so relay 7 owes nothing and relay 8 owes it all.
    let revisit = |id: u64, relay: u32| Row {
        filter: r#"{"since":200,"until":299,"revisit":true}"#.to_owned(),
        ..req(id, relay, 300, 300, AT - 2 * H, "interrupted")
    };
    rows.extend([
        revisit(36, 7),
        req(37, 7, 200, 300, AT - 2 * H, "ok"),
        req(38, 8, 200, 300, AT - 2 * H, "ok"),
        revisit(39, 8),
    ]);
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
    let first = said(&rows, 1);
    assert_eq!(
        first.covered,
        [
            (100, 200),
            (800, 900),
            (4_000, 5_500),
            (6_000, 6_500),
            (7_000, 8_000)
        ]
        .map(|(t_from, t_to)| Window { t_from, t_to })
    );
    let refused = [
        ((Status::RefusedAuth, 1_000), AT - 7 * H),
        ((Status::RefusedSize, 2_000), AT - 8 * H),
        ((Status::RefusedAge, 3_000), AT - 9 * H),
        ((Status::RefusedAge, 5), AT - 5 * H),
    ];
    let present = Window {
        t_from: 10,
        t_to: 120,
    };
    assert_eq!(first.present, [present]);
    assert_eq!(said(&rows, 3).top, None);
    assert_eq!(
        first.refused,
        BTreeMap::from(refused.map(|((s, top), at)| ((u8::from(s), top), at)))
    );
    assert_eq!(first.top, Some(1_000));
    let asked = said(&rows, 6);
    assert_eq!((asked.covered.len(), asked.top), (2, Some(800)));
    let left = Window {
        t_from: 200,
        t_to: 300,
    };
    assert_eq!([7, 8].map(|r| said(&rows, r).owed), [vec![], vec![left]]);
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
            let mut got = coverage(&collect).await;
            let n = got.of(RelayId(3), []).covered(None, false).len();
            let mut rows = opens.clone();
            rows.extend_from_slice(&finals[..n]);
            agrees(&mut got, &rows, AT);
            seen.push(n);
            if n == finals.len() {
                return seen;
            }
        }
    };
    let ((), seen) = tokio::join!(write, read);
    assert!(seen.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");

    // Dropped after its first poll: the request may be on the wire.
    let dropped = collect.coverage(time(AT));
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

/// The rows of `sessions`, as the engine holds them before a merge.
async fn stored(db: &TempDb) -> Vec<Row> {
    #[derive(clickhouse::Row, serde::Deserialize)]
    struct Stored {
        id: u64,
        relay: u32,
        method_word: String,
        filter: String,
        t_from: u64,
        t_to: u64,
        started_ms: i64,
        ended_ms: i64,
        bytes: u64,
        status_word: String,
    }
    /// The word of `Row` with the text `word`.
    fn of(word: &str) -> &'static str {
        let words = [
            "live",
            "req",
            "neg",
            "open",
            "ok",
            "interrupted",
            "inconsistent",
            "violation",
            "refused_age",
            "refused_auth",
            "refused_size",
        ];
        words.into_iter().find(|w| *w == word).unwrap()
    }
    db.clickhouse()
        .query(
            "SELECT id, relay, toString(method) AS method_word, filter, t_from, t_to, \
               toUnixTimestamp64Milli(started) AS started_ms, toUnixTimestamp64Milli(ended) AS ended_ms, bytes, \
               toString(status) AS status_word FROM sessions",
        )
        .fetch_all::<Stored>()
        .await
        .unwrap()
        .into_iter()
        .map(|r| Row {
            id: r.id,
            relay: r.relay,
            method: of(&r.method_word),
            filter: r.filter,
            t_from: r.t_from,
            t_to: r.t_to,
            started_ms: r.started_ms,
            ended_ms: r.ended_ms,
            found: 0,
            missing: 0,
            bytes: r.bytes,
            pages: 0,
            status: of(&r.status_word),
        })
        .collect()
}

mod ram {
    use bigbrotr_core::RelayId;
    use bigbrotr_core::session::Status;
    use bigbrotr_replay::fixtures::synthetic;
    use bigbrotr_store::chain::{COLD_QUOTA_MAX, Item};
    use bigbrotr_store::dedupe::Seen;
    use bigbrotr_store::ops::prune::{self, History, Month};
    use bigbrotr_store::testkit::TempDb;
    use bigbrotr_store::writer::{Acked, Change, SessionMethod, SessionRow, Stream};
    use proptest::prelude::*;
    use proptest::strategy::ValueTree;
    use proptest::test_runner::{Config, RngSeed, TestRunner};

    use super::chain_common::{CLOCK0, Run, known_copy, month_event, month_starts, permit};
    use super::{agrees, holds, rounds, stored, time};

    const RELAYS: usize = 3;
    /// The months of the copies: one that is hot at `CLOCK0`, one that is cold and that the prunes remove.
    const MONTHS: [u32; 2] = [202_612, 202_305];

    /// A session: a window of hours before `CLOCK0`, or a recovery that asked it at its end.
    #[derive(Clone, Debug)]
    struct Draw {
        relay: usize,
        method: SessionMethod,
        recovery: bool,
        /// What its `filter` says of it.
        mark: &'static str,
        /// The hours of the asked window, and how many of them the session covers from the top.
        top: u64,
        hours: u64,
        reached: u64,
        status: Status,
        bytes: u64,
        /// Its relay sends a cold row while it is open: its final row waits for that row (docs/spec/flow.md#epoch).
        cold: bool,
    }

    /// A session of history of `relay` that covers its window; `cold` as in `Draw`.
    fn covering(relay: usize, cold: bool) -> Draw {
        Draw {
            relay,
            method: SessionMethod::Req,
            recovery: false,
            mark: "",
            top: 30,
            hours: 4,
            reached: 4,
            status: Status::Ok,
            bytes: 7,
            cold,
        }
    }

    /// What stops a step of the run.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Stop {
        /// The acknowledgement of its epoch.
        Ack,
        /// The end of the process while this step of the chain is refused, so with no acknowledgement.
        Kill(&'static str),
        Prune,
    }

    fn draw() -> impl Strategy<Value = Draw> {
        let status = prop::sample::select(vec![
            Status::Ok,
            Status::Ok,
            Status::Interrupted,
            Status::Violation,
            Status::Inconsistent,
            Status::RefusedAge,
            Status::RefusedAuth,
            Status::RefusedSize,
        ]);
        let method = prop::sample::select(vec![
            SessionMethod::Req,
            SessionMethod::Req,
            SessionMethod::Neg,
            SessionMethod::Live,
        ]);
        let mark = prop::sample::select(vec![
            "",
            r#","revisit":true"#,
            r#","kept":[[0,0],[3,3]],"present":true"#,
        ]);
        (
            (0..RELAYS, method, prop::bool::weighted(0.3), mark),
            (1..40_u64, 1..8_u64, 0..=8_u64),
            (status, 0..1_000_u64, prop::bool::weighted(0.2)),
        )
            .prop_map(
                |(
                    (relay, method, recovery, mark),
                    (top, hours, reached),
                    (status, bytes, cold),
                )| {
                    Draw {
                        relay,
                        method,
                        // No recovery asks the present state.
                        recovery: recovery
                            && method == SessionMethod::Req
                            && !mark.contains("present"),
                        mark,
                        top,
                        hours,
                        reached,
                        status,
                        bytes,
                        cold,
                    }
                },
            )
    }

    /// The sessions that a step opens, each with whether it closes in the same step; a later step closes the others.
    fn step() -> impl Strategy<Value = (Vec<(Draw, bool)>, Stop)> {
        let stop = prop_oneof![
            6 => Just(Stop::Ack),
            1 => Just(Stop::Kill("sessions")),
            2 => Just(Stop::Kill("batch")),
            1 => Just(Stop::Prune),
        ];
        (prop::collection::vec((draw(), any::<bool>()), 1..6), stop)
    }

    /// The final row of session `id`, as collect writes it (docs/spec/collect.md#sessions, #live).
    fn final_row(d: &Draw, id: u64, relay: RelayId) -> SessionRow {
        let hour = |h: u64| u64::try_from(CLOCK0 / 1_000).unwrap() - h * 3_600;
        let (since, end) = (hour(d.top + d.hours), hour(d.top));
        let started_ms = i64::try_from(end).unwrap() * 1_000 + 250;
        let (t_from, t_to) = match (d.method, d.recovery) {
            (SessionMethod::Live, _) => (0, 0),
            (_, true) => (end + 1, end + 1),
            _ => (hour(d.top + d.hours.min(d.reached)), end),
        };
        let until = if d.recovery { end } else { end - 1 };
        let mark = d.mark;
        SessionRow {
            method: d.method,
            filter: format!(r#"{{"since":{since},"until":{until}{mark}}}"#),
            started_ms,
            ended_ms: started_ms + 60_000,
            bytes: d.bytes,
            ..super::chain_common::session(id, relay, t_from, t_to, d.status)
        }
    }

    /// `row` while its session runs.
    fn open_row(row: &SessionRow) -> SessionRow {
        SessionRow {
            t_from: 0,
            t_to: 0,
            ended_ms: 0,
            bytes: 0,
            status: Status::Open,
            ..row.clone()
        }
    }

    // coverage::ram_equals_sessions. Property: the coverage in RAM, one read at the start and then the closed sessions
    // that the chain gives with each acknowledgement, says what the read of `sessions FINAL` and the fold of its rows say at
    // each stop, and owes no less: random sessions of history, revisits, live recoveries and live sessions of three relays, which open
    // and close in the same epoch or in a later one, some held in the chain by a cold row of their relay. A process
    // that ends while the chain is refused at the `sessions` insert or at its transaction had in RAM what the last
    // acknowledgement gave and nothing of the epoch in flight, also when its rows are in the record; the start repair
    // and the read of the next process then give the record again. A prune of the month of the cold rows changes
    // nothing. Source of truth: the rows of `sessions` read with SQL of this test and the fold of this file.
    #[tokio::test]
    async fn ram_equals_sessions() {
        let db = TempDb::without_fsync().await;
        let relays = super::chain_common::relays(&db, RELAYS + 1).await;
        let starts = month_starts(&db, &MONTHS).await;
        let base = synthetic(1).remove(0);
        let mut draws = TestRunner::new(Config {
            rng_seed: RngSeed::Fixed(rounds::seed()),
            ..Config::default()
        });
        let steps = step();
        let mut run = Run::start(&db, CLOCK0, COLD_QUOTA_MAX).await;
        let at = time(CLOCK0);
        let mut ram = db.store().coverage(at).await.unwrap();
        let mut open: Vec<SessionRow> = Vec::new();
        let (mut events, mut kills, mut prunes, mut behind) = (0, 0, 0, 0);
        let rounds = rounds::rounds(40);
        for (n, id) in (0..rounds).zip((1_000_u64..).step_by(10)) {
            let (mut draws, mut stop) = steps.new_tree(&mut draws).unwrap().current();
            // A run can draw none of them: one of each is sure. The session that gives relay 0 its top waits for no cold
            // row: a kill in the next step would lose it.
            if n == 0 {
                stop = Stop::Ack;
                draws.extend([(covering(0, false), true), (covering(1, true), true)]);
            } else if n == rounds / 3 && kills == 0 {
                stop = Stop::Kill("batch");
            } else if n == rounds / 2 && prunes == 0 {
                stop = Stop::Prune;
            }
            let at_step = format!("step {n}: {draws:?} {stop:?}");
            let before = stored(&db).await;
            // The ids of the last table that an epoch refused there writes: a merge changes no count of ids.
            let ids_of = async |refused: &str| {
                let table = if refused == "batch" {
                    "sessions"
                } else {
                    "sightings"
                };
                let sql = format!("SELECT uniqExact(id) FROM {table}");
                super::chain_common::ch_count(&db, &sql).await
            };

            let mut copy = async |month: usize, relay: RelayId, recv: i64| {
                events += 1;
                let e = month_event(&base, starts[month], events, 10);
                run.send(Item::Copy(known_copy(&e, relay, recv), Seen::New, permit()))
                    .await;
            };
            // The sign that the epoch in flight has passed its `sightings` step.
            copy(0, relays[RELAYS], CLOCK0).await;
            let mut ends = std::mem::take(&mut open);
            for (k, (d, closes)) in (0..).zip(&draws) {
                let row = final_row(d, id + k, relays[d.relay]);
                if d.cold {
                    copy(1, row.relay, row.started_ms + 1).await;
                }
                let first = open_row(&row);
                run.send(Item::Session(first, Stream::History, Change::Keep))
                    .await;
                (if *closes { &mut ends } else { &mut open }).push(row);
            }
            for row in ends {
                run.send(Item::Session(row, Stream::History, Change::Keep))
                    .await;
            }
            run.send(Item::Watermark(CLOCK0)).await;

            if let Stop::Kill(refused) = stop {
                kills += 1;
                let written = ids_of(refused).await;
                super::chain_common::refuse(&db, refused).await;
                let due = run.deadline().await;
                run.clock.set(due);
                // The epoch is at the refused step.
                while ids_of(refused).await == written {
                    tokio::task::yield_now().await;
                }
                assert!(run.acked.try_recv().is_err(), "{at_step}");
                holds(&mut ram, &before, CLOCK0);
                let now = run.clock.now();
                run.crash().await;
                super::chain_common::allow(&db, refused).await;
                let mut w = db.writer().await;
                w.complete_journal().await.unwrap();
                w.close_open_sessions().await.unwrap();
                open.clear();
                run = Run::start(&db, now, COLD_QUOTA_MAX).await;
                ram = db.store().coverage(at).await.unwrap();
            } else {
                // Some epochs come late enough for the cold rows of the ones before.
                let due = run.deadline().await;
                run.epoch_at(due + i64::from(n % 3) * 200_000).await;
                while let Ok(Acked { closed, .. }) = run.acked.try_recv() {
                    closed.iter().for_each(|s| ram.add(s));
                }
            }
            if stop == Stop::Prune {
                prunes += 1;
                prune::before(
                    db.store(),
                    Month::parse("2023-06").unwrap(),
                    History::LiveOnly,
                    Some("2023-06"),
                    false,
                )
                .await
                .unwrap();
            }
            let rows = stored(&db).await;
            behind += usize::from(!run.cold.borrow().relays.is_empty());
            holds(&mut ram, &rows, CLOCK0);
            let mut read = db.store().coverage(at).await.unwrap();
            agrees(&mut read, &rows, CLOCK0);
        }
        assert!(kills > 0 && prunes > 0);
        assert!(behind > 0, "no final row waited for a cold row");
        assert!(ram.of(relays[0], []).top().is_some());
    }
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
        found: 0,
        missing: 0,
        bytes: 0,
        pages: 0,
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
            ..rec(9, 3, 0, AT_S, "interrupted")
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

// Property: per relay, what the closed live recoveries asked, `[since, t_to)`, and no later session claimed equals the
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
    check(db.store(), &rows).await;

    // The fold names each case, so the read cannot pass empty.
    let w = |t_from, t_to| Window { t_from, t_to };
    assert_eq!(
        said(&rows, 1).owed,
        [w(AT_S - 7_200, AT_S - 3_599), w(AT_S - 900, AT_S - 9)]
    );
    assert_eq!(
        said(&rows, 2).owed,
        [
            w(0, 1),
            w(1_795_999_000, 1_796_000_001),
            w(AT_S - 400, AT_S - 29),
        ]
    );
    assert_eq!(said(&rows, 3).owed, [w(5, u64::MAX)]);
    assert_eq!(said(&rows, u32::MAX).owed, [w(AT_S - 60, AT_S)]);

    optimize(&db).await;
    check(db.store(), &rows).await;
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
    let owed = |coverage: &Coverage, relay| {
        let of = coverage.of(RelayId(relay), []);
        of.owed(u64::MAX, None, false).1
    };
    assert_eq!(owed(&coverage(&collect).await, 1), []);
    insert(db.clickhouse(), &last).await;
    let parts: u64 = db
        .clickhouse()
        .query("SELECT count() FROM sessions")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(parts, 2, "the open row is not merged away");
    let one = Window {
        t_from: AT_S - 600,
        t_to: AT_S - 9,
    };
    assert_eq!(owed(&coverage(&collect).await, 1), [one]);

    // Closed while read.
    let finals: Vec<Row> = (0..20)
        .map(|i| {
            let until = AT_S - 1_000 * i - 500;
            rec(100 + i, 3, until - 100, until, "interrupted")
        })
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
            let mut got = coverage(&collect).await;
            let n = owed(&got, 3).len();
            let mut prefix = rows.clone();
            prefix.extend_from_slice(&finals[..n]);
            agrees(&mut got, &prefix, AT);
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
    let merge = optimize(&db);
    let read = async {
        for _ in 0..20 {
            check(&collect, &rows).await;
            tokio::task::yield_now().await;
        }
    };
    tokio::join!(merge, read);
    check(&collect, &rows).await;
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
    check(&collect, &rows).await;
    let got = coverage(&collect).await.of(RelayId(1), []);
    let got = got.owed(u64::MAX, None, false).1;
    assert_eq!(
        got,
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
}

/// The id of test number `n`: its first byte, so ids sort by `n`.
fn held_id(n: u8) -> [u8; 32] {
    let mut id = [0; 32];
    id[0] = n;
    id
}

/// A sighting of id `n` on `relay` by `method`, from source `src` (0: this installation; N: an import).
async fn sight(db: &TempDb, n: u8, created_at: u64, kind: u16, relay: u32, method: &str, src: u16) {
    db.clickhouse()
        .query(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT ?, unhex(?), ?, ?, ?, fromUnixTimestamp64Milli(toInt64(?)), 20796, ?",
        )
        .bind(created_at)
        .bind(hex::encode(held_id(n)))
        .bind(relay)
        .bind(method)
        .bind(src)
        .bind(i64::try_from(created_at).unwrap() * 1000 + 500)
        .bind(kind)
        .execute()
        .await
        .unwrap();
}

// Property: `given_in` names each relay that gave this installation an id of the asked months, once for each, whatever the
// method and the kind: at the first and at the last second of a month, before 2020, and from 2040, also above 32 bits. It
// leaves out an imported sighting and a month that was not asked. Source of truth: the rows written here and the calendar,
// by hand.
#[tokio::test]
async fn given_in_names_the_relays_of_each_month() {
    const NOV_2023: u64 = 1_698_796_800;
    const DEC_2023: u64 = 1_701_388_800;
    const Y2020: u64 = 1_577_836_800;
    const Y2040: u64 = 2_208_988_800;
    let db = TempDb::new().await;
    for (n, created_at, kind, relay, method, src) in [
        (1, NOV_2023, 1, ASKED, "req", 0),
        (2, NOV_2023 + 60, 1, ASKED, "live", 0),
        (3, DEC_2023 - 1, 1059, OTHER_B, "neg_auth", 0),
        (4, NOV_2023, 1, OTHER_C, "import", 3),
        (5, Y2020 - 1, 1, OTHER_B, "neg", 0),
        (6, Y2020, 1, OTHER_C, "req", 0),
        (7, Y2040, 1, OTHER_C, "req", 0),
        (8, u64::from(u32::MAX) + 5, 1, ASKED, "req", 0),
        (9, DEC_2023, 1, OTHER_C, "req", 0),
    ] {
        sight(&db, n, created_at, kind, relay, method, src).await;
    }
    let of = |relay: u32, at: u64| (RelayId(relay), Partition::of(at));
    let [nov, dec] = [NOV_2023, DEC_2023].map(Partition::of);
    let given = async |months: &[Partition]| {
        let mut rows = db.store().given_in(months).await.unwrap();
        rows.sort_unstable();
        rows
    };
    let mut want = [
        of(ASKED, NOV_2023),
        of(ASKED, Y2040),
        of(OTHER_B, 0),
        of(OTHER_B, NOV_2023),
        of(OTHER_C, Y2040),
    ];
    want.sort_unstable();
    let outside = [Partition::BEFORE_2020, Partition::FROM_2040, nov];
    assert_eq!(given(&outside).await, want);
    assert_eq!(given(&[dec]).await, [of(OTHER_C, DEC_2023)]);
    let feb = Partition::of(Y2020 + 40 * 86_400);
    assert_eq!(given(&[feb]).await, []);
}

/// The relay asked, the two other relays and an import pseudo relay of the held-elsewhere tests.
const ASKED: u32 = 7;
const OTHER_B: u32 = 8;
const OTHER_C: u32 = 9;
const IMPORT: u32 = 10;
/// The window of the held-elsewhere tests: one day.
const HELD_FROM: u64 = 1_796_688_000;
const HELD_TO: u64 = HELD_FROM + 86_400;

// Property: `given_by` gives the kind of each id asked that the relay gave this installation, once whatever the number
// of its methods and epochs, and no other id of its second: not of another relay, not of an import, none that is not
// asked, none that the relay gave first after the instant asked. One that only an authenticated session got is in the
// answer to such a session alone. 10,001 ids of as many seconds need two statements.
// Read as the SQL user `collect`. Source of truth: the rows by hand (`sight` writes each half a second after its
// `created_at`).
#[tokio::test]
async fn ids_that_a_relay_gave_by_an_instant() {
    let db = TempDb::new().await;
    let t = HELD_FROM;
    sight(&db, 1, t, 1, ASKED, "live", 0).await;
    sight(&db, 1, t, 1, ASKED, "req", 0).await;
    sight(&db, 2, t, 1059, ASKED, "neg", 0).await;
    sight(&db, 3, t, 7, ASKED, "live", 0).await;
    sight(&db, 4, t, 1, OTHER_B, "live", 0).await;
    sight(&db, 5, t + 1, 1, ASKED, "import", 1).await;
    sight(&db, 6, t + 10_100, 30_023, ASKED, "req", 0).await;
    let id = |n| EventId(held_id(n));
    let mut asked = vec![(t, id(1)), (t, id(2)), (t, id(4)), (t + 1, id(5))];
    asked.extend((100..10_100).map(|n| (t + n, id(9))));
    asked.push((t + 10_100, id(6)));
    let collect = db.store_as("collect").await;
    let relay = RelayId(ASKED);
    let given_ms = |at: u64| i64::try_from(at).unwrap() * 1_000 + 500;
    let want = [
        (t, id(1), Kind(1)),
        (t, id(2), Kind(1059)),
        (t + 10_100, id(6), Kind(30_023)),
    ];
    for (by_ms, n) in [
        (given_ms(t + 10_100), 3),
        (given_ms(t + 10_100) - 1, 2),
        (given_ms(t), 2),
        (given_ms(t) - 1, 0),
        (0, 0),
    ] {
        let got = collect
            .given_by(relay, &asked, by_ms, Access::Anon)
            .await
            .unwrap();
        assert_eq!(got, want[..n], "{by_ms}");
    }
    sight(&db, 3, t, 7, ASKED, "live_auth", 0).await;
    sight(&db, 7, t, 1, ASKED, "live_auth", 0).await;
    sight(&db, 7, t, 1, ASKED, "neg_auth", 0).await;
    let closed = [(t, id(3)), (t, id(7))];
    let both = [(t, id(3), Kind(7)), (t, id(7), Kind(1))];
    for (access, n) in [(Access::Anon, 1), (Access::Auth, 2)] {
        let got = collect.given_by(relay, &closed, i64::MAX, access).await;
        assert_eq!(got.unwrap(), both[..n], "{access:?}");
    }
    let none = collect
        .given_by(relay, &[], i64::MAX, Access::Anon)
        .await
        .unwrap();
    assert!(none.is_empty());
}

// Property: the ids held elsewhere for `relay` and a window are the ids of the window that this installation got from
// other relays (`src = 0`) and never from `relay`, each with its kind, `created_at` and the number of relays that gave
// it, the most replicated first, at most the count asked; an import is no copy, no id is of the restricted set or of
// a replaceable or addressable kind, and both ends of the window follow `[from, to)`. Read as the SQL user `collect`, with its real grants. Source
// of truth: the count by hand in the comments, from docs/spec/collect.md#spot-checks ("absence of ids held elsewhere")
// and #restricted, rule 1.
#[tokio::test]
async fn held_elsewhere_counts_by_hand() {
    let db = TempDb::new().await;
    let t = HELD_FROM + 3_600;
    // Id 1: on the relay asked and on one other: the relay gave it, so it is no id held elsewhere.
    sight(&db, 1, t, 1, ASKED, "live", 0).await;
    sight(&db, 1, t, 1, OTHER_B, "req", 0).await;
    // Id 2: on two others, one of them by two methods: 2 relays.
    sight(&db, 2, t + 1, 1, OTHER_B, "live", 0).await;
    sight(&db, 2, t + 1, 1, OTHER_B, "req", 0).await;
    sight(&db, 2, t + 1, 1, OTHER_C, "neg", 0).await;
    // Id 3: on one other, at the first second of the window: 1 relay.
    sight(&db, 3, HELD_FROM, 7, OTHER_C, "live", 0).await;
    // Id 4: on one other, and an import of it on another relay: the import is no copy, 1 relay.
    sight(&db, 4, t + 2, 29_999, OTHER_B, "req", 0).await;
    sight(&db, 4, t + 2, 29_999, OTHER_C, "import", 1).await;
    // Id 5: only in an import, on the relay of the import: no copy at all.
    sight(&db, 5, t + 3, 1, IMPORT, "import", 1).await;
    // Id 6: an import says that the relay asked had it; this installation got it only from another relay. The relay's
    // local set holds what it served to this installation (`src = 0`), so the id is held elsewhere: 1 relay.
    sight(&db, 6, t + 4, 1, ASKED, "import", 2).await;
    sight(&db, 6, t + 4, 1, OTHER_B, "live", 0).await;
    // Ids 7 and 8: kinds 1059 and 4 on both others: the restricted set, never sampled.
    sight(&db, 7, t + 5, 1059, OTHER_B, "live", 0).await;
    sight(&db, 7, t + 5, 1059, OTHER_C, "live", 0).await;
    sight(&db, 8, t + 6, 4, OTHER_B, "live", 0).await;
    // Ids 11 to 16: on both others, of the kinds at the ends of the ranges whose newest version alone a relay keeps.
    for (n, kind) in (11..).zip([0, 3, 10_000, 19_999, 30_000, 39_999]) {
        sight(&db, n, t + 7, kind, OTHER_B, "live", 0).await;
        sight(&db, n, t + 7, kind, OTHER_C, "live", 0).await;
    }
    // Ids 9 and 10: one second before the window and its end second.
    sight(&db, 9, HELD_FROM - 1, 1, OTHER_B, "live", 0).await;
    sight(&db, 10, HELD_TO, 1, OTHER_C, "live", 0).await;
    let collect = db.store_as("collect").await;
    let window = Window {
        t_from: HELD_FROM,
        t_to: HELD_TO,
    };
    let got = collect
        .held_elsewhere(RelayId(ASKED), window, 100, 5)
        .await
        .unwrap();
    let rows: Vec<(u8, u16, u64, u32)> = got
        .iter()
        .map(|h| (h.id.0[0], h.kind.0, h.created_at, h.copies))
        .collect();
    // Id 2 first (2 relays), then ids 3, 4 and 6 (1 relay each) in the order of the seed.
    assert_eq!(rows[0], (2, 1, t + 1, 2));
    let mut ones = rows[1..].to_vec();
    ones.sort_unstable();
    assert_eq!(
        ones,
        [
            (3, 7, HELD_FROM, 1),
            (4, 29_999, t + 2, 1),
            (6, 1, t + 4, 1)
        ]
    );
    // At most the count asked: the most replicated first.
    let one = collect
        .held_elsewhere(RelayId(ASKED), window, 1, 5)
        .await
        .unwrap();
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].id.0[0], 2);
    // From relay C: id 1 (the relay asked and B: 2 relays); id 4, whose import on C is no copy that C gave (1 relay);
    // id 6 (1 relay). C gave ids 2 and 3.
    let from_c: Vec<(u8, u32)> = collect
        .held_elsewhere(RelayId(OTHER_C), window, 100, 5)
        .await
        .unwrap()
        .iter()
        .map(|h| (h.id.0[0], h.copies))
        .collect();
    assert_eq!(from_c[0], (1, 2));
    let mut sorted = from_c[1..].to_vec();
    sorted.sort_unstable();
    assert_eq!(sorted, [(4, 1), (6, 1)]);
    // The admin user reads the same.
    assert_eq!(
        db.store()
            .held_elsewhere(RelayId(ASKED), window, 100, 5)
            .await
            .unwrap(),
        got
    );
}

// Property: the shared read of the probes gives the most replicated ids of each hour, at most the count asked for one, and
// groups its window in the order of the key of `sightings`: the engine takes the setting for it from the statement and never
// from a subquery. Source of truth: the count by hand in the comments, and `EXPLAIN PIPELINE` of the statement that the log has.
#[tokio::test]
async fn most_held_groups_in_the_order_of_the_key() {
    let db = TempDb::new().await;
    // the first hour has an id on three relays, one on two and one on one; the second hour one on one
    for (n, at, relays) in [
        (1, 10, &[ASKED, OTHER_B, OTHER_C][..]),
        (2, 20, &[OTHER_B]),
        (3, 30, &[OTHER_B, OTHER_C]),
        (4, 3_600, &[OTHER_C]),
    ] {
        for relay in relays {
            sight(&db, n, HELD_FROM + at, 1, *relay, "live", 0).await;
        }
    }
    let window = Window {
        t_from: HELD_FROM,
        t_to: HELD_TO,
    };
    let got = db.store().most_held(window, (2, 3_600), 5).await.unwrap();
    let mut rows: Vec<(u8, u32)> = got.iter().map(|h| (h.id.0[0], h.copies)).collect();
    rows.sort_unstable();
    assert_eq!(rows, [(1, 3), (3, 2), (4, 1)]);

    let sent = "SELECT query FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
                AND query LIKE 'SELECT best.3%'";
    let sent: Vec<String> = db.query_log(sent, 1).await;
    let statement = sent[0].split(" FORMAT ").next().unwrap();
    let plan = format!("EXPLAIN PIPELINE {statement}");
    let plan: Vec<String> = db.clickhouse().query_raw(&plan).fetch_all().await.unwrap();
    let streams = plan.iter().any(|line| line.contains("AggregatingInOrder"));
    assert!(streams, "{plan:#?}");
}

// Property (hostile: a relay that knows the cut): among ids with the same number of relays, which ones fit in the
// count asked follows the seed, not the id order, so a relay that cannot guess the seed cannot know which of its hidden
// ids are asked; one seed gives one answer. Source of truth: 40 ids of 1 relay each, written here; the subsets of 20
// that 8 seeds give.
#[tokio::test]
async fn held_elsewhere_ties_follow_the_seed() {
    let db = TempDb::new().await;
    for n in 1..=40 {
        sight(&db, n, HELD_FROM + u64::from(n), 1, OTHER_B, "live", 0).await;
    }
    let collect = db.store_as("collect").await;
    let window = Window {
        t_from: HELD_FROM,
        t_to: HELD_TO,
    };
    let mut subsets = Vec::new();
    for seed in 1..=8_u64 {
        let got = collect
            .held_elsewhere(RelayId(ASKED), window, 20, seed)
            .await
            .unwrap();
        let mut ids: Vec<u8> = got.iter().map(|h| h.id.0[0]).collect();
        assert_eq!(got.len(), 20, "seed {seed}");
        assert!(got.iter().all(|h| h.copies == 1));
        let again = collect
            .held_elsewhere(RelayId(ASKED), window, 20, seed)
            .await
            .unwrap();
        assert_eq!(again, got, "seed {seed}: one seed, one answer");
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 20, "seed {seed}: no id twice");
        subsets.push(ids);
    }
    let lowest: Vec<u8> = (1..=20).collect();
    assert!(subsets.iter().any(|s| *s != lowest), "{subsets:?}");
    subsets.sort();
    subsets.dedup();
    assert!(subsets.len() > 1, "every seed gave the same 20 ids");
}

/// One session row through the writer: `method`, `status`, its written window, its `filter`, and its start and end.
#[allow(clippy::too_many_arguments)]
fn written_row(
    id: u64,
    relay: RelayId,
    method: bigbrotr_store::writer::SessionMethod,
    status: Status,
    window: (u64, u64),
    filter: &str,
    started_ms: i64,
    ended_ms: i64,
) -> bigbrotr_store::writer::SessionRow {
    bigbrotr_store::writer::SessionRow {
        id: bigbrotr_core::SessionId(id),
        relay,
        access: bigbrotr_core::Access::Anon,
        method,
        filter: filter.to_owned(),
        t_from: window.0,
        t_to: window.1,
        started_ms,
        ended_ms,
        found: 0,
        missing: 0,
        remote_ids: 0,
        bytes: 0,
        messages: 0,
        pages: 1,
        rejected: Vec::new(),
        unserved: Vec::new(),
        tls: false,
        status,
        compared: 0,
        missing_known: 0,
    }
}

// Property: what all sessions of a relay that named a list asked is the kinds that each of their lists has, from the lowest
// second that one of them asked: the start of a live one, `since` of a request. A whole walk of the kinds that joined a list
// leaves out the sessions that ended before the clock of its note and asked nothing below it, and keeps one that ended after
// it; one that is not whole leaves nothing out. A list with no row names no kind; an open session and one with no list are
// not in it. Source of truth: the kinds by hand; docs/spec/collect.md#joined-kinds.
#[tokio::test]
async fn kinds_that_every_list_has() {
    use bigbrotr_store::kind_lists::Asked;
    let db = TempDb::new().await;
    let lists =
        "INSERT INTO kind_lists VALUES ('a', [3, 1, 2]), ('b', [1, 3, 4]), ('c', [1, 4, 5])";
    db.clickhouse().query(lists).execute().await.unwrap();
    let live = |id, relay, list: &str, (from, to): (i64, i64)| Row {
        method: "live",
        filter: format!(r#"{{"limit":0,"listed":"{list}"}}"#),
        started_ms: AT + from * H,
        ..req(id, relay, 0, 0, AT + to * H, "interrupted")
    };
    let asked = |id, relay, notes: &str, to: i64, status| Row {
        filter: format!(r#"{{"since":500,"until":599{notes}}}"#),
        ..req(id, relay, 600, 600, AT + to * H, status)
    };
    let killed = |list: &str, at: i64| {
        let at = AT + at * H;
        format!(r#","listed":"{list}","revisit":true,"joined":{at}"#)
    };
    let joined = |list: &str, at, read: u64| format!(r#"{},"read":{read}"#, killed(list, at));
    let rows = [
        live(1, 1, "a", (0, 24)),
        live(2, 1, "b", (24, 48)),
        Row {
            ended_ms: 0,
            status: "open",
            ..live(3, 1, "c", (48, 48))
        },
        asked(4, 1, "", 30, "ok"),
        // Relay 2: the walk counts from hour 24, so the first list is out and the second one, which ended then, is in.
        live(5, 2, "a", (0, 23)),
        live(6, 2, "b", (0, 24)),
        asked(7, 2, &joined("c", 24, 500), 26, "ok"),
        // Relay 3: its walk got no answer.
        live(8, 3, "a", (0, 24)),
        asked(9, 3, &joined("b", 25, 600), 26, "interrupted"),
        live(10, 4, "no row", (0, 24)),
        asked(11, 5, "", 30, "ok"),
        asked(12, 6, r#","listed":"a""#, 30, "ok"),
        live(13, 6, "c", (24, 48)),
        // Relay 8: the second walk of its joined kinds went on below the first one, and stopped too; a kill cut the third.
        live(16, 8, "a", (0, 24)),
        asked(17, 8, &joined("b", 24, 580), 25, "no_credit"),
        asked(18, 8, &joined("b", 24, 550), 49, "interrupted"),
        asked(19, 8, &killed("b", 24), 73, "interrupted"),
        // Relay 9: a kill cut its only walk.
        live(20, 9, "a", (0, 24)),
        asked(21, 9, &killed("b", 25), 26, "interrupted"),
        // Relay 11: its list was asked lower than its whole walk went.
        live(25, 11, "a", (0, 23)),
        Row {
            filter: r#"{"since":300,"until":599,"listed":"a"}"#.to_owned(),
            ..req(26, 11, 600, 600, AT + 23 * H, "ok")
        },
        asked(27, 11, &joined("c", 24, 500), 26, "ok"),
        // Relay 10: as relay 2, but the last place that its walk came to gave nothing that the record keeps.
        live(22, 10, "a", (0, 23)),
        live(23, 10, "b", (0, 24)),
        asked(24, 10, &joined("c", 24, 500), 26, "interrupted"),
        // Relay 7: the events before the `EOSE` of its live `REQ`, whose filter has no `since`.
        live(14, 7, "a", (2, 24)),
        Row {
            method: "req",
            ..live(15, 7, "a", (2, 2))
        },
    ];
    insert_unmerged(&db, &rows).await;
    let start = u64::try_from(AT / 1_000).unwrap();
    let of = |relay, kinds: &[u16], since| {
        let kinds = kinds.iter().copied().map(Kind).collect();
        let rest = [(3, (600, AT + 25 * H)), (8, (550, AT + 24 * H))];
        let rest = rest.iter().find(|(of, _)| *of == relay).map(|r| r.1);
        (RelayId(relay), Asked { kinds, since, rest })
    };
    let want = [
        of(1, &[1, 3], start),
        of(2, &[1, 4], 500),
        of(3, &[1, 3], 500),
        of(4, &[], start),
        of(6, &[1], 500),
        of(7, &[1, 2, 3], start + 2 * 3_600),
        of(8, &[1, 3], 500),
        of(9, &[1, 3], 500),
        of(10, &[1, 4], 500),
    ];
    // Asked from 500 on, the walk of relay 11 went down to where its list is asked; asked from 0 on, it did not.
    for (since, of_11) in [(500, of(11, &[1, 4, 5], 500)), (0, of(11, &[1], 300))] {
        let want: HashMap<_, _> = want.iter().cloned().chain([of_11]).collect();
        let got = db.store_as("collect").await.asked_kinds(since).await;
        assert_eq!(got.unwrap(), want, "from {since}");
    }
}

// Property: the read of the lists takes the memory of the lists and not of their square, for a relay with a new list and a
// whole walk on each day, the bottom of which rises with the day (`since = "30d"`). Source of truth: 8,000 lists times 8,000
// walks at 16 bytes a pair, 1 GB, against the limit.
#[tokio::test]
async fn a_list_of_each_day_is_read_in_the_memory_of_the_lists() {
    let db = TempDb::new().await;
    let days = "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
        SELECT number, 1, 'anon', if(number % 2 = 0, 'live', 'req') AS method, \
          concat('{\"listed\":\"', toString(intDiv(number, 2)), '\"', \
            if(method = 'req', concat(',\"since\":', bottom, ',\"read\":', bottom, ',\"joined\":', toString((at + 60) * 1000)), ''), '}'), \
          500, 500, toDateTime64(at, 3), toDateTime64(at + 30 + number % 2 * 60, 3), 'ok' \
        FROM (SELECT number, 1700000000 + intDiv(number, 2) * 3600 AS at, toString(500 + intDiv(number, 2)) AS bottom \
          FROM numbers(16000))";
    db.clickhouse().query(days).execute().await.unwrap();
    let limited = db.store_limited("max_memory_usage = 300000000").await;
    let got = limited.asked_kinds(500).await.unwrap();
    assert_eq!(got.len(), 1);
}

// Property: the history ends of a relay since an instant are its closed `req` and `neg` sessions that ended at or
// after it and are not a live recovery, in the order of their end, each with its method, status, asked window (the
// written one; for a session that covers nothing, `[since, until + 1)` of its filter) and end in Unix seconds; a
// recovery, a live row, an open row, a session replaced by its final row, a session of another relay and one that
// ended before the instant are not in it. Rows written by the writer, read as the SQL user `collect`. Source of truth:
// the list in the test, from docs/spec/collect.md#spot-checks and #live ("The session of a recovery").
#[tokio::test]
async fn history_ends_in_order() {
    use bigbrotr_store::testkit;
    use bigbrotr_store::writer::SessionMethod::{Live, Neg, Req};
    let db = TempDb::new().await;
    let url = |i| bigbrotr_core::url::canonical(&format!("wss://ends{i}.example.com")).unwrap();
    let relay = db.store().relay_id(&url(0), "operator").await.unwrap();
    let other = db.store().relay_id(&url(1), "operator").await.unwrap();
    // The probe: 2026-12-09 00:00 UTC.
    let probe_ms = AT;
    let started = AT - H;
    let filter =
        |since: u64, until: u64| format!(r#"{{"since":{since},"until":{until},"kinds":[1]}}"#);
    let mut first = testkit::epoch(1);
    let rows = [
        // Ended before the probe: not read.
        written_row(
            1,
            relay,
            Req,
            Status::Violation,
            (10, 20),
            &filter(10, 19),
            started - DAY,
            probe_ms - 1,
        ),
        // Ended at the probe, `ok`, with its written window.
        written_row(
            2,
            relay,
            Req,
            Status::Ok,
            (100, 200),
            &filter(100, 199),
            started,
            probe_ms,
        ),
        // `neg`, covers nothing: the window of its filter, `until` + 1.
        written_row(
            3,
            relay,
            Neg,
            Status::Inconsistent,
            (300, 300),
            &filter(250, 299),
            started,
            probe_ms + 3_000,
        ),
        // A live recovery: `t_to` is above its started second.
        written_row(
            4,
            relay,
            Req,
            Status::Interrupted,
            (1_796_770_801, 1_796_770_801),
            &filter(1_796_770_000, 1_796_770_800),
            AT - 3_600_000,
            probe_ms + 4_000,
        ),
        // A live session that ended.
        written_row(
            5,
            relay,
            Live,
            Status::Ok,
            (0, 0),
            "{}",
            started,
            probe_ms + 5_000,
        ),
        // Open: no final row yet.
        written_row(
            6,
            relay,
            Req,
            Status::Open,
            (400, 500),
            &filter(400, 499),
            started,
            0,
        ),
        // Replaced by its final row in the next epoch.
        written_row(
            7,
            relay,
            Req,
            Status::Open,
            (600, 700),
            &filter(600, 699),
            started,
            0,
        ),
        // Another relay.
        written_row(
            8,
            other,
            Req,
            Status::Ok,
            (100, 200),
            &filter(100, 199),
            started,
            probe_ms + 1_000,
        ),
        // Ended 2 s after the probe, 999 ms into its second: the end second is 2 s after the probe.
        written_row(
            9,
            relay,
            Req,
            Status::NoCredit,
            (800, 900),
            &filter(800, 899),
            started,
            probe_ms + 2_999,
        ),
    ];
    for r in rows {
        first.push_session(r);
    }
    testkit::seal(&mut first, AT + 10_000, AT + 9_000);
    let mut w = db.writer().await;
    w.commit(&first).await.unwrap();
    // Race: a read between the open row of session 7 and its final row does not give it.
    let since = UNIX_EPOCH + Duration::from_millis(u64::try_from(probe_ms).unwrap());
    let before: Vec<u64> = db
        .store_as("collect")
        .await
        .history_ends(relay, since)
        .await
        .unwrap()
        .iter()
        .map(|e| e.ended)
        .collect();
    assert_eq!(before.len(), 3, "{before:?}");
    let mut second = testkit::epoch(2);
    second.push_session(written_row(
        7,
        relay,
        Req,
        Status::Saturated,
        (600, 650),
        &filter(600, 699),
        started,
        probe_ms + 6_000,
    ));
    testkit::seal(&mut second, AT + 20_000, AT + 19_000);
    w.commit(&second).await.unwrap();

    let collect = db.store_as("collect").await;
    let got = collect.history_ends(relay, since).await.unwrap();
    let probe_s = u64::try_from(probe_ms / 1000).unwrap();
    let window = |t_from, t_to| Window { t_from, t_to };
    let want = [
        (Method::Req, Status::Ok, window(100, 200), probe_s),
        (Method::Req, Status::NoCredit, window(800, 900), probe_s + 2),
        (
            Method::Neg,
            Status::Inconsistent,
            window(250, 300),
            probe_s + 3,
        ),
        (
            Method::Req,
            Status::Saturated,
            window(600, 650),
            probe_s + 6,
        ),
    ];
    let got_tuples: Vec<_> = got
        .iter()
        .map(|e| (e.method, e.status, e.asked, e.ended))
        .collect();
    assert_eq!(got_tuples, want);
    // An instant after every end gives none; the other relay has its own.
    let later = since + Duration::from_secs(60);
    assert!(collect.history_ends(relay, later).await.unwrap().is_empty());
    assert_eq!(collect.history_ends(other, since).await.unwrap().len(), 1);
}

// Property: a session that covers nothing and whose filter has no `since` and `until` as JSON integers keeps its empty
// written window, so it never claims a window from 0, and the read still gives the rows around it. Source of truth: the
// rows inserted here; docs/spec/collect.md#recovery-windows (a parse error never opens a window from 0).
#[tokio::test]
async fn history_ends_bad_filter() {
    let db = TempDb::new().await;
    let bad = |id: u64, filter: &str, ended_ms: i64| Row {
        filter: filter.to_owned(),
        ..req(id, 3, 700, 700, ended_ms, "inconsistent")
    };
    let rows = [
        bad(1, "", AT + 1_000),
        bad(2, r#"{"since":"650","until":699}"#, AT + 2_000),
        bad(3, r#"{"since":650}"#, AT + 3_000),
        bad(4, r#"{"since":700,"until":650}"#, AT + 4_000),
        bad(5, r#"[650, 699]"#, AT + 5_000),
        Row {
            filter: r#"{"since":650,"until":699}"#.to_owned(),
            ..req(6, 3, 700, 700, AT + 6_000, "inconsistent")
        },
    ];
    for r in &rows {
        insert(db.clickhouse(), r).await;
    }
    let collect = db.store_as("collect").await;
    let since = UNIX_EPOCH + Duration::from_millis(u64::try_from(AT).unwrap());
    let got: Vec<Window> = collect
        .history_ends(RelayId(3), since)
        .await
        .unwrap()
        .iter()
        .map(|e| e.asked)
        .collect();
    let empty = Window {
        t_from: 700,
        t_to: 700,
    };
    assert_eq!(
        got,
        [
            empty,
            empty,
            empty,
            empty,
            empty,
            Window {
                t_from: 650,
                t_to: 700
            }
        ]
    );
}

/// Per relay, the events of the closed history sessions of every kind of `rows`; those of the sessions of the present
/// state and of the operator; and the bytes of all of them, each sum stopped at `u64::MAX`.
fn received(rows: &[Row]) -> (BTreeMap<RelayId, u64>, u64, u64) {
    let mut events: BTreeMap<RelayId, u64> = BTreeMap::new();
    let (mut apart, mut bytes) = (0_u64, 0_u64);
    for r in latest(rows) {
        if !history(&r) || r.status == "open" {
            continue;
        }
        let of = |mark: &str| r.filter.contains(mark);
        let sum = match of("\"present\":true") || of("\"sync\":true") {
            true => &mut apart,
            false => events.entry(RelayId(r.relay)).or_default(),
        };
        *sum = sum.saturating_add(r.found);
        bytes = bytes.saturating_add(r.bytes);
    }
    (events, apart, bytes)
}

/// The rows of relay 4, which has a session of each kind, and of relay 5, at the extremes.
fn received_cases() -> Vec<Row> {
    const NOV: u64 = 1_793_491_200;
    const DEC: u64 = 1_796_083_200;
    let open = |r: Row| Row {
        status: "open",
        ended_ms: 0,
        ..r
    };
    let replaced = req(46, 4, NOV + 500, NOV + 600, AT - 9 * H, "ok");
    let closing = req(44, 4, DEC + 10, DEC + 20, AT - 3 * H, "interrupted");
    vec![
        req(40, 4, NOV + 100, DEC, AT - 8 * H, "ok"),
        // A whole month that covered nothing.
        Row {
            method: "neg",
            ..req(41, 4, DEC, DEC, AT - 7 * H, "refused_size")
        },
        // The profiles and lists from before the bottom: received, and no part of the pace.
        Row {
            filter: r#"{"since":0,"until":100,"kept":[0,3,62,10002],"present":true}"#.to_owned(),
            ..req(49, 4, 0, 100, AT - 5 * H, "ok")
        },
        // A window of the operator below the bottom.
        Row {
            filter: r#"{"since":200,"until":299,"sync":true}"#.to_owned(),
            ..req(50, 4, 200, 300, AT - 5 * H, "ok")
        },
        // Its end lies outside the last 24 h.
        req(42, 4, NOV, NOV + 86_400, AT - 60 * H, "ok"),
        // An open row and its final row; an open row alone.
        open(closing.clone()),
        closing,
        open(req(45, 4, DEC + 30, DEC + 40, AT - 2 * H, "ok")),
        // Replaced: the final row of a closed row.
        replaced.clone(),
        Row {
            t_from: NOV + 600,
            found: 0,
            bytes: 7,
            ended_ms: replaced.ended_ms + 1_000,
            status: "violation",
            ..replaced
        },
        // A live recovery in December: `t_to` is above its started second.
        Row {
            t_from: AT_S - 99,
            t_to: AT_S - 99,
            started_ms: i64::try_from(AT_S - 100).unwrap() * 1000,
            ..req(47, 4, 0, 0, AT - 1_000, "interrupted")
        },
        // A live session that ended.
        Row {
            method: "live",
            ..req(48, 4, 0, 0, AT - 1_000, "ok")
        },
        // Sums past `u64::MAX`, and `t_to = 0`.
        Row {
            found: u64::MAX,
            bytes: u64::MAX,
            ..req(60, 5, NOV, NOV + 10, AT - H, "ok")
        },
        Row {
            method: "neg",
            found: u64::MAX,
            bytes: 1,
            ..req(61, 5, NOV + 10, NOV + 20, AT - H, "ok")
        },
        req(62, 5, 0, 0, AT - H, "refused_age"),
    ]
}

// Property: what history received is, for each relay, the events of its closed history sessions, and the bytes of all of
// them: an open row alone is out, an open row and its final row count once, a replaced row counts by its final row, a
// `live` session and a live recovery `req` row are out, a session that covered nothing is in, one of the present state
// or of the operator is in the sum and in no relay's events or pace, which are those of its range (but the events of an
// operator's window inside the range are of its months), a sum stops at
// `u64::MAX`, and a session that comes once more changes nothing. The events of the last 24 h are those of the sessions that ended
// since the instant asked. Read as the user `collect`, before and after a merge. Source of truth: the fold above, from the
// merge rule and the columns of docs/spec/data.md#sessions and the history rule of docs/spec/collect.md#history-asks.
#[tokio::test]
async fn history_received() {
    let db = TempDb::new().await;
    let mut rows = cases();
    rows.extend(received_cases());
    insert_unmerged(&db, &rows).await;
    let collect = db.store_as("collect").await;
    let (events, _, bytes) = received(&rows);
    // 40, 41, 42 and 44; 46 has 0 in its final row.
    assert_eq!(events[&RelayId(4)], 50 + 51 + 52 + 54);
    assert_eq!((events[&RelayId(5)], bytes), (u64::MAX, u64::MAX));
    let read = coverage(&collect).await;
    for (relay, want) in &events {
        assert_eq!(read.events(*relay, Window::EMPTY), *want, "{relay:?}");
    }
    assert_eq!(
        (read.received().events, read.received().bytes),
        (u64::MAX, bytes)
    );

    // The sums of relay 4 alone, which no extreme hides.
    let db = TempDb::new().await;
    let of_4: Vec<Row> = (received_cases().into_iter())
        .filter(|r| r.relay == 4)
        .collect();
    insert_unmerged(&db, &of_4).await;
    let collect = db.store_as("collect").await;
    let mut read = coverage(&collect).await;
    let sums = |c: &Coverage| (c.received().events, c.received().bytes);
    let (events, apart, bytes) = received(&of_4);
    assert_eq!(apart, 59 + 60);
    let want = (events[&RelayId(4)] + apart, bytes);
    assert_eq!(sums(&read), want);
    // The window of the operator, 50, is of the months of the range that holds all of it.
    let of_range = |t_from, t_to| read.events(RelayId(4), Window { t_from, t_to });
    let own = events[&RelayId(4)];
    assert_eq!(
        [(200, 300), (201, 300), (200, 299)].map(|(from, to)| of_range(from, to)),
        [own + 60, own, own]
    );
    let pace = |c: &Coverage, from_ms: i64| {
        let pace = c.pace_since(from_ms).get(&RelayId(4)).copied();
        pace.map(|p| (p.events, p.hours))
    };
    // 40, 41 and 44 were open from 9 to 8, 8 to 7 and 4 to 3 hours before the end of the 24.
    let hours = [15, 16, 17, 20, 21].iter().fold(0, |sum, h| sum | 1 << h);
    assert_eq!(pace(&read, AT - 24 * H), Some((50 + 51 + 54, hours)));
    let ended = |id| {
        of_4.iter()
            .find(|r| r.id == id && r.ended_ms > 0)
            .unwrap()
            .ended_ms
    };
    // Open before the instant, it counts from there.
    assert_eq!(pace(&read, ended(44)), Some((54, 1)));
    assert_eq!(pace(&read, ended(44) + 1), None);
    let again = Closed {
        id: SessionId(44),
        relay: RelayId(4),
        method: SessionMethod::Req,
        status: Status::Interrupted,
        revisit: false,
        audit: false,
        present: false,
        sync: false,
        retry: false,
        since: None,
        window: Window {
            t_from: 1_796_083_210,
            t_to: 1_796_083_220,
        },
        started_ms: AT - 4 * H,
        ended_ms: ended(44),
        found: 54,
        missing: 0,
        bytes: 1_044,
        unclaimed: None,
        cut: None,
    };
    read.add(&again);
    assert_eq!(sums(&read), want, "it came twice");
    read.add(&Closed {
        id: SessionId(99),
        ..again
    });
    assert_eq!(sums(&read), (want.0 + 54, want.1 + 1_044));

    optimize(&db).await;
    assert_eq!(sums(&coverage(&collect).await), want);
}

// Property: a relay whose revisits left more windows than it may keep loses none: the nearest are asked as one, with what
// lies between them, and the order of the sessions does not matter for a second that is owed. Source of truth: the windows
// asked, by hand: 200 of 10 s, 100 s apart, but the last two, 20 s apart. Hostile: a relay that cuts each session.
#[test]
fn no_rest_is_forgotten() {
    let asked = |i: u64| {
        let t_from = 1_000 + if i == 199 { 198 * 100 + 30 } else { i * 100 };
        Window {
            t_from,
            t_to: t_from + 10,
        }
    };
    let left = |order: Vec<u64>| {
        let mut coverage = Coverage::default();
        for i in order {
            let w = asked(i);
            coverage.add(&Closed {
                id: SessionId(i),
                relay: RelayId(1),
                method: SessionMethod::Req,
                status: Status::Interrupted,
                revisit: true,
                audit: false,
                present: false,
                sync: false,
                retry: false,
                since: Some(w.t_from),
                window: Window {
                    t_from: w.t_to,
                    ..w
                },
                unclaimed: None,
                cut: None,
                started_ms: AT,
                ended_ms: AT,
                found: 0,
                missing: 0,
                bytes: 0,
            });
        }
        let of = coverage.of(RelayId(1), []);
        of.owed(u64::MAX, None, false).1
    };
    let up = left((0..200).collect());
    for windows in [&up, &left((0..200).rev().collect())] {
        assert!(windows.len() <= 64, "{}", windows.len());
        for i in 0..200 {
            let w = asked(i);
            let held = |l: &Window| l.t_from <= w.t_from && w.t_to <= l.t_to;
            assert!(windows.iter().any(held), "{w:?} is forgotten");
        }
    }
    assert!(up.contains(&Window {
        t_from: 1_000 + 198 * 100,
        t_to: 1_000 + 198 * 100 + 40,
    }));
}

// Property: over 2,000 runs of 1 to 9 sessions (revisits, audits, sessions of history and live recoveries that claim all, a
// part or nothing of what they asked, three of them in one millisecond), what a relay owes is exactly what each second
// says by itself, in the order of their start and their id; in the order of the ids up or down, and with one that comes
// twice, no second is missing. Source of truth: `owed`.
#[test]
fn a_session_owes_what_no_later_one_claimed() {
    let mut state = 7_u64;
    let mut draw = |n: u64| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (state >> 33) % n
    };
    for _ in 0..2_000 {
        let rows: Vec<Row> = (1..=1 + draw(9))
            .map(|id| {
                let (kind, since) = (draw(4), 1_000 + draw(20));
                let t_to = since + 1 + draw(10);
                let note = match kind {
                    0 | 1 => r#","revisit":true"#,
                    2 => r#","revisit":true,"audit":true"#,
                    _ => "",
                };
                // Of a recovery the top is above its start.
                let started = if kind == 3 && draw(2) == 0 {
                    t_to - 1
                } else {
                    2_000 + id / 3
                };
                Row {
                    filter: format!(r#"{{"since":{since},"until":{}{note}}}"#, t_to - 1),
                    started_ms: i64::try_from(started * 1_000).unwrap(),
                    ..req(
                        id,
                        1,
                        since + draw(t_to - since + 1),
                        t_to,
                        AT,
                        "interrupted",
                    )
                }
            })
            .collect();
        let of = |rows: &[&Row]| {
            let mut coverage = Coverage::default();
            for r in rows {
                coverage.add(&Closed {
                    id: SessionId(r.id),
                    relay: RelayId(1),
                    method: SessionMethod::Req,
                    status: Status::Interrupted,
                    revisit: r.filter.contains(r#""revisit":true"#),
                    audit: r.filter.contains(r#""audit":true"#),
                    present: false,
                    sync: false,
                    retry: false,
                    since: since(&r.filter),
                    window: Window {
                        t_from: r.t_from,
                        t_to: r.t_to,
                    },
                    unclaimed: None,
                    cut: None,
                    started_ms: r.started_ms,
                    ended_ms: r.ended_ms,
                    found: 0,
                    missing: 0,
                    bytes: 0,
                });
            }
            let of = coverage.of(RelayId(1), []);
            of.owed(u64::MAX, None, false).1
        };
        let mut sorted: Vec<&Row> = rows.iter().collect();
        let (first, last) = (sorted[0], sorted[sorted.len() - 1]);
        let up: Vec<&Row> = rows.iter().chain([first]).collect();
        let down: Vec<&Row> = rows.iter().rev().chain([last]).collect();
        sorted.sort_by_key(|r| (r.started_ms, r.id));
        let want = owed(&rows);
        assert_eq!(of(&sorted), want, "{rows:?}");
        for any in [of(&up), of(&down)] {
            for w in &want {
                let holds = |l: &Window| l.t_from <= w.t_from && w.t_to <= l.t_to;
                assert!(any.iter().any(holds), "{w:?} is not in {any:?}: {rows:?}");
            }
        }
    }
}

// Property: a revisit, the row whose `filter` says `"revisit":true`, is told from a history session by that note alone.
// Refused, it is no refused session and gives no top of the range, also when its top lies inside the window of a later
// live recovery; it counts in nothing that history received; what it covers is covered; it is an end of its relay with
// its mark. An audit is a revisit that covers and gives no top of the last revisit. The last revisit of a relay is its newest closed one by its start, with the asked window of its filter also
// when it covered a part; an open one, one that ended before the instant and one whose filter names no window are not
// it. A note that is no `true` marks nothing. A refused session of history that asked two months stops nothing either,
// and still gives the top of the range. Read as the user `collect`. Source of truth: the rows below, by hand from
// docs/spec/collect.md#sessions, #recent-walk and #ranges.
#[tokio::test]
async fn revisits_apart() {
    use bigbrotr_store::coverage::Revisited;
    let db = TempDb::new().await;
    let at_s = u64::try_from(AT / 1000).unwrap();
    let hour = |h: u64| at_s - h * 3_600;
    let asked = |mark: &str, since: u64, until: u64| {
        format!(r#"{{"since":{since},"until":{until}{mark}}}"#)
    };
    let mark = r#","revisit":true"#;
    // A session that asked `[from, to)` hours before `AT` and started at `to`.
    let row = |id, relay, mark: &str, (from, to): (u64, u64), t_from: u64, status| Row {
        filter: asked(mark, hour(from), hour(to) - 1),
        started_ms: AT - i64::try_from(to).unwrap() * H,
        ended_ms: AT - i64::try_from(to).unwrap() * H + 60_000,
        ..req(id, relay, t_from, hour(to), 0, status)
    };
    let rows = [
        // Relay 1: history refused at 90 h; then three revisits, the newest one stopped at 20 h.
        row(1, 1, "", (180, 90), hour(90), "refused_age"),
        row(2, 1, mark, (100, 52), hour(100), "ok"),
        row(3, 1, mark, (53, 28), hour(28), "refused_auth"),
        row(4, 1, mark, (29, 4), hour(20), "interrupted"),
        // Its last one did not get the answer to its login (docs/spec/collect.md#own-fault): as one never asked.
        row(
            12,
            1,
            r#","revisit":true,"retry":true"#,
            (28, 3),
            hour(3),
            "refused_auth",
        ),
        // Relay 2: a refused revisit whose top is inside the recovery window [10 h, 6 h), and a later one still open.
        row(5, 2, mark, (56, 8), hour(8), "refused_size"),
        Row {
            started_ms: AT - 6 * H - 1_000,
            ..row(6, 2, "", (10, 6), hour(6), "interrupted")
        },
        Row {
            ended_ms: 0,
            ..row(7, 2, mark, (50, 2), hour(2), "open")
        },
        // Relay 3: no mark, a revisit too old for the read, and one that names no window.
        row(
            8,
            3,
            r#","revisit":false"#,
            (60, 12),
            hour(12),
            "refused_age",
        ),
        row(9, 3, mark, (120, 72), hour(120), "ok"),
        Row {
            filter: r#"{"revisit":true}"#.to_owned(),
            ..row(10, 3, mark, (60, 11), hour(11), "interrupted")
        },
        // Relay 4: a refused range of two months.
        row(11, 4, "", (900, 90), hour(90), "refused_age"),
        // A walk of the kinds that joined a list is no revisit of the recent window.
        row(
            14,
            4,
            r#","revisit":true,"joined":1"#,
            (50, 1),
            hour(1),
            "ok",
        ),
        // An audit of the running month took its newest piece alone (#2655): the seconds down to the last revisit are in
        // no session.
        row(
            13,
            4,
            r#","revisit":true,"audit":true"#,
            (50, 2),
            hour(20),
            "ok",
        ),
    ];
    insert_unmerged(&db, &rows).await;
    let collect = db.store_as("collect").await;

    // Each relay: its refused tops, its covered windows, the top of its last revisit that covered one, and the top of
    // its first history session. The windows of relay 1 do not touch: [100 h, 52 h) and [20 h, 4 h).
    let window = |from, to| Window {
        t_from: hour(from),
        t_to: hour(to),
    };
    let coverage = coverage(&collect).await;
    for (relay, refused, covered, revisited, top) in [
        (
            1,
            vec![hour(90)],
            vec![window(100, 52), window(20, 4)],
            Some(hour(4)),
            Some(hour(90)),
        ),
        (2, vec![], vec![], None, None),
        (
            3,
            vec![hour(12)],
            vec![window(120, 72)],
            Some(hour(72)),
            Some(hour(12)),
        ),
        (4, vec![], vec![window(20, 2)], None, Some(hour(90))),
    ] {
        let history = coverage.of(RelayId(relay), []);
        let tops: Vec<u64> = history.refused.iter().map(|r| r.top).collect();
        assert_eq!(tops, refused, "relay {relay}");
        assert_eq!(history.covered(None, false), covered, "relay {relay}");
        assert_eq!(history.revisited, revisited, "relay {relay}");
        assert_eq!(history.top(), top, "relay {relay}");
    }
    // The events of session 1; the rows of relay 2 are revisits and a live recovery.
    assert_eq!(
        [1, 2].map(|relay| coverage.events(RelayId(relay), Window::EMPTY)),
        [11, 0]
    );

    let since = UNIX_EPOCH + Duration::from_secs(hour(60));
    let ends: Vec<(u64, bool)> = (collect.history_ends(RelayId(1), UNIX_EPOCH).await.unwrap())
        .iter()
        .map(|e| (e.asked.t_to, e.revisit))
        .collect();
    let marks = [(90, false), (52, true), (28, true), (4, true), (3, true)];
    assert_eq!(ends, marks.map(|(h, revisit)| (hour(h), revisit)));
    let last = |status, (from, reached, to)| Revisited {
        status,
        asked: Window {
            t_from: hour(from),
            t_to: hour(to),
        },
        written: Window {
            t_from: hour(reached),
            t_to: hour(to),
        },
        started: hour(to),
        ended: hour(to) + 60,
    };
    assert_eq!(
        collect.revisits(since).await.unwrap(),
        BTreeMap::from([
            (RelayId(1), last(Status::Interrupted, (29, 20, 4))),
            (RelayId(2), last(Status::RefusedSize, (56, 8, 8))),
        ])
    );
}

// Property: an audit, the revisit whose `filter` says `"audit":true` too, is no last revisit of its relay, and it is what
// `compared_since` gives, beside the NIP-77 sessions of history: of each relay and each asked bottom the start of the
// newest one that ended `ok` at or after the instant and covered a window that holds that bottom, also of a window over
// more than one of them, or that the relay refused and that asked any part of that month alone. `audited_parts` gives the
// audit that stopped above the bottom alone. Neither a walk, a revisit of the recent window, a session with another end,
// one that covered nothing, one that stopped above the bottom, one over two months that was refused, an earlier one nor
// a session of the present state of people is it. Read as the user `collect`. Source of truth: the rows below, by hand
// from docs/spec/collect.md#audit-schedule and #spot-checks.
#[tokio::test]
async fn audits_apart() {
    let db = TempDb::new().await;
    let hour = |h: i64| u64::try_from((AT - h * H) / 1_000).unwrap();
    let (october, november) = (hour(24 * 69), hour(24 * 38));
    let audit = r#"{"revisit":true,"audit":true}"#;
    let row = |id, relay, method, filter: &str, t_from: u64, h: i64, status| Row {
        method,
        filter: filter.to_owned(),
        ..req(id, relay, t_from, t_from + 1_000, AT - h * H, status)
    };
    let asked = |(since, until): (u64, u64), of: &str| {
        format!(r#"{{{of}"since":{since},"until":{until}}}"#)
    };
    let refused = |id, filter: &str, h, status| Row {
        t_to: november + 99,
        ..row(id, 5, "neg", filter, november + 99, h, status)
    };
    let rows = [
        // Relay 1: two audits of October, a history session of November; then what counts for nothing.
        row(1, 1, "neg", audit, october, 30, "ok"),
        row(2, 1, "neg", audit, october, 20, "ok"),
        row(3, 1, "neg", "{}", november, 25, "ok"),
        row(4, 1, "neg", r#"{"revisit":true}"#, november, 10, "ok"),
        row(5, 1, "req", "{}", november, 9, "ok"),
        row(6, 1, "neg", audit, november, 8, "inconsistent"),
        row(7, 1, "neg", audit, november + 1, 7, "ok"),
        Row {
            t_to: november,
            ..row(8, 1, "neg", audit, november, 6, "ok")
        },
        // Relay 2: too old for the read, and still open.
        row(9, 2, "neg", audit, october, 60, "ok"),
        row(10, 2, "neg", audit, october, 5, "open"),
        row(11, 3, "neg", audit, november, 48, "ok"),
        Row {
            t_to: november + 1,
            ..row(12, 4, "neg", "{}", october - 1, 4, "ok")
        },
        // Relay 5: a part of October refused to an audit, November to history, and both months to one session of
        // history.
        refused(
            13,
            &asked(
                (october + 7, october + 9),
                r#""revisit":true,"audit":true,"#,
            ),
            3,
            "refused_size",
        ),
        refused(14, &asked((november, november + 9), ""), 4, "refused_auth"),
        refused(15, &asked((october, november + 9), ""), 1, "refused_age"),
        refused(
            16,
            &asked((november, november + 9), r#""revisit":true,"#),
            1,
            "refused_age",
        ),
        refused(17, &asked((november, november + 9), ""), 1, "interrupted"),
        // Relay 6: it compared the kinds of the present state alone.
        row(18, 6, "neg", r#"{"present":true}"#, october, 4, "ok"),
        // Relay 8: windows that the operator asked.
        row(19, 8, "neg", r#"{"sync":true}"#, october, 4, "ok"),
        Row {
            relay: 8,
            ..refused(
                20,
                &asked((october, october + 9), r#""sync":true,"#),
                4,
                "refused_size",
            )
        },
    ];
    insert_unmerged(&db, &rows).await;
    let collect = db.store_as("collect").await;
    let since = UNIX_EPOCH + Duration::from_secs(hour(48));
    let mut found = (collect.compared_since(since, &[october, november]).await).unwrap();
    found.sort_unstable();
    // A row starts an hour before it ends.
    let want = [
        (RelayId(1), october, hour(21)),
        (RelayId(1), november, hour(26)),
        (RelayId(3), november, hour(49)),
        (RelayId(4), october, hour(5)),
        (RelayId(4), november, hour(5)),
        (RelayId(5), october, hour(4)),
        (RelayId(5), november, hour(5)),
    ];
    assert_eq!(found, want);
    // The one that stopped above the bottom, and none of history.
    let parts = collect.audited_parts(since, &[october, november]).await;
    let part = Window {
        t_from: november + 1,
        t_to: november + 1_001,
    };
    assert_eq!(parts.unwrap(), [(RelayId(1), part, hour(8))]);
    let revisited = collect.revisits(since).await.unwrap();
    let window = |t_from, t_to| Window { t_from, t_to };
    let of_five = bigbrotr_store::coverage::Revisited {
        status: Status::RefusedAge,
        asked: window(november, november + 99),
        written: window(november + 99, november + 99),
        started: hour(2),
        ended: hour(1),
    };
    assert_eq!(
        revisited,
        BTreeMap::from([(RelayId(5), of_five)]),
        "the revisit 4 names no window"
    );
}

// Property: `pruned_partitions` names the months that a prune by whole months, by provenance or by `keep` took, and the
// partition below which one by kind took events: that of its `before`, or, with none, the month after the one in which it
// began. A prune by author, by id, of an import or to a level names none. Read as the user `collect`. Source of truth:
// docs/spec/data.md#small-record (the `arg` of each form) and #presence ("Removed data").
#[tokio::test]
async fn pruned_partitions_by_form() {
    let db = TempDb::new().await;
    let collect = db.store_as("collect").await;
    let none = collect.pruned_partitions().await.unwrap();
    assert_eq!((none.0.len(), none.1), (0, 0));
    let write = async |rows: &[(u64, &str, &str)]| {
        for (id, what, arg) in rows {
            db.clickhouse()
                .query_raw(&format!(
                    "INSERT INTO prune_log (id, at, what, arg, state, updated) \
                     VALUES ({id}, fromUnixTimestamp64Milli({AT}), '{what}', '{arg}', 'done', now64(3))"
                ))
                .execute()
                .await
                .unwrap();
        }
    };
    let author = format!("\"{}\"", "ab".repeat(32));
    write(&[
        (1, "months", "[202601,202602]"),
        (2, "provenance", "[202605]"),
        (3, "keep", "[0,202601]"),
        (4, "author", &author),
        (5, "level", r#"{"kinds":[1],"to":"meta"}"#),
        (6, "kind", r#"{"kinds":[7],"before":202604}"#),
    ])
    .await;
    let (months, below) = collect.pruned_partitions().await.unwrap();
    assert_eq!(
        BTreeSet::from_iter(months),
        BTreeSet::from([0, 202_601, 202_602, 202_605])
    );
    assert_eq!(below, 202_604);
    write(&[(7, "kind", r#"{"kinds":[7]}"#)]).await;
    assert_eq!(collect.pruned_partitions().await.unwrap().1, 202_701);
}

// Property: `removed` names what a prune by author took, up to the second of the newest one, and what one by id took, of a
// row in each state; no other form names an event. Read as the user `collect`. Source of truth: the rows written here;
// docs/spec/data.md#small-record (the `arg` of each form) and #stays-removed.
#[tokio::test]
async fn removed_by_name() {
    let db = TempDb::new().await;
    let collect = db.store_as("collect").await;
    assert!(collect.removed().await.unwrap().is_empty());
    let hex = |n: u8| hex::encode([n; 32]);
    let author = |n: u8| format!("\"{}\"", hex(n));
    for (id, later_s, what, arg, state) in [
        (1, 50, "author", author(1), "done"),
        (2, 10, "author", author(1), "done"),
        (3, 0, "author", author(2), "running"),
        (4, 0, "id", format!("[{}]", author(3)), "done"),
        (5, 0, "id", format!("[{}]", author(4)), "running"),
        (6, 0, "months", "[202601]".to_owned(), "done"),
        (7, 0, "kind", r#"{"kinds":[7]}"#.to_owned(), "done"),
    ] {
        db.clickhouse()
            .query_raw(&format!(
                "INSERT INTO prune_log (id, at, what, arg, state, updated) VALUES \
                 ({id}, fromUnixTimestamp64Milli({AT} + 1000 * {later_s}), '{what}', '{arg}', '{state}', now64(3))"
            ))
            .execute()
            .await
            .unwrap();
    }
    let at = u64::try_from(AT / 1_000).unwrap();
    let want = Removed {
        authors: HashMap::from([(PubKey([1; 32]), at + 50), (PubKey([2; 32]), at)]),
        ids: HashSet::from([EventId([3; 32]), EventId([4; 32])]),
    };
    assert_eq!(collect.removed().await.unwrap(), want);
}

// Property: of the asked ids of replaceable and addressable events `newest_versions` gives those with no newer version in
// the record: by `current` up to its last day, by the events that came after it, and with no `current` at all. At equal
// `created_at` the lowest id is the newest. A version of another author, kind or `d` tag, and one dated 3 days after it
// came, replace nothing; an id that the record does not hold, and one of a regular kind, are in no answer. Read as the
// user `collect`. Source of truth: the rows below; docs/spec/data.md#current-state and #silence.
#[tokio::test]
async fn newest_versions_of_the_record() {
    let db = TempDb::new().await;
    let day = u16::try_from(AT / DAY).unwrap();
    let from = u64::try_from(AT / 1_000).unwrap() - 86_400;
    // The byte of the id, the kind, the author, the `d` tag, `created_at` after `from`, the insert day after `day - 1`.
    let events: [(u8, u16, u8, &str, u64, u16); 13] = [
        (1, 0, 1, "", 0, 0),
        (2, 0, 1, "", 5, 0),
        (3, 0, 2, "", 0, 0),
        (4, 10_002, 2, "", 9, 0),
        (5, 30_023, 1, "x", 0, 0),
        (6, 30_023, 1, "x", 7, 1),
        (7, 30_023, 1, "y", 0, 0),
        // Equal times, and one of the future beside them.
        (8, 3, 3, "", 2, 0),
        (9, 3, 3, "", 2, 0),
        (10, 3, 3, "", 4 * 86_400, 0),
        // One that came later and is older.
        (11, 10_000, 4, "", 3, 0),
        (12, 10_000, 4, "", 2, 1),
        (13, 1, 1, "", 0, 0),
    ];
    // One ends with a zero byte, which a text of it can lose.
    let id = |n: u8| {
        let mut id = [n; 32];
        id[31] = if n == 4 { 0 } else { n };
        EventId(id)
    };
    for (n, kind, author, d, at, ins) in events {
        let tags = if d.is_empty() {
            String::new()
        } else {
            format!("['d', '{d}']")
        };
        for sql in [
            format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES \
                 ({kind}, unhex('{}'), {}, unhex('{}'), '', [{tags}], '', 0, 'full', {})",
                hex::encode([author; 32]),
                from + at,
                hex::encode(id(n).0),
                day - 1 + ins
            ),
            format!(
                "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events \
                 WHERE id = unhex('{}')",
                hex::encode(id(n).0)
            ),
        ] {
            db.clickhouse().query_raw(&sql).execute().await.unwrap();
        }
    }
    let collect = db.store_as("collect").await;
    let mut asked: Vec<(u64, EventId)> = (events.iter())
        .map(|(n, .., at, _)| (from + at, id(*n)))
        .collect();
    asked.push((from, EventId([99; 32])));
    let newest = async || {
        let ids = collect.newest_versions(&asked).await.unwrap();
        ids.into_iter().map(|id| id.0[0]).collect::<BTreeSet<u8>>()
    };
    let want = BTreeSet::from([2, 3, 4, 6, 7, 8, 11]);
    assert_eq!(newest().await, want, "with no `current`");
    for sql in [
        format!(
            "INSERT INTO current SELECT kind, pubkey, if(kind = 30023, tags[1][2], '') AS d, \
             max((created_at, bitNot(id))), count() FROM events \
             WHERE kind != 1 AND ins = {} AND created_at < {from} + 86400 GROUP BY kind, pubkey, d",
            day - 1
        ),
        format!(
            "INSERT INTO derived_state (tbl, done_ins, state, updated) VALUES ('current', {}, 'ok', now64(3))",
            day - 1
        ),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
    assert_eq!(newest().await, want, "with `current` of the day before");
    assert_eq!(collect.newest_versions(&[]).await.unwrap().len(), 0);
}

/// The authors of the deletion tests: each its pubkey, one byte 32 times.
const ANN: [u8; 32] = [0xa1; 32];
const BOB: [u8; 32] = [0xb2; 32];
const CAT: [u8; 32] = [0xc3; 32];
const DAN: [u8; 32] = [0xd4; 32];
const EVE: [u8; 32] = [0xe5; 32];
const FAY: [u8; 32] = [0xf6; 32];
const GUS: [u8; 32] = [0x17; 32];
const HAL: [u8; 32] = [0x28; 32];
/// The first 4 bytes of `ANN`, which her locator rows hold, and another key.
const ANNA: [u8; 32] = {
    let mut key = [0xa1; 32];
    key[31] = 0;
    key
};

/// An address that the relay map counts as `ASKED`.
const ALIAS: u32 = 17;
/// The span of the deletion tests, in ms: `(FROM, TO]`. The requests are written about a day before it.
const FROM: i64 = AT - 2 * H;
const TO: i64 = AT - H;
/// `created_at` of most targets of the deletion tests, and of their requests.
const WROTE: u64 = 1_796_600_000;
const ASKS: u64 = 1_796_680_000;

/// A stored event of the deletion tests.
#[derive(Clone, Debug)]
struct Event {
    id: [u8; 32],
    author: [u8; 32],
    kind: u16,
    created_at: u64,
    tags: Vec<Vec<String>>,
}

/// What the record says of one event on one relay, or of one relay, at a time.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fact {
    /// A sighting by this method, from this source.
    Seen(&'static str, u16),
    Gone,
    Back,
    /// The relay holds nothing with a `created_at` from the first to the second, the second not in.
    Horizon(u64, u64),
    /// The other two of an audit that ended at this time.
    GoneIn(i64),
    HorizonIn(u64, u64, i64),
}

impl Fact {
    /// From when on the record says it, for one of the time `at`.
    fn known(&self, at: i64) -> i64 {
        match self {
            Fact::GoneIn(ended) | Fact::HorizonIn(.., ended) => *ended,
            _ => at,
        }
    }
}

/// The record of a deletion test: its events, and its facts by event (none for a horizon), relay and time in ms.
#[derive(Default)]
struct Record {
    events: Vec<Event>,
    facts: Vec<([u8; 32], u32, i64, Fact)>,
}

/// The id of event number `n`. Two numbers that differ by a multiple of 1,000,000 give ids with the same first 8 bytes.
fn event_id(n: u32) -> [u8; 32] {
    let mut id = [0x5a; 32];
    id[..4].copy_from_slice(&(n % 1_000_000).wrapping_mul(0x9e37_79b1).to_be_bytes());
    id[28..].copy_from_slice(&n.to_be_bytes());
    id
}

fn tag(name: &str, value: &str) -> Vec<String> {
    vec![name.to_owned(), value.to_owned()]
}

/// The `e` tag of event number `n`.
fn e(n: u32) -> Vec<String> {
    tag("e", &hex::encode(event_id(n)))
}

/// The `a` tag of a coordinate.
fn a(kind: u16, author: [u8; 32], d: &str) -> Vec<String> {
    tag("a", &format!("{kind}:{}:{d}", hex::encode(author)))
}

impl Record {
    fn event(
        &mut self,
        n: u32,
        author: [u8; 32],
        kind: u16,
        created_at: u64,
        tags: Vec<Vec<String>>,
    ) {
        self.events.push(Event {
            id: event_id(n),
            author,
            kind,
            created_at,
            tags,
        });
    }

    fn fact(&mut self, n: u32, relay: u32, at: i64, fact: Fact) {
        self.facts.push((event_id(n), relay, at, fact));
    }

    /// An event that `ASKED` gave this installation a day before the span.
    fn held(
        &mut self,
        n: u32,
        author: [u8; 32],
        kind: u16,
        created_at: u64,
        tags: Vec<Vec<String>>,
    ) {
        self.event(n, author, kind, created_at, tags);
        self.fact(n, ASKED, FROM - DAY, Fact::Seen("req", 0));
    }

    /// A request that `ASKED` first gave at `at`.
    fn request(&mut self, n: u32, author: [u8; 32], kind: u16, at: i64, tags: Vec<Vec<String>>) {
        self.event(n, author, kind, ASKS, tags);
        self.fact(n, ASKED, at, Fact::Seen("live", 0));
    }

    /// Writes the record with SQL, each fact a row of its own, and the locator rows of the events.
    async fn write(&self, db: &TempDb) {
        let ch = db.clickhouse();
        let send = async |sql: String| ch.query_raw(&sql).execute().await.unwrap();
        for some in self.events.chunks(500) {
            let mut sql = "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 SELECT kind, unhex(pubkey), created_at, unhex(id), repeat('\\0', 64), tags, '', 0, 'lean', 20700 \
                 FROM input('kind UInt16, pubkey String, created_at UInt64, id String, tags Array(Array(String))') \
                 FORMAT JSONEachRow\n"
                .to_owned();
            for e in some {
                sql += &serde_json::json!({
                    "kind": e.kind, "pubkey": hex::encode(e.author), "created_at": e.created_at,
                    "id": hex::encode(e.id), "tags": e.tags,
                })
                .to_string();
                sql.push('\n');
            }
            send(sql).await;
        }
        for sql in [
            "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events",
            "INSERT INTO by_author SELECT substring(pubkey, 1, 8), created_at, kind, substring(id, 1, 8) FROM events",
        ] {
            send(sql.to_owned()).await;
        }
        let of: HashMap<[u8; 32], (u64, u16)> = self
            .events
            .iter()
            .map(|e| (e.id, (e.created_at, e.kind)))
            .collect();
        let (mut seen, mut moved) = (String::new(), String::new());
        for (id, relay, at, fact) in &self.facts {
            let (created_at, kind) = of.get(id).copied().unwrap_or_default();
            let id = hex::encode(id);
            let day = at.div_euclid(DAY);
            match fact {
                Fact::Seen(method, src) => {
                    seen += &format!(
                        "({created_at}, unhex('{id}'), {relay}, '{method}', {src}, fromUnixTimestamp64Milli({at}), {day}, {kind}),"
                    );
                }
                Fact::Gone | Fact::GoneIn(_) | Fact::Back => {
                    let state = if *fact == Fact::Back { "back" } else { "gone" };
                    let ended = fact.known(*at);
                    moved += &format!(
                        "({created_at}, unhex('{id}'), {relay}, fromUnixTimestamp64Milli({at}), \
                          fromUnixTimestamp64Milli({ended}), '{state}', 1),"
                    );
                }
                Fact::Horizon(t_from, t_min) | Fact::HorizonIn(t_from, t_min, _) => {
                    let ended = fact.known(*at);
                    send(format!(
                        "INSERT INTO retention (relay, at, ended, session, access, t_from, t_min, n) \
                         VALUES ({relay}, fromUnixTimestamp64Milli({at}), fromUnixTimestamp64Milli({ended}), 1, 'anon', \
                                 {t_from}, {t_min}, 1)"
                    ))
                    .await;
                }
            }
        }
        if !seen.is_empty() {
            send(format!("INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES {seen}")).await;
        }
        if !moved.is_empty() {
            send(format!(
                "INSERT INTO transitions (created_at, id, relay, at, ended, state, session) VALUES {moved}"
            ))
            .await;
        }
    }

    /// The first time of event `id` on the relay whose addresses are `of`, by any method.
    fn first(&self, id: [u8; 32], of: &[u32]) -> Option<i64> {
        self.seen(id, of).min()
    }

    fn seen(&self, id: [u8; 32], of: &[u32]) -> impl Iterator<Item = i64> {
        self.facts.iter().filter_map(move |(i, relay, at, fact)| {
            (*i == id && of.contains(relay) && matches!(fact, Fact::Seen(_, 0))).then_some(*at)
        })
    }

    /// Whether the relay lost `event` at or before `t` and did not give it again up to then.
    fn lost(&self, event: &Event, of: &[u32], t: i64) -> bool {
        let facts = |is: &dyn Fn(&Fact, bool) -> bool| {
            let times = self.facts.iter().filter(|(i, relay, at, fact)| {
                of.contains(relay) && fact.known(*at) <= t && is(fact, *i == event.id)
            });
            times.map(|(_, _, at, _)| *at).max()
        };
        let removal = facts(&|fact, same| match fact {
            Fact::Gone | Fact::GoneIn(_) => same,
            Fact::Horizon(lo, hi) | Fact::HorizonIn(lo, hi, _) => {
                (*lo..*hi).contains(&event.created_at)
            }
            _ => false,
        });
        let back = facts(&|fact, same| same && *fact == Fact::Back);
        removal.is_some_and(|gone| {
            back.is_none_or(|back| back <= gone)
                && !self.seen(event.id, of).any(|at| gone <= at && at <= t)
        })
    }

    /// Whether `request` names `event`, on the relay whose URLs are `urls`: docs/spec/data.md#current-state.
    fn names(request: &Event, event: &Event, urls: &[&str]) -> bool {
        if request.author != event.author {
            return false;
        }
        let values = |name: &'static str| {
            let of = request
                .tags
                .iter()
                .filter(move |t| t.first().is_some_and(|n| n == name));
            of.filter_map(|t| t.get(1).map(String::as_str))
        };
        if request.kind == 62 {
            let here = values("relay").any(|url| {
                url == "ALL_RELAYS" || canonical(url).is_ok_and(|url| urls.contains(&url.as_str()))
            });
            return here && event.created_at <= request.created_at;
        }
        let d = match event.kind {
            0 | 3 | 10_000..=19_999 => Some(""),
            30_000..=39_999 => Some(
                event
                    .tags
                    .iter()
                    .find(|t| t[0] == "d")
                    .map_or("", |t| t[1].as_str()),
            ),
            _ => None,
        };
        let coordinate = d.map(|d| format!("{}:{}:{d}", event.kind, hex::encode(event.author)));
        (![5, 62].contains(&event.kind) && values("e").any(|id| id == hex::encode(event.id)))
            || (event.created_at <= request.created_at
                && values("a").any(|text| coordinate.as_deref() == Some(text)))
    }

    /// The targets of the requests first seen in `(from, to]` on the relay whose addresses are `of`, by event.
    fn targets(&self, of: &[u32], urls: &[&str], from: i64, to: i64) -> BTreeSet<Target> {
        let mut out = BTreeSet::new();
        for request in self.events.iter().filter(|e| matches!(e.kind, 5 | 62)) {
            let Some(t) = self.first(request.id, of).filter(|t| from < *t && *t <= to) else {
                continue;
            };
            for event in &self.events {
                if Self::names(request, event, urls)
                    && ![4, 1059, 78, 30_078].contains(&event.kind)
                    && self.first(event.id, of).is_some_and(|first| first < t)
                    && !self.lost(event, of, t)
                {
                    out.insert((event.id, event.kind, event.created_at));
                }
            }
        }
        out
    }
}

/// A target as the tests compare it: id, kind and `created_at`.
type Target = ([u8; 32], u16, u64);

fn time(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap())
}

/// The targets that the read gives for `relay` and `(from, to]`, in its order, each once.
async fn read_targets(
    store: &Store,
    relay: u32,
    (from, to): (i64, i64),
    limit: u32,
    seed: u64,
) -> Vec<Target> {
    targets_for(store, relay, (from, to), (limit, seed), Access::Anon).await
}

/// The deletion requests that the addresses of the relay of these tests gave in `(from, to]`, the repeats too: what
/// collect holds of them, as it sees each one come.
async fn given(store: &Store, relay: u32, (from, to): (i64, i64)) -> Vec<(u64, EventId)> {
    let of = [ASKED, ALIAS];
    let of = if of.contains(&relay) {
        of.to_vec()
    } else {
        vec![relay]
    };
    let rows: Vec<(u64, String)> = store
        .clickhouse()
        .query(
            "SELECT DISTINCT created_at, lower(hex(id)) FROM sightings WHERE kind IN (5, 62) AND src = 0 AND has(?, relay) \
               AND toUnixTimestamp64Milli(first_seen) > ? AND toUnixTimestamp64Milli(first_seen) <= ?",
        )
        .bind(of)
        .bind(from)
        .bind(to)
        .fetch_all()
        .await
        .unwrap();
    let id = |hex: String| EventId(hex::decode(hex).unwrap().try_into().unwrap());
    rows.into_iter().map(|(at, hex)| (at, id(hex))).collect()
}

/// `read_targets` for a session of `access`.
async fn targets_for(
    store: &Store,
    relay: u32,
    (from, to): (i64, i64),
    cut: (u32, u64),
    access: Access,
) -> Vec<Target> {
    let given = given(store, relay, (from, to)).await;
    let got = store
        .deletion_targets(RelayId(relay), &given, time(from), cut, access)
        .await
        .unwrap();
    let rows: Vec<Target> = got
        .iter()
        .map(|t| (t.id.0, t.kind.0, t.created_at))
        .collect();
    assert_eq!(rows.iter().collect::<BTreeSet<_>>().len(), rows.len());
    rows
}

/// The relays of the deletion tests in `relays`, and the relay map with `ALIAS` as an address of `ASKED`. The dictionary
/// of the map loads as the user `canon_loader`, which an installation has from `deploy/clickhouse/users.d` and the shared
/// test engine by SQL.
async fn write_relays(db: &TempDb) {
    let relays: Vec<String> = [
        (ASKED, "wss://asked.example"),
        (ALIAS, "wss://alias.example/path"),
        (OTHER_B, "wss://other.example"),
    ]
    .map(|(id, url)| format!("({id}, '{url}', 'clearnet', 1, 1, 0, 0, 'operator')"))
    .into();
    for sql in [
        format!("INSERT INTO relays VALUES {}", relays.join(", ")),
        format!("INSERT INTO relay_canon VALUES ({ALIAS}, {ASKED}, 1, 0, 'operator')"),
        "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
        format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name()),
        format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
}

// Property: the targets of the deletion requests that a relay first gave in a span are the events of the author of the
// request that it names and that the relay held then: the `e` targets, the versions of an `a` coordinate at or before
// the request, and the events of the author of a kind 62 that names the relay, an alias address of it or `ALL_RELAYS`.
// Not an event of another author, one that the relay first gave with or after the request, one that it had lost before
// it, one of a restricted kind, nor a kind 5 or a kind 62 by an `e` tag. Read as the SQL user `collect`, with its real
// grants. Source of truth: `Record::targets`, a second computation over the same events from
// docs/spec/data.md#current-state and #presence and from NIP-62, and the list by hand.
#[tokio::test]
async fn deletion_targets_due() {
    let db = TempDb::new().await;
    write_relays(&db).await;
    let mut r = Record::default();
    let q = FROM + H / 2;
    let bad = hex::encode(event_id(1)).to_uppercase();

    // Ann's kind 5 names 1 to 13, 15 and the event 20 of Bob, and tags that are no id.
    let mut names: Vec<Vec<String>> = (1..=13).chain([15, 20, 21, 1_000_014]).map(e).collect();
    names.extend([
        tag("e", ""),
        tag("e", &bad),
        tag("e", "zz"),
        vec!["e".to_owned()],
        tag("p", &bad),
    ]);
    r.held(1, ANN, 1, WROTE, vec![]);
    // 2: only on another relay. 3: first here after the request. 4: at the millisecond of the request.
    r.event(2, ANN, 1, WROTE, vec![]);
    r.fact(2, OTHER_B, FROM - DAY, Fact::Seen("live", 0));
    r.event(3, ANN, 1, WROTE, vec![]);
    r.fact(3, ASKED, q + 1, Fact::Seen("req", 0));
    r.event(4, ANN, 1, WROTE, vec![]);
    r.fact(4, ASKED, q, Fact::Seen("live", 0));
    // 5: only an import says that the relay had it. 6: on an alias address of the relay. 7: announced only.
    r.event(5, ANN, 1, WROTE, vec![]);
    r.fact(5, ASKED, FROM - DAY, Fact::Seen("import", 3));
    r.event(6, ANN, 1, WROTE, vec![]);
    r.fact(6, ALIAS, FROM - DAY, Fact::Seen("live", 0));
    r.event(7, ANN, 1, WROTE, vec![]);
    r.fact(7, ASKED, FROM - DAY, Fact::Seen("neg", 0));
    // 8 and 9: restricted kinds. 10 and 15: a kind 5 and a kind 62 (for another relay), which no kind 5 deletes.
    r.held(8, ANN, 4, WROTE, vec![]);
    r.held(9, ANN, 1059, WROTE, vec![]);
    r.held(10, ANN, 5, WROTE, vec![]);
    r.held(
        15,
        ANN,
        62,
        WROTE,
        vec![tag("relay", "wss://other.example")],
    );
    // 11: an `e` tag has no time cut. 12: a kind of no class. 13: not stored.
    r.held(11, ANN, 1, ASKS + 5, vec![]);
    r.held(12, ANN, 65_000, WROTE, vec![]);
    // 14 and 1,000,014 share their first 8 bytes: the tag names the second.
    r.held(14, ANN, 1, WROTE, vec![]);
    r.held(1_000_014, ANN, 1, WROTE, vec![]);
    // 20: of Bob. 21: of an author with the first 4 bytes of Ann.
    r.held(20, BOB, 1, WROTE, vec![]);
    r.held(21, ANNA, 1, WROTE, vec![]);
    // 30 to 33: two versions at or before the request and one after it, and another `d`.
    let d = |d: &str| vec![tag("d", d), tag("d", "second")];
    r.held(30, ANN, 30_023, WROTE, d("x:y"));
    r.held(31, ANN, 30_023, ASKS, d("x:y"));
    r.held(32, ANN, 30_023, ASKS + 1, d("x:y"));
    r.held(33, ANN, 30_023, WROTE, d("x"));
    r.held(34, ANN, 30_024, WROTE, vec![]);
    r.held(35, ANN, 0, WROTE, vec![]);
    r.held(36, ANN, 10_002, WROTE, vec![]);
    r.held(37, ANN, 30_078, WROTE, d("app"));
    r.held(38, BOB, 30_023, WROTE, d("x:y"));
    r.held(39, ANN, 1, WROTE + 1, vec![]);
    let ann = hex::encode(ANN);
    names.extend([
        a(30_023, ANN, "x:y"),
        a(30_024, ANN, ""),
        a(0, ANN, ""),
        a(30_078, ANN, "app"),
        a(1, ANN, ""),
        // Bob's coordinate; no last colon; a kind over 16 bits, which is 0 when it wraps; none at all.
        a(30_023, BOB, "x:y"),
        tag("a", &format!("10002:{ann}")),
        tag("a", &format!("65536:{ann}:")),
        tag("a", ""),
        vec!["a".to_owned()],
    ]);
    r.request(100, ANN, 5, q, names);
    // Bob's request puts his key of kind 30023 beside Ann's in the read. It names an event of Ann.
    r.request(101, BOB, 5, q, vec![e(1), a(30_023, BOB, "other")]);
    r.held(40, BOB, 30_023, WROTE, d("other"));

    // Cat asks this relay to forget her, by a URL that is not canonical; Dan another one; Eve every relay; Fay none.
    let relay = |url: &str| tag("relay", url);
    r.request(
        110,
        CAT,
        62,
        q,
        vec![relay("no url"), relay("WSS://Asked.example:443/")],
    );
    r.request(
        111,
        DAN,
        62,
        q,
        vec![relay("wss://other.example"), relay("wss://asked.example/x")],
    );
    r.request(112, EVE, 62, q, vec![relay("ALL_RELAYS")]);
    r.request(
        113,
        FAY,
        62,
        q,
        vec![relay(""), vec!["relay".to_owned()], e(56)],
    );
    // Gus: an alias address of the relay names it; an `e` tag of a kind 62 names nothing.
    r.request(
        114,
        GUS,
        62,
        q,
        vec![relay("wss://alias.example/path"), e(57)],
    );
    // Hal asks twice, and the relay gave the later request first. It held 60 only when it gave the earlier one, which is
    // older than 60.
    r.event(115, HAL, 62, ASKS + 10, vec![relay("ALL_RELAYS")]);
    r.fact(115, ASKED, q - 1, Fact::Seen("live", 0));
    r.request(116, HAL, 62, q, vec![relay("ALL_RELAYS")]);
    r.event(60, HAL, 1, ASKS + 5, vec![]);
    r.fact(60, ASKED, q - 1, Fact::Seen("live", 0));
    r.held(61, HAL, 1, ASKS + 5, vec![]);
    for (n, author) in [(50, CAT), (54, DAN), (55, EVE), (56, FAY), (59, GUS)] {
        r.held(n, author, 1, WROTE, vec![]);
    }
    r.held(51, CAT, 3, ASKS, vec![]);
    r.held(52, CAT, 1, ASKS + 1, vec![]);
    r.held(53, CAT, 4, WROTE, vec![]);
    r.held(57, GUS, 1, ASKS + 1, vec![]);
    r.held(58, CAT, 5, WROTE, vec![]);
    r.write(&db).await;

    let urls = ["wss://asked.example", "wss://alias.example/path"];
    let expected = r.targets(&[ASKED, ALIAS], &urls, FROM, TO);
    let by_hand: BTreeSet<[u8; 32]> = [
        1, 6, 7, 11, 12, 1_000_014, 30, 31, 34, 35, // Ann
        40, // Bob
        50, 51, 58, // Cat
        55, // Eve
        59, // Gus
        61, // Hal
    ]
    .map(event_id)
    .into();
    assert_eq!(
        expected.iter().map(|t| t.0).collect::<BTreeSet<_>>(),
        by_hand
    );

    let collect = db.store_as("collect").await;
    // The alias address is the same relay.
    for asked in [ASKED, ALIAS] {
        let got = read_targets(&collect, asked, (FROM, TO), 100, 5).await;
        assert_eq!(
            got.into_iter().collect::<BTreeSet<_>>(),
            expected,
            "{asked}"
        );
    }
    // The other relay never gave a request, and a relay that no row names has none.
    for asked in [OTHER_B, OTHER_C] {
        assert_eq!(read_targets(&collect, asked, (FROM, TO), 100, 5).await, []);
    }
}

// Property: a session with no key is not asked for a target that the relay gave behind AUTH alone, where "not served"
// says nothing of the request; an authenticated one is, also under an anonymous horizon, which says nothing of that
// target but takes one that a session with no key got. Source of truth: docs/spec/data.md#silence ("Absence holds for
// one access class only"), and the lists by hand.
#[tokio::test]
async fn deletion_targets_by_access() {
    let db = TempDb::new().await;
    write_relays(&db).await;
    let mut r = Record::default();
    let q = FROM + H / 2;
    let behind = [Fact::Seen("req_auth", 0), Fact::Seen("live_auth", 0)];
    // 1 and 4: with no key. 2 and 5: behind the login alone. 3 and 6: both ways. 4 to 6 are under the horizon.
    for n in 1..=6 {
        r.event(n, ANN, 1, WROTE + u64::from(n), vec![]);
        if n % 3 != 2 {
            r.fact(n, ASKED, FROM - DAY, Fact::Seen("req", 0));
        }
        if n % 3 != 1 {
            behind.iter().for_each(|f| r.fact(n, ASKED, FROM - DAY, *f));
        }
    }
    r.facts
        .push(([0; 32], ASKED, q - H, Fact::Horizon(WROTE + 4, WROTE + 7)));
    r.request(100, ANN, 5, q, (1..=6).map(e).collect());
    r.write(&db).await;
    let store = db.store_as("collect").await;
    for (access, by_hand) in [(Access::Anon, &[1, 3][..]), (Access::Auth, &[1, 2, 3, 5])] {
        let got = targets_for(&store, ASKED, (FROM, TO), (100, 5), access).await;
        let got: BTreeSet<[u8; 32]> = got.into_iter().map(|t| t.0).collect();
        let by_hand = by_hand.iter().map(|n| event_id(*n)).collect();
        assert_eq!(got, by_hand, "{access:?}");
    }
}

// Property: a target counts as served by the last answer that says it, of this relay, of this claim and of a `created_at`
// in the window. Source of truth: the answers and the list by hand; docs/spec/collect.md#spot-checks ("Deleted
// targets").
#[tokio::test]
async fn served_targets_by_the_last_answer() {
    let db = TempDb::new().await;
    write_relays(&db).await;
    let answer = |n: u32, at: u64, relay: u32, asked: u64, claim: &str, outcome: &str| {
        let (id, session) = (hex::encode(event_id(n)), asked);
        format!(
            "({relay}, {session}, unhex('{id}'), {at}, 1, '{claim}', '{outcome}', toDateTime64({asked}, 3), 20000)"
        )
    };
    let target = |n, at, asked, outcome| answer(n, at, ASKED, asked, "deleted_target", outcome);
    let rows = [
        // 1: served. 2: served and then not. 3: not served and then served. 4: served, and the last request had no answer.
        target(1, WROTE, 100, "served"),
        target(2, WROTE, 100, "served"),
        target(2, WROTE, 200, "not_served"),
        target(3, WROTE, 100, "not_served"),
        target(3, WROTE, 200, "served"),
        target(4, WROTE, 100, "served"),
        target(4, WROTE, 200, "not_checkable"),
        // 5: no answer. 6: served as another claim. 7: served by another relay.
        target(5, WROTE, 100, "not_checkable"),
        answer(6, WROTE, ASKED, 100, "known", "served"),
        answer(7, WROTE, OTHER_B, 100, "deleted_target", "served"),
        // The first second of the window, the second before it, the last one, and the one after it.
        target(8, WROTE - 10, 100, "served"),
        target(9, WROTE - 11, 100, "served"),
        target(10, WROTE + 9, 100, "served"),
        target(11, WROTE + 10, 100, "served"),
    ];
    let sql = format!("INSERT INTO samples VALUES {}", rows.join(", "));
    db.clickhouse().query(&sql).execute().await.unwrap();
    let store = db.store_as("collect").await;
    let window = (WROTE - 10, WROTE + 10);
    let got = store.served_targets(RelayId(ASKED), window).await.unwrap();
    let got: BTreeSet<[u8; 32]> = got.into_iter().map(|id| id.0).collect();
    assert_eq!(got, [1, 3, 4, 8, 10].map(event_id).into());
}

// Property: a target that the relay had lost before it gave the request is not one that it held then: a removal in force
// at the first sighting of the request leaves the target out, a `gone` row or a horizon, also at that same time, unless
// a `back` row or a sighting by another method came after it; a removal after the request leaves it in, for the check
// asks what the relay did with it, and so does one of an audit that still ran when the request came: the relay can have
// dropped the target for it. Source of truth: `Record::targets`, from docs/spec/data.md#presence ("A removal in
// force"), and the list by hand.
#[tokio::test]
async fn deletion_targets_not_lost_before() {
    let db = TempDb::new().await;
    write_relays(&db).await;
    let mut r = Record::default();
    let q = FROM + H / 2;
    for n in 1..=13 {
        r.held(n, ANN, 1, WROTE + u64::from(n), vec![]);
    }
    // 1: lost before the request. 2: lost at its time. 3: lost after it.
    r.fact(1, ASKED, q - H, Fact::Gone);
    r.fact(2, ASKED, q, Fact::Gone);
    r.fact(3, ASKED, q + 1, Fact::Gone);
    // 4: back before the request. 5: back only after it. 6: lost, back and lost again.
    r.fact(4, ASKED, q - H, Fact::Gone);
    r.fact(4, ASKED, q - 1, Fact::Back);
    r.fact(5, ASKED, q - H, Fact::Gone);
    r.fact(5, ASKED, q + 1, Fact::Back);
    r.fact(6, ASKED, q - 3, Fact::Gone);
    r.fact(6, ASKED, q - 2, Fact::Back);
    r.fact(6, ASKED, q - 1, Fact::Gone);
    // 7: given again by another method at the time of the removal. 8: given again only after the request.
    r.fact(7, ASKED, q - H, Fact::Gone);
    r.fact(7, ASKED, q - H, Fact::Seen("live", 0));
    r.fact(8, ASKED, q - H, Fact::Gone);
    r.fact(8, ASKED, q + 1, Fact::Seen("live", 0));
    // 9: lost by another relay. 10: under a horizon. 11: at its end, which it does not hold; 3 stands at its start.
    r.fact(9, OTHER_B, q - H, Fact::Gone);
    r.facts
        .push(([0; 32], ASKED, q - H, Fact::Horizon(WROTE + 10, WROTE + 11)));
    r.facts
        .push(([0; 32], ASKED, q + 1, Fact::Horizon(WROTE, WROTE + 11)));
    r.facts
        .push(([0; 32], OTHER_B, q - H, Fact::Horizon(0, WROTE + 20)));
    // 12 and 13: lost, one below a horizon, in an audit that began before the request and ended after it.
    r.fact(12, ASKED, q - H, Fact::GoneIn(q + 1));
    let below = Fact::HorizonIn(WROTE + 13, WROTE + 14, q + 1);
    r.facts.push(([0; 32], ASKED, q - H, below));
    r.request(100, ANN, 5, q, (1..=13).map(e).collect());
    // A second request: the relay had lost 3 when it gave this one, and had 5 and 8 again.
    r.request(101, ANN, 5, q + 2, [1, 3, 5, 8].map(e).to_vec());
    r.write(&db).await;

    let store = db.store_as("collect").await;
    let expected = r.targets(&[ASKED, ALIAS], &[], FROM, q);
    let by_hand: BTreeSet<[u8; 32]> = [3, 4, 7, 9, 11, 12, 13].map(event_id).into();
    assert_eq!(
        expected.iter().map(|t| t.0).collect::<BTreeSet<_>>(),
        by_hand
    );
    let got = read_targets(&store, ASKED, (FROM, q), 100, 5).await;
    assert_eq!(got.into_iter().collect::<BTreeSet<_>>(), expected);

    let expected = r.targets(&[ASKED, ALIAS], &[], q, TO);
    let by_hand: BTreeSet<[u8; 32]> = [8].map(event_id).into();
    assert_eq!(
        expected.iter().map(|t| t.0).collect::<BTreeSet<_>>(),
        by_hand
    );
    let got = read_targets(&store, ASKED, (q, TO), 100, 5).await;
    assert_eq!(got.into_iter().collect::<BTreeSet<_>>(), expected);
}

// Property: `unexplained` counts the ids that no rule of the NIPs lets the relay drop: not one that a request of its own
// author names by its id or, up to the time of the request, by its coordinate, nor one of an author that vanished from an
// address of the relay, nor one whose expiration has passed; a request of another author, one to vanish from another
// relay and an expiration to come are no cause. A request to vanish never counts, and neither does an id with no body. The
// requests come from `deletion` up to its last day and from `events` after it: there one to vanish counts for every
// relay. Source of truth: the lists by hand, from docs/spec/statistics.md#removal-causes.
#[tokio::test]
async fn unexplained_removals() {
    let db = TempDb::new().await;
    write_relays(&db).await;
    let mut record = Record::default();
    let expires = |ms: i64| vec![tag("expiration", &(ms / 1_000).to_string())];
    let d = || vec![tag("d", "x")];
    for (n, author, kind, at, tags) in [
        (1, ANN, 1, WROTE, vec![]),
        (2, ANN, 1, WROTE, vec![]),
        (3, ANN, 1, WROTE, vec![]),
        (4, ANN, 1, WROTE, expires(TO)),
        (5, ANN, 1, WROTE, expires(TO + 1_000)),
        (6, BOB, 30_023, WROTE, d()),
        (7, BOB, 30_023, ASKS + 1, d()),
        (8, CAT, 1, WROTE, vec![]),
        (9, DAN, 1, WROTE, vec![]),
        (10, EVE, 1, WROTE, vec![]),
        (11, ANN, 5, WROTE, vec![e(77)]),
        (
            12,
            FAY,
            62,
            WROTE,
            vec![tag("relay", "wss://other.example")],
        ),
        (20, ANN, 5, ASKS, vec![e(2), e(11)]),
        (21, BOB, 5, ASKS, vec![e(3), a(30_023, BOB, "x")]),
        (
            22,
            CAT,
            62,
            ASKS,
            vec![tag("relay", "wss://alias.example/path")],
        ),
        (23, DAN, 62, ASKS, vec![tag("relay", "wss://other.example")]),
        (24, EVE, 62, ASKS, vec![tag("relay", "ALL_RELAYS")]),
    ] {
        record.event(n, author, kind, at, tags);
    }
    record.write(&db).await;
    let mut ids: Vec<(u64, EventId)> = (record.events.iter().take(12))
        .map(|e| (e.created_at, EventId(e.id)))
        .collect();
    ids.push((WROTE, EventId(event_id(13))));
    let collect = db.store_as("collect").await;
    let counted = async || {
        let mut found = Vec::new();
        for (id, n) in ids.iter().zip(1..) {
            let one = std::slice::from_ref(id);
            let is = collect.unexplained(RelayId(ASKED), one, TO, 10).await;
            if is.unwrap() == 1 {
                found.push(n);
            }
        }
        let all = collect.unexplained(RelayId(ASKED), &ids, TO, usize::MAX);
        assert_eq!(all.await.unwrap(), found.len());
        found
    };
    assert_eq!(counted().await, [1, 3, 5, 7, 11], "from `events`");

    let of = |key: [u8; 32]| format!("unhex('{}')", hex::encode(key));
    let (id2, id3, id11) = (of(event_id(2)), of(event_id(3)), of(event_id(11)));
    for sql in [
        format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca) VALUES \
             ('e', {id2}, {ann}, '', {ASKS}), ('e', {id11}, {ann}, '', {ASKS}), ('e', {id3}, {bob}, '', {ASKS}), \
             ('a', '30023:{b}:x', {bob}, '', {ASKS}), \
             ('v', {cat}, {cat}, 'wss://alias.example/path wss://z.example', {ASKS}), \
             ('v', {dan}, {dan}, 'wss://other.example', {ASKS}), ('v', {eve}, {eve}, '', {ASKS})",
            ann = of(ANN),
            bob = of(BOB),
            b = hex::encode(BOB),
            cat = of(CAT),
            dan = of(DAN),
            eve = of(EVE)
        ),
        "INSERT INTO derived_state (tbl, done_ins, state, updated) VALUES ('deletion', 20700, 'ok', now64(3))"
            .to_owned(),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
    let want = [1, 3, 5, 7, 9, 11];
    assert_eq!(counted().await, want, "from `deletion`");
    let enough = collect.unexplained(RelayId(ASKED), &[], TO, 10).await;
    assert_eq!(enough.unwrap(), 0);
}

// Property: a request counts in the span that holds its first sighting on the relay by any method, `(from, to]`: one
// first seen at `from` is not in it, one first seen at `to` is, and a later sighting in the span of a request that the
// relay gave before it, on an earlier insert day too, does not count; so of spans one after the other each request is in
// one. An empty span and one that ends before it starts give nothing. 30 targets give 20, by the seed. Source of truth:
// the times of the test, by hand.
#[tokio::test]
async fn deletion_targets_span() {
    let db = TempDb::new().await;
    write_relays(&db).await;
    let mut r = Record::default();
    for n in 1..=5 {
        r.held(n, ANN, 1, WROTE, vec![]);
    }
    r.request(101, ANN, 5, FROM, vec![e(1)]);
    r.request(102, ANN, 5, TO, vec![e(2)]);
    r.request(103, ANN, 5, FROM + 1, vec![e(3)]);
    r.fact(103, ASKED, TO + 1, Fact::Seen("req", 0));
    r.request(104, ANN, 5, FROM + 1, vec![e(4)]);
    r.fact(104, ASKED, FROM - DAY / 2, Fact::Seen("neg", 0));
    r.request(105, ANN, 5, TO + 1, vec![e(5)]);
    let later = TO + DAY;
    for n in 201..=230 {
        r.held(n, BOB, 1, WROTE, vec![]);
    }
    r.request(200, BOB, 5, later, (201..=230).map(e).collect());
    r.write(&db).await;

    let store = db.store_as("collect").await;
    let read = async |from, to| -> Vec<u32> {
        let got = read_targets(&store, ASKED, (from, to), 100, 5).await;
        let number = |t: &Target| u32::from_be_bytes(t.0[28..].try_into().unwrap());
        let mut got: Vec<u32> = got.iter().map(number).collect();
        got.sort_unstable();
        got
    };
    assert_eq!(read(FROM, TO).await, [2, 3]);
    assert_eq!(read(FROM - DAY, FROM).await, [1, 4]);
    assert_eq!(read(TO, TO + 1).await, [5]);
    for (from, to) in [(TO, TO), (TO, FROM), (FROM + 1, TO - 1)] {
        assert_eq!(read(from, to).await, [0_u32; 0]);
    }
    assert_eq!(read(TO + 1, later).await, (201..=230).collect::<Vec<_>>());

    let mut cuts = BTreeSet::new();
    for seed in [1, 2] {
        let whole = read_targets(&store, ASKED, (TO + 1, later), 100, seed).await;
        let cut = read_targets(&store, ASKED, (TO + 1, later), 20, seed).await;
        assert_eq!(cut, whole[..20], "seed {seed}");
        cuts.insert(cut);
    }
    assert_eq!(cuts.len(), 2, "both seeds gave the same 20 targets");
}

// Property: one read gives, of every relay, the deletion requests that a process finds at its start: those that the relay
// gave after the newest time up to which a session says that it asked targets, to the millisecond, and since the oldest time
// of the read; for a relay with no such session, all since then. So a session that says nothing moves nothing, whatever its
// start and its end, as one that goes on with the pieces of an older one, nor does one of a clock that was ahead. A request
// of one address is one of the others. Not one of an import nor an event of another kind. Of more than `most` a relay has
// the lowest by SHA-256 of the seed and the id, of its old ones and of the others each, whatever the other relays have.
// Restricted: read as the ClickHouse user `collect`. Source of truth: the rows, by hand from docs/spec/collect.md#spot-checks
// ("Deleted targets"), and a hash made here.
#[tokio::test]
async fn deletion_requests_before_the_start() {
    let db = TempDb::new().await;
    write_relays(&db).await;
    let oldest = AT - 7 * DAY;
    let mut r = Record::default();
    let mut gave = |n: u32, relay: u32, kind: u16, at: i64, src: u16| {
        let created = if n < 200 { ASKS } else { WROTE - 86_400 };
        r.event(n, ANN, kind, created, vec![]);
        r.fact(n, relay, at, Fact::Seen("live", src));
    };
    let asked = AT - 5 * H + 123;
    gave(1, ASKED, 5, asked, 0);
    gave(2, ASKED, 5, asked + 1, 0);
    gave(3, ASKED, 62, AT - H, 0);
    gave(4, ALIAS, 5, AT - 2 * H, 0);
    gave(5, ASKED, 1, AT - H, 0);
    gave(6, ASKED, 5, AT - H, 3);
    gave(7, OTHER_B, 5, oldest, 0);
    gave(8, OTHER_B, 5, oldest + 1, 0);
    for n in 100..160 {
        gave(n, 30, 5, AT - 3 * H, 0);
    }
    for n in 200..260 {
        gave(n, 30, 5, AT - 3 * H, 0);
    }
    r.write(&db).await;
    let session = |id, relay: u32, filter: String, started, status| Row {
        filter,
        started_ms: started,
        ..req(id, relay, 100, 200, started + H / 2, status)
    };
    let to = |ms: i64| format!(r#"{{"revisit":true,"targets_to":{ms}}}"#);
    let rows = [
        session(1, ASKED, to(asked - DAY), AT - DAY, "ok"),
        session(2, ASKED, to(asked), AT - 3 * H, "interrupted"),
        session(3, ASKED, "{}".to_owned(), AT - 2 * H, "ok"),
        session(4, ASKED, to(AT + DAY), AT + DAY + H, "ok"),
        session(5, OTHER_B, "{}".to_owned(), AT - 2 * H, "ok"),
    ];
    for row in &rows {
        insert(db.clickhouse(), row).await;
    }

    let (store, seed) = (db.store_as("collect").await, 0x0102_0304_0506_0708_u64);
    let read = async |most| -> GivenBefore {
        let got = store.deletion_requests((time(oldest), time(AT)), (most, seed));
        got.await.unwrap()
    };
    let got = read(50).await;
    assert_eq!(got.asked, HashMap::from([(RelayId(ASKED), asked)]));
    let of = |relay| -> BTreeSet<(u32, i64)> {
        let given = &got.requests[&(RelayId(relay), false)];
        assert!(given.iter().all(|g| g.created_at == ASKS));
        let number = |id: &EventId| u32::from_be_bytes(id.0[28..].try_into().unwrap());
        given.iter().map(|g| (number(&g.id), g.at_ms)).collect()
    };
    let of_asked = [(2, asked + 1), (3, AT - H), (4, AT - 2 * H)];
    assert_eq!(of(ASKED), BTreeSet::from(of_asked));
    // The alias has no session of its own, so it takes the older one of its relay too.
    assert_eq!(
        of(ALIAS),
        [(1, asked)].into_iter().chain(of_asked).collect()
    );
    assert_eq!(of(OTHER_B), BTreeSet::from([(8, oldest + 1)]));
    let place = |n: &u32| {
        let text = [&seed.to_be_bytes()[..], &event_id(*n)].concat();
        <[u8; 32]>::from(Sha256::digest(text))
    };
    let few = read(7).await;
    for (old, numbers) in [(false, 100..160), (true, 200..260)] {
        let mut many: Vec<u32> = numbers.collect();
        many.sort_by_key(place);
        let of_many = |got: &GivenBefore| -> Vec<EventId> {
            let of = &got.requests[&(RelayId(30), old)];
            of.iter().map(|g| g.id).collect()
        };
        let ids: Vec<EventId> = many.iter().map(|n| EventId(event_id(*n))).collect();
        assert_eq!(of_many(&got), ids[..50], "old: {old}");
        assert_eq!(of_many(&few), ids[..7], "old: {old}");
    }
    assert_eq!(got.requests.len(), 5);
}

// Property: a request whose row the locator lacks, as after an insert that was left out, gives its targets as any other,
// beside one that has its row. Source of truth: the lists of the test, by hand.
#[tokio::test]
async fn deletion_targets_of_a_request_with_no_locator() {
    let db = TempDb::new().await;
    write_relays(&db).await;
    let mut r = Record::default();
    for n in 1..=3 {
        r.held(n, ANN, 1, WROTE, vec![]);
    }
    r.held(4, BOB, 1, WROTE, vec![]);
    r.request(101, ANN, 5, TO, vec![e(1)]);
    r.request(102, ANN, 5, TO, vec![e(2)]);
    r.request(103, BOB, 5, TO, vec![e(3), e(4)]);
    r.write(&db).await;
    let lost = [101, 103].map(|n| format!("unhex('{}')", hex::encode(&event_id(n)[..8])));
    let sql = format!(
        "DELETE FROM id_index WHERE id8 IN ({}) SETTINGS mutations_sync = 2",
        lost.join(", ")
    );
    db.clickhouse().query_raw(&sql).execute().await.unwrap();
    let left = "SELECT count() FROM id_index WHERE kind = 5";
    let left = db.clickhouse().query(left).fetch_one::<u64>();
    assert_eq!(left.await.unwrap(), 1);
    let store = db.store_as("collect").await;
    let got = read_targets(&store, ASKED, (FROM, TO), 100, 5).await;
    let got: BTreeSet<[u8; 32]> = got.iter().map(|t| t.0).collect();
    assert_eq!(got, [1, 2, 4].map(event_id).into());
}

// Property: the largest inputs of the read. 1,101 requests, many more than collect holds of a relay, and one with 2,000 `e`
// tags give every target; one that many requests name is there once; the cut is the head of the whole order. Source of
// truth: the lists of the test, by hand.
#[tokio::test]
async fn deletion_targets_many() {
    let db = TempDb::new().await;
    write_relays(&db).await;
    let mut r = Record::default();
    for n in 1..=2_000 {
        r.held(n, ANN, 1, WROTE, vec![]);
    }
    r.request(10_000, ANN, 5, TO, (1..=2_000).map(e).collect());
    // Each request of Bob names an event of its own, and all of them the event 3,000.
    for n in 3_000..=4_100 {
        r.held(n, BOB, 1, WROTE, vec![]);
    }
    for n in 3_001..=4_100 {
        r.request(10_000 + n, BOB, 5, TO, vec![e(3_000), e(n)]);
    }
    r.write(&db).await;

    let store = db.store_as("collect").await;
    let whole = read_targets(&store, ASKED, (FROM, TO), 5_000, 5).await;
    assert_eq!(
        whole.iter().map(|t| t.0).collect::<BTreeSet<_>>(),
        (1..=2_000).chain(3_000..=4_100).map(event_id).collect()
    );
    let cut = read_targets(&store, ASKED, (FROM, TO), 20, 5).await;
    assert_eq!(cut, whole[..20]);
}

/// The most memory that the engine took for a read of targets in `db`, in MiB.
async fn peak_of_targets(db: &TempDb) -> u64 {
    let peak = "SELECT max(memory_usage) FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
                AND query LIKE '%groupArray((author, until%'";
    let peak: Vec<u64> = db.query_log(peak, 1).await;
    peak[0] >> 20
}

// Property: an author with many events and many requests to vanish takes neither the memory of the engine nor the place of
// another author: beside 40 of his requests over 30,000 events, more than one read draws, of which the relay held 3,000,
// the statement stays under 64 MiB, every target of the other author is found, and half of a sample is hers. Source of
// truth: `system.query_log`, and the events by hand.
#[tokio::test]
async fn deletion_targets_of_a_large_author() {
    let db = TempDb::without_fsync().await;
    write_relays(&db).await;
    let mut r = Record::default();
    let all = || vec![tag("relay", "ALL_RELAYS")];
    for n in 1..=30_000 {
        if n % 10 == 0 {
            r.held(n, BOB, 1, WROTE + u64::from(n), vec![]);
        } else {
            r.event(n, BOB, 1, WROTE + u64::from(n), vec![]);
        }
    }
    for n in 0..40 {
        r.request(100_000 + n, BOB, 62, TO - i64::from(n), all());
    }
    for n in 40_001..=40_020 {
        r.held(n, ANN, 1, WROTE, vec![]);
    }
    r.request(100_100, ANN, 62, TO, all());
    r.write(&db).await;

    let store = db.store_as("collect").await;
    let found = read_targets(&store, ASKED, (FROM, TO), 100_000, 5).await;
    let of_ann = |t: &&Target| (40_001..=40_020).any(|n| t.0 == event_id(n));
    assert_eq!(found.iter().filter(of_ann).count(), 20);
    assert!(found.len() > 500, "{}", found.len());
    let sample = read_targets(&store, ASKED, (FROM, TO), 20, 5).await;
    assert_eq!(sample, found[..20]);
    assert_eq!(sample.iter().filter(of_ann).count(), 10);
    let peak = peak_of_targets(&db).await;
    assert!(peak < 64, "{peak} MiB");
}

// Property: authors that share the first 4 bytes of their keys, which costs a stranger little, have a share each and not one
// share as if they were one: 40 of them with 2,500 events each take under 64 MiB. Source of truth: `system.query_log`.
#[tokio::test]
async fn deletion_targets_of_authors_with_one_start() {
    let db = TempDb::without_fsync().await;
    write_relays(&db).await;
    let mut r = Record::default();
    for n in 0..40_u8 {
        let mut author = BOB;
        author[31] = n;
        let first = u32::from(n) * 2_500;
        for n in first..first + 2_499 {
            r.event(n, author, 1, WROTE, vec![]);
        }
        r.held(first + 2_499, author, 1, WROTE, vec![]);
        let all = vec![tag("relay", "ALL_RELAYS")];
        r.request(200_000 + u32::from(n), author, 62, TO, all);
    }
    r.write(&db).await;

    let store = db.store_as("collect").await;
    read_targets(&store, ASKED, (FROM, TO), 20, 5).await;
    let peak = peak_of_targets(&db).await;
    assert!(peak < 64, "{peak} MiB");
}

// Property: with more authors than places the seed alone says whose turn comes, not the number of events: beside 39 authors
// with 50 targets each, Ann with one target is in about half of the samples of 20. Source of truth: 20 places for 40
// authors, over 12 seeds.
#[tokio::test]
async fn deletion_targets_of_more_authors_than_places() {
    let db = TempDb::without_fsync().await;
    write_relays(&db).await;
    let mut r = Record::default();
    let all = || vec![tag("relay", "ALL_RELAYS")];
    for n in 0..39_u8 {
        let first = u32::from(n) * 50;
        for n_of in first..first + 50 {
            r.held(n_of, [n; 32], 1, WROTE, vec![]);
        }
        r.request(100_000 + u32::from(n), [n; 32], 62, TO, all());
    }
    r.held(50_000, ANN, 1, WROTE, vec![]);
    r.request(100_100, ANN, 62, TO, all());
    r.write(&db).await;

    let store = db.store_as("collect").await;
    let mut of_ann = 0;
    for seed in 0..12 {
        let sample = read_targets(&store, ASKED, (FROM, TO), 20, seed).await;
        assert_eq!(sample.len(), 20);
        of_ann += usize::from(sample.iter().any(|t| t.0 == event_id(50_000)));
    }
    assert!((3..=9).contains(&of_ann), "{of_ann} of 12");
}

// Property: an `a` tag that a request holds many times counts once: 40 requests with 5,000 equal tags each over 2,000
// versions join 2,000 versions with 40 requests, not with 200,000 tags. Source of truth: `system.query_log`.
#[tokio::test]
async fn deletion_targets_of_a_tag_many_times() {
    let db = TempDb::without_fsync().await;
    write_relays(&db).await;
    let mut r = Record::default();
    for n in 1..=2_000 {
        r.held(n, BOB, 10_002, WROTE + u64::from(n), vec![]);
    }
    for n in 0..40 {
        let tags = vec![a(10_002, BOB, ""); 5_000];
        r.request(100_000 + n, BOB, 5, TO - i64::from(n), tags);
    }
    r.write(&db).await;

    let store = db.store_as("collect").await;
    let found = read_targets(&store, ASKED, (FROM, TO), 5_000, 5).await;
    assert_eq!(found.len(), 2_000);
    let joined = "SELECT max(ProfileEvents['JoinResultRowCount']) FROM system.query_log WHERE current_database = ? \
                  AND type = 'QueryFinish' AND query LIKE '%groupArray((author, until%'";
    let joined: Vec<u64> = db.query_log(joined, 1).await;
    assert!(
        (2_000..1_000_000).contains(&joined[0]),
        "{} rows",
        joined[0]
    );
}

// Property: a window whose relay did not serve every id that it listed there is asked once more after the next probe of
// the relay, and no other window is: a session after the probe covers it again, also when ids lack once more. A session
// that lacks nothing covers its part whatever the probes. Restricted: read as the ClickHouse user `collect`. Source of
// truth: the rows, and docs/spec/collect.md#history-asks, by hand.
#[tokio::test]
async fn lacking_window_is_asked_after_the_next_probe() {
    let db = TempDb::without_fsync().await;
    let neg = |id, t_from, t_to, ended_ms, missing| Row {
        method: "neg",
        missing,
        ..req(id, 7, t_from, t_to, ended_ms, "ok")
    };
    let probe = AT - DAY;
    let rows = [
        neg(1, 100, 200, AT - 2 * DAY, 3),
        neg(2, 200, 300, AT - 2 * DAY, 0),
        // The part of the first that a later session with every id covers.
        neg(3, 100, 120, AT - 2 * DAY, 0),
        neg(4, 400, 500, AT - 2 * DAY, 1),
        neg(5, 400, 500, AT, 1),
        neg(6, 600, 700, AT, 9),
    ];
    for r in &rows {
        insert(db.clickhouse(), r).await;
    }
    let history = coverage(&db.store_as("collect").await).await;
    let history = history.of(RelayId(7), []);
    let w = |t_from, t_to| Window { t_from, t_to };
    let all = [w(100, 300), w(400, 500), w(600, 700)];
    assert_eq!(history.covered(None, false), all);
    assert_eq!(history.covered(Some(rows[0].started_ms), false), all);
    assert_eq!(
        history.covered(Some(probe), false),
        [w(100, 120), w(200, 300), w(400, 500), w(600, 700)]
    );
    assert_eq!(history.covered(Some(AT), false), [w(100, 120), w(200, 300)]);
}

// Property: a window that a session read and does not claim (`"unclaimed":[a,b]` of its `filter`) counts as asked until the
// next probe of the relay, and for good while the relay refuses broad filters, whatever the session covers above it; a
// session that covers a part of it covers it for good. The piece that a session could not show whole
// (`"cut":[a,b]`) is a refused size with its top, and so is the older form, a session that ended `refused_size`; a range of
// several months is none, and a note of another form says nothing. Restricted: read as the ClickHouse user `collect`. Source
// of truth: the rows, and docs/spec/collect.md#set-proof and #req-walk, rule 13, by hand.
#[tokio::test]
async fn unclaimed_and_cut_windows() {
    let db = TempDb::without_fsync().await;
    let probe = AT - DAY;
    let row = |id, filter: &str, t_from, t_to, ended_ms, status| Row {
        method: "neg",
        filter: filter.into(),
        ..req(id, 7, t_from, t_to, ended_ms, status)
    };
    let old = AT - 2 * DAY;
    for r in [
        row(
            1,
            r#"{"since":100,"unclaimed":[100,200]}"#,
            200,
            200,
            old,
            "refused_size",
        ),
        // A walk: what it read above the place is covered.
        row(
            2,
            r#"{"since":300,"unclaimed":[320,350]}"#,
            350,
            400,
            old,
            "interrupted",
        ),
        row(3, "", 330, 340, old, "ok"),
        row(
            4,
            r#"{"since":500,"unclaimed":[500,600]}"#,
            600,
            600,
            AT,
            "refused_size",
        ),
        row(5, r#"{"since":700,"cut":[720,800]}"#, 800, 900, old, "ok"),
        row(
            6,
            r#"{"since":1000,"unclaimed":[5],"cut":"x"}"#,
            1_100,
            1_200,
            old,
            "ok",
        ),
        row(7, r#"{"since":1300}"#, 1_400, 1_400, old, "refused_size"),
    ] {
        insert(db.clickhouse(), &r).await;
    }
    let history = coverage(&db.store_as("collect").await).await;
    let history = history.of(RelayId(7), []);
    let w = |t_from, t_to| Window { t_from, t_to };
    let covered = [w(330, 340), w(350, 400), w(800, 900), w(1_100, 1_200)];
    let (now, read) = (w(500, 600), [w(100, 200), w(320, 400)]);
    let every = [&read[..], &[now], &covered[2..]].concat();
    assert_eq!(history.covered(None, false), every);
    assert_eq!(history.covered(Some(probe), true), every);
    let since = [&covered[..2], &[now], &covered[2..]].concat();
    assert_eq!(history.covered(Some(probe), false), since);
    assert_eq!(history.covered(Some(AT), false), covered);
    let mut refused: Vec<_> = history.refused.iter().map(|r| (r.top, r.status)).collect();
    refused.sort_unstable_by_key(|(top, _)| *top);
    let size = Status::RefusedSize;
    assert_eq!(refused, [(800, size), (1_400, size)]);
}

// Property: what a relay sends live in a day is the mean of its closed live sessions of the 7 days before its last end. A
// session that a kill cut has no count, so it lowers no mean, and one that is open, one of history, or less than an hour
// of live gives no number. Restricted: read as the ClickHouse user `collect`. Source of truth: the rows, and
// docs/spec/flow.md#live-cap ("What a relay sends"), by hand.
#[tokio::test]
async fn live_day_bytes_of_the_closed_sessions() {
    let db = TempDb::without_fsync().await;
    let now = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    );
    let now = now.unwrap();
    let live = |id, relay, hours: (i64, i64), bytes, status| Row {
        method: "live",
        started_ms: now - hours.0 * H,
        ended_ms: now - hours.1 * H,
        bytes,
        ..req(id, relay, 0, 0, now, status)
    };
    let rows = [
        live(1, 1, (30, 6), 2_400, "ok"),
        live(2, 1, (6, 0), 1_200, "interrupted"),
        // 9 days before the last end of the relay.
        live(3, 1, (240, 216), 9_000_000, "ok"),
        live(4, 2, (30, 6), 2_400, "ok"),
        live(5, 2, (6, 0), 0, "interrupted"),
        live(6, 3, (30, 0), 0, "interrupted"),
        live(7, 4, (1, 0), 0, "open"),
        Row {
            started_ms: now - H / 2,
            ..live(8, 5, (1, 0), 1_000, "ok")
        },
        Row {
            method: "req",
            ..live(9, 6, (30, 6), 2_400, "ok")
        },
    ];
    for r in &rows {
        insert(db.clickhouse(), r).await;
    }
    let days = db.store_as("collect").await.live_day_bytes().await.unwrap();
    assert_eq!(
        days,
        HashMap::from([(RelayId(1), 2_880), (RelayId(2), 2_400)])
    );
}

// Property: an audit asks for the causes of its missing ids in the memory of a statement of the smallest installation,
// 256 MiB, whatever the author asked for: 1,000 requests to vanish that name 19,000 relays each, 400 MB of text. Each one
// names the relay of the audit, so a condition on their text keeps them all. They explain why the note from before them is
// gone, and not why the note from after them is, whose id ends with a zero byte. Source of truth: the rows written here.
#[tokio::test]
async fn long_requests_fit_an_audit() {
    let db = TempDb::new().await;
    let at = AT / 1_000;
    let mut after = [8; 32];
    after[31] = 0;
    let gone = [(at, [7; 32]), (at + 120, after)];
    let author = "toFixedString('p', 32)";
    let mut writes = vec![
        "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
        format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name()),
        "INSERT INTO relays (id, url, network) VALUES (1, 'wss://m18999.example', 'clearnet')"
            .to_owned(),
        format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca) \
             SELECT 'v', substring({author}, 1, 32), {author}, \
                    arrayStringConcat(arrayMap(i -> concat('wss://m', toString(i), '.example'), \
                                               arrayFilter(i -> i != number, range(19000))), ' '), {at} + 60 \
             FROM numbers(1000) SETTINGS max_block_size = 64"
        ),
        // One part, as after its merges: a read of a small one is small.
        "OPTIMIZE TABLE deletion FINAL".to_owned(),
    ];
    for (created_at, id) in gone {
        let id = hex::encode(id);
        writes.push(format!(
            "INSERT INTO events (kind, pubkey, created_at, id, level) VALUES (1, {author}, {created_at}, unhex('{id}'), 'full')"
        ));
        writes.push(format!(
            "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events \
             WHERE id = unhex('{id}')"
        ));
    }
    for sql in writes {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
    let limits = "max_threads = 2, max_untracked_memory = 0, max_memory_usage = 268435456";
    let store = db.store_limited(limits).await;
    let gone = gone.map(|(created_at, id)| (u64::try_from(created_at).unwrap(), EventId(id)));
    let found = store.unexplained(RelayId(1), &gone, AT + 180_000, 9).await;
    assert_eq!(found.unwrap(), 1);
}

// Property: the first live session of each relay starts at the top of what its history covered, however many relays start
// at once. Hostile: 25,000 relays, whose ids alone are 275,000 bytes, above the 262,144 of one statement; the two that have
// a history stand first and last. Source of truth: the rows by hand.
#[tokio::test]
async fn a_first_gap_is_found_among_any_number_of_relays() {
    const TOP: u64 = 1_700_000_000;
    let db = TempDb::new().await;
    let known = chain_common::relays(&db, 2).await;
    for (id, relay) in (1..).zip(&known) {
        insert(
            db.clickhouse(),
            &req(id, relay.0, TOP - 60, TOP + id, AT, "ok"),
        )
        .await;
    }
    let mut relays: Vec<RelayId> = (0..24_998).map(|n| RelayId(4_000_000_000 + n)).collect();
    relays.insert(0, known[0]);
    relays.push(known[1]);
    let store = db.store_as("collect").await;
    let gaps = store.first_gaps(&relays).await.unwrap();
    let ms = |second: u64| i64::try_from(second * 1_000).unwrap();
    let want = [(known[0], ms(TOP + 1)), (known[1], ms(TOP + 2))];
    assert_eq!(gaps, HashMap::from(want));
}
