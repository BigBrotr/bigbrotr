//! The tables of the relays and of the kinds: `kind_day`, `relay_day`, `relay_kind_month`, `relay_span`.

use bigbrotr_store::ops::prune::{self, History, Month};

use crate::authors::three_days;
use crate::rig::{D, DAY, Ev, Rig, T, hex32};

const KIND_DAY: &str =
    "SELECT day, kind, ins, n, bytes, readded FROM kind_day FINAL ORDER BY day, kind, ins";
const KIND_DAY_DIRECT: &str = "\
SELECT toDate(toDateTime(least(created_at, 4294967295))) AS day, kind, ins, count(), sum(content_len), 0
FROM events FINAL GROUP BY day, kind, ins ORDER BY day, kind, ins";

const RELAY_DAY: &str =
    "SELECT relay, day, ins, n, readded FROM relay_day FINAL ORDER BY relay, day, ins";
/// Relay 3 is an alias of 1, and 4 a pseudo relay.
const RELAY_DAY_DIRECT: &str = "\
SELECT r, toDate(toDateTime(least(created_at, 4294967295))) AS day, mi, count(), 0
FROM (SELECT created_at, id, if(relay = 3, 1, relay) AS r, min(ins) AS mi
      FROM sightings WHERE relay != 4 GROUP BY created_at, id, r)
GROUP BY r, day, mi ORDER BY r, day, mi";

const RELAY_KIND_MONTH: &str = "SELECT relay, month, kind, ins, n FROM relay_kind_month FINAL ORDER BY relay, month, kind, ins";
const RELAY_KIND_MONTH_DIRECT: &str = "\
SELECT p.r, toYYYYMM(toDateTime(least(p.created_at, 4294967295))) AS month, e.kind, p.mi, count()
FROM (SELECT created_at, id, if(relay = 3, 1, relay) AS r, min(ins) AS mi
      FROM sightings WHERE relay != 4 GROUP BY created_at, id, r) AS p
INNER JOIN (SELECT DISTINCT kind, created_at, id FROM events) AS e ON e.created_at = p.created_at AND e.id = p.id
GROUP BY p.r, month, e.kind, p.mi ORDER BY p.r, month, e.kind, p.mi";

const RELAY_SPAN: &str = "\
SELECT relay, min(first_ca), max(last_ca), min(first_seen), max(last_seen) FROM relay_span GROUP BY relay ORDER BY relay";
/// The local time of a pair is its earliest local sighting of the first insert day that has one.
const RELAY_SPAN_DIRECT: &str = "\
SELECT p.r, min(p.created_at), max(p.created_at), min(l.fs), max(l.fs)
FROM (SELECT DISTINCT created_at, id, if(relay = 3, 1, relay) AS r FROM sightings WHERE relay != 4) AS p
LEFT JOIN (SELECT created_at, id, if(relay = 3, 1, relay) AS r, toNullable(first_seen) AS fs
           FROM sightings WHERE src = 0 AND relay != 4
           ORDER BY ins, first_seen LIMIT 1 BY created_at, id, r) AS l
  ON l.created_at = p.created_at AND l.id = p.id AND l.r = p.r
GROUP BY p.r ORDER BY p.r SETTINGS join_use_nulls = 1";

// Property: after the job over three insert days `kind_day` holds the new events and their content bytes per day, kind
// and insert day, from before 2020 to the last second that a relay can send, each event once though a later day brings a
// copy of it. Source of truth: the direct query over `events`.
#[tokio::test]
async fn kind_day_equals_direct() {
    let rig = Rig::new().await;
    rig.write(&three_days()).await;
    let direct = rig.read(KIND_DAY_DIRECT).await;
    assert!(direct.len() > 20, "{direct:?}");
    rig.run(D + 2).await;
    assert_eq!(rig.read(KIND_DAY).await, direct);
}

// Property: after the same three days `relay_day` and `relay_kind_month` hold each new pair of an event and a canonical
// relay on its first insert day: a pair that an alias brings counts for its relay, once, a later sighting of a known
// pair for nothing, and the pseudo relay of an import is in no row; `relay_span` holds the first and the last times of
// each relay. Source of truth: the direct queries over `sightings` and `events`.
#[tokio::test]
async fn relay_day_equals_direct() {
    let rig = Rig::new().await;
    rig.write(&three_days()).await;
    let (days, months) = (
        rig.read(RELAY_DAY_DIRECT).await,
        rig.read(RELAY_KIND_MONTH_DIRECT).await,
    );
    assert!(days.len() > 20 && months.len() > 20, "{days:?} {months:?}");
    let spans = rig.read(RELAY_SPAN_DIRECT).await;
    rig.run(D + 2).await;
    assert_eq!(rig.read(RELAY_DAY).await, days);
    assert_eq!(rig.read(RELAY_KIND_MONTH).await, months);
    assert_eq!(rig.read(RELAY_SPAN).await, spans);
    let relays = "SELECT groupUniqArray(relay) AS r, arraySort(r) FROM relay_day";
    let relays = rig.read(relays).await;
    assert!(relays[0].ends_with(" [1,2]"), "{relays:?}");
}

// Property: a relay seen only through an import has its `created_at` range and no local time; a local sighting of the
// same pair on a later day sets both times, though the pair is not new; an earlier time that an import brings after it
// moves none of them. Source of truth: the rows written here.
#[tokio::test]
async fn relay_span_local_times() {
    let rig = Rig::new().await;
    let e = |n: u64| Ev::new(1, &hex32(1, 1), T + n, &hex32(1, n), D);
    rig.write(&[e(1).unseen().seen(2, "import", T - 9 * DAY, D)])
        .await;
    rig.run(D).await;
    let (first, null) = (T + 1, "\\N");
    assert_eq!(
        rig.read(RELAY_SPAN).await,
        [format!("2 {first} {first} {null} {null}")]
    );

    let local = T + DAY + 60;
    rig.write(&[
        e(1).unseen().seen(2, "req", local, D + 1),
        e(5).unseen().seen(2, "import", T, D + 1),
    ])
    .await;
    rig.run(D + 1).await;
    let seen = "2026-12-10 00:01:00.000";
    let set = [format!("2 {first} {} {seen} {seen}", T + 5)];
    assert_eq!(rig.read(RELAY_SPAN).await, set);
    rig.write(&[e(1).unseen().seen(2, "import", T, D + 2)])
        .await;
    rig.run(D + 2).await;
    assert_eq!(rig.read(RELAY_SPAN).await, set);
}

// Property: an event of a month that `prune --before` removed and that comes again adds one to `readded` of its kind and
// of its relay, and nothing to `n` or `bytes`; a new event of a month that is there is not touched. When only the
// sightings of a month were removed, the new sighting of a stored event counts so for the relay, and the event not at
// all. `relay_kind_month` and `relay_span` take nothing from such rows, also from an event of the removed month that is
// older than every one before it. Source of truth: docs/spec/statistics.md#rules (rule 10), the counts written here.
#[tokio::test]
async fn readded_counts_apart() {
    let rig = Rig::new().await;
    let october = T - 45 * DAY;
    let e = |at: u64, n: u64, ins: i32| Ev::new(1, &hex32(1, 1), at, &hex32(1, n), ins);
    rig.write(&[e(october, 1, D), e(october, 2, D), e(T - 20 * DAY, 3, D)])
        .await;
    rig.run(D).await;
    let kinds = "SELECT toYYYYMM(day) AS m, sum(n), sum(bytes) > 0, sum(readded) FROM kind_day FINAL GROUP BY m ORDER BY m";
    let relays = "SELECT toYYYYMM(day) AS m, sum(n), sum(readded) FROM relay_day FINAL GROUP BY m ORDER BY m";
    assert_eq!(rig.read(kinds).await, ["202610 2 1 0", "202611 1 1 0"]);
    assert_eq!(rig.read(relays).await, ["202610 2 0", "202611 1 0"]);
    let bytes = "SELECT sum(bytes) FROM kind_day FINAL WHERE toYYYYMM(day) = 202610";
    let before = rig.read(bytes).await;

    let month = Month::parse("2026-11").unwrap();
    let store = rig.db.store();
    prune::before(store, month, History::LiveOnly, Some("2026-11"), false)
        .await
        .unwrap();
    rig.ch(
        "INSERT INTO prune_log VALUES (77, now64(3), 'provenance', '[202611]', ['sightings'], 'done', 3, 1, now64(3))",
    )
    .await;
    rig.ch("DELETE FROM sightings WHERE created_at >= 1793491200")
        .await;
    rig.write(&[
        e(october, 1, D + 1),
        e(october - 1, 5, D + 1),
        e(T - 20 * DAY, 3, D).unseen().seen(1, "req", T, D + 1),
        e(T - 6 * DAY, 4, D + 1),
    ])
    .await;
    rig.run(D + 1).await;
    let expected = ["202610 2 1 2", "202611 1 1 0", "202612 1 1 0"];
    assert_eq!(rig.read(kinds).await, expected);
    assert_eq!(
        rig.read(relays).await,
        ["202610 2 2", "202611 1 1", "202612 1 0"]
    );
    let months = "SELECT month, sum(n) FROM relay_kind_month FINAL GROUP BY month ORDER BY month";
    assert_eq!(rig.read(months).await, ["202610 2", "202611 1", "202612 1"]);
    let first = rig.read("SELECT min(first_ca) FROM relay_span").await;
    assert_eq!(first, [october.to_string()]);
    assert_eq!(rig.read(bytes).await, before);
}
