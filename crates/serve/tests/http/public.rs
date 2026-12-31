//! What a public installation says of the restricted kinds without a token (docs/spec/security.md#public-mode).

use std::collections::{BTreeSet, HashMap};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use bigbrotr_core::doc::RouteAccess;
use bigbrotr_core::kinds::RESTRICTED;
use bigbrotr_core::nip19::{self, Coordinate, Input};
use bigbrotr_core::{EventId, Kind, KindRuns, PubKey};
use bigbrotr_serve::settings::Surface;
use bigbrotr_serve::{http, web};
use bigbrotr_store::ops::text_index::TextIndex;
use bigbrotr_store::testkit::{TempDb, without_cost};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};

use super::openapi::document;
use crate::common::{Answer, READ, public, send_from, start, visitor};
use crate::record::fixture::{A2, A3, Ev, insert_events, tag};
use crate::record::{A1, ALL, INS, T0, arrive, database, rebuild, run};

/// The author of every restricted event, and of a note.
const WRITER: &str = A1;
/// The receiver of every one, and of the note.
const RECEIVER: &str = A2;
/// The content of every event.
const WORD: &str = "text";
/// The words that only a restricted event has.
const MARK: &str = "of-a-party";
/// The kinds whose page is asked: an open one, two restricted ones, of which some statistics leave the second out, and one
/// that no event here has.
const KINDS: [u16; 4] = [1, 4, 1_059, 12_345];

/// The id of the event number `n`: no part of another id or key, also not one that starts between two bytes.
fn id(n: usize) -> String {
    format!("{n:02x}ab").repeat(16)
}

/// Two notes, a deletion request and a profile; with `private` also an event of each restricted kind, newer than they are;
/// then a note that arrives last, so that the time of the data is that of an open event.
fn events(private: bool) -> Vec<Ev> {
    let event = |n: usize, kind: u16, pubkey: &'static str, tags: Vec<Vec<String>>| Ev {
        id: id(n),
        pubkey,
        kind,
        created_at: T0 + 1_000 * u64::try_from(n).unwrap() + 7,
        level: "full",
        tags,
    };
    let to = || tag(&["p", RECEIVER]);
    let mut events = vec![
        event(1, 1, WRITER, vec![to(), tag(&["t", "open"])]),
        event(2, 1, A3, vec![to(), tag(&["e", &id(1)])]),
        event(3, 0, WRITER, vec![]),
        event(4, 5, A3, vec![tag(&["e", &id(2)])]),
    ];
    for (n, kind) in RESTRICTED.iter().enumerate().filter(|_| private) {
        let tags = vec![
            to(),
            tag(&["d", MARK]),
            tag(&["t", MARK]),
            tag(&["e", &id(1)]),
        ];
        events.push(event(0x20 + n, kind.0, WRITER, tags));
    }
    events.push(event(0x30, 1, A3, vec![]));
    events
}

fn hidden() -> Vec<Ev> {
    let is_hidden = |e: &Ev| RESTRICTED.contains(&Kind(e.kind));
    events(true).into_iter().filter(is_hidden).collect()
}

/// A record of `events(private)`, each on relay 1, with its locators, its arrival, the text index of every kind and the
/// statistics tables of its authors.
async fn record(private: bool) -> TempDb {
    let db = database().await;
    let index = TextIndex::of(db.store()).await.unwrap();
    index.on(&KindRuns::all()).await.unwrap();
    let ready = json!({ "text_index": { "state": "ready", "progress": 100, "kinds": [[0, 65_535]], "stop": null } });
    db.postgres()
        .batch_execute(&format!(
            "INSERT INTO role_status (role, at, state, since, fields) VALUES ('maintain', now(), 'running', now(), '{ready}')"
        ))
        .await
        .unwrap();
    let indexed = " SETTINGS exclude_materialize_skip_indexes_on_insert = '' VALUES ";
    run(
        &db,
        &insert_events(&events(private)).replacen(" VALUES ", indexed, 1),
    )
    .await;
    let of = "SELECT created_at, id, 1, 'live', 0, fromUnixTimestamp64Milli(toInt64(created_at) * 1000), ins, kind FROM events";
    let restricted = RESTRICTED.map(|k| k.0.to_string()).join(", ");
    for sql in [
        "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) \
         VALUES (1, 'wss://r1.example.com', 'clearnet', 1, now64(3), 'test')"
            .to_owned(),
        format!("INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) {of}"),
        "INSERT INTO author_kind SELECT pubkey, kind, count(), min(created_at), max(created_at), min(ins) \
         FROM events GROUP BY pubkey, kind"
            .to_owned(),
        format!(
            "INSERT INTO author_relay SELECT substring(pubkey, 1, 8), 1, ins, kind IN ({restricted}) AS r, count() \
             FROM events GROUP BY ALL"
        ),
        "INSERT INTO current SELECT kind, pubkey, if(kind = 30078, tags[2][2], ''), max((created_at, bitNot(id))), 1 \
         FROM events WHERE kind IN (0, 30078) GROUP BY ALL"
            .to_owned(),
        format!("INSERT INTO deletion (tk, target, author, scope, del_ca) VALUES ('e', unhex('{}'), unhex('{A3}'), '', {T0})", id(2)),
        "INSERT INTO kind_day SELECT toDate(created_at), kind, ins, count(), sum(content_len), 0 FROM events GROUP BY ALL"
            .to_owned(),
        // the run of their month
        format!(
            "INSERT INTO author_volume_month (month, scope, kind, label, b, authors, events, in_no_other, top, as_of) \
             SELECT toStartOfMonth(toDate(created_at)), 'kind', kind, '', 0, uniqExact(pubkey), count(), 0, [count()], {INS} \
             FROM events GROUP BY ALL"
        ),
    ] {
        run(&db, &sql).await;
    }
    arrive(&db, "created_at * 1000", "1").await;
    rebuild(&db, &ALL).await;
    // each statistic has its last day, so that every route answers
    run(
        &db,
        &format!(
            "INSERT INTO derived_state (tbl, done_ins, epoch, canon, kept_months, state, updated) \
             SELECT name, {INS}, 1, (SELECT max(version) FROM relay_canon), [], 'ok', now64(3) FROM system.tables \
             WHERE database = currentDatabase() AND name NOT IN (SELECT tbl FROM derived_state)"
        ),
    )
    .await;
    db
}

/// The API and the pages over `db`, as a public installation serves them.
async fn serve(db: &TempDb) -> SocketAddr {
    let app = Arc::new(public(db).await);
    start(app, http::api(), web::with_api(web::pages())).await
}

/// The parameters by which a request can aim at an event, each with a value that finds every restricted one of `hidden`.
fn aims() -> Vec<(&'static str, Value)> {
    let hidden = hidden();
    let all = |of: fn(&Ev) -> String| -> Value { hidden.iter().map(of).collect() };
    let data = hidden.iter().find(|e| e.kind == 30_078).unwrap();
    let least = hidden.iter().map(|e| e.created_at).min().unwrap();
    vec![
        ("ids", all(|e| e.id.clone())),
        (
            "coordinates",
            json!([format!("30078:{}:{MARK}", data.pubkey)]),
        ),
        ("authors", json!([WRITER])),
        ("kinds", hidden.iter().map(|e| e.kind).collect()),
        ("#p", json!([RECEIVER])),
        ("#t", json!([MARK])),
        ("since", json!(least)),
        ("search", json!(WORD)),
        ("arrived_since", json!(least)),
    ]
}

/// Whether the parameter `name` is for a list by arrival alone.
fn by_arrival(name: &str) -> bool {
    name == "arrived_since"
}

struct Request {
    method: &'static str,
    target: String,
    body: String,
}

/// The requests of each route of `/v1` and of each page: its path alone and with each parameter of `aims` that it takes;
/// where one names an event, that of `n` restricted events by their ids, and of one by its address.
fn requests(n: usize) -> Vec<Request> {
    let hidden = hidden();
    let document = document();
    let data = hidden.iter().find(|e| e.kind == 30_078).unwrap();
    let address = nip19::encode(&Input::Address(Coordinate {
        kind: Kind(data.kind),
        pubkey: PubKey(hex::decode(data.pubkey).unwrap().try_into().unwrap()),
        d: MARK.to_owned(),
    }));
    let ids: Vec<String> = hidden
        .iter()
        .take(n)
        .map(|e| e.id.clone())
        .chain([address])
        .collect();
    let text = |value: &Value| match value {
        Value::Array(list) => {
            let list = list
                .iter()
                .map(|v| v.as_str().map_or(v.to_string(), str::to_owned));
            list.collect::<Vec<_>>().join(",")
        }
        one => one.to_string(),
    };
    let mut requests = Vec::new();
    let surfaces = [Surface::Api, Surface::Web];
    for (path, access) in bigbrotr_serve::marks(&surfaces) {
        if access == RouteAccess::Ops {
            continue;
        }
        let fill = |id: &str| {
            path.replace("{relay}", "wss/r1.example.com")
                .replace("{pubkey}", WRITER)
                .replace("{id}", id)
                .replace("{sha256}", id)
                .replace("{build}/{*file}", "0/style.css")
        };
        let targets: Vec<String> = if path.contains("{id}") {
            ids.iter().map(|id| fill(id)).collect()
        } else if path.contains("{kind}") {
            let of = |kind: u16| fill(&ids[0]).replace("{kind}", &kind.to_string());
            KINDS.map(of).into()
        } else {
            vec![fill(&ids[0])]
        };
        for target in &targets {
            assert!(!target.contains('{'), "a value for a part of {path}");
            let get = |target: String| Request {
                method: "GET",
                target,
                body: String::new(),
            };
            let is_page = !path.starts_with("/v1");
            let methods = &document["paths"][&path];
            let is_read = is_page || methods["get"].is_object();
            assert!(is_read || methods["post"].is_object(), "a method of {path}");
            if is_read {
                requests.push(get(target.clone()));
            }
            let takes: BTreeSet<&str> = methods["get"]["parameters"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|p| p["name"].as_str().unwrap())
                .collect();
            // a page has no list of its parameters, and leaves out one that it does not know
            for (name, value) in aims() {
                let known = if name.starts_with('#') { "tags" } else { name };
                if is_page || takes.contains(known) {
                    let of = format!("{}={}", name.replace('#', "%23"), text(&value));
                    let sort = if by_arrival(name) {
                        "&sort=arrived_ms"
                    } else {
                        ""
                    };
                    requests.push(get(format!("{target}?{of}{sort}")));
                }
            }
            if takes.contains("format") {
                requests.push(get(format!("{target}?format=csv")));
            }
            if is_page || takes.contains("q") {
                for id in &ids {
                    requests.push(get(format!("{target}?q={id}")));
                }
            }
            if methods["post"].is_object() {
                for (name, value) in aims() {
                    let mut body = json!({ name: value });
                    if by_arrival(name) {
                        body["sort"] = json!("arrived_ms");
                    }
                    requests.push(Request {
                        method: "POST",
                        target: target.clone(),
                        body: body.to_string(),
                    });
                }
            }
        }
    }
    requests
}

/// Each of `requests` as `token`, a few at once, each from an address of its own.
async fn answers(addr: SocketAddr, requests: &[Request], token: Option<&str>) -> Vec<Answer> {
    let header = token.map(|token| format!("authorization: Bearer {token}"));
    let ask = |(n, request): (usize, &Request)| {
        let from = IpAddr::V4(Ipv4Addr::new(127, 0, 1, u8::try_from(n % 200).unwrap() + 1));
        let headers = header.clone();
        let (method, target, body) = (request.method, request.target.clone(), request.body.clone());
        async move {
            let headers: Vec<&str> = headers.iter().map(String::as_str).collect();
            send_from(from, addr, method, &target, &headers, &body).await
        }
    };
    stream::iter(requests.iter().enumerate().map(ask))
        .buffered(4)
        .collect()
        .await
}

/// The forms in which a request names an event.
fn forms(id: &str) -> [String; 3] {
    let bytes = EventId(hex::decode(id).unwrap().try_into().unwrap());
    let short = format!("{}...{}", &id[..8], &id[id.len() - 4..]);
    [id.to_owned(), nip19::encode(&Input::Event(bytes)), short]
}

/// A request of each route and page that takes an id, or a list of ids, for `id`.
fn of_id(id: &str) -> Vec<Request> {
    let [hex, note, short] = forms(id);
    let get = |target: String| Request {
        method: "GET",
        target,
        body: String::new(),
    };
    let mut requests: Vec<Request> = [
        format!("/v1/events/{hex}"),
        format!("/v1/events/{note}"),
        format!("/v1/events/{short}"),
        format!("/v1/events/{hex}/relays"),
        format!("/v1/events?ids={hex}"),
        format!("/v1/events?ids={hex},{}", self::id(1)),
        format!("/v1/events/count?ids={hex}"),
        format!("/v1/resolve?q={hex}"),
        format!("/v1/resolve?q={note}"),
        format!("/v1/resolve?q={short}"),
        format!("/events/{hex}"),
        format!("/events?ids={hex}"),
        format!("/go?q={hex}"),
        format!("/go?q={note}"),
        format!("/go?q={short}"),
    ]
    .map(get)
    .into();
    requests.push(Request {
        method: "POST",
        target: "/v1/events/query".to_owned(),
        body: json!({ "ids": [hex] }).to_string(),
    });
    requests
}

/// What `text` says of a restricted event that `asked` does not hold: an id, the time of one, or its words.
fn told(text: &str, asked: &str) -> Vec<String> {
    let of = |e: Ev| [e.id, e.created_at.to_string(), format!("30078:{WRITER}")];
    let words = hidden().into_iter().flat_map(of).chain([MARK.to_owned()]);
    words
        .filter(|word| text.contains(word.as_str()) && !asked.contains(word.as_str()))
        .collect()
}

// Property: no route and no page of the router, asked by its path, by id, coordinate, author, `p` and `t` tag, kind, time,
// word and arrival, tells a request without a token of a restricted event. An id of one is not found, and its coordinate
// and a filter of its kinds alone get the word of the refusal. With a token each parameter gives them. Source of truth:
// the route table and the OpenAPI document of the code, and docs/spec/security.md#public-mode.
#[tokio::test(flavor = "multi_thread")]
async fn no_restricted_event_without_a_token() {
    let db = record(true).await;
    let addr = serve(&db).await;
    let requests = requests(RESTRICTED.len());
    let asked = |r: &Request| format!("{} {} {}", r.method, r.target, r.body);
    let anonymous = answers(addr, &requests, None).await;
    let mut refused = 0;
    for (request, answer) in requests.iter().zip(&anonymous) {
        let (asked, text) = (asked(request), answer.text());
        assert!(
            answer.status < 500 && answer.status != 429,
            "{asked}: {text}"
        );
        assert_eq!(told(text, &asked), Vec::<String>::new(), "{asked}: {text}");
        if request.target.starts_with("/v1/events/")
            && !request.target.contains("/count")
            && request.method == "GET"
        {
            let is_coordinate = ["/30078:", "/naddr1"]
                .iter()
                .any(|c| request.target.contains(c));
            let (status, problem) = match is_coordinate {
                true => (401, "/docs/problems#restricted-kind"),
                false => (404, "/docs/problems#not-found"),
            };
            assert_eq!(answer.status, status, "{asked}: {text}");
            assert_eq!(answer.json()["type"], problem, "{asked}");
            refused += 1;
        }
    }
    // the event and its relays, by four ids and one coordinate, and with a parameter that aims at a time
    assert!(refused >= 10, "{refused}");
    // the pages of the kinds have their numbers: an error would tell nothing by itself
    let of_kinds = requests.iter().zip(&anonymous);
    let of_kinds: Vec<(&str, u16)> = of_kinds
        .filter(|(r, _)| r.target.starts_with("/kinds") && !r.target.contains('?'))
        .map(|(r, answer)| (&*r.target, answer.status))
        .collect();
    assert_eq!(of_kinds.len(), 1 + KINDS.len(), "{of_kinds:?}");
    assert!(
        of_kinds.iter().all(|(_, status)| *status == 200),
        "{of_kinds:?}"
    );

    let of_lists: Vec<Request> = requests
        .into_iter()
        .filter(|r| r.target.starts_with("/v1/events?") || !r.body.is_empty())
        .filter(|r| !r.target.contains("/count"))
        .collect();
    let with_token = answers(addr, &of_lists, Some(READ)).await;
    // every parameter gives each of them, but the coordinate, which names one event
    let ids: Vec<String> = hidden().into_iter().map(|e| e.id).collect();
    for path in ["/v1/events?", "/v1/events/query"] {
        let mut short = Vec::new();
        for (r, answer) in of_lists.iter().zip(&with_token) {
            if !r.target.starts_with(path) {
                continue;
            }
            let text = answer.text();
            assert!(answer.status == 200, "{}: {text}", asked(r));
            let has = |id: &&String| text.contains(&format!("\"id\":\"{id}\""));
            if ids.iter().filter(has).count() < ids.len() {
                short.push(asked(r));
            }
        }
        assert!(
            short.len() == 1 && short[0].contains("coordinates"),
            "{short:?}"
        );
    }

    let list = |body: Value| async move {
        let request = [Request {
            method: "POST",
            target: "/v1/events/query".to_owned(),
            body: body.to_string(),
        }];
        answers(addr, &request, None).await.remove(0).ok()
    };
    let kinds: Vec<u16> = RESTRICTED.map(|k| k.0).to_vec();
    let of_kinds = list(json!({ "kinds": kinds })).await;
    assert_eq!(of_kinds["items"], Value::Null);
    assert_eq!(of_kinds["missing"], json!({ "items": "restricted_kind" }));
    let unknown = "ab".repeat(32);
    let named = list(json!({ "ids": [id(0x20), unknown, id(1)] })).await;
    assert_eq!(named["items"].as_array().unwrap().len(), 1);
    assert_eq!(named["not_found"], json!([id(0x20), unknown]));
    assert_eq!(named["restricted"], json!([]));
    assert_eq!(named["restricted_kinds"], json!(kinds));
    // the kind stands in a coordinate, so one that no event has gets the same answer, and a guess tells nothing
    let (coordinate, none) = (
        format!("30078:{WRITER}:{MARK}"),
        format!("30078:{WRITER}:none"),
    );
    let named = list(json!({ "coordinates": [coordinate, none] })).await;
    assert_eq!(named["items"], json!([]));
    assert_eq!(named["not_found"], json!([]));
    assert_eq!(named["restricted"], json!([coordinate, none]));
    let pages = [coordinate, none].map(|coordinate| {
        let names = |path: &str| Request {
            method: "GET",
            target: format!("{path}/{coordinate}"),
            body: String::new(),
        };
        [names("/v1/events"), names("/events")]
    });
    for answer in answers(addr, pages.as_flattened(), None).await {
        assert_eq!(answer.status, 401, "{}", answer.text());
        assert!(
            answer.text().contains("only with a token"),
            "{}",
            answer.text()
        );
    }
}

// Property: without a token every route and page answers an id of a restricted event as an id that nothing has: the same
// status, the same headers, and the same body but for the id itself and the time of the read. The answer says that a token may open it. With a
// token the first is an event and the second is not. Source of truth: docs/spec/api.md#without-a-token, and the two
// answers beside each other.
#[tokio::test(flavor = "multi_thread")]
async fn an_id_tells_nothing() {
    let db = record(true).await;
    let addr = serve(&db).await;
    let mut asked = Vec::new();
    // an id of each kind, each beside one of its own length that nothing has
    for n in 0..RESTRICTED.len() {
        asked.extend([id(0x20 + n), id(0x60 + n)]);
    }
    // the clock and the number of a request, and what follows from the bytes of a body that holds it
    const OWN: [&str; 5] = [
        "date",
        "x-request-id",
        "x-bigbrotr-as-of-ms",
        "etag",
        "content-length",
    ];
    let said = |id: &str, answer: &Answer| -> String {
        let mut headers = answer.headers.clone();
        headers.retain(|(name, _)| !OWN.contains(&name.as_str()));
        // the time that a read took is the one that a client measures
        let body = match serde_json::from_str::<Value>(answer.text()) {
            Ok(mut doc) => {
                strip(&mut doc, "ms");
                doc.to_string()
            }
            Err(_) => answer.text().to_owned(),
        };
        let mut text = format!("{} {headers:?}\n{body}", answer.status);
        for form in forms(id) {
            text = text.replace(&form, "ID");
        }
        for form in forms(id) {
            // a page cuts an id
            text = text
                .replace(&form[..8], "ID")
                .replace(&form[form.len() - 4..], "ID");
        }
        for own in ["x-request-id", "x-bigbrotr-as-of-ms"] {
            if let Some(own) = answer.header(own) {
                text = text.replace(own, "OWN");
            }
        }
        text
    };
    // also the walk by arrival, up to an end: a cursor would hold the hash of the filter, and so of the id
    let end = T0 + 1_000 * 0x30;
    let asks = |id: &str| -> Vec<Request> {
        let mut requests = of_id(id);
        requests.push(Request {
            method: "GET",
            target: format!("/v1/events?ids={id}&sort=arrived_ms&arrived_until={end}"),
            body: String::new(),
        });
        requests
    };
    let mut seen = 0;
    for pair in asked.chunks(2) {
        let [hidden, unknown] = [&pair[0], &pair[1]];
        // a page says the minute, which can pass between the two
        for left in (0..3).rev() {
            let of_hidden = answers(addr, &asks(hidden), None).await;
            let of_unknown = answers(addr, &asks(unknown), None).await;
            let of_hidden: Vec<String> = of_hidden.iter().map(|a| said(hidden, a)).collect();
            let of_unknown: Vec<String> = of_unknown.iter().map(|a| said(unknown, a)).collect();
            if of_hidden != of_unknown && left > 0 {
                continue;
            }
            for ((request, a), b) in asks(hidden).iter().zip(&of_hidden).zip(&of_unknown) {
                assert_eq!(a, b, "{}", request.target);
                if a.starts_with("404") {
                    let text = "not stored here, or of a kind that is shown only with a token";
                    assert!(a.contains(text), "{}: {a}", request.target);
                    seen += 1;
                }
                // no word of the list says that it is not stored
                if request.target.starts_with("/events?ids=") {
                    let text = "Not stored here, or shown only with a token";
                    assert!(a.contains(text), "{}: {a}", request.target);
                    assert!(!a.contains("No stored event"), "{}: {a}", request.target);
                }
            }
            break;
        }
        let one = [Request {
            method: "GET",
            target: format!("/v1/events/{hidden}"),
            body: String::new(),
        }];
        assert_eq!(answers(addr, &one, Some(READ)).await[0].status, 200);
        let one = [Request {
            method: "GET",
            target: format!("/v1/events/{unknown}"),
            body: String::new(),
        }];
        let none = answers(addr, &one, Some(READ)).await.remove(0);
        assert!(
            none.status == 404 && !none.text().contains("token"),
            "{}",
            none.text()
        );
    }
    assert_eq!(seen, 7 * RESTRICTED.len());
}

// Property: no table and no view gives the anonymous user of the engine a row of a restricted event, or its id, coordinate
// or words: the engine refuses it those that no answer reads, and the others hide the rows. The operator's user finds them
// in each locator and each view of the events. Source of truth: the list of the tables and views that the engine gives, and
// the events of this file.
#[tokio::test(flavor = "multi_thread")]
async fn no_restricted_event_without_a_token_by_sql() {
    let db = &record(true).await;
    db.make_views().await;
    let names: Vec<String> = db
        .clickhouse()
        .query(
            "SELECT name FROM system.tables WHERE database = currentDatabase() AND engine != 'Dictionary' \
             AND NOT match(create_table_query, '\\\\{[a-z_]+:') ORDER BY name",
        )
        .fetch_all()
        .await
        .unwrap();
    let mut froms: Vec<String> = names.iter().map(|name| format!("`{name}`")).collect();
    for e in hidden() {
        froms.push(format!("bb_event_by_id(id = '{}')", e.id));
        froms.push(format!("bb_sightings_of(id = '{}')", e.id));
        froms.push(format!(
            "bb_events_of(author = '{WRITER}', kinds = [{}])",
            e.kind
        ));
    }
    assert!(froms.len() > 100, "{}", froms.len());
    let (reader, public) = (db.reader().await, visitor(db).await);
    // an id in hex, as a view gives it, and its first bytes, as each table has them
    let words = hidden().into_iter().flat_map(|e| {
        let first = format!("unhex('{}')", &e.id[..8]);
        [format!("'{}'", e.id), first]
    });
    let words = words.chain([format!("'30078:{WRITER}'"), format!("'{MARK}'")]);
    let any: Vec<String> = words
        .map(|word| format!("position(r, {word}) > 0"))
        .collect();
    let any = any.join(" OR ");
    let places = async |user: &str| -> (Vec<String>, usize) {
        let (mut places, mut read_by) = (Vec::new(), 0);
        let read = |from: &String| {
            let name = from.replace('\'', "\\'");
            let sql = format!(
                "SELECT '{name}' AS place FROM (SELECT formatRowNoNewline('TSV', *) AS r FROM {from}) WHERE {any} LIMIT 1"
            );
            let engine = db.clickhouse_as(user);
            async move {
                match engine.query(&sql).fetch_all::<String>().await {
                    Ok(places) => Some(places),
                    Err(e) if e.to_string().contains("ACCESS_DENIED") => None,
                    Err(e) => panic!("{sql}: {e}"),
                }
            }
        };
        let mut reads = stream::iter(froms.iter().map(read)).buffered(4);
        while let Some(read) = reads.next().await {
            read_by += usize::from(read.is_some());
            places.extend(read.into_iter().flatten());
        }
        (places, read_by)
    };
    let (seen, read_by) = places(&public).await;
    assert_eq!(seen, Vec::<String>::new());
    // the tables of its answers, and not the others
    assert!(
        (60..froms.len() - 60).contains(&read_by),
        "{read_by} of {}",
        froms.len()
    );
    let (seen, read_by) = places(&reader).await;
    assert_eq!(read_by, froms.len());
    // the bodies, the locators, the current versions and the views over them
    assert!(seen.len() > 20, "{seen:?} hold them for a token");
}

// Property: without a token a count that names an author, a receiver, a tag, an id or a text, the document of an author, an
// event that they cite and a list are the same on a record with restricted events and on one without them, and say which
// kinds they leave out. With a token each count has them, and the statistics by kind have them for everybody.
// Source of truth: the same requests on the two records, and the events of this file.
#[tokio::test(flavor = "multi_thread")]
async fn counts_do_not_tell() {
    let (with, without) = tokio::join!(record(true), record(false));
    let (with, without) = (serve(&with).await, serve(&without).await);
    let p = "%23p";
    let count = "/v1/events/count";
    // a list with no end takes the minute of the request, which can pass between the two reads
    let list = "/v1/events?until=2026-12-31";
    let of_people = [
        format!("{count}?{p}={RECEIVER}"),
        format!("{count}?{p}={RECEIVER}&by=kind"),
        format!("{count}?{p}={RECEIVER}&kinds=1,4&by=day"),
        format!("{count}?authors={WRITER}"),
        format!("{count}?authors={WRITER}&by=month"),
        format!("{count}?authors={WRITER}&{p}={RECEIVER}"),
        format!("{count}?ids={},{}", id(1), id(0x20)),
        format!("{count}?%23t={MARK}"),
        format!("{count}?search={WORD}"),
        format!("{count}?search={WORD}&authors={WRITER}"),
        format!("{list}&search={WORD}&limit=2"),
        format!("/v1/authors/{WRITER}"),
        format!("{list}&{p}={RECEIVER}"),
        format!("{list}&authors={WRITER}&limit=1"),
        format!("{list}&authors={WRITER}&with=relays"),
        format!("/v1/events/{}", id(1)),
        format!("{count}?coordinates=30078:{WRITER}:{MARK}"),
        format!("{count}?since=2020-01-01&by=kind"),
    ];
    let get = |target: &str| Request {
        method: "GET",
        target: target.to_owned(),
        body: String::new(),
    };
    let requests: Vec<Request> = of_people.iter().map(|t| get(t)).collect();
    let settled = |answer: &Answer| {
        let mut doc = answer.ok();
        // the clock of the presence, and the time of the read
        strip(&mut doc, "at_ms");
        strip(&mut doc, "ms");
        doc
    };
    let same = [
        answers(with, &requests, None).await,
        answers(without, &requests, None).await,
    ];
    let all = json!(RESTRICTED.map(|k| k.0));
    for ((target, with), without) in of_people.iter().zip(&same[0]).zip(&same[1]) {
        let doc = settled(with);
        assert_eq!(doc, settled(without), "{target}");
        if !target.starts_with("/v1/events/01") {
            let left_out = if target.contains("kinds=1,4") {
                json!([4])
            } else {
                all.clone()
            };
            assert_eq!(doc["restricted_kinds"], left_out, "{target}");
        }
    }
    let number = |answer: &Answer| answer.ok()["count"].as_u64();
    let rows = |answer: &Answer| answer.ok()["cost"]["rows"].as_u64();
    assert!(same[0].iter().all(|answer| rows(answer).is_none()));
    let anonymous: Vec<Option<u64>> = same[0].iter().map(number).collect();
    assert_eq!(anonymous[..4], [Some(2), Some(2), Some(2), Some(2)]);
    let with_token = answers(with, &requests, Some(READ)).await;
    assert!(rows(&with_token[0]).is_some());
    let with_token: Vec<Option<u64>> = with_token.iter().map(number).collect();
    assert_eq!(with_token[..4], [Some(6), Some(6), Some(3), Some(6)]);

    // the statistics by kind name nobody, and stay whole; the events are of days after the cut
    let of_kinds = [
        get("/v1/stats/events?kinds=4&since=2026-11-01&until=2026-12-31"),
        get("/v1/stats/events?since=2026-11-01&until=2026-12-31"),
    ];
    let whole = [
        answers(with, &of_kinds, None).await,
        answers(with, &of_kinds, Some(READ)).await,
    ];
    let whole = whole.map(|of| of.iter().map(|a| without_cost(a.ok())).collect::<Vec<_>>());
    assert_eq!(whole[0], whole[1]);
    assert_eq!(whole[0][0]["items"].as_array().unwrap().len(), 1);
    let only = [get(&format!("{count}?kinds=4&authors={WRITER}"))];
    let only = answers(with, &only, None).await.remove(0).ok();
    assert_eq!(
        (&only["count"], &only["missing"]),
        (&Value::Null, &json!({ "count": "restricted_kind" }))
    );
}

/// Takes the field `name` out of every object of `doc`.
fn strip(doc: &mut Value, name: &str) {
    match doc {
        Value::Object(fields) => {
            fields.remove(name);
            fields.values_mut().for_each(|value| strip(value, name));
        }
        Value::Array(list) => list.iter_mut().for_each(|value| strip(value, name)),
        _ => {}
    }
}

/// 60,000 more events of ten kinds, three of them restricted, in one part a table: some of `WRITER`, some to `RECEIVER`,
/// some with `WORD`.
async fn fill(db: &TempDb) {
    let person = "hex(MD5(toString(n % 999)))";
    let tags = format!(
        "[['p', if(n % 7 = 0, '{RECEIVER}', lower({person}))], ['t', if(n % 11 = 0, '{MARK}', 'open')], ['e', '{}']]",
        id(1)
    );
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SETTINGS exclude_materialize_skip_indexes_on_insert = '' \
             SELECT [1, 1, 1, 7, 7, 3, 4, 1059, 1111, 30078][1 + n % 10], if(n % 50 = 0, unhex('{WRITER}'), unhex(repeat({person}, 2))), \
             {T0} - n * 3, unhex(repeat(hex(MD5(toString(n))), 2)), toFixedString('', 64), {tags}, \
             if(n % 13 = 0, '{WORD}', 'other'), 5, 'full', {INS} FROM (SELECT number AS n FROM numbers(60000))"
        ),
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) SELECT created_at, id, 1, 'live', \
         0, fromUnixTimestamp64Milli(toInt64(created_at) * 1000), ins, kind FROM events"
            .to_owned(),
    ] {
        run(db, &sql).await;
    }
    arrive(db, "created_at * 1000", "1").await;
    rebuild(db, &ALL).await;
    for table in [
        "events",
        "sightings",
        "tags",
        "by_author",
        "by_time",
        "by_arrival",
        "id_index",
    ] {
        run(db, &format!("OPTIMIZE TABLE {table} FINAL")).await;
    }
}

/// What `system.query_log` has of one statement of a user.
#[derive(Debug, clickhouse::Row, serde::Deserialize)]
struct Statement {
    query: String,
    /// A `SELECT` that ended, and not the number of a search.
    is_compared: bool,
    /// The granules that its plan selected.
    marks: u64,
    /// It opened the partition of the restricted kinds of a table that is cut by them: `FINAL` opens it to a visitor.
    opens: bool,
    /// Why the engine refused it for a policy or a setting, or nothing.
    refused: String,
}

// Property: no statement of a visitor is refused for a row policy or for a setting of its own, and none selects more than
// some granules over the same one of `reader`, whose user has no policy. The engine answers `min()` and `count()` of a
// table from its parts, and with a policy it reads the table. One is known, the number of a search beside its page: the
// core asks for it only where it costs less than the page. On each route that takes an id, that of a restricted event
// costs what the id beside it costs that nothing has, also where it would start a granule of an index with every id in
// one order. Source of truth: `SelectedMarks` of `system.query_log`, for each statement of the visitor's user over the
// routes of this build, and for the same one of `reader`; the ids of the record in the order of `id_index`; and the
// `plan` of a page with a token.
#[tokio::test(flavor = "multi_thread")]
async fn no_statement_costs_a_visitor_more() {
    const SOME: u64 = 12;
    let db = record(true).await;
    fill(&db).await;
    let addr = serve(&db).await;
    let (reader, visitor) = (db.reader().await, db.reader_public().await);
    // Outside the workloads of the readers: on four cores all the reads of a server have two CPU slots, and each statement
    // here would wait for those of every test beside this one. No number of this test is of a slot: the plan of a
    // statement selects its granules before a thread asks for one. The cache of the granules with no match would make a
    // statement of `reader` cheaper after another one, and a visitor has none.
    for (user, profiles) in [
        (&reader, "PROFILE 'bb_reader', PROFILE 'bb_reader_modes'"),
        (&visitor, "PROFILE 'bb_public', max_execution_time = 3600"),
    ] {
        let own = "use_query_condition_cache = 0, workload = 'default'";
        run(
            &db,
            &format!("ALTER USER {user} SETTINGS {profiles}, {own}"),
        )
        .await;
    }
    let more = [
        "/v1/events?sort=arrived_ms".to_owned(),
        "/v1/events?relay=wss://r1.example.com".to_owned(),
        "/v1/events/count?by=kind".to_owned(),
        format!("/v1/events?authors={WRITER}&kinds=1&with=relays"),
        format!("/v1/events?%23p={RECEIVER}&authors={WRITER}"),
        format!("/v1/events/count?%23p={RECEIVER}&by=day"),
    ];
    let more = more.map(|target| Request {
        method: "GET",
        target,
        body: String::new(),
    });
    let with_token = answers(addr, &more, Some(READ)).await;
    let without = answers(addr, &more, None).await;
    for ((request, without), with_token) in more.iter().zip(without).zip(with_token) {
        let (target, said) = (&request.target, without.text());
        assert_eq!(without.status, 200, "{target}: {said}");
        let plan = |answer: &Answer| answer.json()["plan"].clone();
        assert_eq!(plan(&without), plan(&with_token), "{target}");
    }
    // a second restricted event gives the same statements with another id
    answers(addr, &requests(1), None).await;

    let logged = |user: &str| {
        format!(
            "WITH (SELECT groupArray(concat(database, '.', name, '.1')) FROM system.tables \
                   WHERE database = currentDatabase() AND partition_key = 'restricted') AS restricted \
             SELECT query, toBool(max(type = 'QueryFinish' AND query_kind = 'Select' \
                      AND query NOT LIKE '%count() FROM %.events WHERE hasAllTokens%')) AS is_compared, \
                    max(ProfileEvents['SelectedMarks']) AS marks, toBool(max(hasAny(partitions, restricted))) AS opens, \
                    anyIf(exception, exception_code IN (164, 497)) AS refused \
             FROM system.query_log WHERE event_date >= today() - 1 AND current_database = ? AND user = '{user}' \
               AND type != 'QueryStart' GROUP BY query"
        )
    };
    let of_visitor: Vec<Statement> = db.query_log(&logged(&visitor), 1).await;
    let refused: Vec<_> = of_visitor
        .iter()
        .filter(|s| !s.refused.is_empty())
        .collect();
    assert!(refused.is_empty(), "{refused:?}");
    let opened: Vec<_> = of_visitor.iter().filter(|s| s.opens).collect();
    assert!(
        opened.is_empty(),
        "a visitor's read of the restricted rows: {opened:?}"
    );
    let statements: Vec<&Statement> = of_visitor.iter().filter(|s| s.is_compared).collect();
    assert!(statements.len() > 100, "{}", statements.len());
    let again = statements.iter().map(|s| {
        let query = db.clickhouse_as(&reader).query(&s.query.replace('?', "??"));
        async move { query.execute().await.unwrap() }
    });
    stream::iter(again)
        .buffer_unordered(4)
        .collect::<()>()
        .await;
    let of_reader: Vec<Statement> = db.query_log(&logged(&reader), statements.len()).await;
    let of_reader: HashMap<&str, &Statement> = of_reader.iter().map(|s| (&*s.query, s)).collect();
    let marks: Vec<(u64, u64, &str)> = statements
        .iter()
        .map(|s| (s.marks, of_reader[&*s.query].marks, &*s.query))
        .collect();
    let dearer: Vec<_> = marks.iter().filter(|m| m.0 > m.1 + SOME).collect();
    assert!(
        dearer.is_empty(),
        "granules of the visitor, of the reader: {dearer:?}"
    );
    let hides = marks.iter().any(|(visitor, reader, _)| visitor < reader);
    assert!(hides, "the policy closes no granule to the visitor");
    assert!(
        of_reader.values().any(|s| s.opens),
        "no statement of the reader opens the restricted rows"
    );

    // `id_index` has a granule for each 256 rows, and the first one starts below every id
    let restricted = RESTRICTED.map(|k| k.0.to_string()).join(", ");
    let starts = format!(
        "SELECT lower(hex(id)) FROM (SELECT id, kind, row_number() OVER (ORDER BY id) AS n FROM events) \
         WHERE kind IN ({restricted}) AND n > 256 AND n % 256 = 1 ORDER BY id LIMIT 3"
    );
    let starts: Vec<String> = db.clickhouse().query(&starts).fetch_all().await.unwrap();
    assert_eq!(starts.len(), 3);
    let mut ids = Vec::new();
    for hidden in starts {
        // no id of the record is between them; one of `fill` is its first half two times
        let next = u32::from_str_radix(&hidden[..8], 16).unwrap() + 1;
        let unknown = format!("{next:08x}{}", &hidden[8..32]).repeat(2);
        ids.extend([hidden, unknown]);
    }
    let firsts: Vec<String> = ids.iter().map(|id| format!("'{}'", &id[..8])).collect();
    // The page of a list has the number of its events beside its rows. It sends that read only when it gets to it before
    // the rows are there, so on a slow host. So this page comes last, and then each different statement counts once: a read
    // of another form or of another cost shows. Its rows are the read of `/v1/events?ids=`, which counts run by run.
    let is_list = |request: &Request| request.target.starts_with("/events?ids=");
    for (of_list, each, status) in [(false, "", 404), (true, "DISTINCT", 200)] {
        for id in &ids {
            let mut requests = of_id(id);
            requests.retain(|request| is_list(request) == of_list);
            let answers = answers(addr, &requests, None).await;
            assert_eq!(answers[0].status, status, "{id}");
        }
        let sql = format!(
            "SELECT arrayJoin([{}]) AS first, count(), sum(marks), sum(read_rows) FROM \
             (SELECT {each} query, ProfileEvents['SelectedMarks'] AS marks, read_rows FROM system.query_log \
              WHERE event_date >= today() - 1 AND current_database = ? AND user = '{visitor}' AND type = 'QueryFinish') \
             WHERE position(query, first) > 0 GROUP BY first ORDER BY first",
            firsts.join(", ")
        );
        // in the order of the ids: a hidden one, then the unknown one beside it
        let costs: Vec<(String, u64, u64, u64)> = db.query_log(&sql, ids.len()).await;
        assert_eq!(costs.len(), ids.len(), "{costs:?}");
        for pair in costs.chunks(2) {
            let of = |n: usize| (pair[n].1, pair[n].2, pair[n].3);
            assert!(of_list || of(1).0 > 15, "the reads of an id: {pair:?}");
            assert_eq!(of(0), of(1), "{pair:?}");
        }
    }
}
