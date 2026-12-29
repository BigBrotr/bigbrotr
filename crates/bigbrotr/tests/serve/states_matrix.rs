//! Every page and every resource of `/v1` on every shape of an installation (docs/spec/web.md#states): what each says is
//! in `crates/serve/src/web/shapes.toml`. It runs the binary, because one case is on the page, in the document and in the
//! text of the command, and all three read one installation here.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::MissingWord;
use bigbrotr_core::time::created_month;
use bigbrotr_core::{PubKey, nip19};
use bigbrotr_jobs::stats::run::{Job, Session};
use bigbrotr_jobs::stats::{day, monthly, rebuild};
use bigbrotr_serve::settings::Surface;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::testkit::TempDb;
use serde::Deserialize;
use serde_json::Value;

use super::conformance::{again, is_late, pairs, ranking, recorded, sha256, tick};
use super::one_count::words;
use super::record::{self, DAY};
use super::{installed, ops, page, serving};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Matrix {
    shape: Vec<Shape>,
    page: Vec<Page>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Shape {
    name: String,
    #[serde(default)]
    collect: String,
    #[serde(default)]
    tables: String,
    #[serde(default)]
    clickhouse: Vec<String>,
    #[serde(default)]
    postgres: Vec<String>,
    #[serde(default = "yes")]
    record: bool,
    ranking: Option<Vec<String>>,
    #[serde(default)]
    never: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    routes: Vec<String>,
    ask: Option<String>,
    #[serde(default = "ok")]
    answers: u16,
    document: Option<String>,
    elsewhere: Option<String>,
    refused: Option<String>,
    #[serde(default)]
    on: BTreeMap<String, Case>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Case {
    answers: Option<u16>,
    refused: Option<String>,
    missing: Vec<MissingWord>,
    says: Vec<String>,
}

fn yes() -> bool {
    true
}

fn ok() -> u16 {
    200
}

fn matrix() -> Matrix {
    toml::from_str(include_str!("../../../serve/src/web/shapes.toml")).unwrap()
}

/// The record of `shape`, counted by the jobs of the installation; the id of its newest note, and the key of its author.
async fn built(shape: &Shape) -> (TempDb, [String; 2]) {
    let db = record::database().await;
    let names = if shape.record {
        recorded(&db).await
    } else {
        tick(&db).await;
        [record::hex_of(1, 1), record::hex_of(2, 1)]
    };
    // four notes of two keys in the month before, so that a whole month has numbers
    for n in (11..15).filter(|_| shape.record) {
        let at = record::now_ms() - (31 + i64::try_from(n).unwrap() - 11) * DAY;
        let e = record::Ev {
            id: record::hex_of(1, n),
            pubkey: record::hex_of(2, n % 2 + 1),
            kind: 1,
            created_at: u64::try_from(at / 1000).unwrap(),
            tags: Vec::new(),
            content: format!("note {n}"),
        };
        record::event(&db, &e).await;
        for relay in [1, 3] {
            record::sighting(&db, &e, relay, at + 400).await;
        }
    }
    for sql in &shape.clickhouse {
        record::ch(&db, sql).await;
    }
    if shape.record {
        count(&db).await;
    }
    if let Some(statements) = &shape.ranking {
        let yesterday = u16::try_from(record::now_ms() / DAY - 1).unwrap();
        ranking(&db, &names[1], yesterday).await;
        for sql in statements {
            record::ch(&db, sql).await;
        }
    }
    for sql in &shape.postgres {
        record::pg(&db, sql).await;
    }
    (db, names)
}

/// The passes of maintain over the days that ended and over their months. The test stands for collect, which holds its
/// lock and says at each tick that the work of a job may start; no assertion reads a clock.
async fn count(db: &TempDb) {
    // a day is closed once both lanes of collect have an epoch of a later one
    let day = record::now_ms() / DAY;
    let epochs = format!(
        "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
         VALUES ({day}, 'live', now(), {day}, 0, 1), (1000000 + {day}, 'bulk', now(), {day}, 0, 1)"
    );
    record::pg(db, &epochs).await;
    let _collect = db.store().collect_lock().await.unwrap();
    tick(db).await;
    let mut passes = Box::pin(passes(db));
    loop {
        tokio::select! {
            () = &mut passes => return,
            () = tokio::time::sleep(Duration::from_secs(1)) => tick(db).await,
        }
    }
}

async fn passes(db: &TempDb) {
    const ROWS: u64 = 1_000_000;
    let url = db.postgres_url();
    let job = Job {
        store: db.store(),
        postgres_url: &url,
        disk_free_min: DiskFreeMin::Bytes(1),
        turns: None,
    };
    // a table that no job has written yet is built whole, as maintain does it
    while let Some(report) = rebuild::trigger(job, SystemTime::now(), ROWS)
        .await
        .unwrap()
    {
        assert!(report.failed.is_empty(), "{:?}", report.failed);
    }
    loop {
        let report = day::run(job, SystemTime::now(), ROWS).await.unwrap();
        // no other run holds the working tables here
        let report = report.unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        if !report.waits {
            break;
        }
    }
    let session = Session::open(job).await.unwrap();
    for (month, tables) in monthly::waiting(job, &session).await.unwrap() {
        let ran = monthly::run(job, &session, &tables, month, ROWS).await;
        let failed = ran.unwrap().failed;
        assert!(failed.is_empty(), "{failed:?}");
    }
}

/// The words of each `missing` of a document, of its items too.
fn words_of_missing<'a>(doc: &'a Value, words: &mut BTreeSet<&'a str>) {
    match doc {
        Value::Object(fields) => {
            for (name, value) in fields {
                if let ("missing", Value::Object(of)) = (name.as_str(), value) {
                    words.extend(of.values().filter_map(Value::as_str));
                } else {
                    words_of_missing(value, words);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| words_of_missing(item, words)),
        _ => {}
    }
}

/// `tables` with a serve that visitors read too.
fn in_public(tables: &str) -> String {
    const SERVE: &str = "[serve]\n";
    let own = format!("{SERVE}access = \"public\"\n");
    match tables.contains(SERVE) {
        true => tables.replacen(SERVE, &own, 1),
        false => format!("{tables}\n{own}"),
    }
}

/// Reads every row of the matrix on the shape `name`, as the operator and as a visitor, and names each place that says
/// something else.
async fn reads(name: &str) {
    let matrix = matrix();
    let shape = matrix.shape.iter().find(|shape| shape.name == name);
    let shape = shape.unwrap_or_else(|| panic!("{name} is a shape of the file"));
    let (db, [event, author]) = built(shape).await;
    let (folder, env) = installed(&db, "").await;
    let file = format!(
        "[collect]\n{}\n[resources]\nmemory = \"11GB\"\n{}",
        shape.collect,
        in_public(&shape.tables)
    );
    folder.write("bigbrotr.toml", &file);
    folder.write("secrets/nip85_key", &"1".repeat(64));
    let (_role, addr, _) = serving(&env).await;
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let bearer = format!("Authorization: Bearer {}", ops());
    // the month of the notes that `built` adds: it ended, and the record has numbers of it, whatever day it is
    let now = record::now_ms();
    let month = created_month(u64::try_from((now - 31 * DAY) / 1_000).unwrap());
    let pairs = pairs(&event, &author, now / 1_000, &month);
    let key = PubKey(hex::decode(&author).unwrap().try_into().unwrap());
    let npub = nip19::encode(&nip19::Input::Author(key));
    let page = |ask: &str| {
        // `busy`: the graph of the ranking is still on its way
        let is_none = |(_, _, body): &(u16, String, String)| {
            is_late(body) || body.contains("problems#busy\"")
        };
        again(|| page(addr, ask, &[&bearer]), is_none)
    };
    let mut wrong = String::new();
    for row in &matrix.page {
        let none = Case::default();
        let case = row.on.get(name).unwrap_or(&none);
        let mut fails = |of: &str, what: String| {
            writeln!(wrong, "{of}: {what}").unwrap();
        };
        if let Some(ask) = &row.ask {
            let ask = ask
                .replace("{event}", &event)
                .replace("{author}", &npub)
                .replace("{nip11}", &sha256("bb"));
            let (status, _, body) = page(&ask);
            let text = words(&body);
            if status != case.answers.unwrap_or(row.answers) {
                fails(&ask, format!("answers {status}"));
            }
            let labels = case.missing.iter().map(|word| word.label());
            for says in case.says.iter().map(String::as_str).chain(labels) {
                if !text.contains(says) {
                    fails(&ask, format!("does not say {says:?}"));
                }
            }
            for never in shape.never.iter().filter(|never| text.contains(*never)) {
                fails(&ask, format!("says {never:?}"));
            }
            for what in never_right(&body) {
                fails(&ask, what);
            }
            // a page that a visitor gets says as little that is wrong
            let is_none = |(_, _, body): &(u16, String, String)| is_late(body);
            let (status, _, body) = again(|| super::page(addr, &ask, &[]), is_none);
            let of = format!("{ask}, for a visitor");
            match status {
                401 | 403 => {}
                _ if status == case.answers.unwrap_or(row.answers) => {
                    let text = words(&body);
                    let never = shape.never.iter().filter(|never| text.contains(*never));
                    let never = never.map(|never| format!("says {never:?}"));
                    for what in never.chain(never_right(&body)) {
                        fails(&of, what);
                    }
                }
                _ => fails(&of, format!("answers {status}")),
            }
        }
        let Some(document) = &row.document else {
            continue;
        };
        let pair = pairs.iter().find(|pair| pair.schema == document);
        let pair = pair.unwrap_or_else(|| panic!("{document} has a pair"));
        let (status, _, body) = page(&pair.path);
        let args: Vec<&str> = pair.args.iter().map(String::as_str).collect();
        let is_cut = |(_, out, err): &(_, String, String)| is_late(out) || is_late(err);
        let (exit, out, err) = again(|| folder.run(&args, &env), is_cut);
        let doc: Value = serde_json::from_str(&body).unwrap();
        let refused = case.refused.as_ref().or(row.refused.as_ref());
        let refused = refused.filter(|kind| !kind.is_empty());
        let of = format!("{document} at {}", pair.path);
        match (status, refused) {
            (200, None) => {
                if exit != Some(0) {
                    fails(&of, format!("the command ends with {exit:?}: {err}"));
                }
            }
            (400.., Some(refused))
                if doc["type"]
                    .as_str()
                    .is_some_and(|t| t.ends_with(refused.as_str())) =>
            {
                // the command says of a number that is not counted yet when it comes, of a ranking why there is none, and
                // of a thing that is not here that it is not found; the time that is left goes on between the two answers
                let detail = doc["detail"].as_str().unwrap();
                let detail = detail.split(", in ").next().unwrap().to_lowercase();
                let is_told = match exit {
                    Some(0 | 1) => format!("{out}{err}").to_lowercase().contains(&detail),
                    other => other == Some(4),
                };
                if !is_told {
                    fails(&of, format!("the command ends with {exit:?}: {out}{err}"));
                }
            }
            _ => fails(
                &of,
                format!("answers {status} {} {}", doc["type"], doc["detail"]),
            ),
        }
        let mut missing = BTreeSet::new();
        words_of_missing(&doc, &mut missing);
        for word in &case.missing {
            let token = serde_json::to_value(word).unwrap();
            if !missing.contains(token.as_str().unwrap()) {
                fails(&of, format!("missing has no {token}: {missing:?}"));
            }
        }
        // a pipe has the notes of an answer on the error output
        let told = format!("{out}{err}");
        for word in case
            .missing
            .iter()
            .filter(|word| !told.contains(word.label()))
        {
            fails(
                &of,
                format!("the text of the command does not say {:?}", word.label()),
            );
        }
    }
    assert!(wrong.is_empty(), "on the shape {name}\n{wrong}");
}

/// What is wrong on a page of any shape: a cell for words with none, an answer of a question that is a dash, and a count of
/// one with the word for many. In other cells a dash says that the thing cannot be.
fn never_right(body: &str) -> Vec<String> {
    let cells = body.split("<td").skip(1);
    let cells = cells.filter_map(|cell| Some(cell.split("</td>").next()?.split_once('>')?.1));
    let mut said = cells.filter(|cell| cell.contains(r#"<span class="say">"#));
    let has_answers = body.contains("<th>The answer now</th>");
    let is_empty = |cell: &str| match words(cell).trim() {
        "" => true,
        "-" | "–" | "—" => has_answers,
        _ => false,
    };
    let empty = said.any(is_empty);
    let empty = empty.then(|| "has an answer with no word".to_owned());
    let count = one_of_many(&words(body)).map(|count| format!("says {count:?}"));
    empty.into_iter().chain(count).collect()
}

/// A count of one with the word for many in the text of a page: `1 relays`. In `kind 1 events` the number is a name.
fn one_of_many(text: &str) -> Option<String> {
    const MANY: [&str; 18] = [
        "authors",
        "checks",
        "days",
        "events",
        "files",
        "groups",
        "hours",
        "items",
        "keys",
        "kinds",
        "months",
        "nodes",
        "partitions",
        "parts",
        "passes",
        "relays",
        "requests",
        "rows",
    ];
    let all: Vec<&str> = text.split_whitespace().collect();
    all.windows(3).find_map(|near| {
        let thing = near[2].trim_end_matches(|c: char| !c.is_alphanumeric());
        let is_name = near[0].to_lowercase().starts_with("kind");
        (near[1] == "1" && MANY.contains(&thing) && !is_name).then(|| near.join(" "))
    })
}

macro_rules! web_states_matrix {
    ($($test:ident: $name:literal,)*) => {
        const SHAPES: &[&str] = &[$($name),*];

        // Property (`web::web_states_matrix`, `web::matrix_no_zero_for_unknown`): on each shape every page and every
        // resource answers 200 or its documented error; a value that is missing has the word of its case on the page, in
        // the document and in the text of the command; and no page says what the shape never says, as a zero for a thing
        // that the installation did not measure, nor `1 relays`. Source of truth: the tables of docs/spec/web.md#states and
        // docs/spec/api.md#conventions, as `shapes.toml` has them for each page.
        mod web_states_matrix {
            $(
                #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
                async fn $test() {
                    Box::pin(super::reads($name)).await;
                }
            )*
        }
    };
}

web_states_matrix! {
    default: "default",
    provenance_off: "provenance off",
    provenance_off_then_on: "provenance off, then on",
    every_kind_lean: "every kind lean",
    every_kind_meta: "every kind meta",
    one_kind_skip: "one kind skip",
    monitor_only: "monitor only",
    a_relay_list: "a relay list",
    census_off: "census off",
    empty: "empty",
    imported: "imported",
    no_seeds: "no seeds",
    seeds_set: "seeds set",
    graph_over_the_memory_bound: "graph over the memory bound",
    nip85_off: "NIP-85 off",
    nip85_served_only: "NIP-85 served only",
    nip85_pushed: "NIP-85 pushed",
}

// Property (`web::matrix_routes_complete`): each route of the pages and of the API has a row in `shapes.toml`, each row
// names routes that there are, and each shape of the file has its test. Source of truth: the routers of the binary.
#[test]
fn matrix_routes_complete() {
    let matrix = matrix();
    let marks = bigbrotr_serve::marks(&[Surface::Api, Surface::Web]);
    let routes: BTreeSet<&str> = marks.iter().map(|(route, _)| route.as_str()).collect();
    let rows: BTreeSet<&str> = (matrix.page.iter())
        .flat_map(|page| page.routes.iter().map(String::as_str))
        .collect();
    let without: Vec<_> = routes.difference(&rows).collect();
    assert!(
        without.is_empty(),
        "routes with no row in shapes.toml: {without:?}"
    );
    let unknown: Vec<_> = rows.difference(&routes).collect();
    assert!(unknown.is_empty(), "rows of no route: {unknown:?}");
    let shapes: Vec<&str> = matrix
        .shape
        .iter()
        .map(|shape| shape.name.as_str())
        .collect();
    assert_eq!(shapes, SHAPES);
    let names: BTreeSet<&str> = shapes.into_iter().collect();
    for page in &matrix.page {
        let is_read = page.ask.is_some() || page.document.is_some();
        assert!(is_read != page.elsewhere.is_some(), "{:?}", page.routes);
        for on in page.on.keys() {
            assert!(
                names.contains(on.as_str()),
                "{:?}: {on} is no shape",
                page.routes
            );
        }
    }
}
