//! The page of one event and of its relays (docs/spec/web.md#event), over a socket.

use std::net::SocketAddr;

use bigbrotr_core::url::escape;
use bigbrotr_query::Budget;
use bigbrotr_serve::http::{Limits, Trust};
use bigbrotr_serve::{http, web};
use serde_json::Value;

use crate::common::{Answer, HOUR, OPS, app, asked, get, limited, start};
use crate::markup::{Tag, said, tags, within};
use crate::recorded::{AUTHOR, D};
use crate::story::{
    ARTICLE, DELETED, FIRST, LIST, LOWERED, MADE, MESSAGE, NOTE, REACTION, REQUEST, SECRET,
    VERSION, WRITTEN, id, story,
};
use crate::world::ch;

/// The words that a reader sees, one space between two of them: a cell, an item and a paragraph stand apart.
fn words(tags: &[Tag]) -> String {
    let apart = |t: &Tag| {
        matches!(
            t.name.as_str(),
            "td" | "th" | "li" | "p" | "dt" | "dd" | "div"
        )
    };
    let parts = tags.iter().map(|t| {
        let text = said(std::slice::from_ref(t)).replace('\u{a0}', " ");
        if apart(t) { format!(" {text}") } else { text }
    });
    let text: String = parts.collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The first cell of each row: a relay.
fn leads(list: &[Tag]) -> Vec<String> {
    let cells = list.iter().enumerate().filter(|(_, t)| t.is("lead"));
    cells
        .map(|(at, _)| {
            let cell = list[at..].iter().take_while(|t| t.name != "/td");
            words(&cell.cloned().collect::<Vec<_>>())
        })
        .collect()
}

async fn page(addr: SocketAddr, target: &str) -> (Answer, Vec<Tag>) {
    let page = asked(addr, target, OPS).await;
    assert_eq!(page.status, 200, "{target}: {}", page.text());
    let tags = tags(page.text());
    (page, tags)
}

// Property: a door of one event sends no statement twice: its page, the page of its relays and the two documents, with the
// event found by its id and by its address. One read is there twice on purpose, before and after the count of the
// references: a writer that starts beside the count names a kind at `meta` between the two. Source of truth: the
// statements that ClickHouse logged for each request.
#[tokio::test]
async fn no_read_is_there_twice() {
    let db = story("mara", "a text").await;
    let addr = start(app(&db).await, http::api(), web::pages()).await;
    let article = format!("30023:{AUTHOR}:{}", escape(ARTICLE));
    let of = [id(NOTE), id(VERSION), article];
    let doors: Vec<String> = of
        .iter()
        .flat_map(|of| {
            [
                format!("/events/{of}"),
                format!("/events/{of}?presence=served,absent,unknown"),
                format!("/v1/events/{of}"),
                format!("/v1/events/{of}/relays"),
            ]
        })
        .collect();
    let mark = "SELECT 'the next door'";
    for door in &doors {
        db.clickhouse().query(mark).execute().await.unwrap();
        let answer = asked(addr, door, OPS).await;
        assert_eq!(answer.status, 200, "{door}: {}", answer.text());
    }
    let sent: Vec<String> = db
        .query_log(
            "SELECT query FROM system.query_log WHERE type != 'QueryStart' AND current_database = ? \
             AND query_kind = 'Select' AND query NOT LIKE '%query_log%' \
             ORDER BY query_start_time_microseconds",
            doors.len() * 5,
        )
        .await;
    let of_doors: Vec<&[String]> = sent.split(|sql| sql.starts_with(mark)).skip(1).collect();
    assert_eq!(of_doors.len(), doors.len());
    for (door, sent) in doors.iter().zip(of_doors) {
        let presence = sent.iter().filter(|sql| sql.contains("AS removed_by"));
        assert_eq!(presence.count(), 1, "{door}: {sent:#?}");
        for sql in sent {
            let times = sent.iter().filter(|other| *other == sql).count();
            let is_beside = sql.starts_with("SELECT 'config', levels");
            assert_eq!(times, if is_beside { 2 } else { 1 }, "{door}: {sql}");
        }
    }
}

// Property: a read of the page that the budget refuses takes its own block alone: the event stands there, the notice says what
// was not read, and no number and no word speaks for it. The event itself is no block: with its read refused the page is an
// error. The reader is the operator, whose budget goes with each statement: that of a visitor is in the profile of the
// engine. And nobody keeps the page of a visitor that lacks a block, as they do one that is whole. Source of truth:
// docs/spec/web.md#speed, "A block whose read fails"; for each read, more rows than the budget in every place that this
// read can take them from, and for the visitor a table that only this read needs, and that is not there.
#[tokio::test]
async fn one_read_over_the_budget_takes_its_block() {
    let small = Limits {
        operator_budget: Budget {
            max_rows_to_read: 9_000,
            ..HOUR.operator_budget
        },
        ..HOUR
    };
    let sightings = format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT {MADE}, unhex('{}'), 100 + number, 'live', 0, fromUnixTimestamp64Milli({MADE}000), {D}, 1 \
         FROM numbers(20000)",
        id(NOTE)
    );
    let bodies = |kind: u16, before: u32, tags: &str| {
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT {kind}, unhex('{AUTHOR}'), {MADE} - {before} - number, SHA256(toString(number)), \
                    toFixedString('', 64), {tags}, '', 0, 'full', {D} FROM numbers(20000)"
        )
    };
    // the engine takes the versions from the one of the two that has fewer rows
    let addresses = format!(
        "INSERT INTO tags (name, value, created_at, kind, pk4, id4) \
         SELECT 'd', '{ARTICLE}', {MADE} - number, 30023, substring(unhex('{AUTHOR}'), 1, 4), \
                substring(SHA256(toString(number)), 1, 4) FROM numbers(20000)"
    );
    let versions = vec![
        bodies(30_023, 0, &format!("[['d', '{ARTICLE}']]")),
        addresses,
    ];
    let profiles = vec![
        bodies(0, 100_000, "[]"),
        "INSERT INTO by_author SELECT substring(pubkey, 1, 8), created_at, kind, substring(id, 1, 8) \
         FROM events WHERE kind = 0"
            .to_owned(),
    ];
    for (n, sql, says, not) in [
        (
            NOTE,
            vec![sightings],
            [
                "The relays that had it could not be read this time.",
                "arrivals kept over budget",
                "Ran the numbers again.",
                "mara",
                "cited by notes 1",
            ],
            &["had it 3.1 s", "served by", "of the author’s", "recorded"][..],
        ),
        (
            VERSION,
            versions,
            [
                "The marks, the versions and what cites it could not be read this time.",
                "replaced: over budget",
                "what cites it: over budget",
                "a second version",
                "10 relays had it",
            ],
            &["marks none", "cited by notes"],
        ),
        (
            NOTE,
            profiles,
            [
                "name not read · npub1",
                "4 of 10 relays had it",
                "Ran the numbers again.",
                "marks none",
                "cited by notes 1",
            ],
            &["mara"],
        ),
    ] {
        let db = story("mara", "a text").await;
        let app = limited(&db, small, Trust::default()).await;
        let addr = start(app, http::api(), web::pages()).await;
        let target = format!("/events/{}", id(n));
        let page = async || {
            let page = asked(addr, &target, OPS).await;
            assert_eq!(page.status, 200, "{target}: {}", page.text());
            words(&tags(page.text()))
        };
        let whole = page().await;
        assert!(!whole.contains(says[0]), "{}: {whole}", says[0]);
        for sql in sql {
            ch(&db, &sql).await;
        }
        let left = page().await;
        for says in says {
            assert!(left.contains(says), "{says}: {left}");
        }
        for not in not {
            assert!(!left.contains(not), "{not}: {left}");
        }
    }

    let db = story("mara", "a text").await;
    let none = Limits {
        operator_budget: Budget {
            max_rows_to_read: 1,
            ..HOUR.operator_budget
        },
        ..HOUR
    };
    let poor = limited(&db, none, Trust::default()).await;
    let addr = start(poor, http::api(), web::pages()).await;
    let target = format!("/events/{}", id(NOTE));
    let page = asked(addr, &target, OPS).await;
    assert_eq!(page.status, 422, "{}", page.text());

    // a visitor's page is kept by who carries it, and one that lacks a block is not
    let addr = start(app(&db).await, http::api(), web::pages()).await;
    let page = async || {
        let page = get(addr, &target).await;
        assert_eq!(page.status, 200, "{}", page.text());
        let kept = page.header("cache-control").unwrap().to_owned();
        (words(&tags(page.text())), kept)
    };
    let notice = "The marks, the versions and what cites it could not be read this time.";
    let (whole, kept) = page().await;
    assert!(!whole.contains(notice), "{whole}");
    assert_eq!(kept, "public, max-age=60");
    ch(&db, "DROP TABLE deletion SYNC").await;
    let (left, kept) = page().await;
    assert!(
        left.contains(notice) && left.contains("Ran the numbers again."),
        "{left}"
    );
    assert_eq!(kept, "no-store");
}

// Property: the SQL that the page of the relays shows runs as it stands for the reader, and gives every relay of the page
// with its word. Source of truth: the document of `/v1/events/{id}/relays`.
#[tokio::test]
async fn relays_page_shows_sql_that_runs() {
    let db = story("mara", "a text").await;
    let addr = start(app(&db).await, http::api(), web::pages()).await;
    let note = id(NOTE);
    let words = "served,announced,absent,unknown";
    let (_, shown) = page(addr, &format!("/events/{note}?presence={words}")).await;
    let sql = shown
        .iter()
        .find(|t| t.name == "pre" && t.text.contains("bb.presence_of"))
        .unwrap();
    let sql = sql.text.replace("SELECT *", "SELECT relay, presence");
    let mut rows: Vec<(String, String)> = db
        .clickhouse_as(&db.reader().await)
        .query(&sql.replace("bb.", &format!("{}.bb_", db.name())))
        .fetch_all()
        .await
        .unwrap();
    let doc = asked(
        addr,
        &format!("/v1/events/{note}/relays?presence={words}"),
        OPS,
    )
    .await
    .ok();
    let text = |v: &Value| v.as_str().unwrap().to_owned();
    let mut relays: Vec<(String, String)> = doc["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (text(&i["relay"]), text(&i["presence"])))
        .collect();
    rows.sort();
    relays.sort();
    assert_eq!(rows.len(), 10, "{rows:?}");
    assert_eq!(rows, relays);
}

// Property (`web::event_presence_line`): the line of the presence and its meter say the counts of the document, each
// write relay that did not serve the event stands in the first line with its own word and its own date, the tables have
// the relays of each word with their proof, and the page gives its address at this instant. Source of truth: the
// document of `/v1/events/{id}` and the sightings, sessions and list of `story`.
#[tokio::test]
async fn event_presence_line() {
    let db = story("mara", "a text").await;
    let addr = start(app(&db).await, http::api(), web::pages()).await;
    let note = id(NOTE);
    let (_, shown) = page(addr, &format!("/events/{note}")).await;
    let instant = shown
        .iter()
        .filter_map(|t| t.get("href"))
        .find(|href| href.starts_with(&format!("/events/{note}?at=")))
        .unwrap()
        .to_owned();
    let at = instant.split_once("?at=").unwrap().1;

    let doc = asked(addr, &format!("/v1/events/{note}?at={at}"), OPS)
        .await
        .ok();
    let p = &doc["presence"];
    let n = |field: &str| p[field].as_u64().unwrap();
    let counts = ["relays", "served", "announced", "absent", "unknown"].map(n);
    assert_eq!(counts, [10, 3, 1, 2, 4], "{p}");
    let by = |reason: &str| p["unknown_by_reason"][reason].as_u64().unwrap();
    let answer = words(within(&shown, "main"));
    let line = format!(
        "served by {} · announced by {} · absent at the last check on {} · not asked {} · refused {} · \
         not provable {}",
        n("served"),
        n("announced"),
        n("absent"),
        by("not_asked"),
        by("refused"),
        by("not_provable")
    );
    assert!(answer.contains(&line), "{line}: {answer}");
    // on a phone the cell has its label in place of the header of the column
    let mut labels = shown.iter().filter_map(|t| t.get("data-k"));
    assert!(labels.any(|label| label == "how it is known:"));
    let meter = shown.iter().find(|t| t.is("meter")).unwrap();
    assert_eq!(
        meter.get("aria-label"),
        Some("Of 10 relays: served 3, announced 1, absent 2, unknown 4")
    );
    let first = "4 of 10 relays had it < 2 s after its date, first seen live On 2 of the author’s 6 write \
                 relays (the list of 2026-11-27)";
    assert!(answer.contains(first), "{answer}");
    for relay in [
        "· absent as of 2026-12-01 on wss://r5.example",
        "· not asked on wss://r9.example",
        "· not read by this installation on wss://not.collected.example",
    ] {
        assert!(answer.contains(relay), "{relay}: {answer}");
    }
    assert!(
        answer.contains("cited by notes 1 · reactions 1 · reposts 0 · zaps 0"),
        "{answer}"
    );
    let seen = words(within(&shown, "seen"));
    assert!(seen.starts_with("Seen on 4 relays"), "{seen}");
    assert!(
        seen.contains("wss://r1.example served live 2026-11-28 14:03:11.412 < 2 s"),
        "{seen}"
    );
    assert!(
        seen.contains("wss://r3.example served history 2026-11-28 16:03:11.000 found by history"),
        "{seen}"
    );
    assert!(
        seen.contains(
            "wss://r4.example announced comparison of ids 2026-11-29 14:03:11.000 listed by NIP-77"
        ),
        "{seen}"
    );
    assert!(
        words(within(&shown, "content")).contains("mara · npub1zyg3zyg3zyg3…se4sl3h"),
        "{answer}"
    );
    let (list, short) = (id(LIST), format!("/events/{}", id(LIST)));
    assert!(
        within(&shown, "write")
            .iter()
            .any(|t| t.get("href") == Some(&short)),
        "{list}"
    );

    // a relay that no document gave has no path on a page, for any reader
    let hidden = "· not said, because its path can be a secret on wss://nwc.example/…";
    let everybody = get(addr, &format!("/events/{note}")).await;
    assert_eq!(everybody.status, 200, "{}", everybody.text());
    for shown in [&shown, &tags(everybody.text())] {
        assert!(words(within(shown, "main")).contains(hidden), "{answer}");
        let secret = shown.iter().find(|t| {
            let mut attributes = t.attributes.iter().map(|(_, value)| value);
            t.text.contains(SECRET) || attributes.any(|value| value.contains(SECRET))
        });
        assert!(secret.is_none(), "{}", secret.unwrap().name);
    }

    // the list of the relays of a word is that of the document, with its proofs
    for word in ["absent", "unknown", "served,announced"] {
        let query = format!("{note}/relays?presence={word}&at={at}");
        let doc = asked(addr, &format!("/v1/events/{query}"), OPS).await.ok();
        let (_, shown) = page(addr, &format!("/events/{note}?presence={word}&at={at}")).await;
        let list = within(&shown, "list");
        let relays = leads(list);
        let wanted: Vec<&str> = doc["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["relay"].as_str().unwrap())
            .collect();
        assert_eq!(relays, wanted, "{word}");
        let text = words(list);
        let proof = match word {
            "absent" => {
                "session 13 (history), window 2026-11-01 00:00:00 UTC to 2026-11-30 12:00:01 UTC, ended ok"
            }
            "unknown" => "refused: the sessions over that time ended with a refusal of the relay",
            _ => "live 2026-11-28 14:03:11.412 UTC",
        };
        assert!(text.contains(proof), "{proof}: {text}");
    }
    let (_, two) = page(addr, &format!("/events/{note}?presence=unknown&limit=2")).await;
    let next = two
        .iter()
        .find(|t| t.is("btn") && t.text == "Next page")
        .unwrap();
    let (_, next) = page(addr, next.get("href").unwrap()).await;
    let (two, next) = (leads(&two), leads(&next));
    assert_eq!(two.len(), 2);
    assert!(next.iter().all(|relay| !two.contains(relay)));

    // history is a day behind live: the data are whole up to there, and the presence is of the same instant as before
    db.postgres()
        .batch_execute(
            "INSERT INTO batch SELECT epoch - 86400000, 'bulk', w - interval '1 day', ins, 0, 0 FROM batch",
        )
        .await
        .unwrap();
    let (_, behind) = page(addr, &format!("/events/{note}")).await;
    let line = |of: &[Tag]| {
        let from = of.iter().skip_while(|t| !t.is("ctx"));
        let line = from.take_while(|t| t.name != "/section");
        words(&line.cloned().collect::<Vec<_>>())
    };
    let (then, now) = (line(&shown), line(&behind));
    assert!(then.contains("data as of 2026-12-09 "), "{then}");
    assert!(now.contains("data as of 2026-12-08 "), "{now}");
    assert_eq!(
        words(within(&behind, "seen")),
        words(within(&shown, "seen"))
    );
}

// Property (`web::had_is_not_still_has`): a relay that lost the event had it. The number of the page counts it, the line
// beside it and the heading of the list say how many still have it, and a relay that never gave the event is in neither,
// also when it dropped everything of that age. Source of truth: four relays gave or announced the event of the story, and
// the rows written here take it away from two of them; docs/spec/web.md#event.
#[tokio::test]
async fn had_is_not_still_has() {
    let db = story("mara", "a text").await;
    let note = id(NOTE);
    let addr = start(app(&db).await, http::api(), web::pages()).await;
    let shown = async || {
        let answer = asked(addr, &format!("/events/{note}"), OPS).await;
        assert_eq!(answer.status, 200, "{}", answer.text());
        tags(answer.text())
    };
    let before = shown().await;
    let text = words(within(&before, "main"));
    assert!(text.contains("4 of 10 relays had it < 2 s"), "{text}");
    assert!(!text.contains("still"), "{text}");
    let first_seen = "2026-12-02 15:10:00.000";
    for sql in [
        format!(
            "INSERT INTO transitions (created_at, id, relay, at, ended, state, session) \
             SELECT {MADE}, unhex('{note}'), arrayJoin([1, 3]), '{first_seen}', '{first_seen}', 'gone', 901"
        ),
        // the relay 9 was never asked for that time, and holds nothing so old
        format!(
            "INSERT INTO retention (relay, at, ended, session, access, t_from, t_min, n) \
             VALUES (9, '{first_seen}', '{first_seen}', 902, 'anon', 0, {}, 400)",
            MADE + 86_400
        ),
    ] {
        ch(&db, &sql).await;
    }
    let after = shown().await;
    let text = words(within(&after, "main"));
    let line = "4 of 10 relays had it 1 still serves it1 still announces it< 2 s after its date";
    assert!(text.contains(line), "{text}");
    let seen = words(within(&after, "seen"));
    assert!(seen.starts_with("Still on 2 relays"), "{seen}");
    assert_eq!(leads(within(&after, "seen")).len(), 2, "{seen}");
    let gone = words(within(&after, "gone"));
    assert!(
        gone.starts_with("Not returned when asked again: 2 relays"),
        "{gone}"
    );
    let head = after.iter().find(|t| t.get("name") == Some("description"));
    let head = head.and_then(|t| t.get("content")).unwrap();
    assert!(
        head.contains("Served by 1 and announced by 1 of 10 relays")
            && head.contains("2 relays did not return it when asked again."),
        "{head}"
    );
}

// Property (`web::event_levels_and_marks`): a page says which fields are not kept and why, and shows no text that could
// pass for the whole event; a request to delete is named with its date and its id, for every reader; a long content is
// cut, and whole at an address of its own. Source of truth: docs/spec/web.md#event and the events of `story`.
#[tokio::test]
async fn event_levels_and_marks() {
    let long = "0123456789abcde ".repeat(65_536);
    let db = story("mara", &long).await;
    let addr = start(app(&db).await, http::api(), web::pages()).await;
    let signed = |tags: &[Tag]| -> Value {
        let code = within(tags, "signed")
            .iter()
            .find(|t| t.is("signed"))
            .unwrap();
        serde_json::from_str(&code.text).unwrap()
    };

    let (_, lean) = page(addr, &format!("/events/{}", id(REACTION))).await;
    let text = words(within(&lean, "main"));
    assert!(
        text.contains("content not kept for kind 7 (level lean)"),
        "{text}"
    );
    assert!(
        text.contains("this event cannot be served as a valid Nostr event"),
        "{text}"
    );
    let fields = signed(&lean);
    assert_eq!(fields.get("content"), None, "{fields}");
    assert_eq!(fields["tags"][0][1], id(NOTE));

    let (_, message) = page(addr, &format!("/events/{}", id(MESSAGE))).await;
    let text = words(within(&message, "main"));
    assert!(
        text.contains("Encrypted kind. The ciphertext is not kept (level lean)."),
        "{text}"
    );
    assert!(text.contains("BigBrotr never decrypts."), "{text}");
    assert!(
        text.contains(
            "Relays serve this kind only to the keys it names, so its absence cannot be shown."
        ),
        "{text}"
    );

    let target = format!("/events/{}", id(DELETED));
    let (_, deleted) = page(addr, &target).await;
    let text = words(within(&deleted, "deletion"));
    let request =
        "The author asked to delete this event on 2026-12-01 10:00:00 UTC (kind 5 event 0000…006c)";
    assert!(text.contains(request), "{text}");
    let link = format!("/events/{}", id(REQUEST));
    assert!(
        within(&deleted, "deletion")
            .iter()
            .any(|t| t.get("href") == Some(&link))
    );
    assert_eq!(signed(&deleted)["content"], "a mistake");
    let anonymous = get(addr, &target).await;
    assert_eq!(anonymous.status, 200, "{}", anonymous.text());
    let anonymous = tags(anonymous.text());
    assert_eq!(words(within(&anonymous, "deletion")), text);
    assert_eq!(signed(&anonymous), signed(&deleted));

    let (_, lowered) = page(addr, &format!("/events/{}", id(LOWERED))).await;
    let text = words(within(&lowered, "content"));
    assert!(
        text.contains("content not kept: the author asked to delete this event"),
        "{text}"
    );

    let target = format!("/events/{}", id(WRITTEN));
    let (cut, shown) = page(addr, &target).await;
    assert!(cut.body.len() < 100_000, "{}", cut.body.len());
    let content = |tags: &[Tag]| tags.iter().find(|t| t.is("content")).unwrap().text.clone();
    assert_eq!(content(&shown), format!("{}…", &long[..4_096]));
    let all = shown
        .iter()
        .find(|t| t.text == "Show all of the content")
        .unwrap();
    let (_, whole) = page(addr, all.get("href").unwrap().split('#').next().unwrap()).await;
    assert_eq!(content(&whole), long);
    assert_eq!(signed(&whole)["content"], long);
}

// Property (`web::one_url_per_thing`): every way to write the id of an event leads to one address, with the parameters
// kept, and a coordinate keeps its own, whose event is the current version. Source of truth: docs/spec/web.md#routes
// and NIP-19 (the example of its text gives the form, `bigbrotr_core::nip19` the encoding).
#[tokio::test]
async fn one_url_per_thing() {
    let db = story("mara", "a text").await;
    let pages = web::with_api(web::pages());
    let addr = start(app(&db).await, http::api(), pages).await;
    let (_, shown) = page(addr, &format!("/events/{}", id(NOTE))).await;
    let note = shown
        .iter()
        .find_map(|t| t.get("title").filter(|t| t.starts_with("note1")))
        .unwrap();
    let moved = asked(addr, &format!("/events/{note}?content=all"), OPS).await;
    assert_eq!(moved.status, 308);
    assert_eq!(
        moved.header("location"),
        Some(format!("/events/{}?content=all", id(NOTE)).as_str())
    );

    assert_eq!(ARTICLE, "a/b, c");
    let newer = format!("/events/30023:{AUTHOR}:a%2Fb,%20c");
    let (_, current) = page(addr, &newer).await;
    let text = words(within(&current, "main"));
    assert!(
        text.contains("This event is the current version of its coordinate"),
        "{text}"
    );
    assert!(text.contains("has 2 stored versions"), "{text}");
    assert!(text.contains("a second version"), "{text}");
    let current = format!("/v1/events/{}", id(VERSION));
    let json = page(addr, &newer).await.1;
    assert!(json.iter().any(|t| t.get("href") == Some(&current)));
    let (_, first) = page(addr, &format!("/events/{}", id(FIRST))).await;
    let text = words(within(&first, "main"));
    assert!(text.contains("Replaced by a newer version"), "{text}");
    let link = within(&first, "main")
        .iter()
        .find(|t| t.text == "the current version")
        .unwrap();
    assert_eq!(link.get("href"), Some(newer.as_str()));

    for (target, status) in [
        (format!("/events/{}", id(999)), 404),
        (format!("/events/{AUTHOR}x"), 400),
        (format!("/events/{}?content=1", id(NOTE)), 400),
        (format!("/events/{}?limit=5", id(NOTE)), 400),
        (format!("/events/{}?presence=gone", id(NOTE)), 400),
    ] {
        let answer = asked(addr, &target, OPS).await;
        assert_eq!(answer.status, status, "{target}");
        assert!(
            answer
                .header("content-type")
                .unwrap()
                .starts_with("text/html"),
            "{target}"
        );
    }
}
