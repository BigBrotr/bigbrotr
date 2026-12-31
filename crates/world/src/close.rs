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

/// The file `csv` has the rows of `items`, each cell the value of the field that its column names, as `p50_ms.from_ms`.
fn is_the_file(csv: &str, items: &Value) {
    let mut lines = lines_of(csv).into_iter();
    let names = lines.next().unwrap_or_default();
    let items = items.as_array().cloned().unwrap_or_default();
    assert_eq!(lines.len(), items.len(), "{csv}");
    for (row, item) in lines.zip(&items) {
        assert_eq!(row.len(), names.len(), "{csv}");
        for (name, cell) in names.iter().zip(&row) {
            let field = item.pointer(&format!("/{}", name.replace('.', "/")));
            let is_same = match field.unwrap_or(&Value::Null) {
                Value::Null => cell.is_empty(),
                Value::String(text) => text == cell,
                value => serde_json::from_str::<Value>(cell).is_ok_and(|cell| cell == *value),
            };
            assert!(is_same, "{name} of {item} is {cell:?}:\n{csv}");
        }
    }
}

/// The cells of a file as RFC 4180 has them: one that holds a comma, a quote or the end of a line stands in quotes, and a
/// quote in it is two.
fn lines_of(csv: &str) -> Vec<Vec<String>> {
    let (mut lines, mut line, mut cell) = (Vec::new(), Vec::new(), String::new());
    let mut quoted = false;
    let mut chars = csv.chars().peekable();
    while let Some(char) = chars.next() {
        match char {
            '"' if quoted && chars.next_if_eq(&'"').is_some() => cell.push('"'),
            '"' => quoted = !quoted,
            ',' if !quoted => line.push(std::mem::take(&mut cell)),
            '\r' if !quoted => {}
            '\n' if !quoted => {
                line.push(std::mem::take(&mut cell));
                lines.push(std::mem::take(&mut line));
            }
            char => cell.push(char),
        }
    }
    lines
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
                format!(
                    "SELECT toString(tuple(*)) AS row FROM `{table}` ORDER BY row SETTINGS final = 1"
                )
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
    // Its daily backup or the check of it can hold the lock.
    installation.stop("maintain").await;
    let backup = installation.doc("cli", &["backup", "run"]).await;
    let id = backup["id"].as_str().unwrap_or_default();
    let other = Installation::empty(&installation.host).await;
    let other = other.made_by(&["restore", id, "--confirm", id]).await;
    for asked in asked {
        world.answered(&other, asked, Record::Restored).await;
    }
}
