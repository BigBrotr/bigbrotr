//! What a relay serves (docs/spec/api.md#archive-relay, "One set for `REQ`, `COUNT` and NIP-77"), on the engines of
//! compose.yaml: the same events in a page, in a count and in a set of ids. Every expected list is made from the rows of
//! the fixture by hand, never by a read of the core.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::cmp::Reverse;
use std::collections::HashMap;

use bigbrotr_core::doc::EventBody;
use bigbrotr_core::sign::{Signer, Template};
use bigbrotr_core::{Digest, Kind, Sha256};
use bigbrotr_query::{Budget, Page, Query};
use bigbrotr_store::pg::rows::own_events::{self, OwnEvent, Publication};
use bigbrotr_store::testkit::TempDb;
use common::fixture::{A2, A3, Ev, TWIN1, fixture, id_of};
use common::{A1, ANSWER, T0, anonymous, bodies, budget, exact, filter, query, run};

/// The rows of `current` for the events of `rows`: the newest version of each coordinate, the lowest id of one second.
async fn winners(db: &TempDb, rows: &[Ev]) {
    let mut newest: HashMap<(u16, &str, String), &Ev> = HashMap::new();
    for e in rows.iter().filter(|e| matches!(e.kind, 0 | 30023)) {
        let is_d = |t: &&Vec<String>| t[0] == "d";
        let d = e.tags.iter().find(is_d).map_or("", |t| t[1].as_str());
        let of = newest.entry((e.kind, e.pubkey, d.to_owned())).or_insert(e);
        if (e.created_at, Reverse(&e.id)) > (of.created_at, Reverse(&of.id)) {
            *of = e;
        }
    }
    for ((kind, pubkey, d), e) in newest {
        let row = format!(
            "INSERT INTO current (kind, pubkey, d, w, versions) \
             SELECT {kind}, unhex('{pubkey}'), '{d}', ({}, bitNot(toFixedString(unhex('{}'), 32))), 1",
            e.created_at, e.id
        );
        run(db, &row).await;
    }
}

/// Whether no version of `all` replaces `e`.
fn stands(e: &Ev, all: &[Ev]) -> bool {
    let d = |e: &Ev| e.tags.iter().find(|t| t[0] == "d").cloned();
    !matches!(e.kind, 0 | 30023)
        || !all.iter().any(|k| {
            (k.kind, k.pubkey, d(k)) == (e.kind, e.pubkey, d(e))
                && (k.created_at, Reverse(&k.id)) > (e.created_at, Reverse(&e.id))
        })
}

/// The ids of every page of `json`, `limit` events or `bytes` a page.
async fn pages(q: &Query, json: &str, limit: u16, bytes: u64) -> Vec<String> {
    let f = filter(json);
    let (mut ids, mut after) = (Vec::new(), None);
    loop {
        let page = Page {
            after,
            limit: limit.into(),
            bytes,
        };
        let page = q.served(&f, page, ANSWER).await.unwrap();
        assert!(page.events.len() <= usize::from(limit), "{json}");
        for e in page.events {
            let event: EventBody = serde_json::from_str(&e.clone().json()).unwrap();
            assert_eq!(event.content.as_deref(), Some("text"), "{json}");
            assert!(event.tags.is_some() && event.sig.is_some(), "{json}");
            assert_eq!(
                (event.id, event.created_at),
                (hex::encode(e.id.0), e.created_at)
            );
            ids.push(hex::encode(e.id.0));
        }
        match page.next {
            None => return ids,
            next => after = next,
        }
    }
}

/// The ids of the set of `json`, in the order of a page.
async fn set(q: &Query, json: &str, budget: Budget) -> Vec<String> {
    let mut ids = q
        .served_ids(&filter(json), 1_000, budget)
        .await
        .unwrap_or_else(|e| panic!("{json}: {e}"));
    ids.sort_by_key(|(at, id)| (Reverse(*at), id.0));
    ids.into_iter().map(|(_, id)| hex::encode(id.0)).collect()
}

// Property: a list of ids longer than one statement of a walk (20,000 rows) is whole, with each id once, also where a
// statement ends inside a second; where there are more than `most`, more than `most` come, by one step of the walk at most. Source of truth: the ids that this test gives its events,
// the SHA-256 of their numbers.
#[tokio::test]
async fn long_list_of_a_walk() {
    let db = fixture().await;
    let n = 25_000;
    let (kind, tag) = (1, "['t', 'long']");
    run(
        &db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
             SELECT {kind}, unhex('{A1}'), {T0} + intDiv(number, 3), SHA256(toString(number)), \
                    unhex(repeat('00', 64)), [{tag}], 'text', 4, 'full', 20000 FROM numbers({n})"
        ),
    )
    .await;
    let q = query(&db).await;
    let list = async |most| {
        let f = filter(r##"{"#t": ["long"]}"##);
        let ids = q.served_ids(&f, most, ANSWER).await.unwrap();
        let mut ids: Vec<String> = ids.iter().map(|(_, id)| hex::encode(id.0)).collect();
        ids.sort();
        ids
    };
    let mut every: Vec<String> = (0..n)
        .map(|i| hex::encode(Sha256::digest(i.to_string())))
        .collect();
    every.sort();
    assert_eq!(list(1_000_000).await, every);
    // a step of the walk has 10,000
    assert!((20_501..=30_500).contains(&list(20_500).await.len()));
}

// Property: the pages of a filter to their end, its count and its set of ids are one list, for the operator and for a
// reader without a token: the events that are stored full, each once, of a kind with versions the newest one alone, whether
// `current` knows it or it came today, also for a filter that names a replaced version by its id. Source of truth: the rows
// of the fixture, filtered here by NIP-01.
#[tokio::test]
async fn one_set() {
    let db = fixture().await;
    let mut rows = common::fixture::bodies();
    // the later part of this body raised it (`fixture`)
    rows[6].level = "full";
    // `current` was written before the last five versions came
    let known: Vec<Ev> = rows[..55].to_vec();
    winners(&db, &known).await;
    let all = rows.clone();
    rows.sort_by(|a, b| (b.created_at, &a.id).cmp(&(a.created_at, &b.id)));
    let served = |of: &dyn Fn(&Ev) -> bool| -> Vec<String> {
        let is_served = |e: &&Ev| e.level == "full" && stands(e, &all) && of(e);
        rows.iter()
            .filter(is_served)
            .map(|e| e.id.clone())
            .collect()
    };
    let has = |e: &Ev, name: &str, value: &str| {
        let is = |t: &Vec<String>| t[0] == name && t.get(1).is_some_and(|v| v == value);
        e.tags.iter().any(is)
    };
    let until = T0 + 12;
    let replaced = rows.iter().find(|e| !stands(e, &all)).unwrap();
    let one = format!(r#"{{"ids": ["{}"]}}"#, replaced.id);
    let few = format!(r#"{{"ids": ["{}", "{}", "{TWIN1}"]}}"#, id_of(6), id_of(8));
    let by = format!(r#"{{"authors": ["{A1}", "{A2}"], "kinds": [0, 1, 30023]}}"#);
    let author = format!(r#"{{"authors": ["{A3}"]}}"#);
    let window = format!(r##"{{"since": {T0}, "until": {until}, "#t": ["nostr", "bitcoin"]}}"##);
    let of_t = |e: &Ev| has(e, "t", "nostr") || has(e, "t", "bitcoin");
    let cases: [(&str, Vec<String>); 10] = [
        ("{}", served(&|_| true)),
        (r#"{"kinds": [0]}"#, served(&|e| e.kind == 0)),
        (
            r#"{"kinds": [30023, 7]}"#,
            served(&|e| [30023, 7].contains(&e.kind)),
        ),
        (r#"{"kinds": [1]}"#, served(&|e| e.kind == 1)),
        (r#"{"kinds": [9]}"#, Vec::new()),
        (
            &by,
            served(&|e| [A1, A2].contains(&e.pubkey) && e.kind != 7),
        ),
        (&author, served(&|e| e.pubkey == A3)),
        (
            &window,
            served(&|e| (T0..=until).contains(&e.created_at) && of_t(e)),
        ),
        (
            &few,
            served(&|e| [id_of(6), TWIN1.to_owned()].contains(&e.id)),
        ),
        (&one, Vec::new()),
    ];
    // one profile for each of the four authors
    assert!(cases[1].1.len() == 4 && cases[0].1.len() < rows.len() - 10);
    for q in [query(&db).await, anonymous(&db).await] {
        for (json, want) in &cases {
            // the second one ends each page after one event, as a read that is cut short
            assert_eq!(&pages(&q, json, 7, 1 << 20).await, want, "{json}");
            assert_eq!(&pages(&q, json, 7, 1).await, want, "{json}");
            assert_eq!(&set(&q, json, ANSWER).await, want, "{json}");
            let n = q.served_count(&filter(json), ANSWER).await.unwrap();
            // of the whole record the lists say it, with the events that are not served
            assert!(
                n == exact(want.len()) || *json == "{}" && n.is_about,
                "{json}"
            );
        }
    }
}

// Property: an event larger than the bytes of a page comes whole, alone on its page, and the next page goes on behind it:
// when it is the only one, and between two small ones. Source of truth: the events written here.
#[tokio::test]
async fn an_event_larger_than_a_page() {
    let db = common::database().await;
    let write = async |salt: &str, at: u64, characters: u64| {
        let sql = format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
             SELECT 1, unhex('{A1}'), {T0} + {at}, SHA256('{salt}'), unhex(repeat('00', 64)), [], \
             repeat('x', {characters}), {characters}, 'full', {}",
            common::INS
        );
        run(&db, &sql).await;
    };
    let q = query(&db).await;
    let sizes = async || {
        let (mut sizes, mut after) = (Vec::new(), None);
        loop {
            let page = Page {
                after,
                limit: 500,
                bytes: 10_000,
            };
            let f = filter(r#"{"kinds": [1]}"#);
            let page = q.served(&f, page, ANSWER).await.unwrap();
            let lengths = page
                .events
                .iter()
                .map(|e| e.content.as_ref().map_or(0, String::len));
            sizes.push(lengths.collect::<Vec<_>>());
            after = page.next;
            if after.is_none() {
                return sizes
                    .into_iter()
                    .filter(|of| !of.is_empty())
                    .collect::<Vec<_>>();
            }
            assert!(sizes.len() < 10, "no end: {sizes:?}");
        }
    };
    write("large", 1, 300_000).await;
    assert_eq!(sizes().await, [[300_000]]);
    write("before", 0, 10).await;
    write("after", 2, 20).await;
    // the newest first: the large one begins while the page has room
    assert_eq!(sizes().await, [vec![20, 300_000], vec![10]]);
}

// Property: the count of a filter of the key that this installation signs with is whole where a scan of `events` is over
// the budget and a walk with no end reads its copies. Source of truth: the events that this test writes, one in
// `own_events` and five in the record.
#[tokio::test]
async fn an_own_key_by_a_walk() {
    let db = common::database().await;
    let own = Template {
        created_at: T0,
        kind: Kind(10_166),
        tags: Vec::new(),
        content: String::new(),
    };
    let own = Signer::from_secret([0x5a; 32]).unwrap().sign(own, [7; 32]);
    let row = OwnEvent {
        publication: Publication::Nip66,
        pubkey: own.pubkey.0,
        addr: "10166:".to_owned(),
        id: own.id.0,
        kind: 10_166,
        created_at: T0.try_into().unwrap(),
        event: own.to_json(),
        send_until: None,
    };
    assert!(own_events::put(db.postgres(), &row, &[]).await.unwrap());
    let key = hex::encode(own.pubkey.0);
    let (author, at) = (format!("unhex('{key}')"), format!("{T0} + number"));
    bodies(&db, "own", 5, ["1", &author, &at, "[]"]).await;
    let (kind, author) = ("number % 1000", "SHA256(toString(number))");
    bodies(&db, "far", 100_000, [kind, author, &at, "[]"]).await;
    common::rebuild(&db, &common::ALL).await;
    let q = query(&db).await.with_own_events(&[Publication::Nip66]);
    let f = filter(&format!(r#"{{"authors": ["{key}"]}}"#));
    let n = q.served_count(&f, budget(60_000)).await;
    assert_eq!(n.unwrap(), exact(6));
}
