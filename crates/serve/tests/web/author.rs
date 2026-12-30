//! The page of an author (docs/spec/web.md#author), over a socket. The words of its parts are tested beside its template.

use std::collections::BTreeSet;

use bigbrotr_query::Budget;
use bigbrotr_serve::http::{Limits, Trust};
use bigbrotr_serve::{http, web};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::testkit::ranking::{Ranked, Ranking};
use serde_json::Value;

use crate::common::{HOUR, OPS, app, asked, get, limited, seeded, start};
use crate::markup::{Tag, said, tags, within};
use crate::recorded::{AUTHOR, D, located};
use crate::story::{ASKED, LIST, MADE, SECRET, id, story};
use crate::world::ch;

/// The words of `tags` with one space where the page has any.
fn words(tags: &[Tag]) -> String {
    said(tags).split_whitespace().collect::<Vec<_>>().join(" ")
}

fn count(n: &Value) -> String {
    bigbrotr_core::doc::thousands(n.as_u64().unwrap())
}

/// The tables that the jobs make of the list of the author, whose first version is a day older than the note: r1 and r5
/// were read whole, r2 holds nothing of these days any more, r9 has a live session alone, and nobody reads the relay of
/// no session.
pub(crate) async fn listed(db: &TempDb) {
    let writes = [
        "wss://r1.example".to_owned(),
        "wss://r2.example".to_owned(),
        "wss://r5.example".to_owned(),
        "wss://r9.example".to_owned(),
        "wss://not.collected.example".to_owned(),
        format!("wss://nwc.example/{SECRET}"),
    ];
    let of_writes = writes.iter().map(|url| match url.as_str() {
        "wss://r2.example" => (url.as_str(), "write"),
        url => (url, ""),
    });
    let list = of_writes.chain([("wss://r3.example", "read"), ("", "")]);
    let list = list.map(|(url, marker)| {
        let since = MADE - 86_400;
        format!(
            "(unhex('{AUTHOR}'), '{url}', '{marker}', {since}, unhex('{}'), 18446744073709551615, 1)",
            id(LIST)
        )
    });
    let list: Vec<String> = list.collect();
    let key = &AUTHOR[..16];
    for sql in [
        format!(
            "INSERT INTO write_relay_span (pubkey, url, marker, t_from, list, t_to, tags_known) VALUES {}",
            list.join(", ")
        ),
        format!(
            "INSERT INTO author_relay VALUES (unhex('{key}'), 1, {D}, 0, 1200), (unhex('{key}'), 4, {D}, 0, 7)"
        ),
        "INSERT INTO relay_declared VALUES (1, 100, 60, 10, 5), (4, 100, 10, 10, 5)".to_owned(),
        format!(
            "INSERT INTO retention (relay, at, session, access, t_from, t_min, n) VALUES (2, now64(3), 2, 'anon', 0, {}, 1)",
            u64::from(D) * 86_400
        ),
        format!(
            "INSERT INTO derived_state (tbl, done_ins, epoch, canon, kept_months, state, updated) \
             SELECT arrayJoin(['author_counts', 'author_relay', 'list_span', 'relay_declared', 'write_relay_span']), {D}, 1, \
                    max(version), [], 'ok', now64(3) FROM relay_canon"
        ),
    ] {
        ch(db, &sql).await;
    }
}

// Property (`web::author_blocks_equal_document`, `web::author_outbox`): the page of a key, which has one address, says the fields of its
// document: the counts, each declared relay with its counts or a reason, each relay with events, each kind, and the
// rows of the latest events. Source of truth: `/v1/authors/{pubkey}` and `/v1/events?authors=` over the same socket.
#[tokio::test]
async fn author_blocks_equal_document() {
    let db = story("mara", "a text").await;
    listed(&db).await;
    let addr = start(app(&db).await, http::api(), web::pages()).await;
    let moved = get(addr, &format!("/authors/{AUTHOR}")).await;
    assert_eq!(moved.status, 308, "{}", moved.text());
    let path = moved.header("location").unwrap().to_owned();
    assert!(path.starts_with("/authors/npub1"), "{path}");

    // a path that can be a secret is for the operator only
    for target in [path.clone(), format!("/v1{path}")] {
        let answer = get(addr, &target).await;
        assert_eq!(answer.status, 200, "{}", answer.text());
        let text = answer.text();
        assert!(text.contains("nwc.example/…"), "{target}: {text}");
        assert!(!text.contains(SECRET), "{target}: {text}");
    }

    let doc = asked(addr, &format!("/v1{path}"), OPS).await.ok();
    let answer = asked(addr, &path, OPS).await;
    assert_eq!(answer.status, 200, "{}", answer.text());
    let page = tags(answer.text());
    let part = |id: &str| words(within(&page, id));

    let list = doc["relay_list"].as_array().unwrap();
    assert!(!list.is_empty(), "{doc}");
    let declared = part("declared");
    let why = |reason: &str| match reason {
        "not_declared_for_writes" => "a read relay",
        "not_collected" => "not collected",
        "not_covered" => "not asked",
        "below_retention" => "below retention",
        other => panic!("{other}: {doc}"),
    };
    let reasons = list.iter().filter_map(|item| item["reason"].as_str());
    let reasons: BTreeSet<&str> = reasons.collect();
    assert_eq!(reasons.len(), 4, "a relay of each reason: {doc}");
    assert!(list.iter().any(|item| item["reason"].is_null()), "{doc}");
    for item in list {
        let relay = item["relay"].as_str().unwrap();
        assert!(declared.contains(relay), "{relay}: {declared}");
        if item["reason"].is_null() {
            let counts = format!("{} of {}", count(&item["seen"]), count(&item["expected"]));
            assert!(declared.contains(&counts), "{relay}: {counts}: {declared}");
        } else {
            assert!(
                declared.contains(why(item["reason"].as_str().unwrap())),
                "{relay}: {declared}"
            );
        }
    }
    let found = part("found");
    for item in doc["found_on"].as_array().into_iter().flatten().take(10) {
        let row = format!(
            "{}{}",
            item["relay"].as_str().unwrap(),
            count(&item["events"])
        );
        assert!(found.contains(&row), "{row}: {found}");
    }
    let kinds = part("kinds");
    for item in doc["kinds"].as_array().into_iter().flatten() {
        let events = count(&item["events"]);
        assert!(
            kinds.contains(&item["kind"].to_string()) && kinds.contains(&events),
            "{item}: {kinds}"
        );
    }
    assert!(words(&page).contains("mara"), "the name of the profile");
    let profile = part("profile");
    // of one version there is nothing to say
    assert_eq!(doc["profile"]["versions"], 1);
    assert!(!profile.contains("version"), "{profile}");
    assert!(profile.contains("a text"), "{profile}");

    let latest = asked(addr, &format!("/v1/events?authors={AUTHOR}&limit=10"), OPS)
        .await
        .ok();
    let ids = latest["items"].as_array().unwrap().iter();
    let ids: Vec<String> = ids
        .map(|item| format!("/events/{}", item["event"]["id"].as_str().unwrap()))
        .collect();
    let shown = within(&page, "latest")
        .iter()
        .filter_map(|tag| tag.get("href"));
    let shown: Vec<&str> = shown.filter(|href| href.starts_with("/events/")).collect();
    assert_eq!(shown, ids);

    assert_eq!(get(addr, "/authors/abc").await.status, 400);
    let npub = path.replace("/authors/", "");
    let nobody = get(addr, &format!("/authors/{}", "ab".repeat(32))).await;
    let nobody = get(addr, nobody.header("location").unwrap()).await;
    assert_eq!(nobody.status, 404, "{npub}");
}

/// `text` with no white space: a number stands in an element of its own beside its label.
fn tight(text: &str) -> String {
    text.split_whitespace().collect()
}

// Property (`web::author_rank_counts`, `web::author_rank_states`, `web::author_follows_change`): over a real record the
// blocks say what the document of the author has: every count, the rank with its run and its seeds, or why there is no
// rank with the counts beside it, and the followers gained and lost. Source of truth: `/v1/authors/{pubkey}` over the
// same socket, and the rows written here: two keys follow the author now, one of them for a week, and one did before.
#[tokio::test]
async fn author_rank_blocks_equal_document() {
    let db = story("mara", "a text").await;
    listed(&db).await;
    let author: [u8; 32] = hex::decode(AUTHOR).unwrap().try_into().unwrap();
    let key = |n: u8| format!("unhex(repeat('{n:02x}', 32))");
    let at = |days: u64| (u64::from(D) - days) * 86_400;
    let span = |kind: u16, by: u8, from: u64, to: u64| {
        let (by, list) = (key(by), key(by + 32));
        format!("({kind}, unhex('{AUTHOR}'), {by}, {from}, {list}, {to}, {D}, 1, {D}, 0)")
    };
    // The row of a list itself. A first list gains nobody a follower: the key 2 had one, of nobody, before the one that
    // names the author. The key 3 has one of nobody after it. The list of mutes is the current one of the key 4.
    let list = |kind: u16, by: u8, from: u64, id: u8, to: u64| {
        let (by, id) = (key(by), key(id));
        format!("({kind}, toFixedString('', 32), {by}, {from}, {id}, {to}, {D}, 1, {D}, 0)")
    };
    let spans = [
        list(3, 2, at(60), 50, at(7)),
        list(3, 3, at(9), 51, u64::MAX),
        list(10_000, 4, at(60), 36, u64::MAX),
        span(3, 1, at(90), u64::MAX),
        span(3, 2, at(7), u64::MAX),
        span(3, 3, at(90), at(9)),
        span(10_000, 4, at(60), u64::MAX),
    ];
    for sql in [
        format!("INSERT INTO list_span VALUES {}", spans.join(", ")),
        format!(
            "INSERT INTO author_counts VALUES (unhex('{AUTHOR}'), {D}, 1700000000, 1200, 34, 56, 7, 8)"
        ),
    ] {
        ch(&db, &sql).await;
    }
    let blocks = async |app, followers: u64| {
        let addr = start(app, http::api(), web::pages()).await;
        let moved = get(addr, &format!("/authors/{AUTHOR}")).await;
        let path = moved.header("location").unwrap().to_owned();
        let doc = asked(addr, &format!("/v1{path}"), OPS).await.ok();
        assert!(doc["counts"].is_object(), "{doc}");
        let answer = asked(addr, &path, OPS).await;
        assert_eq!(answer.status, 200, "{}", answer.text());
        let page = tags(answer.text());
        let [rank, follows] = ["rank", "follows"].map(|id| tight(&words(within(&page, id))));
        assert_eq!(
            (
                &doc["follows_change"]["gained"],
                &doc["follows_change"]["lost"]
            ),
            (&1.into(), &1.into())
        );
        for part in [
            "Followers gained 1",
            "Followers lost 1",
            doc["follows_change"]["since"].as_str().unwrap(),
        ] {
            assert!(follows.contains(&tight(part)), "{part}: {follows}");
        }
        for (label, count_of, value) in [
            ("Followers", "followers", followers),
            ("Muted by", "muted_by", 1),
            ("replies", "replies", 34),
            ("reactions received", "reactions_recd", 56),
        ] {
            assert_eq!(doc["counts"][count_of], value, "{doc}");
            assert!(
                rank.contains(&tight(&format!("{label} {value}"))),
                "{label}: {rank}"
            );
        }
        (doc, rank)
    };
    let (doc, rank) = blocks(app(&db).await, 2).await;
    assert_eq!(doc["rank_state"], "no_seeds");
    assert!(
        rank.contains(&tight(
            "no ranking: set [rank] seeds, for example your own key"
        )),
        "{rank}"
    );
    let (doc, rank) = blocks(seeded(&db).await, 2).await;
    assert_eq!(doc["rank_state"], "no_converged_run");
    assert!(rank.contains(&tight("no converged run yet")), "{rank}");

    // A run whose graph does not have the key: it counts no follower of it.
    let of = |pubkey, score, rank| Ranked {
        pubkey,
        score,
        rank,
    };
    let others = vec![of([1; 32], 0.6, 100), of([2; 32], 0.4, 0)];
    let edges = vec![([1; 32], [2; 32])];
    let run = Ranking {
        as_of: D,
        ..Ranking::of(41, others.clone(), edges)
    };
    run.write(&db).await;
    let (doc, rank) = blocks(seeded(&db).await, 0).await;
    assert_eq!(
        (&doc["rank_state"], &doc["rank"]),
        (&"not_in_graph".into(), &Value::Null)
    );
    assert!(rank.contains(&tight("not in the follow graph")), "{rank}");

    let keys = [others, vec![of(author, 0.5, 87)]].concat();
    let edges = vec![([1; 32], author), ([2; 32], author)];
    let run = Ranking {
        as_of: D,
        ..Ranking::of(42, keys, edges)
    };
    run.write(&db).await;
    ch(
        &db,
        "ALTER TABLE rank UPDATE posts = 1200, replies = 34, reactions_recd = 56 WHERE run = 42 SETTINGS mutations_sync = 2",
    )
    .await;
    let (doc, rank) = blocks(seeded(&db).await, 2).await;
    assert_eq!(
        (&doc["rank"]["rank"], &doc["rank"]["position"]),
        (&87.into(), &2.into())
    );
    for part in [
        "Rank of run 42",
        "Rank 87 of 100",
        "Position 2 of 3 nodes",
        "seeds: 1 key",
        doc["rank"]["run"]["as_of"].as_str().unwrap(),
        doc["rank"]["run"]["seeds"][0].as_str().unwrap(),
        "An opinion from the point of view of these seeds.",
    ] {
        assert!(rank.contains(&tight(part)), "{part}: {rank}");
    }
}

// Property: the latest events are a block of the page of a key: where the budget refuses their read, the notice stands in
// their place, the rest of the page is there, and nobody keeps it. Source of truth: docs/spec/web.md#speed, "A block whose
// read fails"; more events of the key in one second than the budget has rows.
#[tokio::test]
async fn the_latest_events_fail_alone() {
    let db = story("mara", "a text").await;
    located(&db).await;
    listed(&db).await;
    let small = Limits {
        anonymous_budget: Budget {
            max_rows_to_read: 9_000,
            ..HOUR.anonymous_budget
        },
        ..HOUR
    };
    let app = limited(&db, small, Trust::default()).await;
    let addr = start(app, http::api(), web::pages()).await;
    let path = get(addr, &format!("/authors/{AUTHOR}")).await;
    let path = path.header("location").unwrap().to_owned();
    let page = async || {
        let page = get(addr, &path).await;
        assert_eq!(page.status, 200, "{}", page.text());
        let kept = page.header("cache-control").unwrap().to_owned();
        (
            words(within(&tags(page.text()), "latest")),
            words(&tags(page.text())),
            kept,
        )
    };
    let notice = "Its latest events could not be read this time.";
    let (latest, _, kept) = page().await;
    assert!(latest.contains("Ran the numbers again."), "{latest}");
    assert_eq!(kept, "public, max-age=60");
    let many = format!(
        "INSERT INTO by_author (pk8, created_at, kind, id8) \
         SELECT substring(unhex('{AUTHOR}'), 1, 8), {ASKED} + 60, 1, substring(SHA256(toString(number)), 1, 8) \
         FROM numbers(20000)"
    );
    ch(&db, &many).await;
    let (latest, whole, kept) = page().await;
    assert!(latest.contains(notice), "{latest}");
    assert!(!latest.contains("No event of this key"), "{latest}");
    for says in ["mara@example.org", "wss://r1.example", "Events by kind"] {
        assert!(whole.contains(says), "{says}: {whole}");
    }
    assert_eq!(kept, "no-store");
}
