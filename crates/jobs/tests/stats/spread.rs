//! `arrival_spread` (docs/spec/statistics.md#arrival-spread): the step of the insert day and its rebuild.

use bigbrotr_jobs::stats::day;
use bigbrotr_jobs::stats::rebuild::{self, Removed};

use crate::rebuild::prune_before;
use crate::rig::{D, DAY, Ev, ONE, Rig, T, after, hex32};
use crate::run::{apart, jobs, limited, memory, sent, slice};

/// The day of the first live arrival of an event that the step of `D` counts.
const FIRST: i32 = D - 8;
/// Its noon, in Unix seconds.
const NOON: u64 = T - 8 * DAY + DAY / 2;
const WEEK_MS: u64 = 7 * DAY * 1_000;

const ROWS: &str =
    "SELECT month, kind, kb, b, ins, n FROM arrival_spread FINAL ORDER BY month, kind, kb, b, ins";

/// The table from `sightings`: per event the first live arrival of this installation on each relay, 3 as its canonical
/// 1; of those within 7 days of the earliest one, how many there are and how long after it the last one came; the event
/// counts on the 8th day after it. The bucket of a spread is the length of its binary form, 0 for 0 ms.
fn direct(last: i32) -> String {
    format!(
        "WITH arrived AS (
           SELECT created_at, id, any(kind) AS kind, if(relay = 3, 1, relay) AS r, min(first_seen) AS t
           FROM sightings WHERE startsWith(toString(method), 'live') AND src = 0 AND relay != 4
           GROUP BY created_at, id, r),
         earliest AS (SELECT created_at, id, min(t) AS t0 FROM arrived GROUP BY created_at, id),
         spread AS (
           SELECT a.created_at AS created_at, a.id AS id, any(a.kind) AS kind, count() AS k,
                  max(dateDiff('millisecond', e.t0, a.t)) AS s, toUInt32(toDate(any(e.t0)) + 8) AS day
           FROM arrived AS a INNER JOIN earliest AS e ON e.created_at = a.created_at AND e.id = a.id
           WHERE a.t <= e.t0 + INTERVAL 7 DAY GROUP BY a.created_at, a.id)
         SELECT toYYYYMM(toDateTime(created_at)) AS month, kind,
                arrayMax(arrayFilter(low -> low <= k, [2, 3, 5, 10, 20, 50])) AS kb,
                if(s = 0, 0, length(trim(LEADING '0' FROM bin(s)))) AS b, day, count()
         FROM spread WHERE k >= 2 AND day <= {last} GROUP BY ALL ORDER BY month, kind, kb, b, day"
    )
}

/// An event of `kind` with one live row per `(relay, ms)`: it came on `relay` at `ms` after the noon of `FIRST`, and its
/// row was written on that day.
async fn live(rig: &Rig, kind: u16, n: u64, at: u64, arrivals: &[(u32, u64)]) {
    let ev = Ev::new(kind, &hex32(1, 1), at, &hex32(0x50, n), FIRST).unseen();
    rig.write(&[ev]).await;
    let rows: Vec<String> = arrivals
        .iter()
        .map(|(relay, ms)| {
            let seen = NOON * 1_000 + ms;
            row(kind, n, at, *relay, "live", 0, seen, seen / 1_000 / DAY)
        })
        .collect();
    sightings(rig, &rows).await;
}

#[expect(clippy::too_many_arguments, reason = "one value per column of the row")]
fn row(
    kind: u16,
    n: u64,
    at: u64,
    relay: u32,
    method: &str,
    src: u16,
    ms: u64,
    ins: u64,
) -> String {
    let id = hex32(0x50, n);
    format!(
        "({at}, unhex('{id}'), {relay}, '{method}', {src}, fromUnixTimestamp64Milli({ms}, 'UTC'), {ins}, {kind})"
    )
}

async fn sightings(rig: &Rig, rows: &[String]) {
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES {}",
        rows.join(", ")
    ))
    .await;
}

/// `k` relays, the last one `ms` after the first.
fn on(k: u32, ms: u64) -> Vec<(u32, u64)> {
    (0..k)
        .map(|r| (10 + r, if r + 1 == k { ms } else { 0 }))
        .collect()
}

// Property: an event counts once, on the 8th day after its first live arrival here, in the band of the relays with a
// live arrival within 7 days of it and in the bucket of the time from the first to the last. Events on 2, 4, 9, 10, 20
// and 50 relays are in the bands 2, 3, 5, 10, 20 and 50, a spread under 1 ms is in the bucket 0, and the bucket bounds
// are closed below; one with a live arrival on one relay is in no row, whatever else it has: a second address of that
// relay, a `req`, a live row of an import or a pseudo relay. An arrival at 7 days counts, one a millisecond later not,
// and a row written after midnight does. An event that came first a day before is on the step before, one that came a
// day later is in no row yet. A step that runs twice changes nothing, and a rebuild gives the same rows. Source of
// truth: the rows written here, and the direct query over `sightings`.
#[tokio::test]
async fn arrival_spread_equals_direct() {
    let rig = Rig::new().await;
    rig.checkpoint("arrival_spread", D - 2, "ok").await;
    let november = T - 20 * DAY;
    for (n, k) in (1..).zip([2, 4, 9, 10, 20, 50]) {
        live(&rig, 1, n, november, &on(k, 0)).await;
    }
    for (n, ms) in (11..).zip([1, 1_023, 1_024, WEEK_MS]) {
        live(&rig, 7, n, NOON, &on(2, ms)).await;
    }
    // The third arrival is a millisecond too late, so the spread is that of the two others.
    live(&rig, 7, 15, NOON, &[(10, 0), (11, 1), (12, WEEK_MS + 1)]).await;
    // A relay and its other address: the earlier of the two counts, and the relay once.
    live(&rig, 6, 21, NOON, &[(3, 0), (1, 500), (2, 700)]).await;
    live(&rig, 6, 22, NOON, &[(3, 0), (1, 500)]).await;
    live(&rig, 6, 23, NOON, &[(1, 0), (2, WEEK_MS + 1)]).await;
    live(&rig, 6, 24, NOON, &[(1, 0)]).await;
    let [noon, first] = [NOON * 1_000, u64::try_from(FIRST).unwrap()];
    let midnight = (first + 1) * DAY * 1_000;
    sightings(
        &rig,
        &[
            row(6, 24, NOON, 2, "req", 0, noon + 5, first),
            row(6, 24, NOON, 5, "neg", 0, noon + 5, first),
            row(6, 24, NOON, 6, "live", 9, noon + 5, first),
            row(6, 24, NOON, 4, "import", 9, noon + 5, first),
            // Two rows of the last second of the day, written after midnight; one relay asks for a login.
            row(16, 31, NOON, 1, "live", 0, midnight - 2, first + 1),
            row(16, 31, NOON, 2, "live_auth", 0, midnight - 1, first + 1),
            row(16, 32, NOON, 1, "live", 0, noon - DAY * 1_000, first - 1),
            row(16, 32, NOON, 2, "live", 0, noon, first),
            row(16, 33, NOON, 1, "live", 0, midnight, first + 1),
            row(16, 33, NOON, 2, "live", 0, midnight + 1, first + 1),
        ],
    )
    .await;
    rig.run(D).await;

    let (nov, dec) = (202_611, 202_612);
    let line = |month: u32, kind: u16, kb: u8, b: u8, ins: i32, n: u8| {
        format!("{month} {kind} {kb} {b} {ins} {n}")
    };
    let mut expected: Vec<String> = [2, 3, 5, 10, 20, 50]
        .map(|kb| line(nov, 1, kb, 0, D, 1))
        .to_vec();
    expected.extend([
        line(dec, 6, 2, 10, D, 1),
        line(dec, 7, 2, 1, D, 2),
        line(dec, 7, 2, 10, D, 1),
        line(dec, 7, 2, 11, D, 1),
        line(dec, 7, 2, 30, D, 1),
        line(dec, 16, 2, 1, D, 1),
        line(dec, 16, 2, 27, D - 1, 1),
    ]);
    assert_eq!(rig.read(ROWS).await, expected);
    assert_eq!(rig.read(&direct(D)).await, expected);

    rig.checkpoint("arrival_spread", D - 1, "ok").await;
    rig.run(D).await;
    assert_eq!(rig.read(ROWS).await, expected);

    let rebuild = async || {
        let report = rebuild::run(rig.job(), &["arrival_spread"], Removed::Keep, after(D), ONE);
        let report = report.await.unwrap().unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
    };
    rig.ch("TRUNCATE TABLE arrival_spread").await;
    rebuild().await;
    assert_eq!(rig.read(ROWS).await, expected);

    // November goes, and an event of it comes again: its rows stay, and it counts no second time.
    prune_before(&rig, "2026-12").await;
    live(&rig, 1, 1, november, &on(2, 3)).await;
    rebuild().await;
    assert_eq!(rig.read(ROWS).await, expected);
    rig.checkpoint("arrival_spread", D - 1, "ok").await;
    rig.run(D).await;
    assert_eq!(rig.read(ROWS).await, expected);
}

// Property: a second of 60,000 events, which does not fit one statement, gives the two tables that read the record itself
// the rows of a run with no limit: the statement of the month fails with code 241, and those that end well name parts of
// the ids that do not overlap. A horizon and an audit, which no id cuts, count once. Source of truth: the run with no
// limit, the numbers written here, the direct query, and `system.query_log`.
#[tokio::test]
async fn a_second_over_the_limit_is_cut() {
    let rig = Rig::new().await;
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, content_len, level, ins) \
         SELECT 1, unhex('{}'), {NOON}, toFixedString(unhex(hex(sipHash128(number))), 32), 1, 'full', {FIRST} \
         FROM numbers(60000)",
        hex32(1, 1)
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT created_at, id, arrayJoin([1, 2]) AS relay, 'live', 0, \
                fromUnixTimestamp64Milli(toInt64({NOON} * 1000 + cityHash64(id, relay) % 36000000)), {FIRST}, 1 \
         FROM events"
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO transitions (created_at, id, relay, at, state, session) \
         SELECT created_at, id, 2, toDateTime64({T} + 60, 3, 'UTC'), if(id < unhex('40'), 'back', 'gone'), 1 FROM events"
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO retention (relay, at, session, access, t_from, t_min, n) VALUES \
         (2, toDateTime64({T} + 60, 3, 'UTC'), 1, 'anon', {NOON}, {T}, 5)"
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, t_from, t_to, started, ended, status, compared) VALUES \
         (1, 2, 'anon', 'neg', {NOON}, {T}, {T}, {T} + 60, 'ok', 60000)"
    ))
    .await;
    rig.run(D).await;
    let removals =
        "SELECT relay, retention, unexplained, back, audited FROM relay_removal_month FINAL";
    // Each with a limit between the memory of its whole second, 13.8 MB and 111 MB here, and that of its halves.
    let tables = [
        ("arrival_spread", ROWS, 11_500_000),
        ("relay_removal_month", removals, 70_000_000),
    ];
    let mut whole = Vec::new();
    for (table, rows, _) in tables {
        assert_eq!(sent(&rig, table, 1).await.len(), 1);
        whole.push(rig.read(rows).await);
        rig.ch(&format!("TRUNCATE TABLE {table}")).await;
    }
    assert_eq!(whole[0], rig.read(&direct(D)).await);
    let back = rig
        .read("SELECT countIf(id < unhex('40')) FROM events")
        .await;
    let back: u32 = back[0].parse().unwrap();
    assert_eq!(whole[1], [format!("2 5 {} {back} 60000", 60_000 - back)]);

    let store = limited(&rig, &memory(tables[0].2)).await;
    for ((table, rows, limit), whole) in tables.into_iter().zip(whole) {
        let settings = memory(limit);
        rig.ch(&format!(
            "ALTER SETTINGS PROFILE {} MODIFY SETTINGS {settings}",
            jobs(&rig)
        ))
        .await;
        let job = rig.job_on(&store);
        if table == "arrival_spread" {
            // The step of a day holds the ids of its events; a rebuild streams them, and fits whatever the second has.
            rig.checkpoint(table, D - 1, "ok").await;
            let report = Box::pin(day::run(job, after(D), ONE)).await;
            let failed = report.unwrap().unwrap().failed;
            assert!(failed.is_empty(), "{failed:?}");
        } else {
            let report = rebuild::run(job, &[table], Removed::Keep, after(D), ONE).await;
            let failed = report.unwrap().unwrap().failed;
            assert!(failed.is_empty(), "{failed:?}");
        }
        assert_eq!(rig.read(rows).await, whole, "{table}");
        let sent = sent(&rig, table, 4).await;
        assert_eq!(sent[1].code, 241, "{table}");
        let done = sent[1..].iter().filter(|s| s.code == 0);
        let parts: Vec<_> = done.map(|s| slice(&s.query)).collect();
        assert!(parts.len() > 1, "{table}");
        apart(&parts);
    }
}
