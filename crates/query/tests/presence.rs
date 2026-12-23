//! The presence of one event through the core, while `coverage_span` tells the lookup which sessions to read
//! (docs/spec/api.md#presence, docs/spec/statistics.md#coverage).

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

#[allow(dead_code)]
#[path = "../../store/tests/lookup/fixture.rs"]
mod fixture;

use std::collections::BTreeMap;
use std::time::Duration;

use bigbrotr_core::EventId;
use bigbrotr_core::doc::{Presence, Sighting};
use bigbrotr_core::nip19::Input;
use bigbrotr_core::time::Time;
use bigbrotr_query::{Budget, Query, Word};
use bigbrotr_store::testkit::TempDb;

use common::{ANSWER, done, query, run, too_broad};
use fixture::{Ev, HOUR, Rec, Sg, Ss, database, hex_of, instant};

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
/// order of that section, over the rows of `rec`, which has no removal by a relay (`transitions`, `retention`); `None`
/// when collect had not read the relay up to `t`.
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
    if let Some(ended) = proving.map(|s| s.ended).max() {
        return Some(("absent".to_owned(), None, Some(ended)));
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
    let sql = include_str!("../../jobs/sql/coverage_span.sql");
    let sql = sql.replace(
        "INSERT INTO coverage_span_next",
        "INSERT INTO coverage_span",
    );
    db.clickhouse()
        .query(&sql)
        .param("d1", day)
        .param("d2", day)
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

/// The answers of the three pages of `id` at `t` by relay, read `limit` items at a time.
async fn pages(q: &Query, id: &EventId, t: i64, limit: u16) -> BTreeMap<String, Answer> {
    let mut out = BTreeMap::new();
    for word in [Word::Seen, Word::Absent, Word::Unknown] {
        let mut after: Option<String> = None;
        loop {
            let page = q
                .sightings(id, instant(t), word, limit, after.as_deref(), ANSWER)
                .await
                .unwrap();
            assert_eq!(page.at_ms, t);
            for item in page.items {
                let (relay, answer) = match item {
                    Sighting::Seen {
                        relay, presence, ..
                    } => (relay, (text(&presence), None, None)),
                    Sighting::Absent {
                        relay,
                        absent_as_of_ms,
                        ..
                    } => (relay, ("absent".to_owned(), None, Some(absent_as_of_ms))),
                    Sighting::Unknown { relay, reason, .. } => {
                        (relay, ("unknown".to_owned(), Some(text(&reason)), None))
                    }
                };
                if let Some(old) = out.insert(relay.clone(), answer.clone()) {
                    // a relay has one word; the default page has an item for each of its methods
                    assert_eq!((old, word), (answer, Word::Seen), "{relay}");
                }
            }
            after = page.next;
            if after.is_none() {
                break;
            }
        }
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
/// `is_core` the pages of the sightings and the summary of the event document too.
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

// Property: with `coverage_span` a day behind the sessions, the summary of the event document, the pages of the
// sightings (some of them 9 items at a time) and `bb.presence`, for every relay and for one, give one word, reason and
// `absent_as_of` for each (event, relay, instant), those of the rule. `bb.presence`, whose rows the other two read,
// gives them too with the rows of the second day and the checkpoint of the first, as a step leaves them that failed
// after its rows; with both days; and with the spans of an older relay map, after an address became one of another
// relay. So a session that ended after the last closed day counts, and a relay whose refusal is not in `failed` yet is
// not "not asked". Source of truth: `rule`, over the rows as written here, never a view.
#[tokio::test]
async fn presence_words_match_bb_presence() {
    let db = database().await;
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
        let page = q.sightings(&id, instant(summary.at_ms), Word::Absent, 1, None, ANSWER);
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

// Property: a wrong parameter is refused and none reaches the engine as SQL or as a failure of it: a page size of 0, over
// 500 or the largest; a cursor that is no cursor, of another event, of another word or of another instant. An id that
// the record does not know is not found. The first instant of 1970, one before the first session and one past every
// time that the engine holds has the answer of that end of the record. With no time in the budget nothing is read.
// Source of truth: docs/spec/api.md#res-sightings and #errors, and the record.
#[tokio::test]
async fn wrong_parameters() {
    let db = database().await;
    let rec = record();
    rec.write(&db).await;
    alias(&db, 3, 1, 1).await;
    let q = query(&db).await;
    let (id, other) = (event_id(&rec.events[4].id), event_id(&rec.events[5].id));
    let now = instant(at(42));
    let get =
        async |id: &EventId, at: Option<Time>, word: Word, limit: u16, after: Option<&str>| {
            q.sightings(id, at, word, limit, after, ANSWER).await
        };
    for limit in [0, 501, u16::MAX] {
        let err = get(&id, now, Word::Seen, limit, None).await.unwrap_err();
        assert_eq!(err.problem().status, 400, "{limit}: {err:?}");
    }
    let next = get(&id, now, Word::Absent, 1, None)
        .await
        .unwrap()
        .next
        .unwrap();
    assert!(get(&id, now, Word::Absent, 500, Some(&next)).await.is_ok());
    for (id, at, word, after) in [
        (&id, now, Word::Absent, "' OR 1 = 1 --"),
        (&id, now, Word::Absent, ""),
        (&other, now, Word::Absent, next.as_str()),
        (&id, now, Word::Unknown, next.as_str()),
        (&id, instant(at(30)), Word::Absent, next.as_str()),
        (&id, None, Word::Absent, next.as_str()),
    ] {
        let err = get(id, at, word, 1, Some(after)).await.unwrap_err();
        assert_eq!(err.problem().status, 400, "{after}: {err:?}");
    }
    let missing = EventId([0xee; 32]);
    let err = get(&missing, now, Word::Seen, 1, None).await.unwrap_err();
    assert_eq!(err.problem().status, 404, "{err:?}");
    let whole = get(&id, instant(at(1_000)), Word::Seen, 500, None)
        .await
        .unwrap();
    let all = whole.presence.unwrap().relays;
    for (t, relays) in [
        (Some(Time::At(0)), 0),
        (instant(at(0) - 1), 0),
        (instant(i64::MAX), all),
        (Some(Time::At(u64::MAX)), all),
    ] {
        let page = get(&id, t, Word::Seen, 500, None).await.unwrap();
        assert_eq!(page.presence.unwrap().relays, relays, "{t:?}");
    }
    let no_time = Budget {
        max_time: Duration::ZERO,
        ..ANSWER
    };
    let page = q.sightings(&id, now, Word::Seen, 1, None, no_time).await;
    too_broad(&page.unwrap_err());
}
