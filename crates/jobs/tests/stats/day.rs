//! The day pass (docs/spec/statistics.md#day-job): what it reads, and that its tables follow the record whatever the
//! days and the slices of a pass.

use std::collections::BTreeMap;

use bigbrotr_jobs::stats::day;
use bigbrotr_jobs::stats::run::Limits;

use crate::day_job::checked;
use crate::rebuild::rows;
use crate::rig::{D, DAY, Ev, ONE, Rig, T, TABLES, after, hex32};

/// Events of the insert day `day` for the tables of a day: notes and lists of three authors on two relays, one of a
/// month before, one that an import holds, and one more relay for the note of the day before.
fn a_day(day: i32) -> Vec<Ev> {
    let at = u64::try_from(day).unwrap() * DAY;
    let id = |n: u64| hex32(0x10, at + n);
    let author = |n: u8| hex32(n * 80, 1);
    let list =
        |kind: u16, n: u8, m: u64| Ev::new(kind, &author(n), at + m, &id(m), day).arrives(at + m);
    let before = Ev::new(
        1,
        &author(1),
        at - DAY + 1,
        &hex32(0x10, at - DAY + 1),
        day - 1,
    );
    vec![
        list(1, 1, 1),
        list(1, 2, 2).seen(2, "req", at + 9, day),
        list(0, 3, 3),
        list(3, 1, 4)
            .tag(&["p", &author(2)])
            .tag(&["p", &author(3)]),
        list(3, 2, 5).tag(&["p", &author(1)]),
        list(10_000, 3, 6).tag(&["p", &author(1)]),
        list(10_002, 1, 7).tag(&["r", crate::rig::A]),
        list(7, 3, 8).tag(&["p", &author(1)]),
        list(5, 2, 9).tag(&["e", &id(2)]),
        Ev::new(1, &author(3), at - 40 * DAY, &id(10), day).arrives(at + 10),
        list(1, 1, 11).unseen().seen(4, "import", at, day),
        list(1_059, 2, 12),
        before.unseen().seen(2, "live", at + 20, day),
    ]
}

/// The rows of every table of the job.
async fn tables(rig: &Rig) -> BTreeMap<&'static str, Vec<String>> {
    let mut tables = BTreeMap::new();
    for table in TABLES {
        tables.insert(table, rows(rig, table).await);
    }
    tables
}

// Property: the engine merges no working table of the day that has few parts, so nothing of a pass is written twice while
// the job waits for live. Source of truth: the answer of the engine to `OPTIMIZE`, which merges what its selector gives
// or says that it gives nothing, and the names of docs/spec/statistics.md#day-job.
#[tokio::test]
async fn few_parts_are_not_merged() {
    let rig = Rig::new().await;
    let one = "max_block_size = 1, min_insert_block_size_rows = 1, min_insert_block_size_bytes = 1";
    for (table, column) in [
        ("day_bodies", "created_at"),
        ("day_known", "created_at"),
        ("day_pairs", "created_at"),
        ("day_events", "created_at"),
        ("day_new", "created_at"),
        ("day_tags", "value"),
        ("day_faults", "created_at"),
    ] {
        let rows = format!("SELECT number FROM numbers(12) SETTINGS {one}");
        rig.ch(&format!("INSERT INTO {table} ({column}) {rows}"))
            .await;
        let merge = format!("OPTIMIZE TABLE {table} SETTINGS optimize_throw_if_noop = 1");
        let said = rig.db.clickhouse().query(&merge).execute().await;
        let said = said.expect_err(table).to_string();
        assert!(said.contains("CANNOT_ASSIGN_OPTIMIZE"), "{table}: {said}");
    }
}

// Property: a pass over three days that wait gives every table the rows of three passes over one day, also when a step
// of it stops: its table stays behind, the others go on, and the next pass takes the three days for it. No list and no
// deletion changes here what a relay owes for an event of a day before, which a pass reads as of its last day. Source
// of truth: the tables of one day at a time.
#[tokio::test]
async fn several_at_once() {
    let written = async || {
        let rig = Rig::new().await;
        for day in D..=D + 2 {
            rig.write(&a_day(day)).await;
            rig.epoch(day, 25).await;
        }
        rig
    };
    let (one, all, stopped) = tokio::join!(written(), written(), written());
    let one_day = Limits {
        pass: 1,
        ..ONE.into()
    };
    let passes = one.run_k(D + 2, one_day).await;
    let days: Vec<_> = passes.days.iter().map(|done| done.days).collect();
    let whole = (D + 2, D + 2);
    // The body of the note that a relay gives on `D` came a day before: a pass counts the checks of that day alone.
    let before = (D - 1, D - 1);
    assert_eq!(days, [before, (D, D), (D + 1, D + 1), whole, whole]);
    let expected = tables(&one).await;

    let passes = all.run(D + 2).await;
    let days: Vec<_> = passes.days.iter().map(|done| done.days).collect();
    assert_eq!(days, [before, (D, D + 2), whole]);
    assert_eq!(tables(&all).await, expected);

    let held = "ALTER TABLE relay_day ADD CONSTRAINT held CHECK relay > 9";
    stopped.ch(held).await;
    let report = stopped.run_k(D + 2, ONE).await;
    let failed: Vec<_> = report.failed.iter().map(|f| (f.table, f.day)).collect();
    assert_eq!(failed, [("relay_day", D)]);
    stopped
        .ch("ALTER TABLE relay_day DROP CONSTRAINT held")
        .await;
    let report = stopped.run(D + 2).await;
    assert_eq!(report.days.len(), 1);
    assert_eq!(
        report.days[0].steps.iter().map(|s| s.0).collect::<Vec<_>>(),
        ["relay_day"]
    );
    assert_eq!(tables(&stopped).await, expected);
}

/// Each table of new events or pairs of the insert days `D` and `D + 1`, and the same counts from the record.
const DIRECT: [(&str, &str); 4] = [
    (
        "SELECT day, kind, ins, n, bytes FROM kind_day FINAL ORDER BY ALL",
        "SELECT toDate(toDateTime(created_at)) AS day, kind, i, count(), sum(size)
         FROM (SELECT created_at, id, any(kind) AS kind, any(content_len) AS size, min(ins) AS i FROM events GROUP BY ALL)
         WHERE i >= {D} GROUP BY ALL ORDER BY ALL",
    ),
    (
        "SELECT lower(hex(pubkey)), kind, sum(n), min(first_ca), max(last_ca), min(first_ins) FROM author_kind
         GROUP BY ALL ORDER BY ALL",
        "SELECT lower(hex(pubkey)), kind, count(), min(created_at), max(created_at), min(i)
         FROM (SELECT created_at, id, any(kind) AS kind, any(pubkey) AS pubkey, min(ins) AS i FROM events GROUP BY ALL)
         WHERE i >= {D} GROUP BY ALL ORDER BY ALL",
    ),
    (
        "SELECT relay, day, ins, n FROM relay_day FINAL ORDER BY ALL",
        "SELECT r, toDate(toDateTime(created_at)) AS day, i, count()
         FROM (SELECT created_at, id, if(relay = 3, 1, relay) AS r, min(ins) AS i FROM sightings WHERE relay != 4 GROUP BY ALL)
         WHERE i >= {D} GROUP BY ALL ORDER BY ALL",
    ),
    (
        "SELECT lower(hex(pk8)), relay, ins, n FROM author_relay FINAL ORDER BY ALL",
        "SELECT lower(hex(substring(e.pubkey, 1, 8))), p.r, p.i, count()
         FROM (SELECT created_at, id, if(relay = 3, 1, relay) AS r, min(ins) AS i FROM sightings WHERE relay != 4 GROUP BY ALL) AS p
         INNER JOIN (SELECT DISTINCT id, pubkey, kind FROM events) AS e ON e.id = p.id
         WHERE p.i >= {D} AND e.kind NOT IN (445, 1059) GROUP BY ALL ORDER BY ALL",
    ),
];

// Property: the tables made from the one copy of the bodies equal a direct count over the record, whatever the slices:
// with a body in two rows of one day, a second row of a body of the day before, an event of a month before, one that
// only an import holds, a pair whose body came a day before, and a kind that a prune took out. Source of truth: the
// direct queries, which group the record and name no working table.
#[tokio::test]
async fn copy_equals_slices() {
    let rig = Rig::new().await;
    let twice = Ev::new(1, &hex32(9, 1), T + 5, &hex32(0x77, 1), D).content(7);
    let taken = Ev::new(42, &hex32(9, 1), T + 6, &hex32(0x77, 2), D);
    rig.write(&[taken]).await;
    for table in ["events", "sightings"] {
        rig.ch(&format!("DELETE FROM {table} WHERE kind = 42"))
            .await;
    }
    // The two rows of a body stay apart until the job reads them.
    rig.ch("SYSTEM STOP MERGES events").await;
    rig.write(&a_day(D)).await;
    rig.write(&[twice.clone().level("lean")]).await;
    rig.write(&[twice.unseen()]).await;
    let again = a_day(D).swap_remove(1).unseen();
    rig.write(
        &[
            a_day(D + 1),
            vec![Ev {
                ins: D + 1,
                ..again
            }],
        ]
        .concat(),
    )
    .await;
    let mut of_k = Vec::new();
    for k in [2, ONE] {
        if !of_k.is_empty() {
            for table in TABLES {
                rig.ch(&format!("TRUNCATE TABLE {table}")).await;
                rig.checkpoint(table, D - 1, "ok").await;
            }
        }
        let report = rig.run_k(D + 1, k).await;
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        for (table, direct) in DIRECT {
            let direct = direct.replace("{D}", &D.to_string());
            assert_eq!(
                rig.read(table).await,
                rig.read(&direct).await,
                "K {k}: {table}"
            );
        }
        of_k.push(tables(&rig).await);
    }
    assert_eq!(of_k[0], of_k[1]);
}

/// Writes a month of `of_month` events on three relays each that came on the insert day `D - 1`, and `of_day` that came
/// on `D`, 9 of 10 of them dated on that day, then runs the job for `D` with slices of `k` rows and returns the rows
/// that it read.
async fn rows_read(of_month: u64, of_day: u64, k: u64) -> u64 {
    let rig = Rig::new().await;
    let write = async |first: u64, n: u64, at: String, ins: i32| {
        let event = format!(
            "SELECT number, {at} AS created_at, toFixedString(unhex(hex(sipHash128(number))), 32) AS id, \
                    [1, 7, 3, 10002, 30023][number % 5 + 1] AS kind FROM numbers({first}, {n})"
        );
        let bounds =
            "SETTINGS max_insert_threads = 1, max_threads = 2, max_memory_usage = 1000000000";
        rig.ch(&format!(
            "INSERT INTO events (kind, pubkey, created_at, id, tags, content_len, level, ins) \
             SELECT kind, toFixedString(unhex(hex(sipHash128(intDiv(number, 40)))), 32), created_at, id, \
                    [['p', lower(hex(id))], ['e', lower(hex(id))]], 100, 'full', {ins} FROM ({event}) {bounds}"
        ))
        .await;
        rig.ch(&format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT created_at, id, arrayJoin([1, 2, 5]), 'live', 0, toDateTime64({ins} * 86400 + 60, 3, 'UTC'), {ins}, kind \
             FROM ({event}) {bounds}"
        ))
        .await;
    };
    // The month up to the day.
    let old = format!("{T} - 8 * 86400 + intDiv(number * 8 * 86400, {of_month})");
    write(0, of_month, old, D - 1).await;
    let new =
        format!("if(number % 10 = 0, {T} - 7 * 86400 + number % 500000, {T} + number % 86400)");
    write(of_month, of_day, new, D).await;
    // The days before are done and checked, so the run takes the day `D` alone.
    checked(&rig, D - 1..=D - 1).await;
    let report = day::run(rig.job(), after(D), k).await.unwrap().unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let days: Vec<_> = report.days.iter().map(|done| done.days).collect();
    assert_eq!(days, [(D, D), (D, D)], "the pass, and the whole tables");
    let read: Vec<u64> = rig
        .db
        .query_log(
            "SELECT sum(read_rows) FROM system.query_log \
             WHERE type = 'QueryFinish' AND current_database = ? AND startsWith(query_id, 'bulk:')",
            1,
        )
        .await;
    read[0]
}

// Property: a day costs what it brought: with the same new events and the same K, the job reads at most twice the rows
// when the month holds ten times the events. A pass that asked the month once per slice would read it once more for
// each one. Source of truth: `system.query_log`.
#[tokio::test]
async fn cost_follows_the_day() {
    let (small, large) = tokio::join!(
        rows_read(50_000, 50_000, 20_000),
        rows_read(500_000, 50_000, 20_000)
    );
    assert!(large <= 2 * small, "{small} {large}");
}
