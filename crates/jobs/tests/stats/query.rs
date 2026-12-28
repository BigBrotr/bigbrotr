//! The documents of the query core over the tables that the jobs filled, against the record that the jobs read.

use std::collections::BTreeSet;
use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::{CoverageItems, DayEvents, RelayItem, Source, YesNoUnknown};
use bigbrotr_core::session::Status;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{KindPolicy, Level};
use bigbrotr_query::stats::{
    self, ArrivalSpreadAsk, DelayAsk, DeletionComplianceAsk, NoHolderLeftAsk, Paging, Range,
    RelayAsk, SelectiveAbsenceAsk, SpotChecksAsk,
};
use bigbrotr_query::{Budget, By, Collect, CoverageFilter, Query, RelayFilter, Relays};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::testkit::without_cost;
use clickhouse::Row;
use serde::Deserialize;
use serde_json::{Value, json};

use bigbrotr_jobs::stats::monthly::Run;

use crate::coverage::{SINCE, Walk, config, on, sessions, walks};
use crate::month::{TABLES, answered};
use crate::overlap::{self, MONTH, monthly_rows};
use crate::rebuild::{asked, days_and_months, prune_before};
use crate::rig::{A, ALIAS, B, D, DAY, Ev, ONE, Rig, T, hex32};

/// 00:00 UTC of 2026-11-01, the last complete month of the insert days of the test.
const NOVEMBER: u64 = 1_793_491_200;
/// The last insert day that the jobs close, and its first second.
const LAST: i32 = D + 2;
const TODAY: u64 = T + 2 * DAY;
/// Relays of `sessions` with no other URL here, and one that history never asked.
const FIVE: &str = "wss://five.example";
const SIX: &str = "wss://six.example";
const NEVER: &str = "wss://never.example";
/// No limit of the test's own: a statement on the shared server can wait for the disk.
pub(crate) const ANSWER: Budget = Budget {
    max_time: std::time::Duration::from_secs(3_600),
    ..Budget::OPERATOR
};

/// The relays of the test in both registries.
async fn registry(rig: &Rig) {
    rig.ch(&format!(
        "INSERT INTO relays (id, url, network, host) VALUES (5, '{FIVE}', 'clearnet', 5), (6, '{SIX}', 'clearnet', 6), \
         (7, '{NEVER}', 'clearnet', 7)"
    ))
    .await;
    let relays = [(1, A), (2, B), (3, ALIAS), (5, FIVE), (6, SIX), (7, NEVER)];
    for (id, url) in relays {
        let name = url.trim_start_matches("wss://");
        let (state, target) = match id {
            3 => ("alias", "1"),
            _ => ("active", "NULL"),
        };
        rig.pg(&format!(
            "INSERT INTO host (id, name, network) OVERRIDING SYSTEM VALUE VALUES ({id}, '{name}', 'clearnet'); \
             INSERT INTO relay (id, url, norm_version, host, network, state, state_at, alias_of, discovered_at, \
                                discovered_source) OVERRIDING SYSTEM VALUE \
             VALUES ({id}, '{url}', 1, {id}, 'clearnet', '{state}', now(), {target}, now(), 'seed')"
        ))
        .await;
    }
    rig.pg(
        "INSERT INTO relay (id, url, norm_version, network, state, state_at, discovered_at, discovered_source) \
         OVERRIDING SYSTEM VALUE VALUES (4, 'import:corpus', 1, 'import', 'active', now(), now(), 'import:1')",
    )
    .await;
    // the census runs: with it off the health of each relay is missing (docs/spec/api.md#conventions)
    rig.pg("INSERT INTO role_status VALUES ('census', now(), 'running', now(), '{}')")
        .await;
}

/// The events of three insert days and of one that no job has closed: on the days around the 30 that end with `LAST`,
/// in November with some on one relay alone, and in October for the weights.
async fn events(rig: &Rig) {
    let first = TODAY - 29 * DAY;
    let october = NOVEMBER - 10 * DAY;
    let november = NOVEMBER + 14 * DAY;
    // its author declares the relay A
    let list = Ev::new(10_002, &hex32(0xa3, 1), october, &hex32(0x30, 1), D).tag(&["r", A]);
    let declared = Ev::new(1, &hex32(0xa3, 1), november, &hex32(0x30, 2), D);
    rig.write(&[
        list.seen(2, "req", T, D),
        declared,
        on(D, 1_000, october + 1, &[1]),
        on(D, 1_001, october + 2, &[1]),
        // both addresses of A are one relay
        on(D, 1_002, november, &[1, 3]),
        on(D, 1_003, november, &[1, 2]),
        on(D, 1_004, november + 1, &[2]),
        on(D, 1_005, november + DAY, &[5]),
        on(D, 1_006, first - 1, &[1, 2]),
        on(D, 1_007, first, &[1, 2]),
        // the pseudo relay of an import is no relay: alone, and beside one
        on(D, 1_008, november, &[4]),
        on(D, 1_009, november, &[4, 5]),
    ])
    .await;
    rig.write(&[
        on(D + 1, 1_010, T + DAY, &[2]),
        // it was there on the day before
        on(D + 1, 1_002, november, &[3]),
        on(D + 1, 1_004, november + 1, &[5]),
    ])
    .await;
    rig.write(&[
        on(LAST, 1_011, TODAY + DAY - 1, &[1]),
        on(LAST, 1_012, TODAY + DAY, &[1]),
    ])
    .await;
    rig.write(&[on(LAST + 1, 1_013, november, &[1, 2, 5])])
        .await;
}

/// The events of November of a relay up to `LAST`: all, and those on no other relay.
#[derive(Row, Deserialize)]
struct November {
    events: u64,
    alone: u64,
}

/// What the relay `relay` has, by the record alone.
struct Direct {
    days: Vec<DayEvents>,
    november: November,
}

/// The bodies with a sighting of this installation up to `LAST`, each with its relays by the relay map.
const PAIRS: &str = "SELECT id, any(s.created_at) AS created_at, \
           groupUniqArray(dictGetOrDefault('canon', 'canonical', toUInt64(s.relay), s.relay)) AS relays \
    FROM sightings AS s INNER JOIN events AS e ON e.id = s.id AND e.created_at = s.created_at \
    WHERE s.src = 0 AND s.relay != 4";

async fn direct(rig: &Rig, relay: u32) -> Direct {
    let pairs = format!("{PAIRS} AND s.ins <= {LAST} GROUP BY id");
    let sql = format!(
        "SELECT toString(toDate(toDateTime(created_at, 'UTC'))) AS day, count() FROM ({pairs}) \
         WHERE has(relays, {relay}) AND created_at >= {} AND created_at < {} GROUP BY day ORDER BY day",
        TODAY - 29 * DAY,
        TODAY + DAY
    );
    let days: Vec<(String, u64)> = rig.db.clickhouse().query(&sql).fetch_all().await.unwrap();
    let sql = format!(
        "SELECT countIf(has(relays, {relay})) AS events, countIf(relays = [{relay}]) AS alone FROM ({pairs}) \
         WHERE created_at >= {NOVEMBER} AND created_at < {}",
        NOVEMBER + 30 * DAY
    );
    let days = days
        .into_iter()
        .map(|(day, events)| DayEvents { day, events });
    Direct {
        days: days.collect(),
        november: rig.db.clickhouse().query(&sql).fetch_one().await.unwrap(),
    }
}

/// The core as the reader of the test database; collect reads every active relay.
pub(crate) async fn query(rig: &Rig) -> Query {
    let reader = rig.db.reader().await;
    Query::new(
        rig.db.store_as(&reader).await,
        Coordination::connect(&rig.db.postgres_url()).await.unwrap(),
        Collect {
            runs: true,
            own_hosts: Default::default(),
            relays: Relays::Discovered,
        },
        KindPolicy::all(Level::Full),
        Source {
            name: None,
            npub: None,
        },
    )
    .await
    .unwrap()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

// Property: with three insert days closed and the job of November run, the `collection` of each collected relay equals
// the record: the events of the 30 days and of each of them, a pair once whatever the addresses and the days that saw
// it; those of November on no other relay, by what their author declared, with their share and the denominators of the
// month; and the history of its sessions, of every address: the oldest hour that one wrote, the part of the hours from
// `since` to now that at least one wrote, and the status of the last one. A relay with no session has no history, one
// with no event has 0 and no share, and the pseudo relay of an import is no relay. The list says the same. An alias has
// no collection. Source of truth: direct queries over `events` and `sightings`, the hours of the sessions as the test
// wrote them, the denominators by hand, and the wall clock before and after the answer.
#[tokio::test]
async fn relay_collection() {
    let rig = Rig::new().await;
    registry(&rig).await;
    let mut all = sessions(&rig).await;
    // November has a relay that covered it: 2, with one of the four events of October
    let november = Walk::ok(2, (NOVEMBER, NOVEMBER + 30 * DAY));
    walks(&rig, 600, &[november]).await;
    all.push(november);
    events(&rig).await;
    for day in [D, D + 1, LAST] {
        rig.run(day).await;
    }
    monthly_rows(&rig).await;
    overlap::run(&rig, "seen_only_here", 202_611, ONE)
        .await
        .unwrap();

    let q = query(&rig).await;
    let before = now();
    let list = q
        .relays(&RelayFilter::default(), 500, None, ANSWER)
        .await
        .unwrap();
    let item = |url: &str| -> RelayItem {
        let mut of = list.items.iter().filter(|i| i.url == url);
        of.next().unwrap().clone()
    };
    assert_eq!(list.items.len(), 5);

    let mut events = Vec::new();
    for (relay, url) in [(1, A), (2, B), (5, FIVE), (6, SIX), (7, NEVER)] {
        let doc = q.relay(&canonical(url).unwrap(), ANSWER).await.unwrap();
        // No census check and no audit here: what only they know is missing, with the reach, whose days are those of the
        // census. All that a job writes from the record is there.
        assert_eq!(
            json!(doc.missing),
            json!({
                "access": "not_measured", "writes": "not_tested", "reach": "not_yet",
                "keeps.audited_ms": "not_audited", "collection.removals": "not_audited",
            }),
            "{url}"
        );
        let got = doc.collection.unwrap();
        let of_list = item(url);
        assert_eq!(of_list.events_30d, got.events_30d, "{url}");
        assert_eq!(of_list.seen_on_no_other, got.seen_on_no_other, "{url}");

        let want = direct(&rig, relay).await;
        let sum = want.days.iter().map(|d| d.events).sum();
        assert_eq!(got.events_30d, Some(sum), "{url}");
        assert_eq!(got.days, Some(want.days), "{url}");
        events.push(sum);

        let November { events, alone } = want.november;
        assert_eq!(got.seen_on_no_other.is_some(), events > 0, "{url}");
        if let Some(got) = got.seen_on_no_other {
            // the author of one event of A declares it, the others no relay at all
            let yes = u64::from(relay == 1);
            let declared = YesNoUnknown {
                yes,
                no: 0,
                unknown: alone - yes,
            };
            assert_eq!((got.events, got.declared), (alone, declared), "{url}");
            #[allow(clippy::cast_precision_loss, clippy::as_conversions)]
            let share = alone as f64 / events as f64;
            assert!((got.share - share).abs() < 1e-12, "{url}: {}", got.share);
            assert_eq!(
                (got.month.as_str(), got.as_of.as_str()),
                ("2026-11", "2026-12-11")
            );
            // the 50 relays that `coverage_tables_equal_sessions` counts; the relay 2 alone covered November
            assert_eq!(
                (got.relays_covered, got.relays_collected),
                (Some(1), Some(50))
            );
            assert_eq!(
                (got.weighted_share, got.low_coverage),
                (Some(0.25), Some(true))
            );
        }

        let of: Vec<&Walk> = all
            .iter()
            .filter(|w| w.relay == relay || (relay, w.relay) == (1, 3))
            .collect();
        assert_eq!(got.history.is_some(), !of.is_empty(), "{url}");
        for history in [got.history, of_list.history].into_iter().flatten() {
            let written = |w: &&Walk| (w.written.0..w.written.1).step_by(3_600);
            let hours: BTreeSet<u64> = of.iter().flat_map(written).collect();
            assert_eq!(history.t_from, hours.first().copied(), "{url}");
            let covered = u32::try_from(hours.range(SINCE..).count()).unwrap();
            let part = |now: u64| {
                let window = u32::try_from(now - SINCE).unwrap();
                f64::from(covered * 3_600) / f64::from(window)
            };
            let share = history.covered_share.unwrap();
            let (most, least) = (part(before), part(now()));
            assert!(
                (least..=most).contains(&share),
                "{url}: {share} is not in {least} to {most}"
            );
            let last = of.iter().max_by_key(|w| w.day).unwrap();
            assert_eq!(history.last_status.as_str(), last.status, "{url}");
        }
    }
    // by hand, from `events`: A has 5 of the window, B 1,003, 1,004, 1,007 and 1,010, the relay 5 1,004, 1,005 and 1,009
    assert_eq!(events, [5, 4, 3, 0, 0]);

    let alias = q.relay(&canonical(ALIAS).unwrap(), ANSWER).await.unwrap();
    assert_eq!((alias.collected, alias.collection), (false, None));
}

/// The seconds from `from` to `to`, as a number to divide.
fn seconds(from: u64, to: u64) -> f64 {
    f64::from(u32::try_from(to - from).unwrap())
}

// Property: the `history` of a relay and its coverage say the same of the same sessions: the first second covered, the
// seconds covered, and where the asked time starts. A month that `keep` removed is covered by nothing; a saturated
// second is not covered; what a revisit and the other address of the relay covered is, also from before the first
// window of history: with `since = "all"` the time starts at the first second asked or covered, so the part is never
// more than the whole. A relay with revisits alone has windows and no history. Source of truth: the windows by hand, and
// the wall clock before and after the answer.
#[tokio::test]
async fn history_equals_coverage() {
    const OCTOBER: u64 = NOVEMBER - 31 * DAY;
    const DECEMBER: u64 = NOVEMBER + 30 * DAY;
    const REVISIT: &str = r#""revisit":true"#;
    let rig = Rig::new().await;
    registry(&rig).await;
    config(&rig, T - DAY, OCTOBER, r#"{"default":"full"}"#).await;
    let early = OCTOBER - 10 * DAY;
    let late = DECEMBER + 5 * DAY;
    let revisit = |relay| Walk {
        note: REVISIT,
        ..Walk::ok(relay, (late - 2 * DAY, late))
    };
    let all = [
        Walk::ok(2, (OCTOBER, DECEMBER)),
        // the second 100 of November, and a session that stopped after the last week of October
        Walk {
            note: r#""saturated":[{"second":1793491300,"kinds":[1]}]"#,
            ..Walk::ok(5, (NOVEMBER, NOVEMBER + 10 * DAY))
        },
        Walk {
            written: (NOVEMBER - 7 * DAY, NOVEMBER),
            status: "interrupted",
            ..Walk::ok(5, (early, NOVEMBER))
        },
        Walk::ok(6, (late - 600, late)),
        revisit(6),
        Walk::ok(1, (NOVEMBER, NOVEMBER + 2 * DAY)),
        Walk::ok(3, (NOVEMBER + DAY, NOVEMBER + 4 * DAY)),
        revisit(7),
    ];
    walks(&rig, 1, &all).await;
    rig.ch(&format!(
        "INSERT INTO prune_log (id, at, what, arg, tables, state, step, rows, updated) VALUES \
         (1, {T}, 'keep', '[202610]', ['sightings', 'events'], 'done', 3, 0, {T})"
    ))
    .await;
    rig.write(&[on(D, 1, T, &[1])]).await;
    rig.run(D).await;
    let q = query(&rig).await;

    // the first second covered, the seconds covered, and the start of the asked time with "all"
    let by_hand = [
        (B, NOVEMBER, 30 * DAY, NOVEMBER),
        (FIVE, NOVEMBER, 10 * DAY - 1, early),
        (SIX, late - 2 * DAY, 2 * DAY, late - 2 * DAY),
        (A, NOVEMBER, 4 * DAY, NOVEMBER),
        (NEVER, late - 2 * DAY, 2 * DAY, late - 2 * DAY),
    ];
    for since in [OCTOBER, 0] {
        config(&rig, T + DAY - 1, since, r#"{"default":"full"}"#).await;
        for (url, first, covered, asked) in by_hand {
            let start = if since == 0 { asked } else { since };
            let url = canonical(url).unwrap();
            let filter = CoverageFilter {
                relay: Some(url.clone()),
                ..CoverageFilter::default()
            };
            let doc = q.coverage(By::Relay, &filter, 500, None, ANSWER).await;
            let CoverageItems::Relays(items) = doc.unwrap().items else {
                panic!("one item per relay");
            };
            assert_eq!(items.len(), 1, "{url:?}");
            let windows = items[0].windows.iter().filter(|w| w.status == Status::Ok);
            let windows: Vec<(u64, u64)> = windows.map(|w| (w.t_from, w.t_to)).collect();
            assert_eq!(windows.iter().map(|w| w.0).min(), Some(first), "{url:?}");
            let sum: u64 = windows.iter().map(|w| w.1 - w.0).sum();
            assert_eq!(sum, covered, "{url:?}");
            let share = |now: u64| seconds(0, covered) / seconds(start, now);
            let got = items[0].covered_share.unwrap();
            assert!((got - share(T + DAY)).abs() < 1e-12, "{url:?}: {got}");

            let before = now();
            let history = q.relay(&url, ANSWER).await.unwrap().collection.unwrap();
            if url == canonical(NEVER).unwrap() {
                assert_eq!(history.history, None);
                continue;
            }
            let history = history.history.unwrap();
            assert_eq!(history.t_from, Some(first), "{url:?}");
            let got = history.covered_share.unwrap();
            let (least, most) = (share(now()), share(before));
            assert!(
                (least..=most).contains(&got) && got <= 1.0,
                "{url:?}: {got} is not in {least} to {most}"
            );
        }
    }
}

const WHOLE: Paging<'static> = Paging {
    limit: 500,
    after: None,
};

/// The answers that the second statistics set keeps for every insert day, at the end of `as_of`, without their cost:
/// the arrival spread, the spot checks, the delays of the first arrivals, and of the document of two relays the two
/// parts of that set.
async fn kept_per_insert_day(q: &Query, as_of: i32) -> [Value; 4] {
    let as_of = Some(u16::try_from(as_of).unwrap());
    let spreads = ArrivalSpreadAsk {
        as_of,
        ..ArrivalSpreadAsk::default()
    };
    let checks = SpotChecksAsk {
        as_of,
        ..SpotChecksAsk::default()
    };
    let delays = DelayAsk {
        as_of,
        ..DelayAsk::default()
    };
    let spreads = stats::arrival_spread(q, &spreads, WHOLE, ANSWER).await;
    let checks = stats::spot_checks(q, &checks, WHOLE, ANSWER).await;
    let delays = stats::delay(q, &delays, WHOLE, ANSWER).await;
    let mut relays = Vec::new();
    let mut complete_to = Value::Null;
    for url in [A, B] {
        let ask = RelayAsk {
            url: canonical(url).unwrap(),
            range: Range::default(),
            as_of,
        };
        let doc = stats::relay(q, &ask, ANSWER).await.unwrap();
        let doc = serde_json::to_value(doc).unwrap();
        complete_to = doc["complete_to"].clone();
        relays.push(json!([doc["arrival_delay"], doc["removals"], doc["cut"]]));
    }
    [
        without_cost(serde_json::to_value(spreads.unwrap()).unwrap()),
        without_cost(serde_json::to_value(checks.unwrap()).unwrap()),
        without_cost(serde_json::to_value(delays.unwrap()).unwrap()),
        json!({"items": relays, "complete_to": complete_to}),
    ]
}

/// The tables of `kept_per_insert_day`.
const KEPT: [&str; 5] = [
    "arrival_spread",
    "id_checks",
    "delay_first",
    "relay_lag",
    "relay_removal_month",
];

// Property (`stats::analytics_as_of`, `stats_as_of_after_rebuild` for the second statistics set): the arrival spread,
// the spot checks, the delays of the first arrivals, and the arrival delay and the removals of a relay at the end of an
// insert day are the same answer again after one more insert day and a rebuild of their tables; only the newest closed
// day in it moves. Source of truth: the answers that were saved before.
#[tokio::test]
async fn analytics_as_of() {
    let (rig, _) = days_and_months().await;
    let q = query(&rig).await;
    // The fixture has no map version: the first rebuild gives the tables theirs. A day has no step for a table of
    // relays that waits for its rebuild with a new map, and the document of a relay waits for the three others.
    for table in ["relay_day", "relay_kind_month", "coverage_month"]
        .iter()
        .chain(&KEPT)
    {
        asked(&rig, table, &[], D + 2).await;
    }
    let saved = [
        kept_per_insert_day(&q, D + 1).await,
        kept_per_insert_day(&q, D + 2).await,
    ];
    for doc in saved.iter().flatten() {
        assert_eq!(doc["complete_to"], "2026-12-11");
    }
    // the check of the second day is not in the answer of the first one, and the spread is of the third day
    let [[first, ..], [spread, checks, delays, relays]] = &saved;
    assert_eq!(first["items"], json!([]));
    assert_ne!(spread["items"], json!([]));
    assert_ne!(checks["items"], json!([]));
    assert_ne!(delays["items"], json!([]));
    let parts = relays["items"].as_array().unwrap();
    for part in 0..2 {
        let is_there = |of: &Value| of[part].as_array().is_some_and(|rows| !rows.is_empty());
        assert!(parts.iter().any(is_there), "{relays}");
    }

    rig.ch(&format!(
        "INSERT INTO samples (relay, session, id, created_at, kind, claim, outcome, asked_at, ins) \
         SELECT 1, 1, SHA256(toString(number)), {T}, 1, 'announced', 'not_served', {}, {} FROM numbers(30)",
        T + 3 * DAY,
        D + 3
    ))
    .await;
    // a first arrival of an author with a list, and a note of October that an audit missed again
    let at = T + 3 * DAY;
    let arrival = Ev::new(1, &hex32(0xa3, 1), at, &hex32(0xb1, 9), D + 3);
    rig.write(&[arrival.seen(2, "live", at + 9, D + 3)]).await;
    rig.ch(&format!(
        "INSERT INTO transitions (created_at, id, relay, at, state, session) VALUES \
         ({}, unhex('{}'), 1, toDateTime64({}, 3, 'UTC'), 'gone', 1)",
        T - 60 * DAY,
        hex32(0xb0, 6),
        at + 60
    ))
    .await;
    rig.run(D + 3).await;
    for table in KEPT {
        asked(&rig, table, &[], D + 3).await;
    }
    for (day, saved) in [(D + 1, &saved[0]), (D + 2, &saved[1])] {
        for (mut again, saved) in kept_per_insert_day(&q, day).await.into_iter().zip(saved) {
            assert_eq!(again["complete_to"], "2026-12-12");
            again["complete_to"] = saved["complete_to"].clone();
            assert_eq!(again.to_string(), saved.to_string());
        }
    }
    let now = kept_per_insert_day(&q, D + 3).await;
    for (now, before) in now.iter().zip(&saved[1]).skip(1) {
        assert_ne!(now["items"], before["items"]);
    }
}

// Property (`stats::analytics_kept_month`): when the source of a month was removed and the job of the month ran again,
// the three questions of the month step answer it as before, and `kept` names it with the insert day of its numbers. A
// month of which everything stays is computed again, answers as before too, and is not in `kept`. Before, `kept` is
// empty, and so it is in an answer over other months. Source of truth: the answers before the prune;
// docs/spec/statistics.md#month-kept.
#[tokio::test]
async fn analytics_kept_month() {
    let rig = answered().await;
    // The job runs each month. October holds the relay list of the author alone.
    for table in &TABLES[..3] {
        overlap::run(&rig, table, 202_610, ONE).await.unwrap();
    }
    let q = query(&rig).await;
    let documents = async || {
        let told = DeletionComplianceAsk::default();
        let told = stats::deletion_compliance(&q, &told, WHOLE, ANSWER).await;
        let holders = NoHolderLeftAsk::default();
        let holders = stats::no_holder_left(&q, &holders, WHOLE, ANSWER).await;
        let absence = SelectiveAbsenceAsk::default();
        let absence = stats::selective_absence(&q, &absence, WHOLE, ANSWER).await;
        [
            serde_json::to_value(told.unwrap()).unwrap(),
            serde_json::to_value(holders.unwrap()).unwrap(),
            serde_json::to_value(absence.unwrap()).unwrap(),
        ]
    };
    let before = documents().await;
    for doc in &before {
        assert_ne!(doc["items"], json!([]));
        assert_eq!(doc["kept"], json!([]));
    }
    prune_before(&rig, "2026-12").await;
    // All of November went. The list is the newest one of its author and stays (docs/spec/data.md#present-state), so
    // October is no removed month: its run reads the record again, and finds what it found before.
    let left = "SELECT toYYYYMM(toDateTime(created_at)) AS month, kind, count() FROM events \
                WHERE month < 202612 GROUP BY ALL ORDER BY ALL";
    assert_eq!(rig.read(left).await, ["202610 10002 1"]);
    for (table, month) in TABLES[..3].iter().flat_map(|t| [(t, 202_610), (t, MONTH)]) {
        let ran = overlap::run(&rig, table, month, ONE).await.unwrap();
        let is_kept = matches!(ran, Run::Kept { .. });
        assert_eq!(is_kept, month == MONTH, "{table} {month}");
    }
    for (after, before) in documents().await.into_iter().zip(before) {
        assert_eq!(after["items"], before["items"]);
        assert_eq!(after.get("authors"), before.get("authors"));
        let run = &before["items"][0]["as_of"];
        let note = format!(
            "computed on {}, before the removal of its source",
            run.as_str().unwrap()
        );
        assert_eq!(
            after["kept"],
            json!([{"month": "2026-11", "as_of": run, "note": note}])
        );
    }
    let none = NoHolderLeftAsk {
        range: stats::Range::month(202_610),
        ..NoHolderLeftAsk::default()
    };
    let none = stats::no_holder_left(&q, &none, WHOLE, ANSWER)
        .await
        .unwrap();
    assert_eq!(serde_json::to_value(none).unwrap()["kept"], json!([]));
}
