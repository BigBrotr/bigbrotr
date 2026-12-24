//! The resolver of the one box (docs/spec/web.md#home) over a real record. The forms of an input that need no record
//! are in the unit tests of the module.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::time::SystemTime;

use bigbrotr_core::nip19::{Coordinate, Input, encode};
use bigbrotr_core::url::canonical;
use bigbrotr_core::{EventId, Kind, PubKey};
use bigbrotr_query::ReadError;
use bigbrotr_query::resolve::Target;
use bigbrotr_store::pg::rows::marked_day::{self, Locator};
use bigbrotr_store::testkit::TempDb;

use common::{ANSWER, INS, Reads, T0, database, query, rebuild, run};

const EVENT: [u8; 32] = [0x11; 32];
const AUTHOR: [u8; 32] = [0x22; 32];
/// The id of one event and the key of another.
const BOTH: [u8; 32] = [0x33; 32];
const NONE: [u8; 32] = [0x44; 32];

async fn event(db: &TempDb, id: [u8; 32], key: [u8; 32], kind: u16) {
    run(
        db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES \
             ({kind}, unhex('{}'), {T0}, unhex('{}'), unhex(repeat('00', 64)), [], 'x', 1, 'full', {INS})",
            hex::encode(key),
            hex::encode(id)
        ),
    )
    .await;
}

// Property: each row of the resolver table has its target over the stored events, their authors and the registry; an
// id that shares only its first bytes with a stored one is not it, and a miss is `503` while the locators can lack
// rows. A secret key reaches no statement of the engine. Source of truth: the rows written here, the table of
// docs/spec/web.md#home, and the log of the engine.
#[tokio::test]
async fn table() {
    let db = database().await;
    event(&db, EVENT, AUTHOR, 1).await;
    event(&db, BOTH, AUTHOR, 30_023).await;
    event(&db, [0x55; 32], BOTH, 1059).await;
    run(
        &db,
        "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) VALUES \
         (1, 'wss://one.example', 'clearnet', 0, now64(3), 'seed'), \
         (2, 'wss://two.example/path', 'clearnet', 0, now64(3), 'seed')",
    )
    .await;
    rebuild(&db, &[Locator::IdIndex, Locator::ByAuthor]).await;
    let q = query(&db).await;

    let coordinate = Coordinate {
        kind: Kind(30_023),
        pubkey: PubKey(AUTHOR),
        d: "my-post".to_owned(),
    };
    let relay = |url: &str| canonical(url).unwrap();
    let mut near = [EVENT, AUTHOR];
    for id in &mut near {
        id[31] = 0;
    }
    let rows = [
        (hex::encode(EVENT), Target::Event(EventId(EVENT))),
        (hex::encode(AUTHOR), Target::Author(PubKey(AUTHOR))),
        (
            hex::encode(BOTH),
            Target::EventOrAuthor(EventId(BOTH), PubKey(BOTH)),
        ),
        (hex::encode(NONE), Target::NoEventNorAuthor),
        (hex::encode(near[0]), Target::NoEventNorAuthor),
        (hex::encode(near[1]), Target::NoEventNorAuthor),
        // the page of the event or the author says whether it is here
        (
            encode(&Input::Event(EventId(NONE))),
            Target::Event(EventId(NONE)),
        ),
        (
            encode(&Input::Author(PubKey(NONE))),
            Target::Author(PubKey(NONE)),
        ),
        (
            format!("30023:{}:my-post", hex::encode(AUTHOR)),
            Target::Address(coordinate),
        ),
        (
            "one.example".to_owned(),
            Target::Relay(relay("wss://one.example")),
        ),
        (
            "wss://TWO.example:443/path/".to_owned(),
            Target::Relay(relay("wss://two.example/path")),
        ),
        (
            "two.example".to_owned(),
            Target::UnknownRelay(relay("wss://two.example")),
        ),
        (
            "wss://one.example/'%20OR%201=1".to_owned(),
            Target::UnknownRelay(relay("wss://one.example/'%20OR%201=1")),
        ),
        ("kind 1".to_owned(), Target::Kinds(vec![1])),
        ("#nostr".to_owned(), Target::Hashtag("nostr".to_owned())),
        ("name@one.example".to_owned(), Target::Nip05),
        ("hello world".to_owned(), Target::Text),
    ];
    for (input, target) in rows {
        assert_eq!(q.resolve(&input, ANSWER).await.unwrap(), target, "{input}");
    }

    let reads = Reads::from_now(&db).await;
    let nsec = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
    for input in [
        nsec.to_owned(),
        format!(" nostr:{}", nsec.to_uppercase()),
        format!("{nsec}.example"),
        format!("nsec {}", hex::encode(EVENT)),
    ] {
        let e = q.resolve(&input, ANSWER).await.unwrap_err();
        assert_eq!(e.problem().status, 400);
        assert!(!format!("{e:?}").contains(&nsec[..12]));
    }
    assert_eq!(reads.statements(&db).await, 0);

    // a day that the locators can lack: what is found is an answer, a miss is none
    for locator in [Locator::IdIndex, Locator::ByAuthor] {
        marked_day::mark(db.postgres(), locator, INS, SystemTime::now())
            .await
            .unwrap();
    }
    let found = q.resolve(&hex::encode(EVENT), ANSWER).await.unwrap();
    assert_eq!(found, Target::Event(EventId(EVENT)));
    let found = q.resolve(&hex::encode(AUTHOR), ANSWER).await.unwrap();
    assert_eq!(found, Target::Author(PubKey(AUTHOR)));
    let e = q.resolve(&hex::encode(NONE), ANSWER).await.unwrap_err();
    assert!(matches!(e, ReadError::IndexIncomplete { .. }), "{e:?}");
}
