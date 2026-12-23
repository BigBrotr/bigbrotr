//! `seen_day` and `facet_month`: what each insert day brought per month of `created_at`, and the events of a month by a
//! property of the event.

use crate::authors::three_days;
use crate::rig::{D, DAY, Ev, Rig, T, hex32};

/// 23:30 UTC on Sunday 2026-12-06.
const SUNDAY: u64 = T - 3 * DAY + 84_600;

/// The events of `three_days`, with an alias address, the pseudo relay of an import and sightings that come on a later
/// day, and the edges of a size, a time and a level.
fn edges() -> Vec<Ev> {
    let ev = |n: u64, at: u64, ins: i32| Ev::new(1, &hex32(9, 9), at, &hex32(0xe0, n), ins);
    let mut events = three_days();
    let sizes = [0, 1, 2, 255, 256, 1 << 31, u32::MAX];
    events.extend(
        (1..)
            .zip(sizes)
            .map(|(n, bytes)| ev(n, T, D).content(bytes)),
    );
    events.extend([
        ev(10, SUNDAY, D),
        ev(11, SUNDAY + 1_800, D),
        ev(12, 0, D + 1).content(0),
        ev(13, u64::MAX, D + 1),
        ev(14, 1_577_836_799, D + 1),
        ev(15, 1_577_836_800, D + 1),
        ev(16, 2_208_988_799, D + 2),
        ev(17, 2_208_988_800, D + 2),
        ev(18, SUNDAY, D).level("lean"),
        ev(19, SUNDAY, D + 1).level("meta"),
        // The last insert day brings a pair of May, and no event of it.
        ev(20, T - 200 * DAY, D).seen(2, "req", T, D + 2),
    ]);
    events
}

/// The month of `created_at` as a `Date`, by its year and month, with one value for the time before 2020 and one for that
/// from 2040.
const MONTH: &str = "multiIf(created_at < 1577836800, makeDate(1970, 1, 1), created_at >= 2208988800, makeDate(2040, 1, 1), \
                     makeDate(toYear(toDateTime(created_at)), toMonth(toDateTime(created_at)), 1))";

// Property: after the job over three insert days each row of `seen_day` holds the events first stored on the insert day
// with a `created_at` in the month, their content bytes, and the (event, relay) pairs first known on it, in a month with
// no new event too; the time before 2020 and that from 2040 are one month each. A copy, a second address of a relay and
// the pseudo relay of an import count for nothing. The sums over the table are those of `kind_day` and of `relay_day`.
// Source of truth: the direct query over `events` and `sightings`.
#[tokio::test]
async fn seen_day_equals_direct() {
    let rig = Rig::new().await;
    rig.write(&edges()).await;
    // Relay 3 is an alias of 1, and 4 a pseudo relay.
    let direct = format!(
        "SELECT ins, {MONTH} AS m, sum(e), sum(b), sum(p) FROM ( \
           SELECT ins, created_at, 1 AS e, content_len AS b, 0 AS p FROM events FINAL \
           UNION ALL \
           SELECT min(ins), created_at, 0, 0, 1 FROM sightings WHERE relay != 4 \
           GROUP BY created_at, id, if(relay = 3, 1, relay)) \
         GROUP BY ins, m ORDER BY ins, m"
    );
    let direct = rig.read(&direct).await;
    assert!(direct.len() > 10, "{direct:?}");
    rig.run(D + 2).await;
    let rows = "SELECT ins, month, events, content_bytes, events_on_relays FROM seen_day FINAL ORDER BY ins, month";
    assert_eq!(rig.read(rows).await, direct);
    assert!(direct.contains(&format!("{} 2026-05-01 0 0 1", D + 2)));
    for month in ["1970-01-01", "2020-01-01", "2039-12-01", "2040-01-01"] {
        let row = |row: &String| row.contains(&format!(" {month} "));
        assert!(direct.iter().any(row), "{month}: {direct:?}");
    }
    let sums = "SELECT sum(events), sum(content_bytes), sum(events_on_relays) FROM seen_day FINAL";
    let of_tables = "SELECT (SELECT sum(n) FROM kind_day FINAL), (SELECT sum(bytes) FROM kind_day FINAL), \
                     (SELECT sum(n) FROM relay_day FINAL)";
    assert_eq!(rig.read(sums).await, rig.read(of_tables).await);
}

const CELLS: &str = "SELECT facet, month, kind, value, sum(events) FROM facet_month FINAL WHERE ins <= {x} \
                     GROUP BY facet, month, kind, value ORDER BY facet, month, kind, value";

/// The cells of the three facets up to the insert day `cut`, from `events`: the length of the content bytes in binary, the
/// hours since the Monday before 1970, a Thursday, and the level of the row that the engine keeps. A time after 2106 is
/// the last second of a `DateTime`.
fn direct(cut: i32) -> String {
    let facet = |name: &str, value: &str| {
        format!(
            "SELECT '{name}' AS facet, {MONTH} AS m, kind, toString({value}) AS value, count() AS n \
             FROM events FINAL WHERE ins <= {cut} GROUP BY m, kind, value"
        )
    };
    format!(
        "SELECT * FROM ({} UNION ALL {} UNION ALL {}) ORDER BY facet, m, kind, value",
        facet(
            "size",
            "if(content_len = 0, 0, length(trimLeft(bin(content_len), '0')))"
        ),
        facet(
            "hour",
            "(intDiv(least(created_at, 4294967295), 3600) + 72) % 168"
        ),
        facet("level", "level")
    )
}

// Property: after the same three days each cell of the facets `size`, `hour` and `level` holds the events of the month and
// kind with this value: no content is the bucket 0, one byte the bucket 1, the powers of two begin a bucket and the
// largest size ends the last one; Sunday 23:30 UTC is in the hour 167 and Monday 00:00 in the hour 0. The rows of each
// facet add up to the events of the kind. Source of truth: the direct query over `events`, and the values written here.
#[tokio::test]
async fn facet_size_hour_level_equal_direct() {
    let rig = Rig::new().await;
    rig.write(&edges()).await;
    rig.run(D + 2).await;
    let cells = rig.read(&CELLS.replace("{x}", &(D + 2).to_string())).await;
    assert_eq!(cells, rig.read(&direct(D + 2)).await);
    let one = |cell: &str| assert!(cells.iter().any(|c| c == cell), "{cell}: {cells:#?}");
    for size in ["0 1", "2 1", "8 1", "9 1", "32 2"] {
        one(&format!("size 2026-12-01 1 {size}"));
    }
    one("size 1970-01-01 1 0 1");
    one("hour 2026-12-01 1 167 3");
    one("hour 2026-12-01 1 0 1");
    one("level 2026-12-01 1 meta 1");
    let sums = "SELECT facet, kind, sum(events) FROM facet_month FINAL GROUP BY facet, kind ORDER BY facet, kind";
    let of_kinds = "SELECT facet, kind, sum(n) FROM kind_day FINAL CROSS JOIN \
                    (SELECT arrayJoin(['hour', 'level', 'size']) AS facet) AS f GROUP BY facet, kind ORDER BY facet, kind";
    assert_eq!(rig.read(sums).await, rig.read(of_kinds).await);
}

// Property: `facet_month` is exact as of an insert day: the sums with `ins` up to the first of the three days are the
// cells of the events of that day alone. Source of truth: the direct query over the events of that day.
#[tokio::test]
async fn facet_month_as_of() {
    let rig = Rig::new().await;
    rig.write(&edges()).await;
    rig.run(D + 2).await;
    let first = rig.read(&CELLS.replace("{x}", &D.to_string())).await;
    assert!(first.len() > 20, "{first:?}");
    assert_eq!(first, rig.read(&direct(D)).await);
    assert_ne!(first, rig.read(&direct(D + 1)).await);
}
