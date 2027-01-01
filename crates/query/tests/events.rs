//! The questions of events against a scan: one made record of a few thousand events, where each answer is what a walk over
//! the same events in memory gives.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_core::filter::Filter;
use bigbrotr_core::keep::{self as rule, Keep, Since, Stored};
use bigbrotr_core::nip19::Input;
use bigbrotr_core::policy::Selector;
use bigbrotr_core::time::Date;
use bigbrotr_core::{Digest, Event, EventId, Kind, KindRuns, PubKey, Sha256};
use bigbrotr_pages::events::Events;
use bigbrotr_pages::filter::Asked;
use bigbrotr_query::{EventAsked, Query, ReadError};
use bigbrotr_store::ops::text_index::TextIndex;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::upkeep::keep::{self, Taken};

use common::fixture::{A2, A3, A4, quote, tag};
use common::{A1, ANSWER, INS, T0, acknowledge, anonymous, database, query, rebuild, run};

/// The first batch of arrival, and how many there are.
const E0: u64 = 1_796_100_000_000;
const BATCHES: u64 = 5;
const DAY: u64 = 86_400;

struct Ev {
    event: Event,
    /// The relays that had it: 1, also by its second URL, and 2.
    relays: BTreeSet<u32>,
    batch: u64,
}

/// A number below `most` that stands for event `i`.
fn of(i: u64, what: &str, most: u64) -> u64 {
    let hash = Sha256::digest(format!("{what} {i}"));
    u64::from_be_bytes(hash[..8].try_into().unwrap()) % most
}

fn key(hex: &str) -> [u8; 32] {
    hex::decode(hex).unwrap().try_into().unwrap()
}

/// 2,400 events of an hour, 500 of them in one second; the same authors wrote some 400 days before, the kinds 0 and 5 among
/// them, and one version of a profile is dated five days after it came.
fn world() -> Vec<Ev> {
    let authors = [A1, A2, A3, A4];
    let kinds = [1, 1, 1, 7, 3, 0, 5, 30023];
    let made = (0..2_400).map(|i| {
        let pick = |what, most| usize::try_from(of(i, what, most)).unwrap();
        let kind = kinds[pick("kind", 8)];
        let mut tags = Vec::new();
        for value in ["ferry", "a,b", "it's"] {
            if of(i, value, 5) == 0 {
                tags.push(tag(&["t", value]));
            }
        }
        if of(i, "p", 3) == 0 {
            tags.push(tag(&["p", authors[pick("whom", 4)], "wss://relay.example"]));
        }
        if of(i, "few", 200) == 0 {
            tags.push(tag(&["T", "few"]));
            tags.push(tag(&["t"]));
            tags.push(tag(&["few", "few"]));
        }
        if kind == 30023 {
            tags.push(tag(&["d", ["", "one", "two"][pick("d", 3)]]));
        }
        let created_at = match i {
            0..500 => T0 + 1_800,
            2_300.. => T0 - 400 * DAY + of(i, "at", 60),
            _ => T0 + of(i, "at", 3_600),
        };
        let words = [
            "the ferry left",
            "Ferry, left behind",
            "a boat",
            "left the harbour",
        ];
        let mut relays = BTreeSet::new();
        relays.extend((of(i, "one", 3) == 0).then_some(1));
        relays.extend((of(i, "two", 2) == 0).then_some(2));
        Ev {
            event: Event {
                id: EventId(Sha256::digest(format!("id {i}")).into()),
                pubkey: PubKey(key(authors[pick("author", 4)])),
                created_at: if i == 700 { T0 + 5 * DAY } else { created_at },
                kind: Kind(if i == 700 { 0 } else { kind }),
                tags,
                content: words[pick("words", 4)].to_owned(),
                sig: [0; 64],
            },
            relays,
            batch: E0 + of(i, "batch", BATCHES) * 2_000,
        }
    });
    made.collect()
}

/// Words can be searched from now on: of the events that come after it.
async fn words(db: &TempDb) {
    let index = TextIndex::of(db.store()).await.unwrap();
    index.on(&KindRuns::all()).await.unwrap();
    let ready = r#"{"text_index": {"state": "ready", "progress": 100, "kinds": [[0, 65535]], "stop": null}}"#;
    let says = format!(
        "INSERT INTO role_status (role, at, state, since, fields) VALUES ('maintain', now(), 'running', now(), '{ready}')"
    );
    db.postgres().batch_execute(&says).await.unwrap();
}

async fn record(all: &[Ev]) -> TempDb {
    let db = database().await;
    words(&db).await;
    for sql in [
        "INSERT INTO relay_urls (id, url, network, host, discovered_at, discovered_source) VALUES \
         (1, 'wss://one.example', 'clearnet', 1, now64(3), 'seed'), (2, 'wss://two.example', 'clearnet', 2, now64(3), 'seed'), \
         (6, 'wss://also-one.example', 'clearnet', 1, now64(3), 'seed')".to_owned(),
        "INSERT INTO relay_of_url (relay_url_id, relay_id, version) VALUES (6, 1, 1)".to_owned(),
        format!("SYSTEM RELOAD DICTIONARY {}.relay_of_url_now", db.name()),
    ] {
        run(&db, &sql).await;
    }
    // three parts, as batches leave them
    for some in all.chunks(800) {
        let rows: Vec<String> = some.iter().map(row).collect();
        let sql = format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
             SETTINGS exclude_materialize_skip_indexes_on_insert = '' VALUES {}",
            rows.join(", ")
        );
        run(&db, &sql).await;
    }
    let copies = all.iter().enumerate().flat_map(|(i, one)| {
        one.relays.iter().map(move |relay| {
            let url = if *relay == 1 && i % 2 == 0 { 6 } else { *relay };
            let e = &one.event;
            format!(
                "({}, unhex('{}'), {url}, 0, 'live', 0, ({INS}, fromUnixTimestamp64Milli({}), ''), {})",
                e.created_at,
                hex::encode(e.id.0),
                one.batch,
                e.kind.0
            )
        })
    });
    let arrivals = all.iter().map(|one| {
        let e = &one.event;
        let (id, key) = (hex::encode(&e.id.0[..8]), hex::encode(&e.pubkey.0[..4]));
        format!(
            "({}, unhex('{id}'), {}, {}, unhex('{key}'))",
            one.batch, e.kind.0, e.created_at
        )
    });
    for sql in [
        format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, change_number, method, import_id, first, kind) VALUES {}",
            copies.collect::<Vec<_>>().join(", ")
        ),
        format!(
            "INSERT INTO by_arrival (epoch, id8, kind, created_at, pk4) VALUES {}",
            arrivals.collect::<Vec<_>>().join(", ")
        ),
    ] {
        run(&db, &sql).await;
    }
    rebuild(&db).await;
    let batches: Vec<u64> = (0..BATCHES).map(|n| E0 + n * 2_000).collect();
    acknowledge(&db, &batches).await;
    db
}

fn row(one: &Ev) -> String {
    let e = &one.event;
    let list = |values: &Vec<String>| {
        let values: Vec<String> = values.iter().map(|value| quote(value)).collect();
        format!("[{}]", values.join(", "))
    };
    let tags: Vec<String> = e.tags.iter().map(list).collect();
    format!(
        "({}, unhex('{}'), {}, unhex('{}'), unhex(repeat('00', 64)), [{}], {}, {}, 'full', {INS})",
        e.kind.0,
        hex::encode(e.pubkey.0),
        e.created_at,
        hex::encode(e.id.0),
        tags.join(", "),
        quote(&e.content),
        e.content.len()
    )
}

/// The events of the choices `asked`, found by a walk over all.
fn scan<'a>(all: &'a [Ev], asked: &[(&'static str, String)]) -> Vec<&'a Ev> {
    let names = [
        "order",
        "by",
        "with",
        "after",
        "arrived_since",
        "arrived_until",
    ];
    let given = asked.iter().filter(|(name, _)| !names.contains(name));
    let f = Filter::asked(given.map(|(name, value)| (*name, value.as_str())), 0).unwrap();
    let relay = f.relay.as_ref().map(|url| match url.as_str() {
        "wss://two.example" => 2,
        _ => 1,
    });
    let words = f.words.clone().unwrap_or_default().to_lowercase();
    let has_words = |e: &Event| {
        let text: Vec<String> = e
            .content
            .to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .map(str::to_owned)
            .collect();
        words
            .split_whitespace()
            .all(|word| text.iter().any(|one| one == word))
    };
    let found = all.iter().filter(|one| {
        f.takes(&one.event)
            && relay.is_none_or(|relay| one.relays.contains(&relay))
            && has_words(&one.event)
    });
    found.collect()
}

fn ids(found: &[&Ev]) -> Vec<String> {
    found
        .iter()
        .map(|one| hex::encode(one.event.id.0))
        .collect()
}

async fn ask(q: &Query, asked: &[(&'static str, String)], limit: u16) -> Events {
    let answer = q
        .all_events(Asked(asked.to_vec()), None, limit, ANSWER)
        .await;
    answer.unwrap_or_else(|e| panic!("{asked:?}: {e}"))
}

/// Every page of `asked`. A walk by arrival ends where its place stays: a page of it can have no event and go on.
async fn pages(q: &Query, asked: &[(&'static str, String)], limit: u16) -> Vec<String> {
    let (mut ids, mut after) = (Vec::new(), None);
    // every place is an event or a batch, so a walk that goes on behind them all has no end
    for _ in 0..2_500 {
        let mut asked = asked.to_vec();
        asked.extend(after.clone().map(|after| ("after", after)));
        let page = ask(q, &asked, limit).await.events;
        assert!(page.rows.len() <= limit.into(), "{asked:?}");
        assert_eq!(
            page.first,
            1 + u64::try_from(ids.len()).unwrap(),
            "{asked:?}"
        );
        let is_arrival = asked.iter().any(|(_, value)| value == "arrival");
        let is_over = is_arrival && page.next == after;
        ids.extend(page.rows.into_iter().map(|row| row.event.id));
        after = page.next;
        if after.is_none() || is_over {
            return ids;
        }
    }
    panic!("{asked:?}: no end")
}

/// The 28 filters: each kind of list alone, two and three together, a short one beside a long one, and none.
fn filters(all: &[Ev]) -> Vec<Vec<(&'static str, String)>> {
    let id = |i: usize| hex::encode(all[i].event.id.0);
    let (from, to) = (T0 + 1_000, T0 + 1_800);
    let time = |rest: &[(&'static str, &str)]| {
        let mut asked: Vec<_> = rest
            .iter()
            .map(|(name, value)| (*name, (*value).to_owned()))
            .collect();
        asked.extend([("since", from.to_string()), ("until", to.to_string())]);
        asked
    };
    let of = |asked: &[(&'static str, &str)]| -> Vec<(&'static str, String)> {
        asked
            .iter()
            .map(|(name, value)| (*name, (*value).to_owned()))
            .collect()
    };
    let old = (T0 - 399 * DAY).to_string();
    vec![
        vec![],
        time(&[]),
        of(&[("kind", "1")]),
        of(&[("kind", "0,5"), ("until", &old)]),
        of(&[("kind", "30023,7,3")]),
        of(&[("author", A1)]),
        of(&[("author", A1), ("author", A4)]),
        of(&[("author", A2), ("kind", "0")]),
        time(&[("author", A3)]),
        of(&[("tag", "t=ferry")]),
        of(&[("tag", "t=a,b"), ("tag", "t=it's")]),
        of(&[("tag", "T=few")]),
        of(&[("tag", "T=few"), ("tag", "t=ferry"), ("kind", "1")]),
        of(&[("tag", "d="), ("kind", "30023")]),
        time(&[("tag", "t=ferry"), ("author", A1), ("kind", "1,7")]),
        of(&[("tag", "t=nowhere")]),
        of(&[("tag", "t")]),
        time(&[("tag", "p"), ("author", A2)]),
        of(&[("tag", "T"), ("tag", "t=ferry")]),
        of(&[("tag", "d"), ("relay", "one.example")]),
        of(&[("id", &id(3)), ("id", &id(2_350)), ("id", &"ab".repeat(32))]),
        of(&[("id", &id(3)), ("relay", "one.example")]),
        of(&[("relay", "one.example")]),
        of(&[("relay", "wss://also-one.example"), ("kind", "1")]),
        time(&[("relay", "two.example"), ("author", A2)]),
        of(&[("search", "ferry")]),
        of(&[("search", "ferry left"), ("author", A1), ("kind", "1")]),
        of(&[
            ("search", "boat"),
            ("relay", "two.example"),
            ("tag", "t=ferry"),
        ]),
    ]
}

// Property: each filter gives the events that a scan finds, the newest first and of one second by the id, in pages of any
// size and for a reader without a token; the count by day, month or kind has the same events, and so has the walk by arrival,
// in the order in which they came. Source of truth: the events of `world`, held in memory.
#[tokio::test]
async fn each_question_is_a_scan() {
    let all = world();
    let db = record(&all).await;
    let (q, visitor) = (query(&db).await, anonymous(&db).await);
    for asked in filters(&all) {
        let mut found = scan(&all, &asked);
        found.sort_by_key(|one| (Reverse(one.event.created_at), one.event.id));
        let want = ids(&found);
        assert_eq!(pages(&q, &asked, 500).await, want, "{asked:?}");
        let few = &asked[..];
        if want.len() < 400 {
            assert_eq!(pages(&visitor, few, 37).await, want, "{asked:?}");
        }

        for by in ["day", "month", "kind"] {
            let mut counted = asked.clone();
            counted.push(("by", by.to_owned()));
            let counted = ask(&q, &counted, 1).await.counted.unwrap();
            // the lists know 8 bytes of a pubkey: A1 and A4 are one there
            let twins = asked.iter().filter(|(name, _)| *name == "author").count() == 1
                && asked.contains(&("author", A1.to_owned()))
                && !asked.iter().any(|(name, _)| *name == "search");
            let n = u64::try_from(want.len()).unwrap();
            assert!(
                counted.whole == Some(n) || twins && counted.whole >= Some(n),
                "{asked:?} by {by}"
            );
        }

        if asked.iter().any(|(name, _)| *name == "search") {
            continue;
        }
        found.sort_by_key(|one| (one.batch, one.event.id.0));
        let mut came = asked.clone();
        came.extend(
            [("order", "arrival"), ("arrived_since", "2026-12-01")].map(|(a, b)| (a, b.to_owned())),
        );
        assert_eq!(
            pages(&q, &came, 500).await,
            ids(&found),
            "{asked:?} as they came"
        );
    }
}

// Property: a count by kind has each kind with its number; an answer names the relays of an event, one relay once whatever
// its URLs, and how many they are. An event that nobody has is found with one choice less. Source of truth: `world`.
#[tokio::test]
async fn an_answer_says_what_stands_beside_the_events() {
    let all = world();
    let db = record(&all).await;
    let q = query(&db).await;
    let of = |asked: &[(&'static str, &str)]| -> Vec<(&'static str, String)> {
        asked
            .iter()
            .map(|(name, value)| (*name, (*value).to_owned()))
            .collect()
    };
    let mut kinds: BTreeMap<u16, u64> = BTreeMap::new();
    all.iter()
        .for_each(|one| *kinds.entry(one.event.kind.0).or_default() += 1);
    let counted = ask(&q, &of(&[("by", "kind")]), 1).await.counted.unwrap();
    let counted = serde_json::to_value(&counted).unwrap().to_string();
    for (kind, n) in kinds {
        assert!(counted.contains(&n.to_string()), "{kind}: {n} in {counted}");
    }

    let answer = ask(&q, &of(&[("with", "relays")]), 50).await;
    for row in &answer.events.rows {
        let one = all
            .iter()
            .find(|one| hex::encode(one.event.id.0) == row.event.id);
        let relays: Vec<&str> = one
            .unwrap()
            .relays
            .iter()
            .map(|n| if *n == 1 { "one" } else { "two" })
            .collect();
        let shown = row.relays.as_ref().unwrap();
        assert_eq!(row.found_on, Some(u64::try_from(relays.len()).unwrap()));
        assert_eq!(shown.len(), relays.len());
        assert!(
            relays
                .iter()
                .zip(shown)
                .all(|(name, url)| url.contains(name)),
            "{shown:?}"
        );
    }

    let none = ask(&q, &of(&[("tag", "t=nowhere"), ("kind", "1")]), 10).await;
    let without: Vec<(&str, u64)> = none
        .without
        .iter()
        .map(|one| (one.choice, one.events))
        .collect();
    let notes = all.iter().filter(|one| one.event.kind.0 == 1).count();
    assert_eq!(without, [("tag", u64::try_from(notes).unwrap())]);
}

// Property: an answer on events that this installation does not keep says so, by kind and by age, and never only that there
// is none: a list, one event by its id, a search, and the latest events of a place. A question that they cannot be in says
// nothing of them, and a rule that waits for its yes leaves out nothing. Source of truth: three months before today, by the
// calendar.
#[tokio::test]
async fn an_answer_says_what_is_not_kept() {
    let db = database().await;
    words(&db).await;
    let now = std::time::SystemTime::now();
    let taken = keep::take(db.store(), &Keep::ALL, now).await.unwrap();
    assert!(matches!(taken, Taken::Same), "{taken:?}");
    let file = Keep {
        events: rule::Events::Since(Since::Months(3)),
        kinds: vec![(Selector::Kind(Kind(7)), Stored::Nothing)],
        ..Keep::ALL
    };
    let Taken::Waits(wish, ..) = keep::take(db.store(), &file, now).await.unwrap() else {
        panic!("the rule takes something");
    };
    let q = query(&db).await;
    let not_kept = async |asked: &[(&'static str, &str)]| {
        let asked: Vec<_> = (asked
            .iter()
            .map(|(name, value)| (*name, (*value).to_owned())))
        .collect();
        let found = ask(&q, &asked, 10).await.not_kept;
        (found.kinds, found.before)
    };
    let id = [0xab; 32];
    let input = Input::Event(EventId(id));
    let asked = EventAsked {
        at_ms: None,
        every_relay: false,
        state: None,
        relay: None,
        list: None,
        after: None,
        limit: 10,
    };
    let one = || q.event(&input, &asked, ANSWER);
    assert_eq!(not_kept(&[("kind", "1,7")]).await, (vec![], None));
    let none = one().await.unwrap_err();
    assert!(matches!(none, ReadError::NotFound { .. }), "{none:?}");

    assert!(keep::yes(db.store(), &wish.code, now).await.unwrap());
    let today = Date::from_days(i64::try_from(common::now() / DAY).unwrap());
    let before = Since::Months(3).oldest(today);
    let day = |second: u64| Date::from_days(i64::try_from(second / DAY).unwrap()).to_string();
    let (from, older) = (day(before), day(before - 1));
    for (asked, kinds, is_older) in [
        (vec![], vec![], true),
        (vec![("kind", "1,7")], vec![7], true),
        (vec![("until", older.as_str())], vec![], true),
        (vec![("since", older.as_str())], vec![], true),
        (vec![("since", from.as_str())], vec![], false),
        // A profile and a list of follows have no age.
        (vec![("kind", "0,3")], vec![], false),
        (vec![("kind", "7")], vec![7], false),
    ] {
        let is = (kinds, is_older.then_some(before));
        assert_eq!(not_kept(&asked).await, is, "{asked:?}");
    }
    let none = one().await.unwrap_err();
    assert!(none.to_string().contains(&from), "{none}");
    for text in [hex::encode(id).as_str(), "words that nobody wrote"] {
        let found = q.search(text, ANSWER).await.unwrap();
        assert_eq!(found.not_kept_before, Some(before), "{text}");
    }
    let place = q.tag_value("t", "nobody", ANSWER).await.unwrap();
    let latest = place.latest.unwrap();
    let is = (latest.list.total, latest.not_kept_before);
    assert_eq!(is, (Some(0), Some(before)));
}
