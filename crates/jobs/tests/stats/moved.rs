//! The tables after another relay map is loaded (docs/spec/statistics.md#moved): each one is as a rebuild makes it, and
//! only what the changed addresses touch is counted again.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;
use std::time::Duration;

use bigbrotr_jobs::stats::rebuild::{self, Removed};
use bigbrotr_store::ops::prune::Poorer;

use crate::rebuild::{months, moved, prune_before, rig, rows, trigger};
use crate::rig::{A, B, D, DAY, Ev, Numbers, ONE, Rig, T, after, hex32};
use crate::run::sent;

/// The tables that are sums over events.
const SUMS: [&str; 10] = [
    "arrival_spread",
    "author_relay",
    "relay_day",
    "relay_first",
    "relay_kind_month",
    "relay_lag",
    "relay_span",
    "replication",
    "restricted_served",
    "seen_day",
];
/// Those of them that count an event by the lists of its author.
const OF_LISTS: [&str; 2] = ["relay_lag", "relay_first"];
/// The other ones that count relays.
const OTHERS: [&str; 15] = [
    "author_dist",
    "coverage_month",
    "coverage_span",
    "deletion_compliance",
    "holder_month",
    "id_checks",
    "no_holder_left",
    "overlap",
    "relay_declared",
    "relay_list_stats",
    "relay_removal_month",
    "replication_month",
    "seen_only_here",
    "selective_absence",
    "selective_absence_author",
];

/// The numbers of `drawn_days`.
const SEED: u64 = 11;

/// The first insert day of the record, so that the spread of its arrivals is counted at `D`.
const FIRST: i32 = D - 8;

fn url(relay: u32) -> String {
    match relay {
        1 => A.to_owned(),
        2 => B.to_owned(),
        _ => format!("wss://r{relay}.example"),
    }
}

/// 900 events of ten authors on the insert days `FIRST` to `FIRST + 2`, dated in the 70 days before or on the day. Each is
/// on one or both of the relays 1 and 2, and one in ten beside that, or alone, on one or two of the relays 5 to 9: live, by
/// history, after AUTH or from an import, on its insert day or a later one. Each author changes the list of its write
/// relays, some of them twice in a day; one names the small relays, and an address that the registry does not have.
fn drawn() -> Vec<Ev> {
    let mut numbers = Numbers(7);
    let mut events = Vec::new();
    let author = |n: u64| hex32(0xa0, n);
    let second = |day: i32| u64::try_from(day).unwrap() * DAY;
    let mut draw = |of: &[u32]| {
        let n = numbers.below(u64::try_from(of.len()).unwrap());
        of[usize::try_from(n).unwrap()]
    };
    for n in 0..900_u64 {
        let ins = FIRST + i32::try_from(draw(&[0, 1, 2])).unwrap();
        let at = match draw(&[0, 1, 2]) {
            0 => second(ins) + u64::from(draw(&[1, 4_000, 40_000, 80_000])),
            _ => second(FIRST) - (n * 7_919 % 70) * DAY + n,
        };
        let kind = draw(&[1, 1, 1, 7, 6, 1059, 4, 30_023]);
        let of = author(u64::from(draw(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9])));
        let mut event = Ev::new(u16::try_from(kind).unwrap(), &of, at, &hex32(0xe0, n), ins);
        event.id = format!(
            "{:016x}{}",
            n.wrapping_mul(0x9e37_79b9_7f4a_7c15),
            &event.id[16..]
        );
        let big = draw(&[1, 2]);
        event.seen[0].relay = big;
        let mut relays = vec![];
        if draw(&[0, 1]) == 0 {
            relays.push(3 - big);
        }
        if n % 10 == 0 {
            relays.push(draw(&[5, 6, 7, 8, 9]));
            match draw(&[0, 1, 2]) {
                0 => relays.push(draw(&[5, 6, 7, 8, 9])),
                1 => event.seen[0].relay = draw(&[5, 6, 7, 8, 9]),
                _ => {}
            }
        }
        for relay in relays {
            let methods = [
                "live",
                "live",
                "live",
                "req",
                "neg",
                "live_auth",
                "req_auth",
                "import",
            ];
            let method = methods[usize::try_from(draw(&[0, 1, 2, 3, 4, 5, 6, 7])).unwrap()];
            let ins = ins.max(FIRST + i32::try_from(draw(&[0, 1, 2])).unwrap());
            let at = second(ins) + u64::from(draw(&[43_000, 43_201, 50_000, 60_000, 86_000]));
            event = event.seen(relay, method, at, ins);
        }
        events.push(event);
    }
    for n in 0..30_u64 {
        let ins = FIRST + i32::try_from(n % 3).unwrap();
        let at = second(FIRST) - 70 * DAY + n * 2 * DAY;
        let mut list = Ev::new(10_002, &author(n / 3), at, &hex32(0xc0, n), ins);
        let named: &[u32] = if n / 3 == 9 {
            &[1, 5, 6, 7, 8, 9, 12]
        } else {
            &[1, 2]
        };
        for &relay in named {
            if draw(&[0, 1]) == 0 {
                list = list.tag(&["r", &url(relay)]);
            }
        }
        events.push(list);
    }
    events
}

/// The rows of `tables` as a reader sees them.
async fn seen(rig: &Rig, tables: &[&'static str]) -> BTreeMap<&'static str, Vec<String>> {
    let mut all = BTreeMap::new();
    for &table in tables {
        all.insert(table, rows(rig, table).await);
    }
    all
}

/// The rows without the insert day of the run that wrote each of them.
fn of_one_day(
    all: BTreeMap<&'static str, Vec<String>>,
    last: i32,
) -> BTreeMap<&'static str, Vec<String>> {
    let of = |row: String| {
        let (row, _) = row.rsplit_once(' ').unwrap();
        (FIRST..last).fold(row.to_owned(), |row, day| {
            row.replace(&day.to_string(), &last.to_string())
        })
    };
    (all.into_iter())
        .map(|(table, rows)| (table, rows.into_iter().map(of).collect()))
        .collect()
}

async fn rebuilt(
    rig: &Rig,
    tables: &[&'static str],
    day: i32,
) -> BTreeMap<&'static str, Vec<String>> {
    let report = Box::pin(rebuild::run(
        rig.job(),
        tables,
        Removed::Keep,
        after(day),
        ONE,
    ));
    let report = rig.beside_collect(report).await.unwrap().unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    seen(rig, tables).await
}

// Property: after three relay maps and after three more, with aliases that join, part and join again, one of a relay that
// has an alias itself, one whose relay changes, and the map of before, every table that counts relays equals its rebuild,
// with none between the three. The sums are brought there by the events of the changed addresses; an address with no event
// at all moves none of them. A day that closes between the reload and the repair leaves those tables out and counts the
// others, and the day after the repair brings them forward. Source of truth: `rebuild::run`, whose rows the other tests
// compare with direct queries.
#[tokio::test]
async fn equals_a_rebuild() {
    let rig = rig().await;
    registry(&rig, 5..=10).await;
    rig.write(&drawn()).await;
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
         SELECT number + 1, [1, 2, 5, 6, 8][number % 5 + 1], 'anon', 'req', \
                concat('{{\"since\":', toString({T} - 5000000), ',\"until\":', toString({T} - 1000000), '}}'), \
                {T} - 5000000 + number * 1000, {T} - 1000000, {T} + number, {T} + number, 'ok' FROM numbers(10)"
    ))
    .await;
    rig.pg(&format!("UPDATE derived SET done_ins = {}", FIRST - 1))
        .await;
    rig.run(D + 2).await;
    months(&rig).await;
    let before = seen(&rig, &SUMS).await;
    assert!(before.values().all(|rows| !rows.is_empty()), "{before:?}");
    let differences = async |n: usize| sent(&rig, "relay_day[.]difference", n).await.len();

    let maps: [&[(u32, u32)]; 6] = [
        &[(5, 1)],
        &[(5, 5), (6, 7)],
        &[(6, 8), (7, 8)],
        &[(6, 6), (7, 6), (9, 2)],
        &[(5, 2), (9, 1), (3, 3)],
        &[(5, 5), (7, 7), (9, 9), (3, 1)],
    ];
    let mut day = D + 2;
    for (n, changes) in (1..).zip(maps) {
        rig.map(changes, n).await;
        if n == 4 {
            day += 1;
            let late = Ev::new(1, &hex32(0xa0, 1), T, &hex32(0xb0, 1), day).seen(7, "live", T, day);
            rig.write(&[late]).await;
            let days = rig.run(day).await.days;
            let done: Vec<&str> = (days.iter())
                .flat_map(|done| done.steps.iter().map(|step| step.0))
                .collect();
            assert!(done.contains(&"kind_day"));
            assert!(SUMS.iter().all(|table| !done.contains(table)), "{done:?}");
        }
        moved(&rig, day).await;
        let n = usize::try_from(n).unwrap();
        assert_eq!(differences(n).await, n);
        rig.run(day).await;
        if n.is_multiple_of(3) {
            let now = seen(&rig, &SUMS).await;
            assert_eq!(now, rebuilt(&rig, &SUMS, day).await, "the map {n}");
        }
    }
    // A month that no changed address touches keeps its last run.
    let now = of_one_day(seen(&rig, &OTHERS).await, day);
    assert_eq!(now, of_one_day(rebuilt(&rig, &OTHERS, day).await, day));

    // The relay 10 is in the registry alone.
    let epochs = "SELECT tbl, epoch FROM derived_state FINAL ORDER BY tbl";
    let stood = rig.read(epochs).await;
    rig.map(&[(10, 1)], 7).await;
    assert!(trigger(&rig, day).await.unwrap().failed.is_empty());
    let moved: Vec<String> = (rig.read(epochs).await.into_iter())
        .filter(|row| !stood.contains(row))
        .collect();
    assert!(
        !SUMS.iter().any(|table| moved
            .iter()
            .any(|row| row.starts_with(&format!("{table} ")))),
        "{moved:?}"
    );
    assert_eq!(differences(6).await, 6);
    assert_eq!(seen(&rig, &SUMS).await, rebuilt(&rig, &SUMS, day).await);
}

/// Writes the relays `relays` into the registry.
async fn registry(rig: &Rig, relays: RangeInclusive<u32>) {
    let relays: Vec<String> = relays
        .map(|relay| format!("({relay}, '{}', 'clearnet', {relay})", url(relay)))
        .collect();
    rig.ch(&format!(
        "INSERT INTO relays (id, url, network, host) VALUES {}",
        relays.join(", ")
    ))
    .await;
}

/// The small relays of `Drawn`.
pub(crate) async fn small_relays(rig: &Rig) {
    registry(rig, 5..=9).await;
}

/// The relay 5 is an alias of 1 from before the first day, or a relay of its own; beside it sixty events on the relay 2,
/// so that the events of a changed address are no large part of the record.
async fn five(alias: bool) -> Rig {
    let rig = rig().await;
    registry(&rig, 5..=5).await;
    if alias {
        rig.map(&[(5, 1)], 1).await;
        rig.pg("UPDATE derived SET canon = 1").await;
    }
    let others: Vec<Ev> = (0..60)
        .map(|n| on(2, &hex32(0xa9, 9), T - 15 * DAY, 100 + n))
        .collect();
    rig.write(&others).await;
    rig
}

/// The note `n` of `author` on `relay` alone, which arrived `n` seconds after the start of the day `D`.
fn on(relay: u32, author: &str, at: u64, n: u64) -> Ev {
    let mut event = Ev::new(1, author, at, &hex32(0xe0, n), D).arrives(T + n);
    event.seen[0].relay = relay;
    event
}

// Property: another map moves also the months in which the changed address has no sighting: a list that names it says
// what the author declared, and a horizon that an audit found on it holds for every copy of its relay. These months run
// again 30 days after their last run, and until then the table names them. Source of truth: `rebuild::run`,
// and the one author and the one horizon written here.
#[tokio::test]
async fn months_without_a_sighting() {
    let rig = five(false).await;
    let author = hex32(0xa1, 1);
    let october = T - 60 * DAY;
    rig.write(&[
        Ev::new(10_002, &author, october - 10 * DAY, &hex32(0xc0, 1), D).tag(&["r", &url(5)]),
        on(1, &author, october, 1),
        on(5, &author, T, 2),
    ])
    .await;
    rig.ch(&format!(
        "INSERT INTO retention (relay, at, t_from, t_min, session, ins) \
         VALUES (5, toDateTime64({}, 3, 'UTC'), 0, {}, 1, {D})",
        T + DAY - 60,
        T - 30 * DAY
    ))
    .await;
    rig.run(D).await;
    months(&rig).await;
    rig.map(&[(5, 1)], 1).await;
    moved(&rig, D).await;
    let canon = "SELECT DISTINCT canon, moved_months != [] FROM derived_state FINAL \
                 WHERE tbl IN ('seen_only_here', 'no_holder_left', 'replication_month', 'deletion_compliance')";
    assert_eq!(rig.read(canon).await, ["1 1"]);

    rig.run(D + 30).await;
    months(&rig).await;
    assert_eq!(rig.read(canon).await, ["1 0"]);
    let counts = async || {
        let mut all = Vec::new();
        for sql in [
            "SELECT month, relay, declared, sum(n) FROM seen_only_here GROUP BY ALL ORDER BY ALL",
            "SELECT month, kind, sum(events), sum(not_audited), sum(caused), sum(none_left) FROM no_holder_left \
             GROUP BY ALL ORDER BY ALL",
            "SELECT * EXCEPT (as_of, n), sum(n) FROM replication_month GROUP BY ALL ORDER BY ALL",
        ] {
            all.push(rig.read(sql).await);
        }
        all
    };
    let now = counts().await;
    assert!(now[0].contains(&"202610 1 yes 1".to_owned()), "{now:?}");
    assert!(now[1].contains(&"202610 1 1 0 1 0".to_owned()), "{now:?}");
    rebuilt(&rig, &OTHERS, D + 30).await;
    assert_eq!(now, counts().await);
}

// Property: after a removal of whole months an alias that becomes a relay of its own takes with it what it had there, in
// the two tables whose rows name no month: after any map they are built again. Source of truth: `rebuild::run`.
#[tokio::test]
async fn a_parted_alias_after_a_removal() {
    let rig = five(true).await;
    let author = hex32(0xa1, 1);
    rig.write(&[
        on(5, &author, T - 80 * DAY, 1),
        on(1, &author, T - 20 * DAY, 2),
        on(5, &author, T - 19 * DAY, 3),
        on(1, &author, T - 18 * DAY, 4),
    ])
    .await;
    rig.run(D).await;
    months(&rig).await;
    prune_before(&rig, "2026-10").await;
    rig.map(&[(5, 5)], 2).await;
    moved(&rig, D).await;
    assert_eq!(seen(&rig, &SUMS).await, rebuilt(&rig, &SUMS, D).await);
}

// Property: a relay that takes in an address counts an event of both from the first insert day of the two, so its first
// time can move forward. Source of truth: `rebuild::run`.
#[tokio::test]
async fn the_time_of_a_row_written_after_midnight() {
    let rig = five(false).await;
    // It came to the relay 1 first, and that row was written after midnight.
    let mut event = on(1, &hex32(0xa1, 1), T, DAY - 2).seen(5, "live", T + DAY - 1, D);
    event.seen[0].ins = D + 1;
    rig.write(&[event]).await;
    rig.run(D + 1).await;
    rig.map(&[(5, 1)], 1).await;
    moved(&rig, D + 1).await;
    assert_eq!(sent(&rig, "relay_day[.]difference", 1).await.len(), 1);
    assert_eq!(seen(&rig, &SUMS).await, rebuilt(&rig, &SUMS, D + 1).await);
}

// Property (race): a removal that begins between the count by the map before and the one by the loaded map takes
// nothing from a table: the repair puts nothing in place, and the next one counts as after the removal. Source of truth:
// the pairs per month before it; docs/spec/data.md#prune, "a removal writes its row first".
#[tokio::test]
async fn a_removal_beside_the_repair() {
    let rig = five(false).await;
    let author = hex32(0xa1, 1);
    let events = [
        on(5, &author, T - 60 * DAY, 1),
        on(5, &author, T - 20 * DAY, 2),
    ];
    rig.write(&events).await;
    rig.run(D).await;
    let counted =
        "SELECT toYYYYMM(day), sum(n), sum(readded) FROM relay_day FINAL GROUP BY 1 ORDER BY 1";
    let before = rig.read(counted).await;
    rig.map(&[(5, 1)], 1).await;
    let removal = async {
        let is_counted = "SELECT count() FROM system.tables \
                          WHERE database = currentDatabase() AND name = 'relay_day_was'";
        while rig.read(is_counted).await != ["1"] {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        rig.ch(
            "INSERT INTO prune_log VALUES \
             (1, now64(3), 'months', '[202610]', ['events', 'sightings'], 'running', 1, 0, now64(3))",
        )
        .await;
    };
    let (report, ()) = tokio::join!(trigger(&rig, D), removal);
    assert!(report.is_none_or(|report| report.failed.is_empty()));
    assert_eq!(rig.read(counted).await, before);
}

// Property: a month in which the changed address has 1% of the pairs runs again at once, and one in which it has less
// waits until 30 days after its last run; the table names it until then. Source of truth: the events written here, 1 of
// 100 in October and 1 of 101 in September.
#[tokio::test]
async fn one_percent_of_a_month() {
    let rig = five(false).await;
    let author = hex32(0xa1, 1);
    let mut events = Vec::new();
    for (month, others) in [(T - 60 * DAY, 99), (T - 80 * DAY, 100)] {
        let n = 1_000 * others;
        events.push(on(5, &author, month, n));
        events.extend((1..=others).map(|i| on(2, &author, month, n + i).arrives(T + i)));
    }
    rig.write(&events).await;
    rig.run(D).await;
    months(&rig).await;
    rig.map(&[(5, 1)], 1).await;
    moved(&rig, D).await;
    let relays = "SELECT month, arraySort(groupUniqArray(relay)) FROM seen_only_here WHERE month < 202611 \
                  GROUP BY month ORDER BY month";
    let canon = "SELECT canon, moved_months FROM derived_state FINAL WHERE tbl = 'seen_only_here'";
    assert_eq!(rig.read(relays).await, ["202609 [2,5]", "202610 [1,2]"]);
    assert_eq!(rig.read(canon).await, ["1 [202609]"]);
    for (day, september, version) in [(D + 29, "[2,5]", "1 [202609]"), (D + 30, "[1,2]", "1 []")] {
        rig.run(day).await;
        months(&rig).await;
        assert_eq!(rig.read(relays).await[0], format!("202609 {september}"));
        assert_eq!(rig.read(canon).await, [version]);
    }
}

// Property: a list that comes after an event of its author, as each one that history brings, says nothing of it, on the
// day, after another map and in a rebuild: the copy of the other author stays with the relay that an alias leaves. Source
// of truth: `rebuild::run`, and the two events written here.
#[tokio::test]
async fn a_list_that_came_later() {
    let rig = five(true).await;
    let [x, y] = [hex32(0xa1, 1), hex32(0xa2, 2)];
    let list = |author: &str, of: u32, n: u64, ins: i32| {
        Ev::new(10_002, author, T - 10 * DAY, &hex32(0xc0, n), ins).tag(&["r", &url(of)])
    };
    rig.write(&[on(5, &x, T, 1), on(1, &y, T, 2), list(&y, 1, 1, D)])
        .await;
    rig.run(D).await;
    rebuilt(&rig, &OF_LISTS, D).await;
    rig.write(&[list(&x, 5, 2, D + 1)]).await;
    rig.run(D + 1).await;
    rig.map(&[(5, 5)], 2).await;
    moved(&rig, D + 1).await;
    assert_eq!(sent(&rig, "relay_first[.]difference", 1).await.len(), 1);
    assert_eq!(seen(&rig, &SUMS).await, rebuilt(&rig, &SUMS, D + 1).await);
}

// Property: a list that a prune lowered to `meta` after its events were counted says no more what these events were
// counted by, so the next map builds the two tables of declared relays again whole. Source of truth: `rebuild::run`.
#[tokio::test]
async fn a_list_that_lost_its_relays() {
    let rig = five(true).await;
    let author = hex32(0xa1, 1);
    let list = Ev::new(10_002, &author, T - 10 * DAY, &hex32(0xc0, 1), D).tag(&["r", &url(5)]);
    let id = hex::decode(&list.id).unwrap().try_into().unwrap();
    rig.write(&[list, on(5, &author, T, 1), on(1, &author, T - 20 * DAY, 2)])
        .await;
    rig.run(D).await;
    rebuilt(&rig, &OF_LISTS, D).await;
    rig.db
        .lower_to(&[bigbrotr_core::EventId(id)], Poorer::Meta)
        .await;
    rig.ch(
        "INSERT INTO prune_log VALUES (7, now64(3), 'level', '{\"marked\":true,\"to\":\"meta\"}', ['events'], \
         'done', 3, 1, now64(3))",
    )
    .await;
    trigger(&rig, D).await.unwrap();
    rig.map(&[(5, 5)], 2).await;
    moved(&rig, D).await;
    assert!(seen(&rig, &OF_LISTS).await["relay_lag"].is_empty());
    assert_eq!(seen(&rig, &SUMS).await, rebuilt(&rig, &SUMS, D).await);
}

// Property: the tables that a repair made for itself and that a kill left are gone after the next run of the day job, and
// no other table is. Source of truth: the names of the tables before.
#[tokio::test]
async fn what_a_kill_left_goes() {
    const NAMES: &str =
        "SELECT name FROM system.tables WHERE database = currentDatabase() ORDER BY name";
    let rig = five(true).await;
    rig.write(&[on(5, &hex32(0xa1, 1), T, 1)]).await;
    rig.run(D).await;
    let before = rig.read(NAMES).await;
    for (name, like) in [
        ("relay_day_was", "relay_day"),
        ("relay_span_now", "relay_span"),
        ("sightings_part", "sightings"),
        ("events_part", "events"),
        ("events_slice", "events"),
    ] {
        let sql = format!("CREATE TABLE {name} AS {like}");
        rig.db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let sql = "CREATE DICTIONARY canon_was (relay UInt64, canonical UInt32) PRIMARY KEY relay SOURCE(NULL()) \
               LAYOUT(HASHED()) LIFETIME(0)";
    rig.db.clickhouse().query(sql).execute().await.unwrap();
    rig.run(D + 1).await;
    let of_a_repair = |name: &String| before.contains(name) || !name.ends_with("_slice");
    let after: Vec<String> = rig.read(NAMES).await;
    let after: Vec<&String> = after.iter().filter(|name| of_a_repair(name)).collect();
    assert_eq!(after, before.iter().collect::<Vec<_>>());
    assert!(!rig.read(NAMES).await.contains(&"events_slice".to_owned()));
}
/// An author of the drawn days. `author_relay` knows one by the first 8 bytes of the key.
fn one_of_eight(n: u64) -> String {
    hex32(0xa0 + u8::try_from(n).unwrap(), n)
}

/// The days of `drawn_days`: notes and lists of eight authors, with what a repair could count otherwise than a rebuild. A
/// note is dated in the hundred days before its insert day or on that day, and it is on one or two of the relays 1 and 2,
/// or on one or two of the small ones too; a live row that came in the last seconds of a day can be written after
/// midnight. The list of an author comes on a day of its own, often after the notes that it says something of.
pub(crate) struct Drawn {
    numbers: Numbers,
    n: u64,
}

impl Drawn {
    pub(crate) fn new(seed: u64) -> Drawn {
        Drawn {
            numbers: Numbers(seed),
            n: 0,
        }
    }

    fn of<T: Copy>(&mut self, of: &[T]) -> T {
        let n = self.numbers.below(u64::try_from(of.len()).unwrap());
        of[usize::try_from(n).unwrap()]
    }

    pub(crate) fn day(&mut self, day: i32) -> Vec<Ev> {
        const METHODS: [&str; 7] = ["live", "live", "live", "req", "neg", "live_auth", "import"];
        const SMALL: [u32; 5] = [5, 6, 7, 8, 9];
        let start = u64::try_from(day).unwrap() * DAY;
        let mut events = Vec::new();
        for _ in 0..200 {
            self.n += 1;
            let at = match self.of(&[0, 1, 2]) {
                0 => start + self.of(&[1, 4_000, 40_000]),
                _ => start - self.numbers.below(100) * DAY - self.n,
            };
            let author = one_of_eight(self.numbers.below(8));
            let id = self.numbers.id();
            let kind = self.of(&[1, 1, 1, 7, 6, 1059, 4, 30_023]);
            let mut event = Ev::new(kind, &author, at, &id, day);
            let big = self.of(&[1, 2]);
            event.seen[0].relay = big;
            let mut relays = Vec::new();
            if self.of(&[true, false]) {
                relays.push(3 - big);
            }
            if self.n.is_multiple_of(9) {
                relays.push(self.of(&SMALL));
                match self.of(&[0, 1, 2]) {
                    0 => relays.push(self.of(&SMALL)),
                    1 => event.seen[0].relay = self.of(&SMALL),
                    _ => {}
                }
            }
            for relay in relays {
                let method = self.of(&METHODS);
                let (second, ins) = self.of(&[
                    (43_201, day),
                    (50_000, day),
                    (86_399, day),
                    (86_399, day + 1),
                ]);
                event = event.seen(relay, method, start + second, ins);
            }
            events.push(event);
        }
        for _ in 0..4 {
            self.n += 1;
            let author = one_of_eight(self.numbers.below(8));
            let at = start - self.numbers.below(100) * DAY;
            let mut list = Ev::new(10_002, &author, at, &self.numbers.id(), day);
            for relay in [1, 2, 5, 6, 7, 8, 9] {
                if self.of(&[true, false]) {
                    list = list.tag(&["r", &url(relay)]);
                }
            }
            events.push(list);
        }
        events
    }
}

// Property: on days that each closed alone, as those of an installation, with lists that came after the notes of their
// authors, rows written after midnight, months with no sighting of a changed address, a horizon and a request to vanish on
// a small relay, and a removal of whole months in the middle, every table that counts relays equals its rebuild after each
// of two relay maps, where an alias parts and other addresses join. The monthly tables do so once their months ran, 30 days
// later, and the spread of the arrivals after two more maps, the second one after another removal. Source of truth:
// `rebuild::run`, whose rows the other tests compare with direct queries.
#[tokio::test]
async fn drawn_days() {
    let rig = five(true).await;
    registry(&rig, 6..=9).await;
    let mut drawn = Drawn::new(SEED);
    // On the relay 6: a horizon of the second day, and a request to vanish of the last one.
    rig.ch(&format!(
        "INSERT INTO retention (relay, at, t_from, t_min, session, ins) \
         VALUES (6, toDateTime64({}, 3, 'UTC'), 0, {}, 1, {})",
        T + 2 * DAY - 60,
        T - 40 * DAY,
        D + 1
    ))
    .await;
    let vanish = Ev::new(62, &one_of_eight(3), T - 5 * DAY, &hex32(0xc2, 1), D + 4);
    rig.write(&[vanish.tag(&["relay", &url(6)])]).await;
    let mut day = D - 1;
    for (version, map) in [(2, [(5, 5), (6, 2), (8, 1)]), (3, [(6, 6), (7, 2), (9, 1)])] {
        for _ in 0..2 {
            day += 1;
            rig.write(&drawn.day(day)).await;
            rig.run(day).await;
        }
        if version == 2 {
            // The rows written after the last midnight are of a day that is not closed.
            months(&rig).await;
            // As in an installation, whose first tables a rebuild makes.
            rebuilt(&rig, &OF_LISTS, day).await;
        } else {
            // They are counted here, for a month with less than 1% of new pairs does not run again.
            day += 1;
            rig.run(day).await;
            prune_before(&rig, "2026-10").await;
        }
        rig.map(&map, version).await;
        moved(&rig, day).await;
        let now = seen(&rig, &SUMS).await;
        let rebuilt = rebuilt(&rig, &SUMS, day).await;
        for (table, rows) in now {
            assert_eq!(rows, rebuilt[table], "{table}, the map {version}");
        }
    }
    let day = day + 30;
    let start = u64::try_from(day).unwrap() * DAY;
    let others: Vec<Ev> = (0..4_000)
        .map(|n| Ev::new(1, &hex32(0xa9, 9), start, &hex32(0xe1, n), day).arrives(start + n))
        .collect();
    rig.write(&others).await;
    rig.run(day).await;
    months(&rig).await;
    let now = of_one_day(seen(&rig, &OTHERS).await, day);
    let rebuilt = of_one_day(rebuilt(&rig, &OTHERS, day).await, day);
    for (table, rows) in now {
        assert_eq!(rows, rebuilt[table], "{table}");
    }

    // The spread of the arrivals is counted 8 days after them, so only now a map can move it; then whole months go.
    for (version, map) in [(4, [(5, 1), (6, 1), (8, 8)]), (5, [(5, 5), (6, 7), (9, 9)])] {
        if version == 5 {
            prune_before(&rig, "2026-11").await;
        }
        rig.map(&map, version).await;
        moved(&rig, day).await;
        let now = seen(&rig, &SUMS).await;
        assert!(now.values().all(|rows| !rows.is_empty()), "{now:?}");
        let rebuilt = crate::moved::rebuilt(&rig, &SUMS, day).await;
        for (table, rows) in now {
            assert_eq!(rows, rebuilt[table], "{table}, the map {version}");
        }
    }
    // The eight authors have most of the events up to the day of the others, and a list of each names a changed address:
    // so the first two maps leave the tables of the lists alone to a rebuild.
    let differences = async |table: &str, n: usize| {
        let sent = sent(&rig, &format!("{table}[.]difference"), n).await;
        sent.len()
    };
    assert_eq!(differences("relay_day", 4).await, 4);
    assert_eq!(differences("relay_lag", 2).await, 2);
    assert_eq!(differences("relay_first", 2).await, 2);
}
