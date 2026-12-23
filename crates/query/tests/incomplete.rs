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
    A1, ALL, ANSWER, INS, T0, bodies, database, direct, filter, query, rebuild as index, run,
};

/// Two months before `T0`: a rebuild reads this month first.
const OLD: u64 = T0 - 5_000_000;
/// An id that no body has.
const MISSING: &str = "eeeeeeeeeeeeeeee00000000000000000000000000000000000000000000000e";
const RELAY: &str = "wss://r1.example.com";

/// Two notes of A1 with a tag, one in each of two months, and the profile of A1 in the newer one; each seen on the
/// relay 1, with every locator row.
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

/// The answer to one request: `None` when the core answers, else the locator and the insert days of
/// `503 index-incomplete`, or the type of another problem.
type Refused = Option<(String, Vec<i32>)>;

fn refused<T>(answer: Result<T, ReadError>) -> Refused {
    match answer {
        Ok(_) => None,
        Err(ReadError::IndexIncomplete { locator, days }) => Some((locator.to_owned(), days)),
        Err(e) => Some((e.problem().kind, Vec::new())),
    }
}

fn id(hex: &str) -> Input {
    Input::Hex(EventId(hex::decode(hex).unwrap().try_into().unwrap()))
}

/// The page and the count of `json`: one answer for the two.
async fn list(q: &Query, json: &str) -> Refused {
    let f = filter(json);
    let page = refused(q.events(&f, None, ANSWER).await);
    assert_eq!(refused(q.count(&f, ANSWER).await), page, "count of {json}");
    page
}

/// The filters that walk a locator, each with it.
fn walks() -> [(Locator, String); 5] {
    [
        (Locator::Tags, r##"{"#t": ["nostr"]}"##.to_owned()),
        (Locator::ByTime, r#"{"kinds": [1]}"#.to_owned()),
        (Locator::ByTime, format!(r#"{{"since": {OLD}}}"#)),
        (Locator::ByAuthor, format!(r#"{{"authors": ["{A1}"]}}"#)),
        (Locator::IdIndex, format!(r#"{{"relay": "{RELAY}"}}"#)),
    ]
}

// Property: after a rebuild of a locator that stopped behind its first month, each read that goes through it and can
// miss an event of the second month is `503 index-incomplete` with no insert day: one event, by id and by address, a
// list of ids, a count, and a walk over `tags`, `by_time`, `by_author` or the sightings of a relay. An id of the month
// that is read is found, and the walks of the other locators answer. Once a rebuild has ended an unknown id is `404`,
// and every read answers. Source of truth: docs/spec/statistics.md#rebuild ("While `state = 'rebuilding'`, a miss in the
// locator answers index incomplete"), the rows written here, and `ops::rebuild`, the code of `bigbrotr rebuild`.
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
    for rebuilt in ALL {
        rebuild_of(&db, rebuilt, Hooks::killed(Step::Month(1))).await;
        let gap = |of: Locator| (of == rebuilt).then(|| (rebuilt.as_str().to_owned(), Vec::new()));
        let (mut got, mut want) = (Vec::new(), Vec::new());
        let lists = [
            (None, old.as_str()),
            (gap(Locator::IdIndex), new),
            (gap(Locator::IdIndex), MISSING),
        ]
        .map(|(gap, id)| (gap, format!(r#"{{"ids": ["{id}"]}}"#)));
        for (gap, json) in walks()
            .map(|(of, json)| (gap(of), json))
            .into_iter()
            .chain(lists)
        {
            got.push((json.clone(), list(&q, &json).await));
            want.push((json, gap));
        }
        for (name, input, gap) in [
            ("the old note", &id(old), None),
            ("the new note", &id(new), gap(Locator::IdIndex)),
            ("the new profile", &profile, gap(Locator::IdIndex)),
        ] {
            got.push((name.to_owned(), refused(q.event(input, ANSWER).await)));
            want.push((name.to_owned(), gap));
        }
        assert_eq!(got, want, "{rebuilt:?} behind its first month");
        let p = q.event(&id(MISSING), ANSWER).await.unwrap_err().problem();
        let of_index = rebuilt == Locator::IdIndex;
        assert_eq!(p.status, if of_index { 503 } else { 404 }, "{p:?}");
        assert!(!p.detail.contains("insert day"), "{}", p.detail);

        rebuild_of(&db, rebuilt, Hooks::default()).await;
        for (json, _) in &want[..want.len() - 3] {
            assert_eq!(list(&q, json).await, None, "{rebuilt:?}: {json}");
        }
        for input in [&id(new), &profile] {
            assert_eq!(refused(q.event(input, ANSWER).await), None, "{rebuilt:?}");
        }
        let err = q.event(&id(MISSING), ANSWER).await.unwrap_err();
        assert_eq!((err.problem().status, err.exit_code()), (404, 4));
    }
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
// give `503 index-incomplete` for a walk and for a miss, never a page that lacks events and never `404`. A request that
// finds every asked id looks once, and the others twice. A view in place of the table `derived` plays the rebuild: it
// counts the looks, and the state or the time that a rebuild writes changes from one look to the next. Source of truth:
// docs/spec/statistics.md#rebuild (the state is written before the table is emptied, and after its last row), the count
// of PostgreSQL.
#[tokio::test]
async fn rebuild_during_a_request() {
    let db = record().await;
    let q = query(&db).await;
    let [new, _] = &direct(&db, "kind = 1").await[..] else {
        panic!("two notes")
    };
    db.postgres()
        .batch_execute(
            "INSERT INTO derived (tbl, done_ins, epoch, state, updated) \
               SELECT unnest(ARRAY['id_index', 'tags', 'by_time', 'by_author']), 0, 1, 'ok', now(); \
             ALTER TABLE derived RENAME TO derived_row; CREATE SEQUENCE looks",
        )
        .await
        .unwrap();
    let ids = |id: &str| (Locator::IdIndex, format!(r#"{{"ids": ["{id}"]}}"#));
    let [tags, kinds, window, author, _] = walks();
    let unsure = [tags, kinds, window, author, ids(MISSING)];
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
        for (locator, json) in &unsure {
            let f = filter(json);
            let want = is_rebuilt.then(|| (locator.as_str().to_owned(), Vec::new()));
            assert_eq!(
                refused(q.events(&f, None, ANSWER).await),
                want,
                "{state}: {json}"
            );
            assert_eq!(looks(&db).await, 2, "{state}: {json}");
        }
        assert_eq!(
            refused(q.events(&filter(&ids(new).1), None, ANSWER).await),
            None
        );
        assert_eq!(looks(&db).await, 1, "a hit");
        assert_eq!(refused(q.event(&id(new), ANSWER).await), None);
        assert_eq!(looks(&db).await, 1, "a hit");
        let status = q
            .event(&id(MISSING), ANSWER)
            .await
            .unwrap_err()
            .problem()
            .status;
        assert_eq!(status, if is_rebuilt { 503 } else { 404 }, "{state}");
        assert_eq!(looks(&db).await, 2, "a miss");
    }
}
