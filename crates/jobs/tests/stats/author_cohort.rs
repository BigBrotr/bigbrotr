//! `author_cohort` (docs/spec/statistics.md#author-cohort), and when the whole tables of the month end run
//! (docs/spec/statistics.md#monthly-whole). Their clock is the last insert day that the tables they read hold.

use bigbrotr_jobs::Error;
use bigbrotr_jobs::stats::monthly::whole::{self, TABLES};
use bigbrotr_jobs::stats::run::Session;
use bigbrotr_store::governor::{Bulk, Turns};

use crate::rig::{D, DAY, Ev, ONE, Rig, hex32};
use crate::run::sent;

const ROWS: &str = "SELECT toString(class) AS c, month, key, sum(authors) FROM author_cohort \
                    GROUP BY c, month, key ORDER BY c, month, key";

/// The definition over `events`, as sets of (author, month), for the months that ended before 2026-12.
const DIRECT: &str = "\
WITH days AS (
  SELECT DISTINCT pubkey, toDate(toDateTime(created_at)) AS day FROM events
  WHERE kind NOT IN (445, 1059) AND created_at >= toUnixTimestamp('2020-01-01 00:00:00', 'UTC')
    AND created_at < toUnixTimestamp('2026-12-01 00:00:00', 'UTC')),
active AS (SELECT pubkey, toStartOfMonth(day) AS month, count() AS n FROM days GROUP BY pubkey, month),
range AS (SELECT pubkey, min(month) AS first, max(month) AS last, sum(n) AS total FROM active GROUP BY pubkey),
seen AS (SELECT pubkey, month FROM active)
SELECT c, month, key, count() FROM (
  SELECT 'cohort' AS c, active.month AS month, substring(toString(range.first), 1, 7) AS key
  FROM active INNER JOIN range USING pubkey
  UNION ALL
  SELECT 'days', month, ['1', '2-3', '4-7', '8-15', '16+'][1 + (n > 1) + (n > 3) + (n > 7) + (n > 15)] FROM active
  UNION ALL
  SELECT 'first_month', first, if(total = 1, 'one_day', if(first = last, 'one_month', 'more')) FROM range
  UNION ALL
  SELECT 'flow', active.month AS month,
         if((pubkey, active.month - INTERVAL 1 MONTH) IN seen, 'stayed', if(active.month = range.first, 'new', 'returned'))
  FROM active INNER JOIN range USING pubkey
  UNION ALL
  SELECT 'flow', month + INTERVAL 1 MONTH AS after, 'left' FROM active
  WHERE (pubkey, month + INTERVAL 1 MONTH) NOT IN seen AND after < '2026-12-01')
GROUP BY c, month, key ORDER BY c, month, key";

/// A rig where the two tables have a checkpoint and no row.
pub(crate) async fn rig() -> Rig {
    let rig = Rig::new().await;
    whole_rows(&rig).await;
    rig
}

/// The `derived` rows of the whole tables, as a rebuild makes them.
pub(crate) async fn whole_rows(rig: &Rig) {
    for table in TABLES {
        rig.checkpoint(table.name, D - 1, "ok").await;
    }
}

pub(crate) async fn session(rig: &Rig) -> Session {
    Session::open(rig.job()).await.unwrap()
}

/// Computes the table at `at` in `TABLES`.
pub(crate) async fn run_k(rig: &Rig, at: usize, k: u64) -> Option<i32> {
    whole::run(rig.job(), &session(rig).await, TABLES[at], &[], k)
        .await
        .unwrap()
}

/// One note of the author `author` on each of the days, counted from the first day of 1970.
fn notes(author: u8, days: &[u64]) -> Vec<Ev> {
    let on = |&day: &u64| {
        let id = hex32(author, day);
        Ev::new(1, &hex32(author, 1), day * DAY + u64::from(author), &id, D)
    };
    days.iter().map(on).collect()
}

/// The first days of 2026-08 to 2026-12.
const AUGUST: u64 = 20_666;
const SEPTEMBER: u64 = 20_697;
const OCTOBER: u64 = 20_727;
const NOVEMBER: u64 = 20_758;
const DECEMBER: u64 = 20_788;

fn fixture() -> Vec<Ev> {
    let run = |from: u64, n: u64| (from..from + n).collect::<Vec<u64>>();
    let mut events = [
        // Three months with a gap: new in August, left in September, returned in October, stayed in November.
        notes(
            1,
            &[vec![AUGUST], run(OCTOBER, 3), run(NOVEMBER, 5)].concat(),
        ),
        notes(2, &[OCTOBER + 30]),
        // Before 2020 too.
        notes(3, &[18_000, 18_261, SEPTEMBER, SEPTEMBER + 29]),
        // Dated after the run only.
        notes(4, &[DECEMBER + 20, 24_000]),
        // The running month beside the last ended one.
        notes(5, &[NOVEMBER + 29, DECEMBER]),
        notes(6, &[run(OCTOBER, 8), run(NOVEMBER, 16)].concat()),
        // The first and the last day of 2020-01, and the turn of a year.
        notes(7, &[18_262, 18_292]),
        notes(8, &[20_453, 20_454]),
    ]
    .concat();
    let wrap = |n: u8, day: u64| Ev::new(1059, &hex32(n, 1), day * DAY, &hex32(n, 7_000 + day), D);
    events.extend([
        wrap(9, NOVEMBER),
        wrap(2, NOVEMBER),
        Ev::new(445, &hex32(9, 1), OCTOBER * DAY, &hex32(9, 8_000), D),
        // Two events of one day.
        Ev::new(7, &hex32(2, 1), (OCTOBER + 30) * DAY, &hex32(2, 9), D),
        Ev::new(1, &hex32(4, 1), u64::MAX, &hex32(4, 9), D),
    ]);
    events
}

// Property: every cell equals its definition: new, left, returned and stayed over a gap, one day and one month, the days
// at each edge of a bucket, an author with an event before 2020 by its first month from 2020; an event dated after the
// run is in no cell, the running month has no row and makes no author of it `left`, and a gift wrap is no active day. In
// each ended month from 2020 the authors that are new, stayed or returned are those of `active_authors`. Source of truth:
// the direct query over `events`, and the cells of the first author, written by hand.
#[tokio::test]
async fn author_cohort_equals_direct() {
    let rig = rig().await;
    rig.write(&fixture()).await;
    rig.run(D).await;
    assert_eq!(run_k(&rig, 0, ONE).await, Some(D));
    let rows = rig.read(ROWS).await;
    assert_eq!(rows, rig.read(DIRECT).await);
    for cell in [
        "flow 2026-08-01 new 1",
        "flow 2026-09-01 left 1",
        "flow 2026-10-01 returned 1",
        "flow 2026-11-01 left 1",
        "flow 2026-11-01 stayed 2",
        "cohort 2026-11-01 2026-08 1",
        "first_month 2026-08-01 more 1",
        "first_month 2026-10-01 one_day 1",
        "first_month 2026-09-01 one_month 1",
        "days 2026-11-01 16+ 1",
        "days 2026-11-01 4-7 1",
    ] {
        assert!(rows.iter().any(|row| row == cell), "{cell}: {rows:?}");
    }
    let ends = "SELECT min(month), max(month), min(as_of), max(as_of) FROM author_cohort";
    assert_eq!(
        rig.read(ends).await,
        [format!("2020-01-01 2026-11-01 {D} {D}")]
    );
    let active = "SELECT start, n FROM active_authors FINAL WHERE period = 'month' \
                  AND start BETWEEN '2020-01-01' AND '2026-11-01' ORDER BY start";
    let flow = "SELECT month, sum(authors) FROM author_cohort WHERE class = 'flow' AND key != 'left' \
                GROUP BY month ORDER BY month";
    assert_eq!(rig.read(flow).await, rig.read(active).await);
}

// Property: three chunks give, summed, the cells of one: each chunk is one statement, a cell can have a row of each, and
// the exchange leaves no row of the run before. With one month there is no `left` row, and with no author no row. Source
// of truth: the run in one chunk, the rows counted here, and `system.query_log`.
#[tokio::test]
async fn chunks_sum() {
    let rig = rig().await;
    assert_eq!(run_k(&rig, 0, ONE).await, Some(D - 1));
    assert_eq!(rig.read(ROWS).await, Vec::<String>::new());
    let many: Vec<Ev> = (10..40)
        .flat_map(|n| notes(n, &[NOVEMBER, NOVEMBER + 2]))
        .collect();
    rig.write(&many).await;
    rig.run(D).await;
    run_k(&rig, 0, ONE).await;
    let month = [
        "cohort 2026-11-01 2026-11",
        "days 2026-11-01 2-3",
        "first_month 2026-11-01 one_month",
        "flow 2026-11-01 new",
    ];
    assert_eq!(rig.read(ROWS).await, month.map(|cell| format!("{cell} 30")));

    let mut events = fixture();
    events.iter_mut().for_each(|e| e.ins = D + 1);
    rig.write(&events).await;
    rig.run(D + 1).await;
    run_k(&rig, 0, ONE).await;
    let one = rig.read(ROWS).await;
    assert_eq!(one, rig.read(DIRECT).await);
    let before = sent(&rig, "author_cohort", 3).await.len();
    assert_eq!(before, 3);
    let rows: u64 = rig.read("SELECT count() FROM author_day").await[0]
        .parse()
        .unwrap();
    run_k(&rig, 0, rows.div_ceil(12)).await;
    assert_eq!(sent(&rig, "author_cohort", 6).await.len(), 6);
    assert_eq!(rig.read(ROWS).await, one);
    let apart =
        "SELECT max(n) FROM (SELECT count() AS n FROM author_cohort GROUP BY class, month, key)";
    assert_eq!(rig.read(apart).await, ["3"]);
}

// Property: a run that fails after its first chunk leaves the rows of the run before, the table `failed` and still due,
// and the next one begins again from the first chunk; so a reader never finds a part of a run. A run while a rebuild
// holds the table, or the day job a table that it reads, changes nothing, and so does one while such a table is `failed`
// or `rebuilding`. The role of `collect` cannot run it. Source of truth: the
// rows of the run before, the chunks counted here, and the locks that the test takes.
#[tokio::test]
async fn a_stopped_run_begins_again() {
    let rig = rig().await;
    rig.write(&fixture()).await;
    rig.run(D).await;
    run_k(&rig, 0, ONE).await;
    let old = rig.read(ROWS).await;
    let mut late = notes(20, &[NOVEMBER]);
    late[0].ins = D + 1;
    rig.write(&late).await;
    rig.run(D + 1).await;
    rig.pg("UPDATE job SET checkpoint = '202610' WHERE name = 'whole:author_cohort'")
        .await;
    let mine = session(&rig).await;
    let other = session(&rig).await;
    let due = async || whole::due(&mine, TABLES[0]).await.unwrap();
    let run = async || whole::run(rig.job(), &mine, TABLES[0], &[], 1).await;
    assert!(due().await);

    for name in ["rebuild:author_cohort", "day:author_day"] {
        assert!(other.try_lock(name).await.unwrap());
        assert_eq!(run().await.unwrap(), None, "{name}");
        other.unlock(name).await.unwrap();
    }
    for state in ["failed", "rebuilding"] {
        rig.checkpoint("author_day", D + 1, state).await;
        assert!(!due().await, "{state}");
        assert_eq!(run().await.unwrap(), None, "{state}");
    }
    rig.checkpoint("author_day", D + 1, "ok").await;
    let state = "SELECT state FROM derived_state FINAL WHERE tbl = 'author_cohort'";
    let before = rig.read(state).await;
    let turns = Turns::default();
    let guarded = whole::run(rig.in_turns(&turns), &mine, TABLES[0], &[], 1);
    let guarded = rig.beside(Bulk::Days, Box::pin(guarded)).await;
    assert!(matches!(guarded, Err(Error::HistoryGuard)), "{guarded:?}");
    assert_eq!(rig.read(state).await, before);
    let collect = rig.db.store_as("collect").await;
    let refused = whole::run(rig.job_on(&collect), &mine, TABLES[0], &[], 1).await;
    assert!(refused.unwrap_err().to_string().contains("privileges"));

    // The chunk of the author 8 is the first one that has a row of 2025-12.
    rig.ch("ALTER TABLE author_cohort ADD CONSTRAINT held CHECK month != '2025-12-01'")
        .await;
    let before = sent(&rig, "author_cohort", 1).await.len();
    let failed = run().await.unwrap_err().to_string();
    assert!(failed.contains("held"), "{failed}");
    let chunks = sent(&rig, "author_cohort", before + 1).await.len() - before;
    assert_eq!(rig.read(ROWS).await, old);
    assert_eq!(rig.read(state).await, ["failed"]);
    assert!(due().await);
    rig.ch("ALTER TABLE author_cohort DROP CONSTRAINT held")
        .await;
    assert_eq!(run().await.unwrap(), Some(D + 1));
    assert_eq!(rig.read(state).await, ["ok"]);
    assert!(!due().await);
    let new = rig.read(ROWS).await;
    assert_eq!(new, rig.read(DIRECT).await);
    assert_ne!(new, old);
    let all: usize = rig
        .read("SELECT intDiv(count() + 3, 4) FROM author_day")
        .await[0]
        .parse()
        .unwrap();
    let every = before + chunks + all;
    assert_eq!(sent(&rig, "author_cohort", every).await.len(), every);
    for name in ["rebuild:author_cohort", "day:author_day"] {
        assert!(other.try_lock(name).await.unwrap(), "{name} is free");
    }
}
