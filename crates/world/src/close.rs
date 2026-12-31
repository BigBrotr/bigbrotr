//! What holds at the end of a story, whatever it told. Each check gives what is wrong, one line for each find, and a
//! story that plants a fault says which of these lines it expects. A command that is refused and a list that was not read
//! are finds too. A table with no row proves nothing: the check prints its name.

use std::collections::BTreeSet;
use std::time::Instant;

use bigbrotr_store::migrations::STATISTICS;
use serde_json::Value;

use crate::install::Installation;
use crate::proxy::lock;
use crate::truth::{self, Known};
use crate::world::{Asked, World, has};

/// The indexes into the record, which `rebuild` makes again as it does a statistic.
const INDEXES: [&str; 5] = ["by_arrival", "by_author", "by_time", "id_index", "tags"];

/// What one story proves for all of them: each takes from ten seconds to a minute.
#[derive(Clone, Copy)]
pub enum AtTheEnd {
    /// A new count of every statistic and index has the rows of the old one.
    NewCount,
    /// A restored backup answers every question of the story.
    Restore,
    /// An imported export has each event from each relay that had it.
    Import,
}

pub(crate) async fn checks(world: &World) {
    let (of, asked) = (world.installation().await, world.asked());
    let surfaces = surfaces(world, of, &asked);
    check(world, "each surface gives the true answer", surfaces).await;
    check(world, "doctor finds nothing", doctor(of)).await;
    check(world, "a key stands once", keys(of)).await;
    let more = lock(&world.at_the_end).clone();
    for one in more {
        match one {
            AtTheEnd::NewCount => {
                check(world, "a new count gives the same rows", counted_again(of)).await;
            }
            AtTheEnd::Restore => {
                let restored = Box::pin(restored(world, of, &asked));
                check(world, "a restored backup answers the same", restored).await;
            }
            AtTheEnd::Import => {
                let imported = Box::pin(imported(world, of));
                check(world, "an imported export answers the same", imported).await;
            }
        }
    }
    check(world, "each role ends well", ended(of)).await;
}

/// Runs one check, says what it took, and keeps what it found.
async fn check(world: &World, name: &str, found: impl Future<Output = Vec<String>>) {
    let statements = || lock(&world.seen).statements.len();
    let (start, before) = (Instant::now(), statements());
    let found = found.await;
    let (statements, took) = (statements() - before, start.elapsed().as_secs_f64());
    eprintln!(
        "{name}: {} finds, {statements} statements, {took:.1} s",
        found.len()
    );
    for find in found {
        world.finds(format!("{name}: {find}"));
    }
}

/// Each question again in the terminal, over HTTP, as a page and as a file.
async fn surfaces(world: &World, of: &Installation, asked: &[Asked]) -> Vec<String> {
    let mut found = Vec::new();
    if asked.is_empty() {
        found.push("the story asks nothing".to_owned());
    }
    for asked in asked {
        found.extend(world.wrong(of, asked).await);
        let args = asked.args();
        let doc = match of.doc("read", &args).await {
            Ok(doc) => doc,
            Err(e) => {
                found.push(e);
                continue;
            }
        };
        let own = doc["links"]["self"].as_str().unwrap_or_default();
        match of.get(own).await {
            Ok(http) => {
                let http = serde_json::from_str(&http).unwrap_or(Value::String(http));
                let (doc, http) = (facts(&doc), facts(&http));
                let differ = [truth::wrong(&doc, &http), truth::wrong(&http, &doc)].concat();
                let command = args.join(" ");
                found.extend(
                    differ
                        .iter()
                        .map(|d| format!("GET {own} is not bigbrotr {command}: {d}")),
                );
            }
            Err(e) => found.push(e),
        }
        let path = page_of(own);
        match of.get(&path).await {
            Ok(page) => {
                let (rows, row) = (rows(&page), asked.says.page);
                if !has(&rows, row) {
                    found.push(format!("the page {path} has no row {row:?}:\n{rows}"));
                }
            }
            Err(e) => found.push(e),
        }
        let format = doc["format"].as_str().unwrap_or_default();
        if format.starts_with("bigbrotr.stats.") {
            match of
                .run("read", &[args.as_slice(), &["--format", "csv"]].concat())
                .await
            {
                Ok(csv) => found.extend(file(&csv, &doc["items"])),
                Err(e) => found.push(e),
            }
        }
    }
    found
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

/// The rows of the tables of a page as a person sees them, one a line, with a tab between two cells.
fn rows(html: &str) -> String {
    let cell = |html: &str| {
        let parts = html.split('<');
        let texts = parts.map(|part| part.split_once('>').map_or(part, |(_, text)| text));
        let text = texts.collect::<Vec<_>>().join(" ").replace("&nbsp;", " ");
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let row = |html: &str| {
        let html = html.split("</tr").next().unwrap_or(html);
        let cells: Vec<String> = html.split("<td").skip(1).map(cell).collect();
        cells.join("\t")
    };
    let rows: Vec<String> = html.split("<tr").skip(1).map(row).collect();
    rows.join("\n")
}

/// The path of each value in `item`, as the file names its columns.
fn paths(at: &str, item: &Value, found: &mut BTreeSet<String>) {
    match item {
        Value::Object(fields) => {
            for (name, value) in fields {
                let dot = if at.is_empty() { "" } else { "." };
                paths(&format!("{at}{dot}{name}"), value, found);
            }
        }
        _ => {
            found.insert(at.to_owned());
        }
    }
}

/// Where the file `csv` has not every field and row of `items`. Each column has the name of its field, and each text stands
/// in quotes.
fn file(csv: &str, items: &Value) -> Vec<String> {
    let mut lines = csv.split_terminator("\r\n");
    let Some(names) = lines.next() else {
        return vec!["the file is empty".to_owned()];
    };
    let names: Vec<&str> = names
        .split(',')
        .map(|name| name.trim_matches('"'))
        .collect();
    let quoted = |text: &str| format!("\"{}\"", text.replace('"', "\"\""));
    let row = |item: &Value| {
        let cells =
            names.iter().map(
                |name| match name.split('.').fold(item, |of, field| &of[field]) {
                    Value::Null => String::new(),
                    Value::String(text) => quoted(text),
                    Value::Array(list) => quoted(&Value::from(list.clone()).to_string()),
                    value => value.to_string(),
                },
            );
        cells.collect::<Vec<_>>().join(",")
    };
    let items = items.as_array().into_iter().flatten();
    let mut fields = BTreeSet::new();
    items.clone().for_each(|item| paths("", item, &mut fields));
    // An object that is null has the columns of its fields.
    let is_column = |field: &String| {
        let below = format!("{field}.");
        names
            .iter()
            .any(|name| name == field || name.starts_with(&below))
    };
    let lost = fields.iter().filter(|field| !is_column(field));
    let mut found: Vec<String> = lost
        .map(|field| format!("the file has no column {field}"))
        .collect();
    let rows: Vec<String> = items.map(row).collect();
    let lines: Vec<&str> = lines.collect();
    if lines != rows {
        found.push(format!("the file has {lines:?}, the document {rows:?}"));
    }
    found
}

/// The checks of the product on its own record, and its alerts.
async fn doctor(of: &Installation) -> Vec<String> {
    let doctor = of.doc("cli", &["doctor", "--full"]).await;
    let (doctor, status) = match (doctor, of.doc("cli", &["status"]).await) {
        (Ok(doctor), Ok(status)) => (doctor, status),
        (doctor, status) => return [doctor.err(), status.err()].into_iter().flatten().collect(),
    };
    let mut found = Vec::new();
    if !doctor["invariants"].is_object() {
        found.push("doctor did not check the invariants".to_owned());
    }
    for (name, list) in [
        ("findings", &doctor["findings"]),
        ("alerts", &status["alerts"]),
        ("warnings", &status["warnings"]),
    ] {
        let Some(list) = list.as_array() else {
            found.push(format!("the {name} were not read"));
            continue;
        };
        // ClickHouse counts the refused inserts of all its clients, and other tests make some on purpose.
        let of_this = list.iter().filter(|find| find["name"] != "InsertRejected");
        found.extend(of_this.map(Value::to_string));
    }
    found
}

/// Every table with a key: its name, its key, and how its rows are read, for only some engines merge the rows of a key.
/// Not the working tables of a count: a slice of it can hold a key that another one has too. It prints which have no row.
async fn tables(of: &Installation) -> Vec<[String; 3]> {
    let some = "FROM system.tables WHERE database = currentDatabase() AND sorting_key != '' \
                AND NOT match(name, '_(slice|part|next|whole)$')";
    let sql = format!(
        "SELECT concat(name, '\\t', sorting_key, '\\t', if(engine = 'MergeTree', '', 'FINAL')) {some} ORDER BY name"
    );
    let of_row = |row: String| {
        let cells: Vec<String> = row.split('\t').map(str::to_owned).collect();
        let cells: Result<[String; 3], _> = cells.try_into();
        cells.unwrap_or_else(|cells| panic!("not a name, a key and a way to read: {cells:?}"))
    };
    let tables: Vec<[String; 3]> = of.rows(&sql).await.into_iter().map(of_row).collect();
    assert!(!tables.is_empty(), "the installation has no table");
    let empty = of
        .rows(&format!(
            "SELECT name {some} AND total_rows = 0 ORDER BY name"
        ))
        .await;
    unproven("no row", &empty, tables.len());
    tables
}

fn unproven(why: &str, tables: &[String], of: usize) {
    let (none, names) = (tables.len(), tables.join(", "));
    eprintln!("{none} of {of} tables have {why}: {names}");
}

/// The rows of a table, each as a text that shows it and a number that is of this row alone. Without what a new count makes
/// itself: the epoch of an arrival, and when a deleted event was last looked up.
const ROW: &str = "concat(toValidUTF8(toString(tuple(* EXCEPT (epoch, hit))) AS row), ' ', toString(cityHash64(row)))";

/// A table that keeps one row of a key, by a merge or by who writes it, has no key twice.
async fn keys(of: &Installation) -> Vec<String> {
    let mut found = Vec::new();
    for [table, key, last] in tables(of).await {
        // Two connections to one relay can begin in the same millisecond, and each has its row.
        if table == "checks" {
            continue;
        }
        let sql = format!(
            "SELECT concat(toString(count()), ' rows of one key: ', arrayStringConcat(groupArray({ROW}), ' and ')) \
             FROM `{table}` {last} GROUP BY {key} HAVING count() > 1"
        );
        let twice = of.rows(&sql).await.into_iter();
        found.extend(twice.map(|rows| format!("{table} has {rows}")));
    }
    found
}

/// What the product counted from the record is what it counts from it now.
async fn counted_again(of: &Installation) -> Vec<String> {
    // `deletion_log` keeps what each day found when it was counted, so nothing counts it again.
    let counted = "SELECT toString(tbl) FROM derived_state FINAL WHERE tbl != 'deletion_log'";
    let mut counted: BTreeSet<String> = of.rows(counted).await.into_iter().collect();
    let mut found = Vec::new();
    if counted.is_empty() {
        found.push("no statistic was counted".to_owned());
    }
    let statistics = STATISTICS
        .lines()
        .filter_map(|line| line.strip_prefix("CREATE TABLE IF NOT EXISTS "));
    let statistics = statistics.filter_map(|line| line.split_whitespace().next());
    let statistics: Vec<String> = statistics.map(str::to_owned).collect();
    let never: Vec<String> = statistics
        .iter()
        .filter(|name| !counted.contains(*name))
        .cloned()
        .collect();
    unproven("no count", &never, statistics.len());
    counted.extend(INDEXES.map(str::to_owned));
    let tables = tables(of).await;
    for name in &counted {
        let Some([_, _, last]) = tables.iter().find(|[table, ..]| table == name) else {
            found.push(format!("{name} is counted and is no table"));
            continue;
        };
        let rows = async || -> BTreeSet<String> {
            let sql = format!("SELECT {ROW} FROM `{name}` {last}");
            of.rows(&sql).await.into_iter().collect()
        };
        let before = rows().await;
        if let Err(e) = of.doc("cli", &["rebuild", name]).await {
            found.push(e);
        }
        let after = rows().await;
        if before != after {
            let (had, has) = (before.difference(&after), after.difference(&before));
            let (had, has) = (had.collect::<Vec<_>>(), has.collect::<Vec<_>>());
            found.push(format!("{name} had {had:?}, and has {has:?}"));
        }
    }
    found
}

/// A backup of an installation at work, restored into an empty one that then takes its place: it answers every question of
/// the story.
async fn restored(world: &World, of: &Installation, asked: &[Asked]) -> Vec<String> {
    // Its own backup, or the check of one, holds the lock.
    if let Err(e) = of.stop("maintain").await {
        return vec![e];
    }
    let backup = match of.doc("cli", &["backup", "run"]).await {
        Ok(backup) => backup,
        Err(e) => return vec![e],
    };
    let id = backup["id"].as_str().unwrap_or_default();
    let other = Installation::empty(&of.host).await;
    if let Err(e) = other.run("cli", &["restore", id, "--confirm", id]).await {
        return vec![e];
    }
    let mut found = ended(of).await;
    // A backup has no index and no count: maintain makes them.
    other.start("maintain").await;
    world.counted(&other).await;
    for asked in asked {
        found.extend(world.wrong(&other, asked).await);
    }
    found
}

/// An export of every closed day, imported into an empty installation: it has each event from each relay that had it. The
/// times in which this installation listened, and its statistics, are in no export.
async fn imported(world: &World, of: &Installation) -> Vec<String> {
    let folder = of.folder.join("exports/all").display().to_string();
    if let Err(e) = of.run("cli", &["export", "--out", &folder]).await {
        return vec![e];
    }
    let other = Installation::empty(&of.host).await;
    for args in [vec!["migrate"], vec!["import", &folder]] {
        if let Err(e) = other.run("cli", &args).await {
            return vec![e];
        }
    }
    let mut found = Vec::new();
    for post in world.script().posts() {
        let (args, who) = (
            ["event", &post.id, "--relays"],
            Known::RelaysOf(post.id.clone()),
        );
        found.extend(world.wrong_document(&other, &args, &who).await);
    }
    found
}

/// Ends every role that is still at work.
async fn ended(of: &Installation) -> Vec<String> {
    let mut found = Vec::new();
    for role in ["census", "collect", "maintain", "serve"] {
        found.extend(of.stop(role).await.err());
    }
    found
}
