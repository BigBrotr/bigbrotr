//! One event, from the rows of one small record: what the statements of `src/event/rows.rs` find and leave out. The
//! decisions on those rows have their cases beside them (`src/event/tests.rs`).

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use bigbrotr_core::doc::Sought;
use bigbrotr_core::nip19::{Coordinate, Input};
use bigbrotr_core::{EventId, Kind, PubKey};
use bigbrotr_pages::event::{Event, State};
use bigbrotr_query::{EventAsked, Query, ReadError};
use bigbrotr_store::testkit::TempDb;

use common::{A1, ANSWER, INS, acknowledge, anonymous, database, query, rebuild, run};

const A2: &str = "2222222222222222222222222222222222222222222222222222222222222222";
const A3: &str = "3333333333333333333333333333333333333333333333333333333333333333";
/// Before the insert day `INS`.
const AT: u64 = common::T0 - 86_400;
const AT_MS: i64 = 1_000 * AT.cast_signed();

const NOTE: u8 = 1;
const OLD: u8 = 2;
const NEW: u8 = 3;
const DRAFT: u8 = 4;
/// Ten days.
const AHEAD: u64 = 864_000;

fn id(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}

fn bytes(hex: &str) -> [u8; 32] {
    hex::decode(hex).unwrap().try_into().unwrap()
}

fn input(n: u8) -> Input {
    Input::Event(EventId(bytes(&id(n))))
}

/// Of the event `of`, its number, kind and time: on the URL `url`, the change `number`, so many seconds after `AT`.
fn change(of: (u8, u16, u64), url: u32, number: u16, method: &str, after: i64) -> String {
    format!(
        "({}, unhex('{}'), {url}, {number}, '{method}', 0, ({INS}, fromUnixTimestamp64Milli({}), ''), {})",
        of.2,
        id(of.0),
        AT_MS + after * 1_000,
        of.1
    )
}

/// A reading of the past on the URL `url` that began so many seconds after `AT` and got through all up to there, but for
/// the seconds of `incomplete`.
fn reading(url: u32, after: i64, kinds: &str, incomplete: &str, not_given: u32) -> String {
    let start = format!("fromUnixTimestamp64Milli({})", AT_MS + after * 1_000);
    let to = AT.cast_signed() + after;
    format!(
        "({url}, {start}, 'past', 0, {kinds}, 0, {to}, 0, {incomplete}, {start}, 'complete', '', {not_given}, {INS})"
    )
}

/// Five relays: 1 has a second URL (6) and was read, 2 was read, 3 was read in part only, 4 was never read, and 5 has a
/// secret path. 7 is an import. The author of `NOTE` lists 1 (by both URLs), 4 and a relay that is not known here.
async fn record() -> TempDb {
    let db = database().await;
    let event = |n: u8, kind: u16, author: &str, after: u64, tags: &str, content: &str| {
        let at = AT + after;
        format!(
            "({kind}, unhex('{author}'), {at}, unhex('{}'), unhex(repeat('0a', 64)), {tags}, '{content}', {}, 'full', {INS})",
            id(n),
            content.len()
        )
    };
    // of three limits one is lower than any event, and one is no number
    db.postgres()
        .batch_execute(
            "INSERT INTO host (id, name, network) OVERRIDING SYSTEM VALUE \
               SELECT n, n || '.example', 'clearnet' FROM generate_series(1, 3) n; \
             INSERT INTO relay_url (id, url, norm_version, host, network, state, health, state_at, discovered_at, \
                                    discovered_source, secret_path) OVERRIDING SYSTEM VALUE \
               SELECT n, 'wss://' || n || '.example', 1, n, 'clearnet', 'active', 'unknown', now(), now(), 'event', false \
               FROM generate_series(1, 3) n; \
             INSERT INTO relay_fact (relay_url_id, name, value, since, seen_at) \
               SELECT n, 'document', jsonb_build_object('doc', jsonb_build_object('limitation', \
                        jsonb_build_object('max_message_length', most))), now(), now() \
               FROM (VALUES (1, '64'::jsonb), (2, '1048576'::jsonb), (3, '\"64\"'::jsonb)) v (n, most)",
        )
        .await
        .unwrap();
    let (note, coordinate) = (id(NOTE), format!("30023:{A1}:a'b"));
    let follows = format!(
        "[['p', '{A2}', 'wss://two.example'], ['p', '{A3}'], ['p', '{A2}'], ['p', 'no key']]"
    );
    let events = [
        event(NOTE, 1, A1, 0, "[]", "però"),
        event(OLD, 3, A1, 0, "[]", ""),
        event(NEW, 3, A1, 100, &follows, ""),
        event(DRAFT, 30023, A1, 0, "[['d', 'a\\'b']]", "one"),
        event(5, 30023, A1, 50, "[['d', 'a\\'b']]", "three"),
        event(6, 30023, A1, 60, "[['d', 'another']]", ""),
        // replies, one of them to a reply; a reaction and one that only cites it are none
        event(
            10,
            1,
            A2,
            10,
            &format!("[['e', '{note}', '', 'root']]"),
            "first",
        ),
        event(
            11,
            1111,
            A3,
            20,
            &format!("[['E', '{note}'], ['e', '{}']]", id(10)),
            "second",
        ),
        event(12, 7, A2, 30, &format!("[['e', '{note}']]"), "+"),
        event(
            13,
            1,
            A2,
            30,
            &format!("[['e', '{note}', '', 'mention']]"),
            "see",
        ),
        // requests: by the author, by another, for the coordinate before and after the newer version, for everything
        event(20, 5, A1, 40, &format!("[['e', '{note}']]"), "a mistake"),
        event(21, 5, A2, 40, &format!("[['e', '{note}']]"), "not mine"),
        event(
            22,
            5,
            A1,
            40,
            &format!("[['a', '{}']]", coordinate.replace('\'', "\\'")),
            "old draft",
        ),
        event(23, 62, A3, 40, "[['relay', 'ALL_RELAYS']]", ""),
        event(24, 62, A3, 40, "[['relay', 'wss://one.example']]", ""),
        event(
            30,
            10002,
            A1,
            0,
            "[['r', 'wss://ONE.example/'], ['r', 'wss://also-one.example', 'write'], ['r', 'wss://four.example'], ['r', 'wss://nobody.example'], ['r', 'wss://two.example', 'read']]",
            "",
        ),
        event(31, 0, A1, 0, "[]", r#"{"name":"old"}"#),
        event(32, 0, A1, 5, "[]", r#"{"name":"Marta"}"#),
        event(33, 3, A2, 0, &format!("[['p', '{A1}']]"), ""),
        event(34, 3, A2, 5, "[]", ""),
        event(35, 3, A3, 5, &format!("[['p', '{A1}']]"), ""),
        // a text, and a version of it that is dated ten days ahead
        event(40, 30023, A2, 0, "[['d', 'text']]", "now"),
        event(41, 30023, A2, AHEAD, "[['d', 'text']]", "ahead"),
    ];
    let (n, o, w, r) = (
        (NOTE, 1, AT),
        (OLD, 3, AT),
        (NEW, 3, AT + 100),
        (20, 5, AT + 40),
    );
    let changes = [
        change(n, 1, 0, "live", 1),
        change(n, 6, 0, "req", 50),
        change(n, 2, 0, "live", 2),
        change(n, 2, 1, "req", 500),
        change(n, 5, 0, "neg", 3),
        change(r, 2, 0, "live", 45),
        change(o, 1, 0, "live", 1),
        change(w, 1, 0, "live", 101),
        change(o, 2, 0, "live", 1),
        change((40, 30023, AT), 1, 0, "live", 1),
        change((41, 30023, AT + AHEAD), 1, 0, "live", 2),
        change((40, 30023, AT), 2, 0, "live", 1),
    ];
    let all = "[(0, 65535)]";
    let readings = [
        reading(1, 900, all, "[]", 0),
        reading(2, 500, all, "[]", 0),
        // none of these proves that the relay lacks the note
        reading(3, 900, all, &format!("[{AT}]"), 0),
        reading(3, 800, "[(3, 7)]", "[]", 0),
        reading(3, 700, all, "[]", 1),
    ];
    for sql in [
        format!("INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) VALUES {}", events.join(", ")),
        "INSERT INTO relay_urls (id, url, network, host, discovered_at, discovered_source) VALUES \
         (1, 'wss://one.example', 'clearnet', 1, now64(3), 'seed'), (2, 'wss://two.example', 'clearnet', 2, now64(3), 'seed'), \
         (3, 'wss://three.example', 'clearnet', 3, now64(3), 'seed'), (4, 'wss://four.example', 'clearnet', 4, now64(3), 'seed'), \
         (5, 'wss://five.example/0123456789abcdef0123456789abcdef', 'clearnet', 5, now64(3), 'seed'), \
         (6, 'wss://also-one.example', 'clearnet', 1, now64(3), 'seed'), (7, 'import:7', 'import', 0, now64(3), 'import')".to_owned(),
        "INSERT INTO relay_of_url (relay_url_id, relay_id, version) VALUES (6, 1, 1)".to_owned(),
        format!("SYSTEM RELOAD DICTIONARY {}.relay_of_url_now", db.name()),
        format!("INSERT INTO copy_changes (created_at, id, relay_url_id, change_number, method, import_id, first, kind) VALUES {}", changes.join(", ")),
        format!("INSERT INTO readings (relay_url_id, started_at, looks_at, with_auth, kinds, created_from, created_to, read_back_to, \
                 incomplete_created_at, ended_at, outcome, reason, ids_not_given, insert_day) VALUES {}", readings.join(", ")),
    ] {
        run(&db, &sql).await;
    }
    rebuild(&db).await;
    acknowledge(&db, &[1_000 * (AT + 1_000)]).await;
    db
}

async fn get(q: &Query, n: u8, asked: &EventAsked) -> Event {
    q.event(&input(n), asked, ANSWER).await.unwrap()
}

// Property: the five kinds that have a partition of their own are found whatever their time, with their copies and the
// requests of their author, and a removal of their month takes nothing from what a reading before it proves; of another
// kind it does. Source of truth: the rows that are written here.
#[tokio::test]
async fn an_old_profile_is_found_and_outlives_its_month() {
    const PROFILE: u8 = 50;
    const TEXT: u8 = 51;
    const REQUEST: u8 = 52;
    let db = record().await;
    // more than a year before every other event, and a request of the same month
    let old = AT - 400 * 86_400;
    let event = |n: u8, kind: u16, at: u64, tags: &str| {
        format!(
            "({kind}, unhex('{A3}'), {at}, unhex('{}'), unhex(repeat('0a', 64)), {tags}, '', 0, 'full', {INS})",
            id(n)
        )
    };
    let names = format!("[['e', '{}'], ['e', '{}']]", id(PROFILE), id(TEXT));
    let events = [
        event(PROFILE, 0, old, "[]"),
        event(TEXT, 1, old, "[]"),
        event(REQUEST, 5, old + 60, &names),
    ];
    let changes = [(PROFILE, 0, old), (TEXT, 1, old), (REQUEST, 5, old + 60)];
    let changes = changes.map(|of| change(of, 1, 0, "req", 400));
    let month = bigbrotr_core::time::Partition::of(old).value();
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) VALUES {}",
            events.join(", ")
        ),
        format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, change_number, method, import_id, first, kind) VALUES {}",
            changes.join(", ")
        ),
        // after every reading of `record`
        format!(
            "INSERT INTO prune_log (id, at, what, arg, tables, state, step, rows, updated) VALUES \
             (1, now64(3), 'months', '[{month}]', ['events'], 'done', 3, 0, now64(3))"
        ),
    ] {
        run(&db, &sql).await;
    }
    rebuild(&db).await;
    let q = query(&db).await;
    let every = EventAsked {
        every_relay: true,
        ..EventAsked::default()
    };
    for (n, on_two) in [(PROFILE, State::NotFound), (TEXT, State::NotChecked)] {
        let e = get(&q, n, &every).await;
        let states = states(&e);
        assert!(states.contains(&("one", State::Found)), "{n}: {states:?}");
        assert!(states.contains(&("two", on_two)), "{n}: {states:?}");
        let requests = e.deletion_requests.unwrap();
        let requests: Vec<&str> = requests.iter().map(|one| one.id.as_str()).collect();
        // and the one of `record` by the same author, to vanish from every relay
        assert_eq!(requests, [id(REQUEST), id(23)], "{n}");
    }
}

/// Each relay that is shown, by the name of its host, with its state.
fn states(e: &Event) -> Vec<(&str, State)> {
    let rows = e.relays.iter().flat_map(|relays| &relays.rows);
    let host = |url: &str| -> usize { url.find(".example").unwrap() };
    let state = |on: &bigbrotr_pages::event::OnRelay| on.state;
    rows.map(|on| (&on.relay["wss://".len()..host(&on.relay)], state(on)))
        .collect()
}

#[tokio::test]
async fn an_event_has_what_the_record_says_of_it() {
    let db = record().await;
    let q = query(&db).await;
    let all = EventAsked::default();
    let e = get(&q, NOTE, &all).await;

    assert_eq!(
        (
            e.event.content.as_deref(),
            e.characters,
            e.event.sig.clone()
        ),
        (Some("però"), Some(4), "0a".repeat(64))
    );
    assert_eq!(e.names[A1], "Marta");
    assert_eq!(e.relays_with_lower_limit, Some(1));

    // the relays
    let seen =
        |on: &bigbrotr_pages::event::OnRelay| (on.first_seen_ms, on.last_seen_ms, on.in_relay_list);
    let ms = |after: i64| Some(AT_MS + after * 1_000);
    assert_eq!(
        states(&e),
        [
            ("one", State::Found),
            ("two", State::NoLongerFound),
            ("five", State::IdOnly)
        ]
    );
    let relays = e.relays.as_ref().unwrap();
    assert_eq!(
        seen(&relays.rows[0]),
        (ms(1), ms(900), Some(true)),
        "two URLs, one relay"
    );
    assert_eq!(seen(&relays.rows[1]), (ms(2), ms(2), Some(false)));
    assert_eq!(relays.rows[1].deletion_request_ms, ms(45));
    let list = e.relay_list.as_ref().unwrap();
    assert_eq!(
        (list.relays, list.found_on),
        (3, 1),
        "one, four and the one that nobody knows"
    );
    let of = |state| EventAsked {
        state: Some(state),
        ..all.clone()
    };
    let not_checked = get(&q, NOTE, &of(State::NotChecked)).await;
    assert_eq!(
        states(&not_checked),
        [("three", State::NotChecked), ("four", State::NotChecked)]
    );
    let then = EventAsked {
        at_ms: ms(100),
        ..all.clone()
    };
    assert_eq!(
        states(&get(&q, NOTE, &then).await)[1],
        ("two", State::Found),
        "as it was"
    );

    // who names it
    let requests = e.deletion_requests.as_ref().unwrap();
    let requests: Vec<_> = requests
        .iter()
        .map(|r| (r.id.clone(), r.reason.as_str(), r.found_on))
        .collect();
    assert_eq!(requests, [(id(20), "a mistake", 1)]);
    let thread = &e.thread.as_ref().unwrap().rows;
    let thread: Vec<_> = thread
        .iter()
        .map(|r| {
            (
                r.depth,
                r.id.clone(),
                r.event.as_ref().unwrap().text.as_str(),
            )
        })
        .collect();
    assert_eq!(
        thread,
        [
            (0, id(NOTE), "però"),
            (1, id(10), "first"),
            (2, id(11), "second")
        ]
    );
    assert_eq!(e.replies, Some(2));
    let reply = get(&q, 11, &all).await.thread.unwrap().rows;
    assert_eq!(
        Vec::from_iter(reply.iter().map(|r| r.id.clone())),
        [id(NOTE), id(10), id(11)]
    );
    let vanished = get(&q, 11, &all).await.deletion_requests.unwrap();
    assert_eq!(
        Vec::from_iter(vanished.iter().map(|r| r.id.clone())),
        [id(23)]
    );

    // a list with versions
    let e = get(&q, NEW, &all).await;
    let versions = e.versions.as_ref().unwrap();
    assert_eq!(
        (
            versions.total,
            versions.rows[0].tags,
            versions.rows[1].id.clone()
        ),
        (Some(2), 4, id(OLD))
    );
    let rows = &e.relays.as_ref().unwrap().rows;
    let of: Vec<_> = rows
        .iter()
        .map(|on| (on.state, on.versions, on.has_version_of))
        .collect();
    assert_eq!(
        of,
        [
            (State::Found, Some(2), None),
            (State::OlderVersion, Some(1), Some(AT))
        ]
    );
    let found_on: Vec<_> = versions.rows.iter().map(|v| v.found_on).collect();
    assert_eq!(found_on, [Some(1), Some(1)]);
    let old = get(&q, OLD, &all).await;
    let of = old.relays.as_ref().unwrap().rows.iter();
    let of: Vec<_> = of.map(|on| (on.state, on.has_version_of)).collect();
    assert_eq!(
        of,
        [(State::NewerVersion, Some(AT + 100)), (State::Found, None)]
    );
    // a version that is dated ahead makes no other one old, and its own page says where it is
    for (n, one, two) in [
        (40, State::Found, State::Found),
        (41, State::Found, State::OlderVersion),
    ] {
        let e = get(&q, n, &all).await;
        assert_eq!(states(&e), [("one", one), ("two", two)], "{n}");
    }
    let follows = e.follows.as_ref().unwrap();
    let back: Vec<_> = follows
        .rows
        .iter()
        .map(|f| {
            (
                f.pubkey.as_str(),
                f.relay.as_deref(),
                f.last_event,
                f.follows_back,
            )
        })
        .collect();
    assert_eq!(
        back,
        [
            (A2, Some("wss://two.example"), Some(AT + 40), Some(false)),
            (A3, None, Some(AT + 40), Some(true))
        ]
    );

    // the coordinate, with a `d` that is no safe text
    let coordinate = Coordinate {
        kind: Kind(30023),
        pubkey: PubKey(bytes(A1)),
        d: "a'b".to_owned(),
    };
    let current = q
        .event(&Input::Address(coordinate), &all, ANSWER)
        .await
        .unwrap();
    assert_eq!(current.event.id, id(5));
    let rows = current.versions.as_ref().unwrap().rows.clone();
    assert_eq!(
        Vec::from_iter(rows.iter().map(|v| (v.id.clone(), v.characters))),
        [(id(5), Some(5)), (id(DRAFT), Some(3))]
    );
    assert_eq!(
        current.deletion_requests.unwrap().len(),
        0,
        "it is newer than the request"
    );
    assert_eq!(
        get(&q, DRAFT, &all).await.deletion_requests.unwrap()[0].id,
        id(22)
    );

    // who may not see a secret path
    let public = anonymous(&db).await;
    let hidden = |e: &Event| e.relays.as_ref().unwrap().rows[2].relay.clone();
    assert_eq!(
        hidden(&get(&public, NOTE, &all).await),
        "wss://five.example/…"
    );
    assert!(hidden(&get(&q, NOTE, &all).await).ends_with("0123456789abcdef"));

    let missing = q.event(&input(99), &all, ANSWER).await;
    assert!(
        matches!(
            missing,
            Err(ReadError::NotFound {
                what: Sought::Event
            })
        ),
        "{missing:?}"
    );

    // a part that fails takes no other with it
    run(&db, "DROP TABLE readings").await;
    let e = get(&q, NOTE, &all).await;
    assert!(e.relays.is_none() && e.copies.is_none());
    assert_eq!(e.replies, Some(2));
}
