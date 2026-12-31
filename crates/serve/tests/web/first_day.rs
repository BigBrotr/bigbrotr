//! An installation in its first hour (docs/spec/web.md#first-day): events of today, no closed day, a census that has
//! checked some relays, and what each page says of it, over a socket.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::panic::{AssertUnwindSafe, resume_unwind};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::RouteAccess;
use bigbrotr_core::policy::KindPolicy;
use bigbrotr_core::{KindRuns, Level, unix_ms};
use bigbrotr_serve::http::{self, App};
use bigbrotr_serve::settings::Surface;
use bigbrotr_serve::web;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::locator::Locator;
use bigbrotr_store::ops::text_index::TextIndex;
use bigbrotr_store::pg::rows::status_hour::Hour;
use bigbrotr_store::pg::rows::{governor, seen};
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::Lane;
use futures_util::FutureExt;
use serde_json::Value;

use crate::common::{
    Answer, HOUR, OPS, READ, access, app, asked, get, installation, private, query, query_storing,
    start, tick, visitor, without_postgres,
};
use crate::markup::{Tag, said, tags, within};
use crate::public::open;
use crate::recorded::{self, AUTHOR, D};
use crate::status::{ROLES, collect};
use crate::world::{R, candidates, ch, registry};

/// 2100-01-01 00:00:00 UTC, the date that somebody wrote into an event of today.
const AHEAD: u64 = 4_102_444_800;
/// The events of the first hour, and those among them of the kinds 0, 7, 1984 and 10002, one of each.
const EVENTS: u64 = 7;

/// The second `n` hours before now.
fn ago(n: u64) -> u64 {
    let now = u64::try_from(unix_ms(SystemTime::now()) / 1000).unwrap();
    now - n * 3_600
}

/// The words of `tags` with one space where the page has any.
fn words(tags: &[Tag]) -> String {
    said(tags).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Collect gives a sign of life now, with its numbers.
pub(crate) async fn collecting(db: &TempDb) {
    let mut row = tick();
    row.stages["collect"] = collect(unix_ms(row.at));
    governor::upsert(db.postgres(), &row).await.unwrap();
}

/// The first hour: a profile, a relay list, a reaction, two notes, one of them dated 2100, a report and an article draft.
pub(crate) async fn first_hour() -> TempDb {
    let db = TempDb::with_views().await;
    recorded::canon_loader(&db).await;
    let relay = |n: u32, health| R::active(n, &format!("wss://r{n}.example"), n, health);
    let relays = [
        relay(1, "up"),
        relay(2, "up"),
        relay(3, "down"),
        relay(4, "unknown"),
    ];
    registry(&db, &relays).await;
    candidates(&db, &["wss://waits.example"]).await;
    let checked = "INSERT INTO checks (type, host, relay, at, round, monitor, method, status) \
         SELECT 'open', number, number, now64(3), 1, 1, 1, 'ok' FROM numbers(1, 3)";
    ch(&db, checked).await;
    let list = "[['r', 'wss://r1.example'], ['r', 'wss://waits.example', 'write'], ['r', 'wss://r3.example', 'read']]";
    let events = [
        (1, 0, ago(1), "[]", r#"{"name":"mara","about":"first day"}"#),
        (2, 10_002, ago(1), list, ""),
        (3, 1, ago(1), "[['t', 'nostr']]", "a note of today"),
        (4, 1, AHEAD, "[]", "a note of 2100"),
        (5, 7, ago(1), "[]", "+"),
        (6, 1_984, ago(1), "[]", "a report"),
        (7, 30_024, ago(1), "[['d', 'x']]", "a draft"),
    ];
    let rows = events.map(|(n, kind, at, tags, content)| {
        format!(
            "({kind}, unhex('{AUTHOR}'), {at}, unhex('{}'), unhex(repeat('00', 64)), {tags}, '{content}', 9, 'full', {D})",
            recorded::id(n)
        )
    });
    let rows = rows.join(", ");
    let insert = "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins)";
    ch(&db, &format!("{insert} VALUES {rows}")).await;
    let log = format!(
        "INSERT INTO config_log (at, provenance, levels, since) VALUES ({}, 'all', '{{\"default\":\"full\"}}', 0)",
        u64::from(D) * 86_400
    );
    ch(&db, &log).await;
    let sighted = format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT created_at, id, 1, 'live', 0, now64(3), {D}, kind FROM events"
    );
    ch(&db, &sighted).await;
    recorded::located(&db).await;
    // the data are of this minute too: a page of months ends with the month of the data
    let written = "UPDATE batch SET w = $1";
    let now = SystemTime::now();
    db.postgres().execute(written, &[&now]).await.unwrap();

    collecting(&db).await;
    db.postgres()
        .batch_execute("DELETE FROM role_status WHERE role = 'census'")
        .await
        .unwrap();
    db.postgres().batch_execute(ROLES).await.unwrap();
    db.census_measures(SystemTime::now()).await;
    let hour = seen::Added {
        events: EVENTS,
        relays: vec![1],
        ins: D,
        at: SystemTime::now() - Duration::from_secs(3_600),
    };
    seen::add(db.postgres(), Lane::Live, &hour).await.unwrap();
    db
}

pub(crate) async fn serve(db: &TempDb) -> SocketAddr {
    let pages = web::with_api(web::pages());
    start(app(db).await, http::api(), pages).await
}

fn count(n: &serde_json::Value) -> String {
    bigbrotr_core::doc::thousands(n.as_u64().unwrap())
}

// Property (`web::first_hour_has_numbers`): in the first hour the home shows the events, their rate, the largest kinds,
// the relays in parts that add up, and how far the past is read, each number a field of the status document or of the
// counts of the relays, with the time since when; no page says that nothing was asked or seen when something was, and no
// word of the project stands on it. Source of truth: `/v1/status` and `/v1/relays/count` over the same socket, and the
// events written here.
#[tokio::test]
async fn first_hour_has_numbers() {
    let db = first_hour().await;
    let addr = serve(&db).await;
    let status = asked(addr, "/v1/status", OPS).await.ok();
    let relays = asked(addr, "/v1/relays/count?by=health", OPS).await.ok();
    let health = |word: &str| {
        let items = relays["items"].as_array().unwrap();
        let item = items.iter().find(|item| item["value"] == word);
        item.map_or(0, |item| item["relays"].as_u64().unwrap())
    };
    assert_eq!(status["seen"]["events"], EVENTS);
    let (up, down) = (health("up"), health("down"));
    let others = relays["total"].as_u64().unwrap() - up - down;
    assert_eq!((up, down, others), (2, 1, 1));
    let since = status["seen"]["since_ms"].as_i64().unwrap();
    let since = bigbrotr_core::time::created(u64::try_from(since / 1000).unwrap());
    let read = &status["roles"]["collect"]["relays"];
    // 18 with a live socket, one that connects and one that waits
    let collected = 20;
    for reader in ["visitor", "operator"] {
        let home = match reader {
            "visitor" => get(addr, "/").await,
            _ => asked(addr, "/", OPS).await,
        };
        assert_eq!(home.status, 200, "{}", home.text());
        let page = tags(home.text());
        let text = words(&page);
        for wanted in [
            format!("Events stored{}", count(&status["seen"]["events"])),
            // the day stands there when the first hour goes over a midnight
            format!("{} UTC", &since[11..16]),
            "6.4 new events a second now".to_owned(),
            format!("Relays up, now{up}"),
            format!(
                "of {}, {down} down, {others} not checked yet or not sure",
                count(&relays["total"])
            ),
            "kind 1 (short text note) 2".to_owned(),
            "kind 0 (user metadata) 1".to_owned(),
            format!(
                "The past: {} of {} relays done, {} begun",
                count(&read["history_done"]),
                collected,
                count(&read["history_begun"])
            ),
            "not yet numbers of the network".to_owned(),
        ] {
            assert!(text.contains(&wanted), "{reader}: {wanted}: {text}");
        }
        for foreign in ["insert day", "statistics job", "bigbrotr status", "1970"] {
            assert!(!text.contains(foreign), "{reader}: {foreign}: {text}");
        }
        let events = page.iter().find(|t| t.text == "Events" && t.name == "a");
        assert_eq!(events.unwrap().get("href"), Some("/events"), "{reader}");
    }
    // before the first count the page of the coverage says how far the past is read, and offers no filter of nothing
    let coverage = get(addr, "/coverage").await;
    let coverage = tags(coverage.text());
    let text = words(&coverage);
    let done = format!(
        "The past: {} of {collected} relays done, {} begun. This installation asks the others in turn.",
        count(&read["history_done"]),
        count(&read["history_begun"])
    );
    assert!(text.contains(&done), "{text}");
    assert!(
        !text.contains("No session") && !text.contains("No relay was asked"),
        "{text}"
    );
    assert!(!coverage.iter().any(|t| t.is("filters")), "{text}");
}

/// The labels and the numbers of the tiles of a page, in their order.
fn tiles(page: &[Tag]) -> Vec<(String, String)> {
    let of = |class: &str| -> Vec<String> {
        let mut found = Vec::new();
        for at in (0..page.len()).filter(|at| page[*at].is(class)) {
            let end = page[at..].iter().position(|tag| tag.name == "/p").unwrap();
            found.push(words(&page[at..at + end]));
        }
        found
    };
    of("fig-label").into_iter().zip(of("fig-num")).collect()
}

/// `/kinds` before the first counted month has the kinds that the home names, in their order and with the same numbers, then
/// the smaller ones, with what each kind is, and when the months come; a family leaves the others out.
async fn kinds_so_far(addr: SocketAddr) {
    let home = words(&tags(get(addr, "/").await.text()));
    let page = tags(get(addr, "/kinds").await.text());
    let text = words(&page);
    assert!(text.contains("The largest kinds so far"), "{text}");
    assert!(text.contains("are not counted yet."), "{text}");
    // so few are counted
    assert!(!text.contains("so far, about"), "{text}");
    // the numbers are of a time, and of a view that a reader can ask
    assert!(
        text.contains("data as of") && text.contains("bb.event"),
        "{text}"
    );
    let seen = crate::questions::rows(&page, "list");
    let row = |row: &Vec<String>| {
        let kind: Vec<&str> = row[0].split_whitespace().take(2).collect();
        (kind.join(" "), row[3].clone())
    };
    let all: Vec<(String, String)> = seen.iter().map(row).collect();
    let (_, named) = home.split_once("The largest kinds so far").unwrap();
    let mut from = 0;
    for (kind, events) in &all[..2] {
        let at = named[from..].find(&format!("{kind} "));
        from += at.unwrap_or_else(|| panic!("{kind}: {named}"));
        let own: String = named[from..].chars().take(80).collect();
        assert!(own.contains(events), "{kind} {events}: {own}");
    }
    // the catalogue of the questions has the first of them
    let stats = tags(get(addr, "/stats").await.text());
    let answer = crate::questions::answer_of(&stats, "Kinds: which are in use");
    let first = format!("{} has the most so far: {} event", seen[0][0], seen[0][3]);
    assert!(answer.starts_with(&first), "{answer}: {first}");
    let notes = tags(get(addr, "/kinds?family=note").await.text());
    let notes = crate::questions::rows(&notes, "list");
    assert!(notes.iter().all(|row| row[2] == "note"), "{notes:?}");
    assert_eq!(
        notes.len(),
        seen.iter().filter(|row| row[2] == "note").count()
    );
    // no event of it is stored
    let machine = words(&tags(get(addr, "/kinds?family=machine").await.text()));
    assert!(!machine.contains("The largest kinds so far"), "{machine}");
}

// Property (docs/spec/web.md#kinds): before the first counted month `/kinds` has its 35 largest kinds also where the record has
// more kinds than one question can name (1,000), as a whole network has them, and a family has its own ones. Source of
// truth: the rows written here, with two events of kind 1 and one of each other kind.
#[tokio::test]
async fn kinds_so_far_of_a_whole_network() {
    let db = first_hour().await;
    let many = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
         SELECT toUInt16(40000 + number), unhex('{AUTHOR}'), {at}, unhex(leftPad(hex(number + 1000), 64, '0')), \
                unhex(repeat('00', 64)), [], '', 0, 'full', {D} FROM numbers(1100)",
        at = ago(1),
    );
    ch(&db, &many).await;
    let addr = serve(&db).await;
    let home = get(addr, "/").await;
    assert_eq!(home.status, 200, "{}", home.text());
    let page = get(addr, "/kinds").await;
    assert_eq!(page.status, 200, "{}", page.text());
    let rows = crate::questions::rows(&tags(page.text()), "list");
    assert_eq!(rows.len(), 35, "{rows:?}");
    assert!(
        rows[0][0].starts_with("kind 1 ") && rows[0][3] == "2",
        "{rows:?}"
    );
    let notes = get(addr, "/kinds?family=note").await;
    assert_eq!(notes.status, 200, "{}", notes.text());
    let notes = crate::questions::rows(&tags(notes.text()), "list");
    assert!(
        !notes.is_empty() && notes.iter().all(|row| row[2] == "note"),
        "{notes:?}"
    );
}

// Property (`web::home_in_the_first_hour`): with no closed day the home has the new events by hour, those of the document of
// the hours with the hour of now, and says since when; the largest kinds with the same time, the relays that are up now, and
// the hour of the first statistics. Before the first row of an hour there is no empty chart. Source of truth:
// `/v1/status/hours`, `/v1/status` and `/v1/stats` over the same socket, and the rows written here.
#[tokio::test]
async fn home_in_the_first_hour() {
    in_one_hour(in_the_first_hour).await;
}

async fn in_the_first_hour() {
    let db = first_hour().await;
    let addr = serve(&db).await;
    let text = words(&tags(get(addr, "/").await.text()));
    assert!(!text.contains("New events by hour"), "{text}");

    // the record began now, so its first day is counted in the coming night
    ch(&db, "TRUNCATE TABLE config_log").await;
    let began = r#"INSERT INTO config_log (at, provenance, levels, since) VALUES (now64(3), 'all', '{"default":"full"}', 0)"#;
    ch(&db, began).await;
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    for (ago, events) in [(2, 1), (1, 3), (0, 5)] {
        let hour = Hour {
            at: SystemTime::now() - Duration::from_secs(ago * 3_600),
            tables: 1_000,
            disk_free: None,
            memory: None,
            events: Some(events),
            delay_ms: None,
        };
        assert!(c.put_hour(&hour).await.unwrap());
    }
    let hours = asked(addr, "/v1/status/hours", OPS).await.ok();
    let status = asked(addr, "/v1/status", OPS).await.ok();
    let first = asked(addr, "/v1/stats", OPS).await.ok()["first_count"]["at_ms"].clone();
    let moment = |ms: &serde_json::Value| {
        let s = ms.as_i64().unwrap() / 1000;
        bigbrotr_core::time::created(u64::try_from(s).unwrap())
    };
    let since = &moment(&status["seen"]["since_ms"])[11..16].to_owned();
    let events: Vec<&serde_json::Value> = hours["items"].as_array().unwrap().iter().collect();
    let events: Vec<String> = events
        .iter()
        .filter_map(|item| item["events"].as_u64())
        .map(bigbrotr_core::doc::thousands)
        .collect();
    assert_eq!(events[..2], ["2", "2"], "{hours}");
    kinds_so_far(addr).await;
    for is_operator in [false, true] {
        let home = match is_operator {
            true => asked(addr, "/", OPS).await,
            false => get(addr, "/").await,
        };
        let page = tags(home.text());
        let text = words(&page);
        for wanted in [
            "New events by hour, since".to_owned(),
            "The largest kinds so far, since".to_owned(),
            // the day stands before it when the first hour goes over a midnight
            format!("{since} UTC"),
            "Relays up, now".to_owned(),
            format!(
                "come back at {} UTC",
                moment(&first)[..16].replace('T', " ")
            ),
        ] {
            assert!(text.contains(&wanted), "{wanted}: {text}");
        }
        let chart = words(within(&page, "hours"));
        assert!(chart.contains(&format!("{since} UTC")), "{chart}");
        let rows = crate::questions::rows(&page, "nums-events");
        let shown: Vec<&String> = rows
            .iter()
            .map(|row| &row[1])
            .filter(|cell| !cell.contains("not"))
            .collect();
        assert_eq!(shown, events.iter().collect::<Vec<_>>(), "{rows:?}");
        let json = page
            .iter()
            .any(|tag| tag.get("href") == Some("/v1/status/hours"));
        assert_eq!(json, is_operator);
    }
}

/// `test`, and once more when it is red and the UTC hour turned while it ran: its rows are of the hour in which it began,
/// and a page read after the turn is of the next one.
pub(crate) async fn in_one_hour(test: impl AsyncFn()) {
    let hour = || unix_ms(SystemTime::now()).div_euclid(3_600_000);
    let began = hour();
    if let Err(red) = AssertUnwindSafe(test()).catch_unwind().await {
        if hour() == began {
            resume_unwind(red);
        }
        test().await;
    }
}

/// The row of the hour `ago` hours before now, with the count of `events`.
pub(crate) async fn hour(db: &TempDb, ago: u64, events: Option<u64>) {
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let hour = Hour {
        at: SystemTime::now() - Duration::from_secs(ago * 3_600),
        tables: 1_000,
        disk_free: None,
        memory: None,
        events,
        delay_ms: None,
    };
    assert!(c.put_hour(&hour).await.unwrap());
}

/// The events by hour that the home shows.
fn by_hour(page: &[Tag]) -> Vec<String> {
    let rows = crate::questions::rows(page, "nums-events");
    rows.into_iter().map(|row| row[1].clone()).collect()
}

// Property (`web::home_in_the_first_hour`): the first tick of maintain is before the first epoch of collect, so the row of
// the first hour has no count, and the home has the events of that hour all the same: in it, and in the one after it. The
// hours before the first event are no column, and an installation of some hours does not say "the last 24 hours". Source of
// truth: the first rows of an installation of 28 December 2026 (09:13:49 with no count, the first epoch at 09:13:51), and
// the counts here.
#[tokio::test]
async fn home_from_the_first_minute() {
    in_one_hour(from_the_first_minute).await;
}

async fn from_the_first_minute() {
    let db = first_hour().await;
    let since = "UPDATE seen SET since = $1";
    let now = SystemTime::now();
    db.postgres().execute(since, &[&now]).await.unwrap();
    hour(&db, 0, None).await;
    let addr = serve(&db).await;
    let page = tags(get(addr, "/").await.text());
    let text = words(&page);
    assert!(text.contains("New events by hour, since"), "{text}");
    assert_eq!(by_hour(&page), ["7"], "{text}");

    // maintain ran three hours before collect gave the first event
    for ago in [3, 2, 1] {
        hour(&db, ago, None).await;
    }
    let page = tags(get(addr, "/").await.text());
    assert_eq!(by_hour(&page), ["7"], "{}", words(&page));

    let db = first_hour().await;
    hour(&db, 1, None).await;
    hour(&db, 0, Some(5)).await;
    let addr = serve(&db).await;
    let page = tags(get(addr, "/").await.text());
    assert_eq!(by_hour(&page), ["5", "2"], "{}", words(&page));

    // the first row is of the hour after the first event
    let db = first_hour().await;
    hour(&db, 0, Some(5)).await;
    let addr = serve(&db).await;
    let page = tags(get(addr, "/").await.text());
    let text = words(within(&page, "hours"));
    assert_eq!(by_hour(&page), ["2"], "{text}");
    assert!(!text.contains("the last 24 hours"), "{text}");
}

// Property (`web::a_first_count_in_doubt_is_said`): the days that ended have no number yet. Each document and each page says
// that they are being counted when maintain says that no count failed; that nothing is counted when it does not run; and that
// nobody knows it, with the cause, while maintain has not read the state of its jobs and while PostgreSQL is gone. Source of
// truth: docs/spec/api.md#first-count, and what the test does to each of the two.
#[tokio::test]
async fn a_first_count_in_doubt_is_said() {
    let db = first_hour().await;
    collecting(&db).await;
    let addr = serve(&db).await;
    const DOUBT: &str = "are not counted yet, and it is not known now whether their count failed";
    let every = [
        (None, "being counted now".to_owned()),
        (
            Some("not_measured"),
            "aintain does not run, so nothing is counted now".to_owned(),
        ),
        (
            Some("not_yet"),
            format!("{DOUBT}: maintain has not read the state of its jobs yet"),
        ),
        (
            Some("not_read"),
            format!("{DOUBT}: PostgreSQL does not answer"),
        ),
    ];
    let says = async |word: Option<&str>, documents: &[&str], pages: &[&str]| {
        let (_, own) = every.iter().find(|(of, _)| *of == word).unwrap();
        for target in documents {
            let doc: Value = serde_json::from_str(asked(addr, target, OPS).await.text()).unwrap();
            let first = &doc["first_count"];
            assert!(first.is_object(), "{target}: {doc}");
            assert_eq!(first["at_ms"], Value::Null, "{target}: {first}");
            assert_eq!(first["failed"], Value::Null, "{target}: {first}");
            let said = first["missing"].get("failed").and_then(Value::as_str);
            assert_eq!(said, word, "{target}: {first}");
            if let Some(detail) = doc["detail"].as_str() {
                assert!(detail.contains(own), "{target}: {detail}");
            }
        }
        for target in pages {
            let page = tags(asked(addr, target, OPS).await.text());
            let text = words(within(&page, "main"));
            for (_, of) in &every {
                assert_eq!(text.contains(of), of == own, "{target}: {of}: {text}");
            }
        }
    };
    let (documents, pages) = (
        ["/v1/stats/events", "/v1/stats", "/v1/coverage"],
        ["/stats/events", "/stats", "/"],
    );
    says(Some("not_yet"), &documents, &pages).await;
    for (now, word) in [
        ("fields = fields || '{\"failed\": []}'", None),
        ("state = 'stopped'", Some("not_measured")),
    ] {
        let sql = format!("UPDATE role_status SET {now} WHERE role = 'maintain'");
        db.postgres().batch_execute(&sql).await.unwrap();
        says(word, &documents, &pages).await;
    }
    // the others need PostgreSQL for more than this
    without_postgres(&db).await;
    says(Some("not_read"), &documents[..1], &pages[..1]).await;
}

// Property (`web::a_shared_reason_is_said_once`): before the first count the catalogue says once when that is, and once that
// the number of a month comes after its end; a row has the word of its case, and no sentence that stands over it. Source of
// truth: the first count of `/v1/stats` over the same socket, docs/spec/web.md#stats-index.
#[tokio::test]
async fn the_catalogue_says_a_shared_reason_once() {
    let db = first_hour().await;
    collecting(&db).await;
    // it began today: the first full day has not ended
    ch(&db, "TRUNCATE TABLE config_log").await;
    let began = r#"INSERT INTO config_log (at, provenance, levels, since) VALUES (now64(3), 'all', '{"default":"full"}', 0)"#;
    ch(&db, began).await;
    let addr = serve(&db).await;
    let first = asked(addr, "/v1/stats", OPS).await.ok()["first_count"]["at_ms"].clone();
    let first =
        bigbrotr_core::time::created(u64::try_from(first.as_i64().unwrap() / 1000).unwrap());
    let page = tags(asked(addr, "/stats", OPS).await.text());
    let text = words(within(&page, "main"));
    // no number yet, so no table of the numbers
    assert!(page.iter().all(|tag| tag.get("id") != Some("numbers")));
    let first = format!("{} {} UTC", &first[..10], &first[11..16]);
    for once in [
        &*format!("The first full day is counted at {first}"),
        "a month is counted after its end",
    ] {
        assert_eq!(text.matches(once).count(), 1, "{once}: {text}");
    }
    assert!(!text.contains("counted once a day"), "{text}");
    let rows = crate::questions::rows(&page, "questions");
    let with = |now: &str| {
        let own = rows.iter().filter_map(|row| row.get(1));
        own.filter(|own| *own == now).count()
    };
    // an answer of a month, of a day, or of one relay
    assert!(with("not counted yet") > 11, "{rows:?}");
}

// Property (`web::home_by_shape`): each installation opens with the number of what it does: one that only checks relays with
// those that are up of all that it knows and their last days, one that holds imports with the events imported, an ordinary
// one with the events; and no tile says 0 for a thing that the installation does not do. Source of truth: the documents of
// the counts over the same socket, the rows written here, and docs/spec/web.md#home.
#[tokio::test]
async fn home_by_shape() {
    let ordinary = first_hour().await;
    let page = tags(asked(serve(&ordinary).await, "/", OPS).await.text());
    let own = tiles(&page);
    let events = ("Events stored".to_owned(), count(&EVENTS.into()));
    assert_eq!(
        (&own[0], &*own[1].0),
        (&events, "Relays up, now"),
        "{own:?}"
    );

    let skips = async |db: &TempDb| {
        let store = db.store_as(&db.reader().await).await;
        let core = query_storing(db, store, KindPolicy::all(Level::Skip)).await;
        let pages = web::with_api(web::pages());
        start(private(db, core).await, http::api(), pages).await
    };

    // the census alone: the same relays, of which collect reads none
    let census = first_hour().await;
    let nothing = "DELETE FROM seen";
    census.postgres().batch_execute(nothing).await.unwrap();
    for table in ["events", "sightings"] {
        ch(&census, &format!("TRUNCATE TABLE {table}")).await;
    }
    let answered = "INSERT INTO headline_log (insert_day, name, start, value, relays_covered, relays_collected, low_coverage, at) \
         SELECT toDate(now()) - 1, 'relays_answered', toDate(now()) - 1 - number, 2 + number, 0, 0, 0, now64(3) FROM numbers(3)";
    ch(&census, answered).await;
    let addr = skips(&census).await;
    let page = tags(asked(addr, "/", OPS).await.text());
    let (own, text) = (tiles(&page), words(&page));
    let counts = "/v1/relays/count?by=health&scope=known";
    let doc = asked(addr, counts, OPS).await.ok();
    assert_eq!(
        own,
        [("Relays up, now".to_owned(), "2".to_owned())],
        "{text}"
    );
    // one of them is not checked yet, so not all are "checked by the census"
    let of = format!(
        "of {} known, 1 down, 1 not checked yet or not sure",
        count(&doc["total"])
    );
    assert!(text.contains(&of), "{of}: {text}");
    assert!(text.contains("checked by the census"), "{text}");
    assert!(page.iter().any(|tag| tag.get("href") == Some(counts)));
    let link = page
        .iter()
        .find(|tag| tag.get("href") == Some("/relays?health=up&scope=known"));
    assert!(link.is_some(), "{text}");
    // the log has no coverage of what the census counts, and so no day has the mark of a low one
    let days = crate::questions::rows(&page, "nums-relays-answered");
    assert!(!format!("{days:?}").contains("low coverage"), "{days:?}");
    let days: Vec<&str> = days.iter().map(|row| &*row[1]).collect();
    assert_eq!(days, ["4", "3", "2"], "{text}");
    for absent in ["Events stored", "Events seen", "0 events", "New events"] {
        assert!(!text.contains(absent), "{absent}: {text}");
    }
    // the place Events stays closed with the days of the census there, and the source of these days is named
    let place = page.iter().find(|t| t.text == "Events" && t.name == "a");
    assert_eq!(place.unwrap().get("aria-disabled"), Some("true"), "{text}");
    assert!(text.contains("bigbrotr.headline_log"), "{text}");
    assert!(!text.contains("bb.event"), "{text}");

    // a record of imports alone
    let imports = TempDb::with_views().await;
    recorded::canon_loader(&imports).await;
    recorded::events(&imports, 3).await;
    governor::upsert(imports.postgres(), &tick()).await.unwrap();
    let job = r#"DELETE FROM batch; DELETE FROM seen; INSERT INTO job (name, state, checkpoint) VALUES
        ('import:1', 'done', '{"started_ms": 1, "events": {"new": 3}, "new_before": 0}')"#;
    imports.postgres().batch_execute(job).await.unwrap();
    let page = tags(asked(skips(&imports).await, "/", OPS).await.text());
    let (own, text) = (tiles(&page), words(&page));
    assert_eq!(
        own,
        [("Events imported".to_owned(), "3".to_owned())],
        "{text}"
    );
    assert!(
        text.contains("asks no relay: it shows what was imported"),
        "{text}"
    );
    // collect is to run, and every event so far came by import
    let page = tags(asked(serve(&imports).await, "/", OPS).await.text());
    let own = tiles(&page);
    assert_eq!(
        own,
        [("Events imported".to_owned(), "3".to_owned())],
        "{}",
        words(&page)
    );
}

// Property (`web::author_of_today_has_a_name`): the page of an author whose events all came today, with no closed day,
// has the name and the relay list, says that the counts come later, and never that something was not seen. Source of
// truth: the events written here.
#[tokio::test]
async fn author_of_today_has_a_name() {
    let db = first_hour().await;
    let addr = serve(&db).await;
    let moved = get(addr, &format!("/authors/{AUTHOR}")).await;
    let path = moved.header("location").unwrap().to_owned();
    let answer = get(addr, &path).await;
    assert_eq!(answer.status, 200, "{}", answer.text());
    let page = tags(answer.text());
    let text = words(&page);
    for wanted in [
        "mara",
        "first day",
        // r3 is a read relay
        "2 write relays declared",
        "7 events seen",
        "Not here: the kinds of its events, the relays that had its events, the relays of each of its events, \
         its followers and other counts, the followers that it gained and lost (not counted yet). They",
    ] {
        assert!(text.contains(wanted), "{wanted}: {text}");
    }
    let declared = words(within(&page, "declared"));
    for relay in ["r1.example", "waits.example", "r3.example"] {
        assert!(declared.contains(relay), "{relay}: {declared}");
    }
    for false_words in [
        "was seen here",
        "no name stored",
        "No profile",
        "No relay list",
        "not measured",
    ] {
        assert!(!text.contains(false_words), "{false_words}: {text}");
    }
    // the months and the events stand before every other part
    let blocks: Vec<&str> = page
        .iter()
        .filter(|t| t.is("block"))
        .filter_map(|t| t.get("id"))
        .collect();
    assert_eq!(blocks[..2], ["activity", "latest"], "{blocks:?}");
    let doc = asked(addr, &format!("/v1{path}"), OPS).await.ok();
    assert_eq!(doc["missing"]["kinds"], "not_yet", "{doc}");
    assert_eq!(doc["relay_list"][0]["reason"], "not_yet", "{doc}");
}

/// What `doc` says that it lacks: the path of each null and of each empty list, and each word of `missing`.
fn lacks(doc: &Value) -> BTreeSet<String> {
    fn add(value: &Value, at: &str, out: &mut BTreeSet<String>) {
        match value {
            Value::Null => {
                out.insert(at.to_owned());
            }
            Value::String(word) if at.contains("/missing/") => {
                out.insert(format!("{at}: {word}"));
            }
            Value::Array(items) if items.is_empty() => {
                out.insert(format!("{at}[]"));
            }
            Value::Array(items) => {
                let at = format!("{at}[]");
                items.iter().for_each(|item| add(item, &at, out));
            }
            Value::Object(fields) => {
                let of = |(name, value)| add(value, &format!("{at}/{name}"), out);
                fields.iter().for_each(of);
            }
            _ => {}
        }
    }
    let mut out = BTreeSet::new();
    add(doc, "", &mut out);
    out
}

/// The texts of the page that have a number, each with how many times it is there. Each number is `#`: two reads of one
/// page are some moments apart.
fn numbers(answer: &Answer) -> BTreeMap<String, usize> {
    let page = tags(answer.text());
    let mut out = BTreeMap::new();
    for tag in within(&page, "main") {
        let has_digit = |part: &&str| part.contains(|c: char| c.is_ascii_digit());
        let parts = tag
            .text
            .split(|c: char| !c.is_ascii_digit() && !",.:-".contains(c));
        let mut text = tag.text.clone();
        for number in parts.filter(has_digit) {
            text = text.replacen(number, "#", 1);
        }
        if text.contains('#') {
            *out.entry(text.trim().to_owned()).or_default() += 1;
        }
    }
    out
}

/// What the answer without a token lacks and the one with it has: of a page the texts with a number, of a document the
/// values. The rows that an answer cost are no fact of it, and never told to a visitor (docs/spec/api.md#cost). A refusal
/// has no fact but its status, and the id of its request is another each time.
fn missed(read: &Answer, visitor: &Answer) -> Vec<String> {
    if read.status != 200 {
        return Vec::new();
    }
    let kind = read.header("content-type").unwrap_or_default();
    if kind.starts_with("text/html") {
        let has = numbers(visitor);
        let of = |text: &String| has.get(text).copied().unwrap_or(0);
        let read = numbers(read).into_iter();
        return read
            .filter(|(text, n)| of(text) < *n)
            .map(|(text, _)| text)
            .collect();
    }
    if !kind.contains("json") {
        return Vec::new();
    }
    let mut lacks_too = lacks(&read.json());
    lacks_too.insert("/cost/rows".to_owned());
    lacks(&visitor.json())
        .difference(&lacks_too)
        .cloned()
        .collect()
}

// Property (`web::a_visitor_misses_no_number`): before the first closed day each page and each resource of the build has for
// a reader without a token, who reads as `reader_public`, what it has with a token of the scope `read`: the same status,
// 200 for a page, each text with a number, and no field that lacks its value for the visitor alone. The number of the
// sightings is the same, those of the restricted kinds with it, also where it is the most that it can be. The engine
// refuses no statement of that reader for a setting or a grant, also where the answer hides it. Source of truth: the
// routes that the build mounts, the answers with a token, the rows written here, and `system.query_log`.
#[tokio::test]
async fn a_visitor_misses_no_number() {
    let db = first_hour().await;
    let sighted =
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind)";
    let message = format!(
        "{sighted} VALUES ({}, unhex('{}'), 1, 'live', 0, now64(3), {D}, 4)",
        ago(1),
        recorded::id(9)
    );
    ch(&db, &message).await;
    let addr = open(&db).await;
    let both_say = async |line: &str| {
        for token in [Some(READ), None] {
            let mut said = String::new();
            // a stall of the shared engine takes a number that has seconds to come: the next read has it
            for _ in 0..5 {
                let home = match token {
                    Some(token) => asked(addr, "/", token).await,
                    None => get(addr, "/").await,
                };
                said = words(within(&tags(home.text()), "main"));
                if said.contains(line) {
                    break;
                }
            }
            assert!(said.contains(line), "{token:?} {line}: {said}");
        }
    };
    both_say("on relays: 8 sightings").await;
    let home = asked(addr, "/", READ).await;
    let home = tags(home.text());
    let mut files = home.iter().filter_map(|t| t.get("href"));
    let file = files.find(|href| href.starts_with("/static/")).unwrap();

    let (mut pages, mut differ) = (0, Vec::new());
    for (path, access) in bigbrotr_serve::marks(&[Surface::Api, Surface::Web]) {
        if access == RouteAccess::Ops {
            continue;
        }
        let mut target = path
            .replace("{relay}", "wss/r1.example")
            .replace("{pubkey}", AUTHOR)
            .replace("{kind}", "1")
            .replace("{id}", &recorded::id(3))
            .replace("{sha256}", &recorded::id(3))
            .replace("/static/{build}/{*file}", file);
        // the one page that opens on another view without a token (docs/spec/web.md#relay-list)
        if target == "/relays" {
            target += "?view=collection";
        }
        assert!(!target.contains('{'), "a value for a part of {path}");
        let ask = async |target: &str| (asked(addr, target, READ).await, get(addr, target).await);
        let (mut read, mut visitor) = ask(&target).await;
        // the page of a key stands at its npub
        let place = read.header("location").filter(|to| to.starts_with('/'));
        if let Some(place) = place.map(str::to_owned) {
            target = place;
            (read, visitor) = ask(&target).await;
        }
        for _ in 0..5 {
            if missed(&read, &visitor).is_empty() {
                break;
            }
            (read, visitor) = ask(&target).await;
        }
        // a route that takes a form alone has no page of its own
        let is_page =
            read.status != 405 && web::pages().marks().iter().any(|(page, _)| *page == path);
        let is_same = visitor.status == read.status && (!is_page || read.status == 200);
        let missed = missed(&read, &visitor);
        if !is_same || !missed.is_empty() {
            let statuses = (read.status, visitor.status);
            differ.push(format!(
                "{target}: {statuses:?}, not without a token: {missed:?}"
            ));
        }
        pages += usize::from(is_page);
    }
    assert!(pages > 10, "{pages}");
    assert!(differ.is_empty(), "{differ:#?}");
    // more rows than a read of each pair takes
    let many = "SELECT 1700000000 + number % 50, toFixedString(toString(number), 32), 1, 'live', 0, now64(3), 1, 1 \
                FROM numbers(2000000)";
    ch(&db, &format!("{sighted} {many}")).await;
    both_say("on relays: at most 2,000,008 sightings").await;

    let visitor = db.reader_public().await;
    let sql = format!(
        "SELECT concat(exception, query) FROM system.query_log WHERE event_date >= today() - 1 \
         AND current_database = ? AND user = '{visitor}' AND exception_code IN (164, 497)"
    );
    assert_eq!(db.query_log::<String>(&sql, 0).await, [""; 0]);
}

/// The ids of the rows of a list.
fn rows(page: &[Tag]) -> Vec<String> {
    let links = within(page, "list").iter().filter_map(|t| t.get("href"));
    links
        .filter_map(|href| href.strip_prefix("/events/"))
        .map(str::to_owned)
        .collect()
}

// Property (`web::list_ends_at_now`): an event of the year 2100 is on no page of the newest events; a line counts it, and
// its link shows it alone. The document that the page names has the rows of the page, and the next page goes on after
// them. The list with no filter has the number of the status document. Source of truth: the events written here.
#[tokio::test]
async fn list_ends_at_now() {
    let db = first_hour().await;
    let addr = serve(&db).await;
    let page = |answer: crate::common::Answer| {
        assert_eq!(answer.status, 200, "{}", answer.text());
        tags(answer.text())
    };
    let ahead = recorded::id(4);
    let all = page(get(addr, "/events").await);
    let shown = rows(&all);
    assert_eq!(shown.len(), 6, "{shown:?}");
    assert!(!shown.contains(&ahead), "{shown:?}");
    let text = words(within(&all, "list"));
    let total =
        "6 events, stored here so far; no relay was read for this time 1 event is dated later";
    assert!(text.contains(total), "{text}");
    assert!(text.contains("1 event is dated later than"), "{text}");
    let link = all.iter().find(|t| t.text == "show it").unwrap();
    let later = page(get(addr, link.get("href").unwrap()).await);
    assert_eq!(rows(&later), std::slice::from_ref(&ahead));

    let first = page(get(addr, "/events?limit=2").await);
    let text = words(within(&first, "list"));
    assert!(text.contains("7 events stored so far"), "{text}");
    let mut links = first.iter().filter_map(|t| t.get("href"));
    let json = links.find(|href| href.starts_with("/v1/events?"));
    let doc = asked(addr, json.unwrap(), OPS).await.ok();
    let ids = doc["items"].as_array().unwrap().iter();
    let ids: Vec<&str> = ids.map(|i| i["event"]["id"].as_str().unwrap()).collect();
    assert_eq!(rows(&first), ids);
    let mut walked = rows(&first);
    let mut at = first;
    while let Some(next) = at.iter().find(|t| t.text == "Next page") {
        at = page(get(addr, next.get("href").unwrap()).await);
        walked.extend(rows(&at));
    }
    assert_eq!(walked, shown);

    // a filter that says its own end, or names its event, has the one of 2100
    for query in [
        "until=2100-01-01".to_owned(),
        format!("ids={ahead}"),
        "since=2100-01-01".to_owned(),
        "sort=arrived_ms".to_owned(),
    ] {
        let list = page(get(addr, &format!("/events?{query}")).await);
        assert!(rows(&list).contains(&ahead), "{query}");
        assert!(!words(&list).contains("dated later than"), "{query}");
    }
    let one = page(get(addr, &format!("/events/{ahead}")).await);
    let text = words(&one);
    assert!(
        text.contains("after we first saw it") && !text.contains('−'),
        "{text}"
    );
    // the axis of the chart is the time after the date
    assert!(!one.iter().any(|t| t.get("id") == Some("arrivals")));
}

// Property: an event that its author dated 14 minutes ahead is on no page of the newest events, with a filter and with
// none, nor of a search: the list starts at now, one line says how many are dated later, and its link shows them. The
// JSON API has them first, as before. Source of truth: the events written here, and docs/spec/api.md#newest for the API.
#[tokio::test]
async fn a_clock_ahead_is_not_first() {
    let db = first_hour().await;
    let index = TextIndex::of(db.store()).await.unwrap();
    index.on(&KindRuns::all()).await.unwrap();
    let ahead: Vec<String> = (8..=10).map(recorded::id).collect();
    let at = ago(0) + 14 * 60;
    let rows_of = |n: u32, at: u64| {
        let id = recorded::id(n);
        format!(
            "(1, unhex('{AUTHOR}'), {at}, unhex('{id}'), unhex(repeat('00', 64)), [], 'comes from tomorrow', 19, 'full', {D})"
        )
    };
    let mut values: Vec<String> = (8..=10).map(|n| rows_of(n, at)).collect();
    values.push(rows_of(11, ago(1)));
    let insert = "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                  SETTINGS exclude_materialize_skip_indexes_on_insert = '' VALUES";
    ch(&db, &format!("{insert} {}", values.join(", "))).await;
    testkit::locate(
        db.store(),
        &[Locator::IdIndex, Locator::ByTime, Locator::ByAuthor],
        "1",
    )
    .await;
    let ready = r#"UPDATE role_status SET fields = coalesce(fields, '{}') ||
        '{"text_index": {"state": "ready", "progress": 100, "kinds": [[0, 65535]], "stop": null}}' WHERE role = 'maintain'"#;
    assert_eq!(db.postgres().execute(ready, &[]).await.unwrap(), 1);
    let addr = serve(&db).await;
    let page = async |path: &str| {
        let answer = asked(addr, path, OPS).await;
        assert_eq!(answer.status, 200, "{path}: {}", answer.text());
        tags(answer.text())
    };
    let own = recorded::id(11);
    for (query, later) in [("", 4), ("kinds=1", 4), ("search=tomorrow", 3)] {
        let list = page(&format!("/events?{query}")).await;
        let shown = rows(&list);
        assert!(shown.contains(&own), "{query}: {shown:?}");
        assert!(
            !shown.iter().any(|id| ahead.contains(id)),
            "{query}: {shown:?}"
        );
        let text = words(within(&list, "list"));
        let says = format!("{later} events are dated later than");
        assert!(text.contains(&says), "{query}: {text}");
        let link = list.iter().find(|t| t.text == "show them").unwrap();
        let shown = rows(&page(link.get("href").unwrap()).await);
        assert!(
            ahead.iter().all(|id| shown.contains(id)),
            "{query}: {shown:?}"
        );
    }
    let doc = asked(addr, "/v1/events?kinds=1&limit=3", OPS).await.ok();
    let ids = doc["items"].as_array().unwrap().iter();
    let ids: Vec<&str> = ids.map(|i| i["event"]["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ahead);
}

// Property: before the first check of a relay has ended, the map says that the addresses and the CDN are not checked
// yet, and the document of the count has null for them, never 0. A relay whose check has ended gives numbers. Source of
// truth: the rows of `checks` written here.
#[tokio::test]
async fn an_unchecked_map_has_no_zero() {
    let db = first_hour().await;
    for table in ["checks", "check_day"] {
        ch(&db, &format!("TRUNCATE TABLE {table}")).await;
    }
    let addr = serve(&db).await;
    let counts = async || {
        let doc = asked(addr, "/v1/relays/count?by=network&scope=known", OPS)
            .await
            .ok();
        let item = &doc["items"][0];
        let of = |v: &serde_json::Value| (v["addresses"].clone(), v["addresses_cdn"].clone());
        assert_eq!((&doc["total"], &item["relays"]), (&4.into(), &4.into()));
        (of(&doc), of(item))
    };
    let map = async || {
        let answer = asked(addr, "/map?scope=known", OPS).await;
        assert_eq!(answer.status, 200, "{}", answer.text());
        words(&tags(answer.text()))
    };
    let none = || (serde_json::Value::Null, serde_json::Value::Null);
    assert_eq!(counts().await, (none(), none()));
    let text = map().await;
    assert!(
        text.contains("4 known relaysnot checked yet on which addresses"),
        "{text}"
    );
    assert!(
        !text.contains("0 addresses") && !text.contains("0 behind"),
        "{text}"
    );
    assert!(text.contains("clearnet4––"), "{text}");

    let checked = "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, ip) \
         VALUES ('open', 1, 1, now64(3), 1, 1, 1, 'ok', toIPv6('192.0.2.1'))";
    ch(&db, checked).await;
    let one = || (1.into(), 0.into());
    assert_eq!(counts().await, (one(), one()));
    let text = map().await;
    assert!(
        text.contains("4 known relays1 address0 behind a CDN"),
        "{text}"
    );
}

// Property: an installation with no event says so, with no zero and no closed door; one that holds imports only names
// what it holds. Source of truth: docs/spec/web.md#first-day over an empty pair of databases.
#[tokio::test]
async fn nothing_is_no_zero() {
    let db = TempDb::with_views().await;
    recorded::canon_loader(&db).await;
    let addr = serve(&db).await;
    // collect has no row yet: no status, and still a page
    for home in [get(addr, "/").await, asked(addr, "/", OPS).await] {
        assert_eq!(home.status, 200, "{}", home.text());
        assert!(!home.text().contains("1970"), "{}", home.text());
    }
    governor::upsert(db.postgres(), &tick()).await.unwrap();
    let home = get(addr, "/").await;
    assert_eq!(home.status, 200, "{}", home.text());
    let page = tags(home.text());
    let text = words(&page);
    assert!(text.contains("No event is stored yet"), "{text}");
    for absent in ["Events stored", "Relays up", "largest kinds", "1970"] {
        assert!(!text.contains(absent), "{absent}: {text}");
    }
    let events = page.iter().find(|t| t.text == "Events" && t.name == "a");
    assert_eq!(events.unwrap().get("aria-disabled"), Some("true"));
    let list = get(addr, "/events").await;
    let text = words(within(&tags(list.text()), "list"));
    assert!(text.contains("No event is stored here."), "{text}");

    recorded::events(&db, 3).await;
    let page = tags(get(addr, "/").await.text());
    let events = page.iter().find(|t| t.text == "Events" && t.name == "a");
    assert_eq!(events.unwrap().get("href"), Some("/events"));
    let text = words(&page);
    assert!(text.contains("kind 1 (short text note) 3"), "{text}");
    assert!(!text.contains("No event is stored yet"), "{text}");
}

// Property: the first page of a new installation in public mode answers a visitor, who reads as `reader_public` with its
// profile: before collect has written anything, and after its first row, while maintain has yet to repair the locators,
// whose days it marks at its first start. Source of truth: a record as `migrate` and the first tick of maintain leave it.
#[tokio::test]
async fn visitor_of_a_new_installation() {
    let db = TempDb::with_views().await;
    let operator = query(&db, &db.reader().await).await;
    let anonymous = query(&db, &visitor(&db).await).await;
    let about = installation(&db.postgres_url()).await;
    let app = App::public(access(), operator, anonymous, about).limited(HOUR);
    let pages = web::with_api(web::pages());
    let addr = start(Arc::new(app), http::api(), pages).await;
    for path in ["/", "/events", "/coverage", "/about"] {
        let page = get(addr, path).await;
        assert_eq!(page.status, 200, "{path}: {}", page.text());
    }
    governor::upsert(db.postgres(), &tick()).await.unwrap();
    for locator in [
        Locator::IdIndex,
        Locator::Tags,
        Locator::ByTime,
        Locator::ByAuthor,
    ] {
        testkit::is_whole(db.postgres(), locator, false).await;
    }
    let home = get(addr, "/").await;
    assert_eq!(home.status, 200, "{}", home.text());
}

// Property: an installation that reads no relay says so on each page that would count something of one, and promises no
// time for a number that never comes: one that holds the events of an import, and one that runs only the census. Source
// of truth: docs/spec/web.md#states ("Monitor only", "Imported data only") over the rows written here.
#[tokio::test]
async fn reads_no_relay() {
    let db = TempDb::with_views().await;
    recorded::canon_loader(&db).await;
    recorded::events(&db, 3).await;
    let client = db.postgres();
    client.batch_execute("DELETE FROM batch").await.unwrap();
    let store = db.store_as(&db.reader().await).await;
    let core = query_storing(&db, store, KindPolicy::all(Level::Skip)).await;
    let pages = web::with_api(web::pages());
    let addr = start(private(&db, core).await, http::api(), pages).await;
    let read = async |path: &str| {
        let page = asked(addr, path, OPS).await;
        assert_eq!(page.status, 200, "{path}: {}", page.text());
        words(&tags(page.text()))
    };
    let home = read("/").await;
    for says in [
        "asks no relay: it shows what was imported",
        "kind 1 (short text note) 3",
        "bb.event",
    ] {
        assert!(home.contains(says), "{says}: {home}");
    }
    // the file does not say which relay had it, so "no relay had it" is not known
    let event = read(&format!("/events/{}", recorded::id(1))).await;
    assert!(
        event.contains("The relays that had it are not recorded.")
            && !event.contains("on no relay"),
        "{event}"
    );
    let list = read("/events").await;
    assert!(
        list.contains("nothing collected yet") && list.contains("3 events"),
        "{list}"
    );
    let coverage = read("/coverage").await;
    assert!(
        coverage.contains("This installation reads no relay"),
        "{coverage}"
    );

    // the events of the import are a place, on each page but a home that has none
    governor::upsert(client, &tick()).await.unwrap();
    for path in ["/", "/coverage", "/status"] {
        let page = tags(asked(addr, path, OPS).await.text());
        let events = page.iter().find(|t| t.text == "Events" && t.name == "a");
        assert_eq!(events.unwrap().get("href"), Some("/events"), "{path}");
    }

    client.batch_execute(ROLES).await.unwrap();
    let census = read("/").await;
    assert!(census.contains(" and collects no events."), "{census}");
    for page in [home, coverage, census, read("/coverage").await] {
        for promise in ["00:30", "come back", "opens its page"] {
            assert!(!page.contains(promise), "{promise}: {page}");
        }
    }
}
