//! `relay_first`, the relays from which events first arrive live, and `restricted_served`, the events of restricted kinds
//! that a relay gave with no AUTH.

use bigbrotr_jobs::stats::day;

use crate::delays::{C, Rows, list, rig, runs_again};
use crate::rig::{A, B, D, DAY, ONE, T, after};
use crate::run::{apart, limited, memory, sent, slice};

/// Noon of the insert day `D`, in milliseconds.
const X: u64 = (T + DAY / 2) * 1_000;
const DAY_MS: u64 = DAY * 1_000;

const FIRST_STEPS: [&str; 3] = ["current", "write_relay_span", "relay_first"];
pub(crate) const FIRST: &str = "SELECT relay, month, declared, ins, arrived_first, arrived_live FROM relay_first FINAL ORDER BY ALL";

/// The definition over the record, with the relays 1 and 3 as one and without the pseudo relay 4: of each event that has a
/// live arrival on its first insert day, the relays that gave one then, the earliest of them, the lower id of two in one
/// millisecond, and whether the author's last list up to `created_at` among those stored up to that day names the relay
/// with no marker or `write`.
pub(crate) const FIRST_DIRECT: &str = "\
WITH
seen AS (SELECT created_at AS at, id, if(relay = 3, 1, relay) AS relay, ins, toUnixTimestamp64Milli(first_seen) AS ms,
                src = 0 AND method IN ('live', 'live_auth') AS live
         FROM sightings WHERE relay != 4 AND kind NOT IN one_time_kinds),
begun AS (SELECT id, min(ins) AS day FROM seen GROUP BY id),
came AS (SELECT any(at) AS at, id, relay, any(ins) AS day, min(ms) AS ms FROM seen
         WHERE live AND (id, ins) IN (SELECT id, day FROM begun) GROUP BY id, relay),
winner AS (SELECT id, argMin(relay, (ms, relay)) AS relay FROM came GROUP BY id),
held AS (SELECT e.id AS id, argMax((list.level != 'meta', list.tags), (list.created_at, bitNot(list.id))) AS last
         FROM events AS e INNER JOIN events AS list ON list.pubkey = e.pubkey
         WHERE list.kind = 10002 AND list.created_at <= e.created_at AND list.ins <= e.ins
           AND e.created_at < 18446744073709551615 GROUP BY id),
known AS (SELECT id FROM held WHERE last.1),
named AS (SELECT DISTINCT entry.id AS id, if(relays.id = 3, 1, relays.id) AS relay
          FROM (SELECT id, arrayJoin(last.2) AS tag FROM held) AS entry INNER JOIN relays ON relays.url = entry.tag[2]
          WHERE entry.tag[1] = 'r' AND entry.tag[3] IN ('', 'write'))
SELECT came.relay AS r,
       multiIf(came.at < 1577836800, toDate('1970-01-01'), came.at >= 2208988800, toDate('2040-01-01'),
               makeDate(toYear(toDateTime(came.at)), toMonth(toDateTime(came.at)), 1)) AS month,
       CAST(multiIf(came.id NOT IN known, 'unknown', (came.id, came.relay) IN named, 'yes', 'no'),
            'Enum8(\\'yes\\' = 1, \\'no\\' = 2, \\'unknown\\' = 3)') AS declared,
       came.day AS day, countIf((came.id, came.relay) IN winner), count()
FROM came GROUP BY r, month, declared, day ORDER BY ALL";

// Property: of the events that have a live arrival on the insert day of their first sighting, each relay that gave one then
// counts the event, the relay of the earliest one takes it, and at one millisecond the relay with the lower id; an
// address counts for its canonical relay, and an arrival after AUTH is live too. The author declares the relay by the
// list that held at `created_at`: not by a later list or a `read` entry, and with no list then, a list at `meta`, one
// that came on a day after the event or the last second of 64 bits it is not known. No row for an event that was seen on a day before or by a request only, and
// for a gift wrap and a group message, each signed by a one-time key. Over the relays the first arrivals are the events
// with a live arrival. The rows of a day stay as they are when the next one comes, and a second run in slices and a
// rebuild write the same rows. Source of truth: the rows by hand, and the direct query.
#[tokio::test]
async fn relay_first_live_only() {
    let rig = rig(&FIRST_STEPS, D + 1).await;
    let mut rows = Rows::default();
    let old = [(A, ""), (B, "read"), (C, "write")];
    list(&mut rows, 1, T - 10 * DAY, D, &old);
    list(&mut rows, 1, T + 100, D, &[(B, "write")]);
    list(&mut rows, 3, T - DAY, D, &[(A, "")]);
    rows.events.last_mut().unwrap().level = "meta";
    rows.event(1, 1, T + 1, D, &[(2, "live", X + 1), (1, "live", X)]);
    rows.event(
        1,
        1,
        T + 2,
        D,
        &[(2, "req", X - 5), (5, "live", X), (1, "live", X)],
    );
    let asked = rows.event(1, 1, T + 3, D, &[(1, "req", X)]);
    rows.event(2, 1, T + 4, D, &[(2, "live", X)]);
    rows.event(3, 1, T + 4, D, &[(1, "live", X)]);
    rows.event(1, 1, T + 5, D, &[(3, "live_auth", X)]);
    rows.event(1, 1_059, T + 6, D, &[(1, "live", X)]);
    rows.event(1, 445, T + 6, D, &[(1, "live", X)]);
    rows.event(1, 1, T + 100, D, &[(5, "live", X + 9), (2, "live", X)]);
    rows.event(1, 1, T - 11 * DAY, D, &[(1, "live", X)]);
    rows.event(1, 1, u64::MAX, D, &[(1, "live", X)]);
    rows.write(&rig).await;
    rig.run(D).await;
    let row = |relay: u32, month: &str, declared: &str, ins: i32, of: (u32, u32)| {
        format!("{relay} {month} {declared} {ins} {} {}", of.0, of.1)
    };
    let december = "2026-12-01";
    let mut expected = vec![
        row(1, "2026-11-01", "unknown", D, (1, 1)),
        row(1, december, "yes", D, (3, 3)),
        row(1, december, "unknown", D, (1, 1)),
        row(1, "2040-01-01", "unknown", D, (1, 1)),
        row(2, december, "yes", D, (1, 1)),
        row(2, december, "no", D, (0, 1)),
        row(2, december, "unknown", D, (1, 1)),
        row(5, december, "yes", D, (0, 1)),
        row(5, december, "no", D, (0, 1)),
    ];
    assert_eq!(rig.read(FIRST).await, expected);
    assert_eq!(rig.read(FIRST_DIRECT).await, expected);

    let mut rows = Rows::default();
    let next = X + DAY_MS;
    rows.copies(&asked, D + 1, &[(2, "live", next)]);
    let copies = [(1, "live", next + 1), (5, "live", next)];
    rows.event(1, 1, T + 7, D + 1, &copies);
    list(&mut rows, 2, T - DAY, D + 1, &[(B, "")]);
    rows.write(&rig).await;
    rig.run(D + 1).await;
    expected.insert(2, row(1, december, "yes", D + 1, (0, 1)));
    expected.insert(9, row(5, december, "yes", D + 1, (1, 1)));
    assert_eq!(rig.read(FIRST).await, expected);
    assert_eq!(rig.read(FIRST_DIRECT).await, expected);
    runs_again(&rig, "relay_first", FIRST, D + 1, 5).await;
}

// Property: a day of 30,000 authors with a list each, whose lists do not fit one statement, gives the rows of a run with no
// limit: the whole slice fails with code 241, and the statements that end well name parts that do not overlap. Source of
// truth: the run with no limit, the direct query, and `system.query_log`.
#[tokio::test]
async fn relay_first_over_the_limit_is_cut() {
    let rig = rig(&FIRST_STEPS, D).await;
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, tags, content_len, level, ins) \
         SELECT if(l, 10002, 1), SHA256(toString(number)), {T} - 40 * (number % 9000) - 9 * l, \
                SHA256(concat(toString(l), 'of', toString(number))), \
                if(l, [['r', ['{A}', '{B}', '{C}'][number % 3 + 1]]], []), 1, 'full', {D} \
         FROM numbers(30000) ARRAY JOIN [false, true] AS l"
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT created_at, id, arrayJoin(if(id < unhex('80'), [1, 5], [1])) AS relay, 'live', 0, \
                fromUnixTimestamp64Milli(toInt64({X} + cityHash64(id, relay) % 40000000)), {D}, kind FROM events"
    ))
    .await;
    rig.run(D).await;
    let whole = rig.read(FIRST).await;
    assert_eq!(rig.read(FIRST_DIRECT).await, whole);
    assert_eq!(sent(&rig, "relay_first", 1).await.len(), 1);

    // Measured: the whole slice fits at 40 MB and not at 30, and the statement takes about 14 MB whatever it reads.
    rig.checkpoint("relay_first", D - 1, "ok").await;
    let store = limited(&rig, &memory(25_000_000)).await;
    let report = day::run(rig.job_on(&store), after(D), ONE).await;
    let failed = report.unwrap().unwrap().failed;
    assert!(failed.is_empty(), "{failed:?}");
    assert_eq!(rig.read(FIRST).await, whole);
    let sent = sent(&rig, "relay_first", 4).await;
    assert_eq!(sent[1].code, 241);
    let done = sent[1..].iter().filter(|s| s.code == 0);
    let parts: Vec<_> = done.map(|s| slice(&s.query)).collect();
    assert!(parts.len() > 1);
    apart(&parts);
}

const SERVED: &str =
    "SELECT relay, month, kind, ins, events FROM restricted_served FINAL ORDER BY ALL";

// Property: a relay that gave an event of a restricted kind to this installation with no AUTH, live or on a request,
// counts it once, on the insert day on which it first did: an announcement the day before gives no event, and neither
// does one after AUTH or an import. Two addresses of a relay are one, and an event of another kind counts for nothing. A
// second run and a rebuild write the same rows, none of the insert day 0. Source of truth: the rows by hand.
#[tokio::test]
async fn restricted_served_anon_only() {
    let rig = rig(&["restricted_served"], D + 1).await;
    let mut rows = Rows::default();
    rows.event(1, 1_059, T, D, &[(1, "live", X), (3, "req", X)]);
    let announced = rows.event(1, 1_059, T + 1, D, &[(5, "neg", X), (2, "live_auth", X)]);
    rows.event(1, 1_059, T + 2, D, &[(2, "import", X), (4, "import", X)]);
    rows.event(1, 1_059, T + 3, D, &[(1, "req", X)]);
    rows.event(1, 4, T - 40 * DAY, D, &[(2, "req_auth", X), (1, "live", X)]);
    rows.event(1, 1, T + 4, D, &[(1, "live", X)]);
    rows.write(&rig).await;
    rig.run(D).await;
    let mut expected = vec![
        format!("1 2026-10-01 4 {D} 1"),
        format!("1 2026-12-01 1059 {D} 2"),
    ];
    assert_eq!(rig.read(SERVED).await, expected);

    let mut rows = Rows::default();
    let next = X + DAY_MS;
    let copies = [(5, "req", next), (1, "live", next)];
    rows.copies(&announced, D + 1, &copies);
    rows.write(&rig).await;
    rig.run(D + 1).await;
    let of_the_next = [1, 5].map(|relay| format!("{relay} 2026-12-01 1059 {} 1", D + 1));
    expected.extend(of_the_next);
    assert_eq!(rig.read(SERVED).await, expected);
    runs_again(&rig, "restricted_served", SERVED, D + 1, 3).await;
}
