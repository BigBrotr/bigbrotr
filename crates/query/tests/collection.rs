//! What the record has of the collected relays, on the relay document and on each item of the relay list
//! (docs/spec/api.md#res-relay, #res-relays). The registry, the sessions and the rows of the statistics tables are
//! written by hand, each with the insert day that its job would give it, so every expected number is a sum on paper.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;
#[allow(dead_code)]
#[path = "../../store/tests/lookup/world.rs"]
mod world;

use std::time::SystemTime;

use bigbrotr_core::doc::{
    Collection, DayEvents, History, HistoryReach, HistoryState, Missing, MissingWord, RelayDoc,
    RelayItem, RelayState,
};
use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::session::Status;
use bigbrotr_core::{Kind, Level};
use bigbrotr_query::stats::{self, Paging, RelayReachAsk};
use bigbrotr_query::{Collect, Query, ReadError, RelayFilter, Relays, Scope, Sort};
use bigbrotr_store::migrations::Target;
use bigbrotr_store::pg::rows::job;
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use common::{
    ANSWER, Reads, budget, database, done, now, query, query_of, query_storing, run, too_broad,
};
use world::{R, url};

/// The last closed insert day, 2026-12-09.
const D: u16 = 20_796;
const DAY: u64 = 86_400;
/// 00:00 UTC of 2026-11-01.
const NOVEMBER: u64 = 1_793_491_200;
/// The start of the time that history asks for, 2026-10-02.
const SINCE: u64 = NOVEMBER - 30 * DAY;

/// The relays: three that collect reads, a dormant one and an old address of C. B has events and no history session, as
/// a relay that history has not reached yet.
const A: &str = "wss://a.example.com";
const B: &str = "wss://b.example.com";
const C: &str = "wss://c.example.com";
const DORMANT: &str = "wss://d.example.com";
const OLD_C: &str = "wss://old.example.com";

/// The words of each relay: `installation` has no check of the census, which has ended no day yet.
const UNMEASURED: [(&str, MissingWord); 4] = [
    ("access", MissingWord::NotMeasured),
    ("writes", MissingWord::NotTested),
    ("keeps.audited_ms", MissingWord::NotAudited),
    ("reach", MissingWord::NotYet),
];

/// The seconds that nothing read of C, from `SINCE` to the end of its live session on day 51: its sessions covered 20
/// days without one saturated second.
const UNCOVERED_C: u64 = 31 * DAY + 1;

async fn insert(db: &TempDb, table: &str, columns: &str, rows: &[&str]) {
    let rows = format!("({})", rows.join("), ("));
    run(
        db,
        &format!("INSERT INTO {table} ({columns}) VALUES {rows}"),
    )
    .await;
}

/// Collect starts on `day` with this `since` and `provenance`.
async fn configure(db: &TempDb, day: u16, since: u64, provenance: &str) {
    let row = format!(
        "{}, '{provenance}', '{{\"default\":\"full\"}}', {since}",
        u64::from(day) * DAY
    );
    insert(db, "config_log", "at, provenance, levels, since", &[&row]).await;
}

/// The runs of the job of a month for `seen_only_here`: the months with the last insert day of each.
async fn ran(db: &TempDb, months: Value) {
    let name = job::monthly("seen_only_here");
    job::set_position(db.postgres(), &name, &months, SystemTime::now())
        .await
        .unwrap();
}

/// The session `id` of the address `relay`: `filter` as collect writes it, the written window, the seconds of its start
/// and of its end, and its status.
async fn session(
    db: &TempDb,
    (id, relay, method): (u32, u32, &str),
    filter: &Value,
    (from, to): (u64, u64),
    (started, ended): (u64, u64),
    status: &str,
) {
    let row = format!(
        "{id}, {relay}, 'anon', '{method}', '{filter}', {from}, {to}, {started}, {ended}, '{status}'"
    );
    let columns = "id, relay, access, method, filter, t_from, t_to, started, ended, status";
    insert(db, "sessions", columns, &[&row]).await;
}

/// The filter of a session that asked `[from, to)`.
fn asked(from: u64, to: u64) -> Value {
    json!({"since": from, "until": to - 1})
}

/// Five relays with their events, the run of the job for 2026-11, and the history sessions of A and C.
async fn installation() -> TempDb {
    let db = database().await;
    db.make_views().await;
    let relays = [
        R::active(1, A, 1, "up"),
        R::active(2, B, 2, "up"),
        R::active(3, C, 3, "up"),
        R::active(4, DORMANT, 4, "up").state("dormant"),
        R::active(5, OLD_C, 5, "up").alias_of(3),
    ];
    world::registry(&db, &relays).await;
    configure(&db, D - 40, SINCE, "all").await;
    insert(
        &db,
        "relay_day",
        "relay, day, ins, n, readded",
        &[
            // the first and the last of the 30 days, and the days around them
            "1, 20766, 20793, 100, 0",
            "1, 20767, 20793, 1, 0",
            "2, 20796, 20794, 3, 1",
            "2, 20796, 20796, 2, 0",
            "2, 20797, 20796, 200, 0",
            "3, 20785, 20793, 4, 0",
            "3, 20786, 20796, 5, 0",
            // a day that the job has not closed
            "3, 20786, 20797, 50, 0",
            "4, 20785, 20793, 70, 0",
        ],
    )
    .await;
    insert(
        &db,
        "relay_kind_month",
        "relay, month, kind, ins, n",
        &[
            "1, 202611, 1, 20793, 8",
            "2, 202612, 1, 20796, 5",
            "3, 202611, 1, 20793, 12",
            "3, 202611, 7, 20795, 8",
            // after the run of the month
            "3, 202611, 1, 20796, 10",
            "3, 202610, 1, 20793, 900",
        ],
    )
    .await;
    insert(
        &db,
        "seen_only_here",
        "relay, month, declared, n, as_of",
        &[
            "3, 202610, 'yes', 900, 20795",
            "3, 202611, 'yes', 2, 20795",
            "3, 202611, 'yes', 1, 20795",
            "3, 202611, 'no', 1, 20795",
            "3, 202611, 'unknown', 1, 20795",
        ],
    )
    .await;
    ran(&db, json!({"0": 20795, "202610": 20795, "202611": 20795})).await;
    for table in [
        "relay_day",
        "relay_kind_month",
        "relay_removal_month",
        "relay_first",
        "relay_list_stats",
        "restricted_served",
    ] {
        done(&db, table, D, "ok").await;
    }

    let at = NOVEMBER + 20 * DAY;
    let refused = (SINCE, SINCE);
    let nothing = asked(SINCE, SINCE + DAY);
    session(
        &db,
        (1, 1, "req"),
        &nothing,
        refused,
        (at, at + 5),
        "refused_auth",
    )
    .await;
    let whole = (SINCE, SINCE + 10 * DAY);
    let mut filter = asked(whole.0, whole.1);
    filter["saturated"] = json!([{"second": SINCE + 100, "kinds": [1, 7]}]);
    session(&db, (2, 3, "req"), &filter, whole, (at, at + 5), "ok").await;
    // the old address: stopped after a part of what it asked
    let part = (SINCE + 8 * DAY, SINCE + 20 * DAY);
    let filter = asked(SINCE + 5 * DAY, part.1);
    session(
        &db,
        (3, 5, "neg"),
        &filter,
        part,
        (at, at + 9),
        "interrupted",
    )
    .await;
    // no history: a recovery, which asks up to its start and claims no window, the events before the EOSE of a live
    // subscription, an open session, and the live subscription
    let later = at + DAY;
    let filter = asked(later - DAY, later + 1);
    session(
        &db,
        (4, 3, "req"),
        &filter,
        (later + 1, later + 1),
        (later, later + 5),
        "ok",
    )
    .await;
    let before = json!({"since": SINCE + 25 * DAY});
    let window = (SINCE + 25 * DAY, SINCE + 26 * DAY);
    session(
        &db,
        (5, 3, "req"),
        &before,
        window,
        (later, later + 6),
        "refused",
    )
    .await;
    let next = (SINCE + 20 * DAY, SINCE + 21 * DAY);
    session(
        &db,
        (6, 3, "req"),
        &asked(next.0, next.1),
        next,
        (later, 0),
        "open",
    )
    .await;
    session(
        &db,
        (7, 3, "live"),
        &json!({}),
        (0, 0),
        (later, later + 7),
        "ok",
    )
    .await;
    db
}

fn known() -> RelayFilter {
    RelayFilter {
        scope: Some(Scope::Known),
        ..RelayFilter::default()
    }
}

async fn relay(q: &Query, of: &str) -> RelayDoc {
    q.relay(&url(of), ANSWER).await.unwrap()
}

async fn collection(q: &Query, of: &str) -> Collection {
    relay(q, of).await.collection.unwrap()
}

/// Every known relay, by URL.
async fn list(q: &Query) -> Vec<RelayItem> {
    let doc = q.relays(&known(), 100, None, ANSWER).await.unwrap();
    let mut items = doc.items;
    items.sort_by(|a, b| a.url.cmp(&b.url));
    items
}

fn value(doc: &impl serde::Serialize) -> Value {
    serde_json::to_value(doc).unwrap()
}

fn urls(items: &[RelayItem]) -> Vec<&str> {
    items.iter().map(|i| i.url.as_str()).collect()
}

fn missing(of: &[(&str, MissingWord)]) -> Value {
    value(&Missing(
        of.iter().map(|(k, w)| ((*k).to_owned(), *w)).collect(),
    ))
}

// Property: with the default sort the relays with more events of the 30 days that end with the last closed insert day
// come first, the page is cut after the sort, and its cursor goes on where it ended; a relay that is not collected has
// null and "not collected" in place of a 0, and comes last, as an alias does. Source of truth: the rows of
// `installation`, with events on the days around the 30 and on a day that is not closed.
#[tokio::test]
async fn relay_list_by_events() {
    let db = installation().await;
    let q = query(&db).await;
    let page = async |after: Option<&str>| q.relays(&known(), 2, after, ANSWER).await.unwrap();

    let first = page(None).await;
    assert_eq!((urls(&first.items), first.matching), (vec![C, B], 5));
    let events: Vec<Option<u64>> = first.items.iter().map(|i| i.events_30d).collect();
    assert_eq!(events, [Some(9), Some(5)]);
    let second = page(first.next.as_deref()).await;
    assert_eq!(urls(&second.items), [A, DORMANT]);
    let [a, d] = &second.items[..] else {
        panic!("two items");
    };
    assert_eq!((a.events_30d, d.events_30d), (Some(1), None));
    assert_eq!((&d.seen_on_no_other, &d.history), (&None, &None));
    let not_collected = MissingWord::NotCollected;
    let words =
        ["events_30d", "seen_on_no_other", "removals", "history"].map(|f| (f, not_collected));
    let dm = [("dm_without_auth", not_collected)];
    let of_d = [&words[..], &UNMEASURED, &dm].concat();
    assert_eq!(value(&d.missing), missing(&of_d));
    let last = page(second.next.as_deref()).await;
    assert_eq!((urls(&last.items), last.next), (vec![OLD_C], None));
    // an alias has no measurements, so no word says that one is late
    let of_alias = [&words[..], &[("reach", MissingWord::NotMeasured)]].concat();
    assert_eq!(value(&last.items[0].missing), missing(&of_alias));

    let q = query_of(&db, listed(&[A, DORMANT], true)).await;
    let only: Vec<(String, Option<u64>)> = list(&q)
        .await
        .into_iter()
        .map(|i| (i.url, i.events_30d))
        .collect();
    let want = [
        (A, Some(1)),
        (B, None),
        (C, None),
        (DORMANT, None),
        (OLD_C, None),
    ];
    assert_eq!(only, want.map(|(url, n)| (url.to_owned(), n)));
}

// Property (#2749): where collect does not run, as with `relays = []` over an imported record, a list that names no scope
// and no order holds every relay of the registry, the one with the most events of the record first, up to the last closed
// day and whatever their dates; the dormant relays are found by their state, and the page is cut after the sort. An
// alias has no number of its own. Where collect runs, the same filter gives what collect reads, a relay has that number
// with `sort=events` alone, and `state=dormant` finds a relay there too. Source of truth: the rows of `installation`.
#[tokio::test]
async fn list_of_an_imported_record() {
    let db = installation().await;
    let off = query_of(&db, listed(&[], false)).await;
    let of = async |q: &Query, filter: &RelayFilter, after: Option<&str>| {
        q.relays(filter, 2, after, ANSWER).await.unwrap()
    };
    let every = RelayFilter::default();
    let shown = |items: &[RelayItem]| -> Vec<(String, Option<u64>)> {
        items
            .iter()
            .map(|i| (i.url.clone(), i.events.flatten()))
            .collect()
    };
    let owned = |rows: &[(&str, Option<u64>)]| -> Vec<(String, Option<u64>)> {
        rows.iter().map(|(u, n)| ((*u).to_owned(), *n)).collect()
    };
    let first = of(&off, &every, None).await;
    assert_eq!((first.scope, first.matching), (Scope::Known, 5));
    let largest = [(B, Some(205)), (A, Some(101))];
    assert_eq!(shown(&first.items), owned(&largest));
    let second = of(&off, &every, first.next.as_deref()).await;
    assert_eq!(
        shown(&second.items),
        owned(&[(DORMANT, Some(70)), (C, Some(9))])
    );
    let last = of(&off, &every, second.next.as_deref()).await;
    assert_eq!(shown(&last.items), owned(&[(OLD_C, None)]));

    let on = query(&db).await;
    let live = of(&on, &every, None).await;
    assert_eq!((live.scope, live.matching), (Scope::Collected, 3));
    assert_eq!(shown(&live.items), owned(&[(C, None), (B, None)]));
    assert!(
        live.items.iter().all(|i| i.events.is_none()),
        "counted for no reader"
    );
    let by_events = RelayFilter {
        sort: Some(Sort::Events),
        ..RelayFilter::default()
    };
    assert_eq!(
        shown(&of(&on, &by_events, None).await.items),
        owned(&largest)
    );
    let dormant = RelayFilter {
        state: vec![RelayState::Dormant],
        ..RelayFilter::default()
    };
    for q in [&off, &on] {
        let found = of(q, &dormant, None).await;
        assert_eq!(
            (found.scope, urls(&found.items)),
            (Scope::Known, vec![DORMANT])
        );
        assert!(!found.links.self_.unwrap().contains("scope"));
    }
}

fn listed(relays: &[&str], runs: bool) -> Collect {
    Collect {
        runs,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: Relays::List(relays.iter().map(|u| url(u)).collect()),
    }
}

// Property: each item of the list has the three fields of the document of its relay, null and with the same word where
// the document has none. A relay with no event of the month has no share, so no object and no word; one with events of
// which none is on it alone has 0. A relay that was never asked has no history, whatever its events. Source of truth:
// the rows of `installation`: of 20 events of C up to the run of 2026-11 five are on no other relay, and its 20 days
// are those of its two addresses.
#[tokio::test]
async fn relay_list_v04_fields() {
    let db = installation().await;
    let q = query(&db).await;
    for item in list(&q).await {
        let doc = relay(&q, &item.url).await;
        assert_eq!(doc.collected, item.collected, "{}", item.url);
        let Some(of) = &doc.collection else {
            assert!(!item.collected, "{}", item.url);
            assert_eq!(value(&doc.missing)["collection"], "not_collected");
            continue;
        };
        // no audit compared any of them
        let with =
            |field| missing(&[&UNMEASURED[..], &[(field, MissingWord::NotAudited)]].concat());
        assert_eq!(value(&item.missing), with("removals"), "{}", item.url);
        let in_doc = with("collection.removals");
        assert_eq!(value(&doc.missing), in_doc, "{}", item.url);
        assert_eq!(item.events_30d, of.events_30d, "{}", item.url);
        assert_eq!(item.seen_on_no_other, of.seen_on_no_other, "{}", item.url);
        let [in_list, in_doc] = [&item.history, &of.history].map(|h| {
            let h = h.as_ref()?;
            Some((h.reach, h.last_status))
        });
        assert_eq!(in_list, in_doc, "{}", item.url);
    }

    let c = collection(&q, C).await;
    let days = [("2026-11-28", 4), ("2026-11-29", 5)];
    let days = days.map(|(day, events)| DayEvents {
        day: day.to_owned(),
        events,
    });
    assert_eq!((c.events_30d, c.days), (Some(9), Some(days.to_vec())));
    assert_eq!(c.complete_to.as_deref(), Some("2026-12-09"));
    let history = c.history.unwrap();
    let reach = HistoryReach {
        t_from: Some(SINCE),
        uncovered_s: Some(UNCOVERED_C),
        ..HistoryReach::default()
    };
    assert_eq!(history.reach, reach);
    assert_eq!(history.last_status, Some(Status::Interrupted));
    let alone = |events: u64, share: f64, [yes, no, unknown]: [u64; 3]| {
        json!({"month": "2026-11", "as_of": "2026-12-08", "events": events, "share": share,
               "declared": {"yes": yes, "no": no, "unknown": unknown}})
    };
    let of_c = value(&c.seen_on_no_other);
    let a = collection(&q, A).await;
    let of_a = value(&a.seen_on_no_other);
    for (got, want) in [
        (of_c, alone(5, 0.25, [3, 1, 1])),
        (of_a, alone(0, 0.0, [0; 3])),
    ] {
        for (field, want) in want.as_object().unwrap() {
            assert_eq!(&got[field], want, "{field}");
        }
    }
    let history = a.history.unwrap();
    assert_eq!(
        (history.reach, history.last_status),
        (HistoryReach::default(), Some(Status::RefusedAuth))
    );
    let b = collection(&q, B).await;
    assert_eq!(
        (b.events_30d, b.seen_on_no_other, b.history),
        (Some(5), None, None)
    );
}

/// What collect says of the relays, at its tick `at_ms`.
async fn said(db: &TempDb, states: &[(u32, &str)], at_ms: i64, more: &str) {
    let mut sql = format!(
        "INSERT INTO governor (id, at, credit, cap, live, bulk, guard, delayed, rejected, disk_free, wanted, reason, stages) \
         VALUES (1, now(), 0, 0, 'reading', 'may_start', 'none', 0, 0, 0, 0, '', '{{\"collect\": {{\"at_ms\": {at_ms}{more}}}}}') \
         ON CONFLICT (id) DO UPDATE SET stages = EXCLUDED.stages, guard = 'none';"
    );
    for (relay, state) in states {
        sql.push_str(&format!(
            "INSERT INTO relay_status (relay, at, socket, attempts, history) \
             VALUES ({relay}, now(), 'connected', 0, '{state}') \
             ON CONFLICT (relay) DO UPDATE SET history = EXCLUDED.history;"
        ));
    }
    db.postgres().batch_execute(&sql).await.unwrap();
}

// Property: how far back a relay is comes from what its sessions covered and live read, whatever they asked and whatever
// `since` is; a session that covered nothing changes only the status, and a revisit covers as any other session, but its
// status says nothing and it alone is no history; a session of the present state of people is no history at all, whatever
// it covered. Collect says whether it goes on: with no row there is no word; a state stands with the time of the tick,
// and `asking` is `stopped` once collect stopped or was killed, or the disk holds history. Up to now counts as read only
// for two days. Source of truth: docs/spec/api.md#res-relay, the sessions of `installation`, and the wall clock before
// and after each answer.
#[tokio::test]
async fn history_reach() {
    let db = installation().await;
    let q = query(&db).await;
    let history = async |of| collection(&q, of).await.history;
    let at = NOVEMBER + 21 * DAY;
    let early = asked(SINCE - DAY, SINCE);
    let nothing = (SINCE, SINCE);
    session(
        &db,
        (8, 3, "neg"),
        &early,
        nothing,
        (at, at + 1),
        "violation",
    )
    .await;
    configure(&db, D - 20, SINCE + 9 * DAY, "all").await;
    let c = history(C).await.unwrap();
    assert_eq!(c.last_status, Some(Status::Violation));
    let of_c = |uncovered_s| HistoryReach {
        t_from: Some(SINCE),
        uncovered_s: Some(uncovered_s),
        ..HistoryReach::default()
    };
    assert_eq!(c.reach, of_c(UNCOVERED_C));

    // of C and of B, which history never asked: one day more, of a window that starts before all others
    let day = (SINCE + 20 * DAY, SINCE + 21 * DAY);
    let mut filter = asked(SINCE - 2 * DAY, day.1);
    filter["revisit"] = json!(true);
    for (id, relay) in [(9, 3), (10, 2)] {
        let session = (id, relay, "req");
        self::session(&db, session, &filter, day, (at + 2, at + 3), "interrupted").await;
    }
    let c = history(C).await.unwrap();
    assert_eq!(
        (c.reach, c.last_status),
        (of_c(UNCOVERED_C - DAY), Some(Status::Violation))
    );
    assert_eq!(history(B).await, None);

    // of C and of B: old profiles and lists alone, down to the first second
    let mut filter = asked(0, SINCE);
    (filter["kept"], filter["present"]) = (
        json!([[0, 0], [3, 3], [62, 62], [10_002, 10_002]]),
        json!(true),
    );
    for (id, relay, status) in [(11, 3, "refused_auth"), (12, 2, "ok")] {
        let session = (id, relay, "req");
        self::session(&db, session, &filter, (0, SINCE), (at + 4, at + 5), status).await;
    }
    let c = history(C).await.unwrap();
    assert_eq!(
        (c.reach, c.last_status),
        (of_c(UNCOVERED_C - DAY), Some(Status::Violation))
    );
    assert_eq!(history(B).await, None);

    insert(
        &db,
        "relay_span",
        "relay, first_ca, last_ca",
        &["3, 77, 88"],
    )
    .await;
    let ms = |s: u64| i64::try_from(s * 1000).unwrap();
    let tick = ms(now());
    said(&db, &[(2, "asking"), (3, "asking")], tick, "").await;
    let before = now();
    let c = history(C).await.unwrap().reach;
    // the last thing read is weeks old, so the time to now is not read
    let to_now = |now: u64| now - (at + 8) + UNCOVERED_C - DAY;
    let unread = c.uncovered_s.unwrap();
    assert!(
        (to_now(before)..=to_now(now())).contains(&unread),
        "{unread}"
    );
    let want = HistoryReach {
        state: Some(HistoryState::Asking),
        state_ms: Some(tick),
        oldest_event: Some(77),
        ..of_c(unread)
    };
    assert_eq!(c, want);
    let b = history(B).await.unwrap();
    let of_b = HistoryReach {
        state: Some(HistoryState::Asking),
        state_ms: Some(tick),
        ..HistoryReach::default()
    };
    // the revisit alone covered a day of it
    assert_eq!((b.reach.state, b.last_status), (of_b.state, None));
    assert_eq!(b.reach.t_from, Some(day.0));
    // no session at all
    said(&db, &[(1, "not_asked")], tick, "").await;
    assert_eq!(
        history(A).await.unwrap().reach.state,
        Some(HistoryState::NotAsked)
    );

    let read_to = ms(at + 2 * DAY);
    for (tick, more, guard, want) in [
        (read_to, "", "none", HistoryState::Stopped),
        (tick, ", \"stopped\": true", "none", HistoryState::Stopped),
        (tick, "", "history", HistoryState::Stopped),
        (tick, "", "none", HistoryState::Asking),
    ] {
        said(&db, &[], tick, more).await;
        let guard = format!("UPDATE governor SET guard = '{guard}'");
        db.postgres().batch_execute(&guard).await.unwrap();
        let c = history(C).await.unwrap().reach;
        assert_eq!(
            (c.state, c.state_ms),
            (Some(want), Some(tick)),
            "{tick} {more} {guard}"
        );
        // the time since the last thing read, weeks ago, is not read, whether collect runs or not
        assert!(c.uncovered_s.unwrap() >= to_now(before), "{tick}");
    }
    // `transfer_per_month` gives history nothing more today: the credit is 0 until 00:00 UTC, or the next month
    said(&db, &[], tick, "").await;
    let used =
        "UPDATE governor SET stages = jsonb_set(stages, '{store}', '{\"quota_used\": true}')";
    db.postgres().batch_execute(used).await.unwrap();
    let c = history(C).await.unwrap().reach;
    assert_eq!(c.state, Some(HistoryState::Stopped));

    said(&db, &[(3, "done")], read_to, "").await;
    let c = history(C).await.unwrap().reach;
    assert_eq!(
        (c.state, c.state_ms),
        (Some(HistoryState::Done), Some(read_to))
    );
}

/// The first and the last second of the closed session of every kind of B, and that nothing is left to ask it.
async fn read_whole(db: &TempDb, to: u64) {
    let filter = asked(0, to);
    session(db, (20, 2, "req"), &filter, (0, to), (to, to + 5), "ok").await;
}

// Property: a relay with nothing left to ask is not all read once collect stands still for more than two days: what came
// since then is not read, and is named in its length. A stop of less takes nothing from it. Source of truth:
// docs/spec/api.md#history ("up to now when that is more than 48 h ago"), and the wall clock before and after the answer.
#[tokio::test]
async fn a_long_stop_is_not_all_of_it() {
    let db = installation().await;
    let q = query(&db).await;
    let stop = now() - 20 * DAY;
    read_whole(&db, stop).await;
    said(
        &db,
        &[(2, "done")],
        i64::try_from(stop * 1000).unwrap(),
        ", \"stopped\": true",
    )
    .await;
    let before = now();
    let b = collection(&q, B).await.history.unwrap().reach;
    let missed = b.uncovered_s.unwrap();
    assert!((before - stop..=now() - stop).contains(&missed), "{missed}");
    assert_eq!(b.to_string(), "from the start, but for 20 d");

    let stop = now() - DAY;
    read_whole(&db, stop).await;
    said(
        &db,
        &[],
        i64::try_from(stop * 1000).unwrap(),
        ", \"stopped\": true",
    )
    .await;
    let b = collection(&q, B).await.history.unwrap().reach;
    assert_eq!(
        (b.uncovered_s, b.to_string().as_str()),
        (Some(0), "all of it, from the start")
    );
}

// Property: what a removal of the oldest months left out is no hole: the past of the relay begins after the newest of
// these months, also where an older one had no event and so is not among them, as the time before 2020 is not. Source of
// truth: docs/spec/api.md#history (`all that is asked` when `keep` leaves older time out) and docs/spec/collect.md
// #history-asks (the bottom that `keep` sets); 2021-04-01 by `date -u -d 2021-04-01 +%s`.
#[tokio::test]
async fn history_begins_after_the_removed_months() {
    let db = installation().await;
    let q = query(&db).await;
    let to = now();
    read_whole(&db, to).await;
    let ms = i64::try_from(to * 1000).unwrap();
    said(&db, &[(2, "done")], ms, "").await;
    let words = async || collection(&q, B).await.history.unwrap().reach.to_string();
    assert_eq!(words().await, "all of it, from the start");
    insert(
        &db,
        "prune_log",
        "id, at, what, arg, tables, state, step, rows, updated",
        &["1, now64(3), 'keep', '[202103]', ['events'], 'done', 3, 5, now64(3)"],
    )
    .await;
    let b = collection(&q, B).await.history.unwrap().reach;
    assert_eq!((b.t_from, b.uncovered_s), (Some(1_617_235_200), Some(0)));
    assert_eq!(words().await, "all that is asked, from 2021-04");
}

// Property: a window that the operator asked (`"sync":true`) apart from the history of its relay moves neither how far back
// that goes nor what is missing in it, and its end is no status of the history; a relay with nothing else has none, and
// with a word of collect one that covered nothing. What it covered stays covered, as history asks it no more, and one that
// touches the history makes it longer. Source of truth: docs/spec/api.md#history, the sessions of `installation` and the
// windows by hand.
#[tokio::test]
async fn a_window_of_the_operator_is_no_history() {
    let db = installation().await;
    let q = query(&db).await;
    let history = async |of| collection(&q, of).await.history;
    let sync =
        async |(id, relay): (u32, u32), asked_from: u64, window: (u64, u64), status: &str| {
            let mut filter = asked(asked_from, window.1);
            filter["sync"] = json!(true);
            let at = NOVEMBER + 25 * DAY + u64::from(id);
            session(
                &db,
                (id, relay, "req"),
                &filter,
                window,
                (at, at + 1),
                status,
            )
            .await;
        };
    let of_c = |t_from, uncovered_s| History {
        reach: HistoryReach {
            t_from: Some(t_from),
            uncovered_s: Some(uncovered_s),
            ..HistoryReach::default()
        },
        last_status: Some(Status::Interrupted),
    };
    assert_eq!(history(C).await, Some(of_c(SINCE, UNCOVERED_C)));
    for (id, relay) in [(20, 3), (21, 2)] {
        let day = (SINCE - 100 * DAY, SINCE - 99 * DAY);
        sync((id, relay), day.0, day, "ok").await;
        let nothing = (SINCE - 200 * DAY, SINCE - 200 * DAY);
        sync((id + 10, relay), nothing.0 - DAY, nothing, "violation").await;
    }
    assert_eq!(history(B).await, None);
    assert_eq!(history(C).await, Some(of_c(SINCE, UNCOVERED_C)));

    let inside = (SINCE + 22 * DAY, SINCE + 23 * DAY);
    sync((40, 3), inside.0, inside, "ok").await;
    assert_eq!(history(C).await, Some(of_c(SINCE, UNCOVERED_C - DAY)));
    let below = (SINCE - DAY, SINCE);
    sync((41, 3), below.0, below, "ok").await;
    assert_eq!(history(C).await, Some(of_c(SINCE - DAY, UNCOVERED_C - DAY)));

    let tick = i64::try_from(now() * 1_000).unwrap();
    said(&db, &[(2, "asking")], tick, "").await;
    let b = history(B).await.unwrap();
    assert_eq!((b.reach.t_from, b.last_status), (None, None));
    assert_eq!(b.reach.to_string(), "nothing yet, still asking");
}

// Property: a month whose covered relays have 0.7 of the events of the months before has low coverage on the object of
// every relay, and each number is still there. Source of truth: the counts by hand, 9 of 10 relays and 70 of 100
// events, and the limit 0.8 of docs/spec/api.md#denominators.
#[tokio::test]
async fn collection_low_coverage() {
    let db = database().await;
    db.make_views().await;
    let name = |id: u32| format!("wss://r{id}.example.com");
    let relays: Vec<R> = (1..=10)
        .map(|id| R::active(id, &name(id), id, "up"))
        .collect();
    world::registry(&db, &relays).await;
    configure(&db, D - 90, 0, "all").await;
    for id in 1..=10_u32 {
        let events = match id {
            1 => 62,
            10 => 30,
            _ => 1,
        };
        let october = D - 60;
        insert(
            &db,
            "relay_day",
            "relay, day, ins, n, readded",
            &[&format!("{id}, {october}, {D}, {events}, 0")],
        )
        .await;
        insert(
            &db,
            "relay_kind_month",
            "relay, month, kind, ins, n",
            &[&format!("{id}, 202611, 1, {D}, 10")],
        )
        .await;
        insert(
            &db,
            "seen_only_here",
            "relay, month, declared, n, as_of",
            &[&format!("{id}, 202611, 'yes', {id}, {D}")],
        )
        .await;
        let covered = if id == 10 { 0 } else { 30 * DAY };
        insert(
            &db,
            "coverage_month",
            "relay, month, access, method, covered_s, window_s, kinds_skipped, as_of",
            &[&format!(
                "{id}, 202611, 'anon', 'req', {covered}, {}, [], {D}",
                30 * DAY
            )],
        )
        .await;
        let window = (NOVEMBER, NOVEMBER + covered);
        let at = u64::from(D) * DAY;
        session(
            &db,
            (id, id, "req"),
            &asked(NOVEMBER, NOVEMBER + 30 * DAY),
            window,
            (at, at + 5),
            "ok",
        )
        .await;
    }
    for table in ["relay_day", "relay_kind_month", "coverage_month"] {
        done(&db, table, D, "ok").await;
    }
    ran(&db, json!({"202611": D})).await;

    let q = query(&db).await;
    let items = list(&q).await;
    assert_eq!(items.len(), 10);
    for item in items {
        let id: u64 = item
            .url
            .trim_matches(|c: char| !c.is_ascii_digit())
            .parse()
            .unwrap();
        let of = collection(&q, &item.url).await.seen_on_no_other.unwrap();
        assert_eq!(item.seen_on_no_other.as_ref(), Some(&of), "{id}");
        assert_eq!((of.events, of.declared.yes), (id, id));
        assert_eq!(
            (of.relays_covered, of.relays_collected),
            (Some(9), Some(10))
        );
        assert_eq!(
            (of.weighted_share, of.low_coverage),
            (Some(0.7), Some(true))
        );
    }
}

// Property: a value that is not there is null with the word of its cause, on the list and on the document alike, and
// never a 0 or an error: before the first closed day, before the run of the job for the last complete month, with a
// month that is not recorded, and with collect off. A table that is being rebuilt answers its last good state. Source of
// truth: docs/spec/api.md#conventions, "Missing words", and the rows of `installation`.
#[tokio::test]
async fn collection_not_there() {
    let db = installation().await;
    let q = query(&db).await;
    // the words of C on its item and on its document, which has `days` too; its history is there whatever the rest
    let words = async |of: &[(&str, MissingWord)]| {
        let doc = Box::pin(relay(&q, C)).await;
        let with_days = of.iter().flat_map(|(field, word)| {
            let days = (*field == "events_30d").then(|| ("collection.days".to_owned(), *word));
            [(format!("collection.{field}"), *word)]
                .into_iter()
                .chain(days)
        });
        // the words of the fields of `facts_of_a_choice`, which has each of them
        let without = |doc: &Missing| {
            let others = [
                "dm_without_auth",
                "declared_by",
                "removals",
                "arrived_first",
            ];
            let mut of = value(doc);
            let of_these = |field: &str| {
                let name = field.trim_start_matches("collection.");
                !others.contains(&name) && UNMEASURED.iter().all(|(f, _)| *f != field)
            };
            of.as_object_mut()
                .unwrap()
                .retain(|field, _| of_these(field));
            of
        };
        assert_eq!(without(&doc.missing), value(&Missing(with_days.collect())));
        let items = Box::pin(list(&q)).await;
        let item = items.into_iter().find(|i| i.url == C).unwrap();
        assert_eq!(without(&item.missing), missing(of));
        let c = doc.collection.unwrap();
        assert!(c.history.is_some() && item.history.is_some());
        assert_eq!(
            (c.events_30d, &c.seen_on_no_other),
            (item.events_30d, &item.seen_on_no_other)
        );
        assert_eq!(c.events_30d.is_some(), c.days.is_some());
        (c.events_30d, c.seen_on_no_other.map(|s| s.events))
    };
    assert_eq!(words(&[]).await, (Some(9), Some(5)));

    done(&db, "relay_day", D, "rebuilding").await;
    assert_eq!(words(&[]).await, (Some(9), Some(5)));

    // the job ran for the months before the last complete one, or on a day that is not closed for the other tables
    let not_yet = ("seen_on_no_other", MissingWord::NotYet);
    for runs in [
        json!({"202610": D}),
        json!({"202611": D + 1}),
        json!("no list"),
    ] {
        ran(&db, runs).await;
        assert_eq!(words(&[not_yet]).await, (Some(9), None));
    }
    ran(&db, json!({"202611": 20795})).await;

    // a month of the 30 days has an event that came while provenance was off, after the run of the month before
    configure(&db, D, SINCE, "off").await;
    insert(
        &db,
        "kind_day",
        "day, kind, ins, n",
        &["20790, 1, 20796, 1", "20785, 1, 20793, 1"],
    )
    .await;
    insert(
        &db,
        "seen_day",
        "month, ins, events",
        &["'2026-12-01', 20796, 1", "'2026-11-01', 20793, 1"],
    )
    .await;
    for table in ["kind_day", "seen_day"] {
        done(&db, table, D, "ok").await;
    }
    let events = ("events_30d", MissingWord::NotRecorded);
    assert_eq!(words(&[events]).await, (None, Some(5)));
    // and one of the month itself, on the day of its run
    configure(&db, D - 1, SINCE, "off").await;
    insert(
        &db,
        "seen_day",
        "month, ins, events",
        &["'2026-11-01', 20795, 1"],
    )
    .await;
    let alone = ("seen_on_no_other", MissingWord::NotRecorded);
    assert_eq!(words(&[events, alone]).await, (None, None));

    run(&db, "TRUNCATE TABLE derived_state").await;
    let events = ("events_30d", MissingWord::NotYet);
    assert_eq!(words(&[events, not_yet]).await, (None, None));

    let q = query_of(&db, listed(&[C], false)).await;
    assert_eq!(relay(&q, C).await.collection, None);
    assert!(
        list(&q)
            .await
            .iter()
            .all(|i| !i.collected && i.events_30d.is_none() && i.history.is_none())
    );
}

// Property: a value that changes between two pages fails no page, and the cursor keeps the place of the value that it
// was given for: a relay that grew over it is not on the second page, one that shrank below it comes again. A text
// that is no cursor is refused. Source of truth:
// docs/spec/api.md#res-relays, "What is not there yet", and #pagination.
#[tokio::test]
async fn list_value_changes_between_pages() {
    let db = installation().await;
    let q = query(&db).await;
    let page = async |after: &str| q.relays(&known(), 2, Some(after), ANSWER).await;
    let first = q.relays(&known(), 2, None, ANSWER).await.unwrap();
    assert_eq!(urls(&first.items), [C, B]);
    let next = first.next.unwrap();

    insert(
        &db,
        "relay_day",
        "relay, day, ins, n, readded",
        &["1, 20786, 20796, 60, 0"],
    )
    .await;
    assert_eq!(urls(&page(&next).await.unwrap().items), [DORMANT, OLD_C]);
    run(
        &db,
        "ALTER TABLE relay_day DELETE WHERE relay = 3 AND day = toDate(20786) SETTINGS mutations_sync = 2",
    )
    .await;
    assert_eq!(urls(&page(&next).await.unwrap().items), [C, DORMANT]);

    let refused = |answer: Result<_, ReadError>| match answer {
        Err(ReadError::InvalidFilter { errors }) => errors[0].field.clone(),
        other => panic!("{other:?}"),
    };
    for text in ["", "abc", "eyJrIjpbXX0", "🜂"] {
        assert_eq!(refused(page(text).await), "cursor", "{text}");
    }
}

// Property: a read of the record values over the budget of the request is `422 query-too-broad`, whose fix is SQL, on
// the list and on the document: never an answer without them. Source of truth: docs/spec/api.md#budget.
#[tokio::test]
async fn collection_over_the_budget() {
    let db = installation().await;
    let q = query(&db).await;
    let small = budget(4);
    for e in [
        q.relays(&known(), 2, None, small).await.unwrap_err(),
        q.relay(&url(C), small).await.unwrap_err(),
    ] {
        assert_eq!(too_broad(&e), (None, vec!["use SQL for scans".to_owned()]));
    }
}

// Property: the list and the document of each relay answer over a record of any age: they read of `relay_day` the days
// that the values are of, and not the years before them, so a table over the budget of the request is no error, also
// where collect does not run and the list counts the events of all days. The
// document of a relay that collect does not read, a dormant one or an old address, reads nothing of the record: it
// answers also where that of a collected relay needs all its days, as `relay_span` has no row of it. Source of truth: a
// table of six times the rows of the budget.
#[tokio::test]
async fn collection_of_an_old_record() {
    let db = installation().await;
    let whole = format!("3, 202611, 'anon', 'req', {0}, {0}, [], {D}", 30 * DAY);
    let columns = "relay, month, access, method, covered_s, window_s, kinds_skipped, as_of";
    insert(&db, "coverage_month", columns, &[&whole]).await;
    run(
        &db,
        &format!(
            "INSERT INTO relay_day (relay, day, ins, n) \
             SELECT 1 + number % 4, toDate(intDiv(number, 16)), {D} - intDiv(number, 4) % 4, 1 FROM numbers(300000)"
        ),
    )
    .await;
    let spans = "INSERT INTO relay_span SELECT relay, min(toUInt64(toUInt16(day))) * 86400, 0, NULL, NULL \
                 FROM relay_day GROUP BY relay";
    run(&db, spans).await;
    done(&db, "coverage_month", D, "ok").await;

    let q = query(&db).await;
    let small = budget(50_000);
    let list = q.relays(&known(), 100, None, small).await.unwrap();
    let c = list.items.iter().find(|i| i.url == C).unwrap();
    let no_other = c.seen_on_no_other.as_ref().unwrap();
    assert_eq!((c.events_30d, no_other.events), (Some(9), 5));
    // A and C have a session, and C alone covered the month
    let of = (no_other.relays_covered, no_other.relays_collected);
    assert_eq!(of, (Some(1), Some(2)));
    let doc = q.relay(&url(C), small).await.unwrap();
    assert_eq!(doc.collection.unwrap().seen_on_no_other, c.seen_on_no_other);
    // `events` is the one value that reads every day, so where it does not fit the list says so and has the rest
    let off = query_of(&db, listed(&[], false)).await;
    let every = RelayFilter::default();
    let list = off.relays(&every, 100, None, small).await.unwrap();
    assert_eq!((list.matching, &*list.items[0].url), (5, A));
    let over =
        |i: &RelayItem| value(&i.missing)["events"] == "over_budget" && i.events == Some(None);
    assert!(over(&list.items[0]), "{:?}", list.items[0]);
    let list = off.relays(&every, 100, None, ANSWER).await.unwrap();
    assert!(list.items[0].events.flatten() > Some(75_000));

    run(&db, "TRUNCATE TABLE relay_span").await;
    too_broad(&q.relay(&url(C), small).await.unwrap_err());
    for of in [DORMANT, OLD_C] {
        let doc = q.relay(&url(of), small).await.unwrap();
        assert_eq!(doc.collection, None, "{of}");
    }
}

// Property: each item of the relay list has the reach that the relay has in `stats relay-reach`, with the measured time
// as one number, of a relay that collect does not read too; one with no share has null and `not_measured`, never 0, and
// comes last under `sort=reachable_share`, also behind one that was never reached, and by its URL. With no census
// running every reach is `not_measured`, and `not_yet` before it has ended a day. Source of truth: the document of `relay-reach`, and the order on paper.
#[tokio::test]
async fn reach_in_the_list() {
    let db = installation().await;
    insert(
        &db,
        "relay_reach",
        "relay, day, reachable_s, unreachable_s, unknown_s, refused_s, checks, open_ms, read_ms",
        &[
            "1, 20796, 0, 80000, 6400, 0, 9, [], []",
            "2, 20796, 40000, 40000, 6400, 0, 4, [5], []",
            // the old address of C stands for a day that C has none of
            "3, 20796, 60000, 20000, 6400, 0, 5, [5], []",
            "5, 20795, 80000, 0, 6400, 0, 5, [5], []",
            "4, 20796, 86400, 0, 0, 0, 5, [5], []",
        ],
    )
    .await;
    let q = query(&db).await;
    for item in list(&q).await {
        // an alias will have none
        let word = if item.url == OLD_C {
            "not_measured"
        } else {
            "not_yet"
        };
        assert_eq!(value(&item.missing)["reach"], word, "{}", item.url);
    }
    done(&db, "relay_reach", D, "ok").await;
    let page = Paging {
        limit: 500,
        after: None,
    };
    let ask = RelayReachAsk::default();
    let reach = value(&stats::relay_reach(&q, &ask, page, ANSWER).await.unwrap());
    let sorted = RelayFilter {
        sort: Some(Sort::ReachableShare),
        ..known()
    };
    let items = q.relays(&sorted, 100, None, ANSWER).await.unwrap().items;
    assert_eq!(urls(&items)[..4], [DORMANT, C, A, B]);
    for item in &items {
        let of = reach["items"].as_array().unwrap().iter();
        let of = of.clone().find(|i| i["relay"] == *item.url);
        let word = value(&item.missing).get("reach").cloned();
        match of.filter(|i| !i["reachable_share"].is_null()) {
            Some(of) => {
                let measured =
                    of["reachable_s"].as_u64().unwrap() + of["unreachable_s"].as_u64().unwrap();
                // of the three relays of clearnet with a share
                let place = [DORMANT, C, A].iter().position(|u| *u == item.url).unwrap() + 1;
                let want = json!({"reachable_share": of["reachable_share"], "measured_s": measured,
                    "unknown_s": of["unknown_s"], "place": place, "places": 3});
                assert_eq!(value(&item.reach), want);
                assert_eq!(relay(&q, &item.url).await.reach, item.reach);
                assert_eq!(word, None, "{}", item.url);
            }
            None => {
                assert_eq!((&item.reach, word), (&None, Some(json!("not_measured"))));
            }
        }
    }
    // a page ends and starts among the shares and the nulls as anywhere
    let mut walked = Vec::new();
    let mut after = None;
    loop {
        let page = q
            .relays(&sorted, 1, after.as_deref(), ANSWER)
            .await
            .unwrap();
        walked.extend(page.items);
        let Some(next) = page.next else { break };
        after = Some(next);
    }
    assert_eq!(urls(&walked), urls(&items));

    let stopped = "UPDATE role_status SET state = 'stopped'";
    db.postgres().batch_execute(stopped).await.unwrap();
    for item in list(&q).await {
        assert_eq!(item.reach, None);
        assert_eq!(value(&item.missing)["reach"], "not_measured");
    }
}

/// What an audit of `relay` compared: a session that ended at `ended` with this status.
async fn audit(db: &TempDb, id: u32, relay: u32, ended: u64, status: &str, compared: u32) {
    let filter = asked(SINCE, SINCE + DAY);
    let (from, to, started) = (SINCE, SINCE + DAY, ended - 5);
    let row = format!(
        "{id}, {relay}, 'anon', 'neg', '{filter}', {from}, {to}, {started}, {ended}, '{status}', {compared}"
    );
    let columns =
        "id, relay, access, method, filter, t_from, t_to, started, ended, status, compared";
    insert(db, "sessions", columns, &[&row]).await;
}

// Property (`query::removals_not_audited`): a relay has the facts of a choice that the statistics count, in its document
// and in the list alike: the authors that name it with the share of its events, collected or not; when an audit compared
// it, with the newest horizon of an anonymous one, and beside it that of each kind that it drops sooner, which is never
// the one of the relay; the direct messages of 30 insert days that it gave with no login; what it dropped in the last
// complete month. "Not audited" is of a relay that no audit that ended ok compared, with no share, also when a walk found
// events gone there, and the order by that share puts it last. Source of truth: the rows below, counted by hand, and
// docs/spec/api.md#relay-facts.
#[tokio::test]
async fn facts_of_a_choice() {
    let db = installation().await;
    let at = NOVEMBER + 22 * DAY;
    insert(
        &db,
        "relay_list_stats",
        "class, key, authors, declarations, write_authors, read_authors, as_of",
        &[
            &format!("'relay', '3', 7, 8, 7, 1, {D}"),
            &format!("'relay', '4', 2, 2, 2, 0, {D}"),
            &format!("'size', '3', 900, 0, 0, 0, {D}"),
        ],
    )
    .await;
    insert(
        &db,
        "relay_declared",
        "relay, events, declared, authors_seen, declared_authors",
        &["3, 20, 5, 9, 2", "2, 4, 0, 3, 0"],
    )
    .await;
    insert(
        &db,
        "restricted_served",
        "relay, month, kind, ins, events",
        &[
            "2, '2026-11-01', 4, 20767, 3",
            "2, '2026-10-01', 1059, 20796, 2",
            // application data, a day before the 30 and a day that is not closed
            "2, '2026-11-01', 78, 20796, 50",
            "2, '2026-11-01', 4, 20766, 100",
            "2, '2026-11-01', 4, 20797, 1000",
            "3, '2026-11-01', 30078, 20796, 9",
        ],
    )
    .await;
    // of B with no horizon over 3 days, of A that failed, of the old address of C with one
    audit(&db, 21, 2, at, "ok", 100).await;
    audit(&db, 22, 1, at, "violation", 100).await;
    audit(&db, 23, 5, at, "ok", 40).await;
    let horizon = |relay: u32, access: &str, at: u64, t_min: u64| {
        format!("{relay}, {at}, 23, '{access}', {SINCE}, {t_min}, 4")
    };
    insert(
        &db,
        "retention",
        "relay, at, session, access, t_from, t_min, n",
        &[
            &horizon(5, "anon", at, at - 9 * DAY),
            &horizon(5, "anon", at - DAY, at - 30 * DAY),
            &horizon(3, "auth", at, at - 40 * DAY),
            // the oldest events of a window are gone: 3 days or less are no limit
            &format!(
                "5, {at}, 23, 'anon', {}, {}, 1",
                at - 5 * DAY,
                at - 5 * DAY + 60
            ),
            &format!("2, {at}, 21, 'anon', {}, {}, 1", at - 5 * DAY, at - 2 * DAY),
        ],
    )
    .await;
    // Of the kind 1 alone: on C later than that of the relay, by the same audit; on B, which has no other one. One of the
    // kind 7 on B, over 2 days, is no limit either.
    let of_kind = |relay: u32, t_min: u64, kind: u16| {
        let (below, above) = (kind - 1, kind + 1);
        format!("{relay}, {at}, 23, 'anon', {SINCE}, {t_min}, 12, [(0, {below}), ({above}, 65535)]")
    };
    insert(
        &db,
        "retention",
        "relay, at, session, access, t_from, t_min, n, skipped",
        &[
            &of_kind(5, at - 2 * DAY, 1),
            &of_kind(2, at - 5 * DAY, 1),
            &of_kind(2, SINCE + 2 * DAY, 7),
        ],
    )
    .await;
    insert(
        &db,
        "relay_removal_month",
        "relay, month, w_month, ins, retention, superseded, deleted, expired, unexplained, back, audited",
        &[
            // two passes over one window are the ids of one
            "3, 202611, 202610, 20760, 1, 0, 0, 0, 2, 1, 80",
            "3, 202611, 202610, 20761, 0, 3, 0, 0, 1, 0, 100",
            "3, 202611, 202611, 20761, 0, 0, 1, 1, 0, 0, 50",
            "3, 202612, 202611, 20794, 0, 0, 0, 0, 90, 0, 90",
            "2, 202611, 202610, 20761, 0, 0, 0, 0, 0, 0, 100",
            // found gone by the spot checks of its walks
            "1, 202611, 202610, 20761, 0, 0, 0, 0, 4, 0, 0",
        ],
    )
    .await;
    insert(
        &db,
        "relay_first",
        "relay, month, declared, ins, arrived_first, arrived_live",
        &[
            "3, '2026-11-01', 'yes', 20770, 4, 10",
            "3, '2026-11-01', 'no', 20796, 1, 10",
            "3, '2026-11-01', 'no', 20797, 100, 100",
            "3, '2026-10-01', 'yes', 20745, 50, 60",
            "2, '2026-10-01', 'yes', 20745, 50, 60",
        ],
    )
    .await;

    let q = query(&db).await;
    let items = list(&q).await;
    let day = "2026-12-09";
    let named = |authors: u64, share: Value| json!({"authors": authors, "events_share": share, "as_of": day});
    let ms = |s: u64| s * 1000;
    let kept = |days: u64| json!({"kind": 1, "horizon_s": days * DAY, "observed_ms": ms(at)});
    let removed = |[
        retention,
        superseded,
        deleted,
        expired,
        unexplained,
        back,
        audited,
    ]: [u64; 7],
                   share: Value| {
        json!({"month": "2026-11", "retention": retention, "superseded": superseded, "deleted": deleted,
               "expired": expired, "unexplained": unexplained, "back": back, "audited": audited,
               "unexplained_share": share})
    };
    for (of, declared_by, keeps, dm, removals) in [
        (
            A,
            named(0, Value::Null),
            json!([null, null, null, []]),
            Value::Null,
            removed([0, 0, 0, 0, 4, 0, 0], Value::Null),
        ),
        (
            B,
            named(0, json!(0.0)),
            json!([ms(at), null, null, [kept(5)]]),
            json!({"last": "30d", "events": 5, "as_of": day}),
            removed([0, 0, 0, 0, 0, 0, 100], json!(0.0)),
        ),
        (
            C,
            named(7, json!(0.25)),
            json!([ms(at), 9 * DAY, ms(at), [kept(2)]]),
            Value::Null,
            removed([1, 3, 1, 1, 3, 1, 150], json!(0.02)),
        ),
        (
            DORMANT,
            named(2, Value::Null),
            json!([null, null, null, []]),
            Value::Null,
            Value::Null,
        ),
    ] {
        let item = value(items.iter().find(|i| i.url == of).unwrap());
        let doc = value(&relay(&q, of).await);
        for field in [
            "access",
            "writes",
            "keeps",
            "declared_by",
            "dm_without_auth",
            "reach",
        ] {
            assert_eq!(item[field], doc[field], "{of} {field}");
        }
        assert_eq!(item["declared_by"], declared_by, "{of}");
        let k = &item["keeps"];
        let got = json!([
            k["audited_ms"],
            k["horizon_s"],
            k["observed_ms"],
            k["kinds"]
        ]);
        assert_eq!(got, keeps, "{of}");
        assert_eq!(item["dm_without_auth"], dm, "{of}");
        assert_eq!(item["removals"], removals, "{of}");
        assert_eq!(doc["collection"]["removals"], removals, "{of}");
        let word = &item["missing"]["keeps.audited_ms"];
        assert_eq!(*word == "not_audited", keeps[0].is_null(), "{of}");
    }
    // the core reads by number what the view of the SQL readers has by URL: one rule
    let view = "SELECT relay, kind, horizon_s FROM bb.retention_horizon ORDER BY access LIMIT 1 BY relay, kind";
    let target = Target {
        database: db.name().to_owned(),
    };
    let view = db.clickhouse().query(&target.statement(view));
    let mut view: Vec<(String, Option<u16>, i64)> = view.fetch_all().await.unwrap();
    view.sort();
    let horizons = |i: &RelayItem| {
        let keeps = i.keeps.as_ref();
        let whole = keeps.and_then(|k| k.horizon_s).map(|s| (None, s));
        let kinds = keeps.map_or(&[][..], |k| &k.kinds);
        let all = kinds.iter().map(|k| (Some(k.kind), k.horizon_s));
        let all = all
            .chain(whole)
            .map(|(kind, s)| (i.url.clone(), kind, i64::try_from(s).unwrap()));
        all.collect::<Vec<_>>()
    };
    let mut listed_here: Vec<_> = items.iter().flat_map(horizons).collect();
    listed_here.sort();
    assert_eq!(listed_here, view);
    assert!(!view.is_empty());
    let first = async |of| value(&collection(&q, of).await.arrived_first);
    let want = json!({"month": "2026-11", "as_of": day, "events": 20, "first": 5, "share": 0.25});
    assert_eq!((first(C).await, first(B).await), (want, Value::Null));

    let sorted = RelayFilter {
        sort: Some(Sort::UnexplainedShare),
        ..known()
    };
    let page = q.relays(&sorted, 100, None, ANSWER).await.unwrap();
    // 0.02, then 0 of 100, then those that no audit compared, by their URL
    assert_eq!(urls(&page.items), [C, B, A, DORMANT, OLD_C]);

    // A relay list at `meta` names no relay, and one at `skip` never comes: no relay has 0 authors then.
    for (level, word) in [
        (Level::Meta, MissingWord::NotMeasured),
        (Level::Skip, MissingWord::NotCollected),
    ] {
        let lists = [(Selector::Kind(Kind(10_002)), level)];
        let q = query_storing(&db, KindPolicy::new(&lists, Level::Full).unwrap()).await;
        for of in [A, C] {
            let doc = relay(&q, of).await;
            assert!(doc.declared_by.is_none(), "{of} {level:?}");
            assert_eq!(value(&doc.missing)["declared_by"], value(&word), "{of}");
        }
    }

    // The requests of one day of the month did not come, or came without their tags: the relay can have deleted on one of
    // them, so the month has no number of `deleted`, and the events with no cause stay. A relay that no audit compared
    // says it too; one whose audit found nothing gone has its 0, and one with no removals says nothing of them. The
    // levels of today do not matter.
    let start = async |hours: u64, levels: &str| {
        let row = format!(
            "{}, 'all', '{levels}', {SINCE}",
            NOVEMBER + 9 * DAY + hours * 3_600
        );
        insert(&db, "config_log", "at, provenance, levels, since", &[&row]).await;
    };
    let full = r#"{"default":"full"}"#;
    for (hours, levels, word) in [
        (0, r#"{"default":"full","62":"meta"}"#, "not_measured"),
        (2, r#"{"default":"full","5":"skip"}"#, "not_collected"),
    ] {
        start(hours, levels).await;
        start(hours + 1, full).await;
        let items = list(&q).await;
        for of in [A, C] {
            let item = value(items.iter().find(|i| i.url == of).unwrap());
            let doc = value(&relay(&q, of).await);
            let removals = &item["removals"];
            assert_eq!(*removals, doc["collection"]["removals"], "{of}");
            assert_eq!(removals["deleted"], Value::Null, "{of}");
            assert_eq!(removals["unexplained"], if of == C { 3 } else { 4 }, "{of}");
            assert_eq!(item["missing"]["removals.deleted"], word, "{of}");
            assert_eq!(doc["missing"]["collection.removals.deleted"], word, "{of}");
        }
        let whole = value(items.iter().find(|i| i.url == B).unwrap());
        assert_eq!(whole["removals"]["deleted"], 0);
        assert_eq!(whole["missing"]["removals.deleted"], Value::Null);
        let far = value(items.iter().find(|i| i.url == DORMANT).unwrap());
        assert_eq!(far["removals"], Value::Null);
        assert_eq!(far["missing"]["removals.deleted"], Value::Null);
        assert_eq!(far["missing"]["removals"], "not_collected");
    }

    // before the first run of the statistics, and with no collect, each says which
    run(&db, "TRUNCATE TABLE derived_state").await;
    let missing = |doc: RelayDoc| {
        let of = value(&doc.missing);
        [
            "declared_by",
            "dm_without_auth",
            "collection.removals",
            "collection.arrived_first",
        ]
        .map(|field| of[field].as_str().map(str::to_owned))
    };
    let words = missing(relay(&q, C).await);
    assert_eq!(words, [(); 4].map(|()| Some("not_yet".to_owned())));
    let off = query_of(&db, listed(&[C], false)).await;
    let words = missing(relay(&off, C).await);
    let not_collected = Some("not_collected".to_owned());
    assert_eq!(words, [not_collected.clone(), not_collected, None, None]);
}

// Property: a page of 100 relays costs the statements of a page of 5: one for all the relays of the list, none for each,
// and no table of the record or of the statistics is read by two of them. Source of truth: `system.query_log`.
#[tokio::test]
async fn list_is_one_read_a_table() {
    let db = installation().await;
    done(&db, "relay_reach", D, "ok").await;
    let q = query(&db).await;
    let few = Reads::from_now(&db).await;
    assert_eq!(list(&q).await.len(), 5);
    let of_few = few.all_so_far(&db).await;

    let relays: Vec<R> = (100..300)
        .map(|id| R::active(id, &format!("wss://n{id}.example.com"), id, "up"))
        .collect();
    world::registry(&db, &relays).await;
    let many = Reads::from_now(&db).await;
    let page = q.relays(&known(), 100, None, ANSWER).await.unwrap();
    assert_eq!((page.items.len(), page.matching), (100, 205));
    let of_many = many.all_so_far(&db).await;
    // The checks and the documents are lookups of the store, which have no comment in the query log.
    let lookups = async |table: &str| -> Vec<String> {
        let sql = format!(
            "SELECT query FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
             AND has(tables, concat(currentDatabase(), '.{table}')) AND log_comment = '' \
             AND query_start_time_microseconds >= '{}'",
            many.0
        );
        db.query_log(&sql, 1).await
    };
    // What the checks say of the relays, with their documents; and of `checks` itself the countries of the addresses and
    // the months that collect read, for `seen_on_no_other`.
    for (table, reads) in [("check_day", 1), ("docs", 1), ("checks", 2)] {
        let sent = lookups(table).await;
        assert_eq!(sent.len(), reads, "{table}: {sent:#?}");
    }
    let texts = |reads: &[common::Read]| -> Vec<String> {
        // the instants of the request are in the text
        let digits = |sql: &str| sql.chars().filter(|c| !c.is_ascii_digit()).collect();
        reads.iter().map(|r| digits(&r.sql)).collect()
    };
    assert_eq!(texts(&of_many), texts(&of_few));
    let mut unique = texts(&of_many);
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), of_many.len(), "a statement was sent twice");
    for table in [
        "sessions",
        "retention",
        "relay_day",
        "relay_removal_month",
        "relay_list_stats",
        "relay_declared",
        "restricted_served",
        "relay_reach",
        "seen_only_here",
    ] {
        let statements = of_many.iter().filter(|r| r.reads(table)).count();
        assert_eq!(statements, 1, "{table}");
    }
}
