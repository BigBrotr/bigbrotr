//! The seconds per health and the census times of a relay and day: `relay_reach`
//! (docs/spec/statistics.md#relay-reach).

use std::collections::BTreeMap;

use bigbrotr_jobs::Error;
use bigbrotr_jobs::stats::rebuild::{self, Removed};

use crate::rig::{D, DAY, Ev, ONE, Rig, T, TABLES, after, hex32};

const ROWS: &str = "SELECT relay, toUInt16(day), reachable_s, unreachable_s, unknown_s, refused_s, checks, open_ms, \
                    read_ms FROM relay_reach FINAL ORDER BY day, relay";
/// The day `D`, in ms.
const T0: u64 = T * 1_000;
const T1: u64 = (T + DAY) * 1_000;

/// A slice of the census, in ms.
#[derive(Clone, Copy)]
struct Round {
    n: u32,
    started: u64,
    finished: u64,
    status: &'static str,
}

/// A row of `relay_state_log`: from `at`, in ms, the health and the outcome of the latest round.
struct Change {
    relay: u32,
    at: u64,
    health: &'static str,
    outcome: &'static str,
    round: u32,
}

async fn rounds(rig: &Rig, rounds: &[Round]) {
    let rows: Vec<String> = rounds
        .iter()
        .map(|r| {
            format!(
                "({}, 1, fromUnixTimestamp64Milli({}, 'UTC'), fromUnixTimestamp64Milli({}, 'UTC'), 'ok', '{}', 9)",
                r.n, r.started, r.finished, r.status
            )
        })
        .collect();
    rig.ch(&format!(
        "INSERT INTO rounds (round, monitor, started, finished, canary, status, subjects) VALUES {}",
        rows.join(", ")
    ))
    .await;
}

async fn changes(rig: &Rig, changes: &[Change]) {
    let rows: Vec<String> = changes
        .iter()
        .map(|c| {
            format!(
                "({}, fromUnixTimestamp64Milli({}, 'UTC'), 'active', 'active', '{}', '{}', {})",
                c.relay, c.at, c.health, c.outcome, c.round
            )
        })
        .collect();
    rig.ch(&format!(
        "INSERT INTO relay_state_log (relay, at, from_state, to_state, health, round_outcome, round) VALUES {}",
        rows.join(", ")
    ))
    .await;
}

/// `(type, relay, at in ms, round, method, status, ms)`; no time: 0.
type Check = (&'static str, u32, u64, u32, u8, &'static str, u32);

async fn checks(rig: &Rig, checks: &[Check]) {
    let rows: Vec<String> = checks
        .iter()
        .map(|(kind, relay, at, round, method, status, ms)| {
            format!(
                "('{kind}', {relay}, {relay}, fromUnixTimestamp64Milli({at}, 'UTC'), {round}, 1, {method}, '{status}', \
                 nullIf({ms}, 0))"
            )
        })
        .collect();
    rig.ch(&format!(
        "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, ms) VALUES {}",
        rows.join(", ")
    ))
    .await;
}

/// The four counts of the seconds of the day `D`, reachable, unreachable, unknown and refused: at each second the last
/// row of the relay up to it, in a slice that is `ok`.
fn seconds(relay: u32, changes: &[Change], rounds: &[Round], last: u32) -> [u64; 4] {
    let mut count = [0; 4];
    for second in (T0..T1).step_by(1_000) {
        let judged = |r: &Round| {
            r.n <= last && r.status == "ok" && r.started <= second && second < r.finished
        };
        let state = changes
            .iter()
            .filter(|c| c.relay == relay && c.at <= second && c.round <= last)
            .max_by_key(|c| c.at);
        let state = state.filter(|_| rounds.iter().any(judged));
        let place = match state.map(|c| (c.health, c.outcome)) {
            Some((_, "refused")) => 3,
            None | Some((_, "unknown")) => 2,
            Some(("up", _)) => 0,
            Some(("down", _)) => 1,
            Some(_) => 2,
        };
        count[place] += 1;
    }
    count
}

/// Rounds of 5 min from `from`, in ms, one after the other, the first one with the number `n`.
fn every_five_minutes(n: u32, from: u64, count: u32) -> Vec<Round> {
    (0..count)
        .map(|i| {
            let started = from + u64::from(i) * 300_000;
            Round {
                n: n + i,
                started,
                finished: started + 300_000,
                status: "ok",
            }
        })
        .collect()
}

// Property: a row holds, for one address and day, the seconds with each health of a count second by second, whose four
// numbers add up to a day, and the census times of the day. The cases: changes between two seconds and two of them in
// one second; no round for two hours (a census gap); a refusal pause; a round of status `unknown`, and an outcome
// `unknown`; a `limited` round, whose relay stays up; a Tor relay with no row before the day; a relay down all day; an
// outage that collect alone saw, in the middle of a slice; a change by hand, with no outcome; a relay with a check of the
// day and no judgement yet. A relay that is first judged after the day has no row, and an alias address has its own. A
// check of collect, of an `unknown` round, of a later day or of another type is not in the row. A second run and a
// rebuild write the same rows, also when each row of the census is there twice, as after a failed call for the disk. Source of truth: the count of `seconds` over the changes written here, and the checks
// written here.
#[tokio::test]
async fn relay_reach_equals_direct() {
    let rig = Rig::new().await;
    rig.checkpoint("relay_reach", D - 1, "ok").await;
    rig.ch("INSERT INTO relays (id, url, network, host) VALUES (5, 'ws://hidden.onion', 'tor', 5)")
        .await;
    // Slices from 23:50:00.4 on the day before, with no round from 06:00 to 08:00. The last one crosses midnight.
    let mut slices = every_five_minutes(1, T0 - 599_600, 74);
    slices.extend(every_five_minutes(75, T0 + 28_800_250, 192));
    slices[100].status = "unknown";
    let open = *slices.last().unwrap();
    assert!(open.started < T1 && open.finished > T1);
    let last = open.n;
    slices.extend(every_five_minutes(last + 1, open.finished, 1));
    rounds(&rig, &slices).await;
    let row = |relay, at, health, outcome, round| Change {
        relay,
        at,
        health,
        outcome,
        round,
    };
    let log = [
        row(1, T0 - 5_000_500, "up", "answered", 1),
        row(1, T0 + 3_600_250, "up", "failed", 14),
        row(1, T0 + 7_200_999, "down", "failed", 26),
        row(1, T0 + 9_000_000, "up", "answered", 32),
        row(2, T0 - 90_000_000, "up", "answered", 1),
        row(2, T0 + 1_000_700, "up", "refused", 5),
        row(2, T0 + 40_000_100, "up", "answered", 112),
        row(3, T0 - 1, "up", "answered", 2),
        row(3, T0 + 5_000_001, "up", "limited", 18),
        row(3, T0 + 5_300_000, "up", "answered", 19),
        row(5, T0 + 4_000_500, "up", "answered", 15),
        row(5, T0 + 50_000_500, "unknown", "unknown", 145),
        row(5, T0 + 51_000_500, "up", "failed", 149),
        row(6, 1_000_000_000_000, "down", "failed", 1),
        // A row that no round up to the open one wrote.
        row(6, T1 - 2_000, "up", "answered", last + 1),
        row(7, T0 - 7_000, "up", "answered", 1),
        row(7, T0 + 30_100_300, "down", "failed", 80),
        row(7, T0 + 33_000_600, "up", "answered", 90),
        row(8, T0 + 60_000_100, "down", "failed", 179),
        row(8, T0 + 60_000_900, "up", "answered", 179),
        row(8, T0 + 70_000_000, "down", "", 0),
        row(9, T1 - 500, "up", "answered", last),
        row(10, T1 + 1_000, "up", "answered", last),
        row(11, T1 + 1_000, "up", "answered", last),
    ];
    changes(&rig, &log).await;
    let at = T0 + 100_000;
    let unknown = slices[100];
    checks(
        &rig,
        &[
            ("open", 1, T0, 2, 1, "ok", 80),
            ("open", 1, T1 - 1, last, 1, "ok", 40),
            ("open", 1, at, 3, 1, "fail", 5_000),
            ("open", 1, at + 1, 3, 1, "ok", 0),
            ("open", 1, at + 2, 3, 1, "skip", 7),
            ("open", 1, at, 0, 128, "ok", 8),
            ("open", 1, T0 - 1, 2, 1, "ok", 9),
            ("open", 1, T1, last, 1, "ok", 10),
            ("open", 1, unknown.started, unknown.n, 1, "ok", 11),
            ("nip11", 1, at, 3, 1, "ok", 12),
            ("read", 1, T0, 2, 1, "ok", 300),
            ("read", 1, at, 3, 1, "ok", 200),
            ("read", 1, at + 1, 3, 1, "fail", 13),
            ("open", 5, T0 + 4_000_000, 15, 1, "ok", 2_500),
            ("open", 10, T1 - 9_000, last, 1, "ok", 70),
        ],
    )
    .await;
    rig.run(D).await;

    let mut of_checks = BTreeMap::from([
        (1, "4 [40,80] [200,300]"),
        (5, "1 [2500] []"),
        (10, "1 [70] []"),
    ]);
    let mut expected = Vec::new();
    for relay in [1, 2, 3, 5, 6, 7, 8, 10] {
        let count = seconds(relay, &log, &slices, last);
        assert_eq!(count.iter().sum::<u64>(), DAY);
        let count = count.map(|n| n.to_string()).join(" ");
        let checks = of_checks.remove(&relay).unwrap_or("0 [] []");
        expected.push(format!("{relay} {D} {count} {checks}"));
    }
    assert_eq!(rig.read(ROWS).await, expected);
    // Relay 6 is down in every judged second: the two hours of the gap and the unknown round are left.
    assert_eq!(expected[4], format!("6 {D} 0 78900 7500 0 0 [] []"));
    for table in ["checks", "rounds", "relay_state_log"] {
        rig.ch(&format!("INSERT INTO {table} SELECT * FROM {table}"))
            .await;
    }
    assert_eq!(rig.read("SELECT count() FROM checks").await, ["30"]);
    rig.checkpoint("relay_reach", D - 1, "ok").await;
    rig.run(D).await;
    assert_eq!(rig.read(ROWS).await, expected);
    rig.ch("TRUNCATE TABLE relay_reach").await;
    let report = rebuild::run(rig.job(), &["relay_reach"], Removed::Keep, after(D), ONE).await;
    assert!(report.unwrap().unwrap().failed.is_empty());
    let rebuilt = rig.read(ROWS).await;
    let (before, day) = rebuilt.split_at(rebuilt.len() - expected.len());
    assert_eq!(day, expected);
    // The rebuild starts on the day of the first round.
    let of_day_before = format!(" {} ", D - 1);
    assert!(before.len() == 4 && before.iter().all(|row| row.contains(&of_day_before)));
}

// Property (race): the day of the census ends with the round that is open at midnight. Until that round has finished the
// step of `D` writes no row, though the insert day is closed and the other tables have it, and the table keeps its
// checkpoint; then the checks of that round before midnight are in the row of `D`, those after it are not, and a second
// run writes the same row. The next day waits for a round after its own end, however long. With no round a rebuild is
// refused, and nothing asks for one; with one, the next check of `maintain` builds the table, though the record holds no
// event and so no insert day is closed. Source of truth: docs/spec/statistics.md#reach-cut, and the checks written here.
#[tokio::test]
async fn day_after_its_round() {
    let rig = Rig::new().await;
    let build =
        async || rebuild::run(rig.job(), &["relay_reach"], Removed::Keep, after(D), ONE).await;
    let refused = build().await;
    assert!(matches!(refused, Err(Error::NoRound)), "{refused:?}");
    let state = async || {
        let sql = "SELECT done_ins, state FROM derived WHERE tbl = 'relay_reach'";
        let row = rig.db.postgres().query_opt(sql, &[]).await.unwrap();
        row.map(|r| (r.get::<_, i32>(0), r.get::<_, String>(1)))
    };
    let trigger = async || rebuild::trigger(rig.job(), after(D), ONE).await.unwrap();
    assert!(trigger().await.is_none());
    assert_eq!(state().await, None);

    let slices = every_five_minutes(1, T0 - 150_000, 290);
    let (stored, open) = slices.split_at(288);
    assert!(open[0].started < T1 && open[0].finished > T1);
    rounds(&rig, stored).await;
    changes(
        &rig,
        &[Change {
            relay: 1,
            at: T0,
            health: "up",
            outcome: "answered",
            round: 1,
        }],
    )
    .await;
    checks(&rig, &[("open", 1, T0 + 500, 1, 1, "ok", 80)]).await;
    let at = |day: i32| Some((day, "ok".to_owned()));
    let built = trigger().await.unwrap();
    assert_eq!(built.ended.len(), 1, "{:?}", built.ended);
    assert_eq!(rig.read(ROWS).await, [""; 0]);
    assert_eq!(state().await, at(D - 1));
    let note = Ev::new(1, &hex32(1, 1), T, &hex32(1, 1), D);
    rig.write(&[note]).await;
    // The pass of D, then the tables that are made whole.
    assert_eq!(rig.run(D).await.days.len(), 2);
    // And `relay_reach`, and the health, which the rebuild counted.
    assert_eq!(rig.checkpoints().await.len(), TABLES.len() + 2);
    assert_eq!(rig.read(ROWS).await, [""; 0]);
    assert_eq!(state().await, at(D - 1));
    assert!(rig.run(D).await.days.is_empty());

    checks(
        &rig,
        &[
            ("open", 1, T1 - 10, 289, 1, "ok", 60),
            ("open", 1, T1 + 10, 289, 1, "ok", 70),
        ],
    )
    .await;
    rounds(&rig, &open[..1]).await;
    let row = [format!("1 {D} {DAY} 0 0 0 2 [60,80] []")];
    for _ in 0..2 {
        assert_eq!(rig.run(D).await.days.len(), 1);
        assert_eq!(rig.read(ROWS).await, row);
        assert_eq!(state().await, at(D));
        rig.checkpoint("relay_reach", D - 1, "ok").await;
    }
    rounds(&rig, &open[1..]).await;
    rig.run(D + 1).await;
    assert_eq!(state().await, at(D));
    assert_eq!(rig.read(ROWS).await, row);
}

// Property: the four numbers add up to a day also when the clock of the host was set back, and two rounds hold the same
// hour. Source of truth: the count of `seconds`, which asks for each second whether any round holds it.
#[tokio::test]
async fn a_clock_set_back_counts_each_second_once() {
    let rig = Rig::new().await;
    rig.checkpoint("relay_reach", D - 1, "ok").await;
    let mut slices = every_five_minutes(1, T0 - 300_000, 145);
    let back = slices[144].finished - 3_600_000;
    slices.extend(every_five_minutes(146, back, 157));
    let last = slices[slices.len() - 1].n;
    rounds(&rig, &slices).await;
    let row = |relay, at, health| Change {
        relay,
        at,
        health,
        outcome: "answered",
        round: 1,
    };
    let log = [
        row(1, T0 - 5_000, "up"),
        row(2, T0 - 5_000, "up"),
        row(2, back + 60_000, "down"),
    ];
    changes(&rig, &log).await;
    rig.run(D).await;
    let expected = [1, 2].map(|relay| {
        let [up, down, unknown, refused] = seconds(relay, &log, &slices, last);
        assert_eq!([up + down, unknown, refused], [DAY, 0, 0]);
        format!("{relay} {D} {up} {down} 0 0 0 [] []")
    });
    assert_eq!(rig.read(ROWS).await, expected);
}

// Property (order): a day that `relay_reach` has before its insert day is closed keeps its turn in `headline_log`: the
// step of the census writes no row there, and the job of the insert day writes them once it is closed. Source of truth:
// docs/spec/statistics.md#headline-log ("written once per closed day"), and the one note written here.
#[tokio::test]
async fn a_census_day_takes_no_headline_day() {
    let rig = Rig::new().await;
    rounds(&rig, &every_five_minutes(1, T0 - 150_000, 290)).await;
    rebuild::trigger(rig.job(), after(D), ONE)
        .await
        .unwrap()
        .unwrap();
    rig.checkpoint("relay_reach", D - 1, "ok").await;
    let headlines = "SELECT concat(toString(toUInt16(insert_day)), ' ', name) FROM headline_log \
                     WHERE name = 'events_total' ORDER BY ALL";
    let ran = rig.run(D).await;
    assert_eq!((ran.closed, ran.days.len()), (None, 1));
    assert_eq!(rig.read(headlines).await, [""; 0]);

    rig.write(&[Ev::new(1, &hex32(1, 1), T, &hex32(1, 1), D)])
        .await;
    assert_eq!(rig.run(D).await.closed, Some(D));
    assert_eq!(rig.read(headlines).await, [format!("{D} events_total")]);
}
