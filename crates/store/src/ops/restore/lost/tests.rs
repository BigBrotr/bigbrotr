use std::collections::BTreeMap;

use bigbrotr_core::time::Partition;
use futures_util::TryStreamExt;

use super::{OF_STANDING, forget, forgetting, pieces, words};
use crate::presence;
use crate::testkit::TempDb;
use crate::writer::{Looked, LookedAt};

const MONTH: u32 = 202_411;
/// The first second of November and of December 2024, by `date -u +%s`.
const NOV: i64 = 1_730_419_200;
const DEC: i64 = 1_733_011_200;

// Property: each row of a partition is in one piece of it, and no row of another one: the days of a month, and the months
// of the kinds that stand apart, which have every time. Source of truth: the first and the last second of March 2026 and
// of November 2024, by `date -u +%s`.
#[test]
fn a_partition_in_pieces_and_words() {
    let of = |p: u32, from: u64, last: u64| {
        format!("_partition_id = '{p}' AND created_at BETWEEN {from} AND {last}")
    };
    let days = pieces(202_603);
    assert_eq!(days.len(), 31);
    assert_eq!(days[0], of(202_603, 1_772_323_200, 1_772_409_599));
    assert_eq!(days[30], of(202_603, 1_774_915_200, 1_775_001_599));
    assert_eq!(pieces(0), ["_partition_id = '0'"]);
    let apart = pieces(OF_STANDING);
    assert_eq!(apart.len(), 2 + 20 * 12);
    assert_eq!(apart[0], of(OF_STANDING, 0, 1_577_836_799));
    assert!(apart.contains(&of(OF_STANDING, 1_730_419_200, 1_733_011_199)));
    assert_eq!(apart[241], of(OF_STANDING, 2_208_988_800, u64::MAX));
    assert_eq!(words("202603"), "March 2026");
    assert_eq!(words("2"), "kinds 0, 3, 5, 62 and 10002");
    assert_eq!(words("x"), "x");
}

// Property: with the partition of the kinds 0, 3, 5, 62 and 10002 lost no reading says that it asked one of them, each
// says of every other kind what it said, and one that asked no other kind is gone; a second run changes nothing. Source
// of truth: the kinds written here by hand, without the five.
#[tokio::test]
async fn no_reading_claims_the_lost_kinds() {
    let db = TempDb::new().await;
    let cases = [
        (
            "[(0,65535)]",
            "[(1,2),(4,4),(6,61),(63,10001),(10003,65535)]",
        ),
        ("[(1,1),(7,7)]", "[(1,1),(7,7)]"),
        (
            "[(0,1),(3,3),(62,62),(10000,10002)]",
            "[(1,1),(10000,10001)]",
        ),
        ("[(0,0),(3,3),(5,5),(62,62),(10002,10002)]", ""),
    ];
    for (relay, (asked, _)) in (1..).zip(&cases) {
        let sql = format!(
            "INSERT INTO readings (relay_url_id, started_at, ended_at, looks_at, kinds, created_from, created_to, outcome) \
             SELECT {relay}, toDateTime64(1000, 3), toDateTime64(1060, 3), 'past', {asked}, 0, 900, 'complete'"
        );
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let want: Vec<(u32, String)> = (1..)
        .zip(&cases)
        .filter(|(_, (_, left))| !left.is_empty())
        .map(|(relay, (_, left))| (relay, (*left).to_owned()))
        .collect();
    for _ in 0..2 {
        forget(db.store(), OF_STANDING).await.unwrap();
        let sql = "SELECT relay_url_id, toString(kinds) FROM readings FINAL ORDER BY relay_url_id";
        let left: Vec<(u32, String)> = db.clickhouse().query(sql).fetch_all().await.unwrap();
        assert_eq!(left, want);
    }
}

/// A row of `readings`: its relay, the start and the end in Unix milliseconds, `t_from`, `t_to` and `reached` (0 in a live
/// one), the outcome, the reason and the events of its answers.
type Row = (u32, i64, i64, i64, i64, i64, String, String, u64);

/// A reading of `[t_from, t_to)` down to `reached`, which ended for `reason`.
fn past(relay: u32, [t_from, t_to, reached]: [i64; 3], reason: &str) -> Row {
    let outcome = match reason {
        "" => "complete",
        "auth-required" => "refused",
        _ => "interrupted",
    };
    let (outcome, reason) = (outcome.to_owned(), reason.to_owned());
    (
        relay, 1_000, 61_000, t_from, t_to, reached, outcome, reason, 5,
    )
}

/// What live heard between two times, in seconds.
fn live(relay: u32, [start, end]: [i64; 2], reason: &str) -> Row {
    let of = past(relay, [0, 0, 0], reason);
    (relay, start * 1_000, end * 1_000, 0, 0, 0, of.6, of.7, 5)
}

/// `row` as it was written `n` seconds before its last writing, with what it had `reached` or heard by then.
fn earlier(row: &Row, n: i64, by_then: i64) -> Row {
    let mut row = row.clone();
    if row.4 == 0 {
        row.2 = by_then * 1_000;
    } else {
        (row.2, row.5) = (row.2 - n * 1_000, by_then);
        let is_whole = by_then <= row.3;
        (row.6, row.7) = match is_whole {
            true => ("complete".to_owned(), String::new()),
            false => ("interrupted".to_owned(), "goes-on".to_owned()),
        };
    }
    row
}

/// Puts `rows` into the table of readings, in one part for each month of their start. The rows of one reading stay apart,
/// as in a backup that was made before their merge.
async fn put(db: &TempDb, rows: &[Row]) {
    let rows: Vec<String> = rows
        .iter()
        .map(|(relay, start, end, t_from, t_to, reached, outcome, reason, received)| {
            let looks_at = if *t_to == 0 { "live" } else { "past" };
            format!(
                "({relay}, fromUnixTimestamp64Milli({start}), fromUnixTimestamp64Milli({end}), '{looks_at}', false, \
                 {t_from}, {t_to}, {reached}, '{outcome}', '{reason}', {received}, map('bad_sig', 2))"
            )
        })
        .collect();
    let sql = format!(
        "INSERT INTO readings (relay_url_id, started_at, ended_at, looks_at, with_auth, created_from, created_to, read_back_to, outcome, reason, \
           events_received, events_rejected) SETTINGS optimize_on_insert = 0 VALUES {}",
        rows.join(", ")
    );
    db.clickhouse().query(&sql).execute().await.unwrap();
}

/// Every reading as its last row has it, by relay and start.
async fn standing(db: &TempDb) -> Vec<Row> {
    let sql = "SELECT relay_url_id, toUnixTimestamp64Milli(started_at) AS start, toUnixTimestamp64Milli(ended_at), \
                 toInt64(created_from), toInt64(created_to), toInt64(read_back_to), toString(outcome), toString(reason), events_received \
               FROM readings FINAL ORDER BY relay_url_id, start";
    db.clickhouse().query(sql).fetch_all().await.unwrap()
}

/// What each relay was read of, in seconds, or heard of, in milliseconds, as collect asks at its start.
async fn claimed(db: &TempDb) -> BTreeMap<u32, Vec<(i64, i64)>> {
    let looked: Vec<Looked> = presence::looked(db.store()).try_collect().await.unwrap();
    let mut of = BTreeMap::<u32, Vec<(i64, i64)>>::new();
    for l in looked {
        let claim = match l.at {
            LookedAt::Heard { from_ms, until_ms } => (from_ms, until_ms),
            LookedAt::Read { window, .. } => {
                let [from, to] = [window.t_from, window.t_to].map(|t| i64::try_from(t).unwrap());
                (from, to)
            }
        };
        of.entry(l.relay.0).or_default().push(claim);
    }
    of
}

// Property: after `forget` no reading claims a second of the month, and each one keeps the rest of its claim: what is above
// the month, or what is below it when it has none above; a live one is parted around it. A stop behind any statement and
// a second run end in the same rows. Source of truth: the rule written here a second time, over every reading whose ends
// are at most two seconds from those of November 2024, each with the rows that it wrote while it went on.
#[tokio::test]
async fn no_reading_claims_a_lost_month() {
    let ends = [
        NOV - 2,
        NOV - 1,
        NOV,
        NOV + 1,
        DEC - 1,
        DEC,
        DEC + 1,
        DEC + 2,
    ];
    let mut rows = Vec::new();
    let mut want = BTreeMap::<u32, Vec<(i64, i64)>>::new();
    let mut relay = 0;
    for (from, to) in ends.iter().flat_map(|a| ends.map(|b| (*a, b))) {
        if from >= to {
            continue;
        }
        for reached in ends.into_iter().filter(|r| (from..=to).contains(r)) {
            relay += 1;
            let reason = if reached == from { "" } else { "turn-ended" };
            let last = past(relay, [from, to, reached], reason);
            let above = ends.into_iter().filter(|r| (reached + 1..=to).contains(r));
            rows.extend((1..).zip(above).map(|(n, r)| earlier(&last, n, r)));
            rows.push(last);
            let left = if to > DEC {
                (reached.max(DEC), to)
            } else {
                (reached, to.min(NOV))
            };
            if left.0 < left.1 {
                want.insert(relay, vec![left]);
            }
        }
        relay += 1;
        let last = live(relay, [from, to], "");
        let before = ends.into_iter().filter(|t| (from + 1..to).contains(t));
        rows.extend(before.map(|t| earlier(&last, 0, t)));
        rows.push(last);
        let is_beside = to <= NOV || from >= DEC;
        // The part below starts a millisecond late.
        let parts = match is_beside {
            true => vec![(from * 1_000, to * 1_000)],
            false => vec![(from * 1_000 + 1, NOV * 1_000), (DEC * 1_000, to * 1_000)],
        };
        let parts: Vec<_> = parts.into_iter().filter(|p| p.0 < p.1).collect();
        if !parts.is_empty() {
            want.insert(relay, parts);
        }
    }

    let db = TempDb::without_fsync().await;
    let run = async |sql: &str| db.clickhouse().query(sql).execute().await.unwrap();
    for stop in 0..=forgetting(Partition::new(MONTH).unwrap()).len() {
        run("TRUNCATE TABLE readings").await;
        put(&db, &rows).await;
        for sql in &forgetting(Partition::new(MONTH).unwrap())[..stop] {
            run(sql).await;
        }
        forget(db.store(), MONTH).await.unwrap();
        let once = standing(&db).await;
        assert_eq!(claimed(&db).await, want, "stopped behind {stop}");
        forget(db.store(), MONTH).await.unwrap();
        assert_eq!(standing(&db).await, once, "stopped behind {stop}");
        assert_eq!(claimed(&db).await, want, "twice, stopped behind {stop}");
    }
}

// Property: what is left of a reading says why it is not whole, once: `lost` where the month cut a whole one, its own
// reason where it had one, and no change where nothing was cut. What it counted is there once, also when an earlier row of
// a live one is not merged yet. Source of truth: the rows by hand.
#[tokio::test]
async fn what_is_left_of_a_reading_says_why() {
    let (below, above) = (NOV - 50, DEC + 50);
    let ms = 1_000;
    let part = |of: Row, start: i64, end: i64, received: u64| {
        (of.0, start, end, 0, 0, 0, of.6, of.7, received)
    };
    let cases = [
        // inside, over the lower end, over the upper one, over both
        (
            past(1, [NOV + 10, NOV + 20, NOV + 10], ""),
            vec![past(1, [NOV + 10, NOV + 20, NOV + 20], "lost-in-restore")],
        ),
        (
            past(2, [below, NOV + 20, below], ""),
            vec![past(2, [below, NOV, below], "")],
        ),
        (
            past(3, [DEC - 20, above, DEC - 20], ""),
            vec![past(3, [DEC - 20, above, DEC], "lost-in-restore")],
        ),
        (
            past(4, [below, above, below], ""),
            vec![past(4, [below, above, DEC], "lost-in-restore")],
        ),
        // stopped in the month, and below it
        (
            past(5, [below, above, DEC - 30], "no-answer"),
            vec![past(5, [below, above, DEC], "no-answer")],
        ),
        (
            past(6, [below, NOV + 20, NOV - 10], "turn-ended"),
            vec![past(6, [below, NOV, NOV - 10], "turn-ended")],
        ),
        // not down to the month, next to it, refused
        (
            past(7, [below, above, DEC], "turn-ended"),
            vec![past(7, [below, above, DEC], "turn-ended")],
        ),
        (
            past(8, [below, NOV, below], ""),
            vec![past(8, [below, NOV, below], "")],
        ),
        (
            past(9, [DEC, above, DEC], ""),
            vec![past(9, [DEC, above, DEC], "")],
        ),
        (
            past(10, [below, above, above], "auth-required"),
            vec![past(10, [below, above, above], "auth-required")],
        ),
        // live: inside, over the lower end, over the upper one, over both
        (live(11, [NOV + 10, NOV + 20], ""), vec![]),
        (
            live(12, [below, NOV + 20], "connection-lost"),
            vec![part(
                live(12, [0, 0], "lost-in-restore"),
                below * ms + 1,
                NOV * ms,
                5,
            )],
        ),
        (
            live(13, [DEC - 20, above], "connection-lost"),
            vec![part(
                live(13, [0, 0], "connection-lost"),
                DEC * ms,
                above * ms,
                5,
            )],
        ),
        (
            live(14, [below, above], ""),
            vec![
                part(
                    live(14, [0, 0], "lost-in-restore"),
                    below * ms + 1,
                    NOV * ms,
                    5,
                ),
                part(live(14, [0, 0], ""), DEC * ms, above * ms, 0),
            ],
        ),
    ];
    let db = TempDb::without_fsync().await;
    let mut rows = Vec::from([12, 14].map(|relay| live(relay, [below, NOV - 10], "")));
    rows.extend(cases.iter().map(|(row, _)| row.clone()));
    put(&db, &rows).await;
    forget(db.store(), MONTH).await.unwrap();
    let want: Vec<Row> = cases.into_iter().flat_map(|(_, left)| left).collect();
    assert_eq!(standing(&db).await, want);
    let sql = "SELECT relay_url_id FROM readings WHERE events_rejected != map('bad_sig', 2)";
    let bare: Vec<u32> = db.clickhouse().query(sql).fetch_all().await.unwrap();
    assert_eq!(
        bare,
        [14],
        "only the second part of a live one counts nothing"
    );
}
