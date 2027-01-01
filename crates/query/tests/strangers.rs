//! What a stranger can make to look like an event of another: a pubkey or an id with the same first four bytes takes some
//! minutes of trying. And the rows that a stop or a richer copy leaves twice. Each answer is that of the rows written here.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::slice::from_ref;

use bigbrotr_core::nip19::{Coordinate, Input};
use bigbrotr_core::{EventId, Kind, PubKey, clock};
use bigbrotr_pages::filter::Asked;
use bigbrotr_query::{EventAsked, Page, Query, ReadError};
use bigbrotr_store::locator::Locator;
use bigbrotr_store::pg::rows::derived::{self, Derived, State};
use bigbrotr_store::testkit::TempDb;

use common::{A1, ALL, ANSWER, INS, T0, acknowledge, database, filter, query, rebuild, run};

/// Another pubkey that starts as `A1`.
const STRANGER: &str = "1111111177777777777777777777777777777777777777777777777777777777";
/// More than the versions of an address that are looked at first.
const MANY: u64 = 150;

/// The id of an event: `start`, of four bytes, then `n`.
fn id(start: &str, n: u64) -> String {
    format!("{start}{n:056x}")
}

struct Row<'a> {
    id: String,
    pubkey: &'a str,
    kind: u16,
    at: u64,
    tags: &'a str,
}

async fn write(db: &TempDb, rows: &[Row<'_>]) {
    let rows: Vec<String> = rows
        .iter()
        .map(|row| {
            format!(
                "({}, unhex('{}'), {}, unhex('{}'), unhex(repeat('0a', 64)), {}, '', 0, 'full', {INS})",
                row.kind, row.pubkey, row.at, row.id, row.tags
            )
        })
        .collect();
    let sql = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) VALUES {}",
        rows.join(", ")
    );
    run(db, &sql).await;
}

/// The relay `wss://one.example` has these events: id, kind and time.
async fn found_on_one(db: &TempDb, events: &[(String, u16, u64)]) {
    run(
        db,
        "INSERT INTO relay_urls (id, url, network, host, discovered_at, discovered_source) VALUES \
         (1, 'wss://one.example', 'clearnet', 1, now64(3), 'seed')",
    )
    .await;
    let copies: Vec<String> = events
        .iter()
        .map(|(id, kind, at)| {
            format!("({at}, unhex('{id}'), 1, 0, 'live', 0, ({INS}, now64(3), ''), {kind})")
        })
        .collect();
    let sql = format!(
        "INSERT INTO copy_changes (created_at, id, relay_url_id, change_number, method, import_id, first, kind) VALUES {}",
        copies.join(", ")
    );
    run(db, &sql).await;
}

async fn open(db: &TempDb) -> Query {
    rebuild(db, &ALL).await;
    acknowledge(db, &[1_000 * (T0 + 1_000)]).await;
    query(db).await
}

/// What our relay gives for `json`.
async fn served(q: &Query, json: &str) -> Vec<String> {
    let (f, mut ids, mut after) = (filter(json), Vec::new(), None);
    loop {
        let page = Page {
            after,
            limit: 50,
            bytes: 1 << 20,
        };
        let page = q.served(&f, page, ANSWER).await.unwrap();
        ids.extend(page.events.iter().map(|event| hex::encode(event.id.0)));
        match page.next {
            None => return ids,
            next => after = next,
        }
    }
}

async fn asked(
    q: &Query,
    of: &[(&'static str, &str)],
) -> Result<bigbrotr_pages::events::Events, ReadError> {
    let of = of.iter().map(|(name, value)| (*name, (*value).to_owned()));
    q.all_events(Asked(of.collect()), None, 50, ANSWER).await
}

async fn ids(q: &Query, of: &[(&'static str, &str)]) -> Vec<String> {
    let rows = asked(q, of).await.unwrap().events.rows;
    rows.into_iter().map(|row| row.event.id).collect()
}

async fn counted(q: &Query, of: &[(&'static str, &str)], by: &str) -> u64 {
    let of: Vec<(&'static str, &str)> = of.iter().copied().chain([("by", by)]).collect();
    asked(q, &of).await.unwrap().counted.unwrap().whole.unwrap()
}

// Property: the newest version of an address is found behind any number of newer events that only look like its versions:
// of a pubkey that starts as the right one, or dated days ahead; and its old version is no current one. Source of truth:
// NIP-01 on the rows that are written here.
#[tokio::test]
async fn no_event_hides_the_version_that_stands() {
    let db = database().await;
    let row = |id, pubkey, at, tags| Row {
        id,
        pubkey,
        kind: 30023,
        at,
        tags,
    };
    let (x, y) = ("[['d', 'x']]", "[['d', 'y']]");
    // the old version stands in the list of `y` too
    let both = "[['d', 'x'], ['d', 'y']]";
    let (old, new) = (id("aaaaaaaa", 1), id("aaaaaaaa", 2));
    let (stands, last) = (id("aaaaaaaa", 3), id("bbbbbbbb", MANY - 1));
    let mut rows = vec![
        row(old, A1, T0 + 5, both),
        row(new.clone(), A1, T0 + 10, x),
        row(stands.clone(), A1, T0, y),
    ];
    rows.extend((0..MANY).map(|n| row(id("bbbbbbbb", n), STRANGER, T0 + 20 + n, x)));
    rows.extend((0..MANY).map(|n| row(id("cccccccc", n), A1, T0 + 10 * 86_400 + n, y)));
    write(&db, &rows).await;
    let q = open(&db).await;

    let of = |more: &str| format!(r#"{{"authors":["{A1}"],"kinds":[30023]{more}}}"#);
    assert_eq!(served(&q, &of(r##","#d":["x"]"##)).await, from_ref(&new));
    assert_eq!(served(&q, &of(r##","#d":["y"]"##)).await, from_ref(&stands));
    assert_eq!(
        served(&q, &of(r##","#d":["x","y"]"##)).await,
        [new.clone(), stands.clone()]
    );
    assert_eq!(served(&q, &of("")).await, [new.clone(), stands]);
    let all = r##"{"kinds":[30023],"#d":["x"]}"##;
    assert_eq!(served(&q, all).await, [last, new.clone()]);

    let address = Input::Address(Coordinate {
        kind: Kind(30023),
        pubkey: PubKey(hex::decode(A1).unwrap().try_into().unwrap()),
        d: "x".to_owned(),
    });
    let event = q.event(&address, &EventAsked::default(), ANSWER).await;
    assert_eq!(event.unwrap().event.id, new);
}

// Property: a request to delete by the author is found behind any number of older ones by a pubkey that starts as the
// author's. Source of truth: the rows that are written here.
#[tokio::test]
async fn no_event_hides_a_request_to_delete() {
    let db = database().await;
    let (note, request) = (id("aaaaaaaa", 1), id("aaaaaaaa", 2));
    let names = format!("[['e', '{note}']]");
    let row = |id, pubkey, kind, at, tags| Row {
        id,
        pubkey,
        kind,
        at,
        tags,
    };
    let mut rows = vec![
        row(note.clone(), A1, 1, T0, "[]"),
        row(request.clone(), A1, 5, T0 + 1_000, &names),
    ];
    rows.extend((0..600).map(|n| row(id("bbbbbbbb", n), STRANGER, 5, T0 + n, &names)));
    write(&db, &rows).await;
    let q = open(&db).await;
    let note = Input::Event(EventId(hex::decode(&note).unwrap().try_into().unwrap()));
    let event = q.event(&note, &EventAsked::default(), ANSWER).await;
    let requests = event.unwrap().deletion_requests.unwrap();
    let requests: Vec<String> = requests.into_iter().map(|one| one.id).collect();
    assert_eq!(requests, [request]);
}

// Property: a count by an author has no event of a pubkey that starts as theirs, and an event whose rows were written
// twice counts once. Source of truth: the rows that are written here.
#[tokio::test]
async fn a_count_has_each_event_of_the_author_once() {
    let db = database().await;
    run(&db, "SYSTEM STOP MERGES lists").await;
    let row = |id, pubkey, at| Row {
        id,
        pubkey,
        kind: 1,
        at,
        tags: "[['t', 'ferry'], ['t', 'boat']]",
    };
    let own = || (0..3).map(|n| row(id("aaaaaaaa", n), A1, T0 + n));
    let rows: Vec<Row> = own()
        .chain((0..5).map(|n| row(id("bbbbbbbb", n), STRANGER, T0 + n)))
        .collect();
    write(&db, &rows).await;
    write(&db, &own().collect::<Vec<_>>()).await;
    let copies = [(id("aaaaaaaa", 0), 1, T0), (id("bbbbbbbb", 1), 1, T0 + 1)];
    found_on_one(&db, &copies).await;
    let q = open(&db).await;
    let (author, tag) = (("author", A1), ("tag", "t=ferry"));
    for by in ["day", "month", "kind"] {
        for (of, n) in [
            (&[][..], 8),
            (&[("kind", "1")], 8),
            (&[author], 3),
            (&[tag], 8),
            (&[("tag", "t")], 8),
            (&[author, tag], 3),
            (&[author, tag, ("relay", "one.example")], 1),
        ] {
            assert_eq!(counted(&q, of, by).await, n, "{of:?} by {by}");
        }
    }
    assert_eq!(ids(&q, &[("tag", "t")]).await.len(), 8);
}

// Property: an event is on a relay by its whole id: one with the same time and the same start, that the relay has, says
// nothing of it. Source of truth: the rows that are written here.
#[tokio::test]
async fn a_relay_has_what_it_has() {
    let db = database().await;
    let row = |n, pubkey| Row {
        id: id("aaaaaaaa", n),
        pubkey,
        kind: 1,
        at: T0,
        tags: "[['t', 'boat']]",
    };
    write(&db, &[row(1, A1), row(2, STRANGER)]).await;
    let there = id("aaaaaaaa", 2);
    found_on_one(&db, &[(there.clone(), 1, T0)]).await;
    let q = open(&db).await;
    let relay = ("relay", "one.example");
    assert_eq!(ids(&q, &[relay]).await, from_ref(&there));
    assert_eq!(ids(&q, &[relay, ("tag", "t=boat")]).await, [there]);
    assert!(ids(&q, &[relay, ("author", A1)]).await.is_empty());
}

// Property: while an index that an answer comes from is being built again, the answer is refused and not short; what comes
// from another index is not. Source of truth: the state of each, written here.
#[tokio::test]
async fn an_index_that_lacks_events_is_told() {
    let db = database().await;
    let note = Row {
        id: id("aaaaaaaa", 1),
        pubkey: A1,
        kind: 1,
        at: T0,
        tags: "[]",
    };
    write(&db, &[note]).await;
    found_on_one(&db, &[(id("aaaaaaaa", 1), 1, T0)]).await;
    let q = open(&db).await;
    let (relay, kind) = (("relay", "one.example"), ("kind", "1"));
    for (lacks, refused, answered) in [(Locator::Ids, relay, kind), (Locator::Lists, kind, relay)] {
        let set = async |state| {
            let row = Derived::first(lacks.as_str(), state, clock::now());
            derived::put(db.postgres(), &row).await.unwrap();
        };
        set(State::Rebuilding).await;
        let answer = asked(&q, &[refused]).await;
        assert!(
            matches!(answer, Err(ReadError::IndexIncomplete { .. })),
            "{lacks:?}: {answer:?}"
        );
        assert_eq!(ids(&q, &[answered]).await.len(), 1, "{lacks:?}");
        set(State::Ok).await;
        assert_eq!(ids(&q, &[refused]).await.len(), 1, "{lacks:?}");
    }
}
