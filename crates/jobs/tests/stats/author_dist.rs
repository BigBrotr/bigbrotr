//! `author_dist` (docs/spec/statistics.md#author-dist).

use std::pin::pin;

use bigbrotr_jobs::stats::monthly::whole::{self, TABLES};
use bigbrotr_jobs::stats::rebuild::{self, Removed};
use bigbrotr_jobs::stats::run::Job;
use bigbrotr_jobs::{Error, NoRoom};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::governor::Turns;

use crate::author_cohort::{rig, run_k, session};
use crate::rig::{D, DAY, Ev, ONE, Rig, T, after, hex32};

const ALL: &str =
    "SELECT toString(metric) AS m, b, sum(authors) FROM author_dist GROUP BY m, b ORDER BY m, b";
/// The metrics of the events and the relays of an author, and those of the lists and the reports.
const ROWS: &str = "SELECT toString(metric) AS m, b, sum(authors) FROM author_dist WHERE m NOT IN \
    ('followers', 'follows', 'list_age', 'mutual', 'muted_by', 'reports_recd') GROUP BY m, b ORDER BY m, b";
const GRAPH: &str = "SELECT toString(metric) AS m, b, sum(authors) FROM author_dist WHERE m IN \
    ('followers', 'follows', 'list_age', 'mutual', 'muted_by', 'reports_recd') GROUP BY m, b ORDER BY m, b";

/// The definition over `events` and `sightings`. The bits of a number are those of its binary form.
const DIRECT: &str = "\
WITH ev AS (SELECT DISTINCT pubkey, kind, created_at, id, ins FROM events),
bits AS (SELECT pubkey, length(trimLeft(bin(count()), '0')) AS events, least(uniqExact(kind), 50) AS kinds,
                length(trimLeft(bin(max(created_at) - min(created_at)), '0')) AS lifetime, min(ins) AS first
         FROM ev WHERE kind NOT IN (445, 1059) GROUP BY pubkey),
seen AS (SELECT DISTINCT ev.pubkey AS pubkey, if(s.relay = 3, 1, s.relay) AS relay
         FROM ev INNER JOIN sightings AS s ON s.id = ev.id WHERE ev.kind NOT IN (445, 1059) AND s.relay != 4)
SELECT m, b, count() FROM (
  SELECT 'events' AS m, events AS b FROM bits
  UNION ALL SELECT 'kinds', kinds FROM bits
  UNION ALL SELECT 'lifetime', lifetime FROM bits
  UNION ALL SELECT 'first_ins', toYYYYMM(toDate(first)) FROM bits
  UNION ALL SELECT 'one_time_keys', 0 FROM ev GROUP BY pubkey HAVING countIf(kind NOT IN (445, 1059)) = 0
  UNION ALL SELECT 'seen_on_relays', least(count(), 100) FROM seen GROUP BY pubkey)
GROUP BY m, b ORDER BY m, b";

// Property: each metric equals its definition: an author of one event, of three kinds over two years, of 50 and of 51
// kinds; a time from the first to the last event at each edge of a bucket, where a rounded log2 is wrong, and the longest
// one; a first event of an earlier insert month; an author on two relays with a gift wrap on a third, one on 101 relays,
// one on an alias and its relay, and one with no sighting, in no `seen_on_relays` row. A key with gift wraps only
// and one with a group message only are counted apart. The sum of `events` is the authors. A record with no list and no
// report has no row of these metrics, and not "0: every key". Source of truth: the direct query, and the rows written by
// hand.
#[tokio::test]
async fn author_dist_equals_direct() {
    const JANUARY: i32 = 20_819;
    let rig = rig().await;
    assert_eq!(run_k(&rig, 1, ONE).await, Some(D - 1));
    assert_eq!(rig.read(ALL).await, Vec::<String>::new(), "no author yet");
    rig.ch("INSERT INTO relays (id, url, network, host) \
            SELECT 100 + number, concat('wss://r', toString(number), '.example'), 'clearnet', 100 + number FROM numbers(101)")
        .await;
    let ev = |author: u8, kind: u16, at: u64, n: u64| {
        Ev::new(kind, &hex32(author, 1), at, &hex32(author, n), D)
    };
    let mut events = vec![
        ev(1, 1, T, 1).unseen(),
        ev(2, 1, 1_710_000_000, 1),
        ev(2, 7, 1_740_000_000, 2),
        ev(2, 0, 1_772_000_000, 3),
        ev(3, 1, 1_780_000_000, 1),
        ev(3, 1, u64::MAX, 2),
        ev(4, 1059, T, 1),
        ev(7, 445, T, 1),
        ev(5, 1, T, 1).seen(2, "req", T, D),
        ev(5, 1059, T, 2).seen(100, "req", T, D),
        ev(6, 1, T, 1).seen(3, "req", T, D).seen(4, "import", 1, D),
    ];
    // The last whole time of a bucket and the first of the next, around 2^32, 2^49 and 2^63.
    for (author, bits) in [(10, 1), (12, 32), (14, 49), (16, 63)] {
        for (author, life) in [(author, (1 << bits) - 1), (author + 1, 1_u64 << bits)] {
            events.extend([ev(author, 1, 0, 1), ev(author, 1, life, 2)]);
        }
    }
    for (author, kinds) in [(20, 50), (21, 51)] {
        events.extend((0..kinds).map(|kind| ev(author, 2_000 + kind, T, u64::from(kind))));
    }
    let mut wide = ev(22, 1, T, 1);
    for relay in 100..201 {
        wide = wide.seen(relay, "req", T, D);
    }
    events.push(wide);
    rig.write(&events).await;
    rig.run(D).await;
    // Authors of 2027-01: a new one, and one that has an event of 2026-12.
    let late = [1, 30].map(|author| {
        let id = hex32(author, 90);
        Ev::new(1, &hex32(author, 1), T, &id, JANUARY).unseen()
    });
    rig.write(&late).await;
    for table in crate::rig::TABLES {
        rig.checkpoint(table, JANUARY - 1, "ok").await;
    }
    rig.run(JANUARY).await;

    assert_eq!(run_k(&rig, 1, ONE).await, Some(JANUARY));
    let rows = rig.read(ROWS).await;
    assert_eq!(rows, rig.read(DIRECT).await);
    for row in [
        "first_ins 202612 16",
        "first_ins 202701 1",
        "one_time_keys 0 2",
        "kinds 3 1",
        "kinds 50 2",
        "lifetime 1 1",
        "lifetime 2 1",
        "lifetime 26 1",
        "lifetime 32 1",
        "lifetime 33 1",
        "lifetime 49 1",
        "lifetime 50 1",
        "lifetime 63 1",
        "lifetime 64 2",
        "seen_on_relays 2 1",
        "seen_on_relays 100 1",
    ] {
        assert!(rows.iter().any(|r| r == row), "{row}: {rows:?}");
    }
    let sums = "SELECT sumIf(authors, metric = 'events'), (SELECT uniqExact(pubkey) FROM events WHERE kind NOT IN (445, 1059)), \
                       min(as_of), max(as_of) FROM author_dist";
    assert_eq!(rig.read(sums).await, [format!("17 17 {JANUARY} {JANUARY}")]);
    let keys = "SELECT count() > 0, sum(reports_recd) FROM author_counts";
    assert_eq!(rig.read(keys).await, ["1 0"]);
    assert_eq!(
        rig.read(GRAPH).await,
        Vec::<String>::new(),
        "no list, no report"
    );
}

/// The key number `n`.
fn key(n: u8) -> String {
    hex32(n, 1)
}

/// The list of `kind` that `author` signed at `at` and that names the keys `named`.
fn list(kind: u16, author: u8, at: u64, named: &[u8]) -> Ev {
    let event = Ev::new(kind, &key(author), at, &hex32(author, kind.into()), D);
    let tag = |event: Ev, &n: &u8| event.tag(&["p", &key(n)]);
    named.iter().fold(event, tag)
}

/// Writes `events` on the insert day `D`, and runs the day and then the month end.
async fn counted(rig: &Rig, events: &[Ev]) {
    counted_on(rig, events, D).await;
}

/// `counted` of the insert day `day`.
async fn counted_on(rig: &Rig, events: &[Ev], day: i32) {
    rig.write(events).await;
    rig.run(day).await;
    let run = Box::pin(run_k(rig, 1, ONE));
    assert_eq!(rig.beside_collect(run).await, Some(day));
}

/// Eight keys, with the follows 1 to 2 and 4, 2 to 1 and 8, 3 to 1, and 5 to 1, 2, 3 and 4. 1 names 2 twice, and itself.
/// 2 has an older list, which named 5. The list of 3 is dated after the day `D`, that of 5 is two years old, that of 6
/// names nobody, and that of 7, one year old, is at `meta`. 4 has no event, and 8 is a one-time key. 1 mutes 2 and 8, 2
/// mutes 8. Reports: two of 2 and one of 3 name 7, one of 3 names 1, and one of 7 names 7.
fn graph() -> Vec<Ev> {
    let report = |author: u8, n: u64, named: u8| {
        Ev::new(1984, &key(author), T, &hex32(author, 2_000 + n), D).tag(&[
            "p",
            &key(named),
            "spam",
        ])
    };
    let mut older = list(3, 2, T - DAY, &[5]);
    older.id = hex32(2, 9);
    vec![
        list(3, 1, T, &[1, 2, 4, 2]),
        older,
        list(3, 2, T, &[1, 8]),
        list(3, 3, T + DAY + 100, &[1]),
        list(3, 5, T - 731 * DAY, &[1, 2, 3, 4]),
        list(3, 6, T, &[]),
        list(3, 7, T - 364 * DAY, &[1]).level("meta"),
        Ev::new(1059, &key(8), T, &hex32(8, 2), D),
        list(10_000, 1, T, &[2, 8]),
        list(10_000, 2, T, &[8]),
        report(2, 1, 7),
        report(2, 2, 7),
        report(3, 1, 7),
        report(3, 2, 1),
        report(7, 1, 7),
        Ev::new(1, &key(7), T, &hex32(7, 1), D),
    ]
}

// Property: each metric of the lists and the reports equals the count by hand. A key that names itself gives no follow, a
// key named twice gives one, and a follow of a list that a newer one replaced gives none. A key that others name and that
// has no list is in the row 0 of `follows`, the one-time key too; one that nobody follows is in the row 0 of `followers`.
// A list with no key and one at `meta` have an age and no follow; a list is one year old at the second in which 365 days
// are over; a list dated after the day has the age 0. A muter whom nobody mutes is in the row 0 of `muted_by`, and a report
// by the key itself counts not. Source of truth: the lists of `graph`, counted by hand.
#[tokio::test]
async fn graph_metrics_equal_direct() {
    let rig = rig().await;
    counted(&rig, &graph()).await;
    let rows = rig.read(GRAPH).await;
    assert_eq!(
        rows,
        [
            "followers 0 1", // 5
            "followers 1 2", // 3, 8
            "followers 2 3", // 1 with three, 2 and 4 with two
            "follows 0 2",   // 4, 8
            "follows 1 1",   // 3
            "follows 2 2",   // 1, 2
            "follows 3 1",   // 5
            "list_age 0 4",  // 1, 2, 3, 6
            "list_age 1 1",  // 7
            "list_age 2 1",  // 5
            "muted_by 0 1",  // 1
            "muted_by 1 1",  // 2
            "muted_by 2 1",  // 8
            "mutual 0 7",
            "mutual 1 2",       // 1 and 2
            "reports_recd 0 4", // 2, 3, 5, 6
            "reports_recd 1 1", // 1
            "reports_recd 2 1", // 7
        ]
    );
}

// Property: the rows of `mutual` add up to the follows, and those of `followers`, as those of `follows`, to the keys of a
// follow; the rows of `muted_by` add up to the keys of a mute. The largest list, of 50,000 keys, is one key in the bucket
// of 2^15 to 2^16 - 1, and with the last of them, that follows its author, it has one mutual pair. Source of truth: the
// views of the follows and the mutes, and 50,000 by hand.
#[tokio::test]
async fn edges_add_up() {
    let rig = rig().await;
    counted(&rig, &graph()).await;
    let sums = "SELECT sumIf(authors, metric = 'mutual'), sumIf(authors, metric = 'followers'), \
                       sumIf(authors, metric = 'follows'), sumIf(authors, metric = 'muted_by') FROM author_dist";
    let direct = "SELECT (SELECT count() FROM bb_follows), \
                         (SELECT uniqExact(arrayJoin([followed, follower])) FROM bb_follows) AS keys, keys, \
                         (SELECT uniqExact(arrayJoin([muted, muter])) FROM bb_mutes)";
    assert_eq!(rig.read(sums).await, ["9 6 6 3"]);
    assert_eq!(rig.read(sums).await, rig.read(direct).await);

    let large = |target: &str, author: &str, n: u32| {
        format!(
            "INSERT INTO list_span SELECT 3, {target}, {author}, {T}, unhex('{}'), 18446744073709551615, {D}, 1, {D}, 0 \
             FROM numbers({n})",
            key(99)
        )
    };
    let (author, named) = (
        "unhex(repeat('ee', 32))",
        "toFixedString(concat('named', toString(number)), 32)",
    );
    rig.ch(&large(named, author, 50_000)).await;
    rig.ch(&large(author, "toFixedString('named49999', 32)", 1))
        .await;
    let run = Box::pin(run_k(&rig, 1, ONE));
    assert_eq!(rig.beside_collect(run).await, Some(D));
    let rows = rig.read(GRAPH).await;
    for row in [
        "followers 1 50003",
        "follows 0 50001",
        "follows 1 2",
        "follows 16 1",
        "mutual 0 50006",
        "mutual 1 4",
    ] {
        assert!(rows.iter().any(|r| r == row), "{row}: {rows:?}");
    }
    assert_eq!(rig.read(sums).await, rig.read(direct).await);
}

// Property: neither the table nor its view can hold a key: beside the name of the metric they have numbers and days alone,
// and `muted_by` and `reports_recd` have a bucket and a count. Source of truth: the columns of the migrated database, and
// docs/spec/statistics.md#author-dist, "The table holds counts of keys, never a key".
#[tokio::test]
async fn counts_not_keys() {
    let rig = rig().await;
    counted(&rig, &graph()).await;
    let columns = "SELECT table, groupArray((name, type)) FROM (SELECT * FROM system.columns \
                   WHERE database = currentDatabase() AND table IN ('author_dist', 'bb_author_dist') ORDER BY position) \
                   GROUP BY table ORDER BY table";
    assert_eq!(
        rig.read(columns).await,
        [
            "author_dist [('metric','LowCardinality(String)'),('b','UInt32'),('authors','UInt64'),('as_of','UInt16')]",
            "bb_author_dist [('metric','String'),('value_min','Nullable(UInt64)'),('value_max','Nullable(UInt64)'),\
             ('insert_month','Nullable(Date)'),('authors','UInt64'),('as_of','Nullable(Date)')]",
        ]
    );
    let metrics = "SELECT arraySort(groupUniqArray(metric)) FROM bb_author_dist";
    assert_eq!(
        rig.read(metrics).await,
        [
            "['events','first_ins','followers','follows','kinds','lifetime','list_age','muted_by','mutual','one_time_keys',\
          'reports_recd','seen_on_relays']"
        ]
    );
    let of_keys = "SELECT * FROM bb_author_dist WHERE metric IN ('muted_by', 'reports_recd') ORDER BY metric, value_min";
    assert_eq!(
        rig.read(of_keys).await,
        [
            r"muted_by 0 0 \N 1 2026-12-09",
            r"muted_by 1 1 \N 1 2026-12-09",
            r"muted_by 2 3 \N 1 2026-12-09",
            r"reports_recd 0 0 \N 4 2026-12-09",
            r"reports_recd 1 1 \N 1 2026-12-09",
            r"reports_recd 2 3 \N 1 2026-12-09",
        ]
    );
}

// Property: the metrics of the events and the relays of an author are the same beside those of the lists: each still equals
// its definition over the record. Source of truth: the direct query.
#[tokio::test]
async fn v04_rows_stay() {
    let rig = rig().await;
    counted(&rig, &graph()).await;
    let rows = rig.read(ROWS).await;
    assert_eq!(rows, rig.read(DIRECT).await);
    assert!(rows.iter().any(|row| row == "events 2 3"), "{rows:?}");
}

// Property: a record that has the lists and the reports at `meta` alone does not know whom they name, so no metric says
// "0"; the age of a list is known. Source of truth: docs/spec/statistics.md#author-dist.
#[tokio::test]
async fn at_meta_nobody_is_named() {
    let rig = rig().await;
    let report = Ev::new(1984, &key(2), T, &hex32(2, 1), D).tag(&["p", &key(1)]);
    let events = [
        list(3, 1, T, &[2]),
        list(3, 2, T, &[1]),
        list(10_000, 1, T, &[2]),
        report,
    ];
    counted(&rig, &events.map(|event| event.level("meta"))).await;
    assert_eq!(rig.read(GRAPH).await, ["list_age 0 2"]);
}

// Property: the metrics are those of the lists that stand after the last day, not of a row that a later day replaced: 3
// follows 4 and no longer 2, an older list of 4 that comes a day later changes nothing, and 1 takes back its only mute. A
// request to delete a list (6) or to vanish (7) takes no follow away. 1 names 3 twice, itself, and a one-time key (10),
// and a mute of a word or a tag (9) names no key. Of the reports, one is by its own subject and one at `meta`. No merge
// runs, so the replaced rows are there. Source of truth: the lists written here, counted by hand.
#[tokio::test]
async fn a_later_day_replaces_the_lists() {
    let rig = rig().await;
    for table in ["list_span", "current"] {
        rig.ch(&format!("SYSTEM STOP MERGES {table}")).await;
    }
    let reports = |author: u8, named: &[u8]| {
        let event = Ev::new(1984, &key(author), T, &hex32(author, 1984), D);
        named.iter().fold(event, |e, &n| e.tag(&["p", &key(n)]))
    };
    let first = [
        list(3, 1, T, &[2, 3, 3, 1, 10]),
        list(3, 2, T, &[1, 4]),
        list(3, 3, T, &[2]),
        list(3, 4, T + 50, &[1]),
        list(3, 6, T, &[1]),
        list(3, 7, T, &[1]),
        list(3, 8, T - 400 * DAY, &[1]).level("meta"),
        list(10_000, 1, T, &[12]),
        list(10_000, 9, T, &[]).tag(&["word", "x"]).tag(&["t", "x"]),
        list(10_000, 11, T, &[1]).level("meta"),
        list(10_000, 12, T, &[1, 9, 1, 12]),
        Ev::new(1059, &key(10), T, &hex32(10, 1), D),
        reports(2, &[14]),
        reports(3, &[2]).level("meta"),
        reports(9, &[1]),
        reports(12, &[1, 12]),
    ];
    rig.write(&first).await;
    rig.run(D).await;
    let later = |kind: u16, author: u8, at: u64| {
        Ev::new(kind, &key(author), at, &hex32(author, 9_000), D + 1)
    };
    let second = [
        later(3, 3, T + 10).tag(&["p", &key(4)]),
        later(3, 4, T - 100).tag(&["p", &key(5)]),
        later(3, 5, T + 2 * DAY + 100).tag(&["p", &key(1)]),
        later(10_000, 1, T + 10),
        later(5, 6, T + 20).tag(&["e", &hex32(6, 3)]),
        later(62, 7, T + 20).tag(&["relay", "ALL_RELAYS"]),
    ];
    counted_on(&rig, &second, D + 1).await;
    assert_eq!(
        rig.read(GRAPH).await,
        [
            "followers 0 3", // 5, 6, 7
            "followers 1 3", // 2, 3, 10
            "followers 2 1", // 4
            "followers 3 1", // 1 with five
            "follows 0 1",   // 10
            "follows 1 5",   // 3, 4, 5, 6, 7
            "follows 2 2",   // 1, 2
            "list_age 0 7",
            "list_age 1 1", // 8
            "muted_by 0 1", // 12
            "muted_by 1 2", // 1, 9
            "mutual 0 8",
            "mutual 1 2", // 1 and 2
            "reports_recd 0 10",
            "reports_recd 1 1", // 14
            "reports_recd 2 1", // 1
        ]
    );
}

/// The tables of the job of `author_dist`.
const NAMES: &str = "SELECT name FROM system.tables WHERE database = currentDatabase() AND startsWith(name, 'author_dist') \
                     ORDER BY name";

// Property: a run reads each row of the lists once, with one followed key as with many, and whatever the memory of a job
// holds. Source of truth: `system.query_log`, the statements that fill a table and name `list_span`, and the rows written
// here.
#[tokio::test]
async fn the_lists_are_read_once() {
    let rig = rig().await;
    let mut read: Vec<u64> = Vec::new();
    for (followed, k) in [(1, ONE), (9_001, 1)] {
        rig.ch(&format!(
            "INSERT INTO list_span SELECT 3, toFixedString(concat('t', toString(number % {followed})), 32), \
               toFixedString(concat('{followed}:', toString(number)), 32), {T}, unhex('{}'), 18446744073709551615, {D}, 1, {D}, 0 \
             FROM numbers(100000)",
            key(99)
        ))
        .await;
        // A read of two parts takes the granule at their border twice.
        rig.ch("OPTIMIZE TABLE list_span FINAL").await;
        let run = Box::pin(run_k(&rig, 1, k));
        assert_eq!(rig.beside_collect(run).await, Some(D - 1));
        let sql = "SELECT sum(read_rows) FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? \
                   AND startsWith(query_id, 'bulk:') AND query_kind = 'Insert' \
                   AND has(tables, concat(current_database, '.list_span'))";
        let all: Vec<u64> = rig.db.query_log(sql, 1).await;
        read.push(all[0] - read.iter().sum::<u64>());
    }
    assert_eq!(read, [100_000, 200_000]);
}

// Property: a run that is killed between the two steps of the lists, or in the first one, whose statement the engine still
// works on, leaves nothing that the next run counts: that one gives the right numbers, and no working table is left. The
// killed one changed nothing that a reader sees. Source of truth: the rows of the run before, which `graph_metrics_equal_direct`
// counts by hand, and `system.tables`.
#[tokio::test]
async fn a_killed_run_leaves_nothing() {
    let rig = rig().await;
    counted(&rig, &graph()).await;
    let rows = rig.read(ALL).await;
    let groups = async || {
        let sql = "SELECT ifNull(sum(total_rows), 0) FROM system.tables WHERE database = currentDatabase() AND name = 'author_dist_part'";
        rig.read(sql).await[0].parse::<u64>().unwrap()
    };

    let turns = Turns::default();
    let job = rig.in_turns(&turns);
    {
        let killed = session(&rig).await;
        let mut run = pin!(whole::run(job, &killed, TABLES[1], &[], ONE));
        // The turn comes after each statement of the run, and the next one waits for it.
        let after_the_first = async {
            loop {
                let turn = turns.take().await;
                if groups().await > 0 {
                    return turn;
                }
            }
        };
        let halt = async {
            tokio::select! {
                ran = &mut run => panic!("it ended: {ran:?}"),
                turn = after_the_first => drop(turn),
            }
        };
        Box::pin(rig.beside_collect(halt)).await;
    }
    assert_eq!(rig.read(ALL).await, rows);
    let left = groups().await;
    // ClickHouse syncs the merges of a table that a job makes as those of the schema (docs/spec/flow.md#one-sync).
    let synced = "SELECT match(engine_full, 'min_rows_to_fsync_after_merge = 1(,|$)') FROM system.tables \
                  WHERE database = currentDatabase() AND name = 'author_dist_part'";
    assert_eq!(rig.read(synced).await, ["true"]);

    // 40 groups of other keys, over 4 s.
    let late = "INSERT INTO author_dist_part SELECT 3, toFixedString(toString(number), 16), 1, 0 FROM numbers(40) \
                WHERE sleepEachRow(0.1) = 0 SETTINGS max_block_size = 1, min_insert_block_size_rows = 1, \
                min_insert_block_size_bytes = 0";
    let late = rig.db.clickhouse().query(late).execute();
    let next = async {
        while groups().await <= left {
            tokio::task::yield_now().await;
        }
        loop {
            // The locks of the killed run go with its session, some moments later.
            if let Some(day) = Box::pin(run_k(&rig, 1, ONE)).await {
                return day;
            }
        }
    };
    let (_late, day) = Box::pin(rig.beside_collect(async { tokio::join!(late, next) })).await;
    assert_eq!(day, D);
    assert_eq!(rig.read(ALL).await, rows);
    assert_eq!(rig.read(NAMES).await, ["author_dist"]);
}

// Property (race): a run that lost its session, and with it the locks, does not drop the working table of the run that has
// them now: the first run stands between its two steps when its session ends, the second one fills its own table, and the
// first goes on and fails. The second one ends with the right numbers. Source of truth: the rows of the run before,
// `system.tables`, docs/spec/statistics.md#lists-once.
#[tokio::test]
async fn a_run_with_no_lock_drops_no_table() {
    let rig = rig().await;
    counted(&rig, &graph()).await;
    let rows = rig.read(ALL).await;
    // The working table that has its groups.
    let filled = async || {
        let sql = "SELECT toString(uuid) FROM system.tables WHERE database = currentDatabase() \
                   AND name = 'author_dist_part' AND total_rows > 0";
        rig.read(sql).await.pop()
    };
    let holder = "FROM pg_locks WHERE locktype = 'advisory' AND granted \
                  AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
                  AND objid = (hashtext('rebuild:author_dist')::bigint & 4294967295)::oid";
    let count = format!("SELECT count(*) {holder}");
    let holders = async || {
        let row = rig.db.postgres().query_one(&count, &[]).await.unwrap();
        row.get::<_, i64>(0)
    };

    let turns = [Turns::default(), Turns::default()];
    let [first, second] = [0, 1].map(|i| rig.in_turns(&turns[i]));
    let (one, two) = (session(&rig).await, session(&rig).await);
    let race = async {
        // The turn after the first step of the lists: the run waits for it before the second.
        let after_the_fill = async |run: usize, not: Option<String>| loop {
            let turn = turns[run].take().await;
            let table = filled().await;
            if table.is_some() && table != not {
                return (turn, table);
            }
        };
        let mut lost = pin!(whole::run(first, &one, TABLES[1], &[], ONE));
        let (turn, table) = tokio::select! {
            ran = &mut lost => panic!("it ended: {ran:?}"),
            held = after_the_fill(0, None) => held,
        };
        let kill = format!("SELECT pg_terminate_backend(pid) {holder}");
        rig.db.postgres().batch_execute(&kill).await.unwrap();
        while holders().await > 0 {
            tokio::task::yield_now().await;
        }

        let mut next = pin!(whole::run(second, &two, TABLES[1], &[], ONE));
        let (other, table) = tokio::select! {
            ran = &mut next => panic!("it ended: {ran:?}"),
            held = after_the_fill(1, table) => held,
        };
        drop(turn);
        assert!(lost.await.is_err());
        assert_eq!(filled().await, table);
        drop(other);
        next.await
    };
    let ended = Box::pin(rig.beside_collect(race)).await;
    assert_eq!(ended.unwrap(), Some(D));
    assert_eq!(rig.read(ALL).await, rows);
    assert_eq!(rig.read(NAMES).await, ["author_dist"]);
}

// Property: a run whose last statement fails leaves no working table and the rows of the run before, and the next one ends
// with the right numbers. Source of truth: `system.tables`, the rows of the run before.
#[tokio::test]
async fn a_failed_run_drops_its_table() {
    let rig = rig().await;
    counted(&rig, &graph()).await;
    let rows = rig.read(ALL).await;
    // `author_dist_next` takes the constraint, and only the metrics of the lists have such a row.
    rig.ch("ALTER TABLE author_dist ADD CONSTRAINT held CHECK metric != 'mutual'")
        .await;
    let mine = session(&rig).await;
    let run = Box::pin(whole::run(rig.job(), &mine, TABLES[1], &[], ONE));
    let failed = rig.beside_collect(run).await.unwrap_err();
    assert!(failed.to_string().contains("held"), "{failed}");
    let part = "SELECT count() FROM system.tables WHERE database = currentDatabase() AND name = 'author_dist_part'";
    assert_eq!(rig.read(part).await, ["0"]);
    assert_eq!(rig.read(ALL).await, rows);
    rig.ch("ALTER TABLE author_dist DROP CONSTRAINT held").await;
    let run = Box::pin(run_k(&rig, 1, ONE));
    assert_eq!(rig.beside_collect(run).await, Some(D));
    assert_eq!(rig.read(ALL).await, rows);
}

// Property: with too little free space no run starts, neither at a month end nor in a rebuild: the error names the table, the
// space that it needs, 110 B for each row of the lists, and what is missing up to the history guard, 5/3 of
// `disk_free_min`; the rows and the state stay, and what a killed run left goes, for it holds the space. With room the
// run works. Source of truth: docs/spec/statistics.md#author-dist and docs/spec/flow.md#disk.
#[tokio::test]
async fn no_run_without_room() {
    let rig = rig().await;
    counted(&rig, &graph()).await;
    let rows = rig.read(ALL).await;
    let state = "SELECT state FROM derived WHERE tbl = 'author_dist'";
    let state = async || {
        let row = rig.db.postgres().query_one(state, &[]).await.unwrap();
        row.get::<_, String>(0)
    };
    rig.ch("CREATE TABLE author_dist_part (x UInt8) ENGINE = MergeTree ORDER BY x")
        .await;
    // 3 EB: more than any disk of a test.
    let min = 3_000_000_000_000_000_000;
    let job = Job {
        disk_free_min: DiskFreeMin::Bytes(min),
        ..rig.job()
    };
    let total: u64 = (rig.db.clickhouse())
        .query("SELECT max(total_space) FROM system.disks")
        .fetch_one()
        .await
        .unwrap();
    let lists: u64 = rig.read("SELECT count() FROM list_span").await[0]
        .parse()
        .unwrap();
    let refused = |e: &Error| {
        let Error::NoRoom(NoRoom {
            table,
            need,
            missing,
        }) = *e
        else {
            panic!("{e}")
        };
        assert_eq!((table, need), ("author_dist", lists * 110));
        let guard = min / 3 * 5 + need;
        assert!((guard - total..=guard).contains(&missing), "{missing}");
    };

    let mine = session(&rig).await;
    let run = Box::pin(whole::run(job, &mine, TABLES[1], &[], ONE));
    refused(&rig.beside_collect(run).await.unwrap_err());
    assert_eq!(state().await, "ok");
    assert_eq!(rig.read(NAMES).await, ["author_dist"]);
    let tables = ["author_dist"];
    let run = rebuild::run(job, &tables, Removed::Keep, after(D), ONE);
    let report = rig.beside_collect(Box::pin(run)).await.unwrap().unwrap();
    assert_eq!(report.failed.len(), 1);
    refused(&report.failed[0].error);
    assert_eq!(state().await, "rebuilding");
    assert_eq!(rig.read(ALL).await, rows);

    let run = rebuild::run(rig.job(), &tables, Removed::Keep, after(D), ONE);
    let report = rig.beside_collect(Box::pin(run)).await.unwrap().unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(state().await, "ok");
    assert_eq!(rig.read(ALL).await, rows);
}
