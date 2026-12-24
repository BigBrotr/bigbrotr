//! The steps that read the record itself, in slices of the rows that they start from
//! (docs/spec/statistics.md#range-slices).

use bigbrotr_jobs::stats::day;

use crate::rig::{D, ONE, Rig, T, after};
use crate::run::{apart, limited, memory, sent, slice};

/// The events of the insert day whose spread the step of `D` counts, and those of the other days beside them.
const OF_THE_DAY: u64 = 20_000;
const BESIDE: u64 = 200_000;

// Property: `arrival_spread` cuts by the rows of the days that it reads. With ten times as many sightings of other days
// at the same times, a statement that does not fit is sent again for halves of the rows of the day: no more statements
// than twice their logarithm. The rows are those of a run with no limit. Source of truth: that run, and
// `system.query_log`.
#[tokio::test]
async fn cut_by_the_day() {
    let rig = Rig::new().await;
    let write = async |first: u64, n: u64, ins: i32| {
        // The first arrivals of an insert day, on two relays; the times of the events are one hour of one day.
        let event = format!(
            "{T} - 20 * 86400 + number % 3600 AS created_at, toFixedString(unhex(hex(sipHash128(number))), 32) AS id \
             FROM numbers({first}, {n})"
        );
        rig.ch(&format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT created_at, id, arrayJoin([1, 2]) AS r, 'live', 0, \
                    toDateTime64({ins} * 86400 + 3600 + r, 3, 'UTC'), {ins}, 1 FROM (SELECT {event}) \
             SETTINGS max_insert_threads = 1, max_memory_usage = 1000000000"
        ))
        .await;
    };
    write(0, OF_THE_DAY, D - 8).await;
    write(OF_THE_DAY, BESIDE, D - 20).await;
    rig.run(D).await;
    let rows = "SELECT month, kind, kb, b, ins, n FROM arrival_spread FINAL ORDER BY ALL";
    let whole = rig.read(rows).await;
    assert_eq!(whole, [format!("202611 1 2 10 {D} {OF_THE_DAY}")]);
    assert_eq!(sent(&rig, "arrival_spread", 1).await.len(), 1);

    rig.ch("TRUNCATE TABLE arrival_spread").await;
    rig.checkpoint("arrival_spread", D - 1, "ok").await;
    let store = limited(&rig, &memory(14_000_000)).await;
    let report = day::run(rig.job_on(&store), after(D), ONE).await;
    let failed = report.unwrap().unwrap().failed;
    assert!(failed.is_empty(), "{failed:?}");
    assert_eq!(rig.read(rows).await, whole);
    let sent = sent(&rig, "arrival_spread", 4).await;
    assert_eq!(sent[1].code, 241, "the whole day does not fit");
    let most = 2 * usize::try_from(OF_THE_DAY.ilog2()).unwrap();
    assert!(sent.len() - 1 <= most, "{} statements", sent.len() - 1);
    let done = sent[1..].iter().filter(|s| s.code == 0);
    apart(&done.map(|s| slice(&s.query)).collect::<Vec<_>>());
}
