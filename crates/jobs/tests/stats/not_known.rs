//! What this installation cannot know is never 0 (docs/spec/statistics.md#not-known), over the answers of every question.

use std::collections::BTreeSet;

use bigbrotr_core::nip19::Input;
use bigbrotr_core::policy::Selector;
use bigbrotr_core::questions::QUESTIONS;
use bigbrotr_core::{EventId, Kind, KindPolicy, Level, PubKey};
use bigbrotr_query::stats::{self, Paging};
use bigbrotr_query::{Collect, Filter, Query, ReadError, Relays, question};
use bigbrotr_store::coordination::Coordination;
use serde::Serialize;
use serde_json::{Value, json};

use crate::query::ANSWER;
use crate::rebuild::{months, rig};
use crate::rig::{A, D, DAY, Ev, Rig, T, hex32};

const WHOLE: Paging<'_> = Paging {
    limit: 500,
    after: None,
};

/// The event that the reactions cite, of the author that they name.
fn target() -> (String, String) {
    (hex32(0x71, 1), hex32(0xa1, 1))
}

/// An installation that stores kind 7 at `level` and no other kind, with 40 reactions of 20 authors on the insert day `D`
/// and one on the next day, as collect stores them, all of the month before: its tables are due.
async fn reactions(level: Level) -> Rig {
    let rig = rig().await;
    let at = 1_000 * (T - DAY);
    rig.ch(&format!(
        "INSERT INTO config_log (at, provenance, levels, since) \
         VALUES (fromUnixTimestamp64Milli({at}), 'all', '{{\"default\":\"skip\",\"7\":\"{}\"}}', 0)",
        level.as_str()
    ))
    .await;
    let (event, author) = target();
    let reaction = |ins: i32, n: u64| {
        let day = u64::try_from(ins - D).unwrap();
        // the days of the authors name a key by its first 8 bytes
        let by = hex32(0xb0 + u8::try_from(n % 20).unwrap(), 1);
        let of = Ev::new(
            7,
            &by,
            T + day * DAY + n - 20 * DAY,
            &hex32(0x07, 1_000 * day + n),
            ins,
        );
        match level {
            Level::Meta => of.level("meta"),
            _ => of.tag(&["e", &event]).tag(&["p", &author]).text("+"),
        }
        .seen(2, "live", T + day * DAY + n + 5, ins)
    };
    let first: Vec<Ev> = (0..40).map(|n| reaction(D, n)).collect();
    rig.write(&first).await;
    rig.write(&[reaction(D + 1, 1)]).await;
    rig.locate().await;
    rig.run(D + 1).await;
    months(&rig).await;
    rig
}

async fn query(rig: &Rig, level: Level) -> Query {
    let reader = rig.db.reader().await;
    let kinds = KindPolicy::new(&[(Selector::Kind(Kind(7)), level)], Level::Skip).unwrap();
    let store = rig.db.store_as(&reader).await;
    let coordination = Coordination::connect(&rig.db.postgres_url()).await.unwrap();
    let collect = Collect {
        runs: true,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: Relays::Discovered,
    };
    let source = bigbrotr_core::doc::Source {
        name: None,
        npub: None,
    };
    Query::new(store, coordination, collect, kinds, source)
        .await
        .unwrap()
}

fn json_of<E: std::fmt::Debug>(doc: Result<impl Serialize, E>) -> Value {
    serde_json::to_value(doc.unwrap()).unwrap()
}

/// As `json_of`; null for a question that has no document because no run has written its tables yet.
fn answer_of(doc: Result<impl Serialize, ReadError>) -> Value {
    match doc {
        Err(ReadError::NoStatistics(_)) => Value::Null,
        doc => json_of(doc),
    }
}

/// The answer of each question of `/v1/stats`, by its word, with no filter; and of the reactions alone where it takes
/// one.
async fn questions(q: &Query) -> Vec<(&'static str, Value)> {
    use bigbrotr_core::doc::Reference;
    let relay = stats::RelayAsk {
        url: bigbrotr_core::url::canonical(A).unwrap(),
        range: Default::default(),
        as_of: None,
    };
    let reactions = stats::CitedAsk {
        reference: Reference::Reaction,
        ..Default::default()
    };
    macro_rules! ask {
        ($($word:literal $question:ident),* $(,)?) => {
            vec![$(($word, answer_of(stats::$question(q, &Default::default(), WHOLE, ANSWER).await))),*]
        };
    }
    let mut all = ask![
        "events" events, "replication" replication, "authors" authors, "author-volume" author_volume, "cited" cited,
        "delay" delay, "deletions" deletions, "overlap" overlap,
        "spot-checks" spot_checks, "deletion-compliance" deletion_compliance, "no-holder-left" no_holder_left,
        "selective-absence" selective_absence, "relay-reach" relay_reach, "summary" summary, "zaps" zaps,
        "relay-census" relay_census, "one-group" one_group,
    ];
    all.push((
        "cited",
        json_of(stats::cited(q, &reactions, WHOLE, ANSWER).await),
    ));
    all.push(("relay", json_of(stats::relay(q, &relay, ANSWER).await)));
    for of in QUESTIONS {
        let asked = question::read(of, &[]).unwrap();
        all.push((of.name, json_of(question::ask(q, of, &asked, ANSWER).await)));
    }
    all
}

/// The path and the value of each field of `doc` that counts reactions.
fn counts(doc: &Value, path: &str, found: &mut Vec<(String, Value)>) {
    match doc {
        Value::Object(fields) => {
            for (name, value) in fields.iter().filter(|(name, _)| *name != "missing") {
                let path = format!("{path}/{name}");
                if name.starts_with("reactions") {
                    found.push((path, value.clone()));
                } else {
                    counts(value, &path, found);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| counts(item, path, found)),
        _ => {}
    }
}

// not_known::no_zero_with_kind_7_at_meta. Property: an installation with `default = "skip"` and kind 7 at `meta` gives no
// number for what needs the tags of the reactions: no answer of `stats`, `author` and `event` has a 0 or another
// number there, and each says why; what needs no tag, the number of the reactions and of their authors, stays exact; a
// question that needs another kind says that it is not collected. The same installation with kind 7 at `full` has the
// numbers in the same places, so the places are looked at. Source of truth: the 41 events written here, and
// docs/spec/statistics.md#not-known. The followers of `rank`: `rank::followers_that_are_not_known`.
#[tokio::test]
async fn no_zero_with_kind_7_at_meta() {
    for level in [Level::Full, Level::Meta] {
        let rig = reactions(level).await;
        let q = query(&rig, level).await;
        let is_known = level == Level::Full;
        let asked = questions(&q).await;

        let index = json_of(stats::index(&q, ANSWER).await);
        let none = asked.iter().filter(|(_, doc)| doc.is_null());
        let none: Vec<&str> = none.map(|(word, _)| *word).collect();
        assert!(none.is_empty(), "no document of {none:?}");
        let words: BTreeSet<&str> = asked.iter().map(|(word, _)| *word).collect();
        for item in index["items"].as_array().unwrap() {
            let word = item["question"].as_str().unwrap();
            assert!(words.contains(word), "{word} is asked nowhere here");
        }
        let of = |word: &str| asked.iter().find(|(of, _)| *of == word).unwrap().1.clone();
        let events = of("events");
        let days = events["items"].as_array().unwrap();
        let sum: u64 = days.iter().map(|day| day["events"].as_u64().unwrap()).sum();
        assert_eq!(sum, 41, "{events}");
        let authors = of("authors");
        let of_a_day = authors["items"].as_array().unwrap().iter();
        let of_a_day: BTreeSet<u64> = of_a_day.filter_map(|day| day["authors"].as_u64()).collect();
        assert_eq!(of_a_day, BTreeSet::from([1, 20]), "{authors}");
        for word in ["cited", "deletion-compliance"] {
            let reason = match (word, is_known) {
                ("cited", true) => continue,
                ("cited", false) => "not_measured",
                _ => "not_collected",
            };
            let doc = of(word);
            assert_eq!(
                (&doc["items"], &doc["missing"]["items"]),
                (&Value::Null, &json!(reason))
            );
            assert_eq!(index["missing"][word], json!(reason), "{word}");
        }
        assert_eq!(
            of("deletions")["missing"]["targets"],
            json!("not_collected")
        );

        let mut docs = asked.clone();
        let (event, author) = target();
        let bytes = |hex: &str| hex::decode(hex).unwrap().try_into().unwrap();
        for key in [&author, &hex32(0xb0, 1)] {
            // the author of the target has no event here
            let doc = q.author(&PubKey(bytes(key)), ANSWER).await;
            docs.extend(
                doc.ok()
                    .map(|doc| ("author", serde_json::to_value(doc).unwrap())),
            );
        }
        if !is_known {
            let of_author = format!(r##"{{"kinds": [7], "#p": ["{author}"]}}"##);
            let of_author = Filter::parse(of_author.as_bytes(), 0).unwrap();
            let count = json_of(q.count(&of_author, None, ANSWER).await);
            assert_eq!(
                (&count["count"], &count["missing"]["count"]),
                (&Value::Null, &json!("not_measured"))
            );
        }
        let reaction = Input::Event(EventId(bytes(&hex32(0x07, 1))));
        let found = q.event_found(&reaction, None, ANSWER).await.unwrap();
        docs.push(("event", json_of(q.event_marked(&found).await)));

        let mut places = BTreeSet::new();
        for (word, doc) in &docs {
            let mut found = Vec::new();
            counts(doc, word, &mut found);
            for (path, value) in found {
                assert_eq!(value.is_null(), !is_known, "{path}: {value} at {level:?}");
                if !is_known {
                    let field = path.rsplit('/').next().unwrap();
                    let missing = doc["missing"].as_object().unwrap();
                    let word = missing.iter().find(|(path, _)| path.ends_with(field));
                    assert_eq!(word.unwrap().1, &json!("not_measured"), "{path}: {doc}");
                }
                places.insert(path);
            }
        }
        assert!(
            places.contains("author/counts/reactions_recd"),
            "{places:?}"
        );
        if is_known {
            assert!(places.contains("cited/items/reactions"), "{places:?}");
            assert_eq!(of("cited")["items"][0]["id"], json!(event));
            assert_eq!(of("cited")["items"][0]["reactions"], json!(1));
        }
    }
}
