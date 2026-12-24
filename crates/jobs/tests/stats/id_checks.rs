//! `id_checks` (docs/spec/statistics.md#id-checks): the step of the insert day, its rebuild and the two rates of its view.

use bigbrotr_jobs::stats::rebuild::{self, Leaving, Removed};
use bigbrotr_store::canon::{self, Change};

use crate::rebuild::{prune_before, trigger};
use crate::rig::{D, DAY, Ev, ONE, Rig, T, after, hex32};

const ROWS: &str = "\
SELECT relay, month, claim, ins, served, not_served, not_checkable FROM id_checks FINAL ORDER BY relay, month, claim, ins";

/// The table from `samples`, with 3 as its canonical 1: each sample is one key of (address, session, id), however often
/// its row was written.
const DIRECT: &str = "\
SELECT if(relay = 3, 1, relay) AS r, toUInt32(formatDateTime(asked_at, '%Y%m')) AS month, claim, ins,
       uniqExactIf((relay, session, hex(id)), outcome = 'served'),
       uniqExactIf((relay, session, hex(id)), outcome = 'not_served'),
       uniqExactIf((relay, session, hex(id)), outcome = 'not_checkable')
FROM samples GROUP BY r, month, claim, ins ORDER BY r, month, claim, ins";

const RATES: &str = "\
SELECT relay, month, announced_served, announced_not_served, announced_not_checkable, announced_not_served_share,
       claimed_absent_served, claimed_absent_not_served, claimed_absent_not_checkable, claimed_absent_served_share
FROM bb_id_checks ORDER BY relay, month";

/// Noon of the first day of December, and the last millisecond before the month.
const DECEMBER: u64 = (T - 8 * DAY) * 1_000;
const NOVEMBER: u64 = DECEMBER - 1;

/// A rig with an event of December in the record: the first insert day of an event begins the days that close.
async fn rig() -> Rig {
    let rig = Rig::new().await;
    let first = Ev::new(1, &hex32(1, 1), T - 2 * DAY, &hex32(1, 1), D - 2);
    rig.write(&[first]).await;
    rig
}

/// The samples of one claim that `relay` got in one session, as many of each outcome as `outcomes` says, with ids of
/// their own.
struct Asked {
    relay: u32,
    session: u64,
    claim: &'static str,
    /// Served, not served, not checkable.
    outcomes: [u64; 3],
    /// Unix milliseconds.
    at: u64,
    ins: i32,
}

async fn write(rig: &Rig, samples: &[Asked]) {
    let mut rows = Vec::new();
    for (n, asked) in (1..).zip(samples) {
        let names = ["served", "not_served", "not_checkable"];
        for (of, (outcome, count)) in (1..).zip(names.into_iter().zip(asked.outcomes)) {
            for i in 0..count {
                // The number ends the id, so one id in 256 ends in a zero byte.
                let id = hex32(of, n << 32 | i);
                rows.push(sample(asked, &id, outcome));
            }
        }
    }
    insert(rig, &rows).await;
}

fn sample(asked: &Asked, id: &str, outcome: &str) -> String {
    let Asked {
        relay,
        session,
        claim,
        at,
        ins,
        ..
    } = asked;
    format!(
        "({relay}, {session}, unhex('{id}'), {at}, 1, '{claim}', '{outcome}', fromUnixTimestamp64Milli({at}, 'UTC'), {ins})"
    )
}

async fn insert(rig: &Rig, rows: &[String]) {
    rig.ch(&format!(
        "INSERT INTO samples (relay, session, id, created_at, kind, claim, outcome, asked_at, ins) VALUES {}",
        rows.join(", ")
    ))
    .await;
}

fn asked_in(relay: u32, session: u64, claim: &'static str, outcomes: [u64; 3]) -> Asked {
    Asked {
        relay,
        session,
        claim,
        outcomes,
        at: DECEMBER,
        ins: D,
    }
}

async fn rebuilt(rig: &Rig, tables: &[&str], removed: Removed<'_>, day: i32) -> rebuild::Report {
    let report = rebuild::run(rig.job(), tables, removed, after(day), ONE).await;
    let report = report.unwrap().unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    report
}

// Property: the table equals the direct query over `samples`, in both directions: one row per canonical relay, month of
// asked_at, claim and insert day, also of `deleted_target` and of answers that are only `not_checkable`; the rows of the
// other address of a relay count for the relay, a sample whose row was written twice counts once, one id asked in two
// sessions counts twice, two ids that differ in their last byte alone, 0 in one of them, are two, and the last
// millisecond of November is of November though its row is of December. A row of a day that is not closed is not in; a
// day with no sample adds nothing. The step that runs twice, and a rebuild from an empty table, give the same rows, the
// second one beside a table of the record. Source of truth: the rows written here, counted by hand, and the direct query.
#[tokio::test]
async fn id_checks_equals_direct() {
    let rig = rig().await;
    rig.checkpoint("id_checks", D - 2, "ok").await;
    write(
        &rig,
        &[
            asked_in(1, 1, "announced", [3, 2, 1]),
            asked_in(1, 2, "known", [1, 4, 0]),
            asked_in(1, 3, "elsewhere", [2, 0, 0]),
            asked_in(1, 4, "deleted_target", [1, 1, 1]),
            asked_in(3, 5, "announced", [10, 0, 0]),
            asked_in(2, 6, "known", [0, 0, 5]),
            Asked {
                ins: D - 1,
                ..asked_in(2, 7, "known", [0, 2, 0])
            },
            Asked {
                at: NOVEMBER,
                ..asked_in(2, 8, "announced", [300, 0, 0])
            },
        ],
    )
    .await;
    let [zero, one] = ["00", "01"].map(|last| format!("{}{last}", &hex32(0xee, 7)[..62]));
    let row = |session, id: &str| {
        let asked = asked_in(2, session, "elsewhere", [0; 3]);
        sample(&asked, id, "served")
    };
    let rows = [row(9, &zero), row(9, &one), row(10, &zero)];
    insert(&rig, &rows).await;
    insert(&rig, &rows[..2]).await;

    let expected = [
        format!("1 202612 known {D} 1 4 0"),
        format!("1 202612 announced {D} 13 2 1"),
        format!("1 202612 elsewhere {D} 2 0 0"),
        format!("1 202612 deleted_target {D} 1 1 1"),
        format!("2 202611 announced {D} 300 0 0"),
        format!("2 202612 known {} 0 2 0", D - 1),
        format!("2 202612 known {D} 0 0 5"),
        format!("2 202612 elsewhere {D} 3 0 0"),
    ];
    rig.run(D).await;
    assert_eq!(rig.read(ROWS).await, expected);
    assert_eq!(rig.read(DIRECT).await, expected);

    rig.checkpoint("id_checks", D - 1, "ok").await;
    rig.run(D + 1).await;
    assert_eq!(rig.read(ROWS).await, expected);

    rig.ch("TRUNCATE TABLE id_checks").await;
    // December is a month of the events and of the samples, October of the events alone.
    rig.write(&[Ev::new(1, &hex32(1, 1), T - 60 * DAY, &hex32(1, 2), D + 2)])
        .await;
    let open = Asked {
        ins: D + 2,
        ..asked_in(2, 11, "known", [1, 1, 1])
    };
    write(&rig, &[open]).await;
    let report = rebuilt(&rig, &["id_checks", "kind_day"], Removed::Keep, D + 1).await;
    let months: Vec<u32> = report.months.iter().map(|m| m.0).collect();
    assert_eq!(months, [202_610, 202_612, 202_611]);
    assert_eq!(rig.read(ROWS).await, expected);
}

// Property: a month of `samples` that a prune removed keeps its rows in a rebuild, also when the prune found no event to
// remove and wrote no row of `prune_log`, and a sample of the month that comes after it is added; the relay map that such
// rows were built with stays named. An address that a decision makes an alias counts for its canonical relay from the
// next trigger on, in the kept rows by the view. A rebuild with `--drop-removed` takes the rows of these months out but
// for what came again, and its plan names the months and as many rows as then leave the table; after it nothing is left
// to take out. Source of truth: the rows before and after each run and docs/spec/statistics.md#rebuild, step 5.
#[tokio::test]
async fn id_checks_keep_removed_months() {
    let rig = rig().await;
    rig.pg("UPDATE derived SET canon = 0, canon_removed = NULL, kept_months = '{}'")
        .await;
    let november = |session, outcomes, ins| Asked {
        at: NOVEMBER,
        ins,
        ..asked_in(2, session, "announced", outcomes)
    };
    write(
        &rig,
        &[
            november(1, [20, 5, 1], D),
            Asked {
                at: (T - 60 * DAY) * 1_000,
                ..asked_in(2, 5, "known", [0, 1, 0])
            },
            asked_in(2, 2, "announced", [1, 0, 0]),
            asked_in(1, 3, "announced", [4, 0, 0]),
        ],
    )
    .await;
    rig.run(D).await;
    let nothing = rebuild::leaving(rig.job(), "id_checks").await.unwrap();
    assert_eq!(nothing, Leaving::default());

    prune_before(&rig, "2026-12").await;
    let left = "SELECT (SELECT count() FROM samples), (SELECT count() FROM prune_log)";
    assert_eq!(rig.read(left).await, ["5 0"]);
    write(&rig, &[november(4, [0, 2, 0], D + 1)]).await;
    let october = format!("2 202610 known {D} 0 1 0");
    let kept = format!("2 202611 announced {D} 20 5 1");
    let again = format!("2 202611 announced {} 0 2 0", D + 1);
    let december = [
        format!("1 202612 announced {D} 4 0 0"),
        format!("2 202612 announced {D} 1 0 0"),
    ];
    let expected = [&december[0][..], &october, &kept, &again, &december[1]];
    for _ in 0..2 {
        rebuilt(&rig, &["id_checks"], Removed::Keep, D + 1).await;
        assert_eq!(rig.read(ROWS).await, expected);
    }
    let map = "SELECT canon, canon_removed FROM derived_state FINAL WHERE tbl = 'id_checks'";
    assert_eq!(rig.read(map).await, ["0 0"]);

    let change = Change {
        relay: 2,
        canonical: 1,
        since_ms: 0,
    };
    let version = canon::reload(rig.db.store(), &[change], "operator", 1)
        .await
        .unwrap();
    let report = trigger(&rig, D + 1).await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let merged = format!("1 202612 announced {D} 5 0 0");
    // The record has what came again, so it counts by the new map as every other row of the record.
    let again = format!("1 202611 announced {} 0 2 0", D + 1);
    assert_eq!(rig.read(ROWS).await, [&again[..], &merged, &october, &kept]);
    assert_eq!(rig.read(map).await, [format!("{version} 0")]);
    let of_a = [
        "wss://a.example 2026-10-01 0 0 0 \\N 0 1 0 0",
        "wss://a.example 2026-11-01 20 7 1 0.25925925925925924 0 0 0 \\N",
        "wss://a.example 2026-12-01 5 0 0 0 0 0 0 \\N",
    ];
    assert_eq!(rig.read(RATES).await, of_a);

    let plan = rebuild::leaving(rig.job(), "id_checks").await.unwrap();
    let removed = Leaving {
        months: vec![202_610, 202_611],
        rows: 2,
        ..Leaving::default()
    };
    assert_eq!(plan, removed);
    let before = rig.read(ROWS).await.len();
    let report = rebuilt(&rig, &["id_checks"], Removed::Drop(&plan.months), D + 1).await;
    assert_eq!(report.ended[0].not_counted, plan.months);
    let left = rig.read(ROWS).await;
    assert_eq!(left, [&again[..], &merged]);
    assert_eq!(plan.rows, u64::try_from(before - left.len()).unwrap());
    let plan = rebuild::leaving(rig.job(), "id_checks").await.unwrap();
    assert_eq!(plan, Leaving::default());
}

// Property: the two rates never share a count. A paged relay with only `known` samples has no "announced" rate, NULL and
// not 0, and one with only `not_checkable` answers has neither rate; a relay with `announced`, `known` and `elsewhere`
// samples has both, each from its own counts, also from fewer than 20 answers, whose number stands beside it; the rows of
// `deleted_target` move neither rate and make no row. Source of truth: the counts written here, divided by hand.
#[tokio::test]
async fn id_checks_rates_never_pooled() {
    let rig = rig().await;
    rig.ch(
        "INSERT INTO relays (id, url, network, host) VALUES (5, 'wss://c.example', 'clearnet', 5), \
         (6, 'wss://d.example', 'clearnet', 6)",
    )
    .await;
    write(
        &rig,
        &[
            asked_in(1, 1, "announced", [30, 10, 2]),
            asked_in(1, 2, "known", [1, 5, 0]),
            asked_in(3, 3, "elsewhere", [0, 10, 3]),
            asked_in(2, 4, "known", [0, 19, 1]),
            asked_in(5, 5, "announced", [0, 0, 4]),
            asked_in(5, 6, "known", [0, 0, 6]),
        ],
    )
    .await;
    rig.run(D).await;
    let rates = [
        "wss://a.example 2026-12-01 30 10 2 0.25 1 15 3 0.0625",
        "wss://b.example 2026-12-01 0 0 0 \\N 0 19 1 0",
        "wss://c.example 2026-12-01 0 0 4 \\N 0 0 6 \\N",
    ];
    assert_eq!(rig.read(RATES).await, rates);

    let deleted = [1, 2, 5, 6].map(|relay| asked_in(relay, 7, "deleted_target", [50, 60, 70]));
    write(&rig, &deleted).await;
    rig.checkpoint("id_checks", D - 1, "ok").await;
    rig.run(D).await;
    let counted = "SELECT sum(served + not_served + not_checkable) FROM id_checks FINAL WHERE claim = 'deleted_target'";
    assert_eq!(rig.read(counted).await, ["720"]);
    assert_eq!(rig.read(RATES).await, rates);
}
