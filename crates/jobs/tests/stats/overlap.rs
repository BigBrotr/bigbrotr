//! How many relays hold an event, and which relays hold the same ones: `replication`, `overlap` with its content groups,
//! and `replication_month`.

use bigbrotr_jobs::Error;
use bigbrotr_jobs::stats::monthly::{self, Run, Table};
use bigbrotr_jobs::stats::run::{Session, rows};
use bigbrotr_jobs::stats::sql;

use crate::authors::three_days;
use crate::horizons::STATEMENT;
use crate::rig::{self, D, DAY, Ev, ONE, Rig, T, hex32};
use crate::run::{limited, memory, over_memory, sent};

/// 2026-11, with the first second of it.
pub(crate) const MONTH: u32 = 202_611;
pub(crate) const START: u64 = 20_758 * DAY;

/// The monthly table `name` of the job.
pub(crate) fn table(name: &str) -> Table {
    let tables = monthly::tables().unwrap();
    tables.into_iter().find(|t| t.name == name).unwrap()
}

/// Runs `month` of `name` with slices of `k` events up to the insert day of `relay_day`, for a table with a checkpoint.
pub(crate) async fn run(rig: &Rig, name: &str, month: u32, k: u64) -> Result<Run, Error> {
    let session = Session::open(rig.job()).await.unwrap();
    let ran = rig::month(rig.job(), &session, table(name), month, k).await;
    ran.map(|ran| ran.unwrap())
}

/// Writes `n` events of `kind` in November 2026 with the numbers from `first`, one per second, each seen on every relay
/// of `relays` on the insert day `D`.
async fn on(rig: &Rig, kind: u16, first: u64, n: u64, relays: &[u32]) {
    by(rig, 'p', kind, first, n, relays).await;
}

/// `on`, by the author whose key is the letter `author`.
async fn by(rig: &Rig, author: char, kind: u16, first: u64, n: u64, relays: &[u32]) {
    let event = format!(
        "{START} + number % 2000000 AS created_at, unhex(leftPad(hex(number), 64, '0')) AS id FROM numbers({first}, {n})"
    );
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, level, ins) \
         SELECT {kind}, toFixedString('{author}', 32), created_at, id, 'full', {D} FROM (SELECT {event})"
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT created_at, id, arrayJoin({relays:?}), 'live', 0, toDateTime64({T}, 3), {D}, {kind} \
         FROM (SELECT {event})"
    ))
    .await;
}

/// Writes `relay_day` for the sightings on `D`, by the test's own count, and the checkpoints of the monthly tables.
async fn relay_day(rig: &Rig) {
    rig.ch(&format!(
        "INSERT INTO relay_day SELECT if(relay = 3, 1, relay) AS r, toDate(toDateTime(created_at)) AS day, {D}, \
                uniqExact(id), 0 FROM sightings WHERE relay != 4 GROUP BY r, day"
    ))
    .await;
    rig.checkpoint("relay_day", D, "ok").await;
    monthly_rows(rig).await;
}

/// The `derived` rows of the monthly tables, as a rebuild makes them.
pub(crate) async fn monthly_rows(rig: &Rig) {
    for table in monthly::tables().unwrap() {
        rig.checkpoint(table.name, D, "ok").await;
    }
}

/// The groups of `MONTH` by the start values, each one as its relays.
async fn groups(rig: &Rig) -> Vec<Vec<u32>> {
    let params = [
        ("m", MONTH.into()),
        ("group_containment", 0.99.into()),
        ("group_min_shared", 10_000.into()),
    ];
    let file = sql::load("content_groups").unwrap();
    let mut pairs: Vec<(u32, u32)> = rows(rig.job(), file, &params, "content_groups")
        .await
        .unwrap();
    pairs.sort_unstable_by_key(|(relay, group)| (*group, *relay));
    let groups = pairs.chunk_by(|a, b| a.1 == b.1);
    groups
        .map(|group| {
            assert_eq!(group[0].0, group[0].1, "the lowest relay names its group");
            group.iter().map(|(relay, _)| *relay).collect()
        })
        .collect()
}

pub(crate) const REPLICATION: &str = "\
SELECT month, kind, k, sum(delta) AS n FROM replication FINAL WHERE ins <= {x} GROUP BY month, kind, k HAVING n != 0 \
ORDER BY month, kind, k";
/// Relay 3 is an alias of 1, and 4 a pseudo relay.
pub(crate) const REPLICATION_DIRECT: &str = "\
SELECT toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, kind, k, count()
FROM (SELECT created_at, id, any(kind) AS kind, uniqExact(if(relay = 3, 1, relay)) AS k
      FROM sightings WHERE relay != 4 AND ins <= {x} GROUP BY created_at, id)
GROUP BY month, kind, k ORDER BY month, kind, k";

// Property: after the job over three insert days `replication` holds, at the end of each of them, the events per month,
// kind and number of canonical relays that were seen holding them: a second address of a relay and the pseudo relay of
// an import count for nothing, and a sighting that comes on a later day, in an old month too, moves its event. Source of
// truth: the direct query over `sightings` at each cut.
#[tokio::test]
async fn replication_equals_direct() {
    let rig = Rig::new().await;
    let mut events = three_days();
    events
        .push(Ev::new(1, &hex32(9, 9), T - 400 * DAY, &hex32(0xee, 1), D).seen(2, "req", T, D + 2));
    rig.write(&events).await;
    rig.run(D + 2).await;
    let mut before = Vec::new();
    for day in D..=D + 2 {
        let at = |sql: &str| sql.replace("{x}", &day.to_string());
        let direct = rig.read(&at(REPLICATION_DIRECT)).await;
        assert!(direct.len() > 10 && direct != before, "{day}: {direct:?}");
        assert_eq!(rig.read(&at(REPLICATION)).await, direct, "{day}");
        before = direct;
    }
    assert!(before.contains(&"202511 1 2 1".to_owned()), "{before:?}");
}

// Property: two relays are one content group only when each holds 99% of the events of the other one and they share
// 10,000. A small relay inside an aggregator stays a group, and its events are on the aggregator; an aggregator that
// contains three small relays joins none of them, so there are four groups; two relays with the same events are one, but
// not with one event less than 10,000. Exactly 99% joins, one event less does not; and two relays below it are one group
// through a third that each of them is a pair with. Source of truth: docs/spec/statistics.md#claim-tests and #overlap,
// and the numbers of the events written here.
#[tokio::test]
async fn overlap_groups_two_way() {
    let rig = Rig::new().await;
    on(&rig, 1, 0, 10_000, &[10, 11]).await;
    on(&rig, 1, 10_000, 10_000, &[11]).await;
    on(&rig, 1, 100_000, 10_000, &[20, 21]).await;
    on(&rig, 1, 200_000, 9_999, &[22, 23]).await;
    for small in 0..3 {
        on(
            &rig,
            1,
            300_000 + 10_000 * small,
            10_000,
            &[30, 31 + u32::try_from(small).unwrap()],
        )
        .await;
    }
    for (first, a, shared) in [(400_000, 40, 19_800), (500_000, 42, 19_799)] {
        let own = 20_000 - shared;
        on(&rig, 1, first, shared, &[a, a + 1]).await;
        on(&rig, 1, first + 30_000, own, &[a]).await;
        on(&rig, 1, first + 60_000, own, &[a + 1]).await;
    }
    // 20,000 events each, moved on by 150: 19,850 are on 50 and 51 and on 51 and 52, 19,700 on 50 and 52.
    on(&rig, 1, 600_000, 150, &[50]).await;
    on(&rig, 1, 600_150, 150, &[50, 51]).await;
    on(&rig, 1, 600_300, 19_700, &[50, 51, 52]).await;
    on(&rig, 1, 620_000, 150, &[51, 52]).await;
    on(&rig, 1, 620_150, 150, &[52]).await;
    relay_day(&rig).await;
    run(&rig, "overlap", MONTH, ONE).await.unwrap();

    let expected: Vec<Vec<u32>> = vec![
        vec![10],
        vec![11],
        vec![20, 21],
        vec![22],
        vec![23],
        vec![30],
        vec![31],
        vec![32],
        vec![33],
        vec![40, 41],
        vec![42],
        vec![43],
        vec![50, 51, 52],
    ];
    assert_eq!(groups(&rig).await, expected);
    // The share of the events of `r1` that are also on `r2`.
    let contained = "\
        SELECT p.r1, p.r2, p.n / e.n FROM (SELECT r1, r2, sum(n) AS n FROM overlap GROUP BY r1, r2) AS p \
        INNER JOIN (SELECT r1, sum(n) AS n FROM overlap WHERE r1 = r2 GROUP BY r1) AS e ON e.r1 = p.r1 \
        WHERE p.r1 != p.r2 AND p.r1 IN (10, 11, 30, 31) ORDER BY p.r1, p.r2";
    let third = 1.0 / 3.0;
    let shares = [
        "10 11 1".to_owned(),
        "11 10 0.5".to_owned(),
        format!("30 31 {third}"),
        format!("30 32 {third}"),
        format!("30 33 {third}"),
        "31 30 1".to_owned(),
    ];
    assert_eq!(rig.read(contained).await, shares);
}

const OVERLAP: &str =
    "SELECT r1, r2, month, sum(n), max(as_of) FROM overlap GROUP BY r1, r2, month ORDER BY r1, r2";

/// Writes 5,000 events of the kinds 1 to 4, each seen on 1 to 6 of the addresses 1 to 9, some of them on the insert day
/// after `D`: one event one second before November, one in its first second, one in its last, one a second after it, and
/// the others inside.
pub(crate) async fn mixed(rig: &Rig) {
    let event = format!(
        "sipHash64(number) AS h, unhex(leftPad(hex(number), 64, '0')) AS id, \
         {START} + multiIf(number = 0, -1, number = 1, 0, number = 2, 30 * 86400 - 1, number = 3, 30 * 86400, \
                           number < 2500, 5000 + number % 7, h % (30 * 86400)) AS created_at FROM numbers(5000)"
    );
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, level, ins) \
         SELECT 1 + h % 4, toFixedString('p', 32), created_at, id, 'full', {D} FROM (SELECT {event})"
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT created_at, id, 1 + (h + arrayJoin(range(1 + h % 6)) * 5) % 9 AS r, \
                if(r = 4, 'import', 'live'), r = 4, toDateTime64({T}, 3), {D} + (h % 11 = 0 AND r % 2 = 0), 1 + h % 4 \
         FROM (SELECT {event})"
    ))
    .await;
}

// Property: `overlap` of a month holds, for each two canonical relays, the events seen on both, both ways, and on the row
// of a relay with itself its events; an event of the month before or after, one second away, a sighting after the insert
// day of the run and a pseudo relay count for nothing. The month in slices of at most 1,000 events gives the same rows as
// in one. Source of truth: the join of the pairs with themselves, written here.
#[tokio::test]
async fn overlap_equals_pair_join() {
    let rig = Rig::new().await;
    mixed(&rig).await;
    relay_day(&rig).await;
    let pairs = format!(
        "SELECT DISTINCT created_at, id, if(relay = 3, 1, relay) AS r FROM sightings \
         WHERE relay != 4 AND ins <= {D} AND created_at >= {START} AND created_at < {START} + 30 * 86400"
    );
    let direct = format!(
        "SELECT a.r, b.r, {MONTH}, count(), {D} FROM ({pairs}) AS a INNER JOIN ({pairs}) AS b \
         ON a.created_at = b.created_at AND a.id = b.id GROUP BY a.r, b.r ORDER BY a.r, b.r"
    );
    let direct = rig.read(&direct).await;
    assert_eq!(direct.len(), 49, "the relays 1, 2 and 5 to 9: {direct:?}");
    assert_eq!(
        run(&rig, "overlap", MONTH, ONE).await.unwrap(),
        Run::Done { as_of: D }
    );
    assert_eq!(rig.read(OVERLAP).await, direct);
}

// Property: as `overlap_equals_pair_join`, for the slices. Source of truth: the same month in one slice, and the
// statements of the slices in `system.query_log`.
#[tokio::test]
async fn monthly_slices_exact() {
    let rig = Rig::new().await;
    mixed(&rig).await;
    relay_day(&rig).await;
    for table in ["overlap", "replication_month"] {
        let summed = format!("SELECT * EXCEPT n, sum(n) FROM {table} GROUP BY ALL ORDER BY ALL");
        run(&rig, table, MONTH, ONE).await.unwrap();
        let one = rig.read(&summed).await;
        assert!(one.len() > 10, "{table}: {one:?}");
        // An event is eight rows of K and each of its copies two, so a slice has fewer than 1,000 events.
        run(&rig, table, MONTH, 8 * 1_000).await.unwrap();
        assert_eq!(rig.read(&summed).await, one, "{table}");
    }
    // One and at least five for 4,998 events, for each table.
    let slices = sent(&rig, "month_events", 12).await;
    assert!(slices.len() >= 12, "{}", slices.len());
}

// Property: the tables of a month with 8,192 events on 200 relays each are made at the memory of the smallest installation,
// and none of their statements is refused: these events have 328 M pairs of relays, and no table holds a relay, or one that
// the author declares, once for each other relay of its event. Source of truth: the three groups of 100 relays written
// here, whose middle one has every event and each other one half of them, and `system.query_log`.
#[tokio::test]
async fn events_on_many_relays_fit() {
    const HALF: u64 = 4_096;
    let rig = Rig::new().await;
    let relays: Vec<u32> = (100..400).collect();
    by(&rig, 'p', 1, 0, HALF, &relays[..200]).await;
    by(&rig, 'q', 1, 10_000, HALF, &relays[100..]).await;
    let url = "concat('wss://m', toString(number), '.example')";
    for sql in [
        format!(
            "INSERT INTO relays (id, url, network) SELECT 100 + number, {url}, 'clearnet' FROM numbers(300)"
        ),
        // The first author declares 220 relays, of which 21 lack its events; the second one vanished from 200 by name.
        format!(
            "INSERT INTO write_relay_span (pubkey, url, marker, t_from, list, t_to, tags_known, ins) \
             SELECT toFixedString('p', 32), if(number = 0, '', {url}), '', {START} - 1, toFixedString('l', 32), \
                    18446744073709551615, 1, {D} FROM numbers(221)"
        ),
        format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca, last) \
             SELECT 'v', substring(toFixedString('q', 32), 1, 32), toFixedString('q', 32), \
                    arrayStringConcat(groupArray({url}), ' '), {START} + 30 * {DAY}, \
                    ({START} + 30 * {DAY}, toFixedString('v', 32)) FROM numbers(200)"
        ),
        // Two audits of each relay after the events, without which no relay is asked for one.
        format!(
            "INSERT INTO sessions (id, relay, access, method, t_from, t_to, started, ended, status, compared) \
             SELECT number + 1, 100 + number % 300, 'anon', 'neg', {START}, {START} + 30 * {DAY}, \
                    toDateTime64({T} + 7200 + number, 3, 'UTC') AS at, at + 5, 'ok', 1000 FROM numbers(600)"
        ),
    ] {
        rig.ch(&sql).await;
    }
    relay_day(&rig).await;
    let store = limited(&rig, &memory(STATEMENT)).await;
    let session = Session::open(rig.job()).await.unwrap();
    let tables = monthly::tables().unwrap();
    let ran = monthly::run(rig.job_on(&store), &session, &tables, MONTH, 1_200_000).await;
    let ran = ran.unwrap();
    assert!(
        ran.failed.is_empty() && ran.busy.is_empty(),
        "{:?}",
        ran.failed
    );
    let cells = "SELECT n, count() FROM overlap GROUP BY n ORDER BY n";
    assert_eq!(rig.read(cells).await, ["4096 60000", "8192 10000"]);
    // Each relay but those that the second author vanished from has the events of one half, and 21 of the second half lack
    // the events of the first one.
    let absent = "SELECT expected, refused_or_never, count() FROM selective_absence GROUP BY ALL ORDER BY ALL";
    assert_eq!(rig.read(absent).await, ["4096 0 279", "8192 4096 21"]);
    let peaks = "SELECT splitByChar('.', splitByChar(':', query_id)[3])[1] AS kind, countIf(type != 'QueryFinish'), \
                        intDiv(max(memory_usage), 1048576) AS most \
                 FROM system.query_log WHERE type != 'QueryStart' AND current_database = ? AND startsWith(query_id, 'bulk:') \
                 GROUP BY kind ORDER BY most DESC";
    let peaks: Vec<(String, u64, u64)> = rig.db.query_log(peaks, 10).await;
    assert!(
        peaks.iter().all(|(_, refused, _)| *refused == 0),
        "{peaks:?}"
    );
    let of = |name: &str| peaks.iter().find(|(kind, ..)| kind == name).unwrap().2;
    assert!(of("overlap") < 128, "{peaks:?}");
}

// Property: 200 requests to vanish of one author, each of which names nearly the whole registry of 19,000 relays, 400 KB,
// stop no month, and every reader of a request has its answer, at the memory of the smallest installation: no row holds
// the text of a request, or its names, for each relay or for each name. Source of truth: the one note written here, on
// two relays that had it, got the requests and dropped it.
#[tokio::test]
async fn a_request_that_names_the_registry_fits() {
    const ASKED: u64 = START + 30 * DAY;
    let rig = Rig::with_views().await;
    on(&rig, 1, 0, 1, &[100, 101]).await;
    let request = "toFixedString(concat('v', toString(number)), 32)";
    for sql in [
        "INSERT INTO relays (id, url, network) \
         SELECT 100 + number, concat('wss://m', toString(number), '.example'), 'clearnet' FROM numbers(19000)"
            .to_owned(),
        format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca, last) \
             SELECT 'v', substring(toFixedString('p', 32), 1, 32), toFixedString('p', 32), \
                    arrayStringConcat(arrayMap(i -> concat('wss://m', toString(i), '.example'), \
                                               arrayFilter(i -> i != 10 + number, range(19000))), ' '), \
                    {ASKED} + number, ({ASKED} + number, {request}) FROM numbers(200)"
        ),
        format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT {ASKED} + number, {request}, arrayJoin([100, 101]), 'live', 0, toDateTime64({T} + 60, 3), {D}, 62 \
             FROM numbers(200)"
        ),
        format!(
            "INSERT INTO transitions (relay, created_at, id, at, session, state, ins) \
             SELECT 100 + number, {START}, unhex(repeat('0', 64)), toDateTime64({T} + 7200, 3), 1, 'gone', {D} \
             FROM numbers(2)"
        ),
    ] {
        rig.ch(&sql).await;
    }
    relay_day(&rig).await;
    let store = limited(&rig, &memory(STATEMENT)).await;
    let session = Session::open(rig.job()).await.unwrap();
    let tables = monthly::tables().unwrap();
    let ran = monthly::run(rig.job_on(&store), &session, &tables, MONTH, ONE).await;
    let ran = ran.unwrap();
    assert!(ran.failed.is_empty(), "{:?}", ran.failed);
    let cells = "SELECT r1, r2, n FROM overlap ORDER BY r1, r2";
    let both = ["100 100 1", "100 101 1", "101 100 1", "101 101 1"];
    assert_eq!(rig.read(cells).await, both);
    let told = "SELECT relay, kind, told, still_served, still_announced, removed FROM deletion_compliance ORDER BY relay";
    assert_eq!(rig.read(told).await, ["100 1 1 0 0 1", "101 1 1 0 0 1"]);
    // The readers with one event, as the job of a day and a visitor ask them.
    rig.locate().await;
    let causes = "SELECT concat(toString(relay), ' ', toString(cause)) FROM gone_causes(a = 0, b = 18446744073709551615, \
                  i = repeat('00', 32), j = repeat('ff', 32), d1 = 0, d2 = 65535) ORDER BY relay";
    let presence = format!(
        "SELECT concat(presence, ' ', ifNull(cause, '')) FROM bb_presence(relay = 'wss://m1.example', \
         id = repeat('0', 64), at = toDateTime64({T} + 86400, 3))"
    );
    for (sql, answer) in [
        (causes, &["100 deleted", "101 deleted"][..]),
        (&presence, &["absent deleted"]),
    ] {
        let rows = store.clickhouse().query(sql).fetch_all::<String>().await;
        assert_eq!(rows.unwrap(), answer);
    }
}

// Property: `overlap` covers the 1,000 relays with the most events of the month, and a tie goes to the lower id: the
// relay after them is in no row, and an event that it shares with one of them is no pair. The time before 2020 is one
// month, with its own set. Source of truth: the events written here.
#[tokio::test]
async fn overlap_keeps_the_largest_relays() {
    let rig = Rig::new().await;
    let relays: Vec<u32> = (101..=1_102).collect();
    for (chunk, relays) in relays.chunks(100).enumerate() {
        on(&rig, 1, 1_000 * u64::try_from(chunk).unwrap(), 1, relays).await;
    }
    on(&rig, 1, 90_000, 1, &[1_102, 1_101, 101]).await;
    let old = Ev::new(1, &hex32(1, 1), 1_500_000_000, &hex32(1, 1), D);
    rig.write(&[old.seen(2, "req", T, D)]).await;
    relay_day(&rig).await;
    run(&rig, "overlap", MONTH, ONE).await.unwrap();
    run(&rig, "overlap", 0, ONE).await.unwrap();
    // 101, 1101 and 1102 have two events, the others one: the set ends at 1098.
    let set = "SELECT uniqExact(r1), minIf(r1, r1 != 101), maxIf(r1, r1 < 1101), max(r1) FROM overlap WHERE month > 0";
    assert_eq!(rig.read(set).await, ["1000 102 1098 1102"]);
    let pair = "SELECT r1, r2, sum(n) FROM overlap WHERE month > 0 AND r1 > 1100 GROUP BY r1, r2 ORDER BY r1, r2";
    let shared = [
        "1101 101 1",
        "1101 1101 2",
        "1101 1102 2",
        "1102 101 1",
        "1102 1101 2",
        "1102 1102 2",
    ];
    assert_eq!(rig.read(pair).await, shared);
    let old = "SELECT r1, r2, n FROM overlap WHERE month = 0 ORDER BY r1, r2";
    assert_eq!(rig.read(old).await, ["1 1 1", "1 2 1", "2 1 1", "2 2 1"]);
}

// Property: `replication_month` counts each event by the distinct content groups among its relays: an event on the two
// relays of one group has 1, while `replication` counts 2 relays that were seen holding it at any time; a third relay
// makes it 2 groups, a second address and a pseudo relay add nothing, and a relay that is not in `overlap` is a group of
// one. A month has no run before `overlap` ran for it: both wait for one run, `overlap` first, and while `overlap` is
// rebuilt the month does not wait. Source of truth:
// docs/spec/statistics.md#claim-tests, and the direct query with the one group of the relays 1 and 2 written here.
#[tokio::test]
async fn replication_month_equals_direct() {
    let rig = Rig::new().await;
    on(&rig, 1, 0, 10_000, &[1, 2, 4]).await;
    on(&rig, 7, 20_000, 1, &[1, 2]).await;
    on(&rig, 7, 20_001, 1, &[1, 3]).await;
    on(&rig, 6, 20_002, 1, &[3, 2, 5]).await;
    on(&rig, 6, 20_003, 1, &[5, 6]).await;
    on(&rig, 6, 20_004, 1, &[4]).await;
    on(&rig, 4, 30_000, 50, &[1, 2]).await;
    removals(&rig).await;
    rig.run(D).await;
    monthly_rows(&rig).await;

    let session = Session::open(rig.job()).await.unwrap();
    // The two tables, in the order of the run that waits.
    let waiting = async || {
        let months = monthly::waiting(rig.job(), &session).await.unwrap();
        assert!(months.iter().all(|(month, _)| *month == MONTH));
        let tables = months.into_iter().flat_map(|(_, tables)| tables);
        let names = tables.map(|table| table.name);
        let of = ["overlap", "replication_month"];
        names.filter(|name| of.contains(name)).collect::<Vec<_>>()
    };
    assert_eq!(waiting().await, ["overlap", "replication_month"]);
    rig.checkpoint("overlap", D, "rebuilding").await;
    assert!(waiting().await.is_empty());
    rig.checkpoint("overlap", D, "ok").await;
    let early = run(&rig, "replication_month", MONTH, ONE).await;
    assert!(matches!(early, Err(Error::NoOverlap { month: MONTH })));
    let state = "SELECT state FROM derived_state FINAL WHERE tbl = 'replication_month'";
    assert_eq!(rig.read(state).await, ["failed"]);
    run(&rig, "overlap", MONTH, ONE).await.unwrap();
    assert_eq!(waiting().await, ["replication_month"]);
    // The relay 6 is in the record and not in the stored set.
    rig.ch("DELETE FROM overlap WHERE r1 = 6 OR r2 = 6").await;
    run(&rig, "replication_month", MONTH, ONE).await.unwrap();
    assert_eq!(rig.read(state).await, ["ok"]);

    let rows = "SELECT month, kind, count_by, k, sum(n), as_of FROM replication_month \
                WHERE count_by = 'content_groups' GROUP BY ALL ORDER BY kind, k";
    let direct = format!(
        "SELECT {MONTH}, kind, 'content_groups', k, count(), {D} \
         FROM (SELECT any(kind) AS kind, uniqExact(if(relay IN (1, 2, 3), 1, relay)) AS k \
               FROM sightings WHERE relay != 4 GROUP BY id) GROUP BY kind, k ORDER BY kind, k"
    );
    let rows = rig.read(rows).await;
    assert_eq!(rows, rig.read(&direct).await);
    let by_hand = [
        format!("{MONTH} 1 content_groups 1 10000 {D}"),
        format!("{MONTH} 4 content_groups 1 50 {D}"),
        format!("{MONTH} 6 content_groups 2 2 {D}"),
        format!("{MONTH} 7 content_groups 1 2 {D}"),
    ];
    assert_eq!(rows, by_hand);
    let seen_at_any_time =
        "SELECT kind, k, sum(delta) AS n FROM replication FINAL GROUP BY kind, k ORDER BY kind, k";
    let relays = ["1 2 10000", "4 2 50", "6 2 1", "6 3 1", "7 1 1", "7 2 1"];
    assert_eq!(rig.read(seen_at_any_time).await, relays);

    let held = "SELECT kind, k, sum(n) FROM replication_month WHERE count_by = 'held_at_last_audit' GROUP BY ALL \
                ORDER BY kind, k";
    let by_hand = ["1 1 4000", "1 2 6000", "4 2 50", "6 2 2", "7 0 1", "7 2 1"];
    assert_eq!(rig.read(held).await, by_hand);
    assert_eq!(rig.read(HELD_DIRECT).await, by_hand);
    run(&rig, "replication_month", MONTH, 1_000).await.unwrap();
    assert_eq!(rig.read(held).await, by_hand, "in slices");
}

/// The relays that hold each event by the last mark of each pair, in the order of time and at one time a return, a
/// removal, a sighting: a pair whose last mark is a removal holds the event no more. Relay 3 is an alias of 1, 4 a pseudo
/// relay, and a horizon says nothing about kind 4.
const HELD_DIRECT: &str = "\
WITH pairs AS (SELECT DISTINCT created_at, id, kind, if(relay = 3, 1, relay) AS r FROM sightings WHERE relay != 4),
marks AS (
  SELECT id, if(relay = 3, 1, relay) AS r, min(first_seen) AS at, 2 AS p FROM sightings GROUP BY id, relay, method
  UNION ALL SELECT id, if(relay = 3, 1, relay), at, if(state = 'gone', 1, 0) FROM transitions
  WHERE toDate(at) <= '2026-12-09'
  UNION ALL SELECT p.id, p.r, h.at, 1 FROM pairs AS p INNER JOIN retention AS h ON h.relay = p.r
  WHERE p.created_at >= h.t_from AND p.created_at < h.t_min AND p.kind != 4 AND toDate(h.at) <= '2026-12-09')
SELECT kind, k, count() FROM (
  SELECT p.id, any(p.kind) AS kind, countIf(m.last != 1) AS k
  FROM pairs AS p INNER JOIN (SELECT id, r, argMax(p, (at, p)) AS last FROM marks GROUP BY id, r) AS m
    ON m.id = p.id AND m.r = p.r GROUP BY p.id)
GROUP BY kind, k ORDER BY kind, k";

/// The removals of `replication_month_equals_direct`, an hour after the sightings of the day `D` or later. The relay 2
/// holds nothing of kind 1 below a horizon after the first 4,000 events; the events of kind 4 below it have no removal.
async fn removals(rig: &Rig) {
    let hour = |n: u64| format!("toDateTime64({}, 3, 'UTC')", T + n * 3_600);
    rig.ch(&format!(
        "INSERT INTO retention (relay, at, session, access, t_from, t_min, n) VALUES \
         (2, {at}, 1, 'anon', {START}, {START} + 4000, 4000), (2, {at}, 2, 'anon', {START} + 100, {START} + 200, 0), \
         (2, {at}, 3, 'anon', {START} + 30000, {START} + 40000, 50), \
         (2, {next}, 4, 'anon', {START}, {START} + 9000, 0)",
        at = hour(1),
        next = hour(24),
    ))
    .await;
    // Gone from 5; gone and back on 2; gone from the other address of 1; gone from 5, which gave it again live with no
    // `back`; gone from 1 on the day after the run.
    let moves = [
        (20_002, 5, 1, "gone"),
        (20_000, 2, 1, "gone"),
        (20_000, 2, 2, "back"),
        (20_001, 3, 1, "gone"),
        (20_003, 5, 1, "gone"),
        (20_002, 1, 24, "gone"),
    ];
    let rows: Vec<String> = moves
        .iter()
        .map(|(n, relay, at, state)| {
            let id = hex32(0, *n);
            format!(
                "({START} + {n}, unhex('{id}'), {relay}, {}, '{state}', 1)",
                hour(*at)
            )
        })
        .collect();
    rig.ch(&format!(
        "INSERT INTO transitions (created_at, id, relay, at, state, session) VALUES {}",
        rows.join(", ")
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES \
         ({START} + 20003, unhex('{}'), 5, 'req', 0, {}, {D}, 6)",
        hex32(0, 20_003),
        hour(2)
    ))
    .await;
}

// Property: a month of `replication_month` runs again when its last run is 30 days old and the audits since then found
// 1% of its pairs gone, whatever the cause; one pair less, one day less, or removals that the last run had counted are
// not enough, and `overlap`, whose numbers no removal moves, is never due for them. Source of truth:
// docs/spec/statistics.md#monthly-hold, and the counts written here.
#[tokio::test]
async fn a_month_runs_again_after_removals() {
    let rig = Rig::new().await;
    // 2,000 pairs.
    on(&rig, 1, 0, 1_000, &[1, 2]).await;
    rig.run(D).await;
    monthly_rows(&rig).await;
    for table in ["overlap", "replication_month"] {
        run(&rig, table, MONTH, ONE).await.unwrap();
    }
    let session = Session::open(rig.job()).await.unwrap();
    let due = async |name: &str| {
        monthly::due(rig.job(), &session, table(name))
            .await
            .unwrap()
    };
    let removed = async |ins: i32, cells: &str| {
        rig.ch(&format!(
            "INSERT INTO relay_removal_month SELECT 2, 202612, w, {ins}, {cells}, 7, 900 \
             FROM (SELECT arrayJoin([{MONTH}, 202610]) AS w)"
        ))
        .await;
    };
    removed(D, "100, 100, 100, 100, 100").await;
    removed(D + 1, "3, 4, 5, 6, 1").await;
    rig.checkpoint("relay_day", D + 30, "ok").await;
    assert_eq!(due("replication_month").await, [0; 0], "19 of 2,000 pairs");
    removed(D + 30, "0, 0, 0, 0, 1").await;
    rig.checkpoint("relay_day", D + 29, "ok").await;
    assert_eq!(due("replication_month").await, [0; 0], "29 days");
    rig.checkpoint("relay_day", D + 30, "ok").await;
    assert_eq!(due("replication_month").await, [MONTH]);
    assert_eq!(due("overlap").await, [0; 0]);
    run(&rig, "replication_month", MONTH, ONE).await.unwrap();
    assert_eq!(due("replication_month").await, [0; 0]);
}

// Property: 20,000 notes of one author, whose list and whose request to vanish name 19,000 relays each, are one slice of a
// month, at the memory of the smallest installation: no statement is refused, for the relays stand once for their author.
// The relay that lacks the notes made after the request is counted for them alone. Source of truth: the notes written
// here, and `system.query_log`.
#[tokio::test]
async fn the_relays_of_a_list_stand_once_for_their_author() {
    const NOTES: u64 = 20_000;
    let rig = Rig::new().await;
    by(&rig, 'p', 1, 0, NOTES, &[100, 101, 102]).await;
    let (names, half) = (
        "concat('wss://m', toString(number), '.example')",
        START + NOTES / 2,
    );
    for sql in [
        format!(
            "INSERT INTO relays (id, url, network) SELECT 100 + number, {names}, 'clearnet' FROM numbers(19000)"
        ),
        format!(
            "INSERT INTO write_relay_span (pubkey, url, marker, t_from, list, t_to, tags_known, ins) \
             SELECT toFixedString('p', 32), if(number = 19000, '', {names}), '', {START} - 1, toFixedString('l', 32), \
                    18446744073709551615, 1, {D} FROM numbers(19001)"
        ),
        // Of every relay but the three that have the notes, up to the first half of them.
        format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca, last) \
             SELECT 'v', substring(toFixedString('p', 32), 1, 32), toFixedString('p', 32), \
                    arrayStringConcat(groupArrayIf({names}, number > 2), ' '), {half} - 1, \
                    ({half} - 1, toFixedString('v', 32)) FROM numbers(19000)"
        ),
        // An audit of the three and of one more, after the notes.
        format!(
            "INSERT INTO sessions (id, relay, access, method, t_from, t_to, started, ended, status, compared) \
             SELECT number + 1, 100 + number, 'anon', 'neg', {START}, {START} + 30 * {DAY}, \
                    toDateTime64({T} + 7200 + number, 3, 'UTC') AS at, at + 5, 'ok', 1000 FROM numbers(4)"
        ),
    ] {
        rig.ch(&sql).await;
    }
    relay_day(&rig).await;
    let store = limited(&rig, &memory(STATEMENT)).await;
    let session = Session::open(rig.job()).await.unwrap();
    let tables = monthly::tables().unwrap();
    let ran = monthly::run(rig.job_on(&store), &session, &tables, MONTH, 1_200_000).await;
    let ran = ran.unwrap();
    assert!(
        ran.failed.is_empty() && ran.busy.is_empty(),
        "{:?}",
        ran.failed
    );
    let absent = "SELECT relay, expected, refused_or_never FROM selective_absence ORDER BY relay";
    assert_eq!(rig.read(absent).await, ["103 10000 10000"]);
    for step in ["month_events", "selective_absence"] {
        let sent = sent(&rig, step, 1).await;
        assert!(sent.len() == 1 && sent[0].code == 0, "{step}: {sent:?}");
    }
    assert_eq!(over_memory(&rig, STATEMENT).await, Vec::<String>::new());
}

// Property: an author with 80,000 addresses of 9 KB, one event of theirs that 10,000 other keys asked to delete, stop no
// month and no answer on a removal, at the memory of the smallest installation: a statement reads of the winners and of
// the requests those of its events, and no other of the same author or of the same target. Source of truth: the event and
// the newer winner of its address written here, and `system.query_log`.
#[tokio::test]
async fn an_author_with_many_addresses_fits() {
    let rig = Rig::new().await;
    let address = "concat(toString(number), repeat('x', 9000))";
    let (key, id) = ("toFixedString('p', 32)", "toFixedString('i', 32)");
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, tags, level, ins) \
             SELECT 30023, {key}, {START}, {id}, [['d', {address}]], 'full', {D} FROM numbers(7, 1)"
        ),
        format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT {START}, {id}, 100 + number, 'live', 0, toDateTime64({T}, 3), {D}, 30023 FROM numbers(2)"
        ),
        format!(
            "INSERT INTO current SELECT 30023, {key}, {address}, ({START} + 1, {id}), 2 FROM numbers(80000) \
             SETTINGS max_block_size = 2048, min_insert_block_size_bytes = 33554432"
        ),
        format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca) \
             SELECT 'e', substring({id}, 1, 32), toFixedString(toString(number), 32), '', {T} FROM numbers(10000)"
        ),
        format!(
            "INSERT INTO transitions (relay, created_at, id, at, session, state, ins) \
             VALUES (100, {START}, {id}, toDateTime64({T} + 7200, 3), 1, 'gone', {D})"
        ),
    ] {
        rig.ch(&sql).await;
    }
    relay_day(&rig).await;
    let store = limited(&rig, &memory(STATEMENT)).await;
    let session = Session::open(rig.job()).await.unwrap();
    let tables = monthly::tables().unwrap();
    let ran = monthly::run(rig.job_on(&store), &session, &tables, MONTH, ONE).await;
    let ran = ran.unwrap();
    assert!(ran.failed.is_empty(), "{:?}", ran.failed);
    let cells = "SELECT r1, r2, n FROM overlap ORDER BY r1, r2";
    let both = ["100 100 1", "100 101 1", "101 100 1", "101 101 1"];
    assert_eq!(rig.read(cells).await, both);
    assert_eq!(over_memory(&rig, STATEMENT).await, Vec::<String>::new());
    let causes = "SELECT concat(toString(relay), ' ', toString(cause)) FROM gone_causes(a = 0, b = 18446744073709551615, \
                  i = repeat('00', 32), j = repeat('ff', 32), d1 = 0, d2 = 65535)";
    let causes = store.clickhouse().query(causes).fetch_all::<String>().await;
    assert_eq!(causes.unwrap(), ["100 superseded"]);
}
