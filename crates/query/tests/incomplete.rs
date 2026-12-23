//! What the core answers while a locator is rebuilt from empty (docs/spec/statistics.md#rebuild, "Locators"), on the
//! engines of compose.yaml: the rebuild is that of `bigbrotr rebuild`, stopped in the middle or run to its end.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use bigbrotr_core::nip19::{Coordinate, Input};
use bigbrotr_core::{EventId, Kind, PubKey};
use bigbrotr_query::{Query, ReadError};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::ops::Hooks;
use bigbrotr_store::ops::rebuild::{self, Rebuild, Step};
use bigbrotr_store::pg::rows::marked_day::Locator;
use bigbrotr_store::testkit::TempDb;
use common::{
    A1, ALL, ANSWER, INS, T0, arrive, bodies, database, direct, filter, ids_of, query,
    rebuild as index, run,
};

/// Two months before `T0`: a rebuild reads this month first.
const OLD: u64 = T0 - 5_000_000;
/// An id that no body has.
const MISSING: &str = "eeeeeeeeeeeeeeee00000000000000000000000000000000000000000000000e";
const RELAY: &str = "wss://r1.example.com";

/// Two notes of A1 with a tag, one in each of two months, and the profile of A1 in the newer one; each seen on the
/// relay 1, in an epoch of its own, with every locator row.
async fn record() -> TempDb {
    let db = database().await;
    let author = format!("unhex('{A1}')");
    for (salt, kind, at) in [
        ("old", "1", OLD),
        ("new", "1", T0),
        ("profile", "0", T0 + 1),
    ] {
        bodies(
            &db,
            salt,
            1,
            [kind, &author, &at.to_string(), "[['t', 'nostr']]"],
        )
        .await;
    }
    run(
        &db,
        &format!(
            "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) VALUES \
             (1, '{RELAY}', 'clearnet', 1, now64(3), 'test')"
        ),
    )
    .await;
    run(
        &db,
        &format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT created_at, id, 1, 'live', 0, fromUnixTimestamp64Milli(toInt64(created_at) * 1000), {INS}, kind \
             FROM events"
        ),
    )
    .await;
    arrive(&db, "created_at * 1000", "1").await;
    index(&db, &ALL).await;
    db
}

/// `rebuild <locator>` on the installation of `db`, as with collect stopped; with `Hooks::killed` it leaves the table as
/// a stopped process does.
async fn rebuild_of(db: &TempDb, locator: Locator, hooks: Hooks<'_, Step>) {
    let free = DiskFreeMin::Bytes(1);
    let done = Box::pin(rebuild::run_with(
        db.store(),
        locator,
        free,
        &mut |_| {},
        hooks,
    ))
    .await;
    assert!(matches!(done, Ok(Rebuild::Done(_))), "{done:?}");
}

/// The answer to one request, or the locator and the insert days of `503 index-incomplete`, or the type of another
/// problem.
type Answer<T> = Result<T, (String, Vec<i32>)>;

fn answer<T>(answer: Result<T, ReadError>) -> Answer<T> {
    answer.map_err(|e| match e {
        ReadError::IndexIncomplete { locator, days } => (locator.to_owned(), days),
        e => (e.problem().kind, Vec::new()),
    })
}

fn id(hex: &str) -> Input {
    Input::Hex(EventId(hex::decode(hex).unwrap().try_into().unwrap()))
}

/// The ids of the page of `json`, sorted.
async fn page(q: &Query, json: &str) -> Answer<Vec<String>> {
    let page = answer(q.events(&filter(json), None, ANSWER).await)?;
    let mut ids = ids_of(&page);
    ids.sort();
    Ok(ids)
}

async fn count(q: &Query, json: &str) -> Answer<Option<u64>> {
    Ok(answer(q.count(&filter(json), ANSWER).await)?.count)
}

/// The ids of the stored events with `cond`, sorted.
async fn stored(db: &TempDb, cond: &str) -> Vec<String> {
    let mut ids = direct(db, cond).await;
    ids.sort();
    ids
}

/// The filters that walk a locator, each with it and the condition of its events. The page of the third is full, so its
/// walk ends before its range does.
fn walks() -> [(Locator, String, &'static str); 6] {
    let author = format!(r#"{{"authors": ["{A1}"]}}"#);
    let profile = r#"{"kinds": [0], "limit": 1}"#;
    [
        (Locator::Tags, r##"{"#t": ["nostr"]}"##.to_owned(), "1"),
        (Locator::ByTime, r#"{"kinds": [1]}"#.to_owned(), "kind = 1"),
        (Locator::ByTime, profile.to_owned(), "kind = 0"),
        (Locator::ByTime, format!(r#"{{"since": {OLD}}}"#), "1"),
        (Locator::ByAuthor, author, "1"),
        (Locator::IdIndex, format!(r#"{{"relay": "{RELAY}"}}"#), "1"),
    ]
}

fn list(id: &str) -> String {
    format!(r#"{{"ids": ["{id}"]}}"#)
}

/// The filters whose page misses nothing while a locator is rebuilt: it reads the record and `by_arrival`, which no
/// rebuild empties, and looks up in `id_index` whether the asked id is stored. Each has the locator that its count walks and the condition of its events. A count has no order: that of a filter by arrival takes the path of
/// a page by `created_at`.
fn whole_pages(new: &str) -> [(Option<Locator>, String, String); 7] {
    let profile = format!(r#""coordinates": ["0:{A1}:"]"#);
    [
        (
            None,
            format!(r#""authors": ["{A1}"], "kinds": [1]"#),
            "kind = 1",
        ),
        (None, profile.clone(), "kind = 0"),
        (
            None,
            format!(r#"{profile}, "sort": "arrived_ms""#),
            "kind = 0",
        ),
        (
            Some(Locator::ByTime),
            r#""sort": "arrived_ms""#.to_owned(),
            "1",
        ),
        (
            Some(Locator::Tags),
            r##""#t": ["nostr"], "sort": "arrived_ms""##.to_owned(),
            "1",
        ),
        (
            Some(Locator::IdIndex),
            format!(r#""relay": "{RELAY}", "sort": "arrived_ms""#),
            "1",
        ),
        (
            Some(Locator::IdIndex),
            format!(r#""ids": ["{new}"], "sort": "arrived_ms""#),
            &format!("id = unhex('{new}')"),
        ),
    ]
    .map(|(of, fields, cond)| (of, format!("{{{fields}}}"), cond.to_owned()))
}

// Property: after a rebuild of a locator that stopped behind its first month, each read that goes through it and can
// miss an event of the second month is `503 index-incomplete` with no insert day: one event, by id and by address, a
// list of ids, a walk over `tags`, `by_time`, `by_author` or the sightings of a relay, and the count of each. An id of
// the month that is read is found, and the walks of the other locators give all their events. Once the rebuild has ended
// an unknown id is `404`, and every read gives all its events. Source of truth: docs/spec/statistics.md#rebuild ("While
// `state = 'rebuilding'`, a miss in the locator answers index incomplete"), a direct query over `events`, and
// `ops::rebuild`, the code of `bigbrotr rebuild`.
#[tokio::test]
async fn stopped_rebuild_is_not_absent() {
    let db = record().await;
    let q = query(&db).await;
    let [new, old] = &direct(&db, "kind = 1").await[..] else {
        panic!("two notes")
    };
    let profile = Input::Address(Coordinate {
        kind: Kind(0),
        pubkey: PubKey([0x11; 32]),
        d: String::new(),
    });
    let mut reads = vec![
        (None, list(old), vec![old.clone()]),
        (Some(Locator::IdIndex), list(new), vec![new.clone()]),
        (Some(Locator::IdIndex), list(MISSING), Vec::new()),
    ];
    for (of, json, cond) in walks() {
        reads.push((Some(of), json, stored(&db, cond).await));
    }
    for rebuilt in ALL {
        rebuild_of(&db, rebuilt, Hooks::killed(Step::Month(1))).await;
        let gap = |of: Option<Locator>| match of {
            Some(of) if of == rebuilt => Err((rebuilt.as_str().to_owned(), Vec::new())),
            _ => Ok(()),
        };
        for (of, json, ids) in &reads {
            let want = gap(*of).map(|()| ids.clone());
            assert_eq!(page(&q, json).await, want, "{rebuilt:?}: {json}");
            let want = gap(*of).map(|()| u64::try_from(ids.len()).ok());
            assert_eq!(count(&q, json).await, want, "{rebuilt:?}: {json}");
        }
        for (name, input, of) in [
            ("the old note", &id(old), None),
            ("the new note", &id(new), Some(Locator::IdIndex)),
            ("the new profile", &profile, Some(Locator::IdIndex)),
        ] {
            let got = answer(q.event(input, None, ANSWER).await).map(|_| ());
            assert_eq!(got, gap(of), "{rebuilt:?}: {name}");
        }
        let p = q
            .event(&id(MISSING), None, ANSWER)
            .await
            .unwrap_err()
            .problem();
        let of_index = rebuilt == Locator::IdIndex;
        assert_eq!(p.status, if of_index { 503 } else { 404 }, "{p:?}");
        assert!(!p.detail.contains("insert day"), "{}", p.detail);

        rebuild_of(&db, rebuilt, Hooks::default()).await;
        // no other read has changed
        for (_, json, ids) in reads.iter().filter(|(of, ..)| *of == Some(rebuilt)) {
            assert_eq!(
                page(&q, json).await.as_ref(),
                Ok(ids),
                "{rebuilt:?}: {json}"
            );
            let n = u64::try_from(ids.len()).ok();
            assert_eq!(count(&q, json).await, Ok(n), "{rebuilt:?}: {json}");
        }
        for input in [&id(new), &profile] {
            assert!(q.event(input, None, ANSWER).await.is_ok(), "{rebuilt:?}");
        }
        let err = q.event(&id(MISSING), None, ANSWER).await.unwrap_err();
        assert_eq!((err.problem().status, err.exit_code()), (404, 4));
    }
}

// Property: with the rebuild of every locator stopped behind its first month, a page by arrival, with any field, a page
// by address and one of the kinds of an author give all their events. The count of a filter by arrival is `503
// index-incomplete` of the locator that it walks, and so is a page by arrival that misses an asked id. Source of truth: a direct query over `events`, and
// docs/spec/api.md#counts (a count takes the path by `created_at`).
#[tokio::test]
async fn arrival_needs_no_rebuilt_locator() {
    let db = record().await;
    let q = query(&db).await;
    let new = &direct(&db, "kind = 1").await[0];
    for locator in ALL {
        rebuild_of(&db, locator, Hooks::killed(Step::Month(1))).await;
    }
    for (of, json, cond) in whole_pages(new) {
        let ids = stored(&db, &cond).await;
        let n = u64::try_from(ids.len()).ok();
        assert_eq!(page(&q, &json).await, Ok(ids), "{json}");
        let want = of.map_or(Ok(n), |of| Err((of.as_str().to_owned(), Vec::new())));
        assert_eq!(count(&q, &json).await, want, "count of {json}");
    }
    let gone = format!(r#"{{"ids": ["{new}", "{MISSING}"], "sort": "arrived_ms"}}"#);
    let gap = (Locator::IdIndex.as_str().to_owned(), Vec::new());
    assert_eq!(page(&q, &gone).await, Err(gap));
}

/// The looks at a locator since the last call.
async fn looks(db: &TempDb) -> i64 {
    let row = db
        .postgres()
        .query_one("SELECT last_value * is_called::int FROM looks", &[])
        .await
        .unwrap();
    db.postgres()
        .batch_execute("ALTER SEQUENCE looks RESTART")
        .await
        .unwrap();
    row.get(0)
}

// Property (race): a rebuild that begins after the first look of a request, and a whole one that runs between two looks,
// give `503 index-incomplete` for a walk, its count and a miss, never a page that lacks events and never `404`. A walk
// looks twice, a request that finds every asked id once, and one that reads no locator that a rebuild empties never. The
// document of an event that is found looks twice more, at `tags`, and has no `references` then. A view in place of the
// table `derived` plays the rebuild: it counts the looks, and the state or the time that a rebuild writes changes from
// one look to the next. Source of truth: docs/spec/statistics.md#rebuild (the state is written before the table is
// emptied, and after its last row), the count of PostgreSQL.
#[tokio::test]
async fn rebuild_during_a_request() {
    let db = record().await;
    let q = query(&db).await;
    let new = &direct(&db, "kind = 1").await[0];
    db.postgres()
        .batch_execute(
            "INSERT INTO derived (tbl, done_ins, epoch, state, updated) \
               SELECT unnest(ARRAY['id_index', 'tags', 'by_time', 'by_author']), 0, 1, 'ok', now(); \
             ALTER TABLE derived RENAME TO derived_row; CREATE SEQUENCE looks",
        )
        .await
        .unwrap();
    for (state, updated, is_rebuilt) in [
        (
            "CASE nextval('looks') WHEN 1 THEN 'ok' ELSE 'rebuilding' END",
            "updated",
            true,
        ),
        ("state", "updated + nextval('looks') * interval '1 s'", true),
        (
            "CASE nextval('looks') WHEN 0 THEN 'failed' ELSE state END",
            "updated",
            false,
        ),
    ] {
        db.postgres()
            .batch_execute(&format!(
                "CREATE OR REPLACE VIEW derived AS SELECT tbl, done_ins, epoch, canon, canon_removed, kept_months, \
                 rolled, {state} AS state, {updated} AS updated FROM derived_row"
            ))
            .await
            .unwrap();
        looks(&db).await;
        // each read with its locator and its looks when that holds every stored event
        let lists = [
            (Locator::IdIndex, list(new), 1),
            (Locator::IdIndex, list(MISSING), 2),
        ];
        let walks =
            walks().map(|(of, json, _)| (of, json, if of == Locator::IdIndex { 1 } else { 2 }));
        for (of, json, n) in walks.into_iter().chain(lists) {
            let gap = || Err((of.as_str().to_owned(), Vec::new()));
            let want = if is_rebuilt && n == 2 { gap() } else { Ok(()) };
            let got = page(&q, &json).await.map(|_| ());
            assert_eq!(
                (got, looks(&db).await),
                (want.clone(), n),
                "{state}: {json}"
            );
            let got = count(&q, &json).await.map(|_| ());
            assert_eq!(
                (got, looks(&db).await),
                (want, n),
                "{state}: count of {json}"
            );
        }
        for (_, json, _) in whole_pages(new) {
            let got = page(&q, &json).await.map(|_| ());
            let n = i64::from(json.contains("ids"));
            assert_eq!((got, looks(&db).await), (Ok(()), n), "{state}: {json}");
        }
        let gone = format!(r#"{{"ids": ["{MISSING}"], "sort": "arrived_ms"}}"#);
        let got = page(&q, &gone).await.map(|_| ());
        let want = if is_rebuilt {
            Err((Locator::IdIndex.as_str().to_owned(), Vec::new()))
        } else {
            Ok(())
        };
        assert_eq!((got, looks(&db).await), (want, 2), "{state}: {gone}");
        let hit = q.event(&id(new), None, ANSWER).await.unwrap();
        assert_eq!(hit.references.is_none(), is_rebuilt, "{state}");
        assert_eq!(looks(&db).await, 3, "a hit");
        let status = q
            .event(&id(MISSING), None, ANSWER)
            .await
            .unwrap_err()
            .problem()
            .status;
        assert_eq!(status, if is_rebuilt { 503 } else { 404 }, "{state}");
        assert_eq!(looks(&db).await, 2, "a miss");
    }
}
