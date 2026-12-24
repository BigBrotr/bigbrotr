//! `author_dist` (docs/spec/statistics.md#author-dist).

use crate::author_cohort::{rig, run_k};
use crate::rig::{D, Ev, ONE, T, hex32};

const ROWS: &str =
    "SELECT toString(metric) AS m, b, sum(authors) FROM author_dist GROUP BY m, b ORDER BY m, b";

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
// and one with a group message only are counted apart. The sum of `events` is the authors. Source of truth: the direct query, and the rows written by hand.
#[tokio::test]
async fn author_dist_equals_direct() {
    const JANUARY: i32 = 20_819;
    let rig = rig().await;
    assert_eq!(run_k(&rig, 1, ONE).await, Some(D - 1));
    assert_eq!(rig.read(ROWS).await, Vec::<String>::new(), "no author yet");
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
}
