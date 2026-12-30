//! `relay_health_day` (docs/spec/data.md#census-derived).

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::RelayState;
use bigbrotr_core::relay_state::{self, Attempt, Outcome, Relay, Slice, Writer};
use bigbrotr_jobs::stats::{failed, health};
use bigbrotr_store::census_reads::Check;
use bigbrotr_store::coordination::Coordination;

use crate::rig::{D, Rig};

const MIN: i64 = 60_000;
const DAY_MS: i64 = 1_440 * MIN;
/// The first ms of the UTC day `D`.
const T0: i64 = 20_796 * DAY_MS;

fn time(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap())
}

/// A row of `checks`: of the census in its round, of collect with round 0. The documents are one byte 32 times.
#[derive(Clone, Copy)]
struct C {
    kind: &'static str,
    relay: u32,
    at: i64,
    round: u32,
    status: &'static str,
    reason: &'static str,
    ms: Option<u32>,
    http: Option<u16>,
    sockets: u16,
    last_at: Option<i64>,
    doc: Option<(u8, u8)>,
}

/// An `ok` check of `kind` that took `ms`.
fn ok(kind: &'static str, relay: u32, at: i64, round: u32, ms: u32) -> C {
    C {
        kind,
        relay,
        at,
        round,
        status: "ok",
        reason: "",
        ms: Some(ms),
        http: None,
        sockets: 0,
        last_at: None,
        doc: None,
    }
}

fn fail(kind: &'static str, relay: u32, at: i64, round: u32, reason: &'static str) -> C {
    C {
        status: "fail",
        reason,
        ms: None,
        ..ok(kind, relay, at, round, 0)
    }
}

/// An `ok` `open` with its `read`.
fn answer(relay: u32, at: i64, round: u32, open_ms: u32, read_ms: u32) -> [C; 2] {
    [
        ok("open", relay, at, round, open_ms),
        ok("read", relay, at, round, read_ms),
    ]
}

fn live(relay: u32, at: i64, last_at: i64) -> C {
    C {
        last_at: Some(last_at),
        ms: None,
        ..ok("live", relay, at, 0, 0)
    }
}

fn nip11(relay: u32, at: i64, round: u32, doc: (u8, u8)) -> C {
    C {
        doc: Some(doc),
        ..ok("nip11", relay, at, round, 5)
    }
}

async fn checks(rig: &Rig, rows: &[C]) {
    let null = |v: Option<String>| v.unwrap_or_else(|| "NULL".to_owned());
    let doc = |byte: u8| format!("repeat(char({byte}), 32)");
    let rows: Vec<String> = rows
        .iter()
        .map(|c| {
            format!(
                "('{}', {relay}, {relay}, fromUnixTimestamp64Milli({}), {}, 1, {}, '{}', '{}', {}, {}, {}, {}, {}, {})",
                c.kind,
                c.at,
                c.round,
                if c.round == 0 { 128 } else { 1 },
                c.status,
                c.reason,
                null(c.ms.map(|v| v.to_string())),
                null(c.http.map(|v| v.to_string())),
                c.sockets,
                null(c.last_at.map(|v| format!("fromUnixTimestamp64Milli({v})"))),
                null(c.doc.map(|d| doc(d.0))),
                null(c.doc.map(|d| doc(d.1))),
                relay = c.relay,
            )
        })
        .collect();
    rig.ch(&format!(
        "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, reason, ms, http_status, \
         host_sockets, last_at, doc, doc_norm) VALUES {}",
        rows.join(", ")
    ))
    .await;
}

async fn round(rig: &Rig, round: u32, from: i64, to: i64, status: &str) {
    rig.ch(&format!(
        "INSERT INTO rounds (round, monitor, started, finished, canary, status, subjects, families, vantage) VALUES \
         ({round}, 1, fromUnixTimestamp64Milli({from}), fromUnixTimestamp64Milli({to}), 'ok', '{status}', 1, 'v4', '')"
    ))
    .await;
}

/// `relay_state_log` rows: relay, time, from, to, health, round.
async fn log(rig: &Rig, rows: &[(u32, i64, &str, &str, &str, u32)]) {
    let rows: Vec<String> = rows
        .iter()
        .map(|(relay, at, from, to, health, round)| {
            format!(
                "({relay}, fromUnixTimestamp64Milli({at}), '{from}', '{to}', '{health}', '', 0, 'x', {round})"
            )
        })
        .collect();
    rig.ch(&format!(
        "INSERT INTO relay_state_log (relay, at, from_state, to_state, health, round_outcome, alias_of, reason, round) \
         VALUES {}",
        rows.join(", ")
    ))
    .await;
}

const ROWS: &str = "SELECT relay, toString(day), rounds, answered, limited, failed, refused, unknown, open_ok, read_ok, \
                    write_ok, open_p50_ms, read_p50_ms, state, health, left(lower(hex(doc)), 2), \
                    left(lower(hex(doc_norm)), 2) FROM relay_health_day FINAL ORDER BY day, relay";

/// The slices of the day `D` of the fixture, and how each is stored: round 1 is of the day before, round 3 is
/// `unknown`, and round 6 runs across the end of the day.
const ROUNDS: [(u32, i64, i64, &str); 6] = [
    (1, T0 - 5 * MIN, T0, "ok"),
    (2, T0, T0 + 5 * MIN, "ok"),
    (3, T0 + 5 * MIN, T0 + 10 * MIN, "unknown"),
    (4, T0 + 10 * MIN, T0 + 15 * MIN, "ok"),
    (5, T0 + 720 * MIN, T0 + 725 * MIN, "ok"),
    (6, T0 + 1_437 * MIN, T0 + 1_442 * MIN, "ok"),
];
const VALIDATED: i64 = T0 + 721 * MIN;

/// Relay 1 answers, is `limited` while a socket delivers, refuses, and changes its document at 23:59. Relay 2 fails,
/// gives an `unknown` check, and a 503 while a socket to its host is open. Relay 3 is an alias. Relay 5 has no row before
/// the day: it is validated in the middle of round 5. Relay 6 is a relay of collect alone, whose run of failed
/// connections began the day before. Relay 7 has a state,
/// an old document and no check, relay 8 a check of collect and no state, relay 9 an old document alone.
async fn a_day(rig: &Rig) {
    for (n, from, to, status) in ROUNDS {
        round(rig, n, from, to, status).await;
    }
    let before = T0 - 3 * DAY_MS;
    log(
        rig,
        &[
            (1, before, "", "active", "unknown", 0),
            (2, before, "", "active", "unknown", 0),
            (3, before, "", "active", "unknown", 0),
            (6, before, "", "active", "unknown", 0),
            (7, before, "", "dormant", "unknown", 0),
            (3, T0 - DAY_MS, "active", "alias", "unknown", 0),
            (1, T0 + 1, "active", "active", "up", 2),
            (2, T0 + 2, "active", "active", "down", 2),
            (5, VALIDATED, "", "active", "unknown", 0),
            (1, T0 + DAY_MS + MIN, "active", "active", "down", 6),
        ],
    )
    .await;
    let noon = T0 + 720 * MIN;
    let late = T0 + 1_439 * MIN;
    let mut rows = vec![
        // relay 1
        nip11(1, T0 - 2 * MIN, 1, (0xa1, 0xb1)),
        fail("open", 1, T0 + 11 * MIN, 4, "timeout"),
        live(1, T0 + 10 * MIN, T0 + 12 * MIN),
        ok("open", 1, noon, 5, 80),
        fail("read", 1, noon, 5, "rate-limited"),
        ok("write", 1, noon, 5, 7),
        nip11(1, late, 6, (0xa2, 0xb1)),
        nip11(1, T0 + DAY_MS + MIN, 6, (0xa3, 0xb3)),
        // relay 2: its document is of three days ago, and the last check found none
        nip11(2, before, 1, (0xc1, 0xd1)),
        fail("nip11", 2, T0 + 2, 2, "http"),
        fail("open", 2, T0 + 2, 2, "timeout"),
        C {
            status: "unknown",
            ..fail("open", 2, T0 + 10 * MIN, 4, "monitor")
        },
        C {
            http: Some(503),
            sockets: 1,
            ..fail("open", 2, noon, 5, "http")
        },
        // relay 6
        fail("open", 6, T0 - 4 * MIN, 0, "timeout"),
        fail("open", 6, T0 - 3 * MIN, 0, "timeout"),
        fail("open", 6, T0 + 3 * MIN, 0, "timeout"),
        live(6, noon + MIN, noon + 2 * MIN),
        nip11(7, before, 1, (0xe1, 0xf1)),
        nip11(9, before, 1, (0xe2, 0xf2)),
    ];
    rows.extend(answer(1, T0 + 1, 2, 40, 60));
    rows.extend(answer(1, T0 + 6 * MIN, 3, 9_000, 9_000));
    rows.extend(answer(1, late, 6, 20, 30));
    rows.extend(answer(2, T0 + DAY_MS + MIN, 6, 1, 1));
    rows.extend(answer(3, noon, 5, 11, 12));
    rows.extend(answer(5, noon, 5, 13, 14));
    rows.extend(answer(5, VALIDATED + 1, 5, 15, 16));
    rows.extend(answer(8, noon, 0, 17, 18));
    checks(rig, &rows).await;
}

/// The outcomes of the day `D` by relay (answered, limited, failed, refused, unknown): every stored round of the relays,
/// from the state that `a_day` gives each, through `core::relay_state::judge`, with slices made here.
async fn judged_again(rig: &Rig) -> BTreeMap<u32, [u16; 5]> {
    let mut out = BTreeMap::new();
    for id in 1..=8 {
        let since = match id {
            5 => VALIDATED,
            _ => T0 - 3 * DAY_MS,
        };
        let mut relay = Relay::validated(since);
        match id {
            3 => relay.state = RelayState::Alias,
            7 | 8 => (relay.state, relay.last_answered_ms) = (RelayState::Dormant, None),
            _ => {}
        }
        for (round, from, to, status) in ROUNDS {
            let from = from.max(since);
            if from >= to {
                continue;
            }
            let stored = rig
                .db
                .store()
                .census_rows(time(from), time(to))
                .await
                .unwrap();
            let mut slice = Slice {
                round,
                from_ms: from,
                to_ms: to,
                unknown: status == "unknown",
                live: Vec::new(),
                attempts: Vec::new(),
            };
            for row in stored.iter().filter(|r| r.relay == RelayId(id)) {
                match row.check {
                    Check::Open(open) => slice.attempts.push(Attempt {
                        at_ms: row.at_ms,
                        writer: match row.round {
                            0 => Writer::Collect,
                            _ => Writer::Census,
                        },
                        open,
                        read: None,
                    }),
                    Check::Read(read) => slice.attempts.last_mut().unwrap().read = Some(read),
                    Check::Live { last_at_ms } => slice.live.push((row.at_ms, last_at_ms)),
                }
            }
            let (after, rounds, _) = relay_state::judge(&relay, &slice);
            relay = after;
            for r in rounds {
                if slice.unknown || !(T0..T0 + DAY_MS).contains(&r.at_ms) {
                    continue;
                }
                let n = match r.outcome {
                    Outcome::Answered => 0,
                    Outcome::Limited => 1,
                    Outcome::Failed => 2,
                    Outcome::Refused => 3,
                    Outcome::Unknown => 4,
                };
                out.entry(id).or_insert([0; 5])[n] += 1;
            }
        }
    }
    out
}

// Property: a day has one row for each relay with a state at its end, a census check or a judged round in it, and each
// column is what the stored rows say: the outcomes of both writers' rounds, with a run of failures of collect that began
// the day before and no round of a slice stored `unknown`, of an alias, or from before a validation; the counts and
// medians of the census rows alone; state, health and document at the end of the day, a document from before the day
// included. A round that runs across midnight counts by the time of its check. With each row of the census there twice, as
// after a failed call for the disk, a rebuild writes the same. Source of truth: the rows of `a_day` and
// docs/spec/data.md#census-derived, worked out by hand; for the counts and medians a query of this test; for the outcomes
// `core::relay_state` over slices made here.
#[tokio::test]
async fn relay_health_day_equals_direct() {
    let rig = Rig::new().await;
    a_day(&rig).await;
    let now = time(T0 + DAY_MS + 15 * MIN);
    assert!(health::due(rig.job(), now).await.unwrap());
    // the day of round 1 is the first one
    assert_eq!(
        health::run(rig.job(), now).await.unwrap(),
        Some(vec![D - 1, D])
    );
    assert!(!health::due(rig.job(), now).await.unwrap());
    let got = rig
        .read(&format!(
            "SELECT * FROM ({ROWS}) WHERE `toString(day)` = '2026-12-09'"
        ))
        .await;
    assert_eq!(
        got,
        [
            // relay, day, rounds, answered, limited, failed, refused, unknown, open_ok, read_ok, write_ok, medians, state,
            // health, doc, doc_norm
            r"1 2026-12-09 4 2 1 0 1 0 3 2 1 40 30 active up a2 b1",
            r"2 2026-12-09 3 0 1 1 0 1 0 0 0 \N \N active down c1 d1",
            r"3 2026-12-09 0 0 0 0 0 0 1 1 0 11 12 alias unknown \N \N",
            r"5 2026-12-09 1 1 0 0 0 0 2 2 0 13 14 active unknown \N \N",
            r"6 2026-12-09 2 1 0 1 0 0 0 0 0 \N \N active unknown \N \N",
            r"7 2026-12-09 0 0 0 0 0 0 0 0 0 \N \N dormant unknown e1 f1",
            r"8 2026-12-09 1 1 0 0 0 0 0 0 0 \N \N   \N \N",
            r"9 2026-12-09 0 0 0 0 0 0 0 0 0 \N \N   e2 f2",
        ]
    );
    let outcomes = "SELECT relay, answered, limited, failed, refused, unknown FROM relay_health_day FINAL \
                    WHERE day = '2026-12-09' AND rounds > 0 ORDER BY relay";
    let again: Vec<String> = judged_again(&rig)
        .await
        .into_iter()
        .map(|(relay, n)| format!("{relay} {} {} {} {} {}", n[0], n[1], n[2], n[3], n[4]))
        .collect();
    assert_eq!(rig.read(outcomes).await, again);
    let adds_up = "SELECT count() FROM relay_health_day WHERE rounds != answered + limited + failed + refused + unknown";
    assert_eq!(rig.read(adds_up).await, ["0"]);
    // the element of rank ceil(n / 2) of the sorted times
    let direct = |kind: &str| {
        format!(
            "SELECT relay, count(), arraySort(groupArray(assumeNotNull(ms)))[intDiv(count() + 1, 2)] FROM checks \
             WHERE type = '{kind}' AND method < 128 AND status = 'ok' AND toDate(at, 'UTC') = '2026-12-09' AND round != 3 \
             GROUP BY relay ORDER BY relay"
        )
    };
    for kind in ["open", "read"] {
        let table = format!(
            "SELECT relay, {kind}_ok, {kind}_p50_ms FROM relay_health_day FINAL WHERE day = '2026-12-09' AND {kind}_ok > 0 \
             ORDER BY relay"
        );
        assert_eq!(rig.read(&table).await, rig.read(&direct(kind)).await);
    }

    let before = rig.read(ROWS).await;
    for table in ["checks", "rounds", "relay_state_log"] {
        rig.ch(&format!("INSERT INTO {table} SELECT * FROM {table}"))
            .await;
    }
    rig.pg("INSERT INTO job (name, state) VALUES ('rebuild:relay_health_day', 'queued')")
        .await;
    assert_eq!(
        health::run(rig.job(), now).await.unwrap(),
        Some(vec![D - 1, D])
    );
    assert_eq!(rig.read(ROWS).await, before);
}

// Property: a rebuild that a job row asks for writes every day again with the same rows, and its checkpoint counts it; a
// day is written once it has ended and the round of its end is stored, or a day later when no round comes any more; the
// day that has not ended has no row. Source of truth: the rows before the rebuild, the number of rounds of the fixture,
// and docs/spec/data.md#census-derived.
#[tokio::test]
async fn relay_health_day_rebuild() {
    let rig = Rig::new().await;
    assert!(!health::due(rig.job(), time(T0)).await.unwrap(), "no round");
    log(
        &rig,
        &[
            (1, T0 - DAY_MS, "", "active", "unknown", 0),
            (2, T0 - DAY_MS, "", "active", "unknown", 0),
        ],
    )
    .await;
    // 3 days and an hour of rounds of 5 min, with a relay that fails now and then and a round in 50 stored `unknown`
    let minutes = |n: &str| format!("fromUnixTimestamp64Milli({T0} + ({n}) * {})", 5 * MIN);
    rig.ch(&format!(
        "INSERT INTO rounds (round, monitor, started, finished, canary, status) \
         SELECT number + 1, 1, {}, {}, 'ok', if(number % 50 = 7, 'unknown', 'ok') FROM numbers(863)",
        minutes("number"),
        minutes("number + 1")
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, reason, ms) \
         SELECT type, relay, relay, {}, number + 1, 1, 1, if(bad, 'fail', 'ok'), if(bad, 'timeout', ''), \
                if(bad, NULL, cityHash64(number, relay, type) % 500) \
         FROM (SELECT number, arrayJoin([1, 2]) AS relay, arrayJoin(['open', 'read']) AS type, \
                      cityHash64(number, relay) % 5 = 0 AS bad FROM numbers(876)) WHERE NOT (bad AND type = 'read')",
        minutes("number")
    ))
    .await;

    // the last round of the third day is not stored yet: only the first two days are closed
    let end = T0 + 3 * DAY_MS;
    let now = time(end + 15 * MIN);
    let run = async |now| health::run(rig.job(), now).await.unwrap().unwrap();
    assert_eq!(run(now).await, [D, D + 1]);
    assert!(!health::due(rig.job(), now).await.unwrap());
    // the census stopped before it: the day is written a day later
    let stopped = time(end + DAY_MS);
    assert!(health::due(rig.job(), stopped).await.unwrap());
    rig.ch(&format!(
        "INSERT INTO rounds (round, monitor, started, finished, canary, status) \
         SELECT number + 1, 1, {}, {}, 'ok', 'ok' FROM numbers(863, 13)",
        minutes("number"),
        minutes("number + 1")
    ))
    .await;
    assert_eq!(run(now).await, [D + 2]);

    let before = rig.read(ROWS).await;
    let judged =
        "SELECT toString(day), relay, rounds FROM relay_health_day FINAL ORDER BY day, relay";
    // 288 rounds a day; the unknown ones are 7, 57, .. 257 of the first day, 307 .. 557 of the second, 607 .. 857
    let want: Vec<String> = ["2026-12-09", "2026-12-10", "2026-12-11"]
        .iter()
        .flat_map(|day| [1, 2].map(|relay| format!("{day} {relay} 282")))
        .collect();
    assert_eq!(rig.read(judged).await, want);

    // A failure with every day made, as of a read after the last checkpoint: the next run ends it.
    let coordination = Coordination::connect(&rig.db.postgres_url()).await.unwrap();
    let failed = async || -> Vec<String> {
        let standing = failed::standing(&coordination, now).await.unwrap();
        let own = standing.into_iter().filter(|f| f.table.waits_for.is_none());
        own.map(|f| f.table.table).collect()
    };
    let noted = r#"{"day": {"since_ms": 1, "tries": 1, "tried_ms": 1, "why": "time", "reason": "it took longer than it may", "waits_for": null}}"#;
    rig.pg(&format!(
        "INSERT INTO job (name, state, checkpoint) VALUES ('failed:relay_health_day', 'done', '{noted}')"
    ))
    .await;
    assert_eq!(failed().await, ["relay_health_day"]);
    assert!(health::due(rig.job(), now).await.unwrap());
    assert_eq!(run(now).await, [0; 0]);
    assert_eq!(failed().await, [""; 0]);
    assert!(!health::due(rig.job(), now).await.unwrap());

    rig.pg("INSERT INTO job (name, state) VALUES ('rebuild:relay_health_day', 'queued')")
        .await;
    assert!(health::due(rig.job(), now).await.unwrap());
    assert_eq!(run(now).await, [D, D + 1, D + 2]);
    assert_eq!(rig.read(ROWS).await, before);
    assert!(!health::due(rig.job(), now).await.unwrap());
    let row = rig
        .db
        .postgres()
        .query_one(
            "SELECT done_ins, epoch, state FROM derived WHERE tbl = 'relay_health_day'",
            &[],
        )
        .await
        .unwrap();
    let row: (i32, i32, String) = (row.get(0), row.get(1), row.get(2));
    assert_eq!(row, (D + 2, 2, "ok".to_owned()));

    // another process at work: nothing changes
    let other = bigbrotr_jobs::stats::run::Session::open(rig.job())
        .await
        .unwrap();
    assert!(other.try_lock("rebuild:relay_health_day").await.unwrap());
    assert_eq!(health::run(rig.job(), stopped).await.unwrap(), None);
}
