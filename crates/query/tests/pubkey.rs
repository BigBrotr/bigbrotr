//! One pubkey and the pubkeys of the ranking, from the rows of one small record: what the statements of `src/pubkey/rows.rs`
//! find and leave out. The decisions on those rows have their cases beside them (`src/pubkey/tests.rs`).

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use bigbrotr_core::{KindRuns, PubKey};
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::pubkey::{Pubkey, Share};
use bigbrotr_pages::shape::Counts;
use bigbrotr_query::{PubkeyAsked, Query};
use bigbrotr_store::ops::text_index::TextIndex;
use bigbrotr_store::testkit::TempDb;

use common::{A1, ANSWER, INS, T0, anonymous, database, done, rebuild, run};

const A2: &str = "2222222222222222222222222222222222222222222222222222222222222222";
const A3: &str = "3333333333333333333333333333333333333333333333333333333333333333";
const AT: u64 = T0 - 86_400;
const OPEN: u64 = u64::MAX;

fn id(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}

fn key(hex: &str) -> PubKey {
    PubKey(hex::decode(hex).unwrap().try_into().unwrap())
}

/// `A1` has metadata, a follow list, a relay list and two notes. `A2` follows it and has the first place; `A3` followed it
/// until ten days before the last counted day. Relay 1 has every event of `A1` that is on a relay, by both of its URLs; relay 2
/// has the first note, and no longer the second one.
async fn record() -> TempDb {
    let db = database().await;
    db.postgres()
        .batch_execute(
            "INSERT INTO host (id, name, network) OVERRIDING SYSTEM VALUE \
               SELECT n, n || '.example', 'clearnet' FROM generate_series(1, 3) n; \
             INSERT INTO relay_url (id, url, norm_version, host, network, state, health, health_until, state_at, \
                                    discovered_at, discovered_source, alias_of, alias_method, alias_at) OVERRIDING SYSTEM VALUE \
             SELECT v.id, v.url, 1, least(v.id, 3), 'clearnet', v.state, 'unknown', now() + interval '1 day', now(), now(), 'event', \
                    v.of, CASE WHEN v.of IS NOT NULL THEN 'live-v1' END, CASE WHEN v.of IS NOT NULL THEN now() END \
             FROM (VALUES (1, 'wss://one.example', 'active', NULL::int), (2, 'wss://two.example', 'active', NULL), \
                          (3, 'wss://three.example', 'active', NULL), (4, 'wss://one.example/in', 'alias', 1)) v (id, url, state, of)",
        )
        .await
        .unwrap();
    let index = TextIndex::of(db.store()).await.unwrap();
    index.on(&KindRuns::all()).await.unwrap();
    let ready = r#"{"text_index": {"state": "ready", "progress": 100, "kinds": [[0, 65535]], "stop": null}}"#;
    let says = format!(
        "INSERT INTO role_status (role, at, state, since, fields) VALUES ('maintain', now(), 'running', now(), '{ready}')"
    );
    db.postgres().batch_execute(&says).await.unwrap();
    let event = |n: u8, kind: u16, author: &str, after: u64, tags: &str, content: &str| {
        format!(
            "({kind}, unhex('{author}'), {}, unhex('{}'), unhex(repeat('0a', 64)), {tags}, '{content}', {}, {INS})",
            AT + after,
            id(n),
            content.len()
        )
    };
    let named = format!("[['p', '{A1}']]");
    let events = [
        event(
            1,
            1,
            A1,
            0,
            "[['t', 'ferry'], ['t', 'ferry'], ['client', 'Skiff']]",
            "one",
        ),
        event(2, 1, A1, 3_600, "[['t', 'ferry'], ['t', 'harbor']]", "two"),
        event(3, 0, A1, 10, "[]", r#"{"name":"old"}"#),
        event(
            4,
            0,
            A1,
            20,
            "[]",
            r#"{"name":"Marta","nip05":"marta@quill.example"}"#,
        ),
        event(5, 3, A1, 20, &format!("[['p', '{A2}'], ['p', '{A3}']]"), ""),
        event(
            6,
            10002,
            A1,
            20,
            "[['r', 'wss://one.example/in', 'write'], ['r', 'wss://three.example']]",
            "",
        ),
        event(20, 4, A2, 0, &named, "x"),
        event(21, 9735, A3, 0, &named, ""),
        event(22, 9735, A3, 1, &named, ""),
        event(23, 7, A2, 1, &named, "+"),
        event(24, 0, A2, 1, "[]", r#"{"name":"Oren"}"#),
        event(
            25,
            0,
            A3,
            2,
            "[]",
            r#"{"name":"Ada","display_name":"Ada Marta","about":"Oren"}"#,
        ),
    ];
    let change = |n: u8, after: u64, url: u32, number: u16| {
        format!(
            "({}, unhex('{}'), {url}, {number}, 'req', 0, ({INS}, fromUnixTimestamp64Milli(toInt64({})), ''), 1)",
            AT + after,
            id(n),
            (AT + 9_000 + u64::from(number)) * 1_000
        )
    };
    let changes = [
        change(1, 0, 1, 0),
        change(1, 0, 4, 0),
        change(1, 0, 2, 0),
        change(2, 3_600, 4, 0),
        change(2, 3_600, 2, 0),
        change(2, 3_600, 2, 1),
    ];
    let span = |target: &str, author: &str, from: u64, to: u64, n: u8| {
        format!(
            "(3, unhex('{target}'), unhex('{author}'), {from}, unhex('{}'), {to}, {INS}, {INS}, 0)",
            id(n)
        )
    };
    let left = (u64::try_from(INS).unwrap() - 10) * 86_400;
    let zero = "00".repeat(32);
    let spans = [
        span(A1, A2, 5, OPEN, 40),
        span(&zero, A2, 5, OPEN, 40),
        span(A1, A3, 6, left, 41),
        span(&zero, A3, 6, left, 41),
        span(&zero, A3, left, OPEN, 42),
    ];
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, insert_day) \
             SETTINGS exclude_materialize_skip_indexes_on_insert = '' VALUES {}",
            events.join(", ")
        ),
        "INSERT INTO relay_of_url (relay_url_id, relay_id, version) VALUES (4, 1, 1)".to_owned(),
        format!("SYSTEM RELOAD DICTIONARY {}.relay_of_url_now", db.name()),
        format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, change_number, method, import_id, first, kind) VALUES {}",
            changes.join(", ")
        ),
        format!(
            "INSERT INTO list_span (kind, target, author, valid_from, list, valid_to, insert_day, written, is_void) VALUES {}",
            spans.join(", ")
        ),
        format!(
            "INSERT INTO rank_runs (run, as_of, started, ended, seeds, nodes, listed, converged) \
                 VALUES (7, {INS}, now64(3), now64(3), [unhex('{A2}')], 3, 2, 1)"
        ),
        format!(
            "INSERT INTO rank (run, pubkey, position, rank, followers) VALUES (7, unhex('{A2}'), 1, 90, 1), (7, unhex('{A1}'), 2, 40, 5)"
        ),
        format!(
            "INSERT INTO author_counts (pubkey, insert_day, replies, reactions_recd) VALUES (unhex('{A1}'), {INS}, 1, 6)"
        ),
        // the names of a list stand beside the newest profiles
        format!(
            "INSERT INTO current (kind, pubkey, d, w, versions) VALUES (0, unhex('{A2}'), '', ({}, bitNot(unhex('{}')::FixedString(32))), 1)",
            AT + 1,
            id(24)
        ),
    ] {
        run(&db, &sql).await;
    }
    rebuild(&db).await;
    for table in ["list_span", "author_counts", "current"] {
        done(&db, table, INS, "ok").await;
    }
    db
}

async fn of(q: &Query, hex: &str) -> Pubkey {
    let asked = PubkeyAsked {
        after: None,
        limit: 50,
        seen_from: None,
    };
    Box::pin(q.pubkey(&key(hex), &asked, ANSWER)).await.unwrap()
}

fn rows(counts: &Counts) -> Vec<(String, u64)> {
    let json = serde_json::to_value(counts).unwrap();
    let rows = json["rows"].as_array().unwrap().iter();
    let name = |row: &serde_json::Value| {
        ["value", "kind", "from", "pubkey"]
            .iter()
            .find_map(|name| row.get(name))
            .unwrap()
            .to_string()
    };
    rows.map(|row| {
        (
            name(row),
            row["events"].as_u64().or(row["rank"].as_u64()).unwrap(),
        )
    })
    .collect()
}

// Property: the anonymous reader of a page gets every part of it, and a part that no row says is `None`. Source of truth:
// the rows that are written here.
#[tokio::test]
async fn a_pubkey_has_what_the_record_says_of_it() {
    let db = record().await;
    let q = anonymous(&db).await.ranking(true);
    let p = of(&q, A1).await;

    let said = p.metadata.as_ref().unwrap();
    assert_eq!(
        (said.name.as_deref(), said.nip05.as_deref()),
        (Some("Marta"), Some("marta@quill.example"))
    );
    assert_eq!(
        (p.events, p.first_event, p.last_event),
        (Some(6), Some(AT), Some(AT + 3_600))
    );
    assert_eq!(p.hours.as_ref().unwrap().0.iter().sum::<u64>(), 6);
    assert_eq!(p.kinds.as_ref().unwrap().total, Some(4));
    let text = |value: &str, n| (format!("\"{value}\""), n);
    assert_eq!(
        rows(p.hashtags.as_ref().unwrap()),
        [text("ferry", 2), text("harbor", 1)],
        "an event counts once"
    );
    assert_eq!(rows(p.clients.as_ref().unwrap()), [text("Skiff", 1)]);

    // where they are
    assert_eq!(
        (p.on_one_relay_only, p.on_no_relay, p.copies_per_event),
        (Some(1), Some(4), Some(1.5))
    );
    assert_eq!(
        p.on_relays.as_ref().unwrap()[..],
        [Share::APart, Share::APart, Share::NotChecked]
    );
    let relays = &p.relays.as_ref().unwrap().rows;
    let on: Vec<_> = relays
        .iter()
        .map(|one| {
            (
                one.relay.as_str(),
                one.write,
                one.read,
                one.events,
                one.on_no_other_relay,
            )
        })
        .collect();
    assert_eq!(
        on,
        [
            ("wss://one.example", true, false, Some(2), Some(1)),
            ("wss://three.example", true, true, None, None),
            ("wss://two.example", false, false, Some(1), Some(0)),
        ]
    );
    let list = p.relay_list.as_ref().unwrap();
    assert_eq!((list.id.as_deref(), list.relays), (Some(id(6).as_str()), 2));

    // with others
    let followers = p.followers.as_ref().unwrap();
    assert_eq!(rows(&followers.list), [(format!("\"{A2}\""), 1)]);
    assert_eq!(
        (followers.new_in_30_days, followers.lost_in_30_days),
        (Some(0), Some(1))
    );
    let follows = p.follows.as_ref().unwrap();
    let back: Vec<_> = follows
        .list
        .rows
        .iter()
        .map(|one| (one.pubkey.as_str(), one.follows_back))
        .collect();
    assert_eq!(
        (back, follows.follow_back),
        (vec![(A2, Some(true)), (A3, Some(false))], Some(1))
    );
    assert_eq!(p.names[A2], "Oren");
    let t = p.traffic.unwrap();
    assert_eq!(
        (
            t.zaps_received,
            t.encrypted_direct_messages_received,
            t.reported_by,
            t.muted_by
        ),
        (Some(2), Some(1), Some(0), Some(0))
    );
    assert_eq!(
        (
            t.short_text_notes,
            t.replies,
            t.reactions_received,
            t.zaps_sent
        ),
        (Some(2), Some(1), Some(6), None)
    );
    let rank = p.rank.unwrap();
    assert_eq!(
        (rank.place, rank.of, rank.scale_of_100, rank.start_pubkeys),
        (Some(2), 3, Some(40), 1)
    );
    let latest = p.latest.unwrap().list;
    assert_eq!(
        (latest.total, latest.rows[0].event.created_at),
        (Some(6), AT + 3_600)
    );
}

// Property: of a pubkey that signed nothing here the answer says 0 and "none found", and what was not counted stays unsaid.
#[tokio::test]
async fn a_pubkey_without_events_has_a_page() {
    let db = database().await;
    let q = anonymous(&db).await;
    let p = of(&q, A3).await;
    assert_eq!(
        (p.events, p.first_event, p.metadata.is_none()),
        (Some(0), None, true)
    );
    assert!(p.relay_list.unwrap().id.is_none());
    assert!(
        p.followers.is_none() && p.rank.is_none(),
        "nobody counted them"
    );
    assert_eq!(p.follows.unwrap().list.total, Some(0));
}

#[tokio::test]
async fn the_pubkeys_are_those_of_the_ranking() {
    let db = record().await;
    let q = anonymous(&db).await.ranking(true);
    let of = async |asked: &[(&'static str, &str)]| {
        let asked = asked
            .iter()
            .map(|(name, value)| (*name, (*value).to_owned()));
        q.pubkeys(Asked(asked.collect()), 50, ANSWER).await.unwrap()
    };
    let all = of(&[]).await;
    let list = all.pubkeys.as_ref().unwrap();
    let row = |one: &bigbrotr_pages::pubkeys::Row| {
        (
            one.pubkey.clone(),
            one.followers,
            one.rank,
            one.events,
            one.relay_list,
        )
    };
    let rows: Vec<_> = list.rows.iter().map(row).collect();
    let (one, two) = (
        (A1.to_owned(), Some(5), Some(2), Some(6), Some(2)),
        (A2.to_owned(), Some(1), Some(1), Some(3), Some(0)),
    );
    assert_eq!(
        (rows, list.total),
        (vec![one.clone(), two.clone()], Some(2))
    );
    assert_eq!(list.rows[0].nip05.as_deref(), Some("marta@quill.example"));
    assert_eq!(
        (all.names[A1].as_str(), all.names[A2].as_str()),
        ("Marta", "Oren")
    );
    assert_eq!(all.ranking.unwrap().pubkeys, 3);
    let by_rank = of(&[("order", "rank")]).await.pubkeys.unwrap();
    assert_eq!(by_rank.rows.iter().map(row).collect::<Vec<_>>(), [two, one]);
    assert_eq!(of(&[("name", A1)]).await.pubkeys.unwrap().total, Some(1));

    let statistic = q.statistic("followers", Asked::default(), ANSWER).await;
    let statistic = serde_json::to_value(statistic.unwrap()).unwrap();
    let rows = &statistic["blocks"]["by_followers"]["rows"];
    assert_eq!(
        rows[0],
        serde_json::json!({"from": 1, "to": 1, "pubkeys": 1}),
        "{rows}"
    );
    assert_eq!(
        rows[1],
        serde_json::json!({"from": 4, "to": 7, "pubkeys": 1}),
        "{rows}"
    );
}

// Property: words find a pubkey by the name that it has now, also one without a place in the ranking, and an event by its
// text; an old name and a biography find none. Source of truth: the events that are written here.
#[tokio::test]
async fn words_find_names_and_texts() {
    let db = record().await;
    let q = anonymous(&db).await.ranking(true);
    for (words, rank, found) in [
        ("marta", "", &[(A1, Some(2)), (A3, None)][..]),
        ("marta", "1000", &[(A1, Some(2))]),
        ("marta ada", "", &[(A3, None)]),
        ("old", "", &[]),
        ("oren", "", &[(A2, Some(1))]),
    ] {
        let asked = Asked(vec![
            ("name", words.to_owned()),
            ("rank_up_to", rank.to_owned()),
        ]);
        let list = q.pubkeys(asked, 50, ANSWER).await.unwrap().pubkeys.unwrap();
        let rows = list.rows.iter().map(|one| (one.pubkey.as_str(), one.rank));
        assert_eq!(rows.collect::<Vec<_>>(), found, "{words}");
    }
    let found = Box::pin(q.search("marta", ANSWER)).await.unwrap();
    assert_eq!(found.pubkeys.unwrap().total, Some(2));
    assert_eq!(found.names[A1], "Marta");
    let events = Box::pin(q.search("one", ANSWER))
        .await
        .unwrap()
        .events
        .unwrap();
    let ids: Vec<&str> = events
        .rows
        .iter()
        .map(|one| one.event.id.as_str())
        .collect();
    assert_eq!((ids, events.total), (vec![id(1).as_str()], Some(1)));
}

// Property: each place shows the newest events that it is about, and how many there are. Source of truth: the events that
// are written here.
#[tokio::test]
async fn a_place_has_its_latest_events() {
    let db = record().await;
    let q = anonymous(&db).await;
    let of_a1 = of(&q, A1).await.latest.unwrap().list;
    assert_eq!(
        (of_a1.rows[0].event.id.clone(), of_a1.total),
        (id(2), Some(6))
    );
    let ferry = q.tag_value("t", "ferry", ANSWER).await.unwrap();
    let latest = ferry.latest.unwrap().list;
    assert_eq!((latest.rows.len(), latest.total), (2, Some(2)));
    assert_eq!(latest.rows[0].found_on, Some(1));
    assert_eq!(ferry.names[A1], "Marta");
    let kind = q.one_kind(4, Asked::default(), ANSWER).await.unwrap();
    assert_eq!(kind.example.unwrap().event.id, id(20));
}

// Property: a value is counted from its own list, each event once, and a tag without lists has no number.
#[tokio::test]
async fn a_value_of_a_tag_has_its_events() {
    let db = record().await;
    let q = anonymous(&db).await;
    let ferry = q.tag_value("t", "ferry", ANSWER).await.unwrap();
    assert_eq!((ferry.events, ferry.first_event), (Some(2), Some(AT)));
    let none = q.tag_value("t", "it's", ANSWER).await.unwrap();
    assert_eq!((none.events, none.first_event), (Some(0), None));
    let client = q.tag_value("client", "Skiff", ANSWER).await.unwrap();
    assert_eq!(client.events, None);
}
