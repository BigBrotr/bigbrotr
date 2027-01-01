//! What the core answers while a locator is rebuilt from empty (docs/spec/statistics.md#rebuild, "Locators"), on the
//! engines of compose.yaml: the rebuild is that of `bigbrotr rebuild`, stopped in the middle or run to its end.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use bigbrotr_core::nip19::{Coordinate, Input, ShortId};
use bigbrotr_core::{EventId, Kind, PubKey};
use bigbrotr_query::{EventRelayFilter, Newest, Query, ReadError};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::locator::Locator;
use bigbrotr_store::ops::Hooks;
use bigbrotr_store::ops::rebuild::{self, Rebuild, Step};
use bigbrotr_store::testkit::TempDb;
use common::whole::Whole as _;
use common::{
    A1, ALL, ANSWER, INS, T0, arrive, bodies, database, direct, filter, ids_of, next_of, query,
    rebuild as index, run,
};

/// Two months before `T0`: a rebuild reads this month first.
const OLD: u64 = T0 - 5_000_000;
/// An author with no body but the one that is being stored.
const A2: &str = "2222222222222222222222222222222222222222222222222222222222222222";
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
            "INSERT INTO relay_urls (id, url, network, host, discovered_at, discovered_source) VALUES \
             (1, '{RELAY}', 'clearnet', 1, now64(3), 'test')"
        ),
    )
    .await;
    run(
        &db,
        &format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, import_id, first, kind) \
             SELECT created_at, id, 1, 'live', 0, ({INS}, fromUnixTimestamp64Milli(toInt64(created_at) * 1000), ''), kind \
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

/// The answer to one request, or the locator of `503 index-incomplete` and whether it waits for its whole rebuild, or the type of another
/// problem.
type Answer<T> = Result<T, (String, bool)>;

fn answer<T>(answer: Result<T, ReadError>) -> Answer<T> {
    answer.map_err(|e| match e {
        ReadError::IndexIncomplete(lacks) => {
            (lacks.locator.as_str().to_owned(), lacks.progress.is_some())
        }
        e => (e.problem().kind, false),
    })
}

fn id(hex: &str) -> Input {
    Input::Hex(EventId(hex::decode(hex).unwrap().try_into().unwrap()))
}

/// The ids of the page of `json`, sorted.
async fn page(q: &Query, json: &str) -> Answer<Vec<String>> {
    let page = answer(
        q.events(&filter(json), Newest::OfAnyDate, None, ANSWER)
            .await,
    )?;
    let mut ids = ids_of(&page);
    ids.sort();
    Ok(ids)
}

async fn count(q: &Query, json: &str) -> Answer<Option<u64>> {
    Ok(answer(q.count(&filter(json), None, ANSWER).await)?.count)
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
        (Locator::ByTime, format!(r#"{{"relay": "{RELAY}"}}"#), "1"),
    ]
}

fn list(id: &str) -> String {
    format!(r#"{{"ids": ["{id}"]}}"#)
}

/// The filters whose page misses nothing while another locator is rebuilt: it reads the record, or by arrival
/// (`walks_arrival`) `by_arrival` too, and looks up in `id_index` whether the asked id is stored. Each has the locator
/// that its count walks and the condition of its events. A count has no order: that of a filter by arrival takes the path
/// of a page by `created_at`.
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
            None,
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

/// The count of `json` needs no body, and so no `id_index`: the sightings hold the whole ids of a relay.
fn counts_sightings(json: &str) -> bool {
    json.contains(r#""relay""#)
}

/// The page of `json` walks `by_arrival`.
fn walks_arrival(json: &str) -> bool {
    json.contains(r#""sort": "arrived_ms""#)
}

// Property: after a rebuild of a locator that stopped behind its first month, each read that goes through it and can
// miss an event of the second month is `503 index-incomplete` with no insert day: one event and the page of its relays,
// by id and by address, a list of ids, a walk over `tags`, `by_time`, `by_author` or the sightings of a relay, and the
// count of each but the relay. An id of the month that is read is found, and the walks of the other locators, also of a
// filter that two of them can read, give all their events. Once the rebuild has ended an unknown id is `404`, and every
// read gives all its events. Source of truth: docs/spec/statistics.md#rebuild ("While `state = 'rebuilding'`, a miss in
// the locator answers index incomplete"), a direct query over `events`, and `ops::rebuild`, the code of `bigbrotr rebuild`.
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
    // by `tags`, or by `by_time` while that one is rebuilt
    let either = r##"{"kinds": [1], "#t": ["nostr"]}"##.to_owned();
    reads.push((None, either, stored(&db, "kind = 1").await));
    let served = EventRelayFilter::default();
    let relays = async |input: &Input| {
        let found = q.event_found(input, None, ANSWER).await?;
        let page = q.event_relays(&found, None, &served, 5, None).await;
        page.map(|_| ())
    };
    for rebuilt in ALL {
        rebuild_of(&db, rebuilt, Hooks::killed(Step::Month(1))).await;
        let gap = |of: Option<Locator>| match of {
            Some(of) if of == rebuilt => Err((rebuilt.as_str().to_owned(), true)),
            _ => Ok(()),
        };
        for (of, json, ids) in &reads {
            let want = gap(*of).map(|()| ids.clone());
            assert_eq!(page(&q, json).await, want, "{rebuilt:?}: {json}");
            let want = gap(of.filter(|_| !counts_sightings(json)));
            let want = want.map(|()| u64::try_from(ids.len()).ok());
            assert_eq!(count(&q, json).await, want, "{rebuilt:?}: {json}");
        }
        for (name, input, of) in [
            ("the old note", &id(old), None),
            ("the new note", &id(new), Some(Locator::IdIndex)),
            ("the new profile", &profile, Some(Locator::IdIndex)),
        ] {
            let got = answer(q.event_doc(input, None, ANSWER).await).map(|_| ());
            assert_eq!(got, gap(of), "{rebuilt:?}: {name}");
            let got = answer(relays(input).await);
            assert_eq!(got, gap(of), "{rebuilt:?}: the relays of {name}");
        }
        let p = q
            .event_doc(&id(MISSING), None, ANSWER)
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
            assert!(
                q.event_doc(input, None, ANSWER).await.is_ok(),
                "{rebuilt:?}"
            );
        }
        let err = q.event_doc(&id(MISSING), None, ANSWER).await.unwrap_err();
        assert_eq!((err.problem().status, err.exit_code()), (404, 4));
    }
}

// Property: with the rebuild of each other locator stopped behind its first month, a page by arrival, with any field, a
// page by address and one of the kinds of an author give all their events. The count of a filter by arrival is `503
// index-incomplete` of the locator that it walks, and so is a page by arrival that misses an asked id. Source of truth:
// a direct query over `events`, and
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
        let want = of.map_or(Ok(n), |of| Err((of.as_str().to_owned(), true)));
        assert_eq!(count(&q, &json).await, want, "count of {json}");
    }
    let gone = format!(r#"{{"ids": ["{new}", "{MISSING}"], "sort": "arrived_ms"}}"#);
    let gap = (Locator::IdIndex.as_str().to_owned(), true);
    assert_eq!(page(&q, &gone).await, Err(gap));
}

// Property: a body of an epoch that is not acknowledged is in `events` and in no locator yet: each answer that would say
// that the record has nothing of it is `503 index-incomplete` with a short wait: one event, a list of ids, a
// short id, the page of an author with no other event. So it is when the epoch took its number after the look of the
// request, and while a rebuild of `by_arrival` has taken the row that names the body. An id that nobody sent is not found
// all the while, but beside that rebuild; a list says only what is acknowledged. Source of truth:
// docs/spec/flow.md#epoch (the order of the steps), docs/spec/api.md#read-paths, the rows written here.
#[tokio::test]
async fn a_body_that_is_being_stored_is_not_absent() {
    const NUMBER: u64 = (T0 + 100) * 1000;
    let db = record().await;
    let q = query(&db).await;
    let pg = async |sql: &str| db.postgres().batch_execute(sql).await.unwrap();
    let author = format!("unhex('{A2}')");
    let (of_late, at) = (format!("pubkey = {author}"), T0.to_string());
    bodies(&db, "late", 1, ["1", &author, &at, "[]"]).await;
    let named = "SELECT substring(id, 1, 8), kind, created_at, substring(pubkey, 1, 4) FROM events";
    let named = named.replace(
        "SELECT",
        &format!("INSERT INTO by_arrival SELECT {NUMBER},"),
    );
    run(&db, &format!("{named} WHERE {of_late}")).await;
    let late = stored(&db, &of_late).await.remove(0);
    let old = stored(&db, "kind = 0").await.remove(0);
    let ids = format!(r#"{{"ids": ["{old}", "{late}"]}}"#);
    let short = ShortId {
        head: late[..12].to_owned(),
        tail: String::new(),
    };
    // Each answer that names the late body: whether it says that the body is there.
    let asked = async || {
        [
            answer(q.event_doc(&id(&late), None, ANSWER).await).map(|_| ()),
            page(&q, &ids).await.map(|_| ()),
            answer(q.event_of(&short, ANSWER).await).map(|_| ()),
            answer(q.resolve(&late, ANSWER).await).map(|_| ()),
            answer(q.author(&PubKey([0x22; 32]), ANSWER).await).map(|_| ()),
        ]
        .map(|got| got.map_err(|(kind, _)| kind))
    };
    let missing = async || answer(q.event_doc(&id(MISSING), None, ANSWER).await).map(|_| ());
    let (waits, none) = (
        |of: &str| Err((of.to_owned(), false)),
        Err(("/docs/problems#not-found".to_owned(), false)),
    );
    let not_yet = ["id_index", "id_index", "id_index", "id_index", "by_author"];
    let not_yet = not_yet.map(|of| Err(of.to_owned()));
    let no_list = format!(r#"{{"authors": ["{A2}"]}}"#);

    pg(&format!(
        "INSERT INTO open_epoch (epoch, writer) VALUES ({NUMBER}, 'live')"
    ))
    .await;
    for state in ["open", "taken after the look"] {
        assert_eq!(asked().await, not_yet, "{state}");
        assert_eq!(missing().await, none, "{state}");
        assert_eq!(page(&q, &no_list).await, Ok(Vec::new()), "{state}");
        pg("DELETE FROM open_epoch").await;
    }

    pg(&format!(
        "INSERT INTO open_epoch (epoch, writer) VALUES ({NUMBER}, 'live')"
    ))
    .await;
    run(&db, "TRUNCATE TABLE by_arrival").await;
    // a rebuild that runs, before it has said when it emptied the table and after
    pg("INSERT INTO job (name, state) VALUES ('rebuild:by_arrival', 'running')").await;
    for emptied in ["null".to_owned(), (NUMBER + 1000).to_string()] {
        pg(&format!(
            "UPDATE job SET checkpoint = '{{\"progress\": 0, \"emptied\": {emptied}}}'"
        ))
        .await;
        assert_eq!(asked().await, not_yet, "{emptied}");
        assert_eq!(missing().await, waits("id_index"), "{emptied}");
    }

    index(&db, &ALL).await;
    pg(&format!(
        "DELETE FROM open_epoch; INSERT INTO batch (epoch, writer, w, insert_day, rows, chain_ms) \
         VALUES ({NUMBER} + 120000, 'live', now(), 20000, 1, 1)"
    ))
    .await;
    assert_eq!(asked().await, [const { Ok(()) }; 5]);
    assert_eq!(missing().await, none);
}

// Property: an answer that says that the record has not an id asks `by_arrival` once, and of that table the epochs that
// are not acknowledged alone: its cost does not grow with the record. An answer with nothing missed does not ask it.
// Source of truth: the granules in the query log of ClickHouse, and those of the parts.
#[tokio::test]
async fn a_missed_id_reads_the_epochs_that_are_not_done() {
    const EPOCHS: u64 = 500;
    const NUMBER: u64 = (T0 + 100) * 1000;
    let db = record().await;
    let q = query(&db).await;
    let first = NUMBER - 1_000 * EPOCHS;
    run(
        &db,
        &format!(
            "INSERT INTO by_arrival (epoch, id8, kind, created_at, pk4) \
             SELECT {first} + 1000 * intDiv(number, 2000), substring(SHA256(toString(number)), 1, 8), 1, {T0}, 'aaaa' \
             FROM numbers(2000 * {EPOCHS})"
        ),
    )
    .await;
    let sql = format!(
        "INSERT INTO batch (epoch, writer, w, insert_day, rows, chain_ms) VALUES ({NUMBER}, 'live', now(), 20000, 1, 1); \
         INSERT INTO open_epoch (epoch, writer) VALUES ({first} + 100000, 'bulk')"
    );
    db.postgres().batch_execute(&sql).await.unwrap();
    let there = direct(&db, "kind = 1").await.remove(0);
    let clock = "SELECT toString(toUnixTimestamp64Micro(now64(6)))";
    let from: String = db.clickhouse().query(clock).fetch_one().await.unwrap();
    let gone = "cd".repeat(32);
    let of = |ids: &[&str]| format!(r#"{{"ids": ["{}"]}}"#, ids.join(r#"", ""#));
    for (ids, want) in [(vec![there.as_str()], 1), (vec![&there, MISSING, &gone], 1)] {
        assert_eq!(page(&q, &of(&ids)).await.unwrap().len(), want);
    }
    let read: Vec<u64> = db
        .query_log(
            &format!("SELECT ProfileEvents['SelectedMarks'] FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
             AND query_kind = 'Select' AND has(tables, concat(current_database, '.by_arrival')) \
             AND NOT has(databases, 'system') AND query_start_time_microseconds >= fromUnixTimestamp64Micro({from})"),
            1,
        )
        .await;
    let all: u64 = db
        .clickhouse()
        .query("SELECT sum(marks) FROM system.parts WHERE database = currentDatabase() AND table = 'by_arrival' AND active")
        .fetch_one()
        .await
        .unwrap();
    // The two ids are in one granule each of the open epoch, or on the border of two; the last granule of each part can
    // hold a later epoch.
    assert!(
        read.len() == 1 && read[0] <= 8 && all > 900,
        "{read:?} of {all}"
    );
}

// Property (#2011): while `by_arrival` lacks rows after a rebuild that stopped behind its first month, each page by
// arrival, with any field, the first one and one after a position, is `503 index-incomplete` of `by_arrival`, so no client
// moves its cursor past an event that it did not get; the other pages, and the count of a filter by arrival, give all
// their events. After the whole rebuild each page by arrival gives all its events again. Source of truth:
// docs/spec/api.md#read-paths, a direct query over `events`, and `ops::rebuild`, the code of `bigbrotr rebuild`.
#[tokio::test]
async fn arrival_waits_for_its_rebuild() {
    let db = record().await;
    let q = query(&db).await;
    let new = &direct(&db, "kind = 1").await[0];
    let one = filter(r#"{"sort": "arrived_ms", "limit": 1}"#);
    let first = q
        .events(&one, Newest::OfAnyDate, None, ANSWER)
        .await
        .unwrap();
    let next = next_of(&first).unwrap();
    let after_one = async || {
        let page = q.events(&one, Newest::OfAnyDate, Some(&next), ANSWER).await;
        answer(page).map(|page| ids_of(&page).len())
    };
    assert_eq!(after_one().await, Ok(1));

    let gap = || ("by_arrival".to_owned(), true);
    for (hooks, whole) in [
        (Hooks::killed(Step::Month(1)), false),
        (Hooks::default(), true),
    ] {
        rebuild_of(&db, Locator::ByArrival, hooks).await;
        for (_, json, cond) in whole_pages(new) {
            let ids = stored(&db, &cond).await;
            let n = u64::try_from(ids.len()).ok();
            let waits = !whole && walks_arrival(&json);
            let want = if waits { Err(gap()) } else { Ok(ids) };
            assert_eq!(page(&q, &json).await, want, "{json}");
            assert_eq!(count(&q, &json).await, Ok(n), "count of {json}");
        }
        assert_eq!(after_one().await.is_ok(), whole);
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
// give `503 index-incomplete` for a walk, its count and a miss, never a page that lacks events and never `404`. A walk
// looks twice, a request that finds every asked id once, one that misses an id twice at the locator and once at
// `by_arrival`, and one that reads no locator only once at each locator that could have been its path. The document of
// an event that is found looks four times more at `tags`, twice for the request
// to delete it and twice for its `references`, and does not say either then. A view in place of the table `derived` plays
// the rebuild: it counts the looks, and the state or the time that a rebuild writes changes from one look to the next.
// Source of truth: docs/spec/statistics.md#rebuild (the state is written before the table is emptied, and after its last
// row), the count of PostgreSQL.
#[tokio::test]
async fn rebuild_during_a_request() {
    let db = record().await;
    let q = query(&db).await;
    let new = &direct(&db, "kind = 1").await[0];
    db.postgres()
        .batch_execute(
            "INSERT INTO derived (tbl, done_insert_day, epoch, state, updated) \
               SELECT unnest(ARRAY['id_index', 'tags', 'by_time', 'by_author', 'by_arrival']), 0, 1, 'ok', now(); \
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
                "CREATE OR REPLACE VIEW derived AS SELECT tbl, done_insert_day, epoch, map_version, oldest_map_version, kept_months, \
                 moved_months, rolled, {state} AS state, {updated} AS updated FROM derived_row"
            ))
            .await
            .unwrap();
        looks(&db).await;
        // each read with its locator and its looks when that holds every stored event
        let lists = [
            (Locator::IdIndex, list(new), 1),
            (Locator::IdIndex, list(MISSING), 3),
        ];
        let walks = walks().map(|(of, json, _)| {
            (
                of,
                json.clone(),
                if counts_sightings(&json) { 1 } else { 2 },
            )
        });
        for (of, json, n) in walks.into_iter().chain(lists) {
            let gap = || Err((of.as_str().to_owned(), true));
            let want = if is_rebuilt && n >= 2 { gap() } else { Ok(()) };
            let got = page(&q, &json).await.map(|_| ());
            assert_eq!(
                (got, looks(&db).await),
                (want.clone(), n),
                "{state}: {json}"
            );
            let got = count(&q, &json).await.map(|_| ());
            let n = if counts_sightings(&json) { 0 } else { n };
            assert_eq!(
                (got, looks(&db).await),
                (want, n),
                "{state}: count of {json}"
            );
        }
        for (_, json, _) in whole_pages(new) {
            let (want, n) = match walks_arrival(&json) {
                true if is_rebuilt => (Err(("by_arrival".to_owned(), true)), 2),
                true => (Ok(()), 2),
                // `by_author` and `by_time`
                false if json.contains("kinds") => (Ok(()), 2),
                false => (Ok(()), 0),
            };
            let got = page(&q, &json).await.map(|_| ());
            // An asked id that is stored is looked up once. An address looks at `by_author` before the times of its
            // versions, and at it and at `by_arrival` after them, and the record itself answers where it was rebuilt; in the
            // first state its first look, after that of the walk by arrival, says the rebuild at once.
            let is_known = walks_arrival(&json) && state.contains("WHEN 1");
            let of_address = if is_known { 1 } else { 3 };
            let n = n + i64::from(json.contains("ids"));
            let n = n + i64::from(json.contains("coordinates")) * of_address;
            assert_eq!((got, looks(&db).await), (want, n), "{state}: {json}");
        }
        let gone = format!(r#"{{"ids": ["{MISSING}"], "sort": "arrived_ms"}}"#);
        let got = page(&q, &gone).await.map(|_| ());
        // Before the reads of `by_arrival` and of `id_index`, and after the miss, which ends the request when `id_index`
        // was rebuilt; else once more at `by_arrival`, after its last read.
        let (want, n) = if is_rebuilt {
            (Err((Locator::IdIndex.as_str().to_owned(), true)), 3)
        } else {
            (Ok(()), 4)
        };
        assert_eq!((got, looks(&db).await), (want, n), "{state}: {gone}");
        let hit = q.event_doc(&id(new), None, ANSWER).await.unwrap();
        let is_told = [
            hit.marks.deletion_requested.is_some(),
            hit.references.is_some(),
        ];
        assert_eq!(is_told, [!is_rebuilt; 2], "{state}");
        // its author has no relay list: once at `by_author` where that look says the rebuild already, else also after the
        // read, at `by_author` and at `by_arrival`
        let of_list = if state.contains("WHEN 1") { 1 } else { 3 };
        assert_eq!(looks(&db).await, 5 + of_list, "{state}: a hit");
        let status = q
            .event_doc(&id(MISSING), None, ANSWER)
            .await
            .unwrap_err()
            .problem()
            .status;
        assert_eq!(status, if is_rebuilt { 503 } else { 404 }, "{state}");
        assert_eq!(looks(&db).await, 3, "a miss");
    }
}
