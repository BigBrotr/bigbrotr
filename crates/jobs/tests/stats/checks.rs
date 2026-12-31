//! The two invariants of a closed insert day, which the day pass counts (docs/spec/statistics.md#day-faults).

use bigbrotr_jobs::stats::day;
use bigbrotr_jobs::stats::run::Limits;

use crate::rig::{D, DAY, Ev, ONE, Rig, T, after, hex32};

/// The rows of `invariant_day`: the insert day, the events with no sighting, the sightings with no event.
async fn stored(rig: &Rig) -> Vec<(i32, i64, i64)> {
    let sql = "SELECT ins, max(value) FILTER (WHERE name = 'events_without_sighting'), \
                      max(value) FILTER (WHERE name = 'sightings_without_event') \
               FROM invariant_day GROUP BY ins ORDER BY ins";
    let rows = rig.db.postgres().query(sql, &[]).await.unwrap();
    rows.iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

/// A sighting on the insert day `ins` of an event `n` of `T` that has no body.
async fn lone_sighting(rig: &Rig, n: u64, ins: i32) {
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES \
         ({T}, unhex('{}'), 1, 'live', 0, toDateTime64({T}, 3, 'UTC'), {ins}, 1)",
        hex32(0xee, n)
    ))
    .await;
}

// Property: the pass that fills the tables stores both checks of each of its days, and names each fault on its day: a
// sighting with no body, and a body with no sighting. No fault is an event that only an import holds, a body on a day
// with provenance `off`, one that `prune_kept` names, one of a month that `prune --provenance` took, one whose sighting
// came a day before or a day after it, and a second row of a body of an earlier day. While a prune runs no check is
// stored, and the tables go on; after it a pass counts the days that wait, with no step. Source of truth: the events
// written here and docs/spec/data.md#write-chain.
#[tokio::test]
async fn found_by_the_pass() {
    let rig = Rig::new().await;
    rig.ch(&format!(
        "INSERT INTO config_log (at, config_hash, provenance, levels) VALUES \
         (fromUnixTimestamp64Milli(0), '', 'all', '{{}}'), \
         (toDateTime64({0}, 3, 'UTC'), '', 'off', '{{}}'), (toDateTime64({1}, 3, 'UTC'), '', 'all', '{{}}')",
        T + DAY,
        T + 2 * DAY
    ))
    .await;
    let august = T - 120 * DAY;
    rig.ch("INSERT INTO prune_log VALUES (7, now64(3), 'provenance', '[202608]', ['sightings'], 'done', 0, 0, now64(3))")
        .await;
    let ev = |n: u64, at: u64, ins: i32| Ev::new(1, &hex32(1, n), at, &hex32(2, n), ins);
    rig.write(&[
        ev(1, T, D),
        ev(2, T, D).unseen(),
        ev(3, T, D).unseen().seen(4, "import", T, D),
        ev(4, T, D).unseen(),
        ev(5, august, D).unseen(),
        ev(6, T, D).unseen().seen(1, "live", T, D + 1),
        ev(7, T, D + 1).unseen().seen(1, "live", T, D),
        ev(8, T, D + 1).unseen(),
        ev(9, T, D + 2).unseen(),
        ev(10, T, D + 2).unseen(),
        // A richer row of a body that came with its sighting on `D`.
        ev(1, T, D + 2).unseen(),
    ])
    .await;
    lone_sighting(&rig, 1, D).await;
    lone_sighting(&rig, 2, D + 1).await;
    // It is a fault of its first day alone.
    lone_sighting(&rig, 2, D + 2).await;
    rig.ch(&format!(
        "INSERT INTO prune_kept (ins, created_at, id) VALUES ({D}, {T}, unhex('{}'))",
        hex32(2, 4)
    ))
    .await;
    rig.run(D + 2).await;
    assert_eq!(
        stored(&rig).await,
        [(D, 1, 1), (D + 1, 0, 1), (D + 2, 2, 0)]
    );

    rig.ch("INSERT INTO prune_log VALUES (8, now64(3), 'months', '[202607]', ['events', 'sightings'], 'running', 0, 0, now64(3))")
        .await;
    rig.write(&[ev(11, T, D + 3).unseen()]).await;
    let report = rig.run(D + 3).await;
    assert!(!report.days[0].steps.is_empty());
    assert_eq!(stored(&rig).await.len(), 3, "a prune runs");
    rig.ch("INSERT INTO prune_log VALUES (8, now64(3), 'months', '[202607]', ['events', 'sightings'], 'done', 0, 0, now64(3) + 1)")
        .await;
    let report = rig.run(D + 3).await;
    assert_eq!(report.days.len(), 1);
    assert!(report.days[0].steps.is_empty() && report.days[0].pass.is_some());
    assert_eq!(stored(&rig).await[3..], [(D + 3, 1, 0)]);
}

// Property: a folder brings its sightings after its last event, so no check of a day from the start of its import on is
// stored while the import has not ended, stopped or not, and the tables go on; then these days are checked, with what came
// since. Failing input: an event of the import whose sighting comes a day later. Source of truth: the events written here,
// the job row of the import, and docs/spec/data.md#write-chain.
#[tokio::test]
async fn a_folder_that_did_not_end_holds_the_checks() {
    let rig = Rig::new().await;
    let of_import = Ev::new(1, &hex32(1, 2), T, &hex32(0xee, 2), D + 1).unseen();
    rig.write(&[Ev::new(1, &hex32(1, 1), T, &hex32(2, 1), D), of_import])
        .await;
    let pg = rig.db.postgres();
    let import = format!(
        "INSERT INTO job (name, state, started, checkpoint) \
         VALUES ('import:1', 'running', to_timestamp({}), '{{\"source\": {{\"name\": \"export:other\"}}}}')",
        T + DAY + DAY / 2
    );
    pg.batch_execute(&import).await.unwrap();
    let report = rig.run(D + 2).await;
    assert_eq!(report.closed, Some(D + 2));
    assert_eq!(stored(&rig).await, [(D, 0, 0)]);

    lone_sighting(&rig, 2, D + 2).await;
    let end = "UPDATE job SET state = 'done', ended = now() WHERE name = 'import:1'";
    pg.batch_execute(end).await.unwrap();
    rig.run(D + 2).await;
    assert_eq!(
        stored(&rig).await,
        [(D, 0, 0), (D + 1, 0, 0), (D + 2, 0, 0)]
    );
}

// Property: provenance `off` with no end, as an installation has it that writes none, stops no pass: its bodies are no
// fault, and one of the day before is. Source of truth: the events written here and docs/spec/data.md#write-chain.
#[tokio::test]
async fn provenance_off_from_now_on() {
    let rig = Rig::new().await;
    rig.ch(&format!(
        "INSERT INTO config_log (at, config_hash, provenance, levels) VALUES \
         (fromUnixTimestamp64Milli(0), '', 'all', '{{}}'), (toDateTime64({0}, 3, 'UTC'), '', 'off', '{{}}')",
        T + DAY
    ))
    .await;
    let ev = |n: u64, ins: i32| Ev::new(1, &hex32(1, n), T, &hex32(2, n), ins).unseen();
    rig.write(&[ev(1, D), ev(2, D + 1), ev(3, D + 2)]).await;
    let report = rig.run(D + 2).await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(
        stored(&rig).await,
        [(D, 1, 0), (D + 1, 0, 0), (D + 2, 0, 0)]
    );
}

// Property: the pass takes a closed day of the record that no `batch` row names, before the first one, as any other: its
// checks are stored, its fault counts and its events are in the tables. The first epoch of a collect leaves such a day
// when it is cut after its bodies. Source of truth: the events and the one `batch` row written here.
#[tokio::test]
async fn a_day_before_the_first_batch_row() {
    let rig = Rig::new().await;
    let ev = |n: u64, ins: i32| Ev::new(1, &hex32(1, n), T, &hex32(2, n), ins);
    rig.write(&[ev(1, D).unseen(), ev(2, D), ev(3, D + 1)])
        .await;
    rig.epoch(D + 1, 2).await;
    rig.run(D + 1).await;
    assert_eq!(stored(&rig).await, [(D, 1, 0), (D + 1, 0, 0)]);
    assert_eq!(rig.read("SELECT sum(n) FROM kind_day").await, ["3"]);
}

// Property: a prune that begins and ends while a pass goes on gives no fault: the pass has the body that it took, in its
// copy, and the count is left to the next run. Source of truth: the record after the prune, which breaks no invariant.
#[tokio::test]
async fn a_prune_inside_the_pass_is_no_fault() {
    let rig = Rig::new().await;
    let ev = |n: u64| Ev::new(1, &hex32(1, n), T + n, &hex32(2, n), D);
    rig.write(&(1..=20).map(ev).collect::<Vec<_>>()).await;
    let row = |state: &str| {
        format!(
            "INSERT INTO prune_log SELECT 7, now64(3), 'author', '\"{}\"', ['sightings', 'events'], '{state}', 0, 0, \
             now64(3) + if('{state}' = 'done', 1, 0)",
            hex32(1, 5)
        )
    };
    let prune = async {
        while rig.read("SELECT count() FROM day_bodies").await != ["20"] {
            tokio::task::yield_now().await;
        }
        rig.ch(&row("running")).await;
        for table in ["sightings", "events"] {
            let gone = format!("DELETE FROM {table} WHERE id = unhex('{}')", hex32(2, 5));
            rig.ch(&gone).await;
        }
        rig.ch(&row("done")).await;
    };
    // A slice for each event, so the prune ends before the pass.
    let slices = Limits {
        pass: ONE,
        ..Limits::from(1)
    };
    let pass = rig.beside_collect(Box::pin(day::run(rig.job(), after(D), slices)));
    let (report, ()) = tokio::join!(pass, prune);
    assert!(report.unwrap().unwrap().failed.is_empty());
    rig.run(D).await;
    assert_eq!(stored(&rig).await, [(D, 0, 0)]);
}
