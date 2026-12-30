//! The document of the coverage (docs/spec/api.md#res-coverage), by month and by relay, over the rows that the
//! statistics job writes.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use bigbrotr_core::Method;
use bigbrotr_core::doc::{
    CoverageDoc, CoverageItems, HistoryReach, MissingWord, MonthRelayCounts, Network,
    RelayCoverage, RelayState, Window,
};
use bigbrotr_core::session::Status;
use bigbrotr_core::url::canonical;
use bigbrotr_query::{By, CoverageFilter, Query, ReadError};
use bigbrotr_store::testkit::TempDb;

use common::{ANSWER, budget, database, done, query, run, too_broad};

/// The insert day 2026-12-09, the last closed one.
const D: u16 = 20_796;
const DAY: u64 = 86_400;
/// The insert days 2026-10-01, 2026-11-01 and 2026-12-01.
const OCTOBER: u64 = 20_727;
const NOVEMBER: u64 = 20_758;
const DECEMBER: u64 = 20_788;

/// 00:00 UTC of the day `days` before `D`.
fn start(days: u64) -> u64 {
    (u64::from(D) - days) * DAY
}

/// The end of the insert day `D`.
const END: u64 = 20_797 * DAY;

/// The registry `wss://r<id>.example` of the relays 1 to `last`, all active.
async fn relays(db: &TempDb, last: u32) {
    run(
        db,
        &format!(
            "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) \
             SELECT number + 1, concat('wss://r', toString(number + 1), '.example'), 'clearnet', 0, now64(3), 'seed' \
             FROM numbers({last})"
        ),
    )
    .await;
}

/// History asks for every `created_at` from `since` on, and for every kind but the ephemeral ones.
async fn config(db: &TempDb, since: u64) {
    run(
        db,
        &format!(
            "INSERT INTO config_log (at, provenance, levels, since) VALUES ({}, 'all', '{{\"default\":\"full\"}}', {since})",
            start(60)
        ),
    )
    .await;
}

/// A session of collect that ended on the day `day`.
async fn session(db: &TempDb, id: u32, relay: u32, method: &str, status: &str, day: u64) {
    let at = day * DAY + 100;
    run(
        db,
        &format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
             VALUES ({id}, {relay}, 'anon', '{method}', '{{}}', 0, 0, {at}, {}, '{status}')",
            at + 10
        ),
    )
    .await;
}

/// The row of a month of `coverage_month`: the seconds covered, and the ends of the sessions that asked it.
async fn month(db: &TempDb, [relay, month]: [u32; 2], method: &str, covered: u64, ends: &str) {
    run(
        db,
        &format!(
            "INSERT INTO coverage_month (relay, month, access, method, covered_s, window_s, kinds_skipped, statuses, \
             as_of) VALUES ({relay}, {month}, 'anon', '{method}', {covered}, {}, [(20000, 29999)], {{{ends}}}, {D})",
            30 * DAY
        ),
    )
    .await;
}

async fn close(db: &TempDb) {
    for table in ["coverage_month", "coverage_span", "kind_day", "relay_day"] {
        done(db, table, D, "ok").await;
    }
}

async fn page(
    q: &Query,
    by: By,
    f: &CoverageFilter,
    limit: u16,
    after: Option<&str>,
) -> CoverageDoc {
    q.coverage(by, f, limit, after, ANSWER).await.unwrap()
}

fn months(doc: &CoverageDoc) -> Vec<MonthRelayCounts> {
    let CoverageItems::Months(items) = &doc.items else {
        panic!("{:?}", doc.items);
    };
    items.iter().map(|m| (**m).clone()).collect()
}

fn items(doc: &CoverageDoc) -> &[RelayCoverage] {
    let CoverageItems::Relays(items) = &doc.items else {
        panic!("{:?}", doc.items);
    };
    items
}

/// The refused fields of a `400 invalid-filter`.
async fn refused(q: &Query, by: By, f: CoverageFilter) -> Vec<String> {
    match q.coverage(by, &f, 10, None, ANSWER).await.unwrap_err() {
        ReadError::InvalidFilter { errors } => errors.into_iter().map(|e| e.field).collect(),
        e => panic!("{e:?}"),
    }
}

// Property: a month counts each collected relay once, in the first of the five words that holds, and the words add up
// to `relays_collected`, with the denominators and the stored events of the month beside them; the months that history
// asks for are there, the newest first, in pages. A session row for which no request went out makes no relay collected.
// Source of truth: the count by hand of the relays written here, each with the word that docs/spec/api.md#res-coverage
// gives it.
#[tokio::test]
async fn document_words() {
    let db = database().await;
    relays(&db, 16).await;
    run(
        &db,
        "INSERT INTO relay_canon VALUES (11, 1, 1, now64(3), 'alias-test')",
    )
    .await;
    run(
        &db,
        &format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()),
    )
    .await;
    config(&db, OCTOBER * DAY).await;
    let q = query(&db).await;

    // before the first closed day
    let doc = page(&q, By::Month, &CoverageFilter::default(), 10, None).await;
    assert_eq!((months(&doc), doc.complete_to), (vec![], None));

    // the relays 1 to 11, 13 and 15 have a session of December, 10 only a try of collect; 14 was read in November only;
    // the census alone knows 12
    for relay in [1, 2, 3, 4, 5, 6, 7, 8, 9, 11, 13, 15] {
        let method = if relay == 8 { "live" } else { "req" };
        session(&db, relay, relay, method, "ok", DECEMBER + 4).await;
    }
    session(&db, 14, 14, "live", "ok", NOVEMBER + 14).await;
    // no request went to 16: the row of a month that a restore lost
    run(
        &db,
        &format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
             VALUES (16, 16, 'anon', 'req', '{{\"since\":0,\"lost\":true}}', 0, 0, {at}, {at}, 'ok')",
            at = start(4)
        ),
    )
    .await;
    for (relay, method) in [(10, 128), (12, 1)] {
        run(
            &db,
            &format!(
                "INSERT INTO checks (type, host, relay, at, method, status) \
                 VALUES ('open', 0, {relay}, {}, {method}, 'fail')",
                start(1)
            ),
        )
        .await;
    }
    let whole = 30 * DAY;
    let nov = 202_611;
    for (relay, method, covered, ends) in [
        // covered; the refusal of another method does not count beside it
        (1, "req", whole, "'ok': 3"),
        (2, "req", whole, "'ok': 1"),
        (2, "neg", 0, "'refused_auth': 1"),
        // covered, but less; whole, by a relay that is younger than the month, or that keeps less, of all kinds or of
        // the kind 1; without a kind: 13
        (3, "req", whole / 2, "'interrupted': 1, 'refused_age': 1"),
        (4, "req", whole, "'ok': 1"),
        (5, "req", whole, "'ok': 1"),
        (15, "req", whole, "'ok': 1"),
        // refused comes before paused
        (6, "req", 0, "'refused': 1, 'refused_size': 2"),
        (7, "req", 0, "'refused': 1, 'interrupted': 1"),
        // a session that covered nothing for another cause: not known, like the relays 8, 10 and 14
        (9, "neg", 0, "'inconsistent': 1"),
    ] {
        month(&db, [relay, nov], method, covered, ends).await;
    }
    run(
        &db,
        &format!(
            "INSERT INTO coverage_month (relay, month, access, method, covered_s, window_s, kinds_skipped, statuses, \
             as_of) VALUES (13, {nov}, 'anon', 'req', {whole}, {whole}, [(1, 1), (20000, 29999)], {{'ok': 1}}, {D})"
        ),
    )
    .await;
    run(
        &db,
        &format!(
            "INSERT INTO retention (relay, at, session, access, t_from, t_min, n, skipped) VALUES \
             (5, {at}, 1, 'anon', 0, {to}, 1, []), (15, {at}, 1, 'anon', 0, {to}, 1, [(0, 0), (2, 65535)])",
            at = start(1),
            to = (NOVEMBER + 10) * DAY
        ),
    )
    .await;
    // the events of the relays before November: 80 of 100 on the covered ones
    for (relay, day, n) in [
        (1, OCTOBER, 60),
        (2, OCTOBER, 20),
        (3, OCTOBER, 10),
        (4, DECEMBER, 1),
        (5, OCTOBER, 3),
        (15, OCTOBER, 2),
        (13, OCTOBER, 5),
    ] {
        run(
            &db,
            &format!(
                "INSERT INTO relay_day (relay, day, ins, n) VALUES ({relay}, {day}, {D}, {n})"
            ),
        )
        .await;
    }
    for (day, kind, ins, n) in [
        (NOVEMBER, 1, D - 1, 30),
        (NOVEMBER, 1, D, 7),
        (NOVEMBER + 29, 7, D, 5),
        (NOVEMBER, 1, D + 1, 100),
        (DECEMBER, 1, D, 2),
    ] {
        run(
            &db,
            &format!(
                "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) VALUES ({day}, {kind}, {ins}, {n}, 0, 0)"
            ),
        )
        .await;
    }
    close(&db).await;

    let november = MonthRelayCounts {
        month: "2026-11".to_owned(),
        relays_collected: 13,
        relays_covered: 2,
        partial: 5,
        refused: 1,
        paused: 1,
        not_asked: 4,
        weighted_share: Some(0.8),
        low_coverage: true,
        events: 42,
    };
    // no session asked December or October; the relay 14 was not read in December
    let unasked = |month: &str, relays, weighted_share, events| MonthRelayCounts {
        month: month.to_owned(),
        relays_collected: relays,
        relays_covered: 0,
        partial: 0,
        refused: 0,
        paused: 0,
        not_asked: relays,
        weighted_share,
        low_coverage: true,
        events,
    };
    let december = unasked("2026-12", 12, Some(0.0), 2);
    let october = unasked("2026-10", 13, None, 0);
    let all = CoverageFilter::default();
    let doc = page(&q, By::Month, &all, 10, None).await;
    let want = [&december, &november, &october].map(Clone::clone);
    assert_eq!(months(&doc), want);
    assert_eq!(doc.complete_to.as_deref(), Some("2026-12-09"));
    assert_eq!((doc.page.next, doc.page.plan.as_str()), (None, "coverage"));

    // pages, and a range of months
    let first = page(&q, By::Month, &all, 2, None).await;
    assert_eq!(months(&first), want[..2]);
    let next = first.page.next.as_deref();
    let second = page(&q, By::Month, &all, 2, next).await;
    assert_eq!(
        (months(&second), second.page.next),
        (want[2..].to_vec(), None)
    );
    let one = CoverageFilter {
        since: Some(NOVEMBER * DAY),
        until: Some(DECEMBER * DAY - 1),
        ..CoverageFilter::default()
    };
    assert_eq!(
        months(&page(&q, By::Month, &one, 1, None).await),
        [november]
    );
    // a cursor of another filter, also one of the other list; a text that is no cursor
    for (by, f, cursor, problem) in [
        (By::Month, &one, next, "cursor-filter-mismatch"),
        (By::Relay, &all, next, "cursor-filter-mismatch"),
        (By::Month, &all, Some("e30"), "invalid-filter"),
        (By::Month, &all, Some("no cursor"), "invalid-filter"),
    ] {
        let e = q.coverage(by, f, 1, cursor, ANSWER).await.unwrap_err();
        let e = serde_json::to_value(e.problem()).unwrap();
        let of = e["type"].as_str().unwrap();
        assert_eq!(
            (e["status"].as_u64(), of.rsplit('#').next()),
            (Some(400), Some(problem)),
            "{cursor:?}"
        );
    }
    let before = CoverageFilter {
        until: Some(OCTOBER * DAY - 1),
        ..CoverageFilter::default()
    };
    assert_eq!(months(&page(&q, By::Month, &before, 1, None).await), []);

    // a month counts every relay, and the axis has no finer grain than a day
    let fields = CoverageFilter {
        relay: canonical("wss://r1.example").ok(),
        network: vec![Network::Tor],
        state: vec![RelayState::Active],
        method: Some(Method::Req),
        status: Some(Status::Ok),
        since: Some(NOVEMBER * DAY + 1),
        until: Some(NOVEMBER * DAY),
    };
    let names = [
        "relay", "network", "state", "method", "status", "since", "until", "since",
    ];
    assert_eq!(refused(&q, By::Month, fields).await, names);
    let e = q.coverage(By::Month, &all, 10, None, budget(1)).await;
    assert_eq!(too_broad(&e.unwrap_err()).0, None);
}

// Property: with `since = "all"` the months start at the oldest one that a session asked, and with `since = "none"`
// there is none. Source of truth: the rows written here.
#[tokio::test]
async fn months_of_an_open_start() {
    let db = database().await;
    relays(&db, 1).await;
    config(&db, 0).await;
    close(&db).await;
    let q = query(&db).await;
    let all = CoverageFilter::default();
    assert_eq!(months(&page(&q, By::Month, &all, 10, None).await), []);
    month(&db, [1, 202_511], "req", 0, "'refused_age': 1").await;
    let doc = page(&q, By::Month, &all, 500, None).await;
    let names: Vec<String> = months(&doc).into_iter().map(|m| m.month).collect();
    assert_eq!(names.len(), 14);
    assert_eq!(
        (names[0].as_str(), names[13].as_str()),
        ("2026-12", "2025-11")
    );

    run(
        &db,
        &format!(
            "INSERT INTO config_log (at, provenance, levels, since) VALUES ({}, 'all', '{{\"default\":\"full\"}}', {})",
            start(1),
            u64::MAX
        ),
    )
    .await;
    assert_eq!(months(&page(&q, By::Month, &all, 10, None).await), []);
}

/// The row of `coverage_span` of a relay, an access and a method.
async fn spans(db: &TempDb, of: &str, spans: &[(u64, u64)], holes: &[u64], failed: &str) {
    let spans: Vec<String> = spans
        .iter()
        .map(|(from, to)| format!("({from}, {to}, [(20000, 29999)])"))
        .collect();
    run(
        db,
        &format!(
            "INSERT INTO coverage_span VALUES ({of}, [{}], {holes:?}, [{failed}], {D})",
            spans.join(", ")
        ),
    )
    .await;
}

/// `(from, to, status)` of each window, in days before `D`; a window of one second as its second.
fn windows(windows: &[Window]) -> Vec<(u64, u64, &'static str)> {
    let windows = windows.iter();
    windows
        .map(|w| (w.t_from, w.t_to, w.status.as_str()))
        .collect()
}

/// The relay of `item` with its methods.
fn named(item: &RelayCoverage) -> String {
    let methods: Vec<&str> = item.methods.iter().map(|of| of.method.as_str()).collect();
    format!("{} {}", item.relay, methods.join(" "))
}

// Property: an item joins the rows of every method and access of a relay, and has those of each method inside, `neg` first;
// a relay that one method read whole is covered, whatever came of the other one. A second is `ok` when a row covers it,
// `saturated` when it is only a hole, and else has the status of the sessions that asked it in vain; the share counts
// the `ok` time over the time of all windows, up to the end of the last closed day. The filters and the pages take
// the items by relay; with a method an item is what that one gave. Source of truth: the windows by hand from the rows
// written here.
#[tokio::test]
async fn one_row_per_relay() {
    let db = database().await;
    relays(&db, 4).await;
    for sql in [
        "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) \
         VALUES (5, 'ws://five.onion', 'tor', 0, now64(3), 'seed')"
            .to_owned(),
        "INSERT INTO relay_canon VALUES (4, 1, 1, now64(3), 'alias-test')".to_owned(),
        format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()),
        "INSERT INTO relay_state_log (relay, at, from_state, to_state, reason) \
         VALUES (2, now64(3), 'active', 'dormant', 'down-7d'), (1, now64(3), 'dormant', 'active', 'census')"
            .to_owned(),
    ] {
        run(&db, &sql).await;
    }
    // 100 days before the end
    config(&db, start(99)).await;
    let q = query(&db).await;
    let all = CoverageFilter::default();
    let doc = page(&q, By::Relay, &all, 10, None).await;
    assert_eq!((items(&doc), &doc.complete_to), (&[][..], &None));

    let [hole, both] = [start(30) + 5, start(15) + 5];
    // the auth row covers the second hole, and more days
    let failed = format!(
        "({}, {}, 'interrupted'), ({}, {}, 'refused_age')",
        start(80),
        start(10),
        start(90),
        start(70)
    );
    spans(
        &db,
        "1, 'anon', 'req'",
        &[(start(50), start(10))],
        &[hole, both],
        &failed,
    )
    .await;
    spans(&db, "1, 'auth', 'req'", &[(start(20), start(1))], &[], "").await;
    // a window past the last closed day
    spans(&db, "1, 'anon', 'neg'", &[(start(99), END + DAY)], &[], "").await;
    let refusal = format!("({}, {}, 'refused_auth')", start(9), END);
    spans(&db, "2, 'anon', 'req'", &[], &[], &refusal).await;
    spans(&db, "5, 'anon', 'req'", &[(start(49), END)], &[], "").await;
    // the sessions behind the refusals: two by `req`, one of them on the alias; not `refused`, and not of a later day
    let day = u64::from(D);
    for (id, relay, method, status, day) in [
        (1, 1, "req", "refused_age", day),
        (2, 4, "req", "refused_size", day - 3),
        (3, 1, "req", "refused", day),
        (4, 1, "req", "refused_auth", day + 1),
        (5, 2, "req", "refused_auth", day),
    ] {
        session(&db, id, relay, method, status, day).await;
    }
    // Those that asked the present state of people or joined kinds are in no coverage: their refusals are none of the document.
    run(
        &db,
        &format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
             VALUES (6, 1, 'anon', 'req', '{{\"present\":true}}', 0, 0, {0}, {0}, 'refused_age'), \
               (7, 1, 'anon', 'req', '{{\"since\":0,\"revisit\":true,\"joined\":1}}', 0, 0, {0}, {0}, 'refused_auth')",
            day * DAY
        ),
    )
    .await;
    close(&db).await;

    let doc = page(&q, By::Relay, &all, 10, None).await;
    let [five, one, two] = items(&doc) else {
        panic!("{doc:?}");
    };
    // the whole range by one method: no word of what the other one missed
    assert_eq!(
        (one.relay.as_str(), one.covered_of_asked, one.refused),
        ("wss://r1.example", Some(1.0), 2)
    );
    assert_eq!(windows(&one.windows), [(start(99), END, "ok")]);
    let [neg, req] = &one.methods[..] else {
        panic!("{one:?}");
    };
    assert_eq!((req.method, req.refused), (Method::Req, 2));
    assert_eq!(
        windows(&req.windows),
        [
            (hole + 1, start(1), "ok"),
            (hole, hole + 1, "saturated"),
            (start(50), hole, "ok"),
            (start(80), start(50), "interrupted"),
            (start(90), start(70), "refused_age"),
        ]
    );
    // 49 days less a second, of the 89 that a session asked for
    let days = |n: u32| f64::from(n) * 86_400.0;
    assert_eq!(req.covered_of_asked, Some((days(49) - 1.0) / days(89)));
    assert_eq!((neg.method, neg.refused), (Method::Neg, 0));
    assert_eq!(windows(&neg.windows), windows(&one.windows));
    assert_eq!(
        (neg.covered_of_asked, five.covered_of_asked),
        (Some(1.0), Some(1.0))
    );
    assert_eq!((two.covered_of_asked, two.refused), (Some(0.0), 1));
    assert_eq!(doc.page.next, None);

    let one = async |f: CoverageFilter| -> Vec<String> {
        let doc = page(&q, By::Relay, &f, 10, None).await;
        let items = items(&doc).iter();
        items.map(named).collect()
    };
    let r1 = ["wss://r1.example neg req"];
    let relay = |url: &str| CoverageFilter {
        relay: canonical(url).ok(),
        ..CoverageFilter::default()
    };
    assert_eq!(one(relay("wss://r1.example")).await, r1);
    assert_eq!(one(relay("wss://r4.example")).await, r1);
    // in the registry, and never asked
    assert_eq!(one(relay("wss://r3.example")).await, Vec::<String>::new());
    // not in the registry: hostile text of a URL stays text
    let e = q
        .coverage(
            By::Relay,
            &relay("wss://unknown.example/a'b"),
            10,
            None,
            ANSWER,
        )
        .await;
    assert_eq!(e.unwrap_err().problem().status, 404);
    for (f, want) in [
        (
            CoverageFilter {
                network: vec![Network::Tor],
                ..all.clone()
            },
            vec!["ws://five.onion req"],
        ),
        (
            CoverageFilter {
                state: vec![RelayState::Active],
                ..all.clone()
            },
            r1.to_vec(),
        ),
        (
            CoverageFilter {
                method: Some(Method::Neg),
                ..all.clone()
            },
            vec!["wss://r1.example neg"],
        ),
        (
            CoverageFilter {
                status: Some(Status::RefusedAuth),
                ..all.clone()
            },
            vec!["wss://r2.example req"],
        ),
        // what one method missed is in the item only when it is asked for alone
        (
            CoverageFilter {
                status: Some(Status::RefusedAge),
                ..all.clone()
            },
            vec![],
        ),
        (
            CoverageFilter {
                method: Some(Method::Req),
                status: Some(Status::RefusedAge),
                ..all.clone()
            },
            vec!["wss://r1.example req"],
        ),
        (
            CoverageFilter {
                status: Some(Status::Violation),
                ..all.clone()
            },
            vec![],
        ),
    ] {
        assert_eq!(one(f.clone()).await, want, "{f:?}");
    }

    // a range cuts the windows and the asked time: 41 of the 50 days, less a second
    let range = CoverageFilter {
        since: Some(start(59)),
        until: Some(start(9) - 1),
        ..relay("wss://r1.example")
    };
    let doc = page(&q, By::Relay, &range, 10, None).await;
    let req = &items(&doc)[0].methods[1];
    assert_eq!(windows(&req.windows)[0], (hole + 1, start(9), "ok"));
    assert_eq!(
        windows(&req.windows).last(),
        Some(&(start(59), start(50), "interrupted"))
    );
    assert_eq!(req.covered_of_asked, Some((days(41) - 1.0) / days(50)));

    // pages of one item, which a filter by status may leave out between two others
    let ok = CoverageFilter {
        status: Some(Status::Ok),
        ..CoverageFilter::default()
    };
    let (mut walked, mut after) = (Vec::new(), None);
    loop {
        let doc = page(&q, By::Relay, &ok, 1, after.as_deref()).await;
        let page = items(&doc).iter();
        walked.extend(page.map(named));
        after = doc.page.next;
        if after.is_none() {
            break;
        }
    }
    assert_eq!(walked, ["ws://five.onion req", r1[0]]);

    let live = CoverageFilter {
        method: Some(Method::Live),
        status: Some(Status::Open),
        ..CoverageFilter::default()
    };
    assert_eq!(refused(&q, By::Relay, live).await, ["method", "status"]);
}

// Property: a window that the operator asked (`"sync":true`) apart from the history of a relay is among its windows and in
// their share, as a session asked it, and the `history` of the item does not start there. Source of truth:
// docs/spec/api.md#res-coverage and #history, the days by hand.
#[tokio::test]
async fn a_window_of_the_operator_starts_no_history() {
    let db = database().await;
    relays(&db, 1).await;
    config(&db, 0).await;
    let own = (start(50), start(10));
    let apart = (start(90), start(89));
    spans(&db, "1, 'anon', 'req'", &[apart, own], &[], "").await;
    let failed = format!("({}, {}, 'interrupted')", start(95), apart.0);
    spans(&db, "1, 'anon', 'neg'", &[apart], &[], &failed).await;
    let at = u64::from(D) * DAY;
    for (id, method, sync, asked, covered) in [
        (1, "req", false, own.0, own),
        // it asked nine days more and covered nothing
        (2, "req", false, start(59), (own.0, own.0)),
        (3, "req", true, apart.0, apart),
        (4, "neg", true, apart.0, apart),
        (5, "neg", true, start(95), (apart.0, apart.0)),
    ] {
        let until = covered.1 - 1;
        run(
            &db,
            &format!(
                "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
                 VALUES ({id}, 1, 'anon', '{method}', '{{\"since\":{asked},\"until\":{until},\"sync\":{sync}}}', {}, {}, {at}, {at}, 'ok')",
                covered.0, covered.1
            ),
        )
        .await;
    }
    close(&db).await;
    let q = query(&db).await;
    let doc = page(&q, By::Relay, &CoverageFilter::default(), 10, None).await;
    let [one] = items(&doc) else {
        panic!("{doc:?}");
    };
    let [neg, req] = &one.methods[..] else {
        panic!("{one:?}");
    };
    let history = HistoryReach {
        t_from: Some(own.0),
        uncovered_s: Some(0),
        ..HistoryReach::default()
    };
    assert_eq!(one.history, history);
    assert_eq!(
        windows(&one.windows),
        [
            (own.0, own.1, "ok"),
            (apart.0, apart.1, "ok"),
            (start(95), apart.0, "interrupted")
        ]
    );
    assert_eq!(one.covered_of_asked, Some(41.0 / 46.0));
    let of_methods = (req.covered_of_asked, neg.covered_of_asked);
    assert_eq!(of_methods, (Some(1.0), Some(1.0 / 6.0)));
}

// Property: the share of a relay under a `method` filter is that of the method, as its item has the windows of that method
// alone: what the other method asked in vain further back is not in it. Source of truth:
// docs/spec/api.md#res-coverage, the days by hand.
#[tokio::test]
async fn a_method_filter_gives_the_share_of_its_method() {
    let db = database().await;
    relays(&db, 1).await;
    config(&db, 0).await;
    let own = (start(50), start(10));
    spans(&db, "1, 'anon', 'req'", &[own], &[], "").await;
    // it asked thirty days further back and covered nothing
    let failed = format!("({}, {}, 'interrupted')", start(80), own.0);
    spans(&db, "1, 'anon', 'neg'", &[], &[], &failed).await;
    close(&db).await;
    let q = query(&db).await;
    let f = CoverageFilter {
        method: Some(Method::Req),
        ..CoverageFilter::default()
    };
    let doc = page(&q, By::Relay, &f, 10, None).await;
    let [one] = items(&doc) else {
        panic!("{doc:?}");
    };
    let [req] = &one.methods[..] else {
        panic!("{one:?}");
    };
    let want = Some(1.0);
    assert_eq!((req.covered_of_asked, one.covered_of_asked), (want, want));
    let doc = page(&q, By::Relay, &CoverageFilter::default(), 10, None).await;
    let both: Vec<_> = items(&doc).iter().map(|of| of.covered_of_asked).collect();
    assert_eq!(both, [Some(40.0 / 70.0)]);
}

// Property (the race: the day closes between two reads): while the job writes the rows of the next day, the checkpoint
// still names the day before. The words of a month add up, its denominators are those of the day that the document
// names, a relay that gained its coverage on the next day is no longer "not asked", and no window goes past the day of
// the document. Source of truth: the sessions written here, and the rows of the job for them.
#[tokio::test]
async fn day_closes_beside_the_page() {
    let db = database().await;
    relays(&db, 2).await;
    config(&db, NOVEMBER * DAY).await;
    // each relay read on the day `D`; the relay 1 gave November then, the relay 2 on the next day
    session(&db, 9, 2, "live", "ok", D.into()).await;
    for (relay, day) in [(1, u64::from(D)), (2, u64::from(D) + 1)] {
        let [from, to, at] = [NOVEMBER * DAY, DECEMBER * DAY, day * DAY];
        for sql in [
            format!(
                "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) VALUES \
                 ({relay}, {relay}, 'anon', 'req', '{{\"since\":{from},\"until\":{},\"skipped\":[[20000,29999]]}}', \
                  {from}, {to}, {at}, {}, 'ok')",
                to - 1,
                at + 10
            ),
            format!(
                "INSERT INTO relay_day (relay, day, ins, n) VALUES ({relay}, {OCTOBER}, {D}, 5)"
            ),
            format!(
                "INSERT INTO coverage_month (relay, month, access, method, covered_s, window_s, kinds_skipped, \
                 statuses, as_of) VALUES ({relay}, 202611, 'anon', 'req', {0}, {0}, [(20000, 29999)], {{'ok': 1}}, {day})",
                30 * DAY
            ),
            // the last session of each relay asked for more than the day had
            format!(
                "INSERT INTO coverage_span VALUES ({relay}, 'anon', 'req', [({from}, {}, [])], [], [], {day})",
                (day + 1) * DAY
            ),
        ] {
            run(&db, &sql).await;
        }
    }
    close(&db).await;

    let q = query(&db).await;
    let doc = page(&q, By::Month, &CoverageFilter::default(), 10, None).await;
    assert_eq!(doc.complete_to.as_deref(), Some("2026-12-09"));
    let november = &months(&doc)[1];
    assert_eq!(
        (
            november.relays_collected,
            november.relays_covered,
            november.partial,
            november.not_asked
        ),
        (2, 1, 1, 0)
    );
    let doc = page(&q, By::Relay, &CoverageFilter::default(), 10, None).await;
    for item in items(&doc) {
        assert_eq!(windows(&item.windows), [(NOVEMBER * DAY, END, "ok")]);
        assert_eq!(item.covered_of_asked, Some(1.0));
    }
}

// Property: a list says that the last count of its own table failed, also for one relay alone, which then has no item: an
// empty list of it does not read as a relay that nobody asked. The other list does not say it. Source of truth: the
// failure written here; docs/spec/api.md#res-coverage, docs/spec/statistics.md#left-out.
#[tokio::test]
async fn a_failed_count_is_said() {
    let db = database().await;
    relays(&db, 1).await;
    config(&db, OCTOBER * DAY).await;
    close(&db).await;
    let q = query(&db).await;
    let every = CoverageFilter::default();
    for (table, by_relay, by_month) in [
        ("coverage_span", true, false),
        ("coverage_month", false, true),
        ("zap_month", false, false),
    ] {
        let failed = serde_json::json!([{ "table": table, "waits_for": null, "why": "memory", "months": [],
            "reason": "there was not enough memory for relay 1 alone: it has its numbers up to an earlier day, or none, and the others go on",
            "since_ms": 1_796_785_200_000_i64, "tries": 1, "tried_ms": 1_796_785_200_000_i64, "next_ms": null }]);
        let sql = format!(
            "INSERT INTO role_status (role, at, state, since, fields) VALUES \
             ('maintain', now(), 'running', now(), jsonb_build_object('failed', '{failed}'::jsonb)) \
             ON CONFLICT (role) DO UPDATE SET fields = EXCLUDED.fields"
        );
        db.postgres().batch_execute(&sql).await.unwrap();
        for (by, is_said) in [(By::Relay, by_relay), (By::Month, by_month)] {
            let doc = page(&q, by, &every, 5, None).await;
            assert!(doc.complete_to.is_some());
            let said = doc.failed.map(|failed| failed.table);
            assert_eq!(said.as_deref(), is_said.then_some(table), "{by:?}");
        }
    }
}

// Property: while maintain has not read the state of its jobs, no list says that no count failed: `failed` is null with the
// word `not_read`. Source of truth: docs/spec/api.md#res-coverage, docs/spec/statistics.md#failed.
#[tokio::test]
async fn an_unknown_failure_is_said() {
    let db = database().await;
    relays(&db, 1).await;
    config(&db, OCTOBER * DAY).await;
    close(&db).await;
    let q = query(&db).await;
    let every = CoverageFilter::default();
    let said = async |by: By| {
        let doc = page(&q, by, &every, 5, None).await;
        assert!(doc.complete_to.is_some() && doc.failed.is_none(), "{by:?}");
        doc.missing.0
    };
    let not_read = [("failed".to_owned(), MissingWord::NotRead)];
    for (fields, words) in [(r#"{"failed": []}"#, &[][..]), ("{}", &not_read[..])] {
        let sql = format!(
            "INSERT INTO role_status (role, at, state, since, fields) VALUES \
             ('maintain', now(), 'running', now(), '{fields}') \
             ON CONFLICT (role) DO UPDATE SET fields = EXCLUDED.fields"
        );
        db.postgres().batch_execute(&sql).await.unwrap();
        for by in [By::Relay, By::Month] {
            assert_eq!(said(by).await, words, "{by:?}, {fields}");
        }
    }
}
