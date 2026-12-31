//! The presence of one event through the core, while `coverage_span` tells the lookup which sessions to read
//! (docs/spec/api.md#presence, docs/spec/statistics.md#coverage).

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

#[allow(dead_code)]
#[path = "../../store/tests/lookup/fixture.rs"]
mod fixture;

#[path = "../../bigbrotr/tests/common/schema.rs"]
mod schema;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use bigbrotr_core::doc::{
    DOCUMENTS, EventRelay, Missing, MissingWord, Presence, PresenceWord, RelaySighting, Sought,
};
use bigbrotr_core::nip19::Input;
use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::time::Time;
use bigbrotr_core::url;
use bigbrotr_core::{EventId, Kind, Level};
use bigbrotr_query::{Budget, EventRelayFilter, Query};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use common::whole::Whole as _;
use common::{ANSWER, done, query, query_storing, run, too_broad};
use fixture::{Ev, HOUR, Mv, Rec, Sg, Ss, database, hex_of, instant};

/// The two insert days of the record: 2026-12-09 and the day after.
const D: u16 = 20_796;
const DAY_S: u64 = 86_400;
const DAY_MS: i64 = 86_400_000;
/// 00:00 UTC of 2025-02-01, 2025-03-01, 2025-04-01, 2025-09-01 and 2025-10-01.
const FEBRUARY: u64 = MARCH - 28 * DAY_S;
const MARCH: u64 = 1_740_787_200;
const APRIL: u64 = MARCH + 31 * DAY_S;
const SEPTEMBER: u64 = 1_756_684_800;
const OCTOBER: u64 = SEPTEMBER + 30 * DAY_S;

/// The time `hours` after the start of the insert day `D`, in ms.
fn at(hours: i64) -> i64 {
    i64::from(D) * DAY_MS + hours * HOUR
}

/// One answer: the word, its reason, `absent_as_of` in ms.
type Answer = (String, Option<String>, Option<i64>);

/// The runs of the kinds that a session skipped or kept.
#[derive(Clone, Copy)]
enum Note {
    Skipped(&'static [(u16, u16)]),
    Kept(&'static [(u16, u16)]),
}

/// A history session of the insert day `day` that asked and wrote `[from, to)`, with the status `ok`.
fn walk(id: u64, relay: u32, window: (u64, u64), day: u16) -> Ss {
    let ended = at(12 + 24 * i64::from(day - D)) + 10_000;
    let mut s = Ss::ok(id, relay, "req", window.0, window.1, ended);
    s.started = ended - 10_000;
    s.skipped = vec![(20_000, 29_999)];
    s
}

/// The sessions of `coverage_tables_equal_sessions` (crates/jobs/tests/stats/coverage.rs): 90 walks over the 90 days
/// from 2025-02-01, with a fixed spread of relays, windows, notes and statuses, a third of them of the second day; and
/// 2025-09, which 40 small relays covered. Beside them the sessions of the reasons that it lacks.
fn sessions() -> Vec<Ss> {
    const NOTES: [Note; 6] = [
        Note::Skipped(&[]),
        Note::Skipped(&[(20_000, 29_999)]),
        Note::Skipped(&[(7, 7), (20_000, 29_999)]),
        Note::Skipped(&[(0, 1), (7, 7)]),
        Note::Kept(&[(1, 1), (7, 7)]),
        Note::Kept(&[]),
    ];
    const STATUSES: [&str; 6] = [
        "ok",
        "saturated",
        "interrupted",
        "refused",
        "no_credit",
        "violation",
    ];
    let hour = 3_600;
    let mut all: Vec<Ss> = (0..90_u64)
        .map(|i| {
            let pick = |n: u64, of: u64| (i * 7_919 + n * 104_729) / 13 % of;
            let index = |n: u64, of: u64| usize::try_from(pick(n, of)).unwrap();
            let from = FEBRUARY + pick(1, 80 * 24) * hour;
            let asked = (from, from + (1 + pick(2, 10 * 24)) * hour);
            let day = D + u16::from(i % 3 == 0);
            let mut s = walk(1 + i, [1, 2, 3, 5][index(5, 4)], asked, day);
            s.access = ["anon", "auth"][index(6, 5) / 4];
            s.method = ["req", "neg"][index(7, 3) / 2];
            s.status = STATUSES[index(3, 6)];
            match s.status {
                "ok" | "saturated" => {}
                "violation" => s.t_to = asked.0,
                _ => s.t_from = asked.0 + pick(4, (asked.1 - asked.0) / hour) * hour,
            }
            match NOTES[index(8, 6)] {
                Note::Skipped(runs) => s.skipped = runs.to_vec(),
                Note::Kept(runs) => s.kept = Some(runs.to_vec()),
            }
            s
        })
        .collect();
    let month = (SEPTEMBER, OCTOBER);
    all.extend((100..140).map(|relay| walk(u64::from(relay), relay, month, D)));
    let half = SEPTEMBER + 15 * DAY_S;
    all.push(walk(201, 1, (SEPTEMBER, half), D));
    all.push(walk(202, 3, (half, OCTOBER), D));
    let failed = |id: u64, relay: u32, status: &'static str, day: u16| {
        let mut s = walk(id, relay, month, day);
        (s.status, s.t_to) = (status, s.t_from);
        s
    };
    all.push(failed(203, 10, "refused_age", D));
    // refused on the second day only
    all.push(failed(204, 11, "refused_auth", D + 1));
    // a session of the first day that proves nothing, and one of the second day that does
    all.push(failed(205, 12, "inconsistent", D));
    all.push(walk(206, 12, month, D + 1));
    // the second of an event saturated; the id of an event announced and not served; more ids not served than listed
    all.push(Ss {
        saturated: vec![SEPTEMBER + 10 * DAY_S],
        status: "saturated",
        ..walk(207, 14, month, D)
    });
    all.push(Ss {
        method: "neg",
        unserved: vec![hex_of(1, 5)],
        missing: 1,
        ..walk(208, 15, month, D)
    });
    all.push(Ss {
        method: "neg",
        missing: 101,
        ..walk(209, 16, month, D)
    });
    // the largest window that a session can write, and the largest that one can ask
    all.push(walk(210, 17, (0, u64::MAX), D));
    all.push(Ss {
        until: Some(u64::MAX),
        t_to: 0,
        status: "refused_size",
        ..walk(211, 18, (0, u64::MAX), D)
    });
    // open since the first day; the `req` session of a live `REQ`, which asked no window
    all.push(Ss {
        status: "open",
        t_to: SEPTEMBER,
        ..walk(212, 19, month, D)
    });
    all.push(Ss {
        until: None,
        t_from: 0,
        t_to: 0,
        status: "refused_auth",
        ..walk(213, 20, month, D)
    });
    all
}

/// The record: ten events in the months of the sessions, sightings on some relays, the relay 13 that collect only
/// tried, and an action that removes 2025-02 on the second day.
fn record() -> Rec {
    let mut rec = Rec {
        relays: (1..=140)
            .map(|id| (id, format!("wss://r{id}.example")))
            .collect(),
        sessions: sessions(),
        checks: vec![(13, at(1))],
        prunes: vec![(1, at(32), vec![202_502])],
        ..Rec::default()
    };
    for (n, kind, created_at) in [
        (1, 1, MARCH + 5 * DAY_S + 1_800),
        (2, 7, MARCH + 12 * DAY_S),
        (3, 2, MARCH + 20 * DAY_S + 7),
        (4, 4, MARCH + 12 * DAY_S),
        (5, 1, SEPTEMBER + 10 * DAY_S),
        (6, 0, SEPTEMBER + 20 * DAY_S),
        (7, 1, FEBRUARY + 20 * DAY_S),
        (8, 1, u64::MAX - 1),
        (9, 1, u64::MAX),
        (10, 20_001, APRIL + DAY_S),
    ] {
        rec.events
            .push(Ev::new(&hex_of(1, n), &hex_of(2, n % 3), kind, created_at));
    }
    for (e, n) in rec.events.iter().zip(1_u32..) {
        for relay in [1, 2, 3, 5, 10, 13, 17, 101, 120] {
            if (n * 5 + relay * 3) % 7 == 0 {
                let method = ["live", "neg", "req_auth", "neg_auth"]
                    [usize::try_from(n + relay).unwrap() % 4];
                let seen = at(i64::from((n * 11 + relay) % 44));
                rec.sightings.push(Sg::of(e, relay, method, seen));
            }
        }
    }
    rec
}

/// The canonical relay of an address: 3 is another address of 1, and from the second map on 5 is one of 2.
fn canonical(relay: u32, map: u32) -> u32 {
    match relay {
        3 => 1,
        5 if map > 1 => 2,
        other => other,
    }
}

/// The rule of docs/spec/data.md#presence for the event `e` on the canonical relay `relay` at `t`, its rows in the
/// order of that section, over the rows of `rec`, which has no removal by a relay (`transitions`, `retention`) and no
/// two versions of one event; `None` when collect had not read the relay up to `t`.
fn rule(rec: &Rec, e: &Ev, relay: u32, map: u32, t: i64) -> Option<Answer> {
    let is_here = |address: u32| canonical(address, map) == relay;
    let sessions: Vec<&Ss> = rec.sessions.iter().filter(|s| is_here(s.relay)).collect();
    let is_collected = sessions.iter().any(|s| s.started <= t)
        || rec.checks.iter().any(|(r, at)| is_here(*r) && *at <= t);
    if !is_collected {
        return None;
    }
    let unknown = |reason: &str| Some(("unknown".to_owned(), Some(reason.to_owned()), None));
    let (k, ca) = (e.kind, e.created_at);
    // the one action of the record, and the month that it removed
    let removed_on = (FEBRUARY..MARCH)
        .contains(&ca)
        .then(|| fixture::day(rec.prunes[0].1));
    let methods: Vec<&str> = rec
        .sightings
        .iter()
        .filter(|s| s.id == e.id && is_here(s.relay) && s.first_seen <= t)
        .filter(|s| removed_on.is_none_or(|day| s.ins > day))
        .map(|s| s.method)
        .collect();
    if !methods.is_empty() {
        let is_served = methods.iter().any(|m| !m.starts_with("neg"));
        let word = if is_served { "served" } else { "announced" };
        return Some((word.to_owned(), None, None));
    }
    if removed_on.is_some() {
        return unknown("removed");
    }
    if [4, 1059, 78, 30078].contains(&k) {
        return unknown("restricted_kind");
    }
    let inside = |runs: &[(u16, u16)]| runs.iter().any(|(a, b)| (*a..=*b).contains(&k));
    // it can say nothing of this event: its kind, its second or its id
    let is_blind = |s: &Ss| {
        s.kept
            .as_ref()
            .map_or(inside(&s.skipped), |kept| !inside(kept))
            || s.saturated.contains(&ca)
            || (s.method == "neg"
                && (s.unserved.contains(&e.id) || s.missing > count(s.unserved.len())))
    };
    let closed: Vec<&Ss> = sessions
        .into_iter()
        .filter(|s| s.status != "open" && s.ended <= t)
        .collect();
    let proving = closed
        .iter()
        .filter(|s| (s.t_from..s.t_to).contains(&ca) && !is_blind(s));
    if let Some(started) = proving.map(|s| s.started).max() {
        return Some(("absent".to_owned(), None, Some(started)));
    }
    // a filter with no `until` asked no window
    let asked: Vec<&Ss> = closed
        .into_iter()
        .filter(|s| s.since <= ca && s.until.is_some_and(|until| ca <= until))
        .collect();
    if asked
        .iter()
        .any(|s| s.status == "inconsistent" || is_blind(s))
    {
        return unknown("not_provable");
    }
    if asked
        .iter()
        .any(|s| ["refused_auth", "refused_size", "refused_age"].contains(&s.status))
    {
        return unknown("refused");
    }
    unknown("not_asked")
}

/// The rows that the job writes into `coverage_span` for the insert day `day`: its own statement, as this crate may not
/// depend on the crate of the jobs.
async fn cover(db: &TempDb, day: u16) {
    let sql = include_str!("../../jobs/sql/coverage_span.sql")
        .replace(
            "INSERT INTO coverage_span_slice",
            "INSERT INTO coverage_span",
        )
        .replace(" UNION ALL SELECT * FROM coverage_span_next", "");
    db.clickhouse()
        .query(&sql)
        .param("d1", day)
        .param("d2", day)
        .param("lo", 0)
        .param("hi", u32::MAX)
        .param("every", false)
        .execute()
        .await
        .unwrap();
}

/// A version of the relay map with this alias.
async fn alias(db: &TempDb, address: u32, of: u32, version: u32) {
    run(
        db,
        &format!(
            "INSERT INTO relay_canon VALUES ({address}, {of}, {version}, now64(3), 'alias-test')"
        ),
    )
    .await;
    run(db, &format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name())).await;
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap()
}

fn event_id(hex: &str) -> EventId {
    EventId(hex::decode(hex).unwrap().try_into().unwrap())
}

fn text(word: &impl serde::Serialize) -> String {
    let word = serde_json::to_value(word).unwrap();
    word.as_str().unwrap().to_owned()
}

const WORDS: [PresenceWord; 4] = PresenceWord::ALL;

fn words(words: &[PresenceWord]) -> EventRelayFilter {
    EventRelayFilter::Words(words.to_vec())
}

/// The items of a walk of the relays of `id` at `t` with one of `words`, read `limit` at a time, page by page.
async fn walked(
    q: &Query,
    id: &EventId,
    t: i64,
    filter: &EventRelayFilter,
    limit: u16,
) -> Vec<Vec<EventRelay>> {
    let (mut out, mut after) = (Vec::new(), None::<String>);
    loop {
        let page = q.relays_of(id, instant(t), filter, limit, after.as_deref(), ANSWER);
        let page = page.await.unwrap();
        assert_eq!(page.at_ms, t);
        out.push(page.items);
        after = page.next;
        if after.is_none() {
            return out;
        }
    }
}

/// The answers of a walk of every relay of `id` at `t`, by relay: one item each, those with a sighting first.
async fn pages(q: &Query, id: &EventId, t: i64, limit: u16) -> BTreeMap<String, Answer> {
    let items = walked(q, id, t, &words(&WORDS), limit).await.concat();
    let key = |i: &EventRelay| (i.first_seen_ms.is_none(), i.first_seen_ms, i.relay.clone());
    assert!(items.is_sorted_by_key(key));
    let mut out = BTreeMap::new();
    for item in items {
        let answer = (
            item.presence.as_str().to_owned(),
            item.reason.as_ref().map(text),
            item.absent_as_of_ms,
        );
        assert_eq!(out.insert(item.relay.clone(), answer), None, "{item:?}");
    }
    out
}

/// The rows of `bb.presence` for the relay `relay`, for every relay with an empty one.
async fn view(db: &TempDb, relay: &str, id: &str, t: i64) -> BTreeMap<String, Answer> {
    let sql = format!(
        "SELECT relay, presence, reason, toUnixTimestamp64Milli(absent_as_of) \
         FROM {}.bb_presence(relay = '{relay}', id = '{id}', at = '{}.{:03}')",
        db.name(),
        t / 1_000,
        t % 1_000
    );
    let rows: Vec<(String, String, Option<String>, Option<i64>)> = db
        .clickhouse_as(&db.reader().await)
        .query(&sql)
        .fetch_all()
        .await
        .unwrap();
    rows.into_iter()
        .map(|(relay, word, reason, at)| (relay, (word, reason, at)))
        .collect()
}

/// The instants of the test, in hours: in the sessions of the first day, before those of the second day, after them.
const INSTANTS: [i64; 3] = [12, 30, 42];

/// The answers of the event `n` at the instant `i`: those of the rule, which `bb.presence` has to give, and with
/// `is_core` the pages of its relays and the summary of the event document too.
async fn compare(
    (db, q, rec): (&TempDb, &Query, &Rec),
    map: u32,
    (n, i): (usize, usize),
    is_core: bool,
    state: &str,
) -> Vec<Answer> {
    let (e, t) = (&rec.events[n], at(INSTANTS[i]) + 5_000);
    let want: BTreeMap<String, Answer> = rec
        .relays
        .iter()
        .filter(|(relay, _)| canonical(*relay, map) == *relay)
        .filter_map(|(relay, url)| Some((url.clone(), rule(rec, e, *relay, map, t)?)))
        .collect();
    let of = format!("event {} at instant {i}, {state}", n + 1);
    assert_eq!(view(db, "", &e.id, t).await, want, "bb.presence: {of}");
    if is_core {
        // one relay by its name, another one in each of these calls
        let one = want.iter().nth((n * 13 + i * 5) % want.len()).unwrap();
        let of_one = view(db, one.0, &e.id, t).await;
        assert_eq!(
            of_one.iter().collect::<Vec<_>>(),
            [one],
            "bb.presence: {of}"
        );
        let id = event_id(&e.id);
        let limit = if n == i { 9 } else { 500 };
        assert_eq!(pages(q, &id, t, limit).await, want, "the pages: {of}");
        let doc = q.event(&Input::Event(id), Some(t), ANSWER).await.unwrap();
        let summary = doc.presence.unwrap();
        assert_eq!(summary.at_ms, t);
        adds_up(&summary.counts, &want);
    }
    want.into_values().collect()
}

/// The answers of `compare` for each event at the instants from the one of the number `first` on.
async fn check(
    of: (&TempDb, &Query, &Rec),
    map: u32,
    (first, is_core): (usize, bool),
    state: &str,
) -> Vec<Answer> {
    let mut all = Vec::new();
    for n in 0..of.2.events.len() {
        let at = async |i| {
            if i < first {
                return Vec::new();
            }
            Box::pin(compare(of, map, (n, i), is_core, state)).await
        };
        let (a, b, c) = tokio::join!(at(0), at(1), at(2));
        all.extend([a, b, c].concat());
    }
    all
}

/// The parts of a summary beside the counts of the answers that it sums up.
fn adds_up(p: &Presence, answers: &BTreeMap<String, Answer>) {
    let words = |word: &str| count(answers.values().filter(|a| a.0 == word).count());
    let reasons = |reason: &str| {
        let has = |a: &&Answer| a.1.as_deref() == Some(reason);
        count(answers.values().filter(has).count())
    };
    assert_eq!(p.relays, count(answers.len()));
    assert_eq!(p.served + p.announced + p.absent + p.unknown, p.relays);
    assert_eq!(
        [p.served, p.announced, p.absent, p.unknown],
        ["served", "announced", "absent", "unknown"].map(words)
    );
    let r = &p.unknown_by_reason;
    let by = [
        r.not_asked,
        r.refused,
        r.not_provable,
        r.restricted_kind,
        r.removed,
    ];
    assert_eq!(by.iter().sum::<u64>(), p.unknown);
    assert_eq!(
        by,
        [
            "not_asked",
            "refused",
            "not_provable",
            "restricted_kind",
            "removed"
        ]
        .map(reasons)
    );
}

// Property: with `coverage_span` a day behind the sessions, the summary of the event document, the pages of its
// relays (some of them 9 items at a time) and `bb.presence`, for every relay and for one, give one word, reason and
// `absent_as_of` for each (event, relay, instant), those of the rule. `bb.presence`, whose rows the other two read,
// gives them too with the rows of the second day and the checkpoint of the first, as a step leaves them that failed
// after its rows; with both days; and with the spans of an older relay map, after an address became one of another
// relay. So a session that ended after the last closed day counts, and a relay whose refusal is not in `failed` yet is
// not "not asked". Source of truth: `rule`, over the rows as written here, never a view.
#[tokio::test]
async fn presence_words_match_bb_presence() {
    let db = database().await;
    db.make_views().await;
    let rec = record();
    rec.write(&db).await;
    alias(&db, 3, 1, 1).await;
    let q = query(&db).await;
    let of = (&db, &q, &rec);

    cover(&db, D).await;
    done(&db, "coverage_span", D, "ok").await;
    let first = check(of, 1, (0, true), "one day behind").await;
    assert!(first.len() >= 1_000, "{} triples", first.len());
    for word in ["served", "announced", "absent", "unknown"] {
        assert!(first.iter().any(|a| a.0 == word), "no {word}");
    }
    for reason in [
        "not_asked",
        "refused",
        "not_provable",
        "restricted_kind",
        "removed",
    ] {
        let is_there = first.iter().any(|a| a.1.as_deref() == Some(reason));
        assert!(is_there, "no {reason}");
    }

    // from here on only `coverage_span` and the relay map change: `bb.presence` alone, at the later instants
    cover(&db, D + 1).await;
    done(&db, "coverage_span", D, "failed").await;
    check(of, 1, (1, false), "a failed step").await;
    done(&db, "coverage_span", D + 1, "ok").await;
    check(of, 1, (1, false), "both days").await;

    alias(&db, 5, 2, 2).await;
    check(of, 2, (1, false), "an older relay map").await;
}

// Property: in the presence of an event as of now, on the record of the coverage tables, the four words add up to
// `relays` and the reasons to `unknown`, and each number is that of the items of the page of its word, whose pages have
// the same summary. An open session, a relay that collect only tried and an address of another relay count once, with
// the word of their relay. Source of truth: the items of the pages, each relay counted once.
#[tokio::test]
async fn counts_add_up() {
    let db = database().await;
    let rec = record();
    rec.write(&db).await;
    alias(&db, 3, 1, 1).await;
    cover(&db, D).await;
    cover(&db, D + 1).await;
    done(&db, "coverage_span", D + 1, "ok").await;
    let q = query(&db).await;
    let mut unknown = 0;
    for e in rec.events.iter().step_by(2) {
        let id = event_id(&e.id);
        let doc = q.event(&Input::Event(id), None, ANSWER).await.unwrap();
        let summary = doc.presence.unwrap();
        let absent = words(&[PresenceWord::Absent]);
        let page = q.relays_of(&id, instant(summary.at_ms), &absent, 1, None, ANSWER);
        assert_eq!(page.await.unwrap().presence, Some(summary.counts.clone()));
        let answers = pages(&q, &id, summary.at_ms, 500).await;
        for relay in ["wss://r13.example", "wss://r19.example"] {
            assert!(answers.contains_key(relay), "{relay}");
        }
        assert!(!answers.contains_key("wss://r3.example"));
        adds_up(&summary.counts, &answers);
        unknown += summary.counts.unknown;
    }
    assert!(unknown > 0);
}

// Property: where a relay removed an event and a request that is not known here can be the cause, `deleted` is null with
// the word of its kind, in the event document and in the page of its relays, and the relay stays in `unexplained`. A
// removal with a cause that goes before (a newer version) and an event that no relay removed keep their 0, and so does
// each event while every request is known. Source of truth: the record below by hand, docs/spec/statistics.md#not-known
// and #removal-causes.
#[tokio::test]
async fn a_removal_with_no_known_request() {
    let db = database().await;
    let event = |n, kind, day| Ev::new(&hex_of(1, n), &hex_of(2, 1), kind, MARCH + day * DAY_S);
    let mut rec = Rec {
        relays: vec![(1, "wss://r1.example".to_owned())],
        // gone with no cause, replaced and then gone, the version after it, never gone
        events: vec![
            event(1, 1, 1),
            event(2, 0, 2),
            event(3, 0, 3),
            event(4, 1, 4),
        ],
        checks: vec![(1, at(1))],
        ..Rec::default()
    };
    rec.sightings = rec
        .events
        .iter()
        .map(|e| Sg::of(e, 1, "live", at(2)))
        .collect();
    let gone = rec.events[..2].iter().map(|e| Mv {
        id: e.id.clone(),
        created_at: e.created_at,
        relay: 1,
        at: at(5),
        ended: at(5) + 60_000,
        state: "gone",
        session: 9,
    });
    rec.moves = gone.collect();
    rec.write(&db).await;
    let winner = "INSERT INTO current SELECT kind, pubkey, '', max((created_at, bitNot(id))), 2 FROM events \
                  WHERE kind = 0 GROUP BY ALL";
    run(&db, winner).await;

    let why = |missing: &Missing| {
        let mut words = missing.0.iter();
        let of = words.find(|(path, _)| path == "presence.gone_by_cause.deleted");
        of.map(|(_, word)| *word)
    };
    let levels = |kind, level| KindPolicy::new(&[(Selector::Kind(Kind(kind)), level)], Level::Full);
    for (kinds, word) in [
        (KindPolicy::all(Level::Full), None),
        (
            levels(5, Level::Skip).unwrap(),
            Some(MissingWord::NotCollected),
        ),
        (
            levels(62, Level::Meta).unwrap(),
            Some(MissingWord::NotMeasured),
        ),
    ] {
        let q = query_storing(&db, kinds).await;
        for (e, (gone, superseded, unexplained)) in
            rec.events
                .iter()
                .zip([(1, 0, 1), (1, 1, 0), (0, 0, 0), (0, 0, 0)])
        {
            let id = event_id(&e.id);
            let word = word.filter(|_| unexplained > 0);
            let doc = q.event(&Input::Event(id), None, ANSWER).await.unwrap();
            let counts = doc.presence.unwrap().counts;
            let by = &counts.gone_by_cause;
            assert_eq!(
                (counts.gone, by.superseded, by.unexplained, by.deleted),
                (gone, superseded, unexplained, word.is_none().then_some(0)),
                "{} {word:?}",
                e.id
            );
            assert_eq!(why(&doc.missing), word);
            let all = EventRelayFilter::default();
            let page = q
                .relays_of(&id, None, &all, 10, None, ANSWER)
                .await
                .unwrap();
            assert_eq!((why(&page.missing), page.presence), (word, Some(counts)));
        }
    }
}

/// One row of `bb.presence_of`: the relay, its word, reason, `absent_as_of` in ms and proof.
type Proved = (String, String, Option<String>, Option<i64>, String);
/// One row of `bb.sightings_of`: the relay, the method, the access, the import run, the first time seen and the delay.
type Seen = (String, String, String, Option<u16>, i64, Option<i64>);

// Property: on the record of `presence_words_match_bb_presence`, every item of every page of the relays of an event is
// valid under one schema of an item, an object with no alternative; its word, reason and `absent_as_of_ms` are those of
// `bb.presence_of`, the proof of an `absent` too, and the sighting that proves a `served` or an `announced` is one of
// the item, whose `proof` is null; its sightings are the rows of `bb.sightings_of` up to the instant, whatever its
// word: a removed month keeps its sightings beside `unknown`. Source of truth: the two views, read here as the user of
// SQL, and a schema check that is not the one of schemars.
#[tokio::test]
async fn event_relays_one_shape() {
    let db = database().await;
    db.make_views().await;
    let mut rec = record();
    // a relay that served the event of February before its month was removed
    let served = Sg::of(&rec.events[6], 2, "live", at(5));
    rec.sightings.push(served);
    rec.write(&db).await;
    alias(&db, 3, 1, 1).await;
    cover(&db, D).await;
    done(&db, "coverage_span", D, "ok").await;
    let q = query(&db).await;
    let sql = db.clickhouse_as(&db.reader().await);
    let document = DOCUMENTS.iter().find(|d| d.name == "event_relays").unwrap();
    let root = (document.schema)().to_value();
    let shape = &root["$defs"]["EventRelay"];
    assert!(
        shape["type"] == "object" && shape.get("anyOf").is_none() && shape.get("oneOf").is_none()
    );
    let mut seen_words = BTreeSet::new();
    let (mut unknown_and_seen, mut later) = (0, 0);
    for e in &rec.events {
        // an event of February, the month that the record removes, after its removal
        let instant = INSTANTS[1 + usize::from((FEBRUARY..MARCH).contains(&e.created_at))];
        let (id, t) = (event_id(&e.id), at(instant));
        let items = walked(&q, &id, t, &words(&WORDS), 9).await.concat();
        for item in &items {
            let mut errors = Vec::new();
            let value = serde_json::to_value(item).unwrap();
            schema::validate(&root, shape, &value, &item.relay, &mut errors);
            assert_eq!(errors, Vec::<String>::new());
            seen_words.insert(item.presence);
            if item.presence == PresenceWord::Unknown && !item.sightings.is_empty() {
                unknown_and_seen += 1;
            }
        }
        let proved: Vec<Proved> = sql
            .query(&format!(
                "SELECT relay, presence, reason, toUnixTimestamp64Milli(absent_as_of), proof \
                 FROM {}.bb_presence_of(id = '{}', at = '{}.000') ORDER BY relay",
                db.name(),
                e.id,
                t / 1_000
            ))
            .fetch_all()
            .await
            .unwrap();
        let want: BTreeMap<String, _> = proved
            .into_iter()
            .map(|(relay, word, why, at, proof)| {
                let mut proof: Value = serde_json::from_str(&proof).unwrap();
                if let Some(sighting) = proof.get("sighting") {
                    let item = items.iter().find(|i| i.relay == relay).unwrap();
                    let is_it = |s: &RelaySighting| {
                        let s = serde_json::to_value(s).unwrap();
                        sighting
                            .as_object()
                            .unwrap()
                            .iter()
                            .all(|(k, v)| s[k] == *v)
                    };
                    assert!(item.sightings.iter().any(is_it), "{proof}: {item:?}");
                }
                if word != "absent" {
                    proof = Value::Null;
                }
                (relay, (word, why, at, proof))
            })
            .collect();
        let got: BTreeMap<String, _> = items
            .iter()
            .map(|i| {
                let word = i.presence.as_str().to_owned();
                let proof = serde_json::to_value(&i.proof).unwrap();
                let why = i.reason.as_ref().map(text);
                (i.relay.clone(), (word, why, i.absent_as_of_ms, proof))
            })
            .collect();
        assert_eq!(items.len(), got.len());
        assert_eq!(got, want, "{}", e.id);

        let rows: Vec<Seen> = sql
            .query(&format!(
                "SELECT relay, method, access, import_id, toUnixTimestamp64Milli(first_seen) AS at, delay_ms \
                 FROM {}.bb_sightings_of(id = '{}') ORDER BY relay, at, method, access",
                db.name(),
                e.id
            ))
            .fetch_all()
            .await
            .unwrap();
        let all = rows.len();
        let want: Vec<Seen> = rows.into_iter().filter(|r| r.4 <= t).collect();
        later += all - want.len();
        let mut got: Vec<Seen> = items
            .iter()
            .flat_map(|i| i.sightings.iter().map(|s| (i.relay.clone(), s)))
            .map(|(relay, s)| {
                let how = (text(&s.method), text(&s.access));
                (
                    relay,
                    how.0,
                    how.1,
                    s.import_id,
                    s.first_seen_ms,
                    s.delay_ms,
                )
            })
            .collect();
        got.sort_by(|a, b| (&a.0, a.4, &a.1, &a.2).cmp(&(&b.0, b.4, &b.1, &b.2)));
        assert_eq!(got, want, "{}", e.id);
    }
    assert_eq!(seen_words, BTreeSet::from(WORDS));
    assert!(
        unknown_and_seen > 0 && later > 0,
        "{unknown_and_seen} {later}"
    );
}

mod event_relays {
    use super::*;

    // Property: a walk of the 1,234 collected relays of an event by 500 gives each relay once over three pages, those
    // with a sighting first, by their first sighting; the last item of the first page has no sighting, and its cursor
    // gives the next page. `presence=absent,unknown` gives those words alone. Source of truth: the rows as written
    // here.
    #[tokio::test]
    async fn pages() {
        let db = database().await;
        let e = Ev::new(&hex_of(1, 1), &hex_of(2, 1), 1, SEPTEMBER + DAY_S);
        let covering = (SEPTEMBER, OCTOBER);
        let mut rec = Rec {
            relays: (1..=1_234)
                .map(|id| (id, format!("wss://r{id:04}.example")))
                .collect(),
            events: vec![e.clone()],
            // the odd relays asked the time of the event, the even ones another
            sessions: (1..=1_234_u32)
                .map(|relay| {
                    let window = if relay % 2 == 1 {
                        covering
                    } else {
                        (MARCH, APRIL)
                    };
                    walk(u64::from(relay), relay, window, D)
                })
                .collect(),
            ..Rec::default()
        };
        // the last relay is the first seen
        for (relay, hours) in [(1_234, 1), (7, 2), (600, 2), (3, 4)] {
            let method = if relay == 7 { "neg" } else { "live" };
            rec.sightings.push(Sg::of(&e, relay, method, at(hours)));
        }
        rec.write(&db).await;
        let q = query(&db).await;
        let (id, t) = (event_id(&e.id), at(42));
        let pages = walked(&q, &id, t, &words(&WORDS), 500).await;
        assert_eq!(
            pages.iter().map(Vec::len).collect::<Vec<_>>(),
            [500, 500, 234]
        );
        assert_eq!(pages[0].last().unwrap().first_seen_ms, None);
        let url = |n: u32| format!("wss://r{n:04}.example");
        let first = [1_234, 7, 600, 3];
        let rest = (1..=1_234).filter(|n| !first.contains(n));
        let want: Vec<String> = first.into_iter().chain(rest).map(url).collect();
        let relays = |items: &[EventRelay]| -> Vec<String> {
            items.iter().map(|i| i.relay.clone()).collect()
        };
        assert_eq!(relays(&pages.concat()), want);

        let others = words(&[PresenceWord::Absent, PresenceWord::Unknown]);
        let others = walked(&q, &id, t, &others, 500).await;
        assert_eq!(relays(&others.concat()), want[4..]);
        for item in others.concat() {
            let number: u32 = item.relay[7..11].parse().unwrap();
            let word = [PresenceWord::Unknown, PresenceWord::Absent][usize::from(number % 2 == 1)];
            assert_eq!(item.presence, word, "{}", item.relay);
        }
    }

    // Property: an imported sighting has the id of its import and no session, also when a session of this installation
    // was open then, and a sighting that came by an alias URL names it, in an item of the canonical relay; one that
    // came by the relay's own URL has no key `alias`. Source of truth: the rows as written here.
    #[tokio::test]
    async fn imported_sighting() {
        let db = database().await;
        let e = Ev::new(&hex_of(1, 1), &hex_of(2, 1), 1, SEPTEMBER + DAY_S);
        let mut import = Sg::of(&e, 1, "import", at(12));
        import.src = 7;
        let rec = Rec {
            relays: vec![
                (1, "wss://r1.example".into()),
                (3, "wss://r3.example".into()),
            ],
            events: vec![e.clone()],
            sessions: vec![walk(9, 1, (SEPTEMBER, OCTOBER), D)],
            sightings: vec![import, Sg::of(&e, 3, "req", at(12) + 5_000)],
            ..Rec::default()
        };
        rec.write(&db).await;
        alias(&db, 3, 1, 1).await;
        let q = query(&db).await;
        let seen = EventRelayFilter::default();
        let items = walked(&q, &event_id(&e.id), at(42), &seen, 500)
            .await
            .concat();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].relay, "wss://r1.example");
        assert_eq!(
            serde_json::to_value(&items[0].sightings).unwrap(),
            json!([
                { "method": "import", "access": "anon", "import_id": 7, "first_seen_ms": at(12), "delay_ms": null,
                  "session": null },
                { "method": "req", "access": "anon", "import_id": null, "first_seen_ms": at(12) + 5_000,
                  "delay_ms": null, "session": 9, "alias": "wss://r3.example" }
            ])
        );
    }

    // Property (#2749): an installation that only imports has the relays of its events. A relay that collect never read
    // and that an import names as one that gave the event is `served`: in the page, in the summary, in the four counts and
    // for that relay alone. Before the sighting no relay had it. The pseudo relay of an import is no relay, so it is in
    // none. Source of truth: the rows as written here, and docs/spec/data.md#presence.
    #[tokio::test]
    async fn only_imported() {
        let db = database().await;
        let e = Ev::new(&hex_of(1, 1), &hex_of(2, 1), 1, SEPTEMBER + DAY_S);
        let mut sightings = [1, 2, 3].map(|relay| Sg::of(&e, relay, "import", at(12)));
        for s in &mut sightings {
            s.src = 7;
        }
        let rec = Rec {
            relays: vec![
                (1, "wss://r1.example".into()),
                (2, "import:corpus".into()),
                (3, "wss://r3.example".into()),
            ],
            events: vec![e.clone()],
            sightings: sightings.into(),
            ..Rec::default()
        };
        rec.write(&db).await;
        let pseudo = "ALTER TABLE relays UPDATE network = 'import', host = 0 WHERE id = 2 SETTINGS mutations_sync = 1";
        db.clickhouse().query(pseudo).execute().await.unwrap();
        let q = query(&db).await;
        let id = event_id(&e.id);
        let every = words(&WORDS);
        let page = async |t: i64, filter: &EventRelayFilter| {
            let page = q.relays_of(&id, instant(t), filter, 10, None, ANSWER).await;
            page.unwrap()
        };
        let all = page(at(12), &every).await;
        let relays: Vec<_> = all.items.iter().map(|i| (&*i.relay, i.presence)).collect();
        let served = PresenceWord::Served;
        assert_eq!(
            relays,
            [("wss://r1.example", served), ("wss://r3.example", served)]
        );
        let counts = all.presence.unwrap();
        assert_eq!((counts.relays, counts.served, counts.unknown), (2, 2, 0));
        let doc = q.event(&Input::Event(id), None, ANSWER).await.unwrap();
        assert_eq!(doc.presence.unwrap().counts, counts);
        let url = bigbrotr_core::url::canonical("wss://r3.example").unwrap();
        let one = page(at(12), &EventRelayFilter::Relay(url)).await;
        assert_eq!((one.items.len(), one.items[0].presence), (1, served));

        let before = page(at(12) - 1, &every).await;
        assert_eq!(
            (before.items.len(), before.presence.unwrap().relays),
            (0, 0)
        );
    }

    // Property: the parts of an event that are read side by side are its document and the first page of its relays; each
    // write relay of the author stands there with its item, a relay after that page and the alias of one too, and with none
    // when collect did not read it. A reader who sees no secret path gets the relays without it, and no item of a declared
    // one. An id that nobody stored is not found. Source of truth: `event` and `event_relays`, whose own tests read the
    // views.
    #[tokio::test]
    async fn first_relays_of_the_core() {
        let db = database().await;
        let mut rec = record();
        rec.relays.push((900, "wss://never.example".into()));
        let secret = "wss://r5.example/k7v2q9m4x1z8c3b6n0p5r2t7w9y3ad";
        rec.relays[4].1 = secret.into();
        let mut list = Ev::new(&hex_of(1, 50), &rec.events[0].pubkey, 10_002, FEBRUARY);
        let declared = [
            "wss://never.example",
            "wss://nobody.example",
            "wss://r120.example",
            "wss://r3.example",
            secret,
        ];
        list.tags = declared
            .map(|url| vec!["r".to_owned(), url.to_owned()])
            .into();
        rec.events.push(list);
        rec.write(&db).await;
        alias(&db, 3, 1, 1).await;
        let q = query(&db).await;
        let reader = q.hiding_paths();
        let t = at(42);
        let mut complete = 0;
        for e in &rec.events {
            let id = event_id(&e.id);
            let input = Input::Hex(id);
            let found = q.event_found(&input, Some(t), ANSWER).await.unwrap();
            let (seen, marked) = tokio::join!(
                q.event_seen(&found, Some((&WORDS, 3))),
                q.event_marked(&found)
            );
            let (doc, relays) = seen.unwrap().complete(marked.unwrap());
            assert_eq!(
                doc,
                q.event(&input, Some(t), ANSWER).await.unwrap(),
                "{}",
                e.id
            );
            let all = walked(&q, &id, t, &words(&WORDS), 500).await.concat();
            assert_eq!(
                (&relays.items[..], relays.has_more),
                (&all[..all.len().min(3)], all.len() > 3),
                "{}",
                e.id
            );
            // with two of the words, the relays of these words, and the same declared ones
            let two = [PresenceWord::Announced, PresenceWord::Absent];
            let some = q.event_seen(&found, Some((&two, 3))).await.unwrap().relays;
            let listed: Vec<_> = all.iter().filter(|i| two.contains(&i.presence)).collect();
            assert_eq!(
                some.items.iter().collect::<Vec<_>>(),
                listed[..listed.len().min(3)]
            );
            assert_eq!(some.has_more, listed.len() > 3, "{}", e.id);
            assert_eq!(some.declared, relays.declared, "{}", e.id);
            if doc.write_relays.is_none() {
                assert_eq!(relays.declared, []);
                continue;
            }
            complete += 1;
            let of = |relay: &str| all.iter().find(|i| i.relay == relay).cloned();
            let want = [
                (declared[0], None),
                (declared[1], None),
                (declared[2], of("wss://r120.example")),
                (declared[3], of("wss://r1.example")),
                (declared[4], of(secret)),
            ];
            let got = relays
                .declared
                .iter()
                .map(|(url, item)| (url.as_str(), item.clone()));
            assert_eq!(got.collect::<Vec<_>>(), want, "{}", e.id);
            assert!(want[2..].iter().all(|(_, item)| item.is_some()));
            if complete > 1 {
                continue;
            }
            // the page after three relays goes on in the order of the list, here between two relays with a sighting
            assert!(all[3].first_seen_ms.is_some());
            let (mut two, mut after) = (Vec::new(), None::<String>);
            for _ in 0..2 {
                let every = words(&WORDS);
                let page = q.relays_of(&id, instant(t), &every, 3, after.as_deref(), ANSWER);
                let page = page.await.unwrap();
                two.extend(page.items);
                after = page.next;
            }
            assert_eq!(two, all[..6], "{}", e.id);
            let found = reader.event_found(&input, Some(t), ANSWER).await.unwrap();
            let shown = reader
                .event_seen(&found, Some((&WORDS, 500)))
                .await
                .unwrap()
                .relays;
            let pages = walked(&reader, &id, t, &words(&WORDS), 500).await;
            assert_eq!(shown.items, pages[0], "{}", e.id);
            assert!(!format!("{:?}", shown.items).contains("k7v2q9"), "{}", e.id);
            let of_secret = shown.declared.iter().filter(|(url, _)| url.secret_path());
            assert!(
                of_secret.map(|(_, item)| item).all(Option::is_none),
                "{}",
                e.id
            );
        }
        assert!(complete > 0);
        let nobody = q
            .event_found(&Input::Hex(event_id(&hex_of(9, 9))), None, ANSWER)
            .await;
        let problem = nobody.err().unwrap().problem();
        assert_eq!((problem.status, problem.what), (404, Some(Sought::Event)));
    }

    // Property: the filter of one relay gives its one item, for a relay of each word and for an alias of it, and no
    // `next`; the URL of a relay that collect never read, or did not read up to the instant, and one that the registry
    // does not know, are not found, as a relay. Source of truth: the item of the walk of every relay.
    #[tokio::test]
    async fn one_relay_of_the_core() {
        let db = database().await;
        let mut rec = record();
        rec.relays.push((900, "wss://never.example".into()));
        rec.write(&db).await;
        alias(&db, 3, 1, 1).await;
        let q = query(&db).await;
        let t = at(42);
        let mut found = BTreeSet::new();
        for e in &rec.events {
            let id = event_id(&e.id);
            for item in walked(&q, &id, t, &words(&WORDS), 500).await.concat() {
                if !found.insert(item.presence) {
                    continue;
                }
                let one = EventRelayFilter::Relay(url::canonical(&item.relay).unwrap());
                assert_eq!(walked(&q, &id, t, &one, 1).await, [[item]]);
            }
        }
        assert_eq!(found, BTreeSet::from(WORDS));
        let id = event_id(&rec.events[0].id);
        let of = |url: &str| EventRelayFilter::Relay(url::canonical(url).unwrap());
        let by_alias = walked(&q, &id, t, &of("wss://r3.example"), 1)
            .await
            .concat();
        assert_eq!(by_alias[0].relay, "wss://r1.example");
        for (url, t) in [
            ("wss://never.example", t),
            ("wss://nobody.example", t),
            ("wss://r1.example/' OR 1 = 1 --", t),
            ("wss://r1.example", at(0) - 1),
        ] {
            let page = q
                .relays_of(&id, instant(t), &of(url), 1, None, ANSWER)
                .await;
            let problem = page.unwrap_err().problem();
            assert_eq!(
                (problem.status, problem.what),
                (404, Some(Sought::Relay)),
                "{url}"
            );
        }
    }
}

// Property: a wrong parameter is refused and none reaches the engine as SQL or as a failure of it: a page size of 0, over
// 500 or the largest; a cursor that is no cursor, of another event, of another word or of another instant. An id that
// the record does not know is not found. The first instant of 1970, one before the first session and one past every
// time that the engine holds has the answer of that end of the record. With no time in the budget nothing is read.
// Source of truth: docs/spec/api.md#res-event-relays and #errors, and the record.
#[tokio::test]
async fn wrong_parameters() {
    let db = database().await;
    let rec = record();
    rec.write(&db).await;
    alias(&db, 3, 1, 1).await;
    let q = query(&db).await;
    let (id, other) = (event_id(&rec.events[4].id), event_id(&rec.events[5].id));
    let now = instant(at(42));
    let get = async |id: &EventId, at, word: PresenceWord, limit: u16, after: Option<&str>| {
        q.relays_of(id, at, &words(&[word]), limit, after, ANSWER)
            .await
    };
    for limit in [0, 501, u16::MAX] {
        let err = get(&id, now, PresenceWord::Served, limit, None)
            .await
            .unwrap_err();
        assert_eq!(err.problem().status, 400, "{limit}: {err:?}");
    }
    let next = get(&id, now, PresenceWord::Absent, 1, None)
        .await
        .unwrap()
        .next
        .unwrap();
    assert!(
        get(&id, now, PresenceWord::Absent, 500, Some(&next))
            .await
            .is_ok()
    );
    for (id, at, word, after) in [
        (&id, now, PresenceWord::Absent, "' OR 1 = 1 --"),
        (&id, now, PresenceWord::Absent, ""),
        (&other, now, PresenceWord::Absent, next.as_str()),
        (&id, now, PresenceWord::Unknown, next.as_str()),
        (&id, instant(at(30)), PresenceWord::Absent, next.as_str()),
        (&id, None, PresenceWord::Absent, next.as_str()),
    ] {
        let err = get(id, at, word, 1, Some(after)).await.unwrap_err();
        assert_eq!(err.problem().status, 400, "{after}: {err:?}");
    }
    let missing = EventId([0xee; 32]);
    let err = get(&missing, now, PresenceWord::Served, 1, None)
        .await
        .unwrap_err();
    assert_eq!(err.problem().status, 404, "{err:?}");
    let whole = get(&id, instant(at(1_000)), PresenceWord::Served, 500, None)
        .await
        .unwrap();
    let all = whole.presence.unwrap().relays;
    for (t, relays) in [
        (Some(Time::At(0)), 0),
        (instant(at(0) - 1), 0),
        (instant(i64::MAX), all),
        (Some(Time::At(u64::MAX)), all),
    ] {
        let page = get(&id, t, PresenceWord::Served, 500, None).await.unwrap();
        assert_eq!(page.presence.unwrap().relays, relays, "{t:?}");
    }
    let no_time = Budget {
        max_time: Duration::ZERO,
        ..ANSWER
    };
    let page = q
        .relays_of(&id, now, &words(&WORDS), 1, None, no_time)
        .await;
    too_broad(&page.unwrap_err());
}
