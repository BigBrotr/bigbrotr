//! A secret path of a relay in every tag that can name one: what the answers of this installation make of it.

use serde_json::{Value, json};

use crate::access::signed;
use crate::common::{OPS, asked, get};
use crate::place::{OTHER, with_secret_relays};
use crate::public::open;
use crate::record::{ALL, rebuild_day, run};
use crate::recorded::D;
use crate::story::{SECRET, event, id};

const AUTHOR: &str = "7c7c7c7c7c7c7c7c7c7c7c7c7c7c7c7c7c7c7c7c7c7c7c7c7c7c7c7c7c7c7c7c";
/// 2021-02-01
const AT: u64 = 1_612_137_600;
/// The number of the first event.
const FIRST: u32 = 900;
/// A host so long that the 64 characters which the nights keep end inside the secret path.
const LONG: &str = "a-relay-with-a-name-of-some-length.example";

/// The kind and the tags of an event for each way in which a tag names a relay.
fn events() -> Vec<(u16, Value)> {
    let url = format!("wss://nwc.example/{SECRET}");
    let long = format!("wss://{LONG}/{SECRET}");
    let (other, cited) = ("cd".repeat(32), id(crate::story::NOTE));
    let request = json!({"tags": [["relays", url, long]], "kind": 9734}).to_string();
    vec![
        (10_002, json!([["r", url], ["r", long, "write"]])),
        (10_050, json!([["relay", url], ["relay", long]])),
        (30_002, json!([["d", "mine"], ["relay", url]])),
        (
            3,
            json!([
                ["p", other, format!("WSS://nwc.example:443/{SECRET}?a")],
                ["p", AUTHOR, SECRET]
            ]),
        ),
        (
            1,
            json!([
                ["e", cited, url, "reply"],
                ["p", other, url],
                ["q", cited, url],
                ["t", url],
                ["client", url]
            ]),
        ),
        (
            1,
            json!([
                ["a", format!("30002:{AUTHOR}:mine"), url],
                ["r", url],
                ["client", "a", "b", url],
                [url, "a name"]
            ]),
        ),
        (1_984, json!([["p", other, url], ["e", cited, long]])),
        (9_734, json!([["relays", url, long], ["p", other]])),
        (9_735, json!([["p", other], ["description", request]])),
        (62, json!([["relay", url]])),
        (30_166, json!([["d", url], ["n", "clearnet"]])),
    ]
}

/// `tags` in a statement.
fn literal(tags: &Value) -> String {
    let text = |text: &Value| {
        let text = text.as_str().unwrap().replace('\\', "\\\\");
        format!("'{}'", text.replace('\'', "\\'"))
    };
    let list = |all: Vec<String>| format!("[{}]", all.join(", "));
    let tags = tags.as_array().unwrap().iter();
    list(
        tags.map(|tag| list(tag.as_array().unwrap().iter().map(text).collect()))
            .collect(),
    )
}

/// What a night keeps of the names and the values of their tags.
fn counted(events: &[(u16, Value)]) -> Vec<String> {
    let cut = |text: &str| text.chars().take(64).collect::<String>().replace('?', "??");
    let mut sql = Vec::new();
    for (kind, tags) in events {
        for tag in tags.as_array().unwrap() {
            let text = |i: usize| cut(tag[i].as_str().unwrap_or_default());
            let (name, value) = (text(0), text(1));
            sql.push(format!(
                "INSERT INTO tag_month (month, tag, kind, number, events, tags) VALUES (202102, '{name}', {kind}, 2, 7, 7)"
            ));
            sql.push(format!(
                "INSERT INTO tag_30_days (month, tag, number, events, pubkeys, tag_values) VALUES (202103, '{name}', 2, 7, 7, 1)"
            ));
            sql.push(format!(
                "INSERT INTO tag_value_30_days (month, tag, value, number, events, pubkeys) VALUES (202103, '{name}', '{value}', 2, 7, 7)"
            ));
            if *kind == 1_984 {
                let word: String = tag[2].as_str().unwrap().chars().take(32).collect();
                sql.push(format!(
                    "INSERT INTO facet_month (month, facet, kind, value, number, events) VALUES (202102, 'report', 1984, '{word}', 2, 7)"
                ));
            }
        }
    }
    sql
}

/// Whether `text` has a part of a secret path: also the start that a cut leaves of one.
fn tells(text: &str) -> bool {
    let text = text.to_lowercase();
    let cut = format!("{LONG}/{}", &SECRET[..1]);
    [&SECRET[..8], &OTHER[..8], &SECRET[20..], &cut]
        .iter()
        .any(|part| text.contains(part))
}

// Property: what we make of the tags of an event tells a stranger no part of the secret path of a relay: not the relay of a
// follow, not a name or a value of a tag in the counts, no link of a page. The tags of the event stand as their author signed
// them. The operator gets the path, so it is there to be hidden. A search does not say either that the relay is known here.
// Source of truth: docs/spec/api.md#access, and the events written here.
#[tokio::test]
async fn no_answer_tells_a_secret_path_that_a_tag_names() {
    let db = with_secret_relays().await;
    let events = events();
    for (n, (kind, tags)) in (FIRST..).zip(&events) {
        let tags = literal(tags);
        run(
            &db,
            &event(AUTHOR, n, *kind, AT + u64::from(n), &tags, "", "full"),
        )
        .await;
    }
    let current = format!(
        "INSERT INTO current SELECT kind, pubkey, '', max((created_at, bitNot(id))), 1 FROM events \
         WHERE pubkey = unhex('{AUTHOR}') AND kind IN (3, 10002, 10050) GROUP BY kind, pubkey"
    );
    for sql in counted(&events).into_iter().chain([current]) {
        run(&db, &sql).await;
    }
    rebuild_day(&db, &ALL, D.into()).await;
    let addr = open(&db).await;

    let (mut told, mut found) = (Vec::new(), Vec::new());
    let places = [
        format!("/event/{}", id(FIRST + 3)),
        format!("/event/{}", id(FIRST + 4)),
        format!("/event/{}", id(FIRST + 5)),
        format!("/pubkey/{AUTHOR}"),
        "/events".to_owned(),
        "/kind/1984".to_owned(),
        "/tags".to_owned(),
        "/tag/r".to_owned(),
        "/tag/relay".to_owned(),
        "/tag/description".to_owned(),
    ];
    for address in &places {
        let ours = |text: &str| {
            let mut doc: Value = serde_json::from_str(text).unwrap();
            signed(&mut doc);
            tells(&doc.to_string())
        };
        let data = get(addr, &format!("/v1{address}")).await;
        assert_eq!(data.status, 200, "{address}: {}", data.text());
        let page = get(addr, address).await;
        let values = page.text().split("=\"").skip(1);
        let links = values.filter_map(|rest| rest.split('"').next()).any(tells);
        // the page of an event prints what its author signed
        let words = !address.starts_with("/event/") && tells(page.text());
        if ours(data.text()) || links || words {
            found.push(address);
        }
        if ours(asked(addr, &format!("/v1{address}"), OPS).await.text()) {
            told.push(address);
        }
    }
    let file = get(addr, "/v1/tag/r?list=values&format=csv").await;
    assert!(!tells(file.text()), "{}", file.text());
    assert!(found.is_empty(), "{found:#?}");
    let [follows, _, _, pubkey, _, kind, tags, r, relay, description] = &places;
    for address in [follows, pubkey, kind, tags, r, relay, description] {
        assert!(told.contains(&address), "{address}: {told:?}");
    }

    for words in [
        format!("wss://nwc.example/{SECRET}"),
        format!("r1.example/{OTHER}"),
        SECRET[..12].to_owned(),
    ] {
        let nobody: String = words
            .replace(&SECRET[..4], "zzzz")
            .replace(&OTHER[..4], "zzzz");
        let mut answers = Vec::new();
        for words in [&words, &nobody] {
            let q: String = words.replace(':', "%3A").replace('/', "%2F");
            let answer = get(addr, &format!("/v1/search?q={q}")).await.ok();
            let mut answer: Value =
                serde_json::from_str(&answer.to_string().replace(words.as_str(), "words")).unwrap();
            answer.as_object_mut().unwrap().remove("as_of");
            answers.push(answer);
        }
        assert_eq!(answers[0], answers[1], "{words}");
    }
}
