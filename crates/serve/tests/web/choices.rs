//! What a page of a question gives its reader to cite, to run and to download is what the page shows
//! (docs/spec/web.md#stats-page, part 6): with each choice that a question has. Over a socket.

use bigbrotr_store::testkit::TempDb;
use futures_util::{StreamExt, stream};
use serde_json::Value;

use crate::analytics::filled;
use crate::cited::cited;
use crate::common::{OPS, asked};
use crate::markup::{Tag, said, tags, within};
use crate::questions::{AT_ONCE, open_keeping, words};
use crate::recorded::AUTHOR;
use crate::zaps::receipts;

/// The page of `question` with each value of `param`, one after the other. A parameter that a question gets later stops
/// the test here until it has a value.
fn choices_of(question: &str, param: &Value) -> Vec<String> {
    let of = param["name"].as_str().unwrap();
    if let Some(words) = param["values"].as_array() {
        let page = |word: &Value| format!("{of}={}", word.as_str().unwrap());
        return words.iter().map(page).collect();
    }
    let value = match of {
        "family" => "note",
        "kinds" => "7",
        "relay" => "wss://r7.example",
        // the two relays of a pair go together
        "relay_a" => "wss://r1.example&relay_b=wss://r3.example",
        "relay_b" => return Vec::new(),
        "network" => "clearnet",
        "target" => AUTHOR,
        "largest" | "min_answers" | "min_checks" => "3",
        "days" => "7",
        "group_min_shared" => "1000",
        "group_containment" | "author_share" | "relay_share" => "0.5",
        _ => panic!("{question}: a value for the parameter {of}"),
    };
    vec![format!("{of}={value}")]
}

/// The arguments of a command, `--kinds 7`, by their names.
fn arguments(command: &str) -> Vec<(String, String)> {
    let words: Vec<&str> = command.split(' ').collect();
    let pairs = words.windows(2).filter(|pair| pair[0].starts_with("--"));
    let pairs = pairs.map(|pair| {
        let value = pair[1].trim_matches('\'');
        (pair[0][2..].replace('-', "_"), value.to_owned())
    });
    pairs.collect()
}

/// Whether `value` is what the question has with no such parameter, so that no command says it.
fn is_default(params: &[Value], name: &str, value: &str) -> bool {
    let of = params.iter().find(|param| param["name"] == name).unwrap();
    match &of["default"] {
        Value::String(word) => word == value,
        Value::Number(n) => value.parse().ok() == n.as_f64(),
        _ => false,
    }
}

/// A document that a page names: its address, the lines and the command that stand with it, and its statement.
#[derive(Debug, Default)]
struct Source {
    json: String,
    codes: Vec<String>,
    sql: Option<String>,
}

/// Those of the fold "Cite, download, query", in their order, and the codes before the first of them: the line that cites
/// the answer.
fn sources(page: &[Tag]) -> (Vec<String>, Vec<Source>) {
    let (mut before, mut sources) = (Vec::new(), Vec::<Source>::new());
    let fold = within(page, "cite");
    for (at, tag) in fold.iter().enumerate() {
        // the number of an answer is a piece of its own in the line
        let code = || {
            let end = fold[at..].iter().position(|tag| tag.name == "/code");
            said(&fold[at..at + end.unwrap()])
        };
        if tag.is("src") {
            sources.push(Source::default());
        }
        let href = tag.get("href").filter(|href| href.starts_with("/v1/"));
        match (sources.last_mut(), &*tag.name) {
            (Some(of), "a") if href.is_some_and(|href| !href.contains("format=csv")) => {
                href.unwrap_or_default().clone_into(&mut of.json);
            }
            (Some(of), "pre") => of.sql = Some(tag.text.clone()),
            (Some(of), "code") => of.codes.push(code()),
            (None, "code") => before.push(code()),
            _ => {}
        }
    }
    (before, sources)
}

/// `sql` of a page, over the views of `db`: its rows by the names of their columns.
async fn rows(db: &TempDb, sql: &str) -> Vec<Value> {
    let sql = sql.replace("bb.", &format!("{}.bb_", db.name()));
    let read = db.clickhouse().query(&sql).fetch_bytes("JSONEachRow");
    let read = read.unwrap().collect().await.unwrap();
    let lines = std::str::from_utf8(&read).unwrap().lines();
    lines
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// Whether `row` of a statement says what `item` of the document says, by each name that both have; a month of the view is
/// its first day. The measures that both have, too: a row that shares a name of a relay alone proves nothing.
fn is_of(row: &Value, item: &Value) -> Option<bool> {
    let (row, item) = (row.as_object().unwrap(), item.as_object().unwrap());
    let mut has_measure = false;
    for (name, of_view) in row {
        let Some(of_document) = item.get(name) else {
            continue;
        };
        // a view gives a count over 53 bits as text
        let number = |v: &Value| v.as_f64().or_else(|| v.as_str()?.parse().ok());
        let is_same = match (number(of_view), number(of_document)) {
            (Some(a), Some(b)) => {
                has_measure |= name != "kind";
                (a - b).abs() <= 1e-9 * a.abs().max(1.0)
            }
            _ => match (of_view.as_str(), of_document.as_str()) {
                (Some(a), Some(b)) => a == b || a.strip_suffix("-01") == Some(b),
                (a, b) => a.is_none() == b.is_none(),
            },
        };
        if !is_same {
            return Some(false);
        }
    }
    has_measure.then_some(true)
}

/// Every choice of the questions that `is_here` names, on their pages over `db`: the program lists them in `/v1/stats`.
async fn cites_what_it_shows(db: &TempDb, is_here: impl Fn(&Value) -> bool) {
    let addr = open_keeping(db).await;
    let list = asked(addr, "/v1/stats", OPS).await.ok();
    let params = |question: &Value| question["params"].as_array().unwrap().clone();
    let every = list["items"].as_array().unwrap().iter();
    // the question of one relay is the page of the relay
    let every = every.filter(|of| of["question"] != "relay" && is_here(&of["question"]));
    let every = every.flat_map(|of| {
        let question = of["question"].as_str().unwrap();
        let choices = params(of);
        let choices = choices.iter().flat_map(|param| choices_of(question, param));
        let choices: Vec<String> = std::iter::once(String::new()).chain(choices).collect();
        choices
            .into_iter()
            .map(move |choice| (question.to_owned(), params(of), choice))
    });
    let check = |(question, params, choice): (String, Vec<Value>, String)| async move {
        let target = format!("/stats/{question}?{choice}");
        let answer = asked(addr, &target, OPS).await;
        assert_eq!(answer.status, 200, "{target}: {}", answer.text());
        let page = tags(answer.text());
        let (first, sources) = sources(&page);
        assert!(!sources.is_empty(), "{target}: {}", words(&page));

        // each line is that of a document that the page leads to, and no line is of another one
        let mut commands = Vec::new();
        for source in &sources {
            let doc = asked(addr, &source.json, OPS).await.ok();
            let cite = doc["cite"].as_str().unwrap();
            let command = cite.rsplit_once(" · ").unwrap().1;
            let is_cited = source.codes.iter().any(|code| code == cite)
                || first.iter().any(|code| code.ends_with(cite));
            assert!(is_cited, "{target}: {}: {cite}: {first:?}", source.json);
            // that of the answer stands after every document
            let mut codes = sources.iter().flat_map(|source| &source.codes);
            let is_there = codes.any(|code| code == command);
            assert!(is_there, "{target}: {command}");
            commands.push(arguments(command));

            let Some(sql) = &source.sql else {
                continue;
            };
            let read = rows(db, sql).await;
            assert!(!read.is_empty(), "{target}: no row: {sql}");
            let items = doc["items"].as_array().unwrap();
            for row in &read {
                let found = items.iter().filter_map(|item| is_of(row, item));
                let found: Vec<bool> = found.collect();
                assert!(
                    !found.is_empty(),
                    "{target}: no measure of the document: {sql}: {row}"
                );
                assert!(
                    found.contains(&true),
                    "{target}: {sql}: {row}: {}",
                    source.json
                );
            }
        }
        // no choice of the page is lost
        for part in choice.split('&').filter(|part| !part.is_empty()) {
            let (name, value) = part.split_once('=').unwrap();
            let is_said = commands.iter().any(|command| {
                command
                    .iter()
                    .any(|(flag, given)| flag == name && given.contains(value))
            });
            assert!(
                is_said || is_default(&params, name, value),
                "{target}: no command has {part}: {commands:?}"
            );
        }
    };
    stream::iter(every)
        .for_each_concurrent(AT_ONCE, check)
        .await;
}

/// The questions with a list of the relays or of what they have in common, whose pages have the most choices.
fn is_by_relay(question: &Value) -> bool {
    [
        "overlap",
        "spot-checks",
        "deletion-compliance",
        "selective-absence",
        "relay-reach",
        "relay-census",
        "one-group",
    ]
    .iter()
    .any(|of| question == of)
}

// Property (`web::no_choice_is_lost`, and the two after it): with each value of each parameter of a question, taken from the
// list of the questions, the page cites the documents that it was read from, byte for byte; the commands that stand there
// have the choice; and each statement gives rows of the document beside it. Source of truth: the parameters in
// `/v1/stats`, the documents over the same socket, and the views of the engine.
#[tokio::test]
async fn no_choice_is_lost() {
    let db = filled().await;
    cites_what_it_shows(&db, |name| {
        !is_by_relay(name) && name != "zaps" && name != "cited"
    })
    .await;
}

#[tokio::test]
async fn no_choice_of_a_list_of_relays_is_lost() {
    cites_what_it_shows(&filled().await, is_by_relay).await;
}

#[tokio::test]
async fn no_choice_of_zaps_and_cited_events_is_lost() {
    cites_what_it_shows(&receipts().await, |name| name == "zaps").await;
    cites_what_it_shows(&cited(0).await, |name| name == "cited").await;
}
