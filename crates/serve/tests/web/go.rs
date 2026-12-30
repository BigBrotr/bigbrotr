//! The universal box (docs/spec/web.md#home), and what is never in an address, over a socket.

use std::collections::BTreeSet;
use std::net::SocketAddr;

use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::url::escape;
use bigbrotr_core::{EventId, PubKey};

use crate::common::{Answer, get, send};
use crate::first_day::{first_hour, serve};
use crate::links::out_of_place;
use crate::markup::{said, tags, within};
use crate::recorded::{self, AUTHOR};

const FORM: &str = "content-type: application/x-www-form-urlencoded";

async fn typed(addr: SocketAddr, path: &str, name: &str, input: &str) -> Answer {
    let body = format!("{name}={}", escape(input));
    send(addr, "POST", path, &[FORM], &body).await
}

fn bytes(hex: &str) -> [u8; 32] {
    match nip19::decode(hex) {
        Ok(Input::Hex(id)) => id.0,
        other => panic!("{other:?}"),
    }
}

// Property (`web::box_takes_what_people_paste`): each form that a person pastes leads to its thing, in one step from the
// box and by a link, and a text to the search or to the page that says why there is none; the three answers about a relay
// stand apart. Source of truth: the table of docs/spec/web.md#home and the events and relays of the first hour.
#[tokio::test]
async fn box_takes_what_people_paste() {
    let db = first_hour().await;
    let addr = serve(&db).await;
    let hex = recorded::id(3);
    let note = nip19::encode(&Input::Event(EventId(bytes(&hex))));
    let npub = nip19::encode(&Input::Author(PubKey(bytes(AUTHOR))));
    let (event, author) = (format!("/events/{hex}"), format!("/authors/{npub}"));
    let draft = format!("30024:{AUTHOR}:x");
    let naddr = format!("/events/{}", escape(&draft));
    let mut opened = BTreeSet::new();
    for (input, target) in [
        (hex.clone(), event.as_str()),
        (hex.to_uppercase(), &event),
        (format!(" {note} "), &event),
        (format!("nostr:{note}"), &event),
        (
            format!("look at https://njump.example/{note}, please"),
            &event,
        ),
        (npub.clone(), &author),
        (format!("nostr:{npub}"), &author),
        (format!("https://client.example/p/{npub}?x=1"), &author),
        (AUTHOR.to_owned(), &author),
        (draft, &naddr),
        ("r1.example".to_owned(), "/relays/wss/r1.example"),
        ("WSS://R1.example:443/".to_owned(), "/relays/wss/r1.example"),
        ("https://r1.example/".to_owned(), "/relays/wss/r1.example"),
        ("kind 1".to_owned(), "/kinds/1"),
        ("kind:1".to_owned(), "/kinds/1"),
        ("7".to_owned(), "/kinds/7"),
        ("Short Text Note".to_owned(), "/kinds/1"),
        ("#Nostr".to_owned(), "/events?%23t=nostr"),
    ] {
        let answer = typed(addr, "/go", "q", &input).await;
        let to = (answer.status, answer.header("location"));
        assert_eq!(to, (303, Some(target)), "{input}: {}", answer.text());
        let link = get(addr, &format!("/go?q={}", escape(&input))).await;
        assert_eq!((link.status, link.header("location")), to, "{input}");
        if opened.insert(target) {
            assert_eq!(get(addr, target).await.status, 200, "{input}: {target}");
        }
    }
    let broken = note.replace(&note[20..21], if &note[20..21] == "q" { "p" } else { "q" });
    for (input, status, says) in [
        ("waits.example", 404, "census has not checked this URL yet"),
        (
            "nowhere.example",
            404,
            "no relay that this installation knows, and no other name of one",
        ),
        ("wss://127.0.0.1", 404, "No relay can have this address"),
        ("name@example.org", 200, "A NIP-05 name is not resolved"),
        (broken.as_str(), 404, "This id is not whole"),
        ("two words", 200, "search"),
        ("", 200, "The forms it takes"),
    ] {
        let answer = typed(addr, "/go", "q", input).await;
        assert_eq!(answer.status, 303, "{input}: {}", answer.text());
        let page = get(addr, answer.header("location").unwrap()).await;
        let text = said(within(&tags(page.text()), "main"));
        assert_eq!(page.status, status, "{input}: {text}");
        assert_eq!(text.contains("HTTP"), status != 200, "{input}: {text}");
        assert!(text.contains(says), "{input}: {says}: {text}");
    }
    assert_eq!(get(addr, "/go?q=1&x=1").await.status, 400);
}

// Property (`web::no_secret_in_a_url`): a secret key in any form that a person can paste, in the box or in a field of the
// filter, gets a page with status 400: no answer sends the browser to another address, repeats the key or names a site
// that may read it, and none reaches an engine, whose log keeps what it is asked: ClickHouse has no statement with it, and
// the page is the same with PostgreSQL gone. 64 hex characters that name nothing here can be one, so they get into no
// address either. Source of truth: the bytes of the answers, `system.query_log`, and the vector of NIP-19.
#[tokio::test]
async fn no_secret_in_a_url() {
    let db = first_hour().await;
    let addr = serve(&db).await;
    let key = "vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
    let hex = "67dea2ed018072d675f5415ecfaed7d2597555e202d85b3d65ea4e58d2d92ffa";
    let secrets = [
        format!("nsec1{key}"),
        format!("NSEC1{}", key.to_uppercase()),
        format!("nostr:nsec1{key}"),
        format!("my key is nsec1{key} ok"),
        format!("https://client.example/nsec1{key}"),
        format!("nsec {hex}"),
        format!("nsec 1 {} {}", &key[..29], &key[29..]),
        format!("private key: {hex}"),
        format!("ncryptsec1{key}"),
        format!("bunker://{hex}?relay=wss://r1.example&secret=abcdef"),
    ];
    let is_clean = |answer: &Answer| {
        assert_eq!(answer.status, 400, "{}", answer.text());
        assert_eq!(answer.header("location"), None);
        let text = answer.text().to_ascii_lowercase();
        for part in [&key[..12], &hex[..12], "abcdef"] {
            assert!(!text.contains(part), "{part}: {text}");
        }
        assert!(text.contains("this looks like a secret key"), "{text}");
        assert!(!text.contains("14 days"), "{text}");
        let all = answer
            .headers
            .iter()
            .map(|(name, value)| format!("{name}: {value}"));
        let all: Vec<String> = all.collect();
        assert!(!all.join("\n").to_ascii_lowercase().contains(&key[..12]));
    };
    for secret in &secrets {
        is_clean(&typed(addr, "/go", "q", secret).await);
        is_clean(&get(addr, &format!("/go?q={}", escape(secret))).await);
        for field in ["search", "authors", "ids", "%23t", "relay"] {
            is_clean(&typed(addr, "/events", field, secret).await);
        }
        is_clean(&get(addr, &format!("/events?search={}", escape(secret))).await);
    }
    let logged = async |part: &str, rows| -> Vec<String> {
        let sql = format!(
            "SELECT query FROM system.query_log WHERE type != 'QueryStart' AND current_database = ? \
             AND query ILIKE '%{part}%' AND query NOT LIKE '%system.query_log%'"
        );
        db.query_log(&sql, rows).await
    };
    // an id that nothing has is asked for, and as much of it as the parts of the key below stands in the log
    let id = "ab".repeat(32);
    let page = typed(addr, "/events", "ids", &id).await;
    let page = get(addr, page.header("location").unwrap()).await;
    assert_eq!(page.status, 200, "{}", page.text());
    assert!(!logged(&id[..12], 1).await.is_empty());
    for part in [&key[..12], &hex[..12], "abcdef"] {
        assert_eq!(logged(part, 0).await, Vec::<String>::new(), "{part}");
    }
    let end = "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
               WHERE datname = current_database() AND pid <> pg_backend_pid()";
    // `ALTER DATABASE` does not close the one of its own connection
    let allow = |on: bool| {
        format!("UPDATE pg_database SET datallowconn = {on} WHERE datname = current_database()")
    };
    db.postgres().batch_execute(&allow(false)).await.unwrap();
    db.postgres().batch_execute(end).await.unwrap();
    for secret in &secrets {
        is_clean(&typed(addr, "/go", "q", secret).await);
        is_clean(&typed(addr, "/events", "search", secret).await);
    }
    db.postgres().batch_execute(&allow(true)).await.unwrap();

    let nothing = typed(addr, "/go", "q", hex).await;
    assert_eq!((nothing.status, nothing.header("location")), (404, None));

    // the form of another site opens a page, and its script reads nothing of it
    let body = format!("q={}", recorded::id(3));
    let site = "origin: https://evil.example";
    let foreign = send(addr, "POST", "/go", &[FORM, site], &body).await;
    assert_eq!(foreign.header("access-control-allow-origin"), None);
    assert!(foreign.header("set-cookie").is_none());
}

// Property (`web::refused_filter_keeps_the_form`): the form of the list sends the reader to the address of the filter, and
// a filter that nobody can read answers with the form, open, each value as it was written, and a sentence that quotes the
// wrong one. Source of truth: docs/spec/web.md#events.
#[tokio::test]
async fn refused_filter_keeps_the_form() {
    let db = first_hour().await;
    let addr = serve(&db).await;
    let sent = "search=&ids=&authors=&kinds=1%2C+7&%23t=&since=&limit=&sort=created_at";
    let to = send(addr, "POST", "/events", &[FORM], sent).await;
    assert_eq!(
        (to.status, to.header("location")),
        (303, Some("/events?kinds=1,7"))
    );
    let sent = "search=two+words&kinds=note&since=yesterday&%23t=nostr";
    let to = send(addr, "POST", "/events", &[FORM], sent).await;
    let to = to.header("location").unwrap().to_owned();
    let answer = get(addr, &to).await;
    assert_eq!(answer.status, 400, "{}", answer.text());
    let page = tags(answer.text());
    let text = said(&page);
    assert!(
        text.contains("note is not a kind: a number from 0 to 65535."),
        "{text}"
    );
    assert!(text.contains("yesterday is not Unix seconds"), "{text}");
    assert!(!text.contains("Filter: none"), "{text}");
    let value = |id: &str| page.iter().find(|t| t.get("id") == Some(id))?.get("value");
    assert_eq!(value("f-kinds"), Some("note"));
    assert_eq!(value("f-since"), Some("yesterday"));
    assert_eq!(value("f-search"), Some("two words"));
    assert_eq!(value("f-#t"), Some("nostr"));
    let form = page.iter().find(|t| t.is("filters")).unwrap();
    assert_eq!(form.get("open"), Some(""));

    // each field alone can be read, and the two together cannot
    let sent = "search=two+words&sort=arrived_ms";
    let to = send(addr, "POST", "/events", &[FORM], sent).await;
    let answer = get(addr, to.header("location").unwrap()).await;
    assert_eq!(answer.status, 400, "{}", answer.text());
    let page = tags(answer.text());
    assert!(out_of_place(&page).is_none(), "{:?}", out_of_place(&page));
    let field = page.iter().find(|t| t.get("id") == Some("f-search"));
    assert_eq!(field.unwrap().get("value"), Some("two words"));
    assert!(
        said(&page).contains("a search is in the order of"),
        "{}",
        said(&page)
    );
}
