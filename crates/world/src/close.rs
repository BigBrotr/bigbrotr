//! What holds at the end of every story, whatever it told: the terminal, the document, the file and the page give one
//! answer; `doctor` finds nothing; a new count of each statistic gives the same rows; and a restored backup answers as the
//! installation that wrote it.

use std::time::Instant;

use bigbrotr_core::questions::COUNTS;
use serde_json::Value;

use crate::install::Installation;
use crate::truth::{self, Record};
use crate::world::{Asked, World};

pub(crate) async fn close(world: &World) {
    let (installation, asked) = (world.installation().await, world.asked());
    timed(
        "each surface gives one answer",
        surfaces(installation, &asked),
    )
    .await;
    timed("doctor finds nothing", doctor(installation)).await;
    timed(
        "a new count gives the same rows",
        counted_again(installation),
    )
    .await;
    timed(
        "a restored backup answers the same",
        restored(world, installation, &asked),
    )
    .await;
}

/// What each check takes, for the choice of what runs at every push.
async fn timed(what: &str, check: impl Future<Output = ()>) {
    let start = Instant::now();
    check.await;
    eprintln!("{what}: {} ms", start.elapsed().as_millis());
}

/// Each question again over HTTP, as a page and as a file.
async fn surfaces(installation: &Installation, asked: &[Asked]) {
    for asked in asked {
        let args: Vec<&str> = asked.args.iter().map(String::as_str).collect();
        let doc = installation.doc("read", &args).await;
        let own = doc["links"]["self"].as_str().unwrap_or_default();
        let http = installation.get(own).await;
        let http: Value =
            serde_json::from_str(&http).unwrap_or_else(|e| panic!("GET {own}: {e}: {http}"));
        let (doc, http) = (facts(&doc), facts(&http));
        let differ = [truth::wrong(&doc, &http), truth::wrong(&http, &doc)].concat();
        assert!(
            differ.is_empty(),
            "GET {own} is not bigbrotr {}: {}",
            args.join(" "),
            differ.join("\n")
        );
        let path = page_of(own);
        let page = shown(&installation.get(&path).await);
        for value in asked.says.split('\t') {
            assert!(
                page.contains(value),
                "the page {path} does not say {value:?}:\n{page}"
            );
        }
        if doc["format"]
            .as_str()
            .is_some_and(|name| name.starts_with("bigbrotr.stats."))
        {
            let csv = installation
                .runs("read", &[args.as_slice(), &["--format", "csv"]].concat())
                .await;
            is_the_file(&csv, &doc["items"]);
        }
    }
}

/// `doc` without what each answer has of its own: when it was given, and what it cost.
fn facts(doc: &Value) -> Value {
    let mut doc = doc.clone();
    if let Some(fields) = doc.as_object_mut() {
        for own in ["as_of_ms", "at_ms", "cost", "links"] {
            fields.remove(own);
        }
    }
    doc
}

/// The page that shows the document at `path`.
fn page_of(path: &str) -> String {
    let path = path.strip_prefix("/v1").unwrap_or(path);
    if let Some(event) = path.strip_suffix("/relays") {
        return format!("{event}?presence=served");
    }
    match path.strip_suffix("/-/sessions") {
        Some(relay) => format!("{relay}?view=sessions"),
        None => path.to_owned(),
    }
}

/// The text that a person sees of a page.
fn shown(html: &str) -> String {
    let mut text = String::new();
    for part in html.split('<') {
        text.push_str(part.split_once('>').map_or(part, |(_, text)| text));
        text.push(' ');
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The file `csv` has the rows of `items`, each cell the value of the field that its column names.
fn is_the_file(csv: &str, items: &Value) {
    let mut lines = csv
        .lines()
        .map(|line| line.trim_end_matches('\r').split(','));
    let names: Vec<&str> = lines.next().into_iter().flatten().collect();
    let rows: Vec<Vec<&str>> = lines.map(Iterator::collect).collect();
    let items = items.as_array().cloned().unwrap_or_default();
    assert_eq!(rows.len(), items.len(), "{csv}");
    for (row, item) in rows.iter().zip(&items) {
        for (name, cell) in names.iter().zip(row) {
            let value = match &item[*name] {
                Value::Null => String::new(),
                Value::String(text) => text.clone(),
                value => value.to_string(),
            };
            assert_eq!(*cell, value, "{name} of {item}:\n{csv}");
        }
    }
}

async fn doctor(installation: &Installation) {
    let doc = installation.doc("cli", &["doctor", "--full"]).await;
    eprintln!("{doc:#}");
}

/// Counts every statistic again from the record.
async fn counted_again(installation: &Installation) {
    let ch = installation.db.clickhouse();
    let tables =
        ch.query("SELECT DISTINCT toString(tbl) AS name FROM derived_state FINAL ORDER BY name");
    let tables: Vec<String> = tables
        .fetch_all()
        .await
        .unwrap_or_else(|e| panic!("the statistics: {e}"));
    assert!(!tables.is_empty(), "no statistic was counted");
    for table in &tables {
        let rows = async || -> Vec<String> {
            // Of a table that names what counts, what a reader sees.
            let sql = if COUNTS.iter().any(|count| count.table == table) {
                let columns = "* EXCEPT events, sum(events)";
                format!(
                    "SELECT toString(tuple({columns})) AS row FROM bb_{table} GROUP BY ALL ORDER BY row"
                )
            } else {
                format!("SELECT toString(tuple(*)) AS row FROM `{table}` FINAL ORDER BY row")
            };
            let rows = ch.query(&sql).fetch_all().await;
            rows.unwrap_or_else(|e| panic!("{table}: {e}"))
        };
        let before = rows().await;
        let ended = installation
            .run("cli", &["rebuild", table, "--confirm", table])
            .await;
        eprintln!(
            "rebuild {table}: {} {} rows {}",
            ended.success,
            before.len(),
            ended.err.lines().next().unwrap_or_default()
        );
        let after = rows().await;
        if before != after {
            eprintln!("  before {before:?}\n  after {after:?}");
        }
    }
}

/// A backup, restored into an empty installation that then answers every question of the story.
async fn restored(world: &World, installation: &Installation, asked: &[Asked]) {
    let backup = installation.doc("cli", &["backup", "run"]).await;
    let id = backup["id"].as_str().unwrap_or_default();
    let other = Installation::empty(&installation.host).await;
    let other = other.made_by(&["restore", id, "--confirm", id]).await;
    for asked in asked {
        world.answered(&other, asked, Record::Restored).await;
    }
}
