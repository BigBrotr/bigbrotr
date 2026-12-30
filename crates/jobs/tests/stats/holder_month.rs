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
WHERE month = '2026-11-01' AND dim IN ('rank', 'cover', 'no_other_host', 'no_other_network') \
GROUP BY dim, key, position ORDER BY dim, key, position";

/// The rows of the five dims that the census gives.
const CENSUS_ROWS: &str = "\
SELECT dim, key, position, sum(events), sum(notes), sum(on_one_relay), max(as_of) FROM holder_month \
WHERE month = '2026-11-01' AND dim NOT IN ('rank', 'cover', 'no_other_host', 'no_other_network') \
GROUP BY dim, key, position ORDER BY dim, key, position";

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
    // An event is eight rows of K and each of its copies two. The first hour has three events with five copies in all and is
    // a slice alone, as the first event of the next hour does not fit beside it; the two hours after it, with two events and
    // three copies, are the other slice.
    run(&rig, NAME, MONTH, 3 * 8 + 5 * 2).await.unwrap();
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
    assert_eq!(before.len(), 9, "{before:?}");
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
                     WHERE month = '2026-10-01' AND key != 'relay:1' ORDER BY dim";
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

/// An `open` check of the census to `relay` at the second `at`, answered from the address `ip` or failed.
async fn open(rig: &Rig, relay: u32, at: u64, ip: Option<&str>, cdn: &str) {
    let (status, ip) = ip.map_or(("fail", "NULL".to_owned()), |ip| ("ok", format!("'{ip}'")));
    rig.ch(&format!(
        "INSERT INTO checks (type, host, relay, at, round, method, status, ip, cdn) \
         VALUES ('open', {relay}, {relay}, {at}, 1, 1, '{status}', {ip}, '{cdn}')"
    ))
    .await;
}

/// A `nip11` check of the census of `relay` at the second `at` that read a document of `key` and `software`.
async fn document(rig: &Rig, relay: u32, at: u64, key: &str, software: &str) {
    let sha256 = format!("unhex('{}')", hex32(0xd0, relay.into()));
    rig.ch(&format!(
        "INSERT INTO docs (sha256, body, facts, rule_version) \
         VALUES ({sha256}, '{{\"pubkey\":\"{key}\"}}', '{{\"software\":\"{software}\"}}', 1)"
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO checks (type, host, relay, at, round, method, status, doc) \
         VALUES ('nip11', {relay}, {relay}, {at}, 1, 1, 'ok', {sha256})"
    ))
    .await;
}

/// The AS and the country of three addresses, each from a database of its own, and the look-ups that found them: once,
/// when the address or the edition was new.
async fn addresses(rig: &Rig) {
    rig.ch(
        "INSERT INTO ip_info (ip, edition, asn, country) VALUES \
         ('::ffff:192.0.2.1', 'AS 2026-10-01', 1, ''), ('::ffff:192.0.2.1', 'AS 2026-11-01', 100, ''), \
         ('::ffff:192.0.2.1', 'Place 2026-10-01', NULL, 'XX'), ('::ffff:192.0.2.1', 'Place 2026-11-01', NULL, 'DE'), \
         ('::ffff:192.0.2.5', 'AS 2026-10-01', 200, ''), ('::ffff:192.0.2.5', 'Place 2026-10-01', NULL, 'FR'), \
         ('2001:db8::6', 'AS 2026-10-01', 200, ''), ('2001:db8::6', 'Place 2026-10-01', NULL, 'NL')",
    )
    .await;
    rig.ch(
        "INSERT INTO checks (type, host, relay, at, round, method, status, ip, ip_edition) \
         SELECT if(asn IS NULL, 'geo', 'net'), 1, 0, toDateTime64(substring(edition, -10), 3, 'UTC'), 1, 1, 'ok', ip, edition \
         FROM ip_info",
    )
    .await;
}

// Property: the events of a month in five more dims, each counted when every holder is in one group: relays 1 and 2 on
// one address, 5 and 6 in one AS and two countries, 1 and 7 with one stated operator key, 8 on a CDN address, 9 with no
// census row. The checks of relay 2 that failed after answered ones change nothing, nor does a row of collect or a newer
// one of the alias 3 of relay 1; a stated key that is no key is no value, nor is a software that names the group of a relay, and a name of software is cut at 64
// characters. The same rows in one slice and in many. Source of truth: the groups by hand and the holders of `sightings`.
#[tokio::test]
async fn census_dims_equal_direct() {
    let rig = Rig::new().await;
    more_relays(&rig).await;
    addresses(&rig).await;
    let (key, long) = (hex32(0xbb, 1), "s".repeat(300));
    for relay in [1, 2] {
        open(&rig, relay, T, Some("::ffff:192.0.2.1"), "").await;
    }
    open(&rig, 2, T + 60, None, "").await;
    open(&rig, 3, T + 60, Some("::ffff:192.0.2.5"), "").await;
    open(&rig, 5, T - DAY, Some("2001:db8::6"), "").await;
    open(&rig, 5, T, Some("::ffff:192.0.2.5"), "").await;
    open(&rig, 6, T, Some("2001:db8::6"), "").await;
    open(&rig, 8, T, Some("::ffff:192.0.2.80"), "edge").await;
    rig.ch(&format!(
        "INSERT INTO checks (type, host, relay, at, method, status, ip) \
         VALUES ('open', 1, 1, {T} + 90, 128, 'ok', '2001:db8::6'), ('nip11', 2, 2, {T} + 90, 1, 'fail', NULL)"
    ))
    .await;
    document(&rig, 1, T, &key, "strfry").await;
    document(&rig, 2, T, "no key", "strfry").await;
    document(&rig, 7, T, &key, &long).await;
    document(&rig, 8, T, "", &long).await;
    document(&rig, 5, T, "", "relay:9").await;
    mixed(&rig).await;
    let sets: [&[u32]; 6] = [&[5, 6], &[6], &[5, 9], &[9], &[1, 2], &[2]];
    let more = (900_001..).zip(sets);
    let more: Vec<Ev> = more.map(|(n, relays)| on(1, START, n, relays)).collect();
    rig.write(&more).await;
    rig.run(D).await;
    monthly_rows(&rig).await;

    let cut = "s".repeat(64);
    let groups: Vec<String> = [
        ("address", 1, "192.0.2.1"),
        ("address", 2, "192.0.2.1"),
        ("address", 5, "192.0.2.5"),
        ("address", 6, "2001:db8::6"),
        ("address", 8, "cdn:edge"),
        ("asn", 1, "100"),
        ("asn", 2, "100"),
        ("asn", 5, "200"),
        ("asn", 6, "200"),
        ("asn", 8, "cdn:edge"),
        ("country", 1, "DE"),
        ("country", 2, "DE"),
        ("country", 5, "FR"),
        ("country", 6, "NL"),
        ("country", 8, "cdn:edge"),
        ("operator", 1, &key),
        ("operator", 7, &key),
        ("software", 1, "strfry"),
        ("software", 2, "strfry"),
        ("software", 7, &cut),
        ("software", 8, &cut),
    ]
    .iter()
    .map(|(dim, relay, name)| format!("('no_other_{dim}', {relay}, '{name}')"))
    .collect();
    let direct = format!(
        "WITH pairs AS ( \
           SELECT DISTINCT id, kind, if(relay = 3, 1, relay) AS relay FROM sightings \
           WHERE relay != 4 AND ins <= {D} AND kind NOT IN (4, 78, 1059, 30078) \
             AND created_at >= {START} AND created_at < {START} + 30 * 86400), \
         dims AS (SELECT arrayJoin(['address', 'asn', 'country', 'operator', 'software']) AS d), \
         named AS (SELECT * FROM values('dim String, relay UInt32, name String', {})), \
         held AS ( \
           SELECT concat('no_other_', dims.d) AS dim, pairs.id AS id, any(pairs.kind) AS k, count() AS holders, \
                  groupUniqArray(if(named.name = '', concat('relay:', toString(pairs.relay)), named.name)) AS names \
           FROM pairs CROSS JOIN dims \
           LEFT JOIN named ON named.relay = pairs.relay AND named.dim = concat('no_other_', dims.d) \
           GROUP BY dim, id) \
         SELECT dim, names[1] AS key, 0, count(), countIf(k = 1), countIf(holders = 1), {D} FROM held \
         WHERE length(names) = 1 GROUP BY dim, key ORDER BY dim, key",
        groups.join(", ")
    );
    let direct = rig.read(&direct).await;
    // By hand, of the six events: 5 and 6 are in one AS, and in no other group of both; 5 and 9 share none.
    for row in [
        "no_other_asn 200 0 2 2 1",
        "no_other_country NL 0 1 1 1",
        "no_other_address 2001:db8::6 0 1 1 1",
        "no_other_software relay:9 0 1 1 1",
        "no_other_operator relay:2 0 1 1 1",
    ] {
        assert!(direct.contains(&format!("{row} {D}")), "{row}: {direct:?}");
    }
    for k in [ONE, 1_000] {
        run(&rig, NAME, MONTH, k).await.unwrap();
        assert_eq!(rig.read(CENSUS_ROWS).await, direct, "{k}");
    }
}

// Property: two relays behind one CDN provider are one group of the three dims of an address, also with two addresses in
// two countries: their event is in the row of the provider, and no country has a row. Source of truth:
// docs/spec/statistics.md#holder-month.
#[tokio::test]
async fn cdn_is_one_group() {
    let rig = Rig::new().await;
    addresses(&rig).await;
    open(&rig, 1, T, Some("::ffff:192.0.2.1"), "edge").await;
    open(&rig, 2, T, Some("::ffff:192.0.2.5"), "edge").await;
    rig.write(&[on(1, START, 1, &[1, 2])]).await;
    rig.run(D).await;
    monthly_rows(&rig).await;
    run(&rig, NAME, MONTH, ONE).await.unwrap();
    assert_eq!(
        rig.read(CENSUS_ROWS).await,
        ["address", "asn", "country"].map(|dim| format!("no_other_{dim} cdn:edge 0 1 1 0 {D}"))
    );
}

// Property: a relay with no value of a dim is a group of its own there: the event on two relays with no document is in
// no row of the operator, the event on one of them alone in the row of that relay. Before the first round of the census
// this holds for every dim. Source of truth: docs/spec/statistics.md#holder-month.
#[tokio::test]
async fn no_value_is_own_group() {
    let rig = Rig::new().await;
    rig.write(&[on(1, START, 1, &[1, 2]), on(1, START, 2, &[2])])
        .await;
    rig.run(D).await;
    monthly_rows(&rig).await;
    run(&rig, NAME, MONTH, ONE).await.unwrap();
    assert_eq!(
        rig.read(CENSUS_ROWS).await,
        ["address", "asn", "country", "operator", "software"]
            .map(|dim| format!("no_other_{dim} relay:2 0 1 1 1 {D}"))
    );
}

// Property: a run counts with the groups of its time: after relay 1 moved to another address, a new run of the month
// has its event in the group of the new address and no row of the old one. Source of truth: the checks written here.
#[tokio::test]
async fn groups_of_the_run() {
    let rig = Rig::new().await;
    addresses(&rig).await;
    rig.write(&[on(1, START, 1, &[1])]).await;
    rig.run(D).await;
    monthly_rows(&rig).await;
    let address = "SELECT key, events FROM holder_month WHERE dim IN ('no_other_address', 'no_other_country') ORDER BY dim";
    for (at, ip, expected) in [
        (T, "::ffff:192.0.2.1", ["192.0.2.1 1", "DE 1"]),
        (T + 60, "2001:db8::6", ["2001:db8::6 1", "NL 1"]),
    ] {
        open(&rig, 1, at, Some(ip), "").await;
        run(&rig, NAME, MONTH, ONE).await.unwrap();
        assert_eq!(rig.read(address).await, expected);
    }
}

// Property: an address is the name of its group as it is written: two IPv6 addresses that hold `::ffff:` inside are two
// groups, and only the prefix of a mapped IPv4 address is left out. Source of truth: the addresses written here, which
// are one text without that part of each.
#[tokio::test]
async fn an_address_keeps_its_text() {
    let rig = Rig::new().await;
    open(&rig, 1, T, Some("2001:db8:1::ffff:23"), "").await;
    open(&rig, 2, T, Some("2001:db8:12::ffff:3"), "").await;
    rig.write(&[on(1, START, 1, &[1, 2]), on(1, START, 2, &[2])])
        .await;
    rig.run(D).await;
    monthly_rows(&rig).await;
    run(&rig, NAME, MONTH, ONE).await.unwrap();
    let address =
        "SELECT key, events, on_one_relay FROM holder_month WHERE dim = 'no_other_address'";
    assert_eq!(rig.read(address).await, ["2001:db8:12::ffff:3 1 1"]);
}
