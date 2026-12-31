//! How much of the past the relays gave, as the pages, the terminal and a count say it, over one made record.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use bigbrotr_core::Method;
use bigbrotr_core::doc::{CoverageItems, ReadingOutcome, Window};
use bigbrotr_core::url::canonical;
use bigbrotr_query::{By, CoverageFilter};
use bigbrotr_store::testkit::TempDb;
use common::{ANSWER, anonymous, database, filter, query, run};

/// 2026-10-01 00:00 UTC.
const OCT: u64 = 1_790_812_800;
/// 2026-11-01 00:00 UTC.
const NOV: u64 = 1_793_491_200;
/// 2026-11-16 00:00 UTC.
const MID: u64 = 1_794_787_200;
/// 2026-12-01 00:00 UTC.
const DEC: u64 = 1_796_083_200;

/// Collect asks from October on. The relay `a` gave all of October and November by a comparison of ids, and the time up to the middle
/// of November by pages too. `b` gave the second half of November and was then cut. `c` refused. `d` was never read.
async fn world() -> TempDb {
    let db = database().await;
    run(
        &db,
        "INSERT INTO relays (id, url, network, discovered_at, discovered_source) \
         SELECT number + 1, concat('wss://', ['a', 'b', 'c', 'd'][number + 1], '.example'), 'clearnet', \
                toDateTime64('2026-09-01 00:00:00', 3, 'UTC'), 'seed' FROM numbers(4)",
    )
    .await;
    run(
        &db,
        &format!(
            "INSERT INTO config_log (at, config_hash, provenance, levels, since, networks) VALUES \
             (toDateTime64('2026-09-02 00:00:00', 3, 'UTC'), unhex(repeat('00', 32)), 'all', '{{\"default\": \"full\"}}', \
              {OCT}, ['clearnet'])"
        ),
    )
    .await;
    for (relay, method, from, to, reached, outcome, reason) in [
        (1, "req", OCT, MID, OCT, "complete", ""),
        (1, "neg", OCT, DEC, OCT, "complete", ""),
        (2, "req", OCT, DEC, MID, "interrupted", "closed"),
        (3, "req", OCT, DEC, DEC, "refused", "blocked"),
    ] {
        run(
            &db,
            &format!(
                "INSERT INTO readings (relay, started_at, method, access, kinds, t_from, t_to, reached, ended_at, outcome, \
                 reason, insert_day) VALUES \
                 ({relay}, fromUnixTimestamp({DEC} + {relay}), '{method}', 'anon', [(0, 65535)], {from}, {to}, {reached}, \
                  fromUnixTimestamp({DEC} + 600), '{outcome}', '{reason}', 20788)"
            ),
        )
        .await;
    }
    db
}

fn window(t_from: u64, t_to: u64, outcome: ReadingOutcome) -> Window {
    Window {
        t_from,
        t_to,
        outcome,
    }
}

// Property: each relay that history read has its times with what came of them, the newest first, and a page goes on where
// the one before ended; a relay that was never read is in no list, and has no window when it is asked for by name.
// Source of truth: the readings of `world`, by hand.
#[tokio::test]
async fn the_times_of_each_relay() {
    use ReadingOutcome::{Complete, Interrupted, Refused};
    let db = world().await;
    for q in [query(&db).await, anonymous(&db).await] {
        let mut after = None;
        let mut found = Vec::new();
        loop {
            let f = CoverageFilter::default();
            let page = q.coverage(By::Relay, &f, 2, after.as_deref(), ANSWER);
            let page = page.await.unwrap();
            let CoverageItems::Relays(items) = page.items else {
                panic!("months: {:?}", page.items);
            };
            found.extend(items);
            after = page.page.next;
            if after.is_none() {
                break;
            }
        }
        let shown: Vec<_> = found
            .iter()
            .map(|r| {
                (
                    r.relay.as_str(),
                    r.windows.clone(),
                    r.covered_of_asked,
                    r.refused,
                )
            })
            .collect();
        let (whole, half) = (DEC - OCT, DEC - MID);
        #[allow(clippy::cast_precision_loss, clippy::as_conversions)]
        let half = half as f64 / whole as f64;
        assert_eq!(
            shown,
            [
                (
                    "wss://a.example",
                    vec![window(OCT, DEC, Complete)],
                    Some(1.0),
                    0
                ),
                (
                    "wss://b.example",
                    vec![window(MID, DEC, Complete), window(OCT, MID, Interrupted)],
                    Some(half),
                    0
                ),
                (
                    "wss://c.example",
                    vec![window(OCT, DEC, Refused)],
                    Some(0.0),
                    1
                ),
            ]
        );
        let methods: Vec<_> = found[0]
            .methods
            .iter()
            .map(|m| (m.method, m.windows.clone()))
            .collect();
        assert_eq!(
            methods,
            [
                (Method::Neg, vec![window(OCT, DEC, Complete)]),
                (Method::Req, vec![window(OCT, MID, Complete)]),
            ]
        );
        assert_eq!(found[1].history.t_from, Some(MID));

        let of_d = CoverageFilter {
            relay: Some(canonical("wss://d.example").unwrap()),
            ..CoverageFilter::default()
        };
        let page = q
            .coverage(By::Relay, &of_d, 10, None, ANSWER)
            .await
            .unwrap();
        let CoverageItems::Relays(items) = page.items else {
            panic!("months: {:?}", page.items);
        };
        assert_eq!(
            (
                items.len(),
                items[0].windows.len(),
                items[0].covered_of_asked
            ),
            (1, 0, None)
        );
    }
}

// Property: a month has the relays that were read since it began and those that gave it, from the first month that history
// asks for on; a count of a time says the same of it. The count read the table of the old horizons, which is gone, so it
// failed. Source of truth: the readings of `world`, by hand: `a` gave both months, `b` half of November.
#[tokio::test]
async fn the_months_and_the_relays_of_a_count() {
    let db = world().await;
    let q = query(&db).await;
    let f = CoverageFilter {
        until: Some(DEC - 1),
        ..CoverageFilter::default()
    };
    let page = q.coverage(By::Month, &f, 10, None, ANSWER).await.unwrap();
    let CoverageItems::Months(items) = page.items else {
        panic!("relays: {:?}", page.items);
    };
    let shown: Vec<_> = items
        .iter()
        .map(|m| {
            (
                m.month.as_str(),
                m.relays_collected,
                m.relays_covered,
                m.low_coverage,
            )
        })
        .collect();
    assert_eq!(shown, [("2026-11", 3, 1, true), ("2026-10", 3, 1, true)]);

    let time = format!(r#"{{"kinds": [1], "since": {NOV}, "until": {}}}"#, DEC - 1);
    let count = q.count(&filter(&time), None, ANSWER).await.unwrap();
    let coverage = count.coverage.unwrap();
    assert_eq!((coverage.relays_collected, coverage.relays_covered), (3, 1));
}
