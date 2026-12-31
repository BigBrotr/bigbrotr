//! The events of the restricted kinds that a relay serves (docs/spec/api.md#restricted-events), on the engines of
//! compose.yaml: which ones a reader gets by the keys that it has proven, and what the others cost.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::cmp::Reverse;
use std::time::SystemTime;

use bigbrotr_core::doc::{CountBasis, EventBody, GroupBy, PresenceWord};
use bigbrotr_core::nip19::{Input, ShortId, short};
use bigbrotr_core::{EventId, PubKey};
use bigbrotr_query::{
    Budget, EventRelayFilter, Filter, NOT_SHOWN, Newest, Party, Query, ReadError, RowCount,
    ServedCount,
};
use bigbrotr_store::pg::rows::seen;
use bigbrotr_store::writer::Lane;
use common::fixture::{A2, A3, Ev, insert_events, tag};
use common::whole::Whole as _;
use common::{
    A1, ALL, ANSWER, INS, T0, anonymous, arrive, bodies, budget, database, done, exact, filter,
    merge, query, rebuild, run, with_limit,
};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};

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
    let readers = [
        (&[][..], anonymous(&db).await),
        (&[A1], query(&db).await),
        (&[A2, A1], anonymous(&db).await),
    ];
    let (readers, cases, rows) = (&readers, &cases, &rows);
    let each = readers
        .iter()
        .flat_map(|reader| cases.iter().map(move |case| (reader, case)));
    // a few side by side: the time of this test is that of its reads
    let checks = each.map(|((keys, q), (json, is_of))| {
        Box::pin(async move {
            let party = keys
                .iter()
                .fold(Party::default(), |all, k| all.with(key(k)));
            let is_read = |e: &&Ev| {
                e.level == "full" && (e.kind == 1 || keys.contains(&e.pubkey) || has_p(e, keys))
            };
            let want = rows.iter().filter(is_read).filter(|e| is_of(e));
            let want: Vec<String> = want.map(|e| e.id.clone()).collect();
            let case = format!("{keys:?} {json}");
            assert_eq!(pages(q, json, &party, 23, 1 << 20).await, want, "{case}");
            assert_eq!(pages(q, json, &party, 90, 8_000).await, want, "{case}");
            let mut set = q
                .served_ids(&filter(json), &party, 1_000, ANSWER)
                .await
                .unwrap();
            set.sort_by_key(|(at, id)| (Reverse(*at), id.0));
            let set: Vec<String> = set.iter().map(|(_, id)| hex::encode(id.0)).collect();
            assert_eq!(set, want, "{case}");
            let n = q.served_count(&filter(json), &party, ANSWER).await.unwrap();
            assert_eq!(n, exact(want.len()), "{case}");
        })
    });
    stream::iter(checks)
        .buffer_unordered(4)
        .collect::<()>()
        .await;
}

// Property: what a request without a token reads for a receiver, an author or both, in a list, a slice of time, a count
// and the document of the author, the plan that the answer names, and the estimate and the words of a refusal for its
// size are the same when the person has no restricted event and when it has 20,000, in every read that aims at it. So
// neither the quota nor an answer tells the two apart. Events of any kind move the ends of the granules, for everybody:
// so the measure is what the 20,000 add for their person over what they add for another one, with as many public events
// and none of these. Source of truth:
// docs/spec/api.md#restricted-cost and #without-a-token, the rows that ClickHouse says it read, and the same requests on
// the same record before and after.
#[tokio::test]
async fn a_visitor_pays_the_same_for_everybody() {
    // each restricted kind and each kind that the document of an author reads, more of them than one granule
    let others = [
        ("1", 12_000),
        ("1059", 12_000),
        ("4", 12_000),
        ("78", 3_000),
        ("30078", 3_000),
        ("0", 3_000),
        ("3", 3_000),
        ("10002", 3_000),
    ];
    Box::pin(pays_the_same(&others)).await;
}

// Property: as above, in a record where the person is the only one with an event of a restricted kind: all that lies
// beside its public rows is its own.
#[tokio::test]
async fn a_visitor_pays_the_same_for_the_only_one() {
    let others = [("1", 12_000), ("0", 3_000), ("3", 3_000), ("10002", 3_000)];
    Box::pin(pays_the_same(&others)).await;
}

/// The rows of the estimate of a refusal, and the refusal without them. `is_of_events`: without what fits either. A budget
/// of less than a granule has room for a short one alone, and which granule is short moves with the rows of everybody.
fn estimate_of(mut refused: Value, is_of_events: bool) -> (u64, Value) {
    let rows = refused["estimate"]["rows"].as_u64().unwrap();
    let detail = refused["detail"].as_str().unwrap();
    let detail = detail.replace(&format!(" {rows} rows"), " n rows");
    refused["detail"] = json!(detail);
    refused["estimate"]["rows"] = json!("n");
    if is_of_events {
        refused["fits"] = json!("by the granules");
    }
    (rows, refused)
}

/// The two tests above, beside `others`: so many events of each kind, by 500 other people.
async fn pays_the_same(others: &[(&str, u64)]) {
    const B1: &str = "2222222222222222222222222222222222222222222222222222222222222222";
    const B2: &str = "3333333333333333333333333333333333333333333333333333333333333333";
    let db = database().await;
    let at = |step: u64| format!("{T0} + number * {step}");
    let person = |n: &str| format!("SHA256(toString({n} % 500))");
    let to = |n: &str| format!("[['p', lower(hex({}))]]", person(n));
    for &(kind, n) in others {
        let rows = [kind, &person("number"), &at(3), &to("number * 7")];
        bodies(&db, &format!("other{kind}"), n, rows).await;
    }
    let hex = |key: &str| format!("unhex('{key}')");
    let mine = format!("[['p', '{A2}']]");
    // the person, and another one who never has a restricted event
    for (by, to) in [(A1, A2), (B1, B2)] {
        let tags = format!("[['p', '{to}']]");
        bodies(&db, by, 150, ["1", &hex(by), &at(200), &tags]).await;
        for kind in ["0", "3", "10002"] {
            let salt = format!("{kind}{by}");
            bodies(&db, &salt, 1, [kind, &hex(by), &at(1), "[]"]).await;
        }
    }
    let relays = "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) \
                  SELECT number, concat('wss://r', toString(number), '.example'), 'clearnet', number, now64(3), 'seed' \
                  FROM numbers(1, 300)";
    run(&db, relays).await;
    let summed = async || {
        for sql in [
            "TRUNCATE TABLE author_kind",
            "TRUNCATE TABLE author_relay",
            "INSERT INTO author_kind SELECT pubkey, kind, count(), min(created_at), max(created_at), min(ins) \
             FROM events GROUP BY pubkey, kind",
            // each event on a relay and a day of its own, the worst for the rows of its author
            "INSERT INTO author_relay SELECT substring(pubkey, 1, 8), n % 300, intDiv(n, 300), kind IN (4, 78, 1059, 30078), 1 \
             FROM (SELECT pubkey, kind, \
                          row_number() OVER (PARTITION BY pubkey, kind IN (4, 78, 1059, 30078) ORDER BY id) AS n \
                   FROM events)",
        ] {
            run(&db, sql).await;
        }
        rebuild(&db, &ALL).await;
        let tables = ["events", "by_time", "by_author", "tags", "id_index"];
        merge(&db, &tables).await;
        merge(&db, &["author_kind", "author_relay"]).await;
    };
    // every table of the document of an author, or it leaves out the relays and the marks; closed before these events came
    for table in [
        "author_counts",
        "author_kind",
        "author_relay",
        "current",
        "deletion",
        "list_span",
        "relay_declared",
        "write_relay_span",
    ] {
        done(&db, table, INS - 2, "ok").await;
    }
    // a relay list of before, or the document does not know which relays were declared
    let list = |by: &str| {
        format!(
            "(unhex('{by}'), '', '', {T0} - 1, toFixedString('', 32), 18446744073709551615, 1, {INS} - 2)"
        )
    };
    let lists =
        "INSERT INTO write_relay_span (pubkey, url, marker, t_from, list, t_to, tags_known, ins)";
    run(&db, &format!("{lists} VALUES {}, {}", list(A1), list(B1))).await;
    let q = anonymous(&db).await;
    let later = T0 + 10_000;
    let aims = [
        format!(r##"{{"#p": ["{A2}"]}}"##),
        format!(r#"{{"authors": ["{A1}"]}}"#),
        format!(r##"{{"authors": ["{A1}"], "#p": ["{A2}"]}}"##),
        format!(r##"{{"#p": ["{A2}"], "since": {T0}, "until": {later}}}"##),
        format!(r#"{{"authors": ["{A1}"], "since": {T0}, "until": {later}}}"#),
        format!(r##"{{"#p": ["{A2}"], "kinds": [1, 4]}}"##),
        format!(r#"{{"authors": ["{A1}"], "kinds": [1]}}"#),
        format!(r#"{{"authors": ["{A1}"], "kinds": [1, 4]}}"#),
    ];
    let asked = async || {
        // each with whether it reads `events`, its rows and its answer
        let mut said: Vec<(String, bool, u64, Value)> = Vec::new();
        for json in &aims {
            let f = filter(&with_limit(json, 100));
            // less than a granule
            let small = budget(250);
            for by in [None, Some(GroupBy::Kind)] {
                let rows = RowCount::new(u64::MAX);
                let doc = Box::pin(rows.over(q.count(&f, by, ANSWER))).await.unwrap();
                let doc = serde_json::to_value(doc).unwrap();
                let is_by_key = doc["plan"] == "events_key";
                let kept = json!([doc["count"], doc["plan"], doc["items"]]);
                said.push((format!("count {by:?} {json}"), is_by_key, rows.rows(), kept));
                let refused = q.count(&f, by, small).await.unwrap_err();
                let refused = serde_json::to_value(refused.problem()).unwrap();
                assert_eq!(refused["type"], "/docs/problems#query-too-broad", "{json}");
                if let Some(since) = refused["fits"]["since"].as_u64() {
                    let since = Some(since);
                    let later = q.count(&Filter { since, ..f.clone() }, by, small).await;
                    let later = later.unwrap().count;
                    assert!(later > Some(0), "{by:?} {json} since {since:?}");
                }
                let (rows, refused) = estimate_of(refused, is_by_key);
                said.push((format!("refused {by:?} {json}"), is_by_key, rows, refused));
            }
            let rows = RowCount::new(u64::MAX);
            let page = rows
                .over(q.events(&f, Newest::OfAnyDate, None, ANSWER))
                .await
                .unwrap();
            let kept = json!([common::ids_of(&page), page.page.plan]);
            let is_by_key = page.page.plan == "events_key";
            said.push((format!("list {json}"), true, rows.rows(), kept));
            // where a small budget ends in `events` moves with the granules too
            if is_by_key {
                continue;
            }
            // it ends the page early, or refuses it
            let (rows, short) = match q.events(&f, Newest::OfAnyDate, None, small).await {
                Ok(page) => (
                    0,
                    json!([
                        common::ids_of(&page),
                        page.page.plan,
                        page.read_to,
                        page.page.next
                    ]),
                ),
                Err(e) => estimate_of(serde_json::to_value(e.problem()).unwrap(), false),
            };
            said.push((format!("short list {json}"), false, rows, short));
        }
        said
    };
    let document = async |by: &str| {
        let rows = RowCount::new(u64::MAX);
        let doc = Box::pin(rows.over(q.author(&key(by), ANSWER))).await;
        let doc = serde_json::to_value(doc.unwrap()).unwrap();
        // every read of the document ran
        assert_eq!(doc["missing"], json!({}), "{by}");
        assert_eq!(doc["found_on"].as_array().map(Vec::len), Some(153), "{by}");
        (rows.rows(), doc)
    };
    // twice, as after it: the granules of a part follow the inserts and the merges that made it
    summed().await;
    summed().await;
    let none = Box::pin(asked()).await;
    let (first, was) = document(A1).await;
    let (first_of_other, _) = document(B1).await;
    for (salt, kind) in [("x", "1059"), ("y", "4"), ("z", "78"), ("w", "30078")] {
        bodies(&db, salt, 5_000, [kind, &hex(A1), &at(5), &mine]).await;
    }
    summed().await;
    let many = Box::pin(asked()).await;
    let (last, is) = document(A1).await;
    let (last_of_other, _) = document(B1).await;
    // a count reads a locator alone, or `events` (`events_key`); a page and the document of an author read rows of `events`
    // by their whole key, whose granule ends where the rows of other keys do: a page twice, first the keys
    const GRANULES: u64 = 2 * 2 * 256;
    let said = [was, is].map(|mut doc| {
        doc.as_object_mut().unwrap().remove("as_of_ms");
        doc
    });
    assert_eq!(said[0], said[1]);
    // the document has some reads of a few granules in each part, so its sum moves for everybody
    let [more, more_of_other] = [(first, last), (first_of_other, last_of_other)]
        .map(|(was, is)| is.cast_signed() - was.cast_signed());
    assert!(
        more.abs_diff(more_of_other) <= GRANULES,
        "author: {first} rows, then {last}; of another one {first_of_other}, then {last_of_other}"
    );
    for ((what, is_of_events, before, was), (_, _, after, is)) in none.iter().zip(&many) {
        assert_eq!(was, is, "{what}");
        let most = if *is_of_events { GRANULES } else { 0 };
        assert!(
            before.abs_diff(*after) <= most,
            "{what}: {before} rows, then {after}"
        );
    }
    // the operator reads them, so they are there
    let whole = query(&db).await;
    let all = whole.count(&filter(&aims[0]), None, ANSWER).await.unwrap();
    assert_eq!(all.count, Some(20_150));
}

// Property: a count with no condition is the number that the writers keep, which `status` shows: what collect wrote and
// what every reading of every import brought, also where the budget lets no row be read for it. A reader who does not get
// the restricted kinds gets it without their events, and a `COUNT` of a relay adds those of which the client is a party
// and says that it is about. An empty list is refused as before, never a count of everything; a group, a field, a record
// that nobody has counted and one that a prune took events from are counted as any filter, so no removed event is in a
// number. Source of truth: the numbers written here into the tables of the writers, 9 more than the events of the
// record, and the 90 events of `rows`, of which each of the 18 of kind 1 is open.
#[tokio::test]
async fn a_count_of_all_is_the_number_of_status() {
    let db = database().await;
    run(&db, &insert_events(&rows())).await;
    rebuild(&db, &ALL).await;
    let (q, visitor) = (query(&db).await, anonymous(&db).await);
    let (nobody, a1) = (Party::default(), Party::default().with(key(A1)));
    let is_of_a1 = |e: &&Ev| {
        let is_named = e.tags.iter().any(|tag| tag[0] == "p" && tag[1] == A1);
        e.kind != 1 && e.level == "full" && (e.pubkey == A1 || is_named)
    };
    let of_a1 = rows().iter().filter(is_of_a1).count();
    let all = filter("{}");
    let count = async |q: &Query, json: &str, budget: Budget| {
        let doc = q.count(&filter(json), None, budget).await.unwrap();
        (doc.count.unwrap(), doc.basis)
    };
    let check_as_any_filter = async |state: &str| {
        for (q, want) in [(&q, 90), (&visitor, 18)] {
            let (n, basis) = count(q, "{}", ANSWER).await;
            assert_eq!(n, want, "{state}");
            assert_ne!(basis, CountBasis::Stored, "{state}");
        }
        for (party, want) in [(&nobody, 18), (&a1, 18 + of_a1)] {
            let n = q.served_count(&all, party, ANSWER).await.unwrap();
            assert_eq!(n, exact(want), "{state}");
        }
    };
    check_as_any_filter("nobody has counted").await;

    let pg = db.postgres();
    for (lane, events) in [(Lane::Live, 40), (Lane::Bulk, 30)] {
        let added = seen::Added {
            events,
            relays: vec![1],
            ins: u16::try_from(INS).unwrap(),
            at: SystemTime::now(),
        };
        seen::add(pg, lane, &added).await.unwrap();
    }
    // one import that was read twice, and one that runs
    let imports = r#"INSERT INTO job (name, state, checkpoint) VALUES
        ('import:1', 'done', '{"started_ms": 1, "events": {"new": 2}, "new_before": 16}'),
        ('import:2', 'running', '{"started_ms": 2, "events": {"new": 11}, "new_before": 0}')"#;
    pg.batch_execute(imports).await.unwrap();
    const STORED: u64 = 40 + 30 + 2 + 16 + 11;
    for prune in [
        "",
        "'provenance', ['sightings', 'transitions']",
        "'level', ['events']",
        // of an author who had no event
        "'author', []",
    ] {
        if !prune.is_empty() {
            let row = format!(
                "INSERT INTO prune_log (id, what, tables, state) VALUES (1, {prune}, 'done')"
            );
            run(&db, &row).await;
        }
        for json in ["{}", r#"{"limit": 5}"#] {
            let got = count(&q, json, budget(1)).await;
            assert_eq!(got, (STORED, CountBasis::Stored), "{prune} {json}");
            let got = count(&visitor, json, ANSWER).await;
            assert_eq!(got, (STORED - 72, CountBasis::Stored), "{prune} {json}");
        }
        for (q, party, of_party) in [(&q, &nobody, 0), (&visitor, &nobody, 0), (&q, &a1, of_a1)] {
            let want = ServedCount {
                count: STORED - 72 + u64::try_from(of_party).unwrap(),
                is_about: true,
            };
            let n = q.served_count(&all, party, ANSWER).await.unwrap();
            assert_eq!(n, want, "{prune}");
        }
    }
    let kinds = q.count(&all, Some(GroupBy::Kind), ANSWER).await.unwrap();
    assert_eq!(kinds.count, Some(90));
    assert_eq!(count(&q, r#"{"since": 0}"#, ANSWER).await.0, 90);
    let empty = Filter::parse(br#"{"kinds": []}"#, 0).unwrap_err();
    assert_eq!(empty.problem().status, 400);

    run(
        &db,
        "INSERT INTO prune_log (id, what, tables, state) VALUES (2, 'kind', ['events'], 'done')",
    )
    .await;
    check_as_any_filter("a prune removed events").await;
}

/// The epochs of the arrivals: four, one second after the other. 2026-12-01T04:40:00Z.
const E0: u64 = 1_796_100_000_000;

/// The reads that take ids: the first five and `arrived one` of the last of them alone, `arrived then` too, in the epoch
/// of its arrival, and the last three of a relay.
const READS: [&str; 13] = [
    "event",
    "relays",
    "short",
    "resolve",
    "one",
    "list",
    "count",
    "arrived",
    "arrived one",
    "arrived then",
    "served",
    "set",
    "served count",
];
/// Those of which the test looks for the edge of the budget, which takes some reads.
const EDGES: [&str; 6] = [
    "list",
    "count",
    "arrived",
    "arrived one",
    "arrived then",
    "served count",
];

/// The position of a cursor, JSON in base64url, without the hash of its filter.
fn position(cursor: &str) -> Value {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let (mut held, mut n, mut wire) = (0_usize, 0, Vec::new());
    for c in cursor.bytes() {
        held = (held << 6) | CHARS.iter().position(|of| *of == c).unwrap();
        n += 6;
        if n >= 8 {
            n -= 8;
            wire.push(u8::try_from(held >> n).unwrap());
            held &= (1 << n) - 1;
        }
    }
    let wire: Value = serde_json::from_slice(&wire).unwrap();
    wire["k"].clone()
}

/// What `read` says of `ids` inside `budget`, with its `n`th id as `ID`: whether it is answered, the words of the answer
/// or of the refusal, and the rows that it took.
async fn of_ids(
    q: &Query,
    read: &str,
    party: &Party,
    ids: &[String],
    budget: Budget,
) -> (bool, String, u64) {
    let last = ids.last().unwrap();
    let id = EventId(key(last).0);
    let ids = if ["one", "arrived one", "arrived then"].contains(&read) {
        &ids[ids.len() - 1..]
    } else {
        ids
    };
    let mut f = json!({ "ids": ids });
    if read.starts_with("arrived") {
        f["sort"] = json!("arrived_ms");
    }
    if read == "arrived then" {
        let at = json!(format!("2026-12-01T04:40:0{}Z", id.0[0] % 4));
        (f["arrived_since"], f["arrived_until"]) = (at.clone(), at);
    }
    let f = filter(&f.to_string());
    let rows = RowCount::new(u64::MAX);
    let doc = async {
        let doc = match read {
            "event" => serde_json::to_value(q.event(&Input::Event(id), None, budget).await?),
            "relays" => {
                let every = EventRelayFilter::Words(vec![PresenceWord::Served]);
                serde_json::to_value(q.relays_of(&id, None, &every, 10, None, budget).await?)
            }
            "short" => {
                let short = ShortId::read(&short(last)).unwrap();
                serde_json::to_value(hex::encode(q.event_of(&short, budget).await?.0))
            }
            "resolve" => serde_json::to_value(format!("{:?}", q.resolve(last, budget).await?)),
            "one" | "list" | "arrived" | "arrived one" | "arrived then" => {
                serde_json::to_value(q.events(&f, Newest::OfAnyDate, None, budget).await?)
            }
            "count" => serde_json::to_value(q.count(&f, None, budget).await?),
            "served" => {
                let page = q.served(&f, party, None, 1 << 20, budget).await?;
                serde_json::to_value(page.events.iter().map(|e| &e.json).collect::<Vec<_>>())
            }
            "set" => {
                let set = q.served_ids(&f, party, 1_000, budget).await?;
                serde_json::to_value(set.iter().map(|(at, id)| (at, id.0)).collect::<Vec<_>>())
            }
            _ => serde_json::to_value(q.served_count(&f, party, budget).await?.count),
        };
        Ok::<Value, ReadError>(doc.unwrap())
    };
    let doc = Box::pin(rows.over(doc)).await;
    let is_answered = doc.is_ok();
    let mut doc = doc.unwrap_or_else(|e| serde_json::to_value(e.problem()).unwrap());
    // the two clocks of an answer
    if let Some(doc) = doc.as_object_mut() {
        doc.remove("as_of_ms");
        doc.remove("cost");
        if let Some(next) = doc.get_mut("next").filter(|next| next.is_string()) {
            *next = position(next.as_str().unwrap());
        }
    }
    (
        is_answered,
        doc.to_string().replace(last, "ID"),
        rows.rows(),
    )
}

// Property: to a reader that is no party of it, the id of a restricted event is an id that nothing has: each read that
// takes an id or a list of ids, the walk by arrival too, gives both the same words and takes the same rows, also for an
// id that would start a block of an index with every id, or every hidden one, in one order; and so where the budget
// ends. The smallest budget that answers the list with the unknown id answers the one with the hidden id, and one row
// less refuses both with the same estimate. So for a visitor, for one of the archive relay that has proven a key of its
// own, and for the operator's user there. A cursor written by hand is the known exception
// (docs/spec/api.md#arrival-cost). Source of truth: docs/spec/api.md#restricted-cost, the rows of this test in the
// order of the index, the rows that ClickHouse says it read, and the two answers beside each other.
#[tokio::test]
async fn an_id_tells_no_cost() {
    let db = database().await;
    let author = "SHA256(toString(number % 50))";
    let at = format!("{T0} + number");
    let others = format!("[['p', '{A3}']]");
    bodies(&db, "open", 6_000, ["1", author, &at, "[]"]).await;
    for kind in ["4", "78", "1059", "30078"] {
        bodies(&db, kind, 1_000, [kind, author, &at, &others]).await;
    }
    rebuild(&db, &ALL).await;
    let epoch = |id: &str| format!("{E0} + reinterpretAsUInt8(substring({id}, 1, 1)) % 4 * 1000");
    arrive(&db, &epoch("id"), "1").await;
    let tables = [
        "events",
        "by_time",
        "by_author",
        "tags",
        "id_index",
        "by_arrival",
    ];
    merge(&db, &tables).await;
    // the engine remembers the granules with no match, so the same read a second time counts fewer rows
    let reader = db.reader().await;
    run(
        &db,
        &format!(
            "ALTER USER {reader} SETTINGS PROFILE 'bb_reader', PROFILE 'bb_reader_modes', use_query_condition_cache = 0"
        ),
    )
    .await;
    // `id_index` has a block for each 256 rows, and the first one starts below every id: two hidden ids that would start
    // one among all ids, then two that would among the hidden ones
    let start = "SELECT lower(hex(id)) FROM (\
                   SELECT id, kind, row_number() OVER (ORDER BY id) AS n, \
                          row_number() OVER (PARTITION BY kind = 1 ORDER BY id) AS m FROM events) \
                 WHERE kind != 1 AND (n > 256 AND n % 256 = 1 OR m > 256 AND m % 256 = 1) \
                 ORDER BY m % 256 = 1, id LIMIT 2 BY m % 256 = 1";
    let mut starts: Vec<String> = db.clickhouse().query(start).fetch_all().await.unwrap();
    assert_eq!(starts.len(), 4);
    // and two that start a block of 1,024 rows of `by_arrival`, which has every id in one order
    let start = format!(
        "SELECT lower(hex(id)) FROM (SELECT id, kind, row_number() OVER (ORDER BY {}, id) AS n FROM events) \
         WHERE kind != 1 AND n > 1024 AND n % 1024 = 1 ORDER BY n LIMIT 2",
        epoch("id")
    );
    let of_arrival: Vec<String> = db.clickhouse().query(&start).fetch_all().await.unwrap();
    assert_eq!(of_arrival.len(), 2);
    starts.extend(of_arrival);
    let open = common::direct(&db, "kind = 1 AND created_at % 700 = 1").await;
    let with = |id: &String| -> Vec<String> { open.iter().chain([id]).cloned().collect() };

    let (visitor, operator) = (anonymous(&db).await, query(&db).await);
    let (nobody, stranger) = (Party::default(), Party::default().with(key(A1)));
    let readers = [
        ("a visitor", &visitor, &nobody, &READS[..]),
        ("a visitor with a key", &visitor, &stranger, &READS[10..]),
        ("the operator's user", &operator, &nobody, &READS[10..]),
        ("the same with a key", &operator, &stranger, &READS[10..]),
    ];
    let (starts, with) = (&starts, &with);
    let each = readers
        .iter()
        .flat_map(|(who, q, party, reads)| reads.iter().map(move |read| (who, q, party, *read)));
    // a few side by side: the time of this test is that of its reads
    let checks = each.map(|(who, q, party, read)| {
        Box::pin(async move {
            for (n, hidden) in starts.iter().enumerate() {
                // no id of the record is between them, and a short id of 8 characters tells them apart
                let next = u32::from_str_radix(&hidden[..8], 16).unwrap() + 1;
                let unknown = with(&format!("{next:08x}{}", &hidden[8..]));
                let hidden = with(hidden);
                let of_hidden = of_ids(q, read, party, &hidden, ANSWER).await;
                let of_unknown = of_ids(q, read, party, &unknown, ANSWER).await;
                assert!(of_unknown.2 > 0, "{who}, {read}");
                assert_eq!(of_hidden, of_unknown, "{who}, {read}");
                if read == "event" {
                    assert!(of_hidden.1.contains(NOT_SHOWN), "{}", of_hidden.1);
                }
                if read.starts_with("arrived ") {
                    assert!(of_hidden.1.contains(r#""items":[]"#), "{}", of_hidden.1);
                }
                if !EDGES.contains(&read) || n % 2 == 1 {
                    continue;
                }
                let (mut refused, mut answered) = (0, 2 * of_unknown.2);
                while answered - refused > 1 {
                    let half = refused + (answered - refused) / 2;
                    match of_ids(q, read, party, &unknown, budget(half)).await.0 {
                        true => answered = half,
                        false => refused = half,
                    }
                }
                for (rows, is_answered) in [(answered, true), (refused, false)] {
                    let of_hidden = of_ids(q, read, party, &hidden, budget(rows)).await;
                    let of_unknown = of_ids(q, read, party, &unknown, budget(rows)).await;
                    assert_eq!(of_unknown.0, is_answered, "{who}, {read}, {rows}");
                    assert_eq!(of_hidden, of_unknown, "{who}, {read}, {rows}");
                }
            }
        })
    });
    stream::iter(checks)
        .buffer_unordered(4)
        .collect::<()>()
        .await;
    // they are there for the user with no policy
    let all = filter(&json!({ "ids": starts }).to_string());
    assert_eq!(
        operator.count(&all, None, ANSWER).await.unwrap().count,
        Some(6)
    );
    let all = filter(&json!({ "ids": starts, "sort": "arrived_ms" }).to_string());
    let all = operator.events(&all, Newest::OfAnyDate, None, ANSWER).await;
    assert_eq!(all.unwrap().items.unwrap().len(), 6);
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
