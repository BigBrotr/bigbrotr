//! The doors of one resource (docs/spec/api.md#res-relays, docs/spec/api.md#res-relay, docs/spec/api.md#budget): each
//! gives the document of its lookup, its errors are those of docs/spec/api.md#errors, and its statements run under the
//! limits of its caller. The registry, the checks and the sessions are SQL rows (`world`).
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;
#[allow(dead_code)]
#[path = "../../store/tests/lookup/world.rs"]
mod world;

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bigbrotr_core::EventId;
use bigbrotr_core::doc::{
    CheckType, Health, Missing, MissingWord, Network, Provenance, RelayState,
};
use bigbrotr_core::nip19::Input;
use bigbrotr_core::session::Status;
use bigbrotr_core::time::Time;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{Access, Method};
use bigbrotr_query::{
    Budget, CheckFilter, Collect, EventRelayFilter, Newest, ReadError, RelayFilter, Relays, Rest,
    Scope, SessionFilter, Sort, denominator,
};
use bigbrotr_store::Store;
use bigbrotr_store::lookup::{self, Collections};
use bigbrotr_store::testkit::{TempDb, without_cost};
use serde::Serialize;

use common::whole::Whole as _;
use common::{
    A1, ANSWER, T0, bodies, budget, database, done, filter, query, query_of, run, too_broad,
};
use world::{Chk, DAY, HOUR, MIN, R, Ses, url};

/// An URL that no registry of these tests holds.
const ABSENT: &str = "wss://absent.example.com";

/// The wall clock in Unix ms: the doors read at it.
fn now_ms() -> i64 {
    i64::try_from(common::now()).unwrap() * 1000
}

/// `doc` in JSON, without what its read cost: the lookup alone counts nothing.
fn text<T: Serialize>(doc: &T) -> String {
    let doc = serde_json::to_value(doc).unwrap();
    let has_cost = doc.get("cost").is_some();
    let doc = if has_cost { without_cost(doc) } else { doc };
    doc.to_string()
}

fn at(ms: i64) -> Option<Time> {
    Some(Time::At(u64::try_from(ms).unwrap()))
}

/// The status, the type, the detail and the exit code of a refusal.
fn refusal(e: &ReadError) -> (u16, String, String, u8) {
    let p = e.problem();
    let kind = p.kind.trim_start_matches("/docs/problems#").to_owned();
    (p.status, kind, p.detail, e.exit_code())
}

fn event_id(hex: &str) -> EventId {
    EventId(hex::decode(hex).unwrap().try_into().unwrap())
}

/// `n` census `open` rows of relay `relay` on host `relay`, one a minute back from `newest`.
async fn opens(db: &TempDb, relay: u32, newest: i64, n: u64) {
    run(
        db,
        &format!(
            "INSERT INTO checks (type, host, relay, at, round, monitor, method, status) \
             SELECT 'open', {relay}, {relay}, fromUnixTimestamp64Milli(toInt64({newest} - number * {MIN})), \
                    number, 1, 1, 'ok' FROM numbers({n})"
        ),
    )
    .await;
}

/// Six relays: the hostile path forms of docs/spec/api.md#relay-path, an alias, one that `[collect] relays` leaves
/// out, and a dormant one with no row but its own. Checks and sessions of the last hours, so every window holds some.
async fn six(db: &TempDb) -> (Vec<RelayUrl>, Collect) {
    let now = now_ms();
    let relays = [
        R::active(1, "wss://example.com/-/checks", 1, "up"),
        R::active(2, "wss://example.com/%2D", 1, "up").alias_of(1),
        R::active(3, "ws://[2606:4700:4700::1111]:7777/nostr", 2, "down"),
        R::active(4, "wss://b.example.com", 3, "up"),
        R::active(5, "wss://left.example.com", 4, "up"),
        R::active(6, "wss://idle.example.com", 5, "up").state("dormant"),
    ];
    let urls: Vec<RelayUrl> = relays.iter().map(|r| url(&r.url)).collect();
    world::registry(db, &relays).await;
    db.census_measures(SystemTime::now()).await;
    // the census answers through the test
    world::role(db, "census", now + DAY, "running").await;
    world::rounds(db, now - 6 * HOUR, now, &[]).await;
    let mut checks = Vec::new();
    for (relay, host, ms) in [(1, 1, 120), (3, 2, 80), (4, 3, 200), (5, 4, 90)] {
        for h in 1..=4 {
            let at = now - h * HOUR;
            checks.push(Chk::census("open", relay, host, at, "ok").ms(ms));
            checks.push(Chk {
                events: Some(3),
                ..Chk::census("read", relay, host, at, "ok").ms(ms + 10)
            });
        }
    }
    checks.push(Chk::census("open", 3, 2, now - 5 * HOUR, "fail").reason("timeout"));
    world::checks(db, &checks).await;
    world::sessions(
        db,
        &[
            Ses::closed(11, 1, "req", now - 5 * HOUR, now - 4 * HOUR, 40),
            Ses::closed(12, 1, "neg", now - 3 * HOUR, now - 2 * HOUR, 7),
            Ses {
                status: "interrupted",
                ..Ses::closed(13, 1, "req", now - 2 * HOUR, now - HOUR, 9)
            },
            Ses::open(14, 1, "live", now - HOUR),
            Ses::closed(15, 4, "live", now - 6 * HOUR, now - 5 * HOUR, 3),
        ],
    )
    .await;
    let collect = Collect {
        runs: true,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: Relays::List([0, 2, 3].map(|i| urls[i].clone()).to_vec()),
    };
    (urls, collect)
}

// Property: each relay door gives the document of its lookup for the same input, byte for byte: every relay, an alias,
// one that is not collected and one with no check and no session among them; the list for each scope and sort, with a
// filter, a filter that matches nothing and a cursor; the pages of checks and sessions for each of their filters. A
// `next` of one side goes on on the other. Source of truth: `store::lookup`, whose tests state the values from the
// rows; that a page is not empty by accident, from the rows of `six` by hand.
#[tokio::test]
async fn relay_doors_equal_lookup() {
    let db = database().await;
    db.make_views().await;
    let (urls, collect) = six(&db).await;
    let q = query_of(&db, collect.clone()).await;
    let store: Store = db.store_as(&db.reader().await).await;
    let now = now_ms();

    // no job has run, and no session asked for history
    let nothing = Collections {
        missing: [
            "events_30d",
            "days",
            "seen_on_no_other",
            "removals",
            "arrived_first",
        ]
        .map(|field| (field, MissingWord::NotYet))
        .to_vec(),
        declared_by: Err(MissingWord::NotYet),
        dm_without_auth: Err(MissingWord::NotYet),
        // the census runs, and has ended no day
        reach: Err(MissingWord::NotYet),
        ..Collections::default()
    };
    for u in &urls {
        let want = lookup::relay_with(&store, u, &collect, now, &nothing)
            .await
            .unwrap();
        assert_eq!(text(&q.relay(u, ANSWER).await.unwrap()), text(&want), "{u}");
    }
    let of = |i: usize| q.relay(&urls[i], ANSWER);
    let (main, alias, left, idle) = (
        of(0).await.unwrap(),
        of(1).await.unwrap(),
        of(4).await.unwrap(),
        of(5).await.unwrap(),
    );
    // Its walks sent 40 and 9 events, its NIP-77 session 7.
    assert_eq!((main.latency.checks, main.received.total), (4, 40 + 9 + 7));
    assert_eq!(alias.alias_of.as_deref(), Some(urls[0].as_str()));
    assert!(main.collected && !left.collected);
    assert!(idle.latest.open.is_none() && idle.received.total == 0);

    let of = |edit: fn(&mut RelayFilter)| {
        let mut f = RelayFilter::default();
        edit(&mut f);
        f
    };
    let mut filters = vec![
        of(|f| f.state = vec![RelayState::Alias, RelayState::Dormant]),
        of(|f| f.health = vec![Health::Down]),
        of(|f| f.network = vec![Network::Tor]),
        of(|f| f.q = Some("B.EXAMPLE".to_owned())),
    ];
    for f in &mut filters {
        f.scope = Some(Scope::Known);
    }
    for scope in [Scope::Collected, Scope::Known] {
        for sort in [
            Sort::Events30d,
            Sort::Relay,
            Sort::OpenP50Ms,
            Sort::LastCheckMs,
        ] {
            filters.push(RelayFilter {
                scope: Some(scope),
                sort: Some(sort),
                ..RelayFilter::default()
            });
        }
    }
    let mut matching = Vec::new();
    for f in &filters {
        let mut after: Option<String> = None;
        loop {
            let from = after.as_deref();
            let got = q.relays(f, 2, from, ANSWER).await.unwrap();
            let want = lookup::relays_with(&store, &collect, f, 2, from, now, &nothing)
                .await
                .unwrap();
            assert_eq!(text(&got), text(&want), "{f:?} {after:?}");
            if from.is_none() {
                matching.push(got.matching);
            }
            // the cursor of the lookup goes on in the door
            after = want.next;
            if after.is_none() {
                break;
            }
        }
    }
    assert_eq!(matching, [2, 1, 0, 1, 3, 3, 3, 3, 6, 6, 6, 6]);

    let (since, until) = (at(now - 3 * HOUR - MIN), at(now - 2 * HOUR + MIN));
    let checks = [
        (CheckFilter::default(), 8),
        (
            CheckFilter {
                kind: Some(CheckType::Open),
                ..CheckFilter::default()
            },
            4,
        ),
        (
            CheckFilter {
                kind: Some(CheckType::Read),
                since,
                until,
            },
            2,
        ),
        (
            CheckFilter {
                since: at(now + DAY),
                ..CheckFilter::default()
            },
            0,
        ),
    ];
    for (f, n) in &checks {
        for u in &urls {
            let got = q.checks(u, f, 500, None, ANSWER).await.unwrap();
            let want = lookup::checks(&store, u, f, 500, None, now).await.unwrap();
            assert_eq!(text(&got), text(&want), "{u} {f:?}");
            if *u == urls[0] {
                assert_eq!((got.items.len(), got.next), (*n, None), "{f:?}");
            }
            if *u == urls[5] {
                assert!(got.items.is_empty() && want.next.is_none(), "{f:?}");
            }
        }
    }
    let sessions = [
        (SessionFilter::default(), 4),
        (
            SessionFilter {
                method: Some(Method::Req),
                ..SessionFilter::default()
            },
            2,
        ),
        (
            SessionFilter {
                status: Some(Status::Open),
                ..SessionFilter::default()
            },
            1,
        ),
        (
            SessionFilter {
                since,
                until,
                ..SessionFilter::default()
            },
            2,
        ),
        (
            SessionFilter {
                method: Some(Method::Neg),
                status: Some(Status::Open),
                ..SessionFilter::default()
            },
            0,
        ),
    ];
    for (f, n) in &sessions {
        for u in &urls {
            let got = q.sessions(u, f, 500, None, ANSWER).await.unwrap();
            let want = lookup::sessions(&store, u, f, 500, None, now)
                .await
                .unwrap();
            assert_eq!(text(&got), text(&want), "{u} {f:?}");
            if *u == urls[0] {
                assert_eq!((got.items.len(), got.next), (*n, None), "{f:?}");
                assert!(got.items.iter().all(|s| s.access == Access::Anon));
            }
        }
    }
}

// Property: a URL that the registry does not hold is `404 not-found` with exit 4 and names the relay; a cursor of the
// checks of one relay is `400 cursor-filter-mismatch` for another relay, for the sessions of the same one and for
// another filter, as is a cursor of another list; a text that is no cursor is `400 invalid-filter` on `cursor`, and a
// `limit` outside 1 to 500 on `limit` alone. Source of truth: docs/spec/api.md#errors and #pagination.
#[tokio::test]
async fn relay_door_errors() {
    let db = database().await;
    db.make_views().await;
    let (urls, collect) = six(&db).await;
    let q = query_of(&db, collect).await;
    let (a, b) = (&urls[0], &urls[3]);
    let absent = url(ABSENT);
    let (every, all) = (CheckFilter::default(), SessionFilter::default());
    let known = RelayFilter {
        scope: Some(Scope::Known),
        ..RelayFilter::default()
    };

    for e in [
        q.relay(&absent, ANSWER).await.unwrap_err(),
        q.checks(&absent, &every, 500, None, ANSWER)
            .await
            .unwrap_err(),
        q.sessions(&absent, &all, 500, None, ANSWER)
            .await
            .unwrap_err(),
    ] {
        let detail = format!("no relay {ABSENT} in the registry");
        assert_eq!(refusal(&e), (404, "not-found".to_owned(), detail, 4));
    }

    let next = q.checks(a, &every, 1, None, ANSWER).await.unwrap().next;
    let of_sessions = q.sessions(a, &all, 1, None, ANSWER).await.unwrap().next;
    let of_list = q.relays(&known, 1, None, ANSWER).await.unwrap().next;
    assert!(next.is_some() && of_sessions.is_some() && of_list.is_some());
    let opens = CheckFilter {
        kind: Some(CheckType::Open),
        ..CheckFilter::default()
    };
    let (next, of_sessions, of_list) =
        (next.as_deref(), of_sessions.as_deref(), of_list.as_deref());
    for e in [
        q.checks(b, &every, 1, next, ANSWER).await.unwrap_err(),
        q.checks(a, &opens, 1, next, ANSWER).await.unwrap_err(),
        q.sessions(a, &all, 1, next, ANSWER).await.unwrap_err(),
        q.checks(a, &every, 1, of_sessions, ANSWER)
            .await
            .unwrap_err(),
        q.checks(a, &every, 1, of_list, ANSWER).await.unwrap_err(),
        q.relays(&RelayFilter::default(), 1, of_list, ANSWER)
            .await
            .unwrap_err(),
        q.relays(&known, 1, next, ANSWER).await.unwrap_err(),
    ] {
        let (status, kind, _, exit) = refusal(&e);
        assert_eq!(
            (status, kind.as_str(), exit),
            (400, "cursor-filter-mismatch", 2)
        );
    }
    for e in [
        q.checks(a, &every, 1, Some("no cursor"), ANSWER)
            .await
            .unwrap_err(),
        q.sessions(a, &all, 1, Some(""), ANSWER).await.unwrap_err(),
        q.relays(&known, 1, Some("no cursor"), ANSWER)
            .await
            .unwrap_err(),
    ] {
        let (status, kind, detail, exit) = refusal(&e);
        assert_eq!((status, kind.as_str(), exit), (400, "invalid-filter", 2));
        assert_eq!(detail, "cursor: it is not a cursor of a page");
    }

    for limit in [0, 501, u16::MAX] {
        for e in [
            q.relays(&known, limit, None, ANSWER).await.unwrap_err(),
            q.checks(a, &every, limit, None, ANSWER).await.unwrap_err(),
            q.sessions(a, &all, limit, None, ANSWER).await.unwrap_err(),
        ] {
            let (status, kind, detail, exit) = refusal(&e);
            assert_eq!((status, kind.as_str(), exit), (400, "invalid-filter", 2));
            assert_eq!(detail, "limit: it is not a number from 1 to 500");
            let fields: Vec<String> = e.problem().errors.into_iter().map(|e| e.field).collect();
            assert_eq!(fields, ["limit"]);
        }
    }
}

// Property: a walk of 1,234 checks with `limit` 500 is three pages of 500, 500 and 234, each row once, newest first,
// two rows of one instant on two pages too, and `next` is null on the last; a page that ends at the last row has no
// `next`. Source of truth: docs/spec/api.md#pagination, against the instants written.
#[tokio::test]
async fn relay_pages_walk() {
    let db = database().await;
    world::registry(&db, &[R::active(1, "wss://k.example.com", 1, "up")]).await;
    let newest = now_ms() - HOUR;
    // two rows of each minute, an `open` and a `read`; the first page ends inside a minute: `newest` has one row
    let mut rows = vec![Chk::census("open", 1, 1, newest, "ok")];
    for m in 1..=617 {
        for kind in ["open", "read"] {
            rows.push(Chk::census(kind, 1, 1, newest - m * MIN, "ok"));
        }
    }
    rows.truncate(1_234);
    world::checks(&db, &rows).await;
    let q = query(&db).await;
    let k = url("wss://k.example.com");
    let all = CheckFilter::default();

    let (mut after, mut sizes, mut seen) = (None, Vec::new(), Vec::new());
    loop {
        let page = q
            .checks(&k, &all, 500, after.as_deref(), ANSWER)
            .await
            .unwrap();
        sizes.push(page.items.len());
        seen.extend(page.items.iter().map(|c| (c.at_ms, text(&c.kind))));
        after = page.next;
        if after.is_none() {
            break;
        }
    }
    assert_eq!(sizes, [500, 500, 234]);
    let written: Vec<(i64, String)> = rows
        .iter()
        .map(|c| (c.at, format!("\"{}\"", c.kind)))
        .collect();
    assert_eq!(seen, written);

    let last = CheckFilter {
        until: at(newest - 368 * MIN),
        ..CheckFilter::default()
    };
    let page = q.checks(&k, &last, 499, None, ANSWER).await.unwrap();
    assert_eq!((page.items.len(), page.next), (499, None));
    let page = q.checks(&k, &last, 498, None, ANSWER).await.unwrap();
    assert!(page.next.is_some());
}

// Property: a relay that the registry takes during a walk of the list comes once when its key is after the cursor and
// not when it is before it, and every other relay comes once. The futures of the doors are `Send`, as a handler of
// serve needs. Source of truth: docs/spec/api.md#pagination ("not a snapshot"), against the URLs written.
#[tokio::test]
async fn relay_list_walk_takes_a_new_relay() {
    let db = database().await;
    let of = |id, name: &str| R::active(id, &format!("wss://{name}.example.com"), id, "up");
    world::registry(&db, &[of(1, "b"), of(2, "d"), of(3, "f"), of(4, "h")]).await;
    let q = Arc::new(query(&db).await);
    let by_url = RelayFilter {
        scope: Some(Scope::Known),
        sort: Some(Sort::Relay),
        ..RelayFilter::default()
    };
    let page = async |after: Option<String>| {
        let (q, f) = (q.clone(), by_url.clone());
        let page = tokio::spawn(async move { q.relays(&f, 2, after.as_deref(), ANSWER).await });
        let page = page.await.unwrap().unwrap();
        let urls: Vec<String> = page.items.into_iter().map(|r| r.url).collect();
        (urls, page.next)
    };
    let (mut seen, mut after) = page(None).await;
    world::registry(&db, &[of(5, "a"), of(6, "e")]).await;
    while after.is_some() {
        let (urls, next) = page(after).await;
        seen.extend(urls);
        after = next;
    }
    let want = ["b", "d", "e", "f", "h"].map(|n| format!("wss://{n}.example.com"));
    assert_eq!(seen, want);
}

/// The statements of the reader of `db` so far, those that the engine refused before the start too: their text, their
/// `max_rows_to_read` (empty: not set) and their `max_execution_time`.
async fn statements(db: &TempDb, reader: &str, n: usize) -> Vec<(String, String, String)> {
    db.query_log(
        &format!(
            "SELECT query, if(mapContains(Settings, 'max_rows_to_read'), Settings['max_rows_to_read'], ''), \
             Settings['max_execution_time'] FROM system.query_log WHERE current_database = ? \
             AND user = '{reader}' AND type IN ('QueryStart', 'ExceptionBeforeStart') \
             ORDER BY query_start_time_microseconds"
        ),
        n,
    )
    .await
}

// Property: `event_scan` finds an event of a month of 50,000 whatever the budget of a request, and `checks` of a relay
// with more rows than its budget is `422 query-too-broad` with the budget, no estimate and what to change; the statement
// of `checks` carries `max_rows_to_read` and those of the scan none. An unknown id is `404 not-found`. Source of truth:
// docs/spec/api.md#budget ("the one read of the core under the limits of SQL") and `system.query_log`.
#[tokio::test]
async fn scan_under_sql_limits() {
    let db = database().await;
    db.make_views().await;
    // one event every 50 s from T0: 29 days
    let author = format!("unhex('{A1}')");
    let at = format!("{T0} + number * 50");
    bodies(&db, "", 50_000, ["1", &author, &at, "[]"]).await;
    world::registry(&db, &[R::active(1, "wss://k.example.com", 1, "up")]).await;
    opens(&db, 1, now_ms(), 5_000).await;
    let q = query(&db).await;
    let reader = db.reader().await;
    let (id, created_at): (String, u64) = db
        .clickhouse()
        .query("SELECT lower(hex(id)), created_at FROM events WHERE id = SHA256('40000')")
        .fetch_one()
        .await
        .unwrap();

    let found = q
        .event_scan(&event_id(&id), created_at - 86_400)
        .await
        .unwrap();
    assert_eq!(
        (found.event.id, found.event.created_at),
        (id.clone(), created_at)
    );
    assert!(found.sightings.is_none() && found.presence.is_none());
    // the relays of the event are recorded, so the answer says that nobody read them
    let parts = ["sightings", "presence", "write_relays"];
    let not_scanned = Missing(
        parts
            .map(|f| (f.to_owned(), MissingWord::NotScanned))
            .into(),
    );
    assert_eq!(
        (found.provenance, found.missing),
        (Provenance::All, not_scanned)
    );
    for (hex, since) in [("ab".repeat(32), T0), (id, created_at + 1)] {
        let e = q.event_scan(&event_id(&hex), since).await.unwrap_err();
        let (status, kind, _, exit) = refusal(&e);
        assert_eq!((status, kind.as_str(), exit), (404, "not-found", 4));
    }

    let k = url("wss://k.example.com");
    let e = q
        .checks(&k, &CheckFilter::default(), 100, None, budget(1_000))
        .await
        .unwrap_err();
    let (rows, fix) = too_broad(&e);
    assert_eq!((rows, e.exit_code()), (None, 2));
    assert_eq!(fix, ["add type", "narrow since/until", "use SQL for scans"]);
    let limits = e.problem().budget.unwrap();
    assert_eq!(
        (limits.max_rows_to_read, limits.max_time_ms),
        (1_000, 3_600_000)
    );
    assert_eq!(
        e.to_string(),
        "ClickHouse counted more rows for one read than its row limit; the budget is 1,000 rows or 3600 s"
    );
    // three scans, then the page of the checks
    let all = statements(&db, &reader, 5).await;
    let of = |part: &str| {
        all.iter()
            .filter(|s| s.0.contains(part))
            .collect::<Vec<_>>()
    };
    let (scans, checks) = (of("bb_event WHERE created_at"), of("FROM checks"));
    assert_eq!((scans.len(), checks.len()), (3, 1), "{all:?}");
    assert!(scans.iter().all(|s| s.1.is_empty()), "{scans:?}");
    assert_eq!(checks[0].1, "1000");
}

// Property: every statement that a door with a budget sends carries its row limit and the time left, whatever the
// relay; a door whose budget has no time left sends none, and one whose rows do not fit is refused, with what to
// change. Source of truth: docs/spec/api.md#budget and `system.query_log`, read as admin.
#[tokio::test]
async fn doors_have_the_budget() {
    let db = database().await;
    db.make_views().await;
    let (urls, collect) = six(&db).await;
    let q = query_of(&db, collect).await;
    let reader = db.reader().await;
    bodies(
        &db,
        "",
        1,
        ["1", &format!("unhex('{A1}')"), "1796000000", "[]"],
    )
    .await;
    run(
        &db,
        "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events",
    )
    .await;
    let id: String = db
        .clickhouse()
        .query("SELECT lower(hex(id)) FROM events")
        .fetch_one()
        .await
        .unwrap();
    // of the event and of its month more rows than one, which is the budget that no door fits
    for sql in [
        "INSERT INTO sightings (created_at, kind, id, relay, method, ins, first_seen, src) \
         SELECT created_at, kind, id, 1 + number, 'live', ins, toDateTime64(created_at, 3), 0 \
         FROM events, numbers(3) AS n",
        "INSERT INTO sessions (id, relay, access, method, started, ended, status) \
         SELECT 900 + number, 1 + number, 'anon', 'live', 1796000000, 1796000600, 'ok' FROM numbers(3)",
    ] {
        run(&db, sql).await;
    }
    // the month and the day of the event, for the denominators of a count
    run(
        &db,
        "INSERT INTO config_log (at, provenance, levels, since) VALUES (1, 'all', '{\"default\":\"full\"}', 0)",
    )
    .await;
    let (month, cut) = (202_611, 20_787);
    done(&db, "relay_day", cut, "ok").await;
    let event = event_id(&id);
    let id = Input::Hex(event);
    let u = &urls[0];
    let doors = async |b: Budget| -> [Option<ReadError>; 7] {
        [
            q.event(&id, None, b).await.err(),
            q.relay(u, b).await.err(),
            q.relays(&RelayFilter::default(), 500, None, b).await.err(),
            q.checks(u, &CheckFilter::default(), 500, None, b)
                .await
                .err(),
            q.sessions(u, &SessionFilter::default(), 500, None, b)
                .await
                .err(),
            q.relays_of(&event, None, &EventRelayFilter::default(), 500, None, b)
                .await
                .err(),
            denominator::month(&q, &[(month, 1)], cut, Rest::of(b))
                .await
                .err(),
        ]
    };

    // the core reads the name of the database once, before any request
    let before = statements(&db, &reader, 1).await.len();
    let none = Budget {
        max_time: Duration::ZERO,
        ..Budget::OPERATOR
    };
    for e in doors(none).await {
        let e = e.unwrap();
        too_broad(&e);
        assert_eq!(
            e.to_string(),
            "the time of the request ended; a request has 0 s"
        );
    }
    assert_eq!(statements(&db, &reader, 0).await.len(), before);

    let fits = Budget {
        max_rows_to_read: 12_345_678,
        max_time: Duration::from_secs(1_800),
    };
    assert!(doors(fits).await.iter().all(Option::is_none));
    let sent = statements(&db, &reader, before + 10).await;
    // the body of the event, its sightings and its presence by a column of each: the core sends the text of their views
    for table in [
        "AS insert_day",
        "AS first_seen_ms, delay_ms",
        "AS absent_as_of, proof",
        "FROM checks",
        "bb_session",
        "SELECT DISTINCT url",
        "FROM rounds",
        "FROM config_log",
        "relays_collected",
    ] {
        assert!(
            sent.iter().any(|s| s.0.contains(table)),
            "{table}: {sent:?}"
        );
    }
    for (sql, rows, seconds) in &sent[before..] {
        let seconds: u64 = seconds.parse().unwrap();
        assert_eq!(rows, "12345678", "{sql}");
        // over the 600 s that the profile of the reader sets by itself
        assert!((601..=1_800).contains(&seconds), "{sql}: {seconds} s");
    }

    let fixes = [
        &["use SQL for scans"][..],
        &["use SQL for scans"],
        &["use SQL for scans"],
        &["add type", "narrow since/until", "use SQL for scans"],
        &["add method", "use SQL for scans"],
        &["use SQL for scans"],
        &["use SQL for scans"],
    ];
    for (n, (e, want)) in doors(budget(1)).await.into_iter().zip(fixes).enumerate() {
        let e = e.unwrap_or_else(|| panic!("door {n} fits one row"));
        let (rows, fix) = too_broad(&e);
        assert_eq!(rows, None);
        assert_eq!(fix, want);
    }
}

// Property: a read that a limit of its ClickHouse user stops, by rows, by time, by the memory of one query or by the bytes of
// its answer, is `422 query-too-broad`, exit 2. The scan names the limits of SQL, has no `budget`, and asks for a later `since`; a
// door with a budget, a lookup or a page of events, gives its budget. Over the memory of all the queries of the user
// together the read is no broader than before: `503 store-refused`, exit 1, and the document has no text of the engine.
// Source of truth: docs/spec/api.md#budget and docs/spec/cli.md#errors; the limits are settings of this reader, set
// here.
#[tokio::test]
async fn read_over_a_limit_of_its_user() {
    let db = database().await;
    db.make_views().await;
    let author = format!("unhex('{A1}')");
    let at = format!("{T0} + number");
    bodies(&db, "", 20_000, ["1", &author, &at, "[]"]).await;
    world::registry(&db, &[R::active(1, "wss://k.example.com", 1, "up")]).await;
    let q = query(&db).await;
    let reader = db.reader().await;
    let id = EventId([0xab; 32]);
    let limit = async |settings: &str| {
        run(
            &db,
            &format!("ALTER USER {reader} MODIFY SETTINGS {settings}"),
        )
        .await;
    };
    let memory =
        "one read, or its answer, took more memory than ClickHouse gives one query of this user";
    for (settings, cause) in [
        (
            "max_rows_to_read = 1000",
            "ClickHouse counted more rows for one read than its row limit",
        ),
        (
            // the first statement of the read is over it, whatever the host
            "max_rows_to_read = 0, max_execution_time = 0.000001",
            "the time of the request ended",
        ),
        (
            // so is it over this one, with no part of its memory left out of the count
            "max_execution_time = 600, max_memory_usage = 100000, max_untracked_memory = 0",
            memory,
        ),
    ] {
        limit(settings).await;
        let e = q.event_scan(&id, T0).await.unwrap_err();
        let (rows, fix) = too_broad(&e);
        assert_eq!((rows, e.exit_code()), (None, 2));
        assert_eq!(fix, ["a later since"]);
        assert!(e.problem().budget.is_none());
        assert_eq!(
            e.to_string(),
            format!(
                "{cause}; a scan has the limits of SQL: 600 s and the memory of one query in the profile bb_reader"
            )
        );
    }

    // the memory of one query still holds
    let relay = q.relay(&url("wss://k.example.com"), ANSWER).await;
    let events = q
        .events(
            &filter(r#"{"kinds": [1]}"#),
            Newest::OfAnyDate,
            None,
            ANSWER,
        )
        .await;
    for e in [relay.unwrap_err(), events.unwrap_err()] {
        too_broad(&e);
        assert!(e.problem().budget.is_some());
        assert_eq!(
            e.to_string(),
            format!("{memory}; the budget is 200,000,000 rows or 3600 s")
        );
    }

    limit("max_memory_usage = 0, max_result_bytes = 10").await;
    let relay = q.relay(&url("wss://k.example.com"), ANSWER).await;
    let e = relay.unwrap_err();
    too_broad(&e);
    let why = format!("{memory}; the budget is 200,000,000 rows or 3600 s");
    assert_eq!((e.to_string(), e.exit_code()), (why, 2));

    limit("max_result_bytes = 0, max_memory_usage_for_user = 100000").await;
    let e = q.event_scan(&id, T0).await.unwrap_err();
    let (status, kind, detail, exit) = refusal(&e);
    assert_eq!(
        (status, kind.as_str(), exit),
        (503, "store-refused", 1),
        "{e}"
    );
    assert!(!detail.contains("DB::Exception"), "{detail}");
}

/// `n` rows of `checks` of the type `kind` and the writer `method`, of relay `relay` on host `relay`, one a second back
/// from `newest`.
async fn many(db: &TempDb, kind: &str, relay: u32, newest: i64, n: u64, method: u8) {
    run(
        db,
        &format!(
            "INSERT INTO checks (type, host, relay, at, last_at, method, monitor, status) \
             SELECT '{kind}', {relay}, {relay}, fromUnixTimestamp64Milli(toInt64({newest} - number * 1000)) AS t, \
                    if('{kind}' = 'live', t, NULL), {method}, 1, 'ok' FROM numbers({n})"
        ),
    )
    .await;
}

// Property: the relay list reads the checks of a window and not of the record: with 120,000 checks older than two
// months and 60,000 `live` rows of today on a relay that the census checked an hour ago, a budget of 40,000 rows gives
// the page. Each relay has the word of the census, `up`, also the one whose last check is 3 h old, as its own document
// says, and the instant of that check. Source of truth: docs/spec/api.md#budget and
// #conventions (Relay words), against the rows written.
#[tokio::test]
async fn relay_list_reads_a_window() {
    let db = database().await;
    db.make_views().await;
    let now = now_ms();
    let relays = [
        R::active(1, "wss://checked.example.com", 1, "up"),
        R::active(2, "wss://delivers.example.com", 2, "up"),
    ];
    world::registry(&db, &relays).await;
    db.census_measures(SystemTime::now()).await;
    world::role(&db, "census", now + DAY, "running").await;
    world::rounds(&db, now - DAY, now, &[]).await;
    for relay in [1, 2] {
        many(&db, "open", relay, now - 65 * DAY, 30_000, 1).await;
        many(&db, "read", relay, now - 65 * DAY, 30_000, 1).await;
    }
    many(&db, "live", 1, now - HOUR, 60_000, 128).await;
    world::checks(
        &db,
        &[
            Chk::census("open", 1, 1, now - HOUR, "ok").ms(100),
            Chk::census("open", 2, 2, now - 3 * HOUR, "ok").ms(100),
            Chk::live(2, 2, now - 12 * MIN, now - 10 * MIN),
        ],
    )
    .await;
    let q = query(&db).await;
    let list = q
        .relays(&RelayFilter::default(), 500, None, budget(40_000))
        .await
        .unwrap();
    let got: Vec<(Option<Health>, Option<i64>)> = list
        .items
        .iter()
        .map(|i| (i.health, i.last_check_ms))
        .collect();
    assert_eq!(
        got,
        [
            (Some(Health::Up), Some(now - HOUR)),
            (Some(Health::Up), Some(now - 3 * HOUR))
        ]
    );
    let own = q
        .relay(&url("wss://delivers.example.com"), ANSWER)
        .await
        .unwrap();
    assert_eq!(own.health, Some(Health::Up));
}
