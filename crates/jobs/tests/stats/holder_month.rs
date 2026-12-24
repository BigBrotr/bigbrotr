//! `holder_month`: the events of a month by the set of relays that were seen holding them.

use bigbrotr_jobs::Error;
use bigbrotr_jobs::stats::monthly::{self, Run};
use bigbrotr_jobs::stats::run::{Session, Slice};

use crate::overlap::{MONTH, START, mixed, monthly_rows, run, table};
use crate::rig::{D, DAY, Ev, ONE, Rig, T, hex32};
use crate::run::{apart, sent, slice};

const NAME: &str = "holder_month";

const ROWS: &str = "\
SELECT dim, key, position, sum(events), sum(notes), sum(on_one_relay), max(as_of) FROM holder_month \
WHERE month = '2026-11-01' GROUP BY dim, key, position ORDER BY dim, key, position";

/// The rows of November up to the insert day `D`, from the sets of relays of its events: relay 3 is an alias of 1, 4 a
/// pseudo relay, and the restricted kinds are in the rank rows alone.
fn direct() -> String {
    format!(
        "WITH pairs AS ( \
           SELECT DISTINCT id, kind, if(relay = 3, 1, relay) AS relay FROM sightings \
           WHERE relay != 4 AND ins <= {D} AND created_at >= {START} AND created_at < {START} + 30 * 86400), \
         ranks AS ( \
           SELECT relay, n, row_number() OVER (ORDER BY n DESC, relay) AS place \
           FROM (SELECT relay, uniqExact(id) AS n FROM pairs GROUP BY relay)), \
         held AS ( \
           SELECT p.id AS id, any(p.kind) AS k, uniqExact(p.relay) AS holders, min(ranks.place) AS best, \
                  groupUniqArray(toString(r.host)) AS hosts, groupUniqArray(toString(r.network)) AS networks \
           FROM pairs AS p INNER JOIN ranks ON ranks.relay = p.relay INNER JOIN relays AS r ON r.id = p.relay \
           WHERE p.kind NOT IN (4, 78, 1059, 30078) GROUP BY p.id) \
         SELECT dim, key, position, events, notes, one, {D} FROM ( \
           SELECT 'rank' AS dim, toString(relay) AS key, place AS position, n AS events, 0 AS notes, 0 AS one FROM ranks \
           UNION ALL \
           SELECT 'cover', toString(ranks.relay), place, count(), countIf(k = 1), countIf(holders = 1) \
           FROM held INNER JOIN ranks ON ranks.place = held.best GROUP BY ranks.relay, place \
           UNION ALL \
           SELECT 'no_other_host', hosts[1], 0, count(), countIf(k = 1), countIf(holders = 1) \
           FROM held WHERE length(hosts) = 1 GROUP BY hosts \
           UNION ALL \
           SELECT 'no_other_network', networks[1], 0, count(), countIf(k = 1), countIf(holders = 1) \
           FROM held WHERE length(networks) = 1 GROUP BY networks) \
         ORDER BY dim, key, position"
    )
}

/// The relays 5 to 9: one more path of the host of relay 2, two Tor relays, one of I2P and one more of clearnet.
async fn more_relays(rig: &Rig) {
    rig.ch(
        "INSERT INTO relays (id, url, network, host) VALUES (5, 'wss://b.example/x', 'clearnet', 2), \
         (6, 'ws://six.onion', 'tor', 6), (7, 'ws://seven.onion', 'tor', 7), (8, 'ws://eight.i2p', 'i2p', 8), \
         (9, 'wss://nine.example', 'clearnet', 9)",
    )
    .await;
}

/// An event of `kind` at the second `at` seen on `relays` on the insert day `D`.
fn on(kind: u16, at: u64, n: u64, relays: &[u32]) -> Ev {
    let event = Ev::new(kind, &hex32(0xa0, 1), at, &hex32(1, n), D).unseen();
    relays.iter().fold(event, |event, &relay| {
        let method = if relay == 4 { "import" } else { "req" };
        event.seen(relay, method, T, D)
    })
}

// Property: each event of the month counts once in `cover`, for its holder with the most events of the month, a tie to
// the lower id, and in `no_other_host` or `no_other_network` only when every holder has one host or is in one network:
// two relays of one host are one host and two relays; a second address of a relay and the pseudo relay of an import add
// no holder; a clearnet and a Tor relay are in no network row; an event that the largest relay does not hold is at a
// later place. A kind 4 event counts for the rank and nothing else; an event of the months beside it, a sighting that
// comes after the insert day of the run and an event on a pseudo relay alone are in no row, nor do the rows of a day that
// `relay_day` holds in part move a place. The rows are in the partition of the first day of the month. Source of truth: docs/spec/statistics.md#claim-tests, the rows counted by hand here,
// and the direct query over `sightings` and `relays`.
#[tokio::test]
async fn holder_month_equals_direct() {
    let rig = Rig::new().await;
    more_relays(&rig).await;
    let at = START + 5 * DAY;
    rig.write(&[
        on(1, at, 1, &[1]),
        on(7, at, 2, &[1]),
        on(1, at, 3, &[1, 3]),
        on(1, at, 4, &[1, 4]),
        on(1, START, 5, &[2, 5]),
        on(1, START + 30 * DAY - 1, 6, &[1, 6]),
        on(7, at, 7, &[2]),
        on(1, at, 8, &[6, 7]),
        on(4, at, 9, &[1]),
        on(4, at, 10, &[1, 8]),
        // In no row.
        on(1, at, 11, &[4]),
        on(1, START - 1, 12, &[2]),
        on(1, START + 30 * DAY, 13, &[2]),
        on(1, at, 14, &[1]).seen(9, "req", T + DAY, D + 1),
    ])
    .await;
    rig.run(D).await;
    monthly_rows(&rig).await;
    // The step of the day D + 1 put a part of its rows in `relay_day` and failed.
    rig.ch(&format!(
        "INSERT INTO relay_day (relay, day, ins, n, readded) VALUES (9, '2026-11-06', {0}, 50, 0), \
         (2, '2026-11-06', {0}, 50, 0)",
        D + 1
    ))
    .await;
    rig.checkpoint("relay_day", D, "failed").await;
    let ran = run(&rig, NAME, MONTH, ONE).await.unwrap();
    assert_eq!(ran, Run::Done { as_of: D });
    let by_hand = [
        "cover 1 1 6 5 5",
        "cover 2 2 2 1 1",
        "cover 6 3 1 1 0",
        "no_other_host 1 0 5 4 5",
        "no_other_host 2 0 2 1 1",
        "no_other_network clearnet 0 7 5 6",
        "no_other_network tor 0 1 1 0",
        "rank 1 1 8 0 0",
        "rank 2 2 2 0 0",
        "rank 5 4 1 0 0",
        "rank 6 3 2 0 0",
        "rank 7 5 1 0 0",
        "rank 8 6 1 0 0",
    ]
    .map(|row| format!("{row} {D}"));
    let rows = rig.read(ROWS).await;
    assert_eq!(rows, by_hand);
    assert_eq!(rows, rig.read(&direct()).await);
    let partition = "SELECT DISTINCT partition_id FROM system.parts \
                     WHERE database = currentDatabase() AND table = 'holder_month' AND active";
    assert_eq!(rig.read(partition).await, ["20261101"]);
}

// Property: a month read in two slices gives the rows of the month in one, summed by their key: an event at the last
// second of the first slice and one at the first second of the next are each in one of them, and the rank rows are
// written once. Source of truth: the month in one slice, the direct query, and `system.query_log`.
#[tokio::test]
async fn slices_sum() {
    let rig = Rig::new().await;
    more_relays(&rig).await;
    rig.write(&[
        on(1, START + 10, 1, &[1, 2]),
        on(7, START + 20, 2, &[2, 5]),
        on(1, START + 3_599, 3, &[1]),
        on(1, START + 3_600, 4, &[1]),
        on(1, START + 9_000, 5, &[6, 7]),
    ])
    .await;
    rig.run(D).await;
    monthly_rows(&rig).await;
    run(&rig, NAME, MONTH, ONE).await.unwrap();
    let one = rig.read(ROWS).await;
    assert_eq!(one, rig.read(&direct()).await);
    // A slice of a month has 8 times fewer events than K.
    run(&rig, NAME, MONTH, 8 * 3).await.unwrap();
    assert_eq!(rig.read(ROWS).await, one);
    let sent = sent(&rig, "month_events", 3).await;
    let slices: Vec<Slice> = sent[1..].iter().map(|s| slice(&s.query)).collect();
    let ends: Vec<(u64, u64)> = slices.iter().map(|s| (s.a, s.b)).collect();
    assert_eq!(
        ends,
        [(START, START + 3_599), (START + 3_600, START + 10_799)]
    );
    apart(&slices);
}

// Property: over 5,000 events of the kinds 1 to 4 on 1 to 6 of nine addresses, in slices of at most 1,000, the events of
// the `cover` rows add up to the events of the month with a holder and no restricted kind, each `cover` row names a relay
// with a `rank` row at the same place, and every row equals the direct query. Source of truth: `sightings`.
#[tokio::test]
async fn cover_counts_each_event_once() {
    let rig = Rig::new().await;
    more_relays(&rig).await;
    mixed(&rig).await;
    rig.run(D).await;
    monthly_rows(&rig).await;
    run(&rig, NAME, MONTH, 1_000).await.unwrap();
    let cover = rig
        .read("SELECT sum(events) FROM holder_month WHERE dim = 'cover'")
        .await;
    let held = format!(
        "SELECT uniqExact(id) FROM sightings WHERE relay != 4 AND ins <= {D} AND kind != 4 \
           AND created_at >= {START} AND created_at < {START} + 30 * 86400"
    );
    let held = rig.read(&held).await;
    assert!(held[0].parse::<u64>().unwrap() > 3_000, "{held:?}");
    assert_eq!(cover, held);
    let no_rank = "SELECT count() FROM holder_month WHERE dim = 'cover' \
                   AND (key, position) NOT IN (SELECT key, position FROM holder_month WHERE dim = 'rank')";
    assert_eq!(rig.read(no_rank).await, ["0"]);
    assert_eq!(rig.read(ROWS).await, rig.read(&direct()).await);
}

// Property: a run leaves its rows in the table, and the next one replaces the month whole: an event that a relay of a
// second host served since then is in `no_other_host` no more, and no row of the first run stays, not the row of a relay
// that the record does not give any more; the month before keeps its rows. Source of truth: the rows written here.
#[tokio::test]
async fn month_replaced() {
    let rig = Rig::new().await;
    more_relays(&rig).await;
    rig.write(&[
        on(1, START, 1, &[1]),
        on(1, START, 2, &[1]),
        on(1, START, 3, &[9]),
        on(1, START - 1, 4, &[1]),
    ])
    .await;
    rig.run(D).await;
    monthly_rows(&rig).await;
    for month in [MONTH - 1, MONTH] {
        run(&rig, NAME, month, ONE).await.unwrap();
    }
    let october = "SELECT *, _part FROM holder_month WHERE month = '2026-10-01' ORDER BY dim, key";
    let before = rig.read(october).await;
    assert_eq!(before.len(), 4, "{before:?}");
    let first = [
        "cover 1 1 2 2 2",
        "cover 9 2 1 1 1",
        "no_other_host 1 0 2 2 2",
        "no_other_host 9 0 1 1 1",
        "no_other_network clearnet 0 3 3 3",
        "rank 1 1 2 0 0",
        "rank 9 2 1 0 0",
    ];
    assert_eq!(rig.read(ROWS).await, first.map(|row| format!("{row} {D}")));

    let later = D + 1;
    rig.write(&[Ev::new(1, &hex32(0xa0, 1), START, &hex32(1, 1), D)
        .unseen()
        .seen(2, "req", T + DAY, later)])
        .await;
    rig.ch("DELETE FROM sightings WHERE relay = 9").await;
    rig.ch("DELETE FROM relay_day WHERE relay = 9").await;
    rig.run(later).await;
    run(&rig, NAME, MONTH, ONE).await.unwrap();
    let second = [
        "cover 1 1 2 2 1",
        "no_other_host 1 0 1 1 1",
        "no_other_network clearnet 0 2 2 1",
        "rank 1 1 2 0 0",
        "rank 2 2 1 0 0",
    ];
    assert_eq!(
        rig.read(ROWS).await,
        second.map(|row| format!("{row} {later}"))
    );
    assert_eq!(rig.read(october).await, before);
}

// Property: every relay with an event of the month has a rank row, also the one after the first 1,000, with an event that
// it alone holds at its place, 1,001; relays with as many events follow their ids. A month with one relay has every event
// on one relay. A month whose events are on a pseudo relay alone has no row, and the time before 2020 and from 2040 no
// month: neither is due, `all` passes it over, and a run of it is an error. Source of truth: the rows written here.
#[tokio::test]
async fn months_at_the_edges() {
    let rig = Rig::new().await;
    rig.ch(
        "INSERT INTO relays (id, url, network, host) \
         SELECT number, concat('wss://', toString(number), '.example'), 'clearnet', number FROM numbers(101, 1001)",
    )
    .await;
    let every: Vec<u32> = (101..=1_101).collect();
    let october = START - 5 * DAY;
    let september = START - 40 * DAY;
    rig.write(&[
        on(1, START, 1, &every),
        on(1, START, 2, &every[..1_000]),
        on(1, START, 3, &[1_101]),
        on(1, october, 4, &[1]),
        on(7, october, 5, &[1, 3]),
        on(1, september, 6, &[4]),
        on(1, 1_577_836_799, 7, &[1]),
        on(1, 0, 8, &[1, 2]),
        on(1, 2_208_988_800, 9, &[1]),
    ])
    .await;
    rig.run(D).await;
    monthly_rows(&rig).await;
    let session = Session::open(rig.job()).await.unwrap();
    let holder = table(NAME);
    let due = monthly::due(rig.job(), &session, holder).await.unwrap();
    assert_eq!(due, [MONTH - 1, MONTH]);
    let months = monthly::months(rig.job(), &session, holder).await.unwrap();
    assert_eq!(months, [MONTH - 1, MONTH]);
    for month in months {
        let ran = run(&rig, NAME, month, ONE).await.unwrap();
        assert_eq!(ran, Run::Done { as_of: D }, "{month}");
    }

    let last = "SELECT dim, key, position, events FROM holder_month WHERE month = '2026-11-01' AND position > 999 \
                ORDER BY dim, position";
    assert_eq!(
        rig.read(last).await,
        ["cover 1101 1001 1", "rank 1100 1000 2", "rank 1101 1001 2"]
    );
    let by_id = "SELECT count(), countIf(toUInt32(key) = position + 100) FROM holder_month \
                 WHERE month = '2026-11-01' AND dim = 'rank'";
    assert_eq!(rig.read(by_id).await, ["1001 1001"]);
    let one_relay = "SELECT dim, key, position, events, notes, on_one_relay FROM holder_month \
                     WHERE month = '2026-10-01' ORDER BY dim";
    let expected = [
        "cover 1 1 2 1 2",
        "no_other_host 1 0 2 1 2",
        "no_other_network clearnet 0 2 1 2",
        "rank 1 1 2 0 0",
    ];
    assert_eq!(rig.read(one_relay).await, expected);

    let before = rig
        .read("SELECT count(), uniqExact(month) FROM holder_month")
        .await;
    run(&rig, NAME, MONTH - 2, ONE).await.unwrap();
    for month in [0, 1] {
        let refused = run(&rig, NAME, month, ONE).await;
        assert!(matches!(refused, Err(Error::NoMonth { month: m }) if m == month));
    }
    let after = rig
        .read("SELECT count(), uniqExact(month) FROM holder_month")
        .await;
    assert_eq!(after, before);
    assert!(before[0].ends_with(" 2"), "{before:?}");
}
