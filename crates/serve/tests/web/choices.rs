//! What a page of a question gives its reader to cite, to run and to download is what the page shows
//! (docs/spec/web.md#stats-page, part 6): with each choice that a question has. Over a socket.

use std::collections::BTreeSet;

use bigbrotr_core::doc::{Built, Param, QUESTIONS, StatsQuestion, Value as Default};
use bigbrotr_store::testkit::TempDb;
use futures_util::{StreamExt, stream};
use serde_json::Value;

use crate::analytics::filled;
use crate::cited::cited;
use crate::common::{OPS, asked};
use crate::markup::{Tag, tags, within};
use crate::questions::{AT_ONCE, open_keeping, words};
use crate::recorded::AUTHOR;
use crate::zaps::receipts;

/// The pages of `name` with each value of `param`, one after the other. A parameter that a question gets later stops the
/// test here until it has a value.
fn choices(name: &str, param: &Param) -> Vec<String> {
    let value = match (param.values, param.name) {
        (Some(words), of) => return words.iter().map(|word| format!("{of}={word}")).collect(),
        (None, "family") => "note",
        (None, "kinds") => "7",
        (None, "relay") => "wss://r7.example",
        // the two relays of a pair go together
        (None, "relay_a") => "wss://r1.example&relay_b=wss://r3.example",
        (None, "relay_b") => return Vec::new(),
        (None, "network") => "clearnet",
        (None, "target") => AUTHOR,
        (None, "largest" | "min_answers" | "min_checks") => "3",
        (None, "days") => "7",
        (None, "group_min_shared") => "1000",
        (None, "group_containment" | "author_share" | "relay_share") => "0.5",
        (None, of) => panic!("{name}: a value for the parameter {of}"),
    };
    vec![format!("{}={value}", param.name)]
}

/// The arguments of a command, `--kinds 7`, without those that say nothing: the value that the question has by itself.
fn said(command: &str, built: &Built) -> BTreeSet<(String, String)> {
    let words: Vec<&str> = command.split(' ').collect();
    let pairs = words.windows(2).filter(|pair| pair[0].starts_with("--"));
    let pairs = pairs.map(|pair| {
        let value = pair[1].trim_matches('\'');
        (pair[0][2..].replace('-', "_"), value.to_owned())
    });
    pairs
        .filter(|(name, value)| !is_default(built, name, value))
        .collect()
}

fn is_default(built: &Built, name: &str, value: &str) -> bool {
    let of = built.params.iter().find(|param| param.name == name);
    match of.and_then(|param| param.default) {
        Some(Default::Word(word)) => word == value,
        Some(Default::Count(n)) => value.parse() == Ok(n),
        Some(Default::Share(share)) => value.parse() == Ok(share),
        None => false,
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
    for tag in within(page, "cite") {
        if tag.is("src") {
            sources.push(Source::default());
        }
        let href = tag.get("href").filter(|href| href.starts_with("/v1/"));
        match (sources.last_mut(), &*tag.name) {
            (Some(of), "a") if href.is_some_and(|href| !href.contains("format=csv")) => {
                href.unwrap_or_default().clone_into(&mut of.json);
            }
            (Some(of), "pre") => of.sql = Some(tag.text.clone()),
            (Some(of), "code") => of.codes.push(tag.text.clone()),
            (None, "code") => before.push(tag.text.clone()),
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

/// Every choice of the questions `names` on their pages over `db`.
async fn cites_what_it_shows(db: &TempDb, is_here: impl Fn(&str) -> bool) {
    let addr = open_keeping(db).await;
    let every = QUESTIONS.iter().filter_map(|of| {
        let built = of.built.as_ref()?;
        // the question of one relay is the page of the relay
        (of.name != "relay" && is_here(of.name)).then_some((of, built))
    });
    let every = every.flat_map(|(of, built)| {
        let choices = built
            .params
            .iter()
            .flat_map(|param| choices(of.name, param));
        let choices = std::iter::once(String::new()).chain(choices);
        choices.map(move |choice| (of, built, choice))
    });
    let check = |(of, built, choice): (&'static StatsQuestion, &'static Built, String)| async move {
        let path = format!("/stats/{}", of.name.replace('_', "-"));
        let target = format!("{path}?{choice}");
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
            let is_there = source
                .codes
                .iter()
                .chain(&first)
                .any(|code| code == command);
            assert!(is_there, "{target}: {command}");
            commands.push(said(command, built));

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
                is_said || is_default(built, name, value),
                "{target}: no command has {part}: {commands:?}"
            );
        }
    };
    stream::iter(every)
        .for_each_concurrent(AT_ONCE, check)
        .await;
}

/// The questions with a list of the relays or of what they have in common, whose pages have the most choices.
fn is_by_relay(name: &str) -> bool {
    [
        "overlap",
        "spot_checks",
        "deletion_compliance",
        "selective_absence",
        "relay_reach",
        "relay_census",
        "one_group",
    ]
    .contains(&name)
}

// Property (`web::no_choice_is_lost`, and the two after it): with each value of each parameter of a question, taken from the
// table of the questions, the page cites the documents that it was read from, byte for byte; the commands that stand there
// have the choice; and each statement gives rows of the document beside it. Source of truth: the parameters in
// `QUESTIONS`, the documents over the same socket, and the views of the engine.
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
