//! The month step of the tables of what relays gave and kept (docs/spec/statistics.md#v08): when it runs, and its four
//! tables from one fixture that goes through every job.

use std::collections::BTreeMap;

use bigbrotr_jobs::stats::monthly::{self, Reads, Run, Table};
use bigbrotr_jobs::stats::rebuild;
use bigbrotr_jobs::stats::run::Session;

use crate::deletions::{Audit, Check, Gone, relays, say};
use crate::monthly::{TABLE, rig as step_rig};
use crate::overlap::{MONTH, START, run};
use crate::rebuild::{asked, prune_before, rows};
use crate::rig::{self, D, DAY, Ev, ONE, Rig, T, after, hex32};
use crate::run::{apart, sent, slice};

/// The test table, read as one of these tables: a run is due by their five inputs.
const STEP: Table = Table {
    reads: Some(Reads::Holders),
    ..TABLE
};
/// The first day of 2027-01.
const JANUARY: i32 = 20_819;
const NONE: [u32; 0] = [];

pub(crate) const TABLES: [&str; 4] = [
    "deletion_compliance",
    "no_holder_left",
    "selective_absence",
    "selective_absence_author",
];

async fn due(rig: &Rig, day: i32) -> Vec<u32> {
    rig.checkpoint("relay_day", day, "ok").await;
    let session = Session::open(rig.job()).await.unwrap();
    monthly::due(rig.job(), &session, STEP).await.unwrap()
}

async fn step(rig: &Rig, month: u32) {
    let session = Session::open(rig.job()).await.unwrap();
    let ran = rig::month(rig.job(), &session, STEP, month, ONE).await;
    assert!(matches!(ran.unwrap(), Some(Run::Done { .. })));
}

// Property: a month runs on the first closed day after its end, and that day does not run it again; the open month never
// runs, also with rows. Source of truth: docs/spec/statistics.md#monthly, the insert days counted by hand.
#[tokio::test]
async fn runs_after_month_end() {
    let rig = step_rig().await;
    for day in ["2026-12-31", "2027-01-01"] {
        rig.ch(&format!(
            "INSERT INTO relay_day VALUES (1, '{day}', {D}, 10, 0)"
        ))
        .await;
    }
    assert_eq!(due(&rig, JANUARY - 1).await, NONE);
    assert_eq!(due(&rig, JANUARY).await, [202_612]);
    step(&rig, 202_612).await;
    assert_eq!(due(&rig, JANUARY).await, NONE);
    assert_eq!(due(&rig, JANUARY + 30).await, NONE);
}

// Property: each of the five inputs alone makes a month due again: with 1% more of it than at the last run, 30 days after
// that run, and not with 0.9% more, nor a day earlier. Each month here has one input that grows. A window that ends where
// the month begins holds none of it. Source of truth: docs/spec/statistics.md#monthly, the rows counted by hand.
#[tokio::test]
async fn reruns_on_one_percent() {
    let rig = step_rig().await;
    // The months 2026-06 to 2026-10, with the first day of each.
    let months: [(u32, i32); 5] = [
        (202_606, 20_605),
        (202_607, 20_635),
        (202_608, 20_666),
        (202_609, 20_697),
        (202_610, 20_727),
    ];
    let second = |day: i32| u64::try_from(day).unwrap() * DAY;
    // `n` more rows of the input `i`, all of the month `i`, that came on the insert day `ins`.
    let grow = async |i: usize, n: u64, ins: i32| {
        let from = second(months[i].1);
        let at = format!("toDateTime64({}, 3, 'UTC')", second(ins) + 60);
        let id = format!("unhex(leftPad(hex(number), 64, '{}'))", ins - D);
        let rows = match i {
            0 => format!(
                "relay_day VALUES (1, toDate({}), {ins}, {n}, 0)",
                months[i].1
            ),
            1 => format!(
                "transitions (created_at, id, relay, at, state, session) \
                 SELECT {from}, {id}, 1, {at}, 'gone', 1 FROM numbers({n})"
            ),
            2 => format!(
                "samples (relay, session, id, created_at, kind, claim, outcome, asked_at, ins) \
                 SELECT 1, 1, {id}, {from}, 1, 'deleted_target', 'served', {at}, {ins} FROM numbers({n})"
            ),
            3 => format!(
                "retention (relay, at, session, access, t_from, t_min, n) \
                 SELECT 1, {at}, number, 'anon', {from}, {from} + 1, 1 FROM numbers({n})"
            ),
            _ => format!(
                "sessions (id, relay, access, method, t_from, t_to, started, ended, status) \
                 SELECT number + {ins} * 10000, 1, 'anon', 'req', {from}, {}, {at}, {at}, 'ok' FROM numbers({n})",
                from + 31 * DAY
            ),
        };
        rig.ch(&format!("INSERT INTO {rows}")).await;
    };
    for (i, (_, from)) in months.iter().enumerate() {
        if i > 0 {
            rig.ch(&format!(
                "INSERT INTO relay_day VALUES (1, toDate({from}), {D}, 1000, 0)"
            ))
            .await;
        }
        grow(i, 1_000, D).await;
    }
    let all = months.map(|(month, _)| month);
    assert_eq!(due(&rig, D).await, all);
    for month in all {
        step(&rig, month).await;
    }
    for i in 0..5 {
        grow(i, 9, D + 1).await;
    }
    assert_eq!(due(&rig, D + 90).await, NONE, "0.9% more");
    for i in 0..5 {
        grow(i, 1, D + 2).await;
    }
    assert_eq!(due(&rig, D + 29).await, NONE, "after 29 days");
    assert_eq!(due(&rig, D + 30).await, all);
}

/// Events of November with a row in each of the four tables, on the insert day `D`, and what the relays 10 to 14 said of
/// them: 21 notes on 5 days that 11 to 14 have and 10, a declared relay of their author, does not; and one of them that
/// its author asked to delete, that 11 served to a check and still had at its audit a day later, and that 12 has no more.
pub(crate) async fn answers(rig: &Rig) {
    relays(rig, 5).await;
    let author = hex32(0xc0, 1);
    let list = (10..=14).fold(
        Ev::new(10_002, &author, START - DAY, &hex32(0xc1, 100), D),
        |ev, relay| ev.tag(&["r", &format!("wss://r{relay}.example")]),
    );
    let on = |ev: Ev| (11..=14).fold(ev.unseen(), |ev, relay| ev.seen(relay, "live", T, D));
    let notes: Vec<Ev> = (0..21)
        .map(|i| {
            on(Ev::new(
                1,
                &author,
                START + (i % 5) * DAY + i,
                &hex32(0xc1, i),
                D,
            ))
        })
        .collect();
    let named = (11..=12).fold(
        Ev::new(5, &author, T, &hex32(0xc1, 101), D)
            .tag(&["e", &notes[0].id])
            .unseen(),
        |ev, relay| ev.seen(relay, "live", T + 60, D),
    );
    let events: Vec<Ev> = notes.iter().chain([&list, &named]).cloned().collect();
    rig.write(&events).await;
    for relay in 10..=14 {
        say(rig, relay, &notes[1], Audit("", T + 2 * DAY)).await;
    }
    say(rig, 11, &notes[0], Check("served", T + DAY)).await;
    say(rig, 12, &notes[0], Gone(T + DAY)).await;
}

async fn rows_of(rig: &Rig) -> BTreeMap<&'static str, Vec<String>> {
    let mut found = BTreeMap::new();
    for table in TABLES {
        found.insert(table, rows(rig, table).await);
    }
    found
}

/// The jobs of three insert days over `answers`, and the four tables of November.
pub(crate) async fn answered() -> Rig {
    let rig = Rig::new().await;
    crate::overlap::monthly_rows(&rig).await;
    answers(&rig).await;
    rig.run(D + 2).await;
    for table in &TABLES[..3] {
        run(&rig, table, MONTH, ONE).await.unwrap();
    }
    rig
}

// Property: slices of fewer than seven events, for an event is eight rows of K and each of its copies more, which cut the
// days of an author, give the rows of one slice in each of the four tables, the distinct days of
// `selective_absence_author` included. Source of truth: the run in one slice, whose cells are counted by hand here, and
// which each table's own test compares with a direct query.
#[tokio::test]
async fn slices_sum() {
    let rig = answered().await;
    let one = rows_of(&rig).await;
    let author = "SELECT relay, expected, days, refused_or_never, removed, audited FROM selective_absence_author ORDER BY relay";
    // The note with a request is out, and the relays 11 to 14 have the other 20.
    let cells = [(10, 20), (11, 0), (12, 0), (13, 0), (14, 0)];
    let cells = cells.map(|(relay, never)| format!("{relay} 20 5 {never} 0 20"));
    assert_eq!(rig.read(author).await, cells);
    let told = "SELECT relay, sum(told), sum(still_served), sum(still_announced), sum(removed) FROM deletion_compliance GROUP BY relay ORDER BY relay";
    assert_eq!(rig.read(told).await, ["11 1 1 0 0", "12 1 0 0 1"]);
    for table in &TABLES[..3] {
        run(&rig, table, MONTH, 8 * 7).await.unwrap();
    }
    assert_eq!(rows_of(&rig).await, one);
}

// Property: the due tables of a month run together, from one read of its events: `month_events` alone reads `sightings`
// over the month, once per slice, and the slices do not overlap; `month_bodies` alone reads `events` over it, once.
// The working tables of the deletion requests read the sightings and the bodies of the requests that were found by their
// keys, and `deletion` and `samples` once for the month, not in each slice; no other table reads any of the four. Every table
// has one `as_of` and the rows that a run of it alone gives. Source of truth: `system.query_log`, and the runs of one table.
#[tokio::test]
async fn one_read_for_all() {
    let rig = Rig::new().await;
    crate::overlap::monthly_rows(&rig).await;
    answers(&rig).await;
    rig.run(D + 2).await;
    let session = Session::open(rig.job()).await.unwrap();
    let all: Vec<&str> = monthly::tables().unwrap().map(|t| t.name).to_vec();
    let every = async || {
        let mut found = BTreeMap::new();
        for table in &all {
            found.insert(*table, rows(&rig, table).await);
        }
        found
    };
    let mut months = Vec::new();
    for (month, tables) in monthly::waiting(rig.job(), &session).await.unwrap() {
        let ran = monthly::run(rig.job(), &session, &tables, month, 8 * 7)
            .await
            .unwrap();
        assert!(ran.failed.is_empty() && ran.busy.is_empty(), "{ran:?}");
        assert!(
            ran.done
                .iter()
                .all(|(_, run)| *run == Run::Done { as_of: D + 2 })
        );
        months.push((month, ran.done.len()));
    }
    assert_eq!(months, [(202_610, all.len()), (MONTH, all.len())]);
    let together = every().await;
    assert!(TABLES.iter().all(|table| !together[table].is_empty()));

    let slices = sent(&rig, "month_events", 4).await;
    let slices: Vec<_> = slices.iter().map(|sent| slice(&sent.query)).collect();
    apart(&slices);
    let kinds: Vec<String> = all
        .iter()
        .chain(&[
            "month_bodies",
            "month_events",
            "month_vanished",
            "deletion_hits",
            "deletion_asked",
            "deletion_vanished",
            "deletion_checked",
        ])
        .map(|k| format!("'{k}'"))
        .collect();
    let of = async |table: &str| -> Vec<String> {
        let sql = format!(
            "SELECT DISTINCT extract(query_id, '^bulk:[^:]+:(.+)[.][0-9a-f]{{16}}$') AS k FROM system.query_log \
             WHERE type = 'QueryFinish' AND current_database = ? AND k IN ({}) \
               AND has(tables, concat(current_database, '.{table}')) ORDER BY k",
            kinds.join(", ")
        );
        rig.db.query_log(&sql, 2).await
    };
    let (asked, vanished) = ("deletion_asked", "deletion_vanished");
    assert_eq!(of("sightings").await, [asked, vanished, "month_events"]);
    assert_eq!(of("events").await, [asked, "month_bodies"]);
    // `month_events` reads it for the causes of the removals.
    let deletion = ["deletion_hits", vanished, "month_events", "month_vanished"];
    assert_eq!(of("deletion").await, deletion);
    assert_eq!(of("samples").await, ["deletion_checked"]);
    for table in ["deletion_hits", vanished, "deletion_checked"] {
        let sent = sent(&rig, table, 2).await;
        let filled = sent.iter().filter(|s| s.query.contains("INSERT INTO"));
        assert_eq!(filled.count(), months.len(), "{table}");
    }
    assert_eq!(sent(&rig, "month_bodies", 2).await.len(), months.len());

    for table in &all {
        for month in [202_610, MONTH] {
            run(&rig, table, month, ONE).await.unwrap();
        }
    }
    assert_eq!(every().await, together);
}

// Property: after a reload of the relay map each month that the changed address touches runs again for the four tables,
// both of one step in one run, and has the rows of a fresh run with the new map. Source of truth: the fresh runs, and
// the relay that the new map folds.
#[tokio::test]
async fn another_map_runs_its_months() {
    let rig = answered().await;
    let before = rows_of(&rig).await;
    let relays =
        "SELECT groupUniqArray(relay) FROM (SELECT relay FROM selective_absence ORDER BY relay)";
    rig.map(&[(14, 13)], 8).await;
    let report = rebuild::trigger(rig.job(), after(D + 2), ONE)
        .await
        .unwrap()
        .unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let ended: Vec<&str> = report.ended.iter().map(|e| e.table).collect();
    for table in TABLES {
        assert_eq!(ended.iter().filter(|t| **t == table).count(), 1, "{table}");
    }
    assert_eq!(rows_of(&rig).await, before);
    crate::rebuild::months(&rig).await;
    let rebuilt = rows_of(&rig).await;
    assert_ne!(rebuilt["selective_absence"], before["selective_absence"]);
    assert!(!rig.read(relays).await[0].contains("14"));
    for month in [202_610, MONTH] {
        for table in &TABLES[..3] {
            run(&rig, table, month, ONE).await.unwrap();
        }
    }
    assert_eq!(rows_of(&rig).await, rebuilt);
}

// Property: a rebuild that a person asks for by either name of a step of two tables is of both: a removed month stays in
// both, and leaves both when it is dropped; the plan of each names the other.
// Source of truth: docs/spec/statistics.md#monthly, docs/spec/cli.md#rebuild, and the rows before the prune.
#[tokio::test]
async fn one_name_rebuilds_the_step() {
    let rig = answered().await;
    let absence = [TABLES[2], TABLES[3]];
    let before = rows_of(&rig).await;
    assert!(absence.iter().all(|table| !before[table].is_empty()));
    prune_before(&rig, "2026-12").await;
    for (table, other) in [(absence[0], absence[1]), (absence[1], absence[0])] {
        let plan = rebuild::leaving(rig.job(), table).await.unwrap();
        assert_eq!((plan.months, plan.tables), (vec![MONTH], vec![other]));
    }
    let state = async || -> Vec<(String, i32, Vec<i32>)> {
        let sql = "SELECT tbl, epoch, kept_months FROM derived WHERE tbl LIKE 'selective%' AND state = 'ok' ORDER BY tbl";
        let found = rig.db.postgres().query(sql, &[]).await.unwrap();
        found
            .iter()
            .map(|row| (row.get(0), row.get(1), row.get(2)))
            .collect()
    };
    let epoch = state().await[0].1;
    // January 2024 is of the rig. October holds the relay list of the author alone, which is the newest one and stays
    // (docs/spec/data.md#present-state): it is no removed month, and its rows come from the record.
    let of =
        |epoch: i32, kept: &[i32]| absence.map(|table| (table.to_owned(), epoch, kept.to_vec()));
    asked(&rig, absence[1], &[], D + 2).await;
    for table in absence {
        assert_eq!(rows(&rig, table).await, before[table], "{table}");
    }
    assert_eq!(state().await, of(epoch + 1, &[202_401, 202_611]));
    asked(&rig, absence[0], &[MONTH], D + 2).await;
    for table in absence {
        assert_eq!(rows(&rig, table).await, Vec::<String>::new(), "{table}");
    }
    let [(_, first, kept), (_, second, other)] = &state().await[..] else {
        panic!("a row of each table")
    };
    assert_eq!((*first, *second), (epoch + 2, epoch + 2));
    assert_eq!(kept, other);
}

// Property: a slice of a month has at most K rows, where an event is eight of them and each of its copies two, but for one
// second; and it has as many as fit: two of them, one after the other, are more than K together. So the number of copies
// of an event is that of the record and no other. The month has an hour with four times the copies that a slice may hold,
// an event with 2,000 copies, and an import with one copy of each event. The rows are those of one slice. Source of truth:
// the events and the copies written here, counted between the bounds of each statement of `system.query_log`.
#[tokio::test]
async fn a_slice_counts_the_copies() {
    const K: u64 = 4_200;
    let rig = Rig::new().await;
    rig.checkpoint("relay_day", D, "ok").await;
    crate::overlap::monthly_rows(&rig).await;
    for (group, n, from, second, relays, method) in [
        (1, 4_000, START, 60, "[7]", "import"),
        (2, 400, START + 10 * DAY, 9, "range(100, 120)", "live"),
        (3, 1, START + 20 * DAY, 1, "range(1000, 3000)", "req"),
    ] {
        let event = format!(
            "{from} + number * {second} AS created_at, unhex(concat('0{group}', leftPad(hex(number), 62, '0'))) AS id FROM numbers({n})"
        );
        rig.ch(&format!(
            "INSERT INTO events (kind, pubkey, created_at, id, level, ins) \
             SELECT 1, toFixedString('p', 32), created_at, id, 'full', {D} FROM (SELECT {event})"
        ))
        .await;
        rig.ch(&format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT created_at, id, arrayJoin({relays}), '{method}', '{method}' = 'import', toDateTime64({T}, 3), {D}, 1 \
             FROM (SELECT {event})"
        ))
        .await;
    }
    let alone = "SELECT relay, declared, sum(n) FROM seen_only_here GROUP BY ALL ORDER BY ALL";
    for k in [K, ONE] {
        run(&rig, "seen_only_here", MONTH, k).await.unwrap();
        assert_eq!(rig.read(alone).await, ["7 unknown 4000"], "slices of {k}");
    }

    let sent = sent(&rig, "month_events", 3).await;
    assert!(sent.iter().all(|s| s.code == 0), "{sent:?}");
    let slices: Vec<_> = sent.iter().map(|s| slice(&s.query)).collect();
    let (last, slices) = slices.split_last().unwrap();
    assert!(last.a == START && last.b >= START + 20 * DAY, "{last:?}");
    apart(slices);
    let mut rows = Vec::new();
    for s in slices {
        let of = |table: &str| {
            let (a, b) = (s.a, s.b);
            format!("(SELECT count() FROM {table} WHERE created_at BETWEEN {a} AND {b})")
        };
        let sql = format!("SELECT 8 * {}, 2 * {}", of("events"), of("sightings"));
        let found = rig.read(&sql).await;
        let found: Vec<u64> = found[0].split(' ').map(|n| n.parse().unwrap()).collect();
        rows.push(found[0] + found[1]);
    }
    assert_eq!(rows.iter().sum::<u64>(), 8 * 4_401 + 2 * 14_000);
    assert!(rows.iter().all(|n| *n <= K), "{rows:?}");
    assert!(rows.windows(2).all(|two| two[0] + two[1] > K), "{rows:?}");
}

// Property: an event that relays named and whose body is not stored is in the month also when no event with a body is in its
// hour, whatever the slices. Source of truth: the three events written here.
#[tokio::test]
async fn an_hour_with_no_body_is_counted() {
    let rig = Rig::new().await;
    rig.checkpoint("relay_day", D, "ok").await;
    crate::overlap::monthly_rows(&rig).await;
    let author = hex32(0xc0, 1);
    let ev = |n: u64, at: u64| Ev::new(1, &author, at, &hex32(0xc1, n), D);
    rig.write(&[ev(1, START), ev(2, START + 7_200)]).await;
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         VALUES ({START} + {DAY}, unhex('{}'), 1, 'neg', 0, toDateTime64({T}, 3), {D}, 1)",
        hex32(0xc1, 3)
    ))
    .await;
    for k in [1, ONE] {
        run(&rig, "no_holder_left", MONTH, k).await.unwrap();
        let events = rig.read("SELECT sum(events) FROM no_holder_left").await;
        assert_eq!(events, ["3"], "slices of {k}");
    }
}
