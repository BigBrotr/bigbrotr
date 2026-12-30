//! The rebuild of a table (docs/spec/statistics.md#rebuild): it gives what the job of each day and of each month wrote,
//! keeps what the record cannot give again, and runs for each of its triggers.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::Period;
use bigbrotr_jobs::Error;
use bigbrotr_jobs::stats::monthly::{self, whole};
use bigbrotr_jobs::stats::rebuild::{self, Ended, Leaving, Removed, Report, Said};
use bigbrotr_jobs::stats::run::Session;
use bigbrotr_query::stats::{
    self, AuthorVolumeAsk, NoHolderLeftAsk, OverlapAsk, Paging, SelectiveAbsenceAsk,
};
use bigbrotr_store::governor::Turns;
use bigbrotr_store::migrations::{self, Files, MigrateDoc, Options, STATISTICS, statements};
use bigbrotr_store::ops::backup::{self, ConfigFile, Run};
use bigbrotr_store::ops::prune::statistics::{self, Kept};
use bigbrotr_store::ops::prune::{self, Action, History, Month};
use bigbrotr_store::ops::restore::{self, Restore};
use bigbrotr_store::testkit::TempDb;

use crate::author_cohort::whole_rows;
use crate::authors::three_days;
use crate::day_job::session as pg;
use crate::month::answers;
use crate::overlap::{START, monthly_rows};
use crate::query::{ANSWER, query};
use crate::rig::{A, B, D, DAY, Ev, ONE, Rig, T, TABLES, after, hex32};
use crate::run::{during, killed};
use crate::s3;

/// The monthly tables that count relays, whose rows of one key from two slices stay apart.
pub(crate) const MONTHLY: [&str; 8] = [
    "overlap",
    "seen_only_here",
    "replication_month",
    "holder_month",
    "deletion_compliance",
    "no_holder_left",
    "selective_absence",
    "selective_absence_author",
];
/// The tables of the month end that count authors.
pub(crate) const OF_AUTHORS: [&str; 3] = ["author_volume_month", "author_cohort", "author_dist"];

/// The tables whose rows count canonical relays (docs/spec/statistics.md#rebuild, "a relay map reload").
const OF_RELAYS: [&str; 25] = [
    "arrival_spread",
    "author_dist",
    "author_relay",
    "coverage_month",
    "coverage_span",
    "deletion_compliance",
    "holder_month",
    "id_checks",
    "no_holder_left",
    "overlap",
    "relay_day",
    "relay_declared",
    "relay_first",
    "relay_kind_month",
    "relay_lag",
    "relay_list_stats",
    "relay_removal_month",
    "relay_span",
    "replication",
    "replication_month",
    "restricted_served",
    "seen_day",
    "seen_only_here",
    "selective_absence",
    "selective_absence_author",
];

fn all() -> Vec<&'static str> {
    let tables = TABLES.into_iter().chain(MONTHLY);
    tables.chain(OF_AUTHORS).collect()
}

/// A rig whose tables of the month end have a checkpoint too, and every one names the loaded relay map, the version 0.
pub(crate) async fn rig() -> Rig {
    let rig = Rig::new().await;
    rig.ch("TRUNCATE TABLE relay_canon").await;
    rig.ch("INSERT INTO relay_canon VALUES (3, 1, 0, now64(3), 'alias-test')")
        .await;
    rig.ch(&format!("SYSTEM RELOAD DICTIONARY {}.canon", rig.db.name()))
        .await;
    monthly_rows(&rig).await;
    whole_rows(&rig).await;
    rig.pg("UPDATE derived SET canon = 0, canon_removed = NULL, kept_months = '{}'")
        .await;
    rig
}

/// Runs every month, and every whole table of the month end, that is due, as `maintain` does: one run of a month for
/// all of its tables. Returns the name of the table of each run.
pub(crate) async fn months(rig: &Rig) -> Vec<&'static str> {
    months_of(rig, |_| true).await
}

/// `months` for the tables that are `wanted`: the others stay due.
pub(crate) async fn months_of(rig: &Rig, wanted: impl Fn(&str) -> bool) -> Vec<&'static str> {
    let session = Session::open(rig.job()).await.unwrap();
    let mut ran = Vec::new();
    for (month, mut tables) in monthly::waiting(rig.job(), &session).await.unwrap() {
        tables.retain(|table| wanted(table.name));
        let run = Box::pin(monthly::run(rig.job(), &session, &tables, month, ONE));
        let run = rig.beside_collect(run).await.unwrap();
        assert!(run.failed.is_empty(), "{:?}", run.failed);
        // One step writes the two tables of the absences.
        let names = run.done.into_iter().map(|(table, _)| table);
        ran.extend(names.filter(|table| *table != "selective_absence_author"));
    }
    for table in whole::TABLES {
        if wanted(table.name) && whole::due(&session, table).await.unwrap() {
            let run = Box::pin(whole::run(rig.job(), &session, table, &[], ONE));
            rig.beside_collect(run).await.unwrap().unwrap();
            ran.push(table.name);
        }
    }
    ran
}

/// Rebuilds `tables` at 00:15 UTC after the insert day `day`, and none of them fails.
async fn run(rig: &Rig, tables: &[&str], removed: Removed<'_>, day: i32, k: u64) -> Report {
    let report = Box::pin(rebuild::run(rig.job(), tables, removed, after(day), k));
    let report = rig.beside_collect(report).await.unwrap().unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.day, day);
    report
}

/// The rows of `table` as a reader sees them. The `as_of` of a table that a day writes in part names the day of each row,
/// and a rebuild writes every row on one.
pub(crate) async fn rows(rig: &Rig, table: &str) -> Vec<String> {
    let from = match table {
        "list_span" => "SELECT * EXCEPT (written, gone) FROM list_span FINAL".to_owned(),
        "relay_declared"
        | "relay_list_stats"
        | "author_volume_month"
        | "selective_absence"
        | "selective_absence_author" => {
            format!("SELECT * FROM {table}")
        }
        "deletion_compliance" => {
            "SELECT month, relay, kind, as_of, sum(told), sum(still_served), sum(still_announced), \
                                         sum(removed) FROM deletion_compliance GROUP BY ALL"
                .to_owned()
        }
        "no_holder_left" => {
            "SELECT month, kind, as_of, sum(events), sum(not_audited), sum(caused), sum(none_left) \
                             FROM no_holder_left GROUP BY ALL"
                .to_owned()
        }
        "author_cohort" | "author_dist" => {
            format!("SELECT * EXCEPT authors, sum(authors) FROM {table} GROUP BY ALL")
        }
        "active_authors" | "coverage_span" | "coverage_month" => {
            format!("SELECT * EXCEPT as_of FROM {table} FINAL")
        }
        "holder_month" => {
            "SELECT month, dim, key, position, as_of, sum(events), sum(notes), sum(on_one_relay) \
                           FROM holder_month GROUP BY ALL"
                .to_owned()
        }
        _ if MONTHLY.contains(&table) => {
            format!("SELECT * EXCEPT n, sum(n) FROM {table} GROUP BY ALL")
        }
        // The look of a day is not of the rebuild.
        "deletion" => "SELECT * EXCEPT hit FROM deletion FINAL".to_owned(),
        _ => format!("SELECT * FROM {table} FINAL"),
    };
    rig.read(&format!(
        "WITH toString(tuple(*)) AS row SELECT toValidUTF8(row), cityHash64(row) FROM ({from}) ORDER BY row"
    ))
    .await
}

pub(crate) async fn every_row(rig: &Rig) -> BTreeMap<&'static str, Vec<String>> {
    let mut all_rows = BTreeMap::new();
    for table in all() {
        all_rows.insert(table, rows(rig, table).await);
    }
    all_rows
}

/// Each table of `derived` that a rebuild writes, as `epoch done_ins canon canon_removed state`, with `none` for a NULL.
async fn checkpoints(rig: &Rig) -> BTreeMap<String, String> {
    let sql = "SELECT tbl, concat_ws(' ', epoch, done_ins, canon, coalesce(canon_removed::text, 'none'), state) \
               FROM derived WHERE tbl NOT IN ('deletion_log', 'id_index')";
    let rows = rig.db.postgres().query(sql, &[]).await.unwrap();
    rows.iter().map(|r| (r.get(0), r.get(1))).collect()
}

/// The tables whose epoch is above the 3 of the rig.
async fn rebuilt(rig: &Rig) -> Vec<String> {
    let sql = "SELECT coalesce(array_agg(tbl ORDER BY tbl), '{}') FROM derived WHERE epoch > 3";
    let row = rig.db.postgres().query_one(sql, &[]).await.unwrap();
    row.get(0)
}

/// A zap receipt for `to` of the invoice `bolt11`.
fn zap(to: &str, bolt11: &str, at: u64, n: u64, ins: i32) -> Ev {
    let request = format!(r#"{{"kind":9734,"pubkey":"","tags":[["p","{to}"]]}}"#);
    Ev::new(9735, &hex32(0xa4, 4), at, &hex32(0xb0, n), ins)
        .tag(&["p", to])
        .tag(&["bolt11", bolt11])
        .tag(&["description", &request])
}

/// Three insert days with a row for every table: the events of `three_days`, three sessions, a sample of two of them, the
/// lists and the requests of two authors, two zap receipts of one invoice in two months, the later one first, a sighting
/// of an event of October on a new relay two days later, a pair whose local row came a day after its imported one, and a
/// late event whose second a session of another relay had covered.
pub(crate) async fn every_table(rig: &Rig) {
    const INVOICE: &str = "lnbc10n1pvjluez";
    let october = T - 60 * DAY;
    let [one, two] = [hex32(0xa1, 1), hex32(0xa2, 2)];
    let mut events = three_days();
    events.extend([
        Ev::new(10_002, &one, october, &hex32(0xb0, 1), D).tag(&["r", A]),
        Ev::new(10_002, &one, T, &hex32(0xb0, 2), D + 1).tag(&["r", B]),
        Ev::new(3, &one, october, &hex32(0xb0, 3), D).tag(&["p", &two]),
        Ev::new(5, &two, T, &hex32(0xb0, 4), D + 1).tag(&["e", &hex32(0xb0, 3)]),
        Ev::new(62, &two, october, &hex32(0xb0, 5), D + 2).tag(&["relay", "ALL_RELAYS"]),
        Ev::new(1, &one, october, &hex32(0xb0, 6), D).seen(2, "req", T, D + 2),
        Ev::new(1, &one, october + 1, &hex32(0xb0, 7), D + 1),
        Ev::new(1, &two, october, &hex32(0xb0, 8), D)
            .unseen()
            .seen(2, "import", T - 9 * DAY, D)
            .seen(2, "req", T + DAY + 60, D + 1),
        Ev::new(1, &two, T - 78 * DAY, &hex32(0xb0, 9), D + 2)
            .unseen()
            .seen(2, "live", T + 2 * DAY + 60, D + 2),
        zap(&two, INVOICE, T, 0xa, D),
        zap(&two, INVOICE, october, 0xb, D + 1),
    ]);
    rig.write(&events).await;
    let (from, to) = (T - 80 * DAY, T - 75 * DAY);
    for (id, relay, ended) in [(1, 1, T), (2, 3, T + DAY), (3, 2, T + 2 * DAY)] {
        rig.ch(&format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
             VALUES ({id}, {relay}, 'anon', 'req', '{{\"since\":{from},\"until\":{}}}', {from}, {to} + {id}, \
                     {ended}, {ended}, 'ok')",
            to + id - 1
        ))
        .await;
    }
    rig.ch(&format!(
        "INSERT INTO samples (relay, session, id, created_at, kind, claim, outcome, asked_at, ins) VALUES \
         (1, 1, unhex('{first}'), {october}, 1, 'known', 'served', {T}, {D}), \
         (3, 2, unhex('{first}'), {october}, 1, 'announced', 'not_served', {}, {})",
        T + DAY,
        D + 1,
        first = hex32(0xb0, 6)
    ))
    .await;
}

/// Three insert days with a row for every table, as the day job and the jobs of the month end left them, and those rows:
/// an event with no sighting, a late sighting of an old event, a second address of a relay and a local row that came
/// after an imported one are in them.
pub(crate) async fn days_and_months() -> (Rig, BTreeMap<&'static str, Vec<String>>) {
    let rig = rig().await;
    every_table(&rig).await;
    // The day job counts a spread eight days after the first live arrival, so it begins with that day. The days
    // between have no row.
    rig.pg(&format!("UPDATE derived SET done_ins = {}", D - 7))
        .await;
    let live = Ev::new(1, &hex32(0xa3, 1), T - 6 * DAY, &hex32(0xb1, 1), D - 6).seen(
        2,
        "live",
        T - 6 * DAY + 9,
        D - 6,
    );
    let mutes = Ev::new(10_000, &hex32(0xa3, 1), T, &hex32(0xb1, 2), D).tag(&["p", &hex32(1, 1)]);
    // It is cited on two days, by a reaction and by a reply that is dated in the month before.
    let cites = |kind: u16, at: u64, n: u64, ins: i32| {
        let ev = Ev::new(kind, &hex32(1, 1), at, &hex32(0xb1, n), ins);
        ev.tag(&["e", &hex32(0xb1, 1)])
    };
    let cites = [cites(7, T, 3, D), cites(1, T - 40 * DAY, 4, D + 1)];
    rig.write(&[&[live, mutes][..], &cites].concat()).await;
    // And an audit found a note of October gone.
    rig.ch(&format!(
        "INSERT INTO transitions (created_at, id, relay, at, state, session) VALUES \
         ({}, unhex('{}'), 1, toDateTime64({}, 3, 'UTC'), 'gone', 1)",
        T - 60 * DAY,
        hex32(0xb0, 6),
        T + DAY + 60
    ))
    .await;
    // November has a row for the tables that the events above give none of a month before December.
    let live = Ev::new(1, &hex32(0xa3, 1), START, &hex32(0xb1, 5), D - 6);
    let replaced = Ev::new(10_000, &hex32(0xa3, 1), START, &hex32(0xb1, 7), D);
    rig.write(&[
        replaced.tag(&["p", &hex32(1, 2)]),
        live.seen(2, "live", T - 6 * DAY + 9, D - 6),
        Ev::new(1_059, &hex32(0xa3, 1), START, &hex32(0xb1, 6), D),
        zap(&hex32(1, 1), "lnbc20n1pvjluez", START, 0xc, D),
    ])
    .await;
    rig.ch(&format!(
        "INSERT INTO samples (relay, session, id, created_at, kind, claim, outcome, asked_at, ins) VALUES \
         (1, 1, unhex('{}'), {START}, 1, 'known', 'served', {START}, {D})",
        hex32(0xb1, 5)
    ))
    .await;
    // An audit of October found a horizon, and so did one of a month of which the record holds no event.
    for (id, from) in [(201, T - 61 * DAY), (202, T - 400 * DAY)] {
        horizon(&rig, id, from, T).await;
    }
    answers(&rig).await;
    rig.run(D - 6).await;
    rig.pg(&format!("UPDATE derived SET done_ins = {}", D - 1))
        .await;
    rig.run(D + 2).await;
    let ran: BTreeSet<&str> = months(&rig).await.into_iter().collect();
    // One run writes the two tables of a step.
    let mut one_each: BTreeSet<&str> = MONTHLY.into_iter().chain(OF_AUTHORS).collect();
    one_each.remove("selective_absence_author");
    assert_eq!(ran, one_each);
    let before = every_row(&rig).await;
    for (table, rows) in &before {
        assert!(!rows.is_empty(), "{table} has no row to compare");
    }
    (rig, before)
}

/// The audit `id` of the relay 3 at `at`, over 15 minutes from `from`: it compared 40 ids and found 7 below a horizon.
async fn horizon(rig: &Rig, id: u64, from: u64, at: u64) {
    for row in [
        format!(
            "sessions (id, relay, access, method, filter, t_from, t_to, started, ended, compared, status) VALUES \
             ({id}, 3, 'anon', 'neg', '{{\"since\":{from},\"until\":{}}}', {from}, {}, {at}, {}, 40, 'ok')",
            from + 899,
            from + 900,
            at + 60
        ),
        format!(
            "retention (relay, at, session, access, t_from, t_min, n) \
             VALUES (3, toDateTime64({at}, 3, 'UTC'), {id}, 'anon', {from}, {}, 7)",
            from + 600
        ),
    ] {
        rig.ch(&format!("INSERT INTO {row}")).await;
    }
}

async fn empty(rig: &Rig) {
    for table in all() {
        rig.ch(&format!("TRUNCATE TABLE {table}")).await;
    }
}

// Property: a rebuild of each table gives the rows that the day job wrote over three insert days, and the monthly job
// after them, though each table is empty before it. Each checkpoint is at the last closed insert day, with the loaded
// relay map and the next epoch, in ClickHouse too, and no table of the rebuild stays. Source of truth: the rows of the
// jobs, which the other tests of this binary compare with the record.
#[tokio::test]
async fn equals_day_job() {
    let (rig, before) = Box::pin(days_and_months()).await;
    empty(&rig).await;
    let report = run(&rig, &all(), Removed::Keep, D + 2, ONE).await;
    let read: Vec<u32> = report.months.iter().map(|m| m.0).collect();
    // The group messages of `three_days` are of August. An audit alone speaks of a month of 2025, which only the walk after
    // `current` and `deletion` takes.
    assert_eq!(
        read,
        [0, 202_608, 202_609, 202_610, 202_611, 202_612, 1, 202_511]
    );
    let after = every_row(&rig).await;
    for (table, rows) in &before {
        assert_eq!(&after[table], rows, "{table}");
    }
    let stands = format!("4 {} 0 none ok", D + 2);
    for (table, checkpoint) in checkpoints(&rig).await {
        assert_eq!(checkpoint, stands, "{table}");
    }
    let copy = "SELECT DISTINCT epoch, done_ins, canon, ifNull(toString(canon_removed), 'none'), state \
                FROM derived_state FINAL WHERE tbl != 'deletion_log'";
    assert_eq!(rig.read(copy).await, [stands]);
    let made = TABLES.map(|t| format!("'{t}_next', '{t}_part'")).join(", ");
    let left = format!(
        "SELECT name FROM system.tables WHERE database = currentDatabase() AND name IN ({made})"
    );
    // That of the day job, which counts the last day of `deletion_log` again.
    assert_eq!(rig.read(&left).await, ["deletion_next"]);
}

// Property: the first build of an installation, with no `derived` row and no run of a month, gives by the trigger the
// rows that the day job wrote over three insert days, and the monthly job after them, though each table is empty before
// it; then the day job and the jobs of the month end have nothing left to do. Source of truth: the rows of the jobs,
// which the other tests of this binary compare with the record.
#[tokio::test]
async fn first_build_equals_day_job() {
    let (rig, before) = Box::pin(days_and_months()).await;
    empty(&rig).await;
    rig.pg("DELETE FROM derived; DELETE FROM job").await;
    let report = trigger(&rig, D + 2).await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let first = every_row(&rig).await;
    for (table, rows) in &before {
        assert_eq!(&first[table], rows, "{table}");
    }
    let at = checkpoints(&rig).await;
    assert_eq!(at.len(), before.len());
    let stands = format!("1 {} 0 none ok", D + 2);
    assert!(at.values().all(|at| *at == stands), "{at:?}");
    assert!(rig.run(D + 2).await.days.is_empty());
    assert!(months(&rig).await.is_empty());
}

// Property: an author with pairs in two months of `created_at` that were first stored on one insert day has one row of
// that day in a rebuilt `author_relay`, with the pairs of both months, and a second insert day its own row. Source of
// truth: the events written here, and the rows of the day job.
#[tokio::test]
async fn author_relay_sums_months() {
    let rig = rig().await;
    let author = hex32(0xa1, 1);
    let ev = |at: u64, n: u64, ins: i32| Ev::new(1, &author, at, &hex32(1, n), ins);
    rig.write(&[
        ev(T, 1, D),
        ev(T + 1, 2, D),
        ev(T - 40 * DAY, 3, D).seen(2, "req", T, D),
        ev(T - 80 * DAY, 4, D),
        ev(T - 40 * DAY, 5, D + 1),
    ])
    .await;
    rig.run(D + 1).await;
    let by_hand = [
        format!("1 {D} 4"),
        format!("1 {} 1", D + 1),
        format!("2 {D} 1"),
    ];
    let pairs = "SELECT relay, ins, n FROM author_relay ORDER BY relay, ins";
    assert_eq!(rig.read(pairs).await, by_hand);
    rig.ch("TRUNCATE TABLE author_relay").await;
    run(&rig, &["author_relay"], Removed::Keep, D + 1, ONE).await;
    assert_eq!(rig.read(pairs).await, by_hand);
}

// Property: a month of 5,000 events rebuilt in slices of at most 1,000 rows gives each table the rows of one slice, and
// each table ends at the last closed insert day; the working tables were filled more than once. Source of truth: the
// rebuild in one slice, and `system.query_log`.
#[tokio::test]
async fn month_in_slices() {
    let rig = rig().await;
    crate::seen_only::many(&rig).await;
    let report = run(&rig, &all(), Removed::Keep, D, ONE).await;
    assert_eq!(
        report.months.len(),
        2,
        "the lists are of October and November"
    );
    let one = every_row(&rig).await;
    let filled = async |table: &str| crate::run::sent(&rig, table, 1).await.len();
    let before = [filled("day_pairs").await, filled("day_tags").await];
    // A slice of a month has 8 times fewer events than K.
    run(&rig, &TABLES, Removed::Keep, D, 1_000).await;
    let of_months: Vec<_> = MONTHLY.into_iter().chain(OF_AUTHORS).collect();
    run(&rig, &of_months, Removed::Keep, D, 8 * 1_000).await;
    assert_eq!(every_row(&rig).await, one);
    // 5,000 events and their sightings, with at most 1,000 rows of both in a slice, and 4,000 in one of the pairs.
    let pairs = filled("day_pairs").await - before[0];
    let tags = filled("day_tags").await - before[1];
    assert!(pairs >= 3 && tags >= 10, "{pairs} and {tags} slices");
    for (table, checkpoint) in checkpoints(&rig).await {
        assert_eq!(checkpoint, format!("5 {D} 0 none ok"), "{table}");
    }
}

/// The tables that a removed month leaves at the next rebuild, as step 5 of docs/spec/statistics.md#rebuild says of each.
const LOSE_A_REMOVED_MONTH: [&str; 11] = [
    "relay_span",
    "author_kind",
    "author_relay",
    "author_counts",
    "current",
    "deletion",
    "cited_day",
    "author_dist",
    "relay_declared",
    "coverage_span",
    "list_span",
];

/// The tables with no row of the events of a month that no prune changes: they count `author_day` and `write_relay_span`,
/// which keep a removed month, or the sessions.
const NOT_TOUCHED: [&str; 4] = [
    "active_authors",
    "author_cohort",
    "relay_list_stats",
    "coverage_month",
];

/// Those that count the checks, of which no prune takes any. The rig has none.
const OF_CHECKS: [&str; 2] = ["relay_reach", "relay_census_day"];

// Property: after `prune --before` a rebuild of every table leaves each one as it was: of a table that keeps a removed
// month the rows of each such month, of another one all rows, but those that the specification counts from the record as
// it is; and what `Removed::Drop` took does not come back with the next rebuild. A new table is red until one of the
// lists has it. Source of truth: the rows before the prune; every table of `rebuild::names`; the text of the
// specification.
#[tokio::test]
async fn every_table_keeps_a_removed_month() {
    const GONE: [u32; 6] = [0, 202_511, 202_608, 202_609, 202_610, 202_611];
    let keep = statistics::TABLES.map(|kept| kept.table);
    let others = [&LOSE_A_REMOVED_MONTH[..], &NOT_TOUCHED].concat();
    let sorted = |mut names: Vec<&'static str>| {
        names.sort_unstable();
        names
    };
    let listed = [&keep[..], &others, &OF_CHECKS].concat();
    assert_eq!(sorted(rebuild::names().unwrap()), sorted(listed));
    let said = include_str!("../../../../docs/spec/statistics.md");
    let mut steps = said.lines().filter(|line| line.starts_with("5. "));
    let step = steps.find_map(|line| Some(line.split_once("The entity tables")?.1));
    let step = step.expect("step 5 of a rebuild");
    for table in LOSE_A_REMOVED_MONTH {
        assert!(step.contains(&format!("`{table}`")), "{table}");
    }

    let (rig, _) = Box::pin(days_and_months()).await;
    let of_gone = async || {
        let mut all = Vec::new();
        for month in GONE {
            all.extend(kept_rows(&rig, month).await);
        }
        all
    };
    let of_others = async || {
        let mut all = Vec::new();
        for table in &others {
            all.push((*table, rows(&rig, table).await));
        }
        all
    };
    let (month, before) = (of_gone().await, of_others().await);
    for table in keep {
        let row = format!("{table} ");
        assert!(month.iter().any(|kept| kept.starts_with(&row)), "{table}");
    }
    for (table, rows) in &before {
        assert!(!rows.is_empty(), "{table}");
    }

    prune_before(&rig, "2026-12").await;
    run(
        &rig,
        &[&keep[..], &others].concat(),
        Removed::Keep,
        D + 2,
        ONE,
    )
    .await;
    let after = of_gone().await;
    let without = |rows: &[String], others: &[String]| -> Vec<String> {
        let rows = rows.iter().filter(|row| !others.contains(row));
        rows.cloned().collect()
    };
    let (lost, new) = (without(&month, &after), without(&after, &month));
    assert_eq!((lost, new), (vec![], vec![]));
    let moved = (before.iter().zip(of_others().await)).filter(|((_, was), (_, is))| was != is);
    let moved = moved.map(|((table, _), _)| *table).collect();
    assert_eq!(sorted(moved), sorted(LOSE_A_REMOVED_MONTH.to_vec()));

    for removed in [Removed::Drop(&[202_511]), Removed::Keep] {
        run(&rig, &["relay_removal_month"], removed, D + 2, ONE).await;
        assert_eq!(kept_rows(&rig, 202_511).await, Vec::<String>::new());
    }
}

// Property: the audits of the day on which `prune --before` removed their month, which the day job counts after the
// removal, stay in a rebuild beside the rows of the copy, once, also of a month with no event left; `Removed::Drop`
// takes them with the month, and they do not come back. Source of truth: the rows of the day job.
#[tokio::test]
async fn an_audit_of_the_day_of_a_removal_stays() {
    let (rig, _) = Box::pin(days_and_months()).await;
    horizon(&rig, 301, T - 61 * DAY, T + 3 * DAY).await;
    horizon(&rig, 302, T - 400 * DAY, T + 3 * DAY).await;
    prune_before(&rig, "2026-12").await;
    rig.run(D + 3).await;
    let table = "relay_removal_month";
    let of_day = rows(&rig, table).await;
    let two = "SELECT count() FROM relay_removal_month FINAL WHERE w_month = 202511";
    assert_eq!(rig.read(two).await, ["2"]);
    for _ in 0..2 {
        run(&rig, &[table], Removed::Keep, D + 3, ONE).await;
        assert_eq!(rows(&rig, table).await, of_day);
    }
    for removed in [Removed::Drop(&[202_511]), Removed::Keep] {
        run(&rig, &[table], removed, D + 3, ONE).await;
        assert_eq!(rig.read(two).await, ["0"]);
    }
}

/// The rows of `month` in each table that has a month, as a reader sees them: `table (row)`.
async fn of_month(rig: &Rig, month: u32) -> Vec<String> {
    let mut found = Vec::new();
    for (table, of) in [
        ("kind_day", "toYYYYMM(day)"),
        ("author_day", "toYYYYMM(day)"),
        ("relay_day", "toYYYYMM(day)"),
        ("relay_kind_month", "month"),
        ("replication", "month"),
        ("delay_first", "month"),
        ("relay_lag", "month"),
        ("relay_first", "toYYYYMM(month)"),
        ("restricted_served", "toYYYYMM(month)"),
        ("seen_day", "toYYYYMM(month)"),
        ("facet_month", "toYYYYMM(month)"),
        ("facet_day", "toYYYYMM(day)"),
        ("overlap", "month"),
        ("seen_only_here", "month"),
        ("replication_month", "month"),
        ("holder_month", "toYYYYMM(month)"),
        ("no_holder_left", "month"),
        ("author_volume_month", "toYYYYMM(month)"),
    ] {
        let merged = if MONTHLY.contains(&table) || OF_AUTHORS.contains(&table) {
            ""
        } else {
            "FINAL"
        };
        let sql = format!(
            "SELECT '{table}', toValidUTF8(toString(tuple(*))) AS row FROM {table} {merged} WHERE {of} = {month} ORDER BY row"
        );
        found.extend(rig.read(&sql).await);
    }
    found
}

// Property: a month that `prune --before` removed keeps its rows in a rebuild, unchanged, with the map version that they
// were built with in `canon_removed`; events of it that came again after the last day of the table count in `readded`
// alone. The tables with no month in their key count what is in the record now and keep nothing, and the month after it
// is computed again, and `current` has the newest version that the removal left; `author_cohort` counts the kept days of
// `author_day`. The next rebuild keeps the oldest version. With
// `Removed::Drop` the rows of the month go, but for what is in the record, and `canon_removed` is NULL; `author_cohort` alone
// leaves the month out while `author_day` still has it. A table that lost all its rows gets those of the month back, until
// `Removed::Drop` takes their copy too. Source of truth: the rows of the jobs before the removal, and the events written
// here.
#[tokio::test]
async fn removed_months() {
    let rig = rig().await;
    let [old, new] = [hex32(0xa1, 1), hex32(0xa2, 2)];
    let october_at = START - 5 * DAY;
    let ev = |author: &str, at: u64, n: u64, ins: i32| Ev::new(1, author, at, &hex32(1, n), ins);
    rig.write(&[
        ev(&old, october_at, 1, D).seen(2, "req", T, D),
        ev(&old, october_at + 1, 2, D),
        ev(&new, START, 3, D),
        Ev::new(10_002, &old, october_at, &hex32(2, 1), D)
            .unseen()
            .tag(&["r", A]),
        Ev::new(1_059, &old, october_at, &hex32(3, 1), D),
    ])
    .await;
    rig.run(D).await;
    months(&rig).await;
    rig.pg("UPDATE derived SET canon = 7").await;
    let before = of_month(&rig, 202_610).await;
    let served = format!("restricted_served (1,'2026-10-01',1059,{D},1)");
    assert!(before.contains(&served), "{before:#?}");
    // Fourteen of them are those of `author_volume_month`: two rows for each of the seven groups of the two kinds. Three
    // are of the tags: the notes in `facet_month` and in `facet_day`, and the tag name of the list, which one key used. One
    // is that of `no_holder_left`: no audit covers the events of kind 1. Nine are of the gift wrap: one of each table that
    // counts by kind and of `restricted_served`, three of `facet_month` and two of `replication_month`.
    assert_eq!(before.len(), 65, "{before:#?}");

    prune_before(&rig, "2026-11").await;
    rig.write(&[
        ev(&old, october_at, 1, D + 1),
        ev(&old, october_at, 4, D + 1),
    ])
    .await;
    let again = [
        format!("kind_day ('2026-10-27',1,{},0,0,2)", D + 1),
        format!("relay_day (1,'2026-10-27',{},0,2)", D + 1),
    ];
    let mut kept = [&before[..], &again].concat();
    kept.sort();
    // The relay list of the old author stays in the record, as the newest one: with no copy it counts beside what came.
    let left = format!("kind_day ('2026-10-27',10002,{D},0,0,1)");
    let mut dropped = [&again[..], &[left]].concat();
    dropped.sort();
    let current =
        "SELECT kind, lower(hex(pubkey)), w.1, lower(hex(bitNot(w.2))) FROM current FINAL";
    let list = format!("10002 {old} {october_at} {}", hex32(2, 1));
    assert_eq!(rig.read(current).await, [list.as_str()]);
    // The rows come from their copy in the record, so a table that lost its own gets them back.
    for table in ["kind_day", "seen_day", "overlap"] {
        rig.ch(&format!("TRUNCATE TABLE {table}")).await;
    }
    // The second rebuild finds rows that the first one copied, in tables with the loaded map version, 0. It takes one table
    // of each way of a rebuild: by the months of the record, through `_part`, of `samples`, and of the month end.
    let ways = vec!["kind_day", "delay_first", "id_checks", "overlap"];
    for (nth, tables) in [("first", all()), ("second", ways)] {
        run(&rig, &tables, Removed::Keep, D + 1, ONE).await;
        let mut rows = of_month(&rig, 202_610).await;
        rows.sort();
        assert_eq!(rows, kept, "the {nth} rebuild");
        for (table, checkpoint) in checkpoints(&rig).await {
            let has_month = kept.iter().any(|row| row.starts_with(&format!("{table} ")));
            let canon = if has_month { "7" } else { "none" };
            let stands = format!("{} 0 {canon} ok", D + 1);
            assert!(checkpoint.ends_with(&stands), "{table}: {checkpoint}");
        }
    }
    assert_eq!(rig.read(current).await, [list.as_str()]);
    let authors = "SELECT lower(hex(pubkey)), sum(n) FROM author_kind GROUP BY pubkey";
    assert_eq!(rig.read(authors).await, [format!("{new} 1")]);
    let spans = "SELECT relay, first_ca, last_ca FROM relay_span FINAL";
    assert_eq!(rig.read(spans).await, [format!("1 {START} {START}")]);
    let november = "SELECT relay, month, n FROM seen_only_here WHERE month = 202611";
    assert_eq!(rig.read(november).await, ["1 202611 1"]);
    let dist = "SELECT metric, sum(authors) FROM author_dist WHERE metric IN ('events', 'seen_on_relays') \
                GROUP BY metric ORDER BY metric";
    assert_eq!(rig.read(dist).await, ["events 1", "seen_on_relays 1"]);
    let cohorts =
        "SELECT month, key, authors FROM author_cohort WHERE class = 'cohort' ORDER BY month";
    let [of_old, of_new] = ["2026-10-01 2026-10 1", "2026-11-01 2026-11 1"];
    assert_eq!(rig.read(cohorts).await, [of_old, of_new]);
    run(
        &rig,
        &["author_cohort"],
        Removed::Drop(&[202_610]),
        D + 1,
        ONE,
    )
    .await;
    assert_eq!(rig.read(cohorts).await, [of_new]);
    rig.pg("UPDATE derived SET epoch = 5").await;

    run(&rig, &all(), Removed::Drop(&[202_610]), D + 1, ONE).await;
    let mut rows = of_month(&rig, 202_610).await;
    rows.sort();
    assert_eq!(rows, dropped);
    let active = "SELECT period, start, n FROM active_authors FINAL ORDER BY period, start";
    let left = [
        "day 2026-11-01 1",
        "week 2026-10-26 1",
        "month 2026-11-01 1",
    ];
    assert_eq!(rig.read(active).await, left);
    for (table, checkpoint) in checkpoints(&rig).await {
        assert_eq!(checkpoint, format!("6 {} 0 none ok", D + 1), "{table}");
    }
    assert_eq!(rig.read(november).await, ["1 202611 1"]);
    assert_eq!(rig.read(cohorts).await, [of_new]);
    let copies = "SELECT DISTINCT tbl FROM prune_stats WHERE month = 202610";
    assert_eq!(rig.read(copies).await, Vec::<String>::new());
}

// Property: a request that came into a month that `prune --before` removed is in `deletion`, after its day and after a
// rebuild, so the marks of a stored event see it. Source of truth: the two requests written here, and
// docs/spec/data.md#current-state.
#[tokio::test]
async fn requests_of_a_removed_month() {
    let rig = rig().await;
    rig.ch("INSERT INTO prune_log VALUES (1, now64(3), 'months', '[202610]', ['events'], 'done', 3, 1, now64(3))")
        .await;
    let (author, at, target) = (hex32(0xa1, 1), START - 5 * DAY, hex32(1, 1));
    let request = |kind: u16, n: u64| Ev::new(kind, &author, at, &hex32(1, n), D);
    rig.write(&[
        request(5, 2).tag(&["e", &target]),
        request(62, 3).tag(&["relay", "ALL_RELAYS"]),
    ])
    .await;
    let rows =
        "SELECT concat(toString(tk), ' ', lower(hex(target))) FROM deletion FINAL ORDER BY tk";
    let want = [format!("e {target}"), format!("v {author}")];
    rig.run(D).await;
    assert_eq!(rig.read(rows).await, want);
    run(&rig, &["deletion"], Removed::Keep, D, ONE).await;
    assert_eq!(rig.read(rows).await, want);
}

/// Rebuilds `table` at 00:15 UTC after the insert day `day` as a person asks for it, without the rows of the removed
/// months `drop`: how it ended, the rows that it counted, and what it said, each month with no time.
pub(crate) async fn asked(
    rig: &Rig,
    table: &str,
    drop: &[u32],
    day: i32,
) -> ((Ended, u64), Vec<Said>) {
    let said = Mutex::new(Vec::new());
    let tell = |mut what: Said| {
        if let Said::Month { took, .. } = &mut what {
            *took = Duration::ZERO;
        }
        said.lock().unwrap().push(what);
    };
    let ended = rebuild::asked(rig.job(), table, drop, after(day), ONE, &tell).await;
    let ended = ended.unwrap().unwrap();
    assert_eq!(ended.0.table, table);
    (ended, said.into_inner().unwrap())
}

fn read_month(month: u32) -> Said {
    Said::Month {
        month,
        took: Duration::ZERO,
    }
}

/// `prune --before month`, and the rebuild that maintain makes after it.
pub(crate) async fn prune_before(rig: &Rig, month: &str) {
    let until = Month::parse(month).unwrap();
    prune::before(rig.db.store(), until, History::LiveOnly, Some(month), false)
        .await
        .unwrap();
    rig.locate().await;
}

/// The rows of the partition `month` in each table that keeps those of a removed month: `table (row)`.
async fn kept_rows(rig: &Rig, month: u32) -> Vec<String> {
    let mut found = Vec::new();
    for Kept {
        table, month: of, ..
    } in statistics::TABLES
    {
        let sql = format!(
            "SELECT '{table}', toValidUTF8(toString(tuple(*))) AS row FROM {table} WHERE {of} = {month} ORDER BY row \
             SETTINGS final = 1"
        );
        found.extend(rig.read(&sql).await);
    }
    found
}

// Property: the statistics of a month that `keep` removed go the whole way: into the record, into a backup, onto an empty
// pair of engines, and there the rebuild that maintain starts by itself gives each table that keeps a removed month the
// rows of it as they were: also what the month got again after its removal, which counts in `readded` alone, and the
// checks of the ids that `samples` lost with it. The restore brings each copy of the month and no statistics table. A
// second removal of the month, on the new pair, changes nothing either. Source of truth: the rows of the jobs before the
// backup; the events written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removed_month_through_a_backup_and_a_restore() {
    const GONE: u32 = 202_609;
    let gone = Month::parse("2026-09").unwrap();
    let a = rig().await;
    let author = hex32(0xa1, 1);
    // `keep` leaves the three newest months of the record alone: October, November and December here.
    let september = START - 35 * DAY;
    let note = |at: u64, n: u64, ins: i32| Ev::new(1, &author, at, &hex32(1, n), ins);
    a.write(&[
        note(september, 1, D).seen(2, "req", T, D),
        note(september + 1, 2, D),
        note(START - 5 * DAY, 3, D),
        note(START, 4, D),
        note(T, 5, D),
        Ev::new(1_059, &author, september, &hex32(3, 1), D),
    ])
    .await;
    a.ch(&format!(
        "INSERT INTO samples (relay, session, id, created_at, kind, claim, outcome, asked_at, ins) VALUES \
         (1, 1, unhex('{}'), {september}, 1, 'known', 'served', {}, {D})",
        hex32(1, 1),
        september + 3_600,
    ))
    .await;
    a.run(D).await;
    months(&a).await;
    let counted = kept_rows(&a, GONE).await;
    let november = kept_rows(&a, 202_611).await;
    let tables = |rows: &[String]| -> BTreeSet<String> {
        let table = |row: &String| row.split(' ').next().unwrap().to_owned();
        rows.iter().map(table).collect()
    };
    let of_september = tables(&counted);
    for table in [
        "kind_day",
        "relay_day",
        "author_day",
        "seen_day",
        "id_checks",
    ] {
        assert!(of_september.contains(table), "{table}: {counted:#?}");
    }
    assert!(
        of_september.len() > 16 && tables(&november).len() > 10,
        "{of_september:?} {november:#?}"
    );

    prune::keep(a.db.store(), gone).await.unwrap();
    assert_eq!(kept_rows(&a, GONE).await, counted);
    // Two events of September come again.
    a.write(&[note(september, 1, D + 1), note(september + 1, 2, D + 1)])
        .await;
    a.locate().await;
    a.run(D + 1).await;
    let before = kept_rows(&a, GONE).await;
    assert_ne!(before, counted);
    let readded = "SELECT sum(n), sum(readded) FROM kind_day FINAL WHERE toYYYYMM(day) = 202609";
    assert_eq!(a.read(readded).await, ["3 2"]);

    let target = s3::target(&s3::url(&format!("month-{}", a.db.name()))).await;
    // An hour ahead, so each part is older than the minute of the backup.
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let backup = Run {
        at: i64::try_from(now.as_secs()).unwrap() + 3_600,
        tag: None,
        config: vec![ConfigFile {
            name: "bigbrotr.toml",
            bytes: b"[collect]\n".to_vec(),
        }],
        keep_days: None,
        take_over: false,
        lock_wait: Duration::from_secs(5),
        daily: false,
        s3_tries: 12,
    };
    let id = backup::run(a.db.store(), &target, backup).await.unwrap().id;
    let b = TempDb::unmigrated().await;
    let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{}.restored", b.name()));
    let restored = Restore {
        id: &id,
        from: None,
        confirm: Some(&id),
        secrets: Path::new("/nonexistent"),
        users: &[],
        config_out: &out,
        lock_wait: Duration::from_secs(5),
        s3_tries: 12,
        sample: 100,
    };
    let doc = restore::run(b.store(), &target, &restored).await.unwrap();
    // `ok` is false: the ids of these events are numbers, not their hashes, and the sample check says so.
    assert!(
        doc.damaged.is_empty() && doc.scrub.bad_id == doc.scrub.checked,
        "{doc:?}"
    );
    for folder in ["backups", "pieces"] {
        target.remove(folder).await.unwrap();
    }
    target.delete("INSTALLATION.json").await.unwrap();

    let b = Rig::over(b).await;
    assert_eq!(kept_rows(&b, GONE).await, Vec::<String>::new());
    let copies = "SELECT count() FROM prune_stats WHERE row = ''";
    let of_a = a.read(copies).await;
    assert_ne!(of_a, ["0"]);
    assert_eq!(b.read(copies).await, of_a);
    let events = "SELECT toYYYYMM(toDateTime(created_at, 'UTC')), count() FROM events FINAL GROUP BY 1 ORDER BY 1";
    assert_eq!(
        b.read(events).await,
        ["202609 2", "202610 1", "202611 1", "202612 1"]
    );
    let report = trigger(&b, D + 1).await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    months(&b).await;
    assert_eq!(kept_rows(&b, GONE).await, before);
    // The tables of the month end name the last insert day that they were computed with: here one day later.
    let later = |row: String| match row.split(' ').next() {
        Some(table) if MONTHLY.contains(&table) || OF_AUTHORS.contains(&table) => {
            row.replace(&format!(",{D})"), &format!(",{})", D + 1))
        }
        _ => row,
    };
    let november: Vec<String> = november.into_iter().map(later).collect();
    assert_eq!(kept_rows(&b, 202_611).await, november);

    prune::keep(b.db.store(), gone).await.unwrap();
    let some = ["kind_day", "relay_day", "author_day", "seen_day"];
    let again = rebuild::run(b.job(), &some, Removed::Keep, after(D + 1), ONE).await;
    let again = again.unwrap().unwrap();
    assert!(again.failed.is_empty(), "{:?}", again.failed);
    assert_eq!(kept_rows(&b, GONE).await, before);
}

// Property: for each table, the months and the rows that `leaving` names are those that a rebuild without these months
// takes away: as many rows as it names are gone or, for a week that lies in October and in November, count less, no row
// of another month changes but in `author_cohort`, and a second plan names nothing. That of `author_day` alone names
// tables that lose them too. The tables whose rows have no month lose nothing by the plan; it names both months for those
// made from the record, and so does their rebuild. The plan changes nothing and writes no `governor` row. With no removed
// month it is empty. Source of truth: the rows before and after, and the events written here.
#[tokio::test]
async fn leaving_is_what_goes() {
    let rig = rig().await;
    let author = hex32(0xa1, 1);
    let ev = |at: u64, n: u64| Ev::new(1, &author, at, &hex32(1, n), D);
    rig.write(&[
        ev(START - 40 * DAY, 1).seen(2, "req", T, D),
        ev(START - 40 * DAY, 5),
        ev(START - 5 * DAY, 2).seen(2, "req", T, D),
        Ev::new(1, &hex32(0xa2, 1), START - DAY, &hex32(1, 3), D),
        ev(START, 4).seen(2, "req", T, D),
    ])
    .await;
    rig.run(D).await;
    months(&rig).await;
    for table in all() {
        let leaving = rebuild::leaving(rig.job(), table).await.unwrap();
        let none = Leaving {
            made_from: leaving.made_from.clone(),
            ..Leaving::default()
        };
        assert_eq!(leaving, none, "{table}");
    }
    prune_before(&rig, "2026-11").await;
    // Two rows of one key, as two insert days leave them until a merge, are one row for a reader.
    rig.ch("INSERT INTO relay_day SELECT * FROM relay_day WHERE toYYYYMM(day) < 202611")
        .await;
    let start = every_row(&rig).await;
    // The ticks of the jobs above.
    rig.pg("DELETE FROM governor").await;
    let of_the_record = [
        "relay_span",
        "author_kind",
        "current",
        "deletion",
        "author_relay",
        "cited_day",
        "author_counts",
    ];
    let mut of_months = Vec::new();
    let mut plans = BTreeMap::new();
    for table in all() {
        let leaving = rebuild::leaving(rig.job(), table).await.unwrap();
        if !leaving.months.is_empty() {
            assert_eq!(leaving.months, [202_609, 202_610], "{table}");
            of_months.push(table);
        }
        let with: &[&str] = if table == "author_day" {
            &["active_authors", "relay_list_stats", "author_cohort"]
        } else {
            &[]
        };
        assert_eq!(leaving.tables, with, "{table}");
        let uncounted: &[u32] = if of_the_record.contains(&table) {
            &[202_609, 202_610]
        } else {
            &[]
        };
        assert_eq!(leaving.uncounted, uncounted, "{table}");
        plans.insert(table, leaving);
    }
    assert_eq!(every_row(&rig).await, start);
    let ticks = rig
        .db
        .postgres()
        .query("SELECT id FROM governor", &[])
        .await;
    assert!(ticks.unwrap().is_empty());
    of_months.sort_unstable();
    // Those with rows here: `arrival_spread`, `relay_removal_month` and `restricted_served` have none.
    let with_a_month = [
        "active_authors",
        "author_cohort",
        "author_day",
        "author_volume_month",
        "delay_first",
        "facet_day",
        "facet_month",
        "holder_month",
        "kind_day",
        "no_holder_left",
        "overlap",
        "relay_day",
        "relay_first",
        "relay_kind_month",
        "replication",
        "replication_month",
        "seen_day",
        "seen_only_here",
    ];
    assert_eq!(of_months, with_a_month);

    // `replication_month` reads `overlap`, which this order rebuilds before it.
    for table in all() {
        let Leaving {
            months,
            rows: named,
            ..
        } = &plans[table];
        let ((ended, count), _) = asked(&rig, table, months, D).await;
        let left = rows(&rig, table).await;
        if of_months.contains(&table) {
            let kept = start[table].iter().filter(|row| left.contains(row)).count();
            // The first month of an author is another one then, so its rows of November change too. Of the 14 rows, by
            // hand: 3 of `cohort`, 4 of `flow`, 2 of `days` and 2 of `first_month` count events of the two months.
            let gone = if table == "author_cohort" {
                assert_eq!((start[table].len(), left.len()), (14, 4));
                11
            } else {
                start[table].len() - kept
            };
            assert_eq!(gone, usize::try_from(*named).unwrap(), "{table}");
            let again = rebuild::leaving(rig.job(), table).await.unwrap();
            assert_eq!(again.rows, 0, "{table}");
            assert_eq!(&ended.not_counted, months, "{table}");
        }
        if of_the_record.contains(&table) {
            assert_eq!(ended.not_counted, [202_609, 202_610], "{table}");
        }
        // `rows` sums the rows that two slices wrote of one key of a monthly table.
        if !MONTHLY.contains(&table) {
            assert_eq!(count, u64::try_from(left.len()).unwrap(), "{table}");
        }
    }
    let weeks = "SELECT start, n FROM active_authors FINAL WHERE period = 'week'";
    assert_eq!(rig.read(weeks).await, ["2026-10-26 1"]);
}

// Property: with the removed months gone from the tables that others are made from, a rebuild that drops nothing takes them
// away only where the plan of the source said so. The monthly tables made from `relay_day`, `kind_day` and `overlap` keep
// every row. `active_authors` and `author_cohort` keep theirs while `author_day` has the months; after it lost them, they
// lose them too, and `uncounted` names them before and the run after. The next rebuild loses nothing. Source of truth: the
// rows before each rebuild.
#[tokio::test]
async fn a_month_goes_only_with_its_source() {
    let rig = rig().await;
    for (at, n) in [(START - 40 * DAY, 1), (START - 5 * DAY, 3), (START, 5)] {
        rig.write(&on_three_and_one(at, n)).await;
    }
    rig.run(D).await;
    months(&rig).await;
    prune_before(&rig, "2026-11").await;
    let gone = [202_609, 202_610];
    let start = every_row(&rig).await;
    let of_authors = ["active_authors", "author_cohort"];
    let of_the_rest = [
        "seen_only_here",
        "replication_month",
        "holder_month",
        "author_volume_month",
    ];
    let keeps = async |tables: &[&'static str]| {
        for table in tables {
            let lost = rebuild::uncounted(rig.job(), table).await.unwrap();
            assert_eq!(lost, Vec::<u32>::new(), "{table}");
            let ((ended, _), _) = asked(&rig, table, &[], D).await;
            assert_eq!(ended.not_counted, Vec::<u32>::new(), "{table}");
            assert_eq!(rows(&rig, table).await, start[table], "{table}");
        }
    };
    for source in ["relay_day", "kind_day", "overlap"] {
        asked(&rig, source, &gone, D).await;
        assert_ne!(rows(&rig, source).await, start[source], "{source}");
    }
    keeps(&of_the_rest).await;
    keeps(&of_authors).await;
    for table in of_authors {
        let plan = rebuild::leaving(rig.job(), table).await.unwrap();
        assert_eq!(plan.made_from, ["author_day"], "{table}");
    }

    asked(&rig, "author_day", &gone, D).await;
    for table in of_authors {
        let plan = rebuild::leaving(rig.job(), table).await.unwrap();
        assert_eq!((plan.months, plan.made_from), (gone.to_vec(), vec![]));
        let lost = rebuild::uncounted(rig.job(), table).await.unwrap();
        assert_eq!(lost, gone, "{table}");
        let ((ended, _), _) = asked(&rig, table, &[], D).await;
        assert_eq!(ended.not_counted, gone, "{table}");
        let left = rebuild::leaving(rig.job(), table).await.unwrap();
        assert_eq!(left, Leaving::default(), "{table}");
        let ((ended, _), _) = asked(&rig, table, &[], D).await;
        assert_eq!(ended.not_counted, Vec::<u32>::new(), "{table}");
    }
}

// Property: a month that a prune removes after the plan was read keeps its rows, in a table that is read month by month,
// in one made from another table and in a monthly one: the run takes only the months that it is given. Source of truth:
// the rows of the jobs before both removals.
#[tokio::test]
async fn a_month_removed_after_the_plan_stays() {
    let rig = rig().await;
    for (at, n) in [(START - 40 * DAY, 1), (START - 5 * DAY, 3), (START, 5)] {
        rig.write(&on_three_and_one(at, n)).await;
    }
    rig.run(D).await;
    months(&rig).await;
    let active = "SELECT period, start, n FROM active_authors FINAL WHERE toYYYYMM(start) = 202610 ORDER BY ALL";
    let (october, active_october) = (of_month(&rig, 202_610).await, rig.read(active).await);
    prune_before(&rig, "2026-10").await;
    let plan = rebuild::leaving(rig.job(), "relay_day").await.unwrap();
    assert_eq!(plan.months, [202_609]);
    prune_before(&rig, "2026-11").await;
    for table in ["relay_day", "active_authors", "overlap"] {
        let ((ended, _), said) = asked(&rig, table, &plan.months, D).await;
        assert_eq!(ended.not_counted, [202_609], "{table}");
        let months: Vec<&Said> = said
            .iter()
            .filter(|said| matches!(said, Said::Month { .. }))
            .collect();
        let read = if table == "active_authors" {
            vec![]
        } else {
            vec![read_month(202_611)]
        };
        assert_eq!(months, read.iter().collect::<Vec<_>>(), "{table}");
        let left = rebuild::leaving(rig.job(), table).await.unwrap();
        assert_eq!(left.months, [202_610], "{table}");
    }
    assert_eq!(of_month(&rig, 202_610).await, october);
    assert_eq!(rig.read(active).await, active_october);
}

// Property: a rebuild that a person asks for of a table that counts relays writes the changes of the registry that wait
// as the next map version, loads it and counts by it, also when a version before it was written and never loaded, whose
// rows it undoes; that of `kind_day` loads nothing, and with no change that waits nor does the other one. The other
// tables of relays are due after it, this one is not. A monthly table made from an `overlap` of the map before counts by
// that one, so it stays due with it. Source of truth: the registry, the map and the sightings written here.
#[tokio::test]
async fn asked_loads_the_relay_map() {
    let rig = rig().await;
    // The relay 3 is an alias of 1 in the loaded map, and of 2 in the registry.
    rig.pg(
        "INSERT INTO relay (id, url, norm_version, network, state, state_at, alias_of, discovered_at, discovered_source) \
         OVERRIDING SYSTEM VALUE \
         SELECT id, 'wss://' || id || '.example', 1, 'clearnet', CASE id WHEN 3 THEN 'alias' ELSE 'active' END, now(), \
                CASE id WHEN 3 THEN 2 END, now(), 'seed' FROM generate_series(1, 3) AS id",
    )
    .await;
    let at = START - 5 * DAY;
    let ev = |n: u64| Ev::new(1, &hex32(0xa1, 1), at, &hex32(1, n), D);
    rig.write(&[ev(1).seen(3, "req", T, D), ev(2).seen(2, "req", T, D)])
        .await;
    rig.run(D).await;
    months(&rig).await;
    let pairs = "SELECT relay, sum(n) FROM relay_day FINAL GROUP BY relay ORDER BY relay";
    assert_eq!(rig.read(pairs).await, ["1 2", "2 1"]);
    let begins = |epoch, months| Said::Begins {
        epoch,
        day: D,
        months,
    };

    let (_, said) = asked(&rig, "kind_day", &[], D).await;
    assert_eq!(
        said,
        [
            begins(4, Some(1)),
            read_month(202_610),
            Said::InPlace,
            Said::Ended
        ]
    );
    // A version that was written and never loaded: the relay 1 as an alias of 2.
    rig.ch("INSERT INTO relay_canon VALUES (1, 2, 2, now64(3), 'never loaded')")
        .await;
    let ((ended, count), said) = asked(&rig, "relay_day", &[], D).await;
    let loaded = Said::MapLoaded {
        version: 3,
        changes: 1,
    };
    assert_eq!(
        said,
        [
            loaded,
            begins(4, Some(1)),
            read_month(202_610),
            Said::InPlace,
            Said::Ended
        ]
    );
    assert_eq!((ended.epoch, ended.day, count), (4, D, 2));
    assert_eq!(rig.read(pairs).await, ["1 2", "2 2"]);
    let map = "SELECT relay, canonical, reason FROM relay_canon WHERE version = 3 ORDER BY relay";
    assert_eq!(rig.read(map).await, ["1 1 rebuild", "3 2 rebuild"]);
    let (_, said) = asked(&rig, "relay_day", &[], D).await;
    assert_eq!(
        said,
        [
            begins(5, Some(1)),
            read_month(202_610),
            Said::InPlace,
            Said::Ended
        ]
    );

    asked(&rig, "replication_month", &[], D).await;
    let canon = async |table: &str| {
        let checkpoint = checkpoints(&rig).await[table].clone();
        checkpoint.split(' ').nth(2).unwrap().to_owned()
    };
    assert_eq!(canon("relay_day").await, "3");
    assert_eq!(canon("overlap").await, "0");
    assert_eq!(canon("replication_month").await, "0");
    rig.pg("UPDATE derived SET epoch = 3").await;
    moved(&rig, D).await;
    assert!(!rebuilt(&rig).await.contains(&"relay_day".to_owned()));
    for table in OF_RELAYS {
        assert_eq!(canon(table).await, "3", "{table}");
    }
    assert!(trigger(&rig, D).await.is_none());
}

// Property: after `prune --before` removed October, a rebuild of `seen_day` and `facet_month` leaves the rows of that month
// as they are, though the record cannot give them again, and computes those of November: the totals of `seen_day` are
// those of before the prune, and `facet_month` holds the rows of the day job. An event and its pair that came again for
// October are in no row, neither from the day job nor from the rebuild. Source of truth: the rows of the day job.
#[tokio::test]
async fn seen_day_keeps_removed_months() {
    let rig = rig().await;
    let october = START - 5 * DAY;
    let ev = |at: u64, n: u64, ins: i32| Ev::new(1, &hex32(0xa1, 1), at, &hex32(1, n), ins);
    rig.write(&[
        ev(october, 1, D).seen(2, "req", T, D).content(700),
        ev(october + 1, 2, D).level("lean"),
        ev(START, 3, D).content(0),
    ])
    .await;
    rig.run(D).await;
    let tables = ["seen_day", "facet_month"];
    let every = async || [rows(&rig, tables[0]).await, rows(&rig, tables[1]).await];
    let totals =
        "SELECT sum(events), sum(received_bytes), sum(events_on_relays) FROM seen_day FINAL";
    let before = every().await;
    assert_eq!((before[0].len(), before[1].len()), (2, 10), "{before:?}");
    assert_eq!(rig.read(totals).await, ["3 701 4"]);

    prune_before(&rig, "2026-11").await;
    rig.write(&[ev(october, 1, D + 1), ev(october, 4, D + 1)])
        .await;
    rig.run(D + 1).await;
    assert_eq!(every().await, before, "the day job");
    for table in tables {
        rig.ch(&format!("DELETE FROM {table} WHERE month = '2026-11-01'"))
            .await;
    }
    run(&rig, &tables, Removed::Keep, D + 1, ONE).await;
    assert_eq!(every().await, before, "the rebuild");
    assert_eq!(rig.read(totals).await, ["3 701 4"]);
}

/// Two events of the month that `at` is in, one on the relays 1, 2 and 5 and one on the relay 1 alone, and a list of
/// their author at that second, which no relay gave and which names the relay 1.
fn on_three_and_one(at: u64, n: u64) -> [Ev; 3] {
    let ev = |n: u64| Ev::new(1, &hex32(0xa1, 1), at, &hex32(1, n), D);
    let list = Ev::new(10_002, &hex32(0xa1, 1), at, &hex32(2, n), D);
    [
        ev(n).seen(2, "req", T, D).seen(5, "req", T, D),
        ev(n + 1),
        list.unseen().tag(&["r", A]),
    ]
}

/// The tables with a month whose rows count canonical relays, so they read `sightings`.
/// `arrival_spread`, `relay_removal_month` and `restricted_served` have a month too, and no row here.
const MONTHS_OF_RELAYS: [&str; 11] = [
    "holder_month",
    "no_holder_left",
    "overlap",
    "relay_day",
    "relay_first",
    "relay_kind_month",
    "relay_lag",
    "replication",
    "replication_month",
    "seen_day",
    "seen_only_here",
];

// Property: rows that a rebuild kept name the oldest relay map that one of them was built with, and version 0, the map
// before the first alias decision, is such a version and not "no row". September is removed at version 0 and October at
// version 1; after the reload that follows each removal the tables that count relays hold the removed months as before,
// `canon_removed` is 0 there, in the copy for readers too, and November counts by the loaded map. A table with no kept
// row has NULL. Source of truth: the rows before each removal, and the relays of the events written here.
#[tokio::test]
async fn kept_rows_name_their_relay_map() {
    let rig = rig().await;
    rig.ch(
        "INSERT INTO relays (id, url, network, host) VALUES (5, 'wss://c.example', 'clearnet', 5)",
    )
    .await;
    for (at, n) in [(START - 40 * DAY, 1), (START - 5 * DAY, 3), (START, 5)] {
        rig.write(&on_three_and_one(at, n)).await;
    }
    rig.run(D).await;
    months(&rig).await;
    let relays_of = async |month: u32| {
        let sql = format!(
            "SELECT k, sum(delta) AS n FROM replication FINAL WHERE month = {month} GROUP BY k HAVING n != 0 ORDER BY k"
        );
        rig.read(&sql).await
    };
    let mut kept = BTreeMap::new();
    for (removed, confirm, relay, version) in
        [(202_609, "2026-10", 2, 1), (202_610, "2026-11", 5, 2)]
    {
        kept.insert(removed, of_month(&rig, removed).await);
        prune_before(&rig, confirm).await;
        rig.map(&[(relay, 1)], version).await;
        moved(&rig, D).await;
        for (month, rows) in &kept {
            assert_eq!(&of_month(&rig, *month).await, rows, "{month} at {version}");
        }
        for (table, checkpoint) in checkpoints(&rig).await {
            let stands = match table.as_str() {
                table if MONTHS_OF_RELAYS.contains(&table) => format!(" {version} 0 ok"),
                table if OF_RELAYS.contains(&table) => format!(" {version} none ok"),
                // The prune took lists, so this one is built again, with the loaded map.
                "list_span" => format!(" {version} none ok"),
                _ => " 0 none ok".to_owned(),
            };
            assert!(checkpoint.ends_with(&stands), "{table}: {checkpoint}");
        }
        let copy = "SELECT tbl FROM derived_state FINAL WHERE canon_removed = 0 ORDER BY tbl";
        assert_eq!(rig.read(copy).await, MONTHS_OF_RELAYS);
    }
    assert_eq!(relays_of(202_609).await, ["1 1", "3 1"]);
    assert_eq!(relays_of(202_610).await, ["1 1", "2 1"]);
    assert_eq!(relays_of(202_611).await, ["1 2"]);
}

// Property: a table that is rebuilt alone after a reload, while the table that it reads still counts by the map before,
// names that older map: `holder_month` takes its ranks from `relay_day`, and `author_dist` the relays of an author from
// `author_relay`. So both are counted again after the two that they read, no address that became an alias counts any more,
// and nothing is due then. Source of truth: the relays of the events written here, by hand, with 1 an alias of
// 2.
#[tokio::test]
async fn rebuilt_alone_after_a_reload() {
    let rig = rig().await;
    rig.ch(
        "INSERT INTO relays (id, url, network, host) VALUES (5, 'wss://c.example', 'clearnet', 5)",
    )
    .await;
    rig.write(&on_three_and_one(START, 5)).await;
    rig.run(D).await;
    months(&rig).await;
    rig.map(&[(1, 2)], 1).await;
    let tables = ["holder_month", "author_dist"];
    run(&rig, &tables, Removed::Keep, D, ONE).await;
    let at = async || {
        let at = checkpoints(&rig).await;
        tables.map(|table| at[table].clone())
    };
    let stands = |at: &str| tables.map(|_| format!("{at} none ok"));
    assert_eq!(at().await, stands(&format!("4 {D} 0")));
    let relays = "SELECT b, authors FROM author_dist WHERE metric = 'seen_on_relays'";
    assert_eq!(rig.read(relays).await, ["3 1"]);

    moved(&rig, D).await;
    // The month of `holder_month` ran again, and `author_dist` was built again.
    assert_eq!(
        at().await,
        [format!("4 {D} 1 none ok"), format!("5 {D} 1 none ok")]
    );
    assert_eq!(rig.read(relays).await, ["2 1"]);
    let ranks = "SELECT dim, key, position, events FROM holder_month WHERE dim IN ('rank', 'cover') ORDER BY dim, position";
    let expected = ["cover 2 1 2", "rank 2 1 2", "rank 5 2 1"];
    assert_eq!(rig.read(ranks).await, expected);
    assert!(trigger(&rig, D).await.is_none());
}

// Property: after `prune --provenance` of a month a rebuild keeps the rows of the month in each table that reads
// `sightings`, which the record cannot give again, and names their relay map; `kind_day`, `author_day`, `facet_month`,
// `facet_day` and `author_volume_month` read `events` alone, whose rows are still there, so they are computed again.
// Source of truth: the rows before the removal, with those five tables empty before the rebuild.
#[tokio::test]
async fn removed_provenance() {
    let rig = rig().await;
    rig.write(&on_three_and_one(START - 5 * DAY, 1)).await;
    rig.run(D).await;
    months(&rig).await;
    let before = of_month(&rig, 202_610).await;
    let tables: BTreeSet<&str> = before.iter().filter_map(|r| r.split(' ').next()).collect();
    let of_events = [
        "author_day",
        "author_volume_month",
        "facet_day",
        "facet_month",
        "kind_day",
    ];
    let of_sightings = MONTHS_OF_RELAYS.into_iter().chain(["delay_first"]);
    let every: BTreeSet<&str> = of_sightings.clone().chain(of_events).collect();
    assert_eq!(tables, every, "each table has a row to keep");

    let action = Action::Provenance {
        month: Month::parse("2026-11").unwrap(),
        since: History::LiveOnly,
        sightings: Some(true),
    };
    prune::apply(rig.db.store(), action, Some("2026-11"), false)
        .await
        .unwrap();
    let left = "SELECT (SELECT count() FROM sightings), (SELECT count() FROM events)";
    assert_eq!(rig.read(left).await, ["0 3"]);
    for table in of_events {
        rig.ch(&format!("TRUNCATE TABLE {table}")).await;
    }
    run(&rig, &all(), Removed::Keep, D, ONE).await;
    assert_eq!(of_month(&rig, 202_610).await, before);
    for (table, checkpoint) in checkpoints(&rig).await {
        let kept = of_sightings.clone().any(|of| of == table);
        let canon = if kept { "0" } else { "none" };
        assert_eq!(checkpoint, format!("4 {D} 0 {canon} ok"), "{table}");
    }
}

/// `rebuild::trigger`, which finds work exactly when `rebuild::due` says so.
pub(crate) async fn trigger(rig: &Rig, day: i32) -> Option<Report> {
    let queued = async || {
        let rows = job_rows(rig).await;
        rows.iter()
            .any(|r| r.starts_with("rebuild:day_") && r.ends_with(" queued"))
    };
    let working = queued().await;
    let due = rebuild::due(rig.job(), after(day)).await.unwrap();
    let report = Box::pin(rebuild::trigger(rig.job(), after(day), ONE));
    let report = rig.beside_collect(report).await.unwrap();
    assert_eq!(due, working || report.is_some());
    report
}

/// What `maintain` does after another relay map is loaded: `trigger`, then the months that are due.
pub(crate) async fn moved(rig: &Rig, day: i32) {
    let report = trigger(rig, day).await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    months(rig).await;
}

/// Whether PostgreSQL has a row of `from`.
async fn has(rig: &Rig, from: &str) -> bool {
    let sql = format!("SELECT EXISTS (SELECT 1 FROM {from})");
    let row = rig.db.postgres().query_one(&sql, &[]).await.unwrap();
    row.get(0)
}

async fn until(rig: &Rig, from: &str) {
    while !has(rig, from).await {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

// Property: a table and the job row of its rebuild end together, so a kill at no moment leaves a table that ended and is
// made again: while another session holds the row, the table is not `ok`. Source of truth: the two rows of PostgreSQL.
#[tokio::test]
async fn a_table_ends_with_its_row() {
    let rig = rig().await;
    rig.write(&[Ev::new(1, &hex32(1, 1), T, &hex32(1, 1), D)])
        .await;
    rig.pg("DELETE FROM derived WHERE tbl = 'kind_day'").await;
    let trigger = rebuild::trigger(rig.job(), after(D), ONE);
    let mut run = Box::pin(rig.beside_collect(trigger));
    let row = "job WHERE name = 'rebuild:kind_day' AND state = 'running'";
    during(run.as_mut(), until(&rig, row)).await;
    let other = pg(&rig).await;
    let pid = other.query_one("SELECT pg_backend_pid()", &[]).await;
    let pid: i32 = pid.unwrap().get(0);
    let hold = format!("BEGIN; SELECT id FROM {row} FOR UPDATE");
    other.batch_execute(&hold).await.unwrap();
    let waits = format!("pg_stat_activity WHERE {pid} = ANY (pg_blocking_pids(pid))");
    during(run.as_mut(), until(&rig, &waits)).await;
    let ok = "derived WHERE tbl = 'kind_day' AND state = 'ok'";
    assert!(!has(&rig, ok).await);
    other.batch_execute("COMMIT").await.unwrap();
    let report = run.await.unwrap().unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert!(has(&rig, ok).await && !has(&rig, row).await);
}

// Property: so does a rebuild: the tables that had ended keep their epoch, and the next run makes the others alone.
// Source of truth: the epochs, one more for each run that began a table.
#[tokio::test]
async fn a_killed_rebuild_goes_on() {
    let rig = rig().await;
    every_table(&rig).await;
    rig.pg("DELETE FROM derived").await;
    // The month tables come after those of the day job.
    let reached = "SELECT EXISTS (SELECT 1 FROM derived WHERE tbl = 'current' AND state = 'ok')";
    killed(&rig, rebuild::trigger(rig.job(), after(D), ONE), reached).await;
    let ended = async || -> BTreeMap<String, i32> {
        let sql = "SELECT tbl, epoch FROM derived WHERE state = 'ok'";
        let rows = rig.db.postgres().query(sql, &[]).await.unwrap();
        rows.iter().map(|r| (r.get(0), r.get(1))).collect()
    };
    let at_the_kill = ended().await;
    for table in ["write_relay_span", "current"] {
        assert!(at_the_kill.contains_key(table), "{at_the_kill:?}");
    }
    let report = trigger(&rig, D).await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let after = ended().await;
    for (table, epoch) in &at_the_kill {
        assert_eq!(after.get(table), Some(epoch), "{table}");
    }
    let made: BTreeSet<&str> = report.ended.iter().map(|ended| ended.table).collect();
    let left = all().into_iter().filter(|&t| !at_the_kill.contains_key(t));
    assert_eq!(made, left.collect());
}

/// The state of the newest job row of each name.
async fn job_rows(rig: &Rig) -> Vec<String> {
    let sql = "SELECT DISTINCT ON (name) name || ' ' || state FROM job WHERE name LIKE 'rebuild:%' ORDER BY name, id DESC";
    let rows = rig.db.postgres().query(sql, &[]).await.unwrap();
    rows.iter().map(|r| r.get(0)).collect()
}

const AUTHORS: &str = "SELECT lower(hex(pubkey)), kind, sum(n) FROM author_kind GROUP BY pubkey, kind ORDER BY pubkey, kind";

// Property: with every table in its place nothing is rebuilt. A table with no `derived` row is built, a `failed`
// `author_kind` is built again and equals its direct query, and a queued job row of a table is answered and ends `done`,
// as one of a working table does with no rebuild; the row of a locator stays for its own. After a reload of the relay map
// each table that counts relays has the new version and the pairs of an address under its new relay, and no other one
// changes. A `failed` table that is no `sum` table is the day job's. The day job goes on at the next day. Source of
// truth: the epochs of `derived`, the job rows, and the queries of the test over `events` and `sightings`.
#[tokio::test]
async fn triggers() {
    let rig = rig().await;
    every_table(&rig).await;
    rig.run(D + 1).await;
    months(&rig).await;
    rig.checkpoint("kind_day", D + 1, "failed").await;
    assert!(trigger(&rig, D + 1).await.is_none());
    rig.checkpoint("kind_day", D + 1, "ok").await;

    // Its rows are twice there, as after a step that stopped between the attach and the checkpoint.
    rig.ch("INSERT INTO author_kind SELECT * FROM author_kind")
        .await;
    rig.checkpoint("author_kind", D, "failed").await;
    rig.ch("TRUNCATE TABLE relay_kind_month").await;
    rig.pg("DELETE FROM derived WHERE tbl = 'relay_kind_month'")
        .await;
    rig.pg(
        "INSERT INTO job (name, state) VALUES ('rebuild:author_kind', 'queued'), ('rebuild:relay_day', 'queued'), \
         ('rebuild:day_new', 'queued'), ('rebuild:id_index', 'queued')",
    )
    .await;
    let kinds = rows(&rig, "relay_kind_month").await;
    assert!(kinds.is_empty());
    let report = trigger(&rig, D + 1).await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(rebuilt(&rig).await, ["author_kind", "relay_day"]);
    let at = checkpoints(&rig).await;
    assert_eq!(at["relay_kind_month"], format!("1 {} 0 none ok", D + 1));
    assert_eq!(at["author_kind"], format!("4 {} 0 none ok", D + 1));
    let states = [
        "rebuild:author_kind done",
        "rebuild:day_new done",
        "rebuild:id_index queued",
        "rebuild:relay_day done",
        "rebuild:relay_kind_month done",
    ];
    assert_eq!(job_rows(&rig).await, states);
    let direct = |cut: i32| {
        format!(
            "SELECT lower(hex(pubkey)), kind, count() FROM events FINAL WHERE ins <= {cut} GROUP BY pubkey, kind \
             ORDER BY pubkey, kind"
        )
    };
    assert_eq!(rig.read(AUTHORS).await, rig.read(&direct(D + 1)).await);
    let pairs = async |relay: &str| {
        let direct = format!(
            "SELECT {relay} AS r, countDistinct(id) FROM sightings WHERE relay != 4 AND ins <= {} GROUP BY r ORDER BY r",
            D + 1
        );
        for table in ["relay_day", "relay_kind_month"] {
            let sum =
                format!("SELECT relay, sum(n) FROM {table} FINAL GROUP BY relay ORDER BY relay");
            assert_eq!(rig.read(&sum).await, rig.read(&direct).await, "{table}");
        }
    };
    pairs("if(relay = 3, 1, relay)").await;
    assert!(trigger(&rig, D + 1).await.is_none());

    rig.map(&[(2, 1)], 1).await;
    rig.pg("UPDATE derived SET epoch = 3").await;
    moved(&rig, D + 1).await;
    let again = rebuilt(&rig).await;
    assert!(again.iter().all(|table| OF_RELAYS.contains(&&table[..])));
    for (table, checkpoint) in checkpoints(&rig).await {
        let canon = u8::from(OF_RELAYS.contains(&table.as_str()));
        let stands = format!(" {} {canon} none ok", D + 1);
        assert!(checkpoint.ends_with(&stands), "{table}: {checkpoint}");
    }
    // These tables read the lists or the sessions of a relay too, and a month without its sightings waits for 30 days.
    let waits = [
        "deletion_compliance",
        "no_holder_left",
        "seen_only_here",
        "selective_absence",
        "selective_absence_author",
    ];
    let wait = "SELECT tbl FROM derived_state FINAL WHERE moved_months != [] ORDER BY tbl";
    assert_eq!(rig.read(wait).await, waits);
    pairs("1").await;
    assert_eq!(
        rig.read("SELECT DISTINCT r1, r2 FROM overlap").await,
        ["1 1"]
    );
    assert!(trigger(&rig, D + 1).await.is_none());

    rig.locate().await;
    let days = rig.run(D + 2).await.days;
    assert!(days.iter().all(|d| d.days == (D + 2, D + 2)), "{days:?}");
    assert_eq!(rig.read(AUTHORS).await, rig.read(&direct(D + 2)).await);
}

// Property: a raise of kind 5 from `meta` rebuilds `deletion` one day after it and not before, with the targets of the
// request that is richer now; its mark is `done` then, and nothing runs again. Source of truth:
// docs/spec/statistics.md#level-raise, with the times written here.
#[tokio::test]
async fn trigger_after_a_level_raise() {
    let rig = rig().await;
    let at =
        |day: i32| UNIX_EPOCH + Duration::from_secs(u64::try_from(day).unwrap() * DAY + DAY + 900);
    let secs = |t: SystemTime| t.duration_since(UNIX_EPOCH).unwrap().as_secs();
    let request = Ev::new(5, &hex32(1, 1), T, &hex32(2, 2), D);
    rig.write(&[request.clone().level("meta")]).await;
    rig.run(D).await;
    rig.write(&[request.tag(&["e", &hex32(3, 3)])]).await;
    let targets = "SELECT lower(hex(target)) FROM deletion";
    let mark = |raised: u64| {
        let pg = format!(
            "INSERT INTO level_raise (tbl, kind, raised, state) VALUES ('deletion', 5, to_timestamp({raised}), 'waiting')"
        );
        let rig = &rig;
        async move { rig.pg(&pg).await }
    };
    let state = async || -> String {
        let sql = "SELECT concat_ws(' ', state, late, extract(epoch FROM rebuilt_at)::bigint) FROM level_raise";
        rig.db.postgres().query_one(sql, &[]).await.unwrap().get(0)
    };
    mark(secs(at(D)) - DAY + 1).await;
    assert!(trigger(&rig, D).await.is_none());
    rig.pg("UPDATE level_raise SET raised = raised - interval '1 second'")
        .await;
    assert_eq!(rig.read(targets).await, Vec::<String>::new());
    assert!(trigger(&rig, D).await.unwrap().failed.is_empty());
    assert_eq!(rebuilt(&rig).await, ["deletion"]);
    assert_eq!(rig.read(targets).await, [hex32(3, 3)]);
    assert_eq!(state().await, format!("done 0 {}", secs(at(D))));
    assert!(trigger(&rig, D).await.is_none());
}

// Property: the mark of a level raise ends with its table and not with the run, so a run that stops after the table leaves
// no second rebuild of it: `deletion` had ended, and the next run makes `list_span` alone. Source of truth: the epochs, one
// more for each run that began a table.
#[tokio::test]
async fn a_raise_ends_with_its_table() {
    let rig = rig().await;
    rig.write(&[Ev::new(5, &hex32(1, 1), T, &hex32(2, 2), D)])
        .await;
    rig.pg("INSERT INTO level_raise (tbl, kind, raised, state) VALUES ('deletion', 5, to_timestamp(0), 'waiting'); \
            DELETE FROM derived WHERE tbl = 'list_span'")
        .await;
    let reached = "SELECT EXISTS (SELECT 1 FROM derived WHERE tbl = 'deletion' AND epoch = 4 AND state = 'ok')";
    killed(&rig, rebuild::trigger(rig.job(), after(D), ONE), reached).await;
    let report = trigger(&rig, D).await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let made: Vec<&str> = report.ended.iter().map(|ended| ended.table).collect();
    assert_eq!(made, ["list_span"]);
    assert!(has(&rig, "derived WHERE tbl = 'deletion' AND epoch = 4").await);
}

// Property: a table whose statement fails, in the fill of a month, in the run of a month of a monthly table or in a chunk
// of a whole one, keeps its rows and says `rebuilding`; a table that reads it does not run, one that the months make
// neither, and the others end; its job row is `failed`. The day job leaves such a table out, and the next trigger ends
// each. Source of truth: the constraints that the test sets on four tables, and the rows of the jobs.
#[tokio::test]
async fn a_failed_table_starts_again() {
    let rig = rig().await;
    every_table(&rig).await;
    rig.run(D + 2).await;
    months(&rig).await;
    let before = every_row(&rig).await;
    let held = [
        ("author_relay", "relay != 2"),
        ("overlap", "r1 != 2"),
        ("author_cohort", "authors = 0"),
        ("write_relay_span", "t_from = 0"),
    ];
    for (table, check) in held {
        rig.ch(&format!(
            "ALTER TABLE {table} ADD CONSTRAINT held CHECK {check}"
        ))
        .await;
    }
    let good = ["kind_day", "relay_day"];
    // A month reads `write_relay_span`, so `overlap` has its own failure only in a rebuild that leaves that table out.
    let of_months = ["overlap", "replication_month"];
    let others = [
        "write_relay_span",
        "relay_lag",
        "author_relay",
        "relay_declared",
        "seen_only_here",
        "author_cohort",
        "author_dist",
    ];
    let mut failed = Vec::new();
    for tables in [&of_months[..], &[&good[..], &others].concat()] {
        let report = rebuild::run(rig.job(), tables, Removed::Keep, after(D + 2), ONE).await;
        failed.extend(report.unwrap().unwrap().failed);
    }
    let bad = [&of_months[..], &others].concat();
    let tables = [&good[..], &bad].concat();
    let names: Vec<&str> = failed.iter().map(|f| f.table).collect();
    assert_eq!(names, bad);
    for n in [0, 2, 4, 7] {
        let cause = failed[n].error.to_string();
        assert!(cause.contains("held"), "{cause}");
    }
    for (n, read) in [
        (1, "overlap"),
        (3, "write_relay_span"),
        (5, "write_relay_span"),
        (6, "write_relay_span"),
        (8, "author_relay"),
    ] {
        let error = &failed[n].error;
        assert!(
            matches!(error, Error::NotBuilt { table } if table == read),
            "{n}: {error}"
        );
    }
    let at = checkpoints(&rig).await;
    let mut jobs = Vec::new();
    for table in &tables {
        let (state, job) = if good.contains(table) {
            ("ok", "done")
        } else {
            ("rebuilding", "failed")
        };
        assert_eq!(at[*table], format!("4 {} 0 none {state}", D + 2), "{table}");
        assert_eq!(rows(&rig, table).await, before[table], "{table}");
        jobs.push(format!("rebuild:{table} {job}"));
    }
    jobs.sort();
    assert_eq!(job_rows(&rig).await, jobs);

    rig.write(&[Ev::new(1, &hex32(0xa1, 1), T, &hex32(0xc0, 1), D + 3)])
        .await;
    rig.run(D + 3).await;
    let at = checkpoints(&rig).await;
    assert_eq!(at["author_relay"], format!("4 {} 0 none rebuilding", D + 2));
    for (table, _) in held {
        rig.ch(&format!("ALTER TABLE {table} DROP CONSTRAINT held"))
            .await;
    }
    let report = trigger(&rig, D + 3).await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let at = checkpoints(&rig).await;
    for table in bad {
        assert_eq!(at[table], format!("5 {} 0 none ok", D + 3), "{table}");
    }
    let sum = "SELECT (SELECT sum(n) FROM author_relay), (SELECT sum(events) FROM relay_declared)";
    let sums = rig.read(sum).await;
    let (pairs, declared) = sums[0].split_once(' ').unwrap();
    assert_eq!(pairs, declared);
}

/// The rows of the logs that a day writes once.
const LOGS: &str = "SELECT * FROM ( \
      SELECT insert_day, name, toString(start), toString(value) FROM headline_log FINAL UNION ALL \
      SELECT insert_day, 'deletion_log', toString(ids_stored), toString(ids_not_stored) FROM deletion_log FINAL) \
    ORDER BY ALL";

/// A person asks for the rebuild of `table`: the day after `D` closes after its first month, and the next one after the
/// second. Returns the last days of the tables `watched` at each month.
async fn two_days_beside(rig: &Rig, table: &str, watched: [&str; 3]) -> Vec<[i32; 3]> {
    // Collect runs, and the last epoch of each lane is of the day after D.
    rig.pg("UPDATE collect_stop SET clean = false").await;
    rig.epoch(D + 1, 1).await;
    let runtime = tokio::runtime::Handle::current();
    let stood = Mutex::new(Vec::<[i32; 3]>::new());
    let tell = |what: Said| {
        if !matches!(what, Said::Month { .. }) {
            return;
        }
        tokio::task::block_in_place(|| {
            runtime.block_on(async {
                let at = checkpoints(rig).await;
                let done = |table: &str| at[table].split(' ').nth(1).unwrap().parse().unwrap();
                let months = {
                    let mut stood = stood.lock().unwrap();
                    stood.push(watched.map(done));
                    stood.len()
                };
                if months <= 2 {
                    rig.epoch(D + 1 + i32::try_from(months).unwrap(), 1).await;
                }
            });
        });
    };
    let run = rebuild::asked(rig.job(), table, &[], after(D + 2), ONE, &tell);
    let (ended, _) = rig.beside_collect(Box::pin(run)).await.unwrap().unwrap();
    assert_eq!(ended.day, D);
    rig.pg("UPDATE collect_stop SET clean = true").await;
    stood.into_inner().unwrap()
}

// Property: the days that close while a rebuild runs are counted before its next month, in every table that the rebuild
// neither writes nor reads; the table of the rebuild ends at the day that was closed at its start. After the rebuild the
// day job brings all of them to the rows, and the logs to the days, that an installation has with no rebuild. Source of
// truth: the same record with no rebuild.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_day_closes_during_a_rebuild() {
    let (rig, alone) = tokio::join!(rig(), rig());
    for rig in [&rig, &alone] {
        // The registry of the relay map that is loaded: a rebuild that a person asks for reads it again.
        rig.pg(
            "INSERT INTO relay (id, url, norm_version, network, state, state_at, alias_of, discovered_at, discovered_source) \
             OVERRIDING SYSTEM VALUE \
             SELECT id, 'wss://' || id || '.example', 1, 'clearnet', CASE id WHEN 3 THEN 'alias' ELSE 'active' END, now(), \
                    CASE id WHEN 3 THEN 1 END, now(), 'seed' FROM generate_series(1, 3) AS id",
        )
        .await;
        every_table(rig).await;
        rig.run(D).await;
    }
    alone.run(D + 1).await;
    alone.run(D + 2).await;
    let watched = ["kind_day", "write_relay_span", "relay_lag"];
    let stood = two_days_beside(&rig, "relay_lag", watched).await;
    let days: Vec<i32> = stood.iter().map(|at| at[0]).collect();
    assert_eq!(days[..3], [D, D + 1, D + 2]);
    assert!(stood.iter().all(|at| at[1..] == [D, D]), "{stood:?}");

    rig.run(D + 2).await;
    assert_eq!(rig.read(LOGS).await, alone.read(LOGS).await);
    for table in TABLES {
        assert_eq!(
            rows(&rig, table).await,
            rows(&alone, table).await,
            "{table}"
        );
    }
}

// Property: a headline reads tables that stand at one day, so no table goes past a day of which one waits for the
// rebuild: the second day that closes during the rebuild of `kind_day` has its turn after it, and each day has its
// headlines. Source of truth: the events of each day written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_headline_waits_for_a_rebuild() {
    let rig = rig().await;
    let months = [90, 60, 30, 0].map(|days| T - days * DAY);
    let old = (0..)
        .zip(months)
        .map(|(n, at)| Ev::new(1, &hex32(1, 1), at, &hex32(1, n), D));
    let new = [
        Ev::new(1, &hex32(1, 1), T + DAY, &hex32(2, 1), D + 1),
        Ev::new(1, &hex32(1, 1), T + 2 * DAY, &hex32(2, 2), D + 2),
    ];
    rig.write(&old.chain(new).collect::<Vec<_>>()).await;
    rig.run(D).await;
    let stood = two_days_beside(
        &rig,
        "kind_day",
        ["relay_day", "active_authors", "kind_day"],
    )
    .await;
    assert_eq!(stood[0], [D; 3]);
    assert!(
        stood.len() > 2 && stood[1..].iter().all(|at| *at == [D + 1, D + 1, D]),
        "{stood:?}"
    );
    rig.run(D + 2).await;
    let shown = "SELECT toUInt16(insert_day), value FROM headline_log FINAL WHERE name = 'events_day' AND toUInt16(start) = toUInt16(insert_day) ORDER BY 1";
    let one_each = [D, D + 1, D + 2].map(|day| format!("{day} 1"));
    assert_eq!(rig.read(shown).await, one_each);
}

// Property (race): a rebuild counts no day while a removal goes on beside it, which past the history guard holds the lock
// `day_job`; before its next month after the removal it counts the day that has closed. Source of truth:
// docs/spec/data.md#prune-stats; the lock of the removal taken here, the checkpoint of `kind_day` at each month.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_day_beside_a_removal() {
    let rig = rig().await;
    every_table(&rig).await;
    rig.run(D).await;
    rig.pg("UPDATE collect_stop SET clean = false").await;
    rig.epoch(D + 1, 1).await;
    let removal = Session::open(rig.job()).await.unwrap();
    assert!(removal.try_lock("day_job").await.unwrap());
    let runtime = tokio::runtime::Handle::current();
    let stood = Mutex::new(Vec::<i32>::new());
    let tell = |what: Said| {
        if !matches!(what, Said::Month { .. }) {
            return;
        }
        tokio::task::block_in_place(|| {
            runtime.block_on(async {
                let at = checkpoints(&rig).await["kind_day"]
                    .split(' ')
                    .nth(1)
                    .unwrap()
                    .parse();
                let months = {
                    let mut stood = stood.lock().unwrap();
                    stood.push(at.unwrap());
                    stood.len()
                };
                match months {
                    1 => rig.epoch(D + 2, 1).await,
                    2 => removal.unlock("day_job").await.unwrap(),
                    _ => {}
                }
            });
        });
    };
    let run = Box::pin(rebuild::asked(
        rig.job(),
        "relay_lag",
        &[],
        after(D + 2),
        ONE,
        &tell,
    ));
    let ended = rig.beside_collect(run).await.unwrap();
    assert!(ended.is_some());
    let stood = stood.into_inner().unwrap();
    assert!(stood.len() > 2, "{stood:?}");
    assert_eq!(stood[..2], [D, D]);
    assert!(stood[2..].iter().all(|at| *at == D + 1), "{stood:?}");
}

// Property: a day inside a rebuild that meets the history guard ends there and is no failure: each table keeps its state
// and its last day, so the removal that frees the space copies every row that a table counts of a month that was removed
// before. Source of truth: docs/spec/data.md#prune-stats; the two events of November written here, one after the first
// removal; the guard comes with the checkpoint of `kind_day`, before the step of `relay_day`.
#[tokio::test]
async fn a_day_that_meets_the_history_guard_fails_no_table() {
    let rig = rig().await;
    let ev = |at: u64, n: u64, ins: i32| Ev::new(1, &hex32(0xa1, 1), at, &hex32(1, n), ins);
    let november = T - 20 * DAY;
    rig.write(&[ev(november, 1, D), ev(T, 2, D)]).await;
    rig.run(D).await;
    prune_before(&rig, "2026-12").await;
    rig.write(&[ev(november, 3, D + 1)]).await;
    rig.run(D + 1).await;
    let counted = "SELECT count() FROM relay_day WHERE toYYYYMM(day) = 202611";
    assert_eq!(rig.read(counted).await, ["2"]);

    rig.write(&[ev(T, 4, D + 2)]).await;
    rig.pg(&format!(
        "CREATE FUNCTION fills() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
           IF (SELECT done_ins FROM derived WHERE tbl = 'kind_day') = {} THEN NEW.bulk = 'days'; END IF; \
           RETURN NEW; END $$; \
         CREATE TRIGGER fills BEFORE INSERT OR UPDATE ON governor FOR EACH ROW EXECUTE FUNCTION fills(); \
         CREATE FUNCTION ticks() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
           UPDATE governor SET at = at; RETURN NEW; END $$; \
         CREATE TRIGGER ticks AFTER UPDATE ON derived FOR EACH ROW WHEN (NEW.tbl = 'kind_day') \
           EXECUTE FUNCTION ticks()",
        D + 2
    ))
    .await;
    let turns = Turns::default();
    let guarded = Box::pin(rebuild::run(
        rig.in_turns(&turns),
        &["relay_lag"],
        Removed::Keep,
        after(D + 2),
        ONE,
    ));
    let ended = rig.beside_collect(guarded).await;
    assert!(matches!(ended, Err(Error::HistoryGuard)), "{ended:?}");
    let at = checkpoints(&rig).await;
    assert_eq!(at["kind_day"], format!("3 {} 0 none ok", D + 2));
    let stood = at["relay_day"].clone();
    rig.pg("DROP TRIGGER fills ON governor; DROP TRIGGER ticks ON derived")
        .await;
    prune_before(&rig, "2026-12").await;
    Box::pin(run(&rig, &["relay_day"], Removed::Keep, D + 2, ONE)).await;
    let stands = format!("3 {} 0 none ok", D + 1);
    assert_eq!(
        (stood, rig.read(counted).await),
        (stands, vec!["2".to_owned()])
    );
}

// Property: a rebuild changes nothing while another process rebuilds one of its tables, for a name that is no statistics
// table and before the first insert day is closed; while a day of the day job runs, it waits for its end. Source of
// truth: the locks that the test holds, and the checkpoints.
#[tokio::test]
async fn waits_or_changes_nothing() {
    let rig = rig().await;
    rig.write(&[Ev::new(1, &hex32(1, 1), T, &hex32(1, 1), D)])
        .await;
    let start = checkpoints(&rig).await;
    let of =
        async |tables: &[&str]| rebuild::run(rig.job(), tables, Removed::Keep, after(D), ONE).await;
    let other = Session::open(rig.job()).await.unwrap();
    assert!(other.try_lock("rebuild:relay_day").await.unwrap());
    assert!(of(&["kind_day", "relay_day"]).await.unwrap().is_none());
    other.unlock("rebuild:relay_day").await.unwrap();
    for no_table in ["events", "id_index", "day_new", ""] {
        let refused = of(&["kind_day", no_table]).await.unwrap_err();
        assert!(matches!(&refused, Error::NoTable { name } if name == no_table));
    }
    rig.pg("UPDATE collect_stop SET clean = false").await;
    assert!(matches!(of(&["kind_day"]).await, Err(Error::NoClosedDay)));
    assert!(trigger(&rig, D).await.is_none());
    rig.pg("UPDATE collect_stop SET clean = true").await;
    assert_eq!(checkpoints(&rig).await, start);

    // The first rebuild of `author_day` did not end.
    rig.pg("UPDATE derived SET done_ins = 0, state = 'rebuilding' WHERE tbl = 'author_day'")
        .await;
    let report = of(&["active_authors"]).await.unwrap().unwrap();
    let error = &report.failed[0].error;
    assert!(matches!(error, Error::NotBuilt { table } if table == "author_day"));
    // The step of the day of `author_day` failed: it can hold a part of its next day.
    rig.checkpoint("author_day", D - 1, "failed").await;
    let report = of(&["author_cohort"]).await.unwrap().unwrap();
    let error = &report.failed[0].error;
    assert!(matches!(error, Error::Waits { table } if table == "author_cohort"));
    rig.checkpoint("author_day", D - 1, "ok").await;
    rig.pg(
        "UPDATE derived SET epoch = 3, state = 'ok' WHERE tbl IN ('active_authors', 'author_cohort')",
    )
    .await;
    let start = checkpoints(&rig).await;
    while !other.try_lock("day_pass").await.unwrap() {
        tokio::task::yield_now().await;
    }
    let waiting = async {
        one_waits(&rig).await;
        assert_eq!(checkpoints(&rig).await, start);
        other.unlock("day_pass").await.unwrap();
    };
    let ((_, said), ()) = tokio::join!(asked(&rig, "kind_day", &[], D), waiting);
    assert_eq!(said[0], Said::Waits);
    assert_eq!(rebuilt(&rig).await, ["kind_day"]);
}

/// Until a session waits for an advisory lock of the database.
async fn one_waits(rig: &Rig) {
    let sql = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
               AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
    let waits = async || -> i64 {
        let row = rig.db.postgres().query_one(sql, &[]).await;
        row.unwrap().get(0)
    };
    while waits().await == 0 {
        tokio::task::yield_now().await;
    }
}

// Property (race): a rebuild that a person started and that waited while `migrate` of another build made a table new
// changes nothing: it would count with the statements of its own build. Source of truth: the lock that `migrate` holds
// (docs/spec/data.md#statistics-file) and the ledger that it writes, both made here by hand; the checkpoints.
#[tokio::test]
async fn a_rebuild_that_waited_for_another_build_changes_nothing() {
    let rig = rig().await;
    rig.write(&[Ev::new(1, &hex32(1, 1), T, &hex32(1, 1), D)])
        .await;
    let other = Session::open(rig.job()).await.unwrap();
    assert!(other.try_lock("day_pass").await.unwrap());
    let start = checkpoints(&rig).await;
    let migrates = async {
        one_waits(&rig).await;
        let sql = "INSERT INTO schema_statistics \
                   SELECT applied + INTERVAL 1 SECOND, name, if(name = 'kind_day', 'other', sha256), columns \
                   FROM schema_statistics WHERE applied = (SELECT max(applied) FROM schema_statistics)";
        let written = rig.db.clickhouse().query(sql).execute().await;
        written.unwrap();
        other.unlock("day_pass").await.unwrap();
    };
    let asked = rebuild::asked(rig.job(), "kind_day", &[], after(D), ONE, &|_| {});
    let (ran, ()) = tokio::join!(asked, migrates);
    let e = ran.unwrap_err();
    let behind = matches!(e, Error::Store(bigbrotr_store::Error::Behind { .. }));
    assert!(behind, "{e}");
    assert_eq!(checkpoints(&rig).await, start);
}

// stats::the_first_month (the jobs). Property: the first rebuild of an installation gives each table of the months its last
// day also when no month had ended, and a question of whole months then says when the first month is counted, never an
// empty list; once a month had its run, one that found nothing to write too, the question has an answer. Source of truth:
// docs/spec/api.md#first-count.
#[tokio::test]
async fn a_first_month_after_the_first_rebuild() {
    let rig = rig().await;
    rig.pg("DELETE FROM derived").await;
    // 2026-12-09, the day that the rebuild counts
    rig.write(&[Ev::new(1, &hex32(1, 1), T, &hex32(1, 1), D)])
        .await;
    let q = query(&rig).await;
    let page = Paging {
        limit: 10,
        after: None,
    };
    let answers = async || {
        let overlap = stats::overlap(&q, &OverlapAsk::default(), page, ANSWER).await;
        let holders = stats::no_holder_left(&q, &NoHolderLeftAsk::default(), page, ANSWER).await;
        let volume = stats::author_volume(&q, &AuthorVolumeAsk::default(), page, ANSWER).await;
        let absence = SelectiveAbsenceAsk::default();
        let absence = stats::selective_absence(&q, &absence, page, ANSWER).await;
        [overlap.err(), holders.err(), volume.err(), absence.err()]
    };
    let report = trigger(&rig, D).await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    for refused in answers().await {
        let first = refused.unwrap().problem().first_count.unwrap();
        assert_eq!(first.period, Period::Month);
    }
    // a day of November, which had ended
    rig.write(&[Ev::new(1, &hex32(1, 2), T - 20 * DAY, &hex32(1, 2), D)])
        .await;
    rig.pg("DELETE FROM derived").await;
    let report = trigger(&rig, D).await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    for refused in answers().await {
        assert!(refused.is_none(), "{refused:?}");
    }
}

/// `migrate` of a build whose `statistics.sql` is `file`.
async fn migrate(rig: &Rig, file: &str) -> Result<MigrateDoc, bigbrotr_store::Error> {
    let o = Options {
        files: Files {
            statistics: Some(file),
            ..Files::BINARY
        },
        ..Options::new()
    };
    Box::pin(migrations::run(rig.db.store(), &o)).await
}

/// `STATISTICS` with `from`, which the statement of each of `tables` has once, as `to`.
fn another(tables: &[&str], from: &str, to: &str) -> String {
    let mut file = STATISTICS.to_owned();
    for table in tables {
        let head = format!("CREATE TABLE IF NOT EXISTS {table} (");
        let one = statements(STATISTICS)
            .into_iter()
            .find(|s| s.contains(&head));
        let one = one.unwrap();
        assert_eq!(one.matches(from).count(), 1, "{table}");
        file = file.replacen(one, &one.replace(from, to), 1);
    }
    file
}

// Property: the tables that a newer build made new, and those made from them, have after the next run of maintain the
// rows that they had, those of a month that `prune --before` removed too; no other table is counted. A build with other
// columns of a table with such a month is refused, and goes on once `rebuild --drop-removed` gave the month up in this one
// table. Source of truth: the rows of the jobs before.
#[tokio::test]
async fn a_table_made_new_has_its_numbers_again() {
    let (rig, _) = Box::pin(days_and_months()).await;
    prune_before(&rig, "2026-10").await;
    let removed = "SELECT DISTINCT tbl FROM prune_stats WHERE row = '' AND tbl IN ('kind_day', 'relay_day') ORDER BY tbl";
    assert_eq!(rig.read(removed).await, ["kind_day", "relay_day"]);
    // The lists are due after a prune whatever `migrate` does.
    trigger(&rig, D + 2).await.unwrap();
    let before = every_row(&rig).await;
    let made = ["kind_day", "zap_invoice", "relay_day"];
    let sync = "min_rows_to_fsync_after_merge = 1";
    let file = another(&made, sync, &format!("{sync}, merge_max_block_size = 4096"));
    let doc = migrate(&rig, &file).await.unwrap();
    for table in made {
        assert_eq!(rows(&rig, table).await, Vec::<String>::new(), "{table}");
    }
    let of = |rig: &BTreeMap<String, String>| -> BTreeMap<String, String> {
        let epoch = |at: &String| at.split(' ').next().unwrap().to_owned();
        rig.iter()
            .map(|(table, at)| (table.clone(), epoch(at)))
            .collect()
    };
    let waits = checkpoints(&rig).await;
    let report = trigger(&rig, D + 2).await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let after = every_row(&rig).await;
    for (table, rows) in &before {
        assert_eq!(&after[table], rows, "{table}");
    }
    let (was, now) = (of(&waits), of(&checkpoints(&rig).await));
    let counted: Vec<&String> = was
        .keys()
        .filter(|table| was[*table] != now[*table])
        .collect();
    assert_eq!(counted, doc.counted_again.iter().collect::<Vec<_>>());

    // The build of this test, which rebuilds only its own tables, is that of the first run: the tables differ from it in a
    // setting of the merges.
    let sql = "INSERT INTO schema_statistics \
               SELECT (SELECT max(applied) + INTERVAL 1 SECOND FROM schema_statistics), name, sha256, columns \
               FROM schema_statistics WHERE applied = (SELECT min(applied) FROM schema_statistics WHERE sha256 != '')";
    let first = rig.db.clickhouse().query(sql).execute().await;
    first.unwrap();
    let more = another(&["kind_day"], ") ENGINE", ", more UInt8) ENGINE");
    let e = migrate(&rig, &more).await.unwrap_err();
    assert!(
        matches!(e, bigbrotr_store::Error::MigrateRefused { .. }),
        "{e}"
    );
    assert!(e.to_string().contains("kind_day ("), "{e}");
    // The months that the command of the refusal names, one before 2020 with them.
    let leaving = rebuild::leaving(rig.job(), "kind_day").await.unwrap();
    asked(&rig, "kind_day", &leaving.months, D + 2).await;
    let doc = migrate(&rig, &more).await.unwrap();
    assert!(
        doc.counted_again.contains(&"kind_day".to_owned()),
        "{doc:?}"
    );
    assert_eq!(rows(&rig, "author_day").await, before["author_day"]);
    assert_eq!(rig.read(removed).await, ["relay_day"]);
}
