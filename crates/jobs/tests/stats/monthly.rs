//! The monthly runner (docs/spec/statistics.md#monthly) on a table of the tests, `relay_month`, with the SQL file
//! `relay_month.sql` beside this one: when a month runs, how a run replaces it, and what a removal keeps. Its clock is
//! the last insert day that the tables of the day job hold, which each test writes.

use bigbrotr_jobs::stats::monthly::{self, Run, Table, whole};
use bigbrotr_jobs::stats::run::{Session, Slice};

use crate::rebuild::prune_before;
use crate::rig::{self, D, DAY, Ev, ONE, Rig, T, hex32};
use crate::run::{apart, at_go_ahead, limited, memory, sent, slice};

pub(crate) const TABLE: Table = Table {
    name: "relay_month",
    sql: include_str!("relay_month.sql"),
    sliced: true,
    reads: None,
};

/// The first day of 2026-11, 2026-12 and 2027-01.
const NOVEMBER: i32 = 20_758;
const DECEMBER: i32 = 20_788;
const JANUARY: i32 = 20_819;

const NONE: [u32; 0] = [];

const ROWS: &str =
    "SELECT relay, month, sum(n), max(as_of) FROM relay_month GROUP BY ALL ORDER BY month, relay";

/// A migrated pair with the table of the tests, which no rebuild works on.
pub(crate) async fn rig() -> Rig {
    let rig = Rig::new().await;
    rig.ch(
        "CREATE TABLE relay_month (relay UInt32, month UInt32, n UInt64, as_of UInt16) \
         ENGINE = MergeTree PARTITION BY month ORDER BY (relay, month)",
    )
    .await;
    rig.checkpoint(TABLE.name, D, "ok").await;
    rig
}

async fn session(rig: &Rig) -> Session {
    Session::open(rig.job()).await.unwrap()
}

/// The months that are due once the tables of the day job hold the insert day `day`.
async fn due(rig: &Rig, day: i32) -> Vec<u32> {
    rig.month_reads(day).await;
    monthly::due(rig.job(), &session(rig).await, TABLE)
        .await
        .unwrap()
}

/// Runs `month` once the tables of the day job hold the insert day `day`.
async fn run(rig: &Rig, month: u32, day: i32) -> Run {
    rig.month_reads(day).await;
    let run = rig::month(rig.job(), &session(rig).await, TABLE, month, ONE).await;
    run.unwrap().unwrap()
}

/// Adds `n` pairs of the day `day` of `created_at` to `relay_day`, new on the insert day `ins`.
async fn pairs(rig: &Rig, day: &str, ins: i32, n: u64) {
    rig.ch(&format!(
        "INSERT INTO relay_day VALUES (1, '{day}', {ins}, {n}, 0)"
    ))
    .await;
}

pub(crate) async fn state(rig: &Rig) -> (i32, String, Vec<i32>) {
    let row = rig
        .db
        .postgres()
        .query_one(
            "SELECT done_ins, state, kept_months FROM derived WHERE tbl = 'relay_month'",
            &[],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1), row.get(2))
}

// Property: a month runs on the first closed day after it ends and not on its last one; not again with 1% more pairs 29
// days after that run, nor with 0.9% more after 30 days or later, and again with both. A run that wrote no row counts as
// a run. A row of `relay_day` that is there twice counts once. The month that never ran comes first, then the oldest
// run; the time before 2020 is one month, and that from 2040 has no end. Source of truth:
// docs/spec/statistics.md#monthly-hold, the insert days counted by hand.
#[tokio::test]
async fn monthly_due() {
    let rig = rig().await;
    pairs(&rig, "2026-12-31", D, 1_000).await;
    assert_eq!(due(&rig, JANUARY - 1).await, NONE);
    assert_eq!(due(&rig, JANUARY).await, [202_612]);
    let first = run(&rig, 202_612, JANUARY).await;
    assert_eq!(first, Run::Done { as_of: JANUARY });
    assert_eq!(rig.read(ROWS).await, Vec::<String>::new());
    assert_eq!(
        due(&rig, JANUARY + 1).await,
        NONE,
        "no row, and no run again"
    );

    pairs(&rig, "2026-12-01", JANUARY + 1, 9).await;
    pairs(&rig, "2026-12-01", JANUARY + 1, 9).await;
    assert_eq!(due(&rig, JANUARY + 30).await, NONE, "0.9% after 30 days");
    assert_eq!(due(&rig, JANUARY + 90).await, NONE, "0.9% after 90 days");
    pairs(&rig, "2026-12-01", JANUARY + 2, 1).await;
    assert_eq!(due(&rig, JANUARY + 29).await, NONE, "1% after 29 days");
    assert_eq!(due(&rig, JANUARY + 30).await, [202_612]);

    for day in ["2019-12-31", "2026-11-30", "2020-01-01", "2040-01-01"] {
        pairs(&rig, day, JANUARY + 3, 5).await;
    }
    let all = [0, 202_001, 202_611, 202_612];
    assert_eq!(due(&rig, JANUARY + 30).await, all);
    // 2020-01 ran before 2026-12, and got its pairs after that run.
    rig.pg("UPDATE job SET checkpoint = checkpoint || '{\"202001\": 20800}' WHERE name = 'monthly:relay_month'")
        .await;
    let oldest_first = [0, 202_611, 202_001, 202_612];
    assert_eq!(due(&rig, JANUARY + 30).await, oldest_first);
}

// Property: a month waits for the last of the tables that say why a relay no longer has an event, though its pairs are
// counted: with the day before, or built again now, it is not due, and a run counts up to the day that all of them hold.
// Else an event that its author deleted is one that went with no cause. Source of truth: the days written here.
#[tokio::test]
async fn a_month_waits_for_the_causes_of_its_removals() {
    let rig = rig().await;
    pairs(&rig, "2026-12-31", D, 1_000).await;
    let session = session(&rig).await;
    let due = async || monthly::due(rig.job(), &session, TABLE).await.unwrap();
    for behind in ["current", "deletion", "write_relay_span"] {
        rig.month_reads(JANUARY).await;
        rig.checkpoint(behind, JANUARY - 1, "ok").await;
        assert_eq!(due().await, NONE, "{behind} is a day behind");
        rig.checkpoint(behind, JANUARY, "rebuilding").await;
        assert_eq!(due().await, NONE, "{behind} is built again");
        rig.checkpoint(behind, JANUARY, "failed").await;
        assert_eq!(due().await, [202_612], "{behind} holds the day");
    }
    rig.month_reads(JANUARY + 5).await;
    rig.checkpoint("deletion", JANUARY + 2, "ok").await;
    let run = rig::month(rig.job(), &session, TABLE, 202_612, ONE).await;
    let as_of = JANUARY + 2;
    assert_eq!(run.unwrap(), Some(Run::Done { as_of }));
}

// Property: a run leaves no row of the run before it: a relay that the record does not give any more is gone after the
// second run, and a third run that finds nothing leaves the month empty; the other month keeps its rows. The rows of a
// run that stopped before its last step are gone too. Source of truth: the rows written here.
#[tokio::test]
async fn month_replace_leaves_no_old_row() {
    let rig = rig().await;
    let at = |day: i32| u64::try_from(day).unwrap() * DAY;
    rig.write(&[
        Ev::new(1, &hex32(1, 1), at(NOVEMBER), &hex32(1, 1), D).seen(2, "req", T, D),
        Ev::new(1, &hex32(1, 1), at(DECEMBER) - 1, &hex32(2, 2), D),
        Ev::new(1, &hex32(1, 1), at(NOVEMBER) - 1, &hex32(3, 3), D),
        Ev::new(1, &hex32(1, 1), at(DECEMBER), &hex32(4, 4), D),
        // Not there yet for a run up to D.
        Ev::new(1, &hex32(1, 1), at(NOVEMBER), &hex32(5, 5), D + 1),
    ])
    .await;
    run(&rig, 202_610, D).await;
    run(&rig, 202_611, D).await;
    let october = format!("1 202610 1 {D}");
    let first = [
        october.clone(),
        format!("1 202611 2 {D}"),
        format!("2 202611 1 {D}"),
    ];
    assert_eq!(rig.read(ROWS).await, first);

    rig.ch("DELETE FROM sightings WHERE relay = 2").await;
    // What a run that stopped before it put its rows in place leaves.
    rig.ch(&format!(
        "INSERT INTO relay_month_next VALUES (9, 202611, 9, {D})"
    ))
    .await;
    run(&rig, 202_611, D + 1).await;
    let second = [october.clone(), format!("1 202611 3 {}", D + 1)];
    assert_eq!(rig.read(ROWS).await, second);

    rig.ch(&format!(
        "DELETE FROM events WHERE created_at >= {}",
        at(NOVEMBER)
    ))
    .await;
    rig.ch(&format!(
        "DELETE FROM sightings WHERE created_at >= {}",
        at(NOVEMBER)
    ))
    .await;
    run(&rig, 202_611, D + 1).await;
    assert_eq!(rig.read(ROWS).await, [october]);
    assert_eq!(state(&rig).await, (D + 1, "ok".to_owned(), vec![202_401]));
}

// Property: a month that `prune --before` removed keeps the rows of its last run, in the same parts, whatever came again
// for it: it is due by the re-run rule, the run gives the id of the prune action, and the month is in `kept_months`, in
// ClickHouse too, and never due again; `all` keeps it as well and computes the other months again. So does a month
// whose sightings alone were removed. Source of truth: docs/spec/statistics.md#month-kept and the parts of the table.
#[tokio::test]
async fn month_kept_after_source_removed() {
    let rig = rig().await;
    let at = |day: i32| u64::try_from(day).unwrap() * DAY;
    let ev = |day: i32, n: u64, ins: i32| Ev::new(1, &hex32(1, 1), at(day), &hex32(1, n), ins);
    let october = NOVEMBER - 5;
    rig.write(&[ev(october, 1, D), ev(october, 2, D), ev(NOVEMBER, 3, D)])
        .await;
    pairs(&rig, "2026-10-27", D, 2).await;
    pairs(&rig, "2026-11-01", D, 1).await;
    assert_eq!(due(&rig, D).await, [202_610, 202_611]);
    run(&rig, 202_610, D).await;
    run(&rig, 202_611, D).await;
    let october_rows = "SELECT *, _part FROM relay_month WHERE month = 202610";
    let before = rig.read(october_rows).await;
    assert_eq!(before.len(), 1, "{before:?}");

    prune_before(&rig, "2026-11").await;
    let id: u64 = rig.read("SELECT max(id) FROM prune_log").await[0]
        .parse()
        .unwrap();
    // The month comes again, and the pairs count as added again.
    rig.write(&[
        ev(october, 1, D + 1),
        ev(october, 4, D + 1),
        ev(NOVEMBER, 5, D + 1),
    ])
    .await;
    rig.ch(&format!(
        "INSERT INTO relay_day VALUES (1, '2026-10-27', {0}, 0, 2), (1, '2026-11-01', {0}, 1, 0)",
        D + 1
    ))
    .await;
    assert_eq!(due(&rig, D + 30).await, [202_610, 202_611]);
    let kept = run(&rig, 202_610, D + 30).await;
    assert_eq!(kept, Run::Kept { prune: id });
    assert_eq!(rig.read(october_rows).await, before);
    let months = vec![202_401, 202_610];
    assert_eq!(state(&rig).await, (D, "ok".to_owned(), months));
    let copy = "SELECT kept_months FROM derived_state FINAL WHERE tbl = 'relay_month'";
    assert_eq!(rig.read(copy).await, ["[202401,202610]"]);
    assert_eq!(due(&rig, D + 30).await, [202_611]);

    rig.ch(
        "INSERT INTO prune_log VALUES (77, now64(3), 'provenance', '[202611]', ['sightings'], 'running', 0, 0, now64(3))",
    )
    .await;
    pairs(&rig, "2026-12-05", D, 1).await;
    rig.month_reads(JANUARY).await;
    let november = rig.read(ROWS).await;
    let session = session(&rig).await;
    let mut all = Vec::new();
    for month in monthly::months(rig.job(), &session, TABLE).await.unwrap() {
        let ran = rig::month(rig.job(), &session, TABLE, month, ONE).await;
        all.push((month, ran.unwrap().unwrap()));
    }
    let expected = [
        (202_610, Run::Kept { prune: id }),
        (202_611, Run::Kept { prune: 77 }),
        (202_612, Run::Done { as_of: JANUARY }),
    ];
    assert_eq!(all, expected);
    assert_eq!(rig.read(october_rows).await, before);
    assert_eq!(rig.read(ROWS).await, november);
    assert_eq!(state(&rig).await.2, [202_401, 202_610, 202_611]);
}

// Property: a month run with slices of 1,000 events gives the same rows, summed by their key, as in one slice: each
// statement names the bounds of its slice, all inside the month, the slices do not overlap and hold at most 1,000
// events; an event at the first and one at the last second of the month are in it, and those one second outside are
// not. Source of truth: the count of the test over `sightings`, and `system.query_log`.
#[tokio::test]
async fn slices_of_k_events() {
    const K: u64 = 1_000;
    let rig = rig().await;
    let (a, b) = (
        u64::try_from(NOVEMBER).unwrap() * DAY,
        u64::try_from(DECEMBER).unwrap() * DAY - 1,
    );
    // 1,500 events in one hour, 40 of them in one second, 300 over 25 days, and the four at the ends.
    for (n, at) in [
        (1_500, format!("{a} + 90000 + intDiv(number, 40) * 40")),
        (300, format!("{a} + 200000 + number * 7200")),
        (4, format!("[{a} - 1, {a}, {b}, {b} + 1][number + 1]")),
    ] {
        let event = format!(
            "{at} AS created_at, toFixedString(unhex(hex(sipHash128(number, {n}))), 32) AS id"
        );
        rig.ch(&format!(
            "INSERT INTO events (kind, pubkey, created_at, id, level, ins) \
             SELECT 1, toFixedString('p', 32), created_at, id, 'full', {D} FROM (SELECT {event} FROM numbers({n}))"
        ))
        .await;
        rig.ch(&format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT created_at, id, arrayJoin([1, 2]), 'live', 0, now64(3), {D}, 1 \
             FROM (SELECT {event} FROM numbers({n}))"
        ))
        .await;
    }
    run(&rig, 202_611, D).await;
    let one = rig.read(ROWS).await;
    assert_eq!(
        one,
        [format!("1 202611 1802 {D}"), format!("2 202611 1802 {D}")]
    );
    // An event is eight rows and each of its copies more, so this many rows hold no more than K events.
    let k = 8 * K;
    let ran = rig::month(rig.job(), &session(&rig).await, TABLE, 202_611, k).await;
    assert_eq!(ran.unwrap(), Some(Run::Done { as_of: D }));
    assert_eq!(rig.read(ROWS).await, one);
    let parts = "SELECT count() > 2 FROM relay_month";
    assert_eq!(rig.read(parts).await, ["1"], "each slice has its own rows");

    let logged: Vec<(String, i64)> = rig
        .db
        .query_log(
            "SELECT query, toUnixTimestamp64Micro(query_start_time_microseconds) AS t FROM system.query_log \
             WHERE type = 'QueryFinish' AND current_database = ? \
               AND match(query_id, '^bulk:[^:]+:relay_month[.][0-9a-f]{16}$') ORDER BY t",
            4,
        )
        .await;
    let slices: Vec<(u64, u64)> = logged[1..]
        .iter()
        .map(|(q, _)| crate::day_job::bounds(q))
        .collect();
    assert!(slices.len() > 1, "{slices:?}");
    assert!(slices.windows(2).all(|s| s[0].1 < s[1].0), "{slices:?}");
    for (from, to) in &slices {
        assert!(a <= *from && *to <= b, "{slices:?}");
        let count = format!("SELECT count() FROM events WHERE created_at BETWEEN {from} AND {to}");
        let n: u64 = rig.read(&count).await[0].parse().unwrap();
        assert!(n <= K, "{from} to {to}: {n} events");
    }
}

// Property: a month whose events did not fit one statement gives the rows of the month in one slice, also with a cut
// inside one second that holds nine of ten events. Source of truth: the month in one slice, the number of the events
// written here, and `system.query_log`.
#[tokio::test]
async fn cut_slices_equal_one() {
    let rig = rig().await;
    let a = u64::try_from(NOVEMBER).unwrap() * DAY;
    let event = format!(
        "{a} + if(number % 10 > 0, 90000, number * 12) AS created_at, \
         toFixedString(unhex(hex(sipHash128(number))), 32) AS id FROM numbers(200000)"
    );
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, level, ins) \
         SELECT 1, toFixedString('p', 32), created_at, id, 'full', {D} FROM (SELECT {event})"
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT created_at, id, arrayJoin([1, 2]), 'live', 0, now64(3), {D}, 1 FROM (SELECT {event})"
    ))
    .await;
    run(&rig, 202_611, D).await;
    let one = rig.read(ROWS).await;
    assert_eq!(
        one,
        [
            format!("1 202611 200000 {D}"),
            format!("2 202611 200000 {D}")
        ]
    );

    let store = limited(&rig, &memory(150_000_000)).await;
    let ran = rig::month(
        rig.job_on(&store),
        &session(&rig).await,
        TABLE,
        202_611,
        ONE,
    )
    .await;
    assert_eq!(ran.unwrap(), Some(Run::Done { as_of: D }));
    assert_eq!(rig.read(ROWS).await, one);
    let sent = sent(&rig, "month_events", 5).await;
    assert_eq!((sent[0].code, sent[1].code), (0, 241));
    let done = sent[1..].iter().filter(|s| s.code == 0);
    let done: Vec<Slice> = done.map(|s| slice(&s.query)).collect();
    apart(&done);
    assert!(
        done.windows(2).any(|s| s[0].b == s[1].a),
        "no cut by id: {done:?}"
    );
}

// Property: a run that fails leaves the rows of the month as they were and the table `failed`, and the month is still
// due; the next run puts it right. While another session holds the table a run changes nothing, and a table that is
// rebuilt, or that has no checkpoint yet, has no month due. A user with no right on the tables of the jobs is refused.
// Source of truth: the rows and states written here.
#[tokio::test]
async fn a_failed_month_stays_due() {
    let rig = rig().await;
    let at = u64::try_from(NOVEMBER).unwrap() * DAY;
    rig.write(&[Ev::new(1, &hex32(1, 1), at, &hex32(1, 1), D)])
        .await;
    pairs(&rig, "2026-11-01", D, 1).await;
    assert_eq!(due(&rig, D).await, [202_611]);

    let mine = session(&rig).await;
    let other = session(&rig).await;
    assert!(other.try_lock("rebuild:relay_month").await.unwrap());
    let held = rig::month(rig.job(), &mine, TABLE, 202_611, ONE).await;
    assert_eq!(held.unwrap(), None);
    drop(other);

    let collect = rig.db.store_as("collect").await;
    while !mine.try_lock("rebuild:relay_month").await.unwrap() {
        tokio::task::yield_now().await;
    }
    let refused = rig::month(rig.job_on(&collect), &mine, TABLE, 202_611, ONE).await;
    assert!(refused.unwrap_err().to_string().contains("privileges"));

    rig.ch("ALTER TABLE relay_month ADD CONSTRAINT held CHECK relay != 1")
        .await;
    let failed = rig::month(rig.job(), &mine, TABLE, 202_611, ONE).await;
    assert!(failed.unwrap_err().to_string().contains("held"));
    assert_eq!(state(&rig).await, (D, "failed".to_owned(), vec![202_401]));
    assert_eq!(rig.read(ROWS).await, Vec::<String>::new());
    assert_eq!(due(&rig, D).await, [202_611]);

    rig.ch("ALTER TABLE relay_month DROP CONSTRAINT held").await;
    rig.checkpoint(TABLE.name, D, "rebuilding").await;
    assert_eq!(due(&rig, D).await, NONE);
    rig.checkpoint(TABLE.name, D, "failed").await;
    let ran = rig::month(rig.job(), &mine, TABLE, 202_611, ONE).await;
    assert_eq!(ran.unwrap(), Some(Run::Done { as_of: D }));
    assert_eq!(state(&rig).await.1, "ok");
    assert_eq!(rig.read(ROWS).await, [format!("1 202611 1 {D}")]);
    rig.pg("DELETE FROM derived WHERE tbl = 'relay_month'")
        .await;
    assert_eq!(due(&rig, D).await, NONE);
}

// Property: a new installation computes both whole tables on its first closed day; then each runs on the first closed day
// after a month ends, and not on a day of the month nor on the day after, and only once every table that it reads holds
// that day. Before the first run a reader finds no row, and during a run, which the test holds at its first go-ahead, the
// rows of the run before. A run during which a rebuild of a table that it reads began and ended puts nothing in place, and
// the table stays due. The checkpoint is the month that the run served. Source of truth:
// docs/spec/statistics.md#monthly-whole, the insert days counted by hand, and the author written for each run.
#[tokio::test]
async fn whole_tables_at_month_end() {
    let rig = crate::author_cohort::rig().await;
    let clock = async |day: i32| {
        for table in whole::TABLES.iter().flat_map(|table| table.reads) {
            rig.checkpoint(table, day, "ok").await;
        }
    };
    let mine = session(&rig).await;
    let served = async |table: whole::Table| {
        let sql = "SELECT checkpoint::text FROM job WHERE name = 'whole:' || $1";
        let row = rig.db.postgres().query_one(sql, &[&table.name]).await;
        row.unwrap().get::<_, String>(0)
    };
    // An author of 2026-11, in every table that the two read.
    let author = async |n: u8| {
        rig.ch(&format!(
            "INSERT INTO author_day VALUES ('2026-11-05', toFixedString(char({n}), 8))"
        ))
        .await;
        rig.ch(&format!(
            "INSERT INTO author_kind VALUES (toFixedString(char({n}), 32), 1, 1, {T}, {T}, {D})"
        ))
        .await;
        rig.ch(&format!(
            "INSERT INTO author_relay VALUES (toFixedString(char({n}), 8), 1, {D}, 0, 1)"
        ))
        .await;
    };
    // The authors that the table counts.
    let total = async |table: whole::Table| {
        let all = match table.name {
            "author_dist" => "metric = 'events'",
            _ => "class = 'cohort'",
        };
        let sql = format!("SELECT sum(authors) FROM {} WHERE {all}", table.name);
        rig.read(&sql).await
    };

    author(1).await;
    for table in whole::TABLES {
        clock(D).await;
        assert_eq!(total(table).await, ["0"]);
        assert!(whole::due(&mine, table).await.unwrap());
        let run = whole::run(rig.job(), &mine, table, &[], ONE).await;
        assert_eq!(run.unwrap(), Some(D));
        assert_eq!(total(table).await, ["1"]);
        assert_eq!(served(table).await, "202611");
        for day in [D, D + 1, JANUARY - 1] {
            clock(day).await;
            assert!(!whole::due(&mine, table).await.unwrap(), "{day}");
        }
    }
    author(2).await;
    for table in whole::TABLES {
        // One input behind the others holds the table back.
        clock(JANUARY).await;
        rig.checkpoint(table.reads[table.reads.len() - 1], JANUARY - 1, "ok")
            .await;
        assert!(!whole::due(&mine, table).await.unwrap());
        clock(JANUARY).await;
        assert!(whole::due(&mine, table).await.unwrap());
        let mut run = std::pin::pin!(whole::run(rig.job(), &mine, table, &[], ONE));
        let held = at_go_ahead(&rig, run.as_mut()).await;
        // A rebuild raises the epoch when it begins, and leaves the state as it was when it ends.
        let read = table.reads[table.reads.len() - 1];
        held.batch_execute(&format!(
            "UPDATE derived SET epoch = epoch + 1 WHERE tbl = '{read}'; COMMIT"
        ))
        .await
        .unwrap();
        assert_eq!(run.await.unwrap(), None);
        assert_eq!(total(table).await, ["1"]);
        assert!(whole::due(&mine, table).await.unwrap());
        let mut run = std::pin::pin!(whole::run(rig.job(), &mine, table, &[], ONE));
        let held = at_go_ahead(&rig, run.as_mut()).await;
        assert_eq!(total(table).await, ["1"], "the rows of the run before");
        held.batch_execute("COMMIT").await.unwrap();
        assert_eq!(run.await.unwrap(), Some(JANUARY));
        assert_eq!(total(table).await, ["2"]);
        assert_eq!(served(table).await, "202612");
        for day in [JANUARY, JANUARY + 1] {
            clock(day).await;
            assert!(!whole::due(&mine, table).await.unwrap(), "{day}");
        }
    }
    rig.checkpoint("author_dist", JANUARY, "rebuilding").await;
    clock(JANUARY + 31).await;
    let due = whole::due(&mine, whole::TABLES[1]).await;
    assert!(!due.unwrap(), "a rebuild has it");
}
