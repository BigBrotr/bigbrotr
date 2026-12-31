//! The tables after another relay map is loaded (docs/spec/statistics.md#moved): each one is as a rebuild makes it, and
//! only what the changed addresses touch is counted again.

use std::collections::BTreeMap;
use std::num::NonZeroU16;
use std::time::Duration;

use bigbrotr_jobs::stats::failed;
use bigbrotr_jobs::stats::rebuild::{self, Removed};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::ops::prune::{self, Action, Month, Poorer};

use crate::coverage::{Walk, walks};
use crate::delays::{LAGS, LAGS_DIRECT};
use crate::first;
use crate::horizons::STATEMENT;
use crate::overlap;
use crate::rebuild::{months_of, prune_before, rig, rows, trigger};
use crate::rig::{A, B, D, DAY, Ev, Numbers, ONE, Rig, T, after, hex32};
use crate::run::{limited, memory, sent};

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

/// What the sums read beside the events.
const READ_BY_SUMS: [&str; 1] = ["write_relay_span"];
/// What the others read beside the record.
const READ_BY_OTHERS: [&str; 9] = [
    "author_counts",
    "author_day",
    "author_kind",
    "author_relay",
    "current",
    "deletion",
    "list_span",
    "relay_day",
    "write_relay_span",
];

/// The numbers of the drawn days.
const SEED: u64 = 11;

/// The first insert day of the record, so that the spread of its arrivals is counted at `D`.
const FIRST: i32 = D - 8;

/// An insert day after every one of the tests.
const NEVER: i32 = 60_000;

fn url(relay: u32) -> String {
    match relay {
        1 => A.to_owned(),
        2 => B.to_owned(),
        _ => format!("wss://r{relay}.example"),
    }
}

/// 900 events of ten authors on the insert days `FIRST` to `FIRST + 2`, dated in the `span` days before or on the day.
/// Each is on one or both of the relays 1 and 2, and one in ten beside that, or alone, on one or two of the relays 5 to
/// 9: live, by history, after AUTH or from an import, on its insert day or a later one. With a span of 40 none on these
/// five is of October. Each author changes the list of its write relays, some of them twice in a day; one names the
/// small relays, and an address that the registry does not have.
fn drawn(span: u64) -> Vec<Ev> {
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
            _ => second(FIRST) - (n * 7_919 % span) * DAY + n,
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
        let at = second(FIRST) - span * DAY + n * DAY;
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

/// Six relays of their own beside those of the rig.
pub(crate) async fn registry(rig: &Rig) {
    let relays = [5, 6, 7, 8, 9, 10]
        .map(|relay: u32| format!("({relay}, '{}', 'clearnet', {relay})", url(relay)));
    rig.ch(&format!(
        "INSERT INTO relays (id, url, network, host) VALUES {}",
        relays.join(", ")
    ))
    .await;
}

/// Leaves the jobs no work but for the tables of `of`: every other one has the days up to one that never comes.
pub(crate) async fn only(rig: &Rig, of: &[&[&str]]) {
    rig.pg(&format!(
        "UPDATE derived SET done_ins = {NEVER} WHERE tbl NOT IN ('{}')",
        of.concat().join("', '")
    ))
    .await;
}

/// Loads another relay map, by which the tables that `only` left out count from now on, for they have no row.
async fn map(rig: &Rig, changes: &[(u32, u32)], version: u32) {
    rig.map(changes, version).await;
    rig.pg(&format!(
        "UPDATE derived SET canon = {version} WHERE done_ins = {NEVER}"
    ))
    .await;
}

/// What `maintain` does after another relay map is loaded, but for the months that are due.
async fn repaired(rig: &Rig, day: i32) {
    let report = trigger(rig, day).await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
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

/// The maps after the one of `rig`, of which 3 is an alias of 1: aliases that join, part and join again, one of a relay
/// that has an alias itself, one whose relay changes, and one that comes back to the relay of before.
const MAPS: [&[(u32, u32)]; 3] = [
    &[(5, 1), (6, 7), (9, 2)],
    &[(5, 5), (6, 8), (7, 8), (9, 1), (3, 3)],
    &[(5, 2), (6, 6), (7, 6), (9, 9), (3, 1)],
];

// Property: after two relay maps, with no rebuild between them, and after one more every sum over events equals its
// rebuild. The sums are brought there by the events of the changed addresses; an address with no event at all moves
// none of them. A day that closes between the reload and the repair leaves those tables out and counts the others, and
// the day after the repair brings them forward. Source of truth: `rebuild::run`, whose rows the other tests compare
// with direct queries.
#[tokio::test]
async fn equals_a_rebuild() {
    let rig = rig().await;
    registry(&rig).await;
    rig.write(&drawn(30)).await;
    rig.pg(&format!("UPDATE derived SET done_ins = {}", FIRST - 1))
        .await;
    only(&rig, &[&SUMS, &READ_BY_SUMS, &["kind_day"]]).await;
    let mut day = D + 2;
    rig.run(day).await;
    let before = seen(&rig, &SUMS).await;
    assert!(before.values().all(|rows| !rows.is_empty()), "{before:?}");
    let differences = async |n: usize| sent(&rig, "relay_day[.]difference", n).await.len();

    for (n, changes) in (1..).zip(MAPS) {
        map(&rig, changes, n).await;
        if n == 3 {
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
        repaired(&rig, day).await;
        let n = usize::try_from(n).unwrap();
        assert_eq!(differences(n).await, n);
        if n == 2 {
            let now = seen(&rig, &SUMS).await;
            assert_eq!(now, rebuilt(&rig, &SUMS, day).await);
        }
        if n == 3 {
            rig.run(day).await;
        }
    }

    // The relay 10 is in the registry alone.
    let now = seen(&rig, &SUMS).await;
    let epochs = "SELECT tbl, epoch FROM derived_state FINAL ORDER BY tbl";
    let stood = rig.read(epochs).await;
    map(&rig, &[(10, 1)], 4).await;
    repaired(&rig, day).await;
    let moved: Vec<String> = (rig.read(epochs).await.into_iter())
        .filter(|row| !stood.contains(row))
        .collect();
    assert!(
        !SUMS.iter().any(|table| moved
            .iter()
            .any(|row| row.starts_with(&format!("{table} ")))),
        "{moved:?}"
    );
    assert_eq!(differences(3).await, 3);
    assert_eq!(now, rebuilt(&rig, &SUMS, day).await);
}

// Property: a repair counts by the map that is loaded, also when a newer version is written and not loaded yet, as a kill
// between the two leaves it. Here the newer one takes back the only change of the loaded one: a repair that read it would
// find nothing to move. Source of truth: `rebuild::run`, which counts by the loaded map.
#[tokio::test]
async fn a_version_that_is_not_loaded_moves_nothing() {
    let rig = rig().await;
    registry(&rig).await;
    rig.write(&drawn(30)).await;
    rig.pg(&format!("UPDATE derived SET done_ins = {}", FIRST - 1))
        .await;
    only(&rig, &[&SUMS, &READ_BY_SUMS]).await;
    let day = D + 2;
    rig.run(day).await;
    let before = seen(&rig, &SUMS).await;
    map(&rig, &[(5, 1)], 1).await;
    rig.ch("INSERT INTO relay_canon VALUES (5, 5, 2, now64(3), 'operator')")
        .await;
    repaired(&rig, day).await;
    let now = seen(&rig, &SUMS).await;
    assert_ne!(now, before);
    assert_eq!(now, rebuilt(&rig, &SUMS, day).await);
}

// Property: so does every other table that counts relays, and a month that no changed address touches keeps its last
// run. Source of truth: as above.
#[tokio::test]
async fn the_other_tables_equal_a_rebuild() {
    let rig = rig().await;
    registry(&rig).await;
    rig.write(&drawn(40)).await;
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
         SELECT number + 1, [1, 2, 5, 6, 8][number % 5 + 1], 'anon', 'req', \
                concat('{{\"since\":', toString({T} - 5000000), ',\"until\":', toString({T} - 1000000), '}}'), \
                {T} - 5000000 + number * 1000, {T} - 1000000, {T} + number, {T} + number, 'ok' FROM numbers(10)"
    ))
    .await;
    rig.pg(&format!("UPDATE derived SET done_ins = {}", FIRST - 1))
        .await;
    only(&rig, &[&OTHERS, &READ_BY_OTHERS]).await;
    let months = async || months_of(&rig, |table| OTHERS.contains(&table)).await;
    let day = D + 2;
    rig.run(day).await;
    months().await;
    for (n, changes) in (1..).zip(&MAPS[..2]) {
        map(&rig, changes, n).await;
        repaired(&rig, day).await;
        months().await;
    }
    let now = of_one_day(seen(&rig, &OTHERS).await, day);
    assert_eq!(now, of_one_day(rebuilt(&rig, &OTHERS, day).await, day));
}

/// The relay 5 is an alias of 1 from before the first day, or a relay of its own; beside it sixty events on the relay
/// 2, so that the events of a changed address are no large part of the record. The jobs have work for the tables of
/// `of` alone.
async fn five(alias: bool, of: &[&[&str]]) -> Rig {
    let rig = rig().await;
    registry(&rig).await;
    only(&rig, of).await;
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
    const COUNTED: [&str; 4] = [
        "seen_only_here",
        "no_holder_left",
        "replication_month",
        "deletion_compliance",
    ];
    // `overlap` gives the groups of relays that `replication_month` reads.
    let read = ["deletion", "overlap", "relay_day", "write_relay_span"];
    let rig = five(false, &[&COUNTED, &read]).await;
    let months =
        async || months_of(&rig, |table| table == "overlap" || COUNTED.contains(&table)).await;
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
    months().await;
    map(&rig, &[(5, 1)], 1).await;
    repaired(&rig, D).await;
    months().await;
    let canon = format!(
        "SELECT DISTINCT canon, moved_months != [] FROM derived_state FINAL WHERE tbl IN ('{}')",
        COUNTED.join("', '")
    );
    assert_eq!(rig.read(&canon).await, ["1 1"]);

    rig.run(D + 30).await;
    months().await;
    assert_eq!(rig.read(&canon).await, ["1 0"]);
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
    rebuilt(&rig, &COUNTED, D + 30).await;
    assert_eq!(now, counts().await);
}

// Property: after a removal of whole months an alias that becomes a relay of its own takes with it what it had there,
// in the two tables whose rows name no month: after any map they are built again. Source of truth: `rebuild::run`.
#[tokio::test]
async fn a_parted_alias_after_a_removal() {
    let rig = five(true, &[&SUMS, &READ_BY_SUMS]).await;
    let author = hex32(0xa1, 1);
    rig.write(&[
        on(5, &author, T - 80 * DAY, 1),
        on(1, &author, T - 20 * DAY, 2),
        on(5, &author, T - 19 * DAY, 3),
        on(1, &author, T - 18 * DAY, 4),
    ])
    .await;
    rig.run(D).await;
    prune_before(&rig, "2026-10").await;
    map(&rig, &[(5, 5)], 2).await;
    repaired(&rig, D).await;
    assert_eq!(seen(&rig, &SUMS).await, rebuilt(&rig, &SUMS, D).await);
}

// Property: an address that was an alias and is a relay again is covered where its own sessions read, and nowhere else: not
// in the time in which its target alone was asked, though it counted as covered with it while it was the alias. Its
// next session covers what that one asked. The target keeps what it read, less what only the address read. Source of
// truth: the windows as written here.
#[tokio::test]
async fn a_parted_alias_is_covered_by_its_own_sessions() {
    let rig = five(true, &[&["coverage_month", "coverage_span"]]).await;
    let [first, second, third] = [T - 40 * DAY, T - 30 * DAY, T - 10 * DAY];
    // The relay 5 was asked before it became the alias of 1; then 1 alone was asked.
    walks(
        &rig,
        1,
        &[Walk::ok(5, (first, second)), Walk::ok(1, (second, third))],
    )
    .await;
    rig.run(D).await;
    let covered = async || {
        rig.read(
            "SELECT relay, s.1, s.2 FROM coverage_span FINAL ARRAY JOIN spans AS s ORDER BY ALL",
        )
        .await
    };
    let of = |relay: u32, from: u64, to: u64| format!("{relay} {from} {to}");
    assert_eq!(covered().await, [of(1, first, third)]);
    map(&rig, &[(5, 5)], 2).await;
    repaired(&rig, D).await;
    let own = [of(1, second, third), of(5, first, second)];
    assert_eq!(covered().await, own);
    let next = Walk {
        day: D + 1,
        ..Walk::ok(5, (third, T))
    };
    walks(&rig, 3, &[next]).await;
    rig.run(D + 1).await;
    let [target, before] = own;
    assert_eq!(covered().await, [target, before, of(5, third, T)]);
}

// Property: a relay that takes in an address counts an event of both from the first insert day of the two, so its first
// time can move forward. Source of truth: `rebuild::run`.
#[tokio::test]
async fn the_time_of_a_row_written_after_midnight() {
    let rig = five(false, &[&SUMS, &READ_BY_SUMS]).await;
    // It came to the relay 1 first, and that row was written after midnight.
    let mut event = on(1, &hex32(0xa1, 1), T, DAY - 2).seen(5, "live", T + DAY - 1, D);
    event.seen[0].ins = D + 1;
    rig.write(&[event]).await;
    rig.run(D + 1).await;
    map(&rig, &[(5, 1)], 1).await;
    repaired(&rig, D + 1).await;
    assert_eq!(sent(&rig, "relay_day[.]difference", 1).await.len(), 1);
    assert_eq!(seen(&rig, &SUMS).await, rebuilt(&rig, &SUMS, D + 1).await);
}

// Property (race): a removal that begins between the count by the map before and the one by the loaded map takes
// nothing from a table: the repair puts nothing in place, and the next one counts as after the removal. Source of
// truth: the pairs per month before it; docs/spec/data.md#prune, "a removal writes its row first".
#[tokio::test]
async fn a_removal_beside_the_repair() {
    let rig = five(false, &[&SUMS, &READ_BY_SUMS]).await;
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
    map(&rig, &[(5, 1)], 1).await;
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
// waits until 30 days after its last run; the table names it until then. Source of truth: the events
// written here, 1 of 100 in October and 1 of 101 in September.
#[tokio::test]
async fn one_percent_of_a_month() {
    let rig = five(
        false,
        &[&["seen_only_here", "relay_day", "write_relay_span"]],
    )
    .await;
    let months = async || months_of(&rig, |table| table == "seen_only_here").await;
    let author = hex32(0xa1, 1);
    let mut events = Vec::new();
    for (month, others) in [(T - 60 * DAY, 99), (T - 80 * DAY, 100)] {
        let n = 1_000 * others;
        events.push(on(5, &author, month, n));
        events.extend((1..=others).map(|i| on(2, &author, month, n + i).arrives(T + i)));
    }
    rig.write(&events).await;
    rig.run(D).await;
    months().await;
    map(&rig, &[(5, 1)], 1).await;
    repaired(&rig, D).await;
    months().await;
    let relays = "SELECT month, arraySort(groupUniqArray(relay)) FROM seen_only_here WHERE month < 202611 \
                  GROUP BY month ORDER BY month";
    let canon = "SELECT canon, moved_months FROM derived_state FINAL WHERE tbl = 'seen_only_here'";
    assert_eq!(rig.read(relays).await, ["202609 [2,5]", "202610 [1,2]"]);
    assert_eq!(rig.read(canon).await, ["1 [202609]"]);
    for (day, september, version) in [(D + 29, "[2,5]", "1 [202609]"), (D + 30, "[1,2]", "1 []")] {
        rig.run(day).await;
        months().await;
        assert_eq!(rig.read(relays).await[0], format!("202609 {september}"));
        assert_eq!(rig.read(canon).await, [version]);
    }
}

// Property: a list that comes after an event of its author, as each one that history brings, says nothing of it, on the
// day, after another map and in a rebuild: the copy of the other author stays with the relay that an alias leaves.
// Source of truth: `rebuild::run`, and the two events written here.
#[tokio::test]
async fn a_list_that_came_later() {
    let rig = five(true, &[&SUMS, &READ_BY_SUMS]).await;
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
    map(&rig, &[(5, 5)], 2).await;
    repaired(&rig, D + 1).await;
    assert_eq!(sent(&rig, "relay_first[.]difference", 1).await.len(), 1);
    assert_eq!(seen(&rig, &SUMS).await, rebuilt(&rig, &SUMS, D + 1).await);
}

// Property: a list that a prune lowered to `meta` after its events were counted says no more what these events were
// counted by, so the next map builds the two tables of declared relays again whole. Source of truth: `rebuild::run`.
#[tokio::test]
async fn a_list_that_lost_its_relays() {
    let rig = five(true, &[&SUMS, &READ_BY_SUMS]).await;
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
    map(&rig, &[(5, 5)], 2).await;
    repaired(&rig, D).await;
    assert!(seen(&rig, &OF_LISTS).await["relay_lag"].is_empty());
    assert_eq!(seen(&rig, &SUMS).await, rebuilt(&rig, &SUMS, D).await);
}

// Property: so it does when the lists lost rows and wait for their rebuild, as after a part of them that was broken: the map
// that comes before it moves no event by lists that are not there. Source of truth: `rebuild::run`.
#[tokio::test]
async fn lists_that_wait_for_their_rebuild() {
    let rig = five(true, &[&SUMS, &READ_BY_SUMS]).await;
    let author = hex32(0xa1, 1);
    let list = Ev::new(10_002, &author, T - 10 * DAY, &hex32(0xc0, 1), D).tag(&["r", &url(5)]);
    rig.write(&[list, on(5, &author, T, 1)]).await;
    rig.run(D).await;
    rebuilt(&rig, &OF_LISTS, D).await;
    rig.ch("TRUNCATE TABLE write_relay_span").await;
    rig.checkpoint("write_relay_span", D, "rebuilding").await;
    map(&rig, &[(5, 5)], 2).await;
    repaired(&rig, D).await;
    assert_eq!(seen(&rig, &SUMS).await, rebuilt(&rig, &SUMS, D).await);
}

// Property: so it does when an import is undone and another map comes before the rebuild that this queued: what the tables
// have of the import is in the record no more, so no difference takes it out. Source of truth: `rebuild::run`.
#[tokio::test]
async fn an_undone_import_before_the_map() {
    let rig = five(true, &[&SUMS, &READ_BY_SUMS]).await;
    rig.db.make_views().await;
    let author = hex32(0xa1, 1);
    let list = Ev::new(10_002, &author, T - 10 * DAY, &hex32(0xc0, 1), D).tag(&["r", &url(5)]);
    let mut brought = on(5, &author, T - 20 * DAY, 2);
    (brought.seen[0].method, brought.seen[0].src) = ("import", 2);
    rig.write(&[list, on(5, &author, T, 1), brought]).await;
    rig.ch("INSERT INTO imports (id, source) VALUES (2, 'export:unnamed')")
        .await;
    rig.run(D).await;
    rebuilt(&rig, &OF_LISTS, D).await;
    let undone = Action::Import(NonZeroU16::new(2).unwrap());
    let doc = prune::apply(rig.db.store(), undone, Some("2"), false).await;
    assert_eq!(doc.unwrap().events, Some(1));
    map(&rig, &[(5, 5)], 2).await;
    repaired(&rig, D).await;
    differences(&rig, &SUMS, 0).await;
    assert_eq!(seen(&rig, &SUMS).await, rebuilt(&rig, &SUMS, D).await);
}

// Property: a repair that stops between the exchange of a table and its checkpoint is not made twice: the table has its
// new rows and stands as `rebuilding`, those before it have ended, those after it have the rows of the map before, and the
// next run gives each of them the rows of its rebuild. A constraint of `derived_state` that refuses the checkpoint stops
// it there. Source of truth: `rebuild::run`.
#[tokio::test]
async fn a_repair_that_stops_after_an_exchange() {
    const STATES: &str = "SELECT canon, state FROM derived_state FINAL WHERE tbl IN ('relay_first', 'relay_lag', \
                          'relay_day') ORDER BY tbl";
    let rig = five(true, &[&SUMS, &READ_BY_SUMS]).await;
    let author = hex32(0xa1, 1);
    let list = |of: u32, n: u64| {
        let at = T - (20 - n) * DAY;
        Ev::new(10_002, &author, at, &hex32(0xc0, n), D).tag(&["r", &url(of)])
    };
    let notes = [on(5, &author, T, 1), on(1, &author, T - 15 * DAY, 2)];
    rig.write(&[&[list(1, 1), list(5, 10)][..], &notes].concat())
        .await;
    rig.run(D).await;
    rebuilt(&rig, &OF_LISTS, D).await;
    let before = seen(&rig, &["relay_lag"]).await;
    map(&rig, &[(5, 5)], 2).await;
    rig.ch("ALTER TABLE derived_state ADD CONSTRAINT held CHECK tbl != 'relay_lag' OR canon < 2")
        .await;
    let stopped = Box::pin(rebuild::trigger(rig.job(), after(D), ONE));
    rig.beside_collect(stopped).await.unwrap_err();
    assert_eq!(rig.read(STATES).await, ["2 ok", "1 ok", "1 rebuilding"]);
    let placed = seen(&rig, &["relay_lag"]).await;
    assert_ne!(placed, before);
    rig.ch("ALTER TABLE derived_state DROP CONSTRAINT held")
        .await;
    repaired(&rig, D).await;
    assert_eq!(rig.read(STATES).await, ["2 ok", "2 ok", "2 ok"]);
    assert_eq!(seen(&rig, &["relay_lag"]).await, placed);
    assert_eq!(seen(&rig, &SUMS).await, rebuilt(&rig, &SUMS, D).await);
}

// Property: the tables that a repair made for itself and that a kill left are gone after the next run of the day job,
// and no other table is. Source of truth: the names of the tables before.
#[tokio::test]
async fn what_a_kill_left_goes() {
    const NAMES: &str =
        "SELECT name FROM system.tables WHERE database = currentDatabase() ORDER BY name";
    let rig = five(true, &[&SUMS, &READ_BY_SUMS]).await;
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

/// The drawn days: notes and lists of eight authors, with what a repair could count otherwise than a rebuild. A note is
/// dated in the `span` days before its insert day or on that day, and it is on one or two of the relays 1 and 2, or on
/// one or two of the small ones too; a live row that came in the last seconds of a day can be written after midnight.
/// The list of an author comes on a day of its own, often after the notes that it says something of.
pub(crate) struct Drawn {
    numbers: Numbers,
    n: u64,
    /// The notes are dated in so many days before their insert day.
    span: u64,
}

impl Drawn {
    pub(crate) fn new(seed: u64, span: u64) -> Drawn {
        let numbers = Numbers(seed);
        Drawn {
            numbers,
            n: 0,
            span,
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
                _ => start - self.numbers.below(self.span) * DAY - self.n,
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
        for _ in 0..16 {
            self.n += 1;
            let author = one_of_eight(self.numbers.below(8));
            let at = start - self.numbers.below(self.span) * DAY;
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

/// The relays 5 to 9, of which 5 is an alias, and the drawn days from the first one. The jobs have work for the tables
/// of `of` alone.
async fn before_the_drawn_days(span: u64, of: &[&[&str]]) -> (Rig, Drawn) {
    let rig = rig().await;
    registry(&rig).await;
    only(&rig, of).await;
    rig.map(&[(5, 1)], 1).await;
    rig.pg("UPDATE derived SET canon = 1").await;
    (rig, Drawn::new(SEED, span))
}

/// 4,000 notes of the day `day` by an author with no list, so that the events of the eight are no large part of the
/// record.
fn others(day: i32) -> Vec<Ev> {
    let start = u64::try_from(day).unwrap() * DAY;
    (0..4_000)
        .map(|n| Ev::new(1, &hex32(0xa9, 9), start, &hex32(0xe1, n), day).arrives(start + n))
        .collect()
}

/// Loads another relay map after the day `day`: each of the sums has rows, but the `empty` ones, and those of its
/// rebuild.
async fn sums_after(
    rig: &Rig,
    day: i32,
    changes: &[(u32, u32)],
    version: u32,
    empty: &[&'static str],
) {
    map(rig, changes, version).await;
    repaired(rig, day).await;
    let now = seen(rig, &SUMS).await;
    let none = now.iter().filter(|(_, rows)| rows.is_empty());
    assert_eq!(none.map(|(table, _)| *table).collect::<Vec<_>>(), empty);
    let rebuilt = rebuilt(rig, &SUMS, day).await;
    for (table, rows) in now {
        assert_eq!(rows, rebuilt[table], "{table}, the map {version}");
    }
}

/// So many times did a repair bring each of `tables` to another map by the difference.
async fn differences(rig: &Rig, tables: &[&str], n: usize) {
    for table in tables {
        let sent = sent(rig, &format!("{table}[.]difference"), n).await;
        assert_eq!(sent.len(), n, "{table}");
    }
}

/// The two tables of declared relays are what their direct queries say of the record up to the insert day `day`, where
/// each address of `whole` counts for the relay beside it: with no file of the jobs, which a rebuild shares with a repair.
async fn direct(rig: &Rig, day: i32, whole: &[(u32, u32)]) {
    let canonical = |of: &str| {
        let whens = whole
            .iter()
            .map(|(from, to)| format!("WHEN {from} THEN {to} "));
        format!("CASE {of} {}ELSE {of} END", whens.collect::<String>())
    };
    for (rows, sql) in [(LAGS, LAGS_DIRECT), (first::FIRST, first::FIRST_DIRECT)] {
        let mut sql = sql.to_owned();
        for (old, new) in [
            (
                "WHERE relay != 4",
                format!("WHERE ins <= {day} AND relay != 4"),
            ),
            ("if(relay = 3, 1, relay)", canonical("relay")),
            ("if(relays.id = 3, 1, relays.id)", canonical("relays.id")),
        ] {
            assert_eq!(sql.matches(old).count(), 1, "{old}");
            sql = sql.replace(old, &new);
        }
        let rows = rig.read(rows).await;
        assert!(!rows.is_empty());
        assert_eq!(rows, rig.read(&sql).await, "{sql}");
    }
}

// Property: on days that each closed alone, as those of an installation, with lists that came after the notes of their
// authors and rows written after midnight, every sum over events equals its rebuild after each of two relay maps, where
// aliases part and other addresses join. The spread of the arrivals is counted 8 days after them, so the first map
// finds none. The eight authors have most of the events before the first map, and a list of each names a changed
// address: so it leaves the tables of the lists alone to a rebuild. Source of truth: `rebuild::run`, whose rows the
// other tests compare with direct queries, and for the tables of the lists these queries here too, on each day and after
// each map.
#[tokio::test]
async fn drawn_days() {
    let (rig, mut drawn) = before_the_drawn_days(35, &[&SUMS, &READ_BY_SUMS]).await;
    for day in [D, D + 1] {
        rig.write(&drawn.day(day)).await;
        rig.run(day).await;
        direct(&rig, day, &[(3, 1), (5, 1)]).await;
    }
    let first = [(5, 5), (6, 2), (8, 1)];
    sums_after(&rig, D + 1, &first, 2, &["arrival_spread"]).await;
    direct(&rig, D + 1, &[(3, 1), (6, 2), (8, 1)]).await;
    differences(&rig, &["relay_day"], 1).await;
    differences(&rig, &OF_LISTS, 0).await;
    rig.write(&drawn.day(D + 2)).await;
    rig.write(&others(D + 2)).await;
    rig.run(D + 10).await;
    direct(&rig, D + 10, &[(3, 1), (6, 2), (8, 1)]).await;
    sums_after(&rig, D + 10, &[(6, 6), (7, 2), (8, 8), (9, 1)], 3, &[]).await;
    direct(&rig, D + 10, &[(3, 1), (7, 2), (9, 1)]).await;
    differences(&rig, &["relay_day"], 2).await;
    differences(&rig, &OF_LISTS, 1).await;
}

// Property: so it does after a removal of whole months and another map, and again after the next ones: the rows of the
// removed months stay by two maps, and the lists of these months are still those of the later notes. One month goes by
// `keep` and the next by `--before`, as when `keep` gets a smaller value. Source of truth: `rebuild::run`.
#[tokio::test]
async fn drawn_days_with_removals() {
    let (rig, mut drawn) = before_the_drawn_days(80, &[&SUMS, &READ_BY_SUMS]).await;
    for day in [D, D + 1] {
        rig.write(&drawn.day(day)).await;
    }
    rig.write(&others(D + 1)).await;
    rig.run(D + 9).await;
    // As in an installation, whose first tables a rebuild makes.
    rebuilt(&rig, &OF_LISTS, D + 9).await;
    let september = Month::parse("2026-09").unwrap();
    rig.db.make_views().await;
    prune::keep(rig.db.store(), september).await.unwrap();
    rig.locate().await;
    sums_after(&rig, D + 9, &[(5, 5), (6, 2), (8, 1)], 2, &[]).await;
    prune_before(&rig, "2026-11").await;
    sums_after(&rig, D + 9, &[(5, 1), (6, 7), (8, 8), (9, 1)], 3, &[]).await;
    differences(&rig, &["relay_day", "relay_lag", "relay_first"], 2).await;
}

// Property: another relay map finds the requests to vanish that name a changed address in the memory of a statement of the
// smallest installation, whatever strangers asked for: 1,000 of them that name 19,000 relays each, 400 MB of text. Each one
// names the changed address too, so a condition on their text keeps them all. Source of truth: the tables of the relay with
// the address, which count its one note under the relay of the new map.
#[tokio::test]
async fn long_requests_fit_another_map() {
    let rig = rig().await;
    rig.write(&[Ev::new(1, &hex32(1, 1), T, &hex32(2, 1), D)])
        .await;
    rig.run(D).await;
    let author = "toFixedString(toString(number), 32)";
    rig.ch(&format!(
        "INSERT INTO deletion (tk, target, author, scope, del_ca) \
         SELECT 'v', substring({author}, 1, 32), {author}, \
                concat('{A} ', arrayStringConcat(arrayMap(i -> concat('wss://m', toString(i), '.example'), \
                                           arrayFilter(i -> i != number, range(19000))), ' ')), {T} \
         FROM numbers(1000) SETTINGS max_block_size = 64"
    ))
    .await;
    // One part, as after its merges: a read of a small one is small.
    rig.ch("OPTIMIZE TABLE deletion FINAL").await;
    map(&rig, &[(1, 2)], 1).await;
    let store = limited(&rig, &memory(STATEMENT)).await;
    let run = Box::pin(rebuild::trigger(rig.job_on(&store), after(D), ONE));
    let report = rig.beside_collect(run).await.unwrap().unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let counted = "SELECT relay, sum(n) FROM relay_day FINAL GROUP BY relay ORDER BY relay";
    assert_eq!(rig.read(counted).await, ["2 1"]);
}

// Property: on such days, with months that have no sighting of a changed address, a horizon and a request to vanish on
// a small relay, and a removal of a whole month between them, every other table that counts relays equals its rebuild
// after two relay maps, once its months ran 30 days later. Source of truth: as above.
#[tokio::test]
async fn drawn_months() {
    let (rig, mut drawn) = before_the_drawn_days(45, &[&OTHERS, &READ_BY_OTHERS]).await;
    let months = async || months_of(&rig, |table| OTHERS.contains(&table)).await;
    // On the relay 6: a horizon of the second day, and a request to vanish of the last one.
    rig.ch(&format!(
        "INSERT INTO retention (relay, at, t_from, t_min, session, ins) \
         VALUES (6, toDateTime64({}, 3, 'UTC'), 0, {}, 1, {})",
        T + 2 * DAY - 60,
        T - 40 * DAY,
        D + 1
    ))
    .await;
    let vanish = Ev::new(62, &one_of_eight(3), T - 5 * DAY, &hex32(0xc2, 1), D + 2);
    rig.write(&[vanish.tag(&["relay", &url(6)])]).await;
    for day in [D, D + 1] {
        rig.write(&drawn.day(day)).await;
    }
    // With the rows written after the last midnight: counted later, they would have the months run again without a map.
    rig.run(D + 2).await;
    months().await;
    map(&rig, &[(5, 5), (6, 2), (8, 1)], 2).await;
    repaired(&rig, D + 2).await;
    prune_before(&rig, "2026-11").await;
    map(&rig, &[(6, 6), (7, 2), (9, 1)], 3).await;
    repaired(&rig, D + 2).await;
    let day = D + 32;
    // No event of November: that month runs again by the maps alone.
    let mut last = drawn.day(D + 3);
    last.retain(|event| event.at >= T - 8 * DAY);
    rig.write(&last).await;
    rig.run(day).await;
    months().await;
    let now = of_one_day(seen(&rig, &OTHERS).await, day);
    let rebuilt = of_one_day(rebuilt(&rig, &OTHERS, day).await, day);
    for (table, rows) in now {
        assert_eq!(rows, rebuilt[table], "{table}");
    }
}

/// The tables that maintain names as failed or waiting on the day after `D`.
async fn failed_now(rig: &Rig) -> Vec<String> {
    let coordination = Coordination::connect(&rig.db.postgres_url()).await.unwrap();
    let standing = failed::standing(&coordination, after(D)).await.unwrap();
    standing.into_iter().map(|f| f.table.table).collect()
}

// Property: a table that counts by the new map has no failure of it any more, also when another table of the same run
// failed after it: a monthly table has no later run that would take it away. While the map of it is failed, a month that
// failed and is made leaves the table `ok`. Source of truth: docs/spec/statistics.md#failed (a failure leaves just before
// the checkpoint that makes its piece good; a monthly table is `ok` when none of its months is failed), the constraints
// that no row meets, set here.
#[tokio::test]
async fn a_failure_of_the_map_ends_with_its_own_table() {
    let read = ["current", "deletion", "write_relay_span"];
    let rig = five(false, &[&["overlap", "relay_day"], &read]).await;
    let (author, october) = (hex32(0xa1, 1), T - 60 * DAY);
    rig.write(&[on(1, &author, october, 1), on(5, &author, october, 2)])
        .await;
    rig.run(D).await;
    months_of(&rig, |table| table == "overlap").await;
    map(&rig, &[(5, 1)], 1).await;
    let tried = async || {
        let run = Box::pin(rebuild::trigger(rig.job(), after(D), ONE));
        rig.beside_collect(run).await.is_ok()
    };
    let states = "SELECT tbl, canon, state FROM derived_state FINAL WHERE tbl IN ('overlap', 'relay_day') ORDER BY tbl";

    // The first try fails before a table counts by the new map.
    rig.ch("ALTER TABLE derived_state ADD CONSTRAINT none CHECK tbl != 'overlap'")
        .await;
    assert!(!tried().await);
    assert_eq!(failed_now(&rig).await, ["relay_day", "overlap"]);
    rig.ch("ALTER TABLE derived_state DROP CONSTRAINT none")
        .await;
    let month = async || overlap::run(&rig, "overlap", 202_610, 1_000).await.is_ok();
    rig.ch("ALTER TABLE overlap ADD CONSTRAINT none CHECK month = 0")
        .await;
    assert!(!month().await);
    rig.ch("ALTER TABLE overlap DROP CONSTRAINT none").await;
    assert!(month().await);
    assert_eq!(rig.read(states).await, ["overlap 0 ok", "relay_day 0 ok"]);

    // The second one brings `overlap` to it, and fails at `relay_day`.
    rig.ch("ALTER TABLE relay_day ADD CONSTRAINT none CHECK day = '1970-01-01'")
        .await;
    assert!(!tried().await);
    assert_eq!(rig.read(states).await, ["overlap 1 ok", "relay_day 0 ok"]);
    assert_eq!(failed_now(&rig).await, ["relay_day"]);
    rig.ch("ALTER TABLE relay_day DROP CONSTRAINT none").await;

    assert!(tried().await);
    assert_eq!(rig.read(states).await, ["overlap 1 ok", "relay_day 1 ok"]);
    assert_eq!(failed_now(&rig).await, [""; 0]);
}
