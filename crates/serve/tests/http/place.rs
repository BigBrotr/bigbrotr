//! The places of `bigbrotr-pages` over HTTP: a page and its data are one answer.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::keep::{Events, Keep, Since};
use bigbrotr_serve::http::{self, App};
use bigbrotr_serve::place::{self, Asked, Form, Screen};
use bigbrotr_serve::web;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::upkeep::keep::{self, Taken};
use serde_json::{Value, json};

use crate::common::{HOUR, OPS, READ, access, asked, get, installation, query, start};
use crate::public::open;
use crate::recorded::AUTHOR;
use crate::story::{NOTE, SECRET, WRITTEN, id, story};

/// The `href` of each link and the address of each file of `page`, those of other sites left out.
fn addresses(page: &str) -> Vec<String> {
    let of = |name: &str| -> Vec<String> {
        let parts = page.split(name).skip(1);
        let values = parts.filter_map(|part| part.split('"').next());
        values.map(|value| value.replace("&amp;", "&")).collect()
    };
    let all: Vec<String> = [of(" href=\""), of(" src=\"")].concat();
    let here = |address: &String| address.starts_with('/') && !address.starts_with("//");
    all.into_iter().filter(here).collect()
}

/// What the form of `page` offers, each choice alone as `name=value`: each value of a list, and for a field of words one that
/// can stand in it.
fn offered(page: &str) -> Vec<String> {
    let value = |name: &str| match name {
        "as_of" | "since" | "until" => "2021-03-02",
        "author" => AUTHOR,
        "company" | "name" | "search" | "software" => "ferry",
        "country" => "FI",
        "in_relay_lists" => "1",
        "nip" => "25",
        "relay" => "r3.example",
        "tag" => "t=ferry",
        name => panic!("a word for the field {name}"),
    };
    let form = page.split("<form class=\"filter\">").nth(1);
    let form = form.map_or("", |form| form.split("</form>").next().unwrap());
    let first = |text: &str| text.split('"').next().unwrap().to_owned();
    let mut all = Vec::new();
    for field in form.split(" name=\"").skip(1) {
        let name = first(field);
        let values: Vec<String> = field.split("<option value=\"").skip(1).map(first).collect();
        match values.is_empty() {
            true => all.push(format!("{name}={}", value(&name))),
            false => all.extend(values.iter().map(|value| format!("{name}={value}"))),
        }
    }
    all
}

// Property: the page of an event, its JSON, its list as a file and the event alone say the same: each relay of the list
// stands on the page of the relays with its state, and the numbers of the states are those of the rows. What the reader asks
// wrong is refused with the words that are right, and an event that is not here can be one that is not kept. Source of truth:
// the copies that `story` writes for its note.
#[tokio::test]
async fn an_event_is_one_answer() {
    let db: TempDb = story("mara", "a <b>text</b>").await;
    let addr = open(&db).await;
    let note = id(NOTE);

    let doc = asked(addr, &format!("/v1/event/{note}"), READ).await.ok();
    let found = ["wss://r1.example", "wss://r2.example", "wss://r3.example"];
    assert_eq!(
        (
            &doc["copies"]["found"],
            &doc["copies"]["id_only"],
            &doc["relays"]["total"]
        ),
        (&json!(3), &json!(1), &json!(4)),
        "{doc}"
    );
    let page = get(addr, &format!("/event/{note}")).await;
    assert_eq!(page.status, 200, "{}", page.text());
    assert!(
        page.text().contains("Ran the numbers again."),
        "{}",
        page.text()
    );

    let every = get(addr, &format!("/v1/event/{note}/relays")).await.ok();
    let rows = every["relays"]["rows"].as_array().unwrap();
    let states = every["copies"].as_object().unwrap();
    assert!(rows.len() > 4, "{every}");
    for (state, n) in states {
        let of = rows.iter().filter(|row| row["state"] == **state).count();
        assert_eq!(json!(of), *n, "{state}");
        let list = format!("/event/{note}/relays?state={state}");
        let page = get(addr, &list).await;
        for row in rows.iter().filter(|row| row["state"] == **state) {
            let relay = row["relay"].as_str().unwrap();
            let host = relay.trim_start_matches("wss://");
            assert!(page.text().contains(host), "{list}: {relay}");
        }
    }

    let list = format!("/v1/event/{note}?list=relays");
    let alone = get(addr, &list).await.ok();
    assert_eq!(alone["relays"], doc["relays"]);
    let file = get(addr, &format!("{list}&format=csv&limit=3")).await;
    assert_eq!(file.header("content-type"), Some("text/csv; charset=utf-8"));
    let lines: Vec<&str> = file.text().lines().collect();
    assert!(lines[0].starts_with("\"relay\",\"state\","), "{lines:?}");
    for (line, relay) in lines[1..].iter().zip(found) {
        assert!(
            line.starts_with(&format!("\"{relay}\",\"found\"")),
            "{line}"
        );
    }
    let next = file.header("link").unwrap();
    let next = next.trim_start_matches('<').split('>').next().unwrap();
    assert_eq!(get(addr, next).await.text().lines().count(), 2, "{next}");

    let signed = get(addr, &format!("/v1/event/{note}?format=signed"))
        .await
        .ok();
    let names: Vec<&String> = signed.as_object().unwrap().keys().collect();
    assert_eq!(names.len(), 7, "{names:?}");
    assert_eq!(
        (&signed["id"], &signed["pubkey"]),
        (&json!(note), &json!(AUTHOR))
    );

    for (wrong, field, says) in [
        ("?list=relay", "list", "the lists are event.tags, relays, "),
        ("?format=csv", "format", "name it with list="),
        ("?state=found", "state", "no such parameter"),
        ("?after=5", "after", "no `next` of a list"),
        ("/relays?state=gone", "state", "not one of found, "),
    ] {
        let refused = get(addr, &format!("/v1/event/{note}{wrong}")).await;
        let errors: Value = refused.json()["errors"].clone();
        assert_eq!(
            (refused.status, &errors[0]["field"]),
            (400, &json!(field)),
            "{errors}"
        );
        assert!(errors.to_string().contains(says), "{errors}");
    }
    let unknown = format!("/event/{}", "ab".repeat(32));
    let unknown = async || {
        (
            get(addr, &unknown).await,
            get(addr, &format!("/v1{unknown}")).await,
        )
    };
    let (page, data) = unknown().await;
    assert_eq!((page.status, data.status), (404, 404));
    assert_eq!(data.json()["not_kept_before"], Value::Null);
    // with a rule that takes the old ones it can be one of them
    let now = std::time::SystemTime::now();
    keep::take(db.store(), &Keep::ALL, now).await.unwrap();
    let three_months = Keep {
        events: Events::Since(Since::Months(3)),
        ..Keep::ALL
    };
    let Taken::Waits(wish, ..) = keep::take(db.store(), &three_months, now).await.unwrap() else {
        panic!("the rule takes something");
    };
    assert!(keep::yes(db.store(), &wish.code, now).await.unwrap());
    let (page, data) = unknown().await;
    assert_eq!((page.status, data.status), (404, 404));
    assert!(data.json()["not_kept_before"].is_u64(), "{}", data.text());
    let said = page.text().contains("are not kept.");
    assert!(said, "{}", page.text());
}

// Property: no text of a stranger is markup in the pages of an event or turns their line, and each link and each file of
// them is of this serve and answers. Source of truth: docs/spec/security.md#output, and the texts written here.
#[tokio::test]
async fn hostile_text_is_text() {
    let hostile = "\"><img src=x onerror=alert(1)><script src=//evil.example></script>\u{202e}";
    let db = story(hostile, hostile).await;
    let addr = open(&db).await;
    let mut all = Vec::new();
    for event in [NOTE, WRITTEN] {
        for of in ["", "/relays"] {
            let page = get(addr, &format!("/event/{}{of}", id(event))).await;
            let text = page.text();
            assert_eq!(page.status, 200, "{text}");
            for never in ["<img", "<script", "src=\"//", "\u{202e}"] {
                assert!(!text.contains(never), "{never}: {text}");
            }
            all.extend(addresses(text));
        }
    }
    all.sort();
    all.dedup();
    assert!(all.len() > 20, "{all:?}");
    for address in all {
        let answer = get(addr, address.split('#').next().unwrap()).await;
        assert_eq!(answer.status, 200, "{address}");
    }
}

// Property: each relay of the list is one row with a page of its own at every form of its address, its page and its data say
// the same, each link of both pages answers, and a path that can be a secret stands in none of them. Source of truth: the
// registry that `story` writes.
#[tokio::test]
async fn a_relay_has_a_page_and_its_data() {
    let db: TempDb = story("mara", "text").await;
    let addr = open(&db).await;
    let list = get(addr, "/relays?name=&now=&limit=500").await;
    assert_eq!(list.status, 200, "{}", list.text());
    let doc = get(addr, "/v1/relay/r1.example").await.ok();
    assert_eq!(doc["url"], "wss://r1.example", "{doc}");
    for form in [
        "r1.example",
        "wss/r1.example",
        "wss%3A%2F%2Fr1.example",
        "R1.example",
    ] {
        let page = get(addr, &format!("/relay/{form}")).await;
        assert_eq!(page.status, 200, "{form}: {}", page.text());
        assert!(page.text().contains("r1.example"), "{form}");
        let same = get(addr, &format!("/v1/relay/{form}")).await.ok();
        assert_eq!(same["known_since"], doc["known_since"], "{form}");
    }
    let page = get(addr, "/relay/wss/r1.example").await;
    for text in [list.text(), page.text()] {
        assert!(!text.contains(SECRET), "{text}");
        for address in addresses(text) {
            let answer = get(addr, address.split('#').next().unwrap()).await;
            assert_eq!(answer.status, 200, "{address}");
        }
    }
    let data = get(addr, "/v1/relays").await.ok();
    for row in data["relays"]["rows"].as_array().unwrap() {
        let host = row["relay"].as_str().unwrap().split("//").nth(1).unwrap();
        assert!(list.text().contains(host), "{row}");
    }
    let secret = format!("list=relays&format=csv&name=wss://nwc.example/{SECRET}");
    for (path, name) in [
        (
            "relays?list=relays&format=csv&name=R1&order=name",
            "relays-list-relays-name-r1-order-name",
        ),
        (
            "relay/wss/r1.example?list=checks&format=tsv&limit=5",
            "relay-wss-r1-example-list-checks",
        ),
        (
            &format!("relays?{secret}"),
            "relays-list-relays-name-wss-nwc-example-hidden",
        ),
    ] {
        let file = get(addr, &format!("/v1/{path}")).await;
        assert_eq!(file.status, 200, "{path}: {}", file.text());
        let said = file.header("content-disposition").unwrap();
        let end = if path.contains("tsv") { "tsv" } else { "csv" };
        let whole = format!("attachment; filename=\"bigbrotr-{name}.{end}\"");
        assert_eq!(said, whole, "{path}");
    }
    for (path, status) in [
        ("/relay/nobody.example", 404),
        ("/relay/nobody", 400),
        ("/v1/relay/r1.example?limit=0", 400),
        ("/v1/relay/r1.example?after=5", 400),
        ("/relays?order=age", 400),
    ] {
        assert_eq!(get(addr, path).await.status, status, "{path}");
    }
}

/// What one night counted, of the last day before 2021-03-03: `relays`, each with so many events of kind 1 of February, and
/// 1,000 of them on each two.
/// Each relay with its events; what is counted of sets of relays is of one event in 16.
fn counted(relays: &[(u32, u64)]) -> Vec<String> {
    let all: u64 = relays.iter().map(|(_, n)| n).sum();
    let mut sql = vec![
        // 2021-03-02
        "INSERT INTO counted (number, day, map, removal, month, wrong, numbers, sample, ended) VALUES \
         (2, 18688, 1, 0, NULL, 0, [(2, 18688)], 16, now64(3))"
            .to_owned(),
        format!(
            "INSERT INTO group_month (month, property, value, number, events, alone) VALUES \
             (202102, '', '', 2, {all}, {all}), (202102, 'company', 'Larkfield', 2, {all}, 1000)"
        ),
        "INSERT INTO copies_apart (month, copies, number, events) VALUES (202102, 1, 2, 90)".to_owned(),
        "INSERT INTO pubkey_followers (month, step, number, pubkeys, follows) VALUES (202103, 13, 2, 7, 75)".to_owned(),
        format!("INSERT INTO relay_lists (month, relay_id, relays, number, pubkeys, writes) VALUES (202103, 0, 1, 2, {all}, {all})"),
        format!(
            "INSERT INTO copies_per_event (month, kind, by, relays, number, events) VALUES \
             (202102, 1, 'ever', 1, 2, {all}), (202102, 1, 'now', 1, 2, {all})"
        ),
    ];
    for (place, (id, n)) in relays.iter().enumerate() {
        for insert in [
            format!(
                "relays_for_most (month, place, relay_id, number, events) VALUES (202102, {place}, {id}, 2, {n})"
            ),
            format!(
                "relay_lists (month, relay_id, relays, number, pubkeys, writes) VALUES (202103, {id}, 0, 2, {n}, {n})"
            ),
            format!(
                "events_on_lists (month, relay_id, number, events, found) VALUES (202103, {id}, 2, {n} / 2, 9)"
            ),
            format!(
                "lost_30_days (month, relay_id, kind, why, number, copies) VALUES (202103, {id}, 1, 'any', 2, 5)"
            ),
        ] {
            sql.push(format!("INSERT INTO {insert}"));
        }
        sql.push(format!(
            "INSERT INTO relay_others_month (relay_id, month, others, number, events) VALUES ({id}, 202102, 1, 2, {n})"
        ));
        sql.push(format!(
            "INSERT INTO relay_kind_month (relay_id, month, kind, number, events, held, open) VALUES \
             ({id}, 202102, 1, 2, {n}, {n}, {n})"
        ));
        for (other, _) in relays.iter().filter(|(other, _)| other > id) {
            sql.push(format!(
                "INSERT INTO events_in_common (month, relay_id, other, number, events) VALUES (202102, {id}, {other}, 2, 1000)"
            ));
        }
    }
    sql
}

/// The secret path of another address of a relay.
pub(crate) const OTHER: &str = "q4w8e1r7t3y9u2i6o5p0a4s8d1f7g3";

/// The story, in which two addresses of relays have a secret path, with what a night counted of them.
pub(crate) async fn with_secret_relays() -> TempDb {
    let db: TempDb = story("mara", "text").await;
    db.postgres()
        .batch_execute(&format!(
            "INSERT INTO host (id, name, network) OVERRIDING SYSTEM VALUE VALUES (40, 'nwc.example', 'clearnet'); \
             INSERT INTO relay_url (id, url, norm_version, host, network, state, health, health_until, state_at, alias_of, \
                                    alias_at, discovered_at, discovered_source, secret_path) OVERRIDING SYSTEM VALUE VALUES \
             (40, 'wss://nwc.example/{SECRET}', 1, 40, 'clearnet', 'active', 'down', now() + interval '1 day', now(), NULL, NULL, now(), 'event', true), \
             (41, 'wss://r1.example/{OTHER}', 1, 1, 'clearnet', 'alias', 'unknown', NULL, now(), 1, now(), now(), 'event', true)"
        ))
        .await
        .unwrap();
    let note = id(NOTE);
    for sql in [
        format!(
            "INSERT INTO relay_urls (id, url, network, host, norm_version, secret_path, discovered_at, discovered_source) VALUES \
             (40, 'wss://nwc.example/{SECRET}', 'clearnet', 40, 1, 1, now64(3), 'event'), \
             (41, 'wss://r1.example/{OTHER}', 'clearnet', 1, 1, 1, now64(3), 'event')"
        ),
        "INSERT INTO relay_of_url (relay_url_id, relay_id, version) VALUES (41, 1, 9)".to_owned(),
        // the first relay that had the note, and the last
        format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, first, kind) \
             SELECT created_at, id, 40, 'live', (insert_day, fromUnixTimestamp64Milli(toInt64(created_at * 1000 + 1)), ''), kind \
             FROM events WHERE id = unhex('{note}')"
        ),
        format!("SYSTEM RELOAD DICTIONARY {}.relay_of_url_now", db.name()),
    ]
    .into_iter()
    .chain(counted(&[(40, 3_000), (1, 2_000)]))
    {
        crate::record::run(&db, &sql).await;
    }
    db
}

// Property: a stranger never gets the secret path of a relay from a place, as a page, as data or as a file: not of a relay
// that has the event, not of another address of a relay, and no address leads to it by its path. The operator sees both, so
// they are there to be hidden. An event is as its author signed it, so the list that names one is not among these. Source
// of truth: docs/spec/security.md, "Hostile reader", and the two relays that are written here.
#[tokio::test]
async fn a_stranger_sees_no_secret_path() {
    let db = with_secret_relays().await;
    let note = id(NOTE);
    let addr = open(&db).await;

    // each address, and whether the operator finds a secret path at it
    for (address, has_one) in [
        (format!("/event/{note}"), true),
        (format!("/event/{note}/relays"), true),
        ("/relays".to_owned(), true),
        ("/relays?now=not_checked".to_owned(), true),
        ("/relays?name=nwc".to_owned(), true),
        ("/relay/r1.example".to_owned(), true),
        ("/installation".to_owned(), false),
        ("/changes".to_owned(), true),
        ("/kind/1".to_owned(), true),
        ("/statistic/events-in-common".to_owned(), true),
        ("/groups-of-relays".to_owned(), false),
    ] {
        let (path, question) = address.split_once('?').unwrap_or((&address, ""));
        let list = match path {
            path if path.starts_with("/event") || path == "/relays" => "relays",
            path if path.starts_with("/relay/") => "other_addresses",
            "/changes" => "new",
            path if path.starts_with("/kind/") => "relays",
            path if path.starts_with("/statistic/") => "blocks.pairs",
            "/groups-of-relays" => "companies",
            _ => "looks_at.excluded",
        };
        for target in [
            address.clone(),
            format!("/v1{address}"),
            format!("/v1{path}?{question}&list={list}&format=csv"),
            format!("/v1{path}?{question}&list={list}&format=tsv"),
        ] {
            let target = target.replace("?&", "?");
            let told = |text: &str| [SECRET, OTHER].iter().any(|secret| text.contains(secret));
            let stranger = get(addr, &target).await;
            assert_eq!(stranger.status, 200, "{target}: {}", stranger.text());
            assert!(!told(stranger.text()), "{target}: {}", stranger.text());
            for header in ["link", "content-disposition"] {
                let header = stranger.header(header).unwrap_or_default();
                assert!(!told(header), "{target}: {header}");
            }
            let operator = asked(addr, &target, OPS).await;
            assert_eq!(operator.status, 200, "{target}: {}", operator.text());
            assert_eq!(told(operator.text()), has_one, "{target}");
        }
    }
    // the path itself opens nothing, and the answer is that of a relay that nobody knows
    for path in [
        format!("nwc.example/{SECRET}"),
        format!("r1.example/{OTHER}"),
    ] {
        for of in ["/relay/wss/", "/v1/relay/wss/"] {
            let target = format!("{of}{path}");
            let unknown = format!("{of}{}", path.replace("example/", "example/x"));
            let [stranger, nobody] = [get(addr, &target).await, get(addr, &unknown).await];
            assert_eq!((stranger.status, nobody.status), (404, 404), "{target}");
            let operator = asked(addr, &target, OPS).await;
            assert_eq!(operator.status, 200, "{target}: {}", operator.text());
        }
    }
    // a filter by the path finds nothing that tells it
    let found = get(addr, &format!("/v1/relays?name={SECRET}")).await.ok();
    assert_eq!(found["relays"]["total"], 0, "{found}");
}

/// `json` without what each answer has of its own moment.
fn lasting(json: &str) -> Value {
    fn walk(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                fields
                    .retain(|name, _| !["as_of", "as_of_ms", "behind_ms"].contains(&name.as_str()));
                fields.values_mut().for_each(walk);
            }
            Value::Array(rows) => rows.iter_mut().for_each(walk),
            // a share of the time until now moves with each answer
            Value::Number(n) if n.is_f64() => {
                let n = n.as_f64().unwrap();
                *value = json!((n * 1_000.0).round() / 1_000.0);
            }
            _ => {}
        }
    }
    let mut value = serde_json::from_str(json).unwrap();
    walk(&mut value);
    value
}

// Property: each place gives the terminal what `/v1` gives the operator: the whole answer, each list of a section, and the
// same list as a file, where one that is not known is a problem and no empty file; each section prints, and none is an option
// that leads to nothing. Source of truth: the answers of `/v1` on the record that `story` writes.
#[tokio::test]
async fn the_terminal_has_the_answers_of_the_api() {
    let db: TempDb = story("mara", "text").await;
    let about = installation(&db.postgres_url()).await;
    let app = App::private(access(), query(&db, &db.reader().await).await, about);
    // a part that a full host reads late would be `null` in one of the two answers
    let app = Arc::new(app.limited(HOUR));
    let addr = start(Arc::clone(&app), http::api(), web::pages()).await;
    let (mut known_lists, mut unknown, mut absent) = (0, 0, 0);
    let screen = Screen {
        width: 80,
        color: false,
        ascii: false,
        all: false,
    };
    for known in place::all() {
        let names = known.names.iter().map(|(name, _)| match *name {
            "id" => id(NOTE),
            "kind" => "1".to_owned(),
            "key" => AUTHOR.to_owned(),
            "name" if known.address.starts_with("/tag") => "t".to_owned(),
            "name" => "events".to_owned(),
            "value" => "nostr".to_owned(),
            _ => "r1.example".to_owned(),
        });
        let names: Vec<String> = names.collect();
        let address = known.address.split('/').scan(names.iter(), |names, part| {
            Some(if part.starts_with('{') {
                names.next()?.as_str()
            } else {
                part
            })
        });
        let address = format!("/v1{}", address.collect::<Vec<_>>().join("/"));
        let ask = async |section, form| {
            let question = Asked {
                names: names.clone(),
                parameters: Vec::new(),
                filter: None,
                section,
                form,
                origin: Some("http://serve".to_owned()),
            };
            known.ask(&app, &question).await.map(|said| said.text)
        };
        let whole = asked(addr, &address, OPS).await;
        assert_eq!(whole.status, 200, "{address}");
        let said = ask(None, Form::Json).await.unwrap();
        assert_eq!(lasting(&said), lasting(whole.text()), "{address}");
        assert!(!ask(None, Form::Screen(screen)).await.unwrap().is_empty());
        for (section, list) in known.sections {
            let of = Some((*section, *list));
            let what = format!("{address} --{section}");
            if *section != "signed" {
                match ask(of, Form::Screen(screen)).await {
                    Ok(text) => assert!(!text.is_empty(), "{what}"),
                    // a section that this thing does not have
                    Err(no) => assert_eq!(no.into_doc().status, 404, "{what}"),
                }
            }
            if list.is_empty() {
                continue;
            }
            let address = format!("{address}?list={list}");
            let alone = asked(addr, &address, OPS).await;
            let said = ask(of, Form::Json).await.unwrap();
            assert_eq!(lasting(&said), lasting(alone.text()), "{what}");
            let file = asked(addr, &format!("{address}&format=csv"), OPS).await;
            let said = ask(of, Form::Rows(',')).await;
            let json = alone.json();
            if json[*list].is_null() {
                // a note is no follow list and has no versions, now and later
                let never =
                    known.address == "/event/{id}" && ["versions", "follows"].contains(list);
                let (status, kind) = match never {
                    true => (400, "/guide#invalid-filter"),
                    false => (503, "/guide#list-unknown"),
                };
                *if never { &mut absent } else { &mut unknown } += 1;
                assert_eq!(file.status, status, "{what}");
                let problem = file.json();
                assert_eq!(problem["type"], kind, "{what}");
                let doc = said.expect_err("no file of an unknown list").into_doc();
                assert_eq!(
                    (doc.status, &json!(doc.kind)),
                    (status, &problem["type"]),
                    "{what}"
                );
            } else {
                known_lists += 1;
                assert_eq!(said.unwrap(), file.text(), "{what}");
            }
        }
    }
    assert!(known_lists > 0 && unknown > 0, "{known_lists} {unknown}");
    assert_eq!(absent, 2, "the follows and the versions of a note");
}

// Property: the first page and its data say what the last night counted, of each month and of each kind, and no count of a
// night that did not end; what nobody counted is "No data" there, and never 0. Source of truth: the rows written here.
#[tokio::test]
async fn the_first_page_says_what_is_counted() {
    let db: TempDb = story("mara", "text").await;
    let addr = open(&db).await;
    let before = get(addr, "/v1/overview").await.ok();
    assert_eq!(
        (&before["counted_to"], &before["copies"], &before["kinds"]),
        (&Value::Null, &Value::Null, &Value::Null)
    );
    assert_eq!(get(addr, "/").await.status, 200);

    for sql in [
        // 2021-03-02
        "INSERT INTO counted (number, day, map, removal, month, wrong, numbers, ended) VALUES \
         (2, 18688, 1, 0, NULL, 0, [(2, 18688)], now64(3))",
        "INSERT INTO copies_per_event (month, kind, by, relays, number, events) VALUES \
         (202102, 1, 'ever', 4, 2, 10), (202102, 1, 'now', 4, 2, 6), (202102, 1, 'now', 1, 2, 2), (202102, 1, 'now', 0, 2, 2), \
         (202101, 7, 'ever', 1, 2, 30), (202101, 7, 'now', 1, 2, 30), (202102, 1, 'ever', 1, 3, 500)",
    ] {
        crate::record::run(&db, sql).await;
    }
    let doc = get(addr, "/v1/overview").await.ok();
    assert_eq!(doc["counted_to"], "2021-03-02");
    assert_eq!(
        (
            &doc["events_counted"],
            &doc["copies"],
            &doc["copies_per_event"]
        ),
        (&json!(40), &json!(56), &json!(56.0 / 38.0))
    );
    let months = &doc["events_by_month"];
    assert_eq!(
        months["now"]["events"],
        json!({"now": 10.0, "before": 30.0})
    );
    assert_eq!(months["rows"][0], json!({"month": "2021-01", "events": 30}));
    assert_eq!(
        doc["kinds"]["rows"],
        json!([{"kind": 7, "events": 30}, {"kind": 1, "events": 10}])
    );
    assert_eq!(doc["pubkeys"], Value::Null);
    let page = get(addr, "/").await;
    assert!(
        page.text().contains("counted to 2 Mar 2021"),
        "{}",
        page.text()
    );
    for address in addresses(page.text()) {
        let answer = get(addr, address.split('#').next().unwrap()).await;
        assert_eq!(answer.status, 200, "{address}");
    }
}

// Property: the page of the installation opens while the record gives no answer in the time of a visitor. Source of truth: a
// table that takes a minute to read.
#[tokio::test]
async fn the_installation_opens_while_the_record_is_slow() {
    let db = crate::record::database().await;
    for sql in [
        "RENAME TABLE config_log TO config_log_own",
        "CREATE VIEW config_log SQL SECURITY NONE AS SELECT * FROM config_log_own \
         WHERE (SELECT count() FROM numbers(60) WHERE sleepEachRow(1) = 0 SETTINGS max_block_size = 1) > 0",
    ] {
        crate::record::run(&db, sql).await;
    }
    let addr = open(&db).await;
    let page = get(addr, "/installation").await;
    assert_eq!(page.status, 200, "{}", page.text());
    let meta = get(addr, "/v1/meta").await.ok();
    assert_eq!(
        (&meta["collect"], &meta["record"]),
        (&Value::Null, &Value::Null)
    );
}

// Property: each page of what is counted opens before the first night and after it, its data has the numbers of that night,
// each link of it answers, and what a reader asks wrong is refused. What nobody counts yet is no data, and never 0. Source of
// truth: the rows of `counted`.
#[tokio::test]
async fn the_pages_of_the_counts_say_what_is_counted() {
    const PAGES: [&str; 20] = [
        "/kinds",
        "/kind/1",
        "/statistics",
        "/statistic/events",
        "/statistic/copies-per-event",
        "/statistic/events-in-common",
        "/statistic/no-longer-found",
        "/statistic/relays-for-most-events",
        "/statistic/relay-lists",
        "/statistic/deletion-requests",
        "/statistic/relays-online",
        "/statistic/followers",
        "/statistic/active-pubkeys",
        "/statistic/most-active-pubkeys",
        "/statistic/returning-pubkeys",
        "/statistic/hours-of-the-week",
        "/tags",
        "/tag/t",
        "/tag/t/ferry",
        "/groups-of-relays",
    ];
    let db: TempDb = story("mara", "text").await;
    let addr = open(&db).await;
    for path in PAGES.into_iter().chain(["/compare", "/guide", "/data"]) {
        let page = get(addr, path).await;
        assert_eq!(page.status, 200, "{path}: {}", page.text());
    }
    let kinds = get(addr, "/v1/kinds").await.ok();
    assert_eq!(
        (&kinds["counted_to"], &kinds["kinds"]),
        (&Value::Null, &Value::Null)
    );

    for sql in counted(&[(1, 1_000), (2, 1_100), (3, 4_000)]) {
        crate::record::run(&db, &sql).await;
    }
    let data = async |path: &str| get(addr, &format!("/v1{path}")).await.ok();
    let kind = data("/kind/1").await;
    assert_eq!(
        (
            &kind["events"],
            &kind["on_relays"]["found"],
            &kind["pubkeys"]
        ),
        (&json!(6_100), &json!(3), &Value::Null),
        "{kind}"
    );
    assert_eq!(
        kind["relays"]["rows"][0],
        json!({"relay": "wss://r3.example", "events": 4_000})
    );
    assert_eq!(data("/kind/7").await["events"], 0);
    let kinds = data("/kinds?name=short").await;
    assert_eq!(
        (&kinds["known"], &kinds["kinds"]["rows"][0]["relays"]),
        (&json!(1), &json!(3)),
        "{kinds}"
    );
    assert_eq!(data("/kinds?nip=25").await["kinds"]["total"], 0);
    let common = data("/statistic/events-in-common").await;
    // only the first two have nearly the same: 1,000 of 1,000 and of 1,100
    let pairs = &common["facts"][0];
    assert_eq!(
        (&pairs["name"], &pairs["now"]),
        (&json!("pairs"), &json!(1)),
        "{common}"
    );
    assert_eq!(common["blocks"]["pairs"]["total"], 3, "{common}");
    let all = data("/statistics").await;
    let state = |word: &str| all["statistics"][word]["state"].clone();
    assert_eq!(
        (
            state("events"),
            state("relay-lists"),
            state("most-active-pubkeys")
        ),
        (json!("counted"), json!("counted"), json!("no_data")),
        "{all}"
    );
    for (path, words) in [
        ("/statistics", "from one event in 16"),
        ("/statistic/relays-for-most-events", "from one event in 16"),
        ("/statistic/relay-lists", "too few events to say"),
        ("/groups-of-relays", "from one event in 16"),
    ] {
        let page = get(addr, path).await;
        assert!(page.text().contains(words), "{path}: {}", page.text());
    }
    let two = "relay=r3.example&with=wss/r1.example";
    let compare = data(&format!("/compare?{two}")).await;
    assert_eq!(
        compare["in_common"],
        json!([[null, 0.25], [1.0, null]]),
        "{compare}"
    );
    let neither = &compare["of_the_first"]["rows"][1]["events"];
    assert_eq!(neither, 3_000, "{compare}");
    assert_eq!(data("/groups-of-relays").await["relays"], 3);

    let compare = format!("/compare?{two}");
    let compare_then = format!("{compare}&as_of=2021-03-02");
    let of_a_day = "/statistic/events?as_of=2021-03-02";
    let more = [
        compare.as_str(),
        &compare_then,
        of_a_day,
        "/changes?as_of=2026-11-30",
    ];
    let mut asked = BTreeSet::new();
    for path in PAGES.into_iter().chain(more) {
        let page = get(addr, path).await;
        assert_eq!(page.status, 200, "{path}: {}", page.text());
        for address in addresses(page.text()) {
            let address = address.split('#').next().unwrap().to_owned();
            if asked.insert(address.clone()) {
                let answer = get(addr, &address).await;
                assert_eq!(answer.status, 200, "{path}: {address}: {}", answer.text());
            }
        }
    }
    // whatever a form offers has an answer
    for path in PAGES
        .into_iter()
        .chain(["/changes", "/events", "/pubkeys", "/relays"])
    {
        let page = get(addr, path).await;
        for choice in offered(page.text()) {
            let answer = get(addr, &format!("{path}?{choice}")).await;
            // words are searched only where the operator turned that on, and here nobody did
            let words = [("/events", "search=ferry"), ("/pubkeys", "name=ferry")];
            if words.contains(&(path, choice.as_str())) {
                assert_eq!(answer.status, 422, "{path}: {choice}");
                let why = "Search is off on this installation";
                assert!(answer.text().contains(why), "{}", answer.text());
                continue;
            }
            assert_eq!(answer.status, 200, "{path}: {choice}: {}", answer.text());
        }
    }
    for path in [
        "/kind/70000",
        "/statistic/zap",
        "/statistic/events?kind=1",
        "/kinds?period=7d",
        "/kinds?as_of=2021-03-01",
        "/kinds?as_of=yesterday",
        "/compare?relay=nobody",
        "/statistic/events-in-common?relay=nobody.example",
    ] {
        let refused = get(addr, path).await;
        assert_eq!(refused.status, 400, "{path}: {}", refused.text());
    }
    // two relays under one name: the answer says where they are
    let twice = get(addr, "/compare?relay=r3.example&relay=r1.example").await;
    assert_eq!(twice.status, 400);
    let said = "These relays are at /compare?relay=r3.example&amp;with=r1.example";
    assert!(twice.text().contains(said), "{}", twice.text());
}

// Property: words that name one thing that is known open its page, and the data say its address; of a secret key nothing stands in
// the answer, and words that name nothing known say so.
#[tokio::test]
async fn a_search_opens_the_one_thing_that_it_names() {
    let db: TempDb = story("mara", "text").await;
    let addr = open(&db).await;
    for (words, to) in [
        ("kind+1", Some("/kind/1")),
        ("%23Ferry", Some("/tag/t/ferry")),
        ("r3.example", Some("/relay/wss/r3.example")),
        ("https://r3.example/about", Some("/relay/wss/r3.example")),
        ("nobody.example", None),
        ("text", None),
        ("", None),
    ] {
        let page = get(addr, &format!("/search?q={words}")).await;
        let data = get(addr, &format!("/v1/search?q={words}")).await.ok();
        let Some(to) = to else {
            assert_eq!(
                (page.status, &data["opens"]),
                (200, &Value::Null),
                "{words}"
            );
            continue;
        };
        assert_eq!(page.status, 303, "{words}: {}", page.text());
        assert_eq!(data["opens"], to);
        assert_eq!(get(addr, to).await.status, 200, "{to}");
    }
    let secret = format!("nsec1{}", "q".repeat(58));
    for path in ["/search?q=", "/v1/search?q="] {
        let answer = get(addr, &format!("{path}{secret}")).await;
        assert_eq!(answer.status, 200);
        assert!(!answer.text().contains(&secret), "{path}");
    }
}

// Property: a pubkey has its place as another one sees it: by the walks from that one, with the fewest follows between the
// two, and none where no follow leads or a key is not in the graph. An empty field of the form asks nothing. A graph over
// its part of the memory is not read, and with no start pubkeys there is no graph. Source of truth: the follows written here,
// a ring of three in which each step is less visited than the one before.
#[tokio::test]
async fn a_pubkey_as_another_one_sees_it() {
    let db = story("mara", "a text").await;
    let [first, second, alone] = [1, 2, 3].map(|n: u8| hex::encode([n; 32]));
    for sql in [
        format!(
            "INSERT INTO rank_runs (run, as_of, started, ended, seeds, nodes, listed, edges, converged) \
             VALUES (7, 20785, now64(3), now64(3), [unhex('{first}')], 4, 3, 3, 1)"
        ),
        format!(
            "INSERT INTO rank (run, pubkey, node, position, rank) VALUES (7, unhex('{first}'), 0, 1, 100), \
             (7, unhex('{second}'), 1, 2, 60), (7, unhex('{alone}'), 2, 4, 0), (7, unhex('{AUTHOR}'), 3, 3, 40)"
        ),
        "INSERT INTO rank_edges VALUES (7, 0, 1), (7, 1, 3), (7, 3, 0)".to_owned(),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let reader = db.reader().await;
    let serve = async |ranks: bool, bound: u64| {
        let app = crate::common::open(&db, &reader, ranks).await;
        let app = app.walking(bound, Duration::from_secs(60));
        start(Arc::new(app), http::api(), web::pages()).await
    };
    let addr = serve(true, 1 << 20).await;
    let stranger = "04".repeat(32);
    for (from, place, distance) in [
        (&first, json!(3), json!(2)),
        (&second, json!(2), json!(1)),
        (&AUTHOR.to_owned(), json!(1), json!(0)),
        (&alone, Value::Null, Value::Null),
        (&stranger, Value::Null, Value::Null),
    ] {
        let asked = format!("/v1/pubkey/{AUTHOR}?seen_from={from}");
        let rank = get(addr, &asked).await.ok()["rank"].clone();
        let seen = json!({"pubkey": from, "place": place, "distance": distance});
        assert_eq!((&rank["place"], &rank["seen_from"]), (&json!(3), &seen));
    }
    let page = get(addr, &format!("/pubkey/{AUTHOR}?seen_from={first}")).await;
    assert!(page.text().contains("2 follows"), "{}", page.text());
    let doc = get(addr, &format!("/v1/pubkey/{AUTHOR}?seen_from="))
        .await
        .ok();
    assert_eq!(doc["rank"]["seen_from"], Value::Null);

    let asked = format!("/v1/pubkey/{AUTHOR}?seen_from={first}");
    for (ranks, bound, status, state) in [
        (true, 0, 503, json!("over_memory_bound")),
        (false, 1 << 20, 404, Value::Null),
    ] {
        let refused = get(serve(ranks, bound).await, &asked).await;
        assert_eq!((refused.status, &refused.json()["state"]), (status, &state));
    }
}

// Property: the installation has the share of its relays that were read, for each of the last 24 months, the newest last: a
// relay counts in a month that its readings got through. Source of truth: three relays that are written here, one read for
// the two whole months before this one, one for the last of them, and one that refused.
#[tokio::test]
async fn what_was_read_of_each_month() {
    let db = story("mara", "text").await;
    let ago = |months: u8| {
        format!("toUnixTimestamp(toStartOfMonth(now('UTC')) - INTERVAL {months} MONTH, 'UTC')")
    };
    // from, and how far it came: one that is complete came to its first second
    let now = || "toUnixTimestamp(now())".to_owned();
    let rows = [
        (1, ago(2), ago(2), "complete", ""),
        (2, ago(1), ago(1), "complete", ""),
        (3, ago(2), now(), "refused", "blocked"),
    ];
    db.clickhouse()
        .query("TRUNCATE TABLE readings")
        .execute()
        .await
        .unwrap();
    for (relay, from, back_to, outcome, reason) in rows {
        let sql = format!(
            "INSERT INTO readings (relay_url_id, started_at, looks_at, kinds, created_from, created_to, read_back_to, \
                                   ended_at, outcome, reason) \
             SELECT {relay}, now() - 20, 'past', [(0, 65535)], {from}, {}, {back_to}, now() - 10, '{outcome}', '{reason}'",
            now()
        );
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let doc = get(open(&db).await, "/v1/installation").await.ok();
    let months = doc["read_by_month"]["rows"].as_array().unwrap();
    let months: Vec<f64> = months.iter().filter_map(|m| m["read"].as_f64()).collect();
    assert_eq!(months.len(), 24, "{doc}");
    for (month, share) in [(20, 0.0), (21, 1.0 / 3.0), (22, 2.0 / 3.0)] {
        assert!((months[month] - share).abs() < 0.001, "{month}: {months:?}");
    }
}
