//! The tables after another relay map is loaded (docs/spec/statistics.md#moved): each one is as a rebuild makes it, and
//! only what the changed addresses touch is counted again.

use std::collections::BTreeMap;

use bigbrotr_jobs::stats::rebuild::{self, Removed};

use crate::rebuild::{months, moved, rig, rows, trigger};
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
    let relays: Vec<String> = [5, 6, 7, 8, 9, 10]
        .iter()
        .map(|&relay| format!("({relay}, '{}', 'clearnet', {relay})", url(relay)))
        .collect();
    rig.ch(&format!(
        "INSERT INTO relays (id, url, network, host) VALUES {}",
        relays.join(", ")
    ))
    .await;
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
    let of_last_day = |all: BTreeMap<&'static str, Vec<String>>| {
        let of = |row: String| {
            let (row, _) = row.rsplit_once(' ').unwrap();
            row.replace(&(day - 1).to_string(), &day.to_string())
        };
        all.into_iter()
            .map(|(table, rows)| (table, rows.into_iter().map(of).collect()))
            .collect::<BTreeMap<_, Vec<String>>>()
    };
    let now = of_last_day(seen(&rig, &OTHERS).await);
    assert_eq!(now, of_last_day(rebuilt(&rig, &OTHERS, day).await));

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
