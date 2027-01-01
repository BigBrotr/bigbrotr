//! The places as commands (docs/spec/cli.md#places), on real engines. What each place answers has its tests in serve.

use std::io::{BufRead, BufReader};
use std::path::Path;

use serde_json::{Value, json};

use crate::record::{self, Ev, R};
use crate::{bigbrotr, config, env, started, text};

// Property: a place answers in the terminal as a screen, as JSON and as a file; an event opens by its short id; what the
// record does not have exits 4, and a question that the place does not take exits 2 with no answer on stdout. Source of
// truth: the rows that this test writes, and docs/spec/cli.md#exit-codes.
#[tokio::test]
async fn a_place_answers_in_the_terminal() {
    let db = record::database().await;
    let now = record::now_ms();
    record::registry(&db, &[R::active(1, "wss://r1.example", 1, "up")], now).await;
    let event = Ev {
        id: record::hex_of(1, 7),
        pubkey: record::hex_of(2, 7),
        kind: 1,
        created_at: u64::try_from(now / 1000).unwrap() - 3600,
        tags: vec![],
        content: "the ferry \u{202e}left".to_owned(),
    };
    record::event(&db, &event).await;
    let file = config(&db, "places", &["wss://r1.example"], None);
    let env = env(&db, &file).await;
    let ask = |words: &str, exit: i32| {
        let words: Vec<&str> = words.split(' ').collect();
        let out = bigbrotr(&words, &env, "");
        let (said, why) = (text(&out.stdout), text(&out.stderr));
        assert_eq!(out.status.code(), Some(exit), "{words:?}: {said}{why}");
        said
    };
    let json = |words: &str| -> Value { serde_json::from_str(&ask(words, 0)).unwrap() };

    let id = &event.id;
    let screen = ask(&format!("event {id}"), 0);
    assert!(screen.contains("the ferry \\u{202e}left"), "{screen}");
    let short = format!("{}…{}", &id[..8], &id[60..]);
    assert_eq!(ask(&format!("event {short}"), 0), screen);
    let relays = ask(&format!("event {id} --relays"), 0);
    assert!(relays.contains("\nRelays"), "{relays}");
    let whole = json(&format!("event {id} --json"));
    assert_eq!(whole["event"]["id"], **id);
    let signed = json(&format!("event {id} --signed"));
    assert_eq!(signed, whole["event"]);

    let rows = ask("relays --csv", 0);
    assert!(
        rows.lines().count() == 2 && rows.contains("wss://r1.example"),
        "{rows}"
    );
    let list = json("relays --json --relays");
    assert_eq!(list["relays"]["rows"][0]["relay"], "wss://r1.example");
    assert!(ask("relay r1.example", 0).contains("r1.example"));
    assert!(!ask("installation --looks-at", 0).is_empty());

    assert_eq!(ask(&format!("event {}", "0".repeat(64)), 4), "");
    assert_eq!(ask("relay nobody.example", 4), "");
    assert_eq!(ask("event nonsense", 2), "");
    assert_eq!(ask("relays --limit 0", 2), "");
    assert_eq!(
        ask(&format!("event {id} --thread --csv --state found"), 2),
        ""
    );
}

// Property: `events` takes its filter as options or as a whole one of NIP-01, never both; `--all` prints every row once,
// under one head, page after page; `--by` counts them; `--follow` prints each one that comes, once, and goes on. Source of
// truth: the events that this test writes.
#[tokio::test]
async fn events_in_the_terminal() {
    let db = record::database().await;
    let now = record::now_ms();
    record::registry(&db, &[R::active(1, "wss://r1.example", 1, "up")], now).await;
    let second = u64::try_from(now / 1000).unwrap() - 3600;
    let event = |n: u64, kind: u16, topic: &str| Ev {
        id: record::hex_of(1, n),
        pubkey: record::hex_of(2, 7),
        kind,
        created_at: second + n,
        tags: vec![vec!["t".to_owned(), topic.to_owned()]],
        content: format!("text {n}"),
    };
    let all = [
        event(1, 1, "ferry"),
        event(2, 1, "a,b"),
        event(3, 7, "ferry"),
    ];
    for (one, batch) in all.iter().zip(now - 3_000..) {
        record::event(&db, one).await;
        record::came(&db, one, batch).await;
    }
    let file = config(&db, "events", &["wss://r1.example"], None);
    let env = env(&db, &file).await;
    let ask = |words: &[&str], exit: i32| {
        let out = bigbrotr(&[&["events"], words].concat(), &env, "");
        let (said, why) = (text(&out.stdout), text(&out.stderr));
        assert_eq!(out.status.code(), Some(exit), "{words:?}: {said}{why}");
        said
    };
    let ids = |words: &[&str]| -> Vec<String> {
        let said = ask(&[words, &["--json"]].concat(), 0);
        let said: Value = serde_json::from_str(&said).unwrap();
        let rows = said["events"]["rows"].as_array().unwrap();
        let id = |row: &Value| row["event"]["id"].as_str().unwrap().to_owned();
        rows.iter().map(id).collect()
    };
    let of =
        |which: &[usize]| -> Vec<String> { which.iter().map(|n| all[*n].id.clone()).collect() };
    assert_eq!(ids(&[]), of(&[2, 1, 0]));
    assert_eq!(ids(&["--kind", "1"]), of(&[1, 0]));
    assert_eq!(ids(&["--tag", "t=ferry", "--tag", "t=a,b"]), of(&[2, 1, 0]));
    assert_eq!(ids(&["--tag", "t=a,b"]), of(&[1]));
    let filter = json!({ "kinds": [1], "#t": ["ferry"] }).to_string();
    assert_eq!(ids(&[&filter]), of(&[0]));
    assert_eq!(ask(&[&filter, "--kind", "1"], 2), "");
    let wrong = ask(&["--json", "{"], 2);
    assert!(wrong.contains("a filter of NIP-01"), "{wrong}");
    assert!(ask(&[], 0).contains("text 3"));

    for order in ["newest", "arrival"] {
        let words = [
            "--order",
            order,
            "--arrived-since",
            "1h",
            "--limit",
            "1",
            "--all",
            "--csv",
        ];
        // the time of arrival goes with that order alone
        let words: Vec<&str> = match order {
            "newest" => [&words[..2], &words[4..]].concat(),
            _ => words.to_vec(),
        };
        let rows = ask(&words, 0);
        assert_eq!(rows.lines().count(), 4, "{order}: {rows}");
        for one in &all {
            assert_eq!(rows.matches(&one.content).count(), 1, "{order}: {rows}");
        }
    }
    let counted = ask(&["--by", "kind", "--csv"], 0);
    assert_eq!(counted.lines().count(), 3, "{counted}");

    let words = ["events", "--follow", "--arrived-since", "1h", "--json"];
    let mut child = started(Path::new("."), &words, &env);
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut next = || {
        let line: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        line["event"]["id"].as_str().unwrap().to_owned()
    };
    assert_eq!([next(), next(), next()].to_vec(), of(&[0, 1, 2]));
    let last = event(4, 1, "ferry");
    record::event(&db, &last).await;
    record::came(&db, &last, record::now_ms()).await;
    assert_eq!(next(), last.id);
    child.kill().unwrap();
    child.wait().unwrap();
}
