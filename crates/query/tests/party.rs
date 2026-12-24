//! The events of the restricted kinds that a relay serves (docs/spec/api.md#restricted-events), on the engines of
//! compose.yaml: which ones a reader gets by the keys that it has proven, and what the others cost.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::cmp::Reverse;

use bigbrotr_core::PubKey;
use bigbrotr_core::doc::EventBody;
use bigbrotr_query::{Party, Query, RowCount};
use common::fixture::{A2, A3, Ev, insert_events, tag};
use common::{
    A1, ALL, ANSWER, T0, anonymous, bodies, database, filter, merge, query, rebuild, run,
    with_limit,
};

fn key(hex: &str) -> PubKey {
    PubKey(hex::decode(hex).unwrap().try_into().unwrap())
}

/// For each kind of the set and one beside it, an event of each author with each list of `p` tags. One that A1 signed is
/// stored without its content.
fn rows() -> Vec<Ev> {
    let mut rows = Vec::new();
    for kind in [1, 4, 78, 1059, 30078] {
        for pubkey in [A1, A2, A3] {
            for p in [&[][..], &[A1], &[A3, A1], &[A2, A3], &[A2], &[A1, A2]] {
                let n = rows.len();
                let mut tags: Vec<Vec<String>> = p.iter().map(|p| tag(&["p", p])).collect();
                tags.push(tag(&["d", &n.to_string()]));
                if n % 2 == 0 {
                    tags.push(tag(&["t", "x"]));
                }
                rows.push(Ev {
                    id: format!("{:02x}{n:062x}", (n * 37 + 11) % 256),
                    pubkey,
                    kind,
                    created_at: T0 + u64::try_from(n / 4).unwrap(),
                    level: if (kind, pubkey, p) == (4, A1, &[A2][..]) {
                        "lean"
                    } else {
                        "full"
                    },
                    tags,
                });
            }
        }
    }
    rows
}

/// The ids of every page of `json` for `party`, `limit` events and `bytes` a page.
async fn pages(q: &Query, json: &str, party: &Party, limit: u16, bytes: u64) -> Vec<String> {
    let f = filter(&with_limit(json, limit));
    let (mut ids, mut after) = (Vec::new(), None);
    loop {
        let page = q.served(&f, party, after.as_ref(), bytes, ANSWER).await;
        let page = page.unwrap_or_else(|e| panic!("{json}: {e}"));
        assert!(page.events.len() <= usize::from(limit), "{json}");
        for e in page.events {
            let event: EventBody = serde_json::from_str(&e.json).unwrap();
            ids.push(event.id);
        }
        match page.next {
            None => return ids,
            next => after = next,
        }
    }
}

// Property: the pages of a filter, its count and its set of ids hold, of the restricted kinds, exactly the events whose
// author or one of whose `p` tags is a proven key, and every event of the other kinds; one that is stored without its
// content is for nobody. So for no key, one and two, and for a filter by kinds, authors, `#p`, another tag, a time and
// ids, with pages that end at their limit and at their bytes. Source of truth: the rows of this test, filtered here by
// NIP-01 and by the rule of docs/spec/api.md#restricted-events.
#[tokio::test]
async fn one_set_for_a_party() {
    let db = database().await;
    let mut rows = rows();
    run(&db, &insert_events(&rows)).await;
    rebuild(&db, &ALL).await;
    rows.sort_by(|a, b| (Reverse(a.created_at), &a.id).cmp(&(Reverse(b.created_at), &b.id)));

    let has_p = |e: &Ev, of: &[&str]| {
        e.tags
            .iter()
            .any(|t| t[0] == "p" && of.contains(&t[1].as_str()))
    };
    let ids: Vec<&str> = rows.iter().step_by(7).map(|e| e.id.as_str()).collect();
    let named = format!(r#"{{"ids": ["{}"]}}"#, ids.join("\", \""));
    let named_to = format!(r##"{{"ids": ["{}"], "#p": ["{A3}"]}}"##, ids.join("\", \""));
    let named_by = format!(
        r#"{{"ids": ["{}"], "authors": ["{A1}"]}}"#,
        ids.join("\", \"")
    );
    let by = format!(r#"{{"authors": ["{A3}"]}}"#);
    let to = format!(r##"{{"#p": ["{A3}"]}}"##);
    let to_of = format!(r##"{{"kinds": [1059, 30078], "#p": ["{A3}", "{A2}"], "#t": ["x"]}}"##);
    let by_of = format!(r#"{{"kinds": [78, 1], "authors": ["{A1}", "{A3}"]}}"#);
    let (since, until) = (T0 + 5, T0 + 15);
    let time = format!(r#"{{"since": {since}, "until": {until}}}"#);
    let is_x = |e: &Ev| e.tags.iter().any(|t| t[0] == "t");
    type Is<'a> = Box<dyn Fn(&Ev) -> bool + 'a>;
    let cases: [(&str, Is<'_>); 12] = [
        ("{}", Box::new(|_| true)),
        (r#"{"kinds": [1059]}"#, Box::new(|e| e.kind == 1059)),
        (
            r#"{"kinds": [4, 1]}"#,
            Box::new(|e| [1, 4].contains(&e.kind)),
        ),
        (r##"{"#t": ["x"]}"##, Box::new(is_x)),
        (&by, Box::new(|e| e.pubkey == A3)),
        (&to, Box::new(|e| has_p(e, &[A3]))),
        (
            &to_of,
            Box::new(|e| [1059, 30078].contains(&e.kind) && has_p(e, &[A2, A3]) && is_x(e)),
        ),
        (
            &by_of,
            Box::new(|e| [1, 78].contains(&e.kind) && [A1, A3].contains(&e.pubkey)),
        ),
        (&time, Box::new(|e| (since..=until).contains(&e.created_at))),
        (&named, Box::new(|e| ids.contains(&e.id.as_str()))),
        (
            &named_to,
            Box::new(|e| ids.contains(&e.id.as_str()) && has_p(e, &[A3])),
        ),
        (
            &named_by,
            Box::new(|e| ids.contains(&e.id.as_str()) && e.pubkey == A1),
        ),
    ];
    for (keys, q) in [
        (&[][..], anonymous(&db).await),
        (&[A1], query(&db).await),
        (&[A2, A1], anonymous(&db).await),
    ] {
        let party = keys
            .iter()
            .fold(Party::default(), |all, k| all.with(key(k)));
        for (json, is_of) in &cases {
            let is_read = |e: &&Ev| {
                e.level == "full" && (e.kind == 1 || keys.contains(&e.pubkey) || has_p(e, keys))
            };
            let want = rows.iter().filter(is_read).filter(|e| is_of(e));
            let want: Vec<String> = want.map(|e| e.id.clone()).collect();
            let case = format!("{keys:?} {json}");
            assert_eq!(pages(&q, json, &party, 23, 1 << 20).await, want, "{case}");
            assert_eq!(pages(&q, json, &party, 90, 8_000).await, want, "{case}");
            let mut set = q
                .served_ids(&filter(json), &party, 1_000, ANSWER)
                .await
                .unwrap();
            set.sort_by_key(|(at, id)| (Reverse(*at), id.0));
            let set: Vec<String> = set.iter().map(|(_, id)| hex::encode(id.0)).collect();
            assert_eq!(set, want, "{case}");
            let n = q.served_count(&filter(json), &party, ANSWER).await.unwrap();
            assert_eq!(n, u64::try_from(want.len()).unwrap(), "{case}");
        }
    }
}

// Property: the restricted events of others cost a reader no read: 40,000 more of them beside 20,000, newer than
// every other event, move the rows of a page, of a count with a set, and of a read by id by some small granules alone,
// for a reader with no key and for one with a key that is a party of a few. An id of theirs costs what an unknown one
// does. Each table is one part a month, since a read takes a granule of every part. Source of truth: the rows that
// ClickHouse says it read, before and after.
#[tokio::test]
async fn hidden_events_cost_no_body() {
    let db = database().await;
    let author = "SHA256(toString(number % 50))";
    let at = format!("{T0} + number");
    bodies(&db, "open", 3_000, ["1", author, &at, "[]"]).await;
    let mine = format!("[['p', '{A1}']]");
    bodies(&db, "mine", 20, ["1059", author, &at, &mine]).await;
    let late = format!("{T0} + 100000 + number");
    let others = format!("[['p', '{A3}'], ['p', hex(SHA256(toString(number)))]]");
    let hide = async |batch: &str, each: u64| {
        for kind in ["4", "78", "1059", "30078"] {
            let salt = format!("{batch}{kind}");
            bodies(&db, &salt, each, [kind, author, &late, &others]).await;
        }
        rebuild(&db, &ALL).await;
        merge(&db, &["events", "by_time", "by_author", "tags", "id_index"]).await;
    };
    hide("few", 5_000).await;
    let q = query(&db).await;
    let unknown = "ab".repeat(32);
    let costs = async |id: &str| {
        let mut costs = Vec::new();
        let one = format!(r#"{{"ids": ["{id}"]}}"#);
        for party in [Party::default(), Party::default().with(key(A1))] {
            for json in ["{}", r#"{"kinds": [1, 1059]}"#, one.as_str()] {
                let rows = RowCount::new(u64::MAX);
                let f = filter(&with_limit(json, 100));
                rows.over(async {
                    q.served(&f, &party, None, 1 << 20, ANSWER).await.unwrap();
                })
                .await;
                costs.push((format!("page {json} {}", party.len()), rows.rows()));
                let rows = RowCount::new(u64::MAX);
                rows.over(async {
                    q.served_count(&filter(json), &party, ANSWER).await.unwrap();
                    q.served_ids(&filter(json), &party, 10_000, ANSWER)
                        .await
                        .unwrap();
                })
                .await;
                costs.push((format!("set {json} {}", party.len()), rows.rows()));
            }
        }
        costs
    };
    let before = Box::pin(costs(&unknown)).await;
    hide("more", 10_000).await;
    let hidden = common::direct(&db, &format!("kind = 1059 AND created_at = {T0} + 100007")).await;
    let after = Box::pin(costs(&hidden[0])).await;
    assert_eq!(Box::pin(costs(&unknown)).await[2], after[2]);
    for ((what, before), (_, after)) in before.iter().zip(&after) {
        assert!(
            *after <= before + 2_000,
            "{what}: {before} rows, then {after}"
        );
    }
}
