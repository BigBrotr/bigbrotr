//! The presence words of `lookup` against the rule of docs/spec/data.md#presence and the view `bb.presence`.

use std::collections::BTreeMap;

use bigbrotr_core::EventId;
use bigbrotr_core::doc::{Proof, Sighting, UnknownReason};
use bigbrotr_core::nip19::Input;
use bigbrotr_core::url;
use bigbrotr_store::Store;
use bigbrotr_store::lookup::{self, Word};
use bigbrotr_store::testkit::TempDb;
use futures_util::{StreamExt, stream};

use crate::fixture::{self, DAY, Ev, HOUR, NOW_MS, Rec, S0, Sg, Ss, hex_of, n64};

/// One answer: word, reason ('' unless unknown), absent_as_of in ms.
type Answer = (String, String, Option<i64>);

fn answer(word: &str, reason: &str, absent_as_of: Option<i64>) -> Answer {
    (word.to_owned(), reason.to_owned(), absent_as_of)
}

/// created_at of most events: 2026-11-27 07:20 UTC.
const C0: u64 = 1_795_800_000;
/// created_at in 2026-10, the month that the prune action removes.
const C_OCT: u64 = 1_791_000_000;
/// The prune action: on 2026-12-03.
const PRUNE_AT: i64 = S0 + 2 * DAY + HOUR;
/// The relays of the random record: 1 to 22 collected through sessions, 23 only through a connection row of collect,
/// 24 never collected. Many relays and few events: the views cost about the same for one relay as for all of them.
const RELAYS: u32 = 24;
const EVENTS: u64 = 12;

fn relay_url(id: u32) -> String {
    format!("wss://r{id}.example")
}

/// A small deterministic generator (xorshift64*): the record is the same at each run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[usize::try_from(self.below(n64(from.len()))).unwrap()]
    }

    fn ms(&mut self, from: i64, span: i64) -> i64 {
        from + i64::try_from(self.below(u64::try_from(span).unwrap())).unwrap()
    }
}

/// The random record: 12 events (each restricted kind, one in the removed month, one with the largest `created_at`),
/// sightings of every method, closed sessions of every status with skipped and kept kinds, saturated
/// seconds and unserved ids, sessions still open, and a prune action of the month 2026-10.
fn record(seed: u64) -> Rec {
    let mut rng = Rng(seed);
    let mut rec = Rec {
        relays: (1..=RELAYS).map(|i| (i, relay_url(i))).collect(),
        ..Rec::default()
    };
    let kinds = [1, 1, 4, 1059, 78, 30078, 1, 7, 6, 1, 9735, 1];
    for n in 0..EVENTS {
        let created_at = match n {
            0 => C_OCT,
            1 => u64::MAX,
            _ => C0 + rng.below(5 * 86_400),
        };
        let kind = kinds[usize::try_from(n).unwrap()];
        rec.events
            .push(Ev::new(&hex_of(1, n), &hex_of(2, n % 3), kind, created_at));
    }
    rec.prunes.push((1, PRUNE_AT, vec![202_610]));
    let methods = ["live", "req", "neg", "live_auth", "req_auth", "neg_auth"];
    for e in rec.events.clone() {
        for relay in 1..=RELAYS {
            if rng.chance(30) {
                for _ in 0..=rng.below(2) {
                    let first_seen = rng.ms(S0 - DAY, 9 * DAY);
                    rec.sightings
                        .push(Sg::of(&e, relay, rng.pick(&methods), first_seen));
                }
            }
        }
    }
    let statuses = [
        "open",
        "ok",
        "ok",
        "ok",
        "interrupted",
        "saturated",
        "refused_auth",
        "refused_size",
        "refused_age",
        "refused",
        "violation",
        "no_credit",
        "inconsistent",
    ];
    let mut id = 1_000;
    for relay in 1..=22 {
        for _ in 0..8 {
            id += 1;
            let method = match rng.below(10) {
                0 => "live",
                1..=5 => "req",
                _ => "neg",
            };
            let t_from = C0 - 2 * 86_400 + rng.below(7 * 86_400);
            let t_to = if rng.chance(15) {
                t_from
            } else {
                t_from + 3_600 + rng.below(3 * 86_400)
            };
            let started = rng.ms(S0 - DAY, 8 * DAY);
            let ended = started + rng.ms(10 * 60_000, 2 * DAY);
            let mut s = Ss::ok(id, relay, method, t_from, t_to.max(t_from + 1), ended);
            s.t_to = t_to;
            s.started = started;
            s.status = rng.pick(&statuses);
            s.access = if rng.chance(30) { "auth" } else { "anon" };
            s.since = t_from.saturating_sub(rng.below(86_400));
            s.until = if rng.chance(20) {
                None
            } else {
                Some(t_to + rng.below(86_400))
            };
            if rng.chance(30) {
                s.skipped = vec![rng.pick(&[(4, 4), (1, 7), (1000, 40000), (6, 6), (78, 78)])];
            } else if rng.chance(12) {
                s.kept = Some(vec![rng.pick(&[(0, 3), (1, 1), (1, 9735)])]);
            }
            if rng.chance(15) {
                let e = rng.pick(&(0..rec.events.len()).collect::<Vec<usize>>());
                s.saturated = vec![rec.events[e].created_at];
            }
            if method == "neg" && rng.chance(35) {
                let e = rng.pick(&(0..rec.events.len()).collect::<Vec<usize>>());
                s.unserved = vec![rec.events[e].id.clone()];
                s.missing = if rng.chance(25) { 101 } else { 1 };
            }
            if method == "live" {
                s.t_from = 0;
                s.t_to = 0;
            }
            rec.sessions.push(s);
        }
    }
    rec.checks.push((23, S0 + HOUR));
    rec
}

/// The rule of docs/spec/data.md#presence as a case table, its rows in the order of that section, applied to the
/// definition of `rec`: the answer for (E, R) at T, or `None` when collect had not read R up to T (no session started,
/// no connection row of collect).
fn case_table(rec: &Rec, e: &Ev, relay: u32, t: i64) -> Option<Answer> {
    let collected = rec
        .sessions
        .iter()
        .any(|s| s.relay == relay && s.started <= t)
        || rec.checks.iter().any(|(r, at)| *r == relay && *at <= t);
    if !collected {
        return None;
    }
    let ca = e.created_at;
    // mon(created_at) of docs/spec/data.md#conventions for the one month that a prune of the record names, 2026-10;
    // 0 stands for every other month, which no prune of the record names.
    let month = if (1_790_812_800..1_793_491_200).contains(&ca) {
        202_610
    } else {
        0
    };
    let removal = rec
        .prunes
        .iter()
        .filter(|(_, _, months)| months.contains(&month))
        .map(|(_, at, _)| *at)
        .max();
    // One sighting per (relay, method, src), its first_seen and ins the least of its rows (docs/spec/data.md#sightings:
    // the rows of one key merge). Removed data: only a sighting written after the day of the removal counts.
    let mut keys: BTreeMap<(&str, u16), (i64, u16)> = BTreeMap::new();
    for s in rec
        .sightings
        .iter()
        .filter(|s| s.id == e.id && s.relay == relay)
    {
        let k = keys
            .entry((s.method, s.src))
            .or_insert((s.first_seen, s.ins));
        *k = (k.0.min(s.first_seen), k.1.min(s.ins));
    }
    let sight: Vec<&str> = keys
        .iter()
        .filter(|(_, (first_seen, ins))| {
            *first_seen <= t && removal.is_none_or(|at| *ins > fixture::day(at))
        })
        .map(|((method, _), _)| *method)
        .collect();
    // Row `served`: a sighting with method live, req or import (or their _auth forms).
    if sight.iter().any(|m| !m.starts_with("neg")) {
        return Some(answer("served", "", None));
    }
    // Row `announced`: only neg sightings.
    if !sight.is_empty() {
        return Some(answer("announced", "", None));
    }
    // Removed data: unknown with the reason removed, never absent.
    if removal.is_some() {
        return Some(answer("unknown", "removed", None));
    }
    // The restricted set: no session proves the absence of its kinds.
    if [4, 1059, 78, 30078].contains(&e.kind) {
        return Some(answer("unknown", "restricted_kind", None));
    }
    let k = e.kind;
    let closed: Vec<&Ss> = rec
        .sessions
        .iter()
        .filter(|s| s.relay == relay && s.status != "open" && s.ended <= t)
        .filter(|s| s.method == "req" || s.method == "neg")
        .collect();
    let inside = |runs: &[(u16, u16)]| runs.iter().any(|(a, b)| *a <= k && k <= *b);
    let skipped = |s: &Ss| match &s.kept {
        Some(kept) => !inside(kept),
        None => inside(&s.skipped),
    };
    let saturated = |s: &Ss| s.saturated.contains(&ca);
    // A neg session's unserved ids: E in unserved, or any id when missing is above the length of unserved.
    let unserved = |s: &Ss| {
        s.method == "neg" && (s.unserved.contains(&e.id) || s.missing > n64(s.unserved.len()))
    };
    // The asked window is since and until of the filter, both included. A session whose filter has no until asked no
    // window (docs/spec/statistics.md#coverage), whatever its end: it is no reason for refused or not_provable.
    let asked = |s: &Ss| s.since <= ca && s.until.is_some_and(|u| ca <= u);
    // Row `absent`: a closed req or neg session whose written window covers created_at outside a saturated second,
    // ended by T, the kind not skipped, E not unserved; absent_as_of is the end of the latest such session.
    let proving = closed
        .iter()
        .filter(|s| s.t_from <= ca && ca < s.t_to && !skipped(s) && !saturated(s) && !unserved(s))
        .map(|s| s.ended)
        .max();
    if let Some(as_of) = proving {
        return Some(answer("absent", "", Some(as_of)));
    }
    // Row `unknown`, by its reasons: not_provable, refused, else not_asked.
    let reason = if closed.iter().any(|s| {
        asked(s) && (s.status == "inconsistent" || skipped(s) || saturated(s) || unserved(s))
    }) {
        "not_provable"
    } else if closed
        .iter()
        .any(|s| asked(s) && ["refused_auth", "refused_size", "refused_age"].contains(&s.status))
    {
        "refused"
    } else {
        "not_asked"
    };
    Some(answer("unknown", reason, None))
}

fn reason_text(r: UnknownReason) -> &'static str {
    match r {
        UnknownReason::NotAsked => "not_asked",
        UnknownReason::Refused => "refused",
        UnknownReason::NotProvable => "not_provable",
        UnknownReason::RestrictedKind => "restricted_kind",
        UnknownReason::Removed => "removed",
    }
}

/// The relay and answer of one item of a sightings page.
fn of_item(item: &Sighting) -> (String, Answer) {
    match item {
        Sighting::Seen {
            relay, presence, ..
        } => {
            let word = serde_json::to_value(presence).unwrap();
            (relay.clone(), answer(word.as_str().unwrap(), "", None))
        }
        Sighting::Absent {
            relay,
            absent_as_of_ms,
            ..
        } => (relay.clone(), answer("absent", "", Some(*absent_as_of_ms))),
        Sighting::Unknown { relay, reason, .. } => {
            (relay.clone(), answer("unknown", reason_text(*reason), None))
        }
    }
}

fn event_id(hex: &str) -> EventId {
    EventId(hex::decode(hex).unwrap().try_into().unwrap())
}

/// The answers of the three pages of `id` at `t`, by relay; every page is read through its cursor, `limit` items at
/// a time.
async fn pages(store: &Store, id: &EventId, t: i64, limit: usize) -> BTreeMap<String, Answer> {
    let mut out = BTreeMap::new();
    for word in [Word::Seen, Word::Absent, Word::Unknown] {
        let mut after: Option<String> = None;
        loop {
            let page = lookup::sightings(store, id, Some(t), NOW_MS, word, limit, after.as_deref())
                .await
                .unwrap();
            for item in &page.items {
                let (relay, a) = of_item(item);
                if let Some(old) = out.insert(relay.clone(), a.clone()) {
                    // a relay has one word; the default page lists it once per method
                    assert_eq!(old, a, "{relay}");
                    assert_eq!(word, Word::Seen);
                }
            }
            match page.next {
                Some(next) => after = Some(next),
                None => break,
            }
        }
    }
    out
}

/// What each source says about one (event, instant), or the first difference.
async fn check(db: &TempDb, store: &Store, rec: &Rec, e: &Ev, t: i64, n: usize) -> Vec<Answer> {
    let want: BTreeMap<String, Answer> = (1..=RELAYS)
        .filter_map(|r| case_table(rec, e, r, t).map(|a| (relay_url(r), a)))
        .collect();
    let id = event_id(&e.id);
    // the sightings pages; one case in four reads them 5 items at a time through the cursors
    let limit = if n.is_multiple_of(4) { 5 } else { 1_000 };
    assert_eq!(
        pages(store, &id, t, limit).await,
        want,
        "pages of {} at {t}",
        e.id
    );
    // bb.presence for every relay at once (relay = '', the form of bb.presence_of), then one relay at a time on
    // every sixth relay
    let sql = crate::views(
        db,
        &format!(
            "SELECT relay, presence, ifNull(reason, ''), toUnixTimestamp64Milli(absent_as_of) \
             FROM bb.presence(relay = '', id = '{}', at = {t}) ORDER BY relay",
            e.id
        ),
    );
    let rows: Vec<(String, String, String, Option<i64>)> = db
        .clickhouse_as(&db.reader().await)
        .query(&sql)
        .fetch_all()
        .await
        .unwrap();
    let all: BTreeMap<String, Answer> = rows
        .into_iter()
        .map(|(r, w, x, a)| (r, (w, x, a)))
        .collect();
    assert_eq!(all, want, "bb.presence of {} at {t}", e.id);
    for (relay, a) in want.iter().skip(n % 6).step_by(6) {
        let sql = crate::views(
            db,
            &format!(
                "SELECT presence, ifNull(reason, ''), toUnixTimestamp64Milli(absent_as_of) \
                 FROM bb.presence(relay = '{relay}', id = '{}', at = {t})",
                e.id
            ),
        );
        let got: Vec<Answer> = db
            .clickhouse_as(&db.reader().await)
            .query(&sql)
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(
            got,
            std::slice::from_ref(a),
            "bb.presence {relay} {} at {t}",
            e.id
        );
    }
    // the document: its summary counts the words
    let doc = lookup::event(store, &Input::Event(id), Some(t), NOW_MS)
        .await
        .unwrap()
        .doc;
    let p = doc.presence.unwrap();
    assert_eq!(p.at_ms, t);
    let count = |w: &str| n64(want.values().filter(|a| a.0 == w).count());
    let reason = |r: &str| n64(want.values().filter(|a| a.1 == r).count());
    let c = &p.counts;
    assert_eq!(
        (c.relays, c.served, c.announced, c.absent, c.unknown),
        (
            n64(want.len()),
            count("served"),
            count("announced"),
            count("absent"),
            count("unknown")
        ),
        "{} at {t}",
        e.id
    );
    let r = &c.unknown_by_reason;
    assert_eq!(
        (
            r.not_asked,
            r.refused,
            r.not_provable,
            r.restricted_kind,
            r.removed
        ),
        (
            reason("not_asked"),
            reason("refused"),
            reason("not_provable"),
            reason("restricted_kind"),
            reason("removed")
        )
    );
    assert_eq!((c.gone, c.gone_by_cause.clone()), (None, None));
    // lookup::presence, the one answer of a relay, on every sixth relay, others than those above
    for (i, (relay, a)) in want.iter().enumerate() {
        if (i + n + 3).is_multiple_of(6) {
            let r = url::canonical(relay).unwrap();
            let item = fixture::recorded(
                lookup::presence(store, &id, &r, Some(t), NOW_MS)
                    .await
                    .unwrap(),
            );
            assert_eq!(
                of_item(&item),
                (relay.clone(), a.clone()),
                "{} at {t}",
                e.id
            );
        }
    }
    want.into_values().collect()
}

// Property: for 1,000 (event, relay, instant) triples and more over a random record (sightings of every method,
// closed sessions of every status, restricted kinds, saturated seconds, skipped and kept kinds, unserved ids, a removed
// month), the document's summary, the three sightings pages (one case in four read through their cursors) and the
// view bb.presence over every relay give one word, reason and absent_as_of per relay, each equal to the case table
// written from docs/spec/data.md#presence; bb.presence on one relay and lookup::presence agree on a sixth of the
// triples each. Source of truth: `case_table`, applied to the definition of the record.
#[tokio::test]
async fn presence_words_match_bb_presence() {
    let db = fixture::database().await;
    let rec = record(0x5eed_1234_abcd_0001);
    rec.write(&db).await;
    let store = db.store_as(&db.reader().await).await;
    let mut cases = Vec::new();
    let mut rng = Rng(7);
    for (n, e) in rec.events.iter().enumerate() {
        for k in 0..4 {
            cases.push((4 * n + k, e, rng.ms(S0 + HOUR, 10 * DAY)));
        }
    }
    let answers: Vec<Vec<Answer>> = stream::iter(cases)
        .map(|(n, e, t)| check(&db, &store, &rec, e, t, n))
        .buffer_unordered(8)
        .collect()
        .await;
    let all: Vec<&Answer> = answers.iter().flatten().collect();
    assert!(all.len() >= 1_000, "{} triples", all.len());
    for word in ["served", "announced", "absent", "unknown"] {
        assert!(all.iter().any(|a| a.0 == word), "no {word}");
    }
    for reason in [
        "not_asked",
        "refused",
        "not_provable",
        "restricted_kind",
        "removed",
    ] {
        assert!(all.iter().any(|a| a.1 == reason), "no {reason}");
    }
}

// Property: kinds 4, 78, 1059 and 30078 under an ok session that covers their created_at, with no sighting, are
// unknown with restricted_kind, for an anonymous and an authenticated session alike; kind 1 under the same sessions is
// absent. The mark is read from the table kinds: with no row there, which only a damaged table has, kind 1 is unknown
// too, never absent. Source of truth: docs/spec/data.md#presence ("Absence holds for one access class only") and
// #kind-registry.
#[tokio::test]
async fn restricted_is_unknown() {
    let db = fixture::database().await;
    let mut rec = Rec {
        relays: vec![(1, relay_url(1)), (2, relay_url(2))],
        ..Rec::default()
    };
    for (n, kind) in [4, 78, 1059, 30078, 1].into_iter().enumerate() {
        rec.events.push(Ev::new(
            &hex_of(3, n64(n)),
            &hex_of(2, 0),
            kind,
            C0 + n64(n),
        ));
    }
    let end = S0 + 2 * HOUR;
    rec.sessions
        .push(Ss::ok(1_001, 1, "req", C0 - 100, C0 + 100, end));
    let mut auth = Ss::ok(1_002, 2, "neg", C0 - 100, C0 + 100, end);
    auth.access = "auth";
    rec.sessions.push(auth);
    rec.write(&db).await;
    let store = db.store_as(&db.reader().await).await;
    let at = S0 + DAY;
    for e in &rec.events {
        let id = event_id(&e.id);
        let want = if e.kind == 1 {
            answer("absent", "", Some(end))
        } else {
            answer("unknown", "restricted_kind", None)
        };
        for relay in [1, 2] {
            let r = url::canonical(&relay_url(relay)).unwrap();
            let item = fixture::recorded(
                lookup::presence(&store, &id, &r, Some(at), NOW_MS)
                    .await
                    .unwrap(),
            );
            assert_eq!(
                of_item(&item),
                (relay_url(relay), want.clone()),
                "kind {}",
                e.kind
            );
        }
        let doc = lookup::event(&store, &Input::Event(id), Some(at), NOW_MS)
            .await
            .unwrap()
            .doc;
        let p = doc.presence.unwrap();
        if e.kind == 1 {
            assert_eq!((p.counts.absent, p.counts.unknown), (2, 0));
        } else {
            assert_eq!(
                (p.counts.unknown, p.counts.unknown_by_reason.restricted_kind),
                (2, 2),
                "kind {}",
                e.kind
            );
        }
    }

    db.clickhouse()
        .query("TRUNCATE TABLE kinds")
        .execute()
        .await
        .unwrap();
    let note = rec.events.iter().find(|e| e.kind == 1).unwrap();
    let r = url::canonical(&relay_url(1)).unwrap();
    let item = lookup::presence(&store, &event_id(&note.id), &r, Some(at), NOW_MS)
        .await
        .unwrap();
    assert_eq!(
        of_item(&fixture::recorded(item)).1,
        answer("unknown", "restricted_kind", None)
    );
}

// Property: an event that an audit found gone is `absent` with the `gone` row as its proof, its cause and the sighting
// before it, and one below the horizon of a relay with the `retention` row, also on a relay that never gave the event;
// the page of the absent relays and the item of one relay agree, and before the audit the relay is `served`. The words
// of the summary add up. Source of truth: the rows written here and docs/spec/api.md#res-sightings (the three proofs).
#[tokio::test]
async fn removal_is_its_proof() {
    let db = fixture::database().await;
    let rec = Rec {
        relays: (1..=3).map(|r| (r, relay_url(r))).collect(),
        events: vec![Ev::new(&hex_of(3, 0), &hex_of(2, 0), 1, C0)],
        sessions: (1..=3)
            .map(|r| Ss::ok(1_000 + u64::from(r), r, "req", 0, 1, S0 + HOUR))
            .collect(),
        ..Rec::default()
    };
    rec.write(&db).await;
    let event = &rec.events[0];
    for sql in [
        format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, kind, first_seen, ins) \
             SELECT {C0}, unhex('{}'), number, 'req', 0, 1, fromUnixTimestamp64Milli({S0}), {} FROM numbers(1, 2)",
            event.id,
            S0 / DAY
        ),
        format!(
            "INSERT INTO transitions (created_at, id, relay, at, state, session) \
             VALUES ({C0}, unhex('{}'), 1, fromUnixTimestamp64Milli({}), 'gone', 77)",
            event.id,
            S0 + 5 * HOUR
        ),
        format!(
            "INSERT INTO retention (relay, at, session, access, t_from, t_min, n) \
             SELECT number, fromUnixTimestamp64Milli({}), 80 + number, 'auth', {C0}, {C0} + 1, 1 FROM numbers(2, 2)",
            S0 + 6 * HOUR
        ),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
    let store = db.store_as(&db.reader().await).await;
    let id = event_id(&event.id);
    let before = serde_json::json!({"method": "req", "first_seen_ms": S0});
    let retention = |session: u64| {
        serde_json::json!({
            "at_ms": S0 + 6 * HOUR, "session": session, "access": "auth", "t_from": C0, "t_min": C0 + 1,
            "cause": "retention"
        })
    };
    let want = [
        (
            S0 + 5 * HOUR,
            serde_json::json!({
                "transition": {"state": "gone", "at_ms": S0 + 5 * HOUR, "session": 77, "cause": "unexplained"},
                "served_before": before
            }),
        ),
        (
            S0 + 6 * HOUR,
            serde_json::json!({"retention": retention(82), "served_before": before}),
        ),
        (
            S0 + 6 * HOUR,
            serde_json::json!({"retention": retention(83), "served_before": null}),
        ),
    ];
    let proven = |item: &Sighting| match item {
        Sighting::Absent {
            absent_as_of_ms,
            proof,
            ..
        } => {
            // the document holds no proof that its own type does not read back
            let text = serde_json::to_value(proof).unwrap();
            assert_eq!(
                serde_json::from_value::<Proof>(text.clone()).unwrap(),
                *proof
            );
            (*absent_as_of_ms, text)
        }
        other => panic!("{other:?}"),
    };
    let at = Some(S0 + DAY);
    let page = lookup::sightings(&store, &id, at, NOW_MS, Word::Absent, 10, None)
        .await
        .unwrap();
    assert_eq!(page.items.iter().map(proven).collect::<Vec<_>>(), want);
    let counts = page.presence.unwrap();
    assert_eq!((counts.relays, counts.served, counts.absent), (3, 0, 3));
    for (relay, want) in (1..).zip(&want) {
        let r = url::canonical(&relay_url(relay)).unwrap();
        let item = lookup::presence(&store, &id, &r, at, NOW_MS).await.unwrap();
        assert_eq!(proven(&fixture::recorded(item)), *want, "relay {relay}");
        let item = lookup::presence(&store, &id, &r, Some(S0 + 4 * HOUR), NOW_MS)
            .await
            .unwrap();
        let word = if relay == 3 { "unknown" } else { "served" };
        assert_eq!(of_item(&fixture::recorded(item)).1.0, word, "relay {relay}");
    }
}
