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
use bigbrotr_jobs::stats::{day, health, monthly, rebuild};
use bigbrotr_serve::settings::Surface;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::testkit::TempDb;
use serde::Deserialize;
use serde_json::Value;

use super::conformance::{
    again, blanked, is_late, pairs, ranking, recorded, settled, sha256, tick,
};
use super::one_count::words;
use super::record::{self, DAY, HOUR, MIN};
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

/// The record of `shape`, not counted yet; the id of its newest note, and the key of its author.
async fn written(shape: &Shape) -> (TempDb, [String; 2]) {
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
    (db, names)
}

/// `written`, counted by the jobs of the installation, with the ranking and the rows of PostgreSQL that the shape names.
async fn built(shape: &Shape) -> (TempDb, [String; 2]) {
    let (db, names) = written(shape).await;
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

/// Reads every row of the matrix on the shape `name`, and names each place that says something else.
async fn reads(name: &str) {
    let matrix = matrix();
    let shape = matrix.shape.iter().find(|shape| shape.name == name);
    let shape = shape.unwrap_or_else(|| panic!("{name} is a shape of the file"));
    let (db, [event, author]) = built(shape).await;
    let (folder, env) = installed(&db, "").await;
    let file = format!(
        "[collect]\n{}\n[resources]\nmemory = \"11GB\"\n{}",
        shape.collect, shape.tables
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
            if body.contains(r#"<span class="say"></span>"#) {
                fails(&ask, "has an answer with no word".to_owned());
            }
            if let Some(count) = one_of_many(&text) {
                fails(&ask, format!("says {count:?}"));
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

/// The tables of the record that can have an equal row twice, but those that nothing reads without `FINAL` or a key
/// (docs/spec/data.md#equal-rows).
const TWICE: [&str; 11] = [
    "checks",
    "rounds",
    "relay_state_log",
    "retention",
    "sessions",
    "transitions",
    "samples",
    "events",
    "sightings",
    "alias_tests",
    "docs",
];

/// What the statistics of the days and of the months that ended count and `written` has none of. Four days of rounds and
/// checks, and two relays more. Of the first days of a month that ended: a list of follows, a list of relays, two replies,
/// a gift wrap, a zap, a note that one relay gave days later than another, a request to delete a note, and 24 notes on six
/// days that one of the two relays of their author never gave. And from later the history sessions, the audits and the samples of two
/// relays, with a horizon, and with an event that went and came back.
async fn closed_days(db: &TempDb, author: &str) {
    let now = record::now_ms();
    let more = [
        record::R::active(4, "wss://fourth.example.com", 4, "up"),
        record::R::active(5, "wss://fifth.example.com", 5, "up"),
    ];
    record::registry(db, &more, now).await;
    record::rounds(db, now - 5 * DAY, now - DAY - HOUR).await;
    for day in 2..5 {
        for (relay, hours) in [(1, 3), (1, 9), (3, 6)] {
            let checks = record::answered(relay, relay, now - day * DAY - hours * HOUR);
            record::checks(db, &checks).await;
        }
        let refused = record::refused_round(2, 2, now - day * DAY - HOUR, 503);
        record::checks(db, &refused).await;
    }

    let in_month = now - 31 * DAY;
    let day: i64 = record::date(in_month)[8..].parse().unwrap();
    let month = (in_month / DAY - day + 1) * DAY;
    let other = record::hex_of(2, 2);
    let note = |n: u64| record::hex_of(1, n);
    let tag = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
    let seconds = |ms: i64| u64::try_from(ms / 1000).unwrap();
    let request = format!(r#"{{"kind":9734,"pubkey":"","tags":[["p","{author}"]]}}"#);
    let zap = vec![
        tag(&["p", author]),
        tag(&["bolt11", "lnbc10n1pvjluez"]),
        tag(&["description", &request]),
    ];
    let mut events = vec![
        (21, 3, vec![tag(&["p", author])], vec![1]),
        (
            22,
            10_002,
            vec![
                tag(&["r", "wss://relay.example.com"]),
                tag(&["r", "wss://third.example.com"]),
            ],
            vec![1],
        ),
        (23, 1, vec![tag(&["e", &note(12)])], vec![1]),
        (
            24,
            1,
            vec![tag(&["e", &note(23)]), tag(&["p", author])],
            vec![1],
        ),
        (25, 1059, vec![tag(&["p", author])], vec![1]),
        (26, 9735, zap, vec![1]),
        (27, 1, Vec::new(), vec![1]),
        (28, 1, Vec::new(), vec![1, 3, 4, 5]),
        (29, 5, vec![tag(&["e", &note(28)])], vec![1]),
    ];
    events.extend((40..64).map(|n| (n, 1, Vec::new(), vec![3, 4, 5])));
    for (n, kind, tags, relays) in events {
        let hours = i64::try_from(n).unwrap() - 20;
        let days = if n < 40 { 0 } else { hours % 6 };
        let at = month + days * DAY + hours * HOUR / if n < 40 { 1 } else { 4 };
        let e = record::Ev {
            id: note(n),
            pubkey: other.clone(),
            kind,
            created_at: seconds(at),
            tags,
            content: String::new(),
        };
        record::event(db, &e).await;
        for relay in relays {
            record::sighting(db, &e, relay, at + 300).await;
        }
        if n == 27 {
            record::sighting(db, &e, 3, at + 3 * DAY).await;
        }
    }

    let ended = now - 2 * DAY;
    let audited = record::ch_ms(ended + HOUR);
    // a window of an audit lies in one month
    let (from, to) = (seconds(month), seconds(month + 8 * DAY));
    for (id, relay) in [(101, 1), (102, 3)] {
        record::session(db, id, relay, (from, to), ended).await;
        for row in [
            format!(
                "sessions (id, relay, access, method, filter, t_from, t_to, started, ended, compared, status) VALUES \
                 ({id}00, {relay}, 'anon', 'neg', '{{\"since\":{from},\"until\":{}}}', {from}, {to}, {}, {audited}, 40, 'ok')",
                to - 1,
                record::ch_ms(ended),
            ),
            // above the list of follows alone
            format!(
                "retention (relay, at, session, access, t_from, t_min, n) \
                 VALUES ({relay}, {audited}, {id}00, 'anon', {from}, {}, 7)",
                seconds(month + 90 * MIN)
            ),
            format!(
                "transitions (created_at, id, relay, at, state, session) \
                 SELECT created_at, id, {relay}, {audited}, 'gone', {id}00 FROM events \
                 WHERE id IN (unhex('{}'), unhex('{}'))",
                note(24),
                note(27)
            ),
            format!(
                "transitions (created_at, id, relay, at, state, session) \
                 SELECT created_at, id, {relay}, {}, 'back', {id} FROM events WHERE id = unhex('{}')",
                record::ch_ms(ended + 2 * HOUR),
                note(27)
            ),
            format!(
                "samples (relay, session, id, created_at, kind, claim, outcome, asked_at) \
                 SELECT {relay}, {id}, id, created_at, kind, if(kind = 1, 'known', 'announced'), \
                        if(id = unhex('{}'), 'not_served', 'served'), {} FROM events WHERE created_at < {to}",
                note(24),
                seconds(ended)
            ),
        ] {
            record::ch(db, &format!("INSERT INTO {row}")).await;
        }
    }
}

/// What the installation says: each page as its words, each document of `/v1` and of the commands of `status` with no
/// route, and the rows of each statistics table. What goes on by itself is blank: the times from `at_ms` on, the cost,
/// the counters of the role, and the bytes on the disk.
async fn said(
    db: &TempDb,
    (folder, env, addr): (&super::Folder, &[(&str, &str)], std::net::SocketAddr),
    [event, author]: &[String; 2],
    at_ms: i64,
) -> BTreeMap<String, String> {
    let month = created_month(u64::try_from((at_ms - 31 * DAY) / 1_000).unwrap());
    let key = PubKey(hex::decode(author).unwrap().try_into().unwrap());
    let npub = nip19::encode(&nip19::Input::Author(key));
    let bearer = format!("Authorization: Bearer {}", ops());
    let page = |ask: &str| {
        // the last one: the relays behind a number did not fit the time of a page
        let late = ["problems#busy\"", "how many relays gave it is not known"];
        let is_none = |(_, _, body): &(u16, String, String)| {
            is_late(body) || late.iter().any(|said| body.contains(said))
        };
        let (status, _, body) = again(|| page(addr, ask, &[&bearer]), is_none);
        (status, body)
    };
    // the signs of life of the roles are of the start of the test
    tick(db).await;
    record::pg(
        db,
        "UPDATE role_status SET at = now() + interval '10 minutes'",
    )
    .await;
    let mut out = BTreeMap::new();
    // the page of the status is the document of `/v1/status`, and says how long the role is up
    let pages = matrix().page.into_iter().filter_map(|row| row.ask);
    for ask in pages.filter(|ask| ask != "/status") {
        let ask = ask
            .replace("{event}", event)
            .replace("{author}", &npub)
            .replace("{nip11}", &sha256("bb"));
        let (status, body) = page(&ask);
        // a space for each tag, so the text of two cells does not run together
        let text = words(&body.replace('<', " <"));
        let text = ageless(text.split("request_id").next().unwrap());
        out.insert(ask, format!("{status} {text}"));
    }
    for pair in pairs(event, author, at_ms / 1_000, &month) {
        let (status, body) = page(&pair.path);
        out.insert(pair.path, format!("{status} {}", settled(&body)));
    }
    for of in ["census", "collect", "history", "relays"] {
        let (exit, text, _) = folder.run(&["status", of, "--json"], env);
        out.insert(
            format!("status {of}"),
            format!("{exit:?} {}", settled(&text)),
        );
    }
    for table in counted(db).await {
        let engine = format!(
            "SELECT engine FROM system.tables WHERE database = currentDatabase() AND name = '{table}'"
        );
        let engine: String = db.clickhouse().query(&engine).fetch_one().await.unwrap();
        let merged = if engine == "MergeTree" { "" } else { "FINAL" };
        let rows = format!(
            "SELECT toValidUTF8(toString(tuple(*))) AS row FROM {table} {merged} ORDER BY row"
        );
        let rows: Vec<String> = db.clickhouse().query(&rows).fetch_all().await.unwrap();
        assert!(!rows.is_empty(), "{table} has no row to compare");
        out.insert(format!("the table {table}"), rows.join("\n"));
    }
    for text in out.values_mut() {
        for name in ["requests", "disk_bytes", "request_id"] {
            *text = blanked(text, name).0;
        }
        *text = timeless(text, at_ms);
    }
    out
}

/// The words of a page with each age as `age`: it is counted up to now, and the documents have the time that it is of.
fn ageless(text: &str) -> String {
    let bare = |word: &str| {
        word.trim_matches(|c: char| !c.is_ascii_alphanumeric())
            .to_owned()
    };
    let (mut out, mut words) = (Vec::new(), text.split_whitespace().peekable());
    while let Some(word) = words.next() {
        let is_number = bare(word).parse::<u64>().is_ok();
        let is_unit = |next: &&str| ["s", "min", "h", "d"].contains(&bare(next).as_str());
        if !is_number || words.next_if(is_unit).is_none() {
            out.push(word);
        } else if out.last() != Some(&"age") {
            out.push("age");
        }
    }
    out.join(" ")
}

/// The statistics tables that the jobs have written.
async fn counted(db: &TempDb) -> Vec<String> {
    let sql = "SELECT tbl FROM derived WHERE tbl NOT IN ('id_index', 'tags', 'by_time', 'by_author', 'by_arrival') ORDER BY tbl";
    let rows = db.postgres().query(sql, &[]).await.unwrap();
    rows.iter().map(|row| row.get(0)).collect()
}

/// Every statistics table from nothing, by the jobs.
async fn count_again(db: &TempDb) {
    for table in counted(db).await {
        record::ch(db, &format!("TRUNCATE TABLE {table}")).await;
        record::pg(db, &format!("DELETE FROM derived WHERE tbl = '{table}'")).await;
    }
    record::ch(db, "TRUNCATE TABLE derived_state").await;
    record::pg(db, "DELETE FROM batch").await;
    let url = db.postgres_url();
    let job = Job {
        store: db.store(),
        postgres_url: &url,
        disk_free_min: DiskFreeMin::Bytes(1),
        turns: None,
    };
    let days = health::run(job, SystemTime::now()).await.unwrap().unwrap();
    assert!(!days.is_empty());
    count(db).await;
}

/// `text` with each time from `from_ms` on as `now`: a number of seconds or of milliseconds, or a date with a time.
fn timeless(text: &str, from_ms: i64) -> String {
    let from = format!("{} {}", record::date(from_ms), &record::time(from_ms)[..5]);
    let is_part = |c: char| c.is_ascii_digit() || "-:. TZ".contains(c);
    let (mut out, mut rest) = (String::new(), text);
    while let Some(at) = rest.find(|c: char| c.is_ascii_digit()) {
        let (head, tail) = rest.split_at(at);
        out.push_str(head);
        let digits = tail
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(tail.len());
        let number: i64 = tail[..digits].parse().unwrap_or(0);
        let is_date = tail.get(..16).is_some_and(|t| {
            t.chars().all(is_part)
                && t.replace('T', " ") >= from
                && t.matches(['-', ':']).count() == 3
        });
        let end = if is_date {
            let more = |c: char| !(c.is_ascii_digit() || ":.Z".contains(c));
            16 + tail[16..].find(more).unwrap_or(tail.len() - 16)
        } else {
            digits
        };
        let is_now = is_date
            || digits == 10 && number >= from_ms / 1_000
            || digits == 13 && number >= from_ms;
        out.push_str(if is_now { "now" } else { &tail[..end] });
        rest = &tail[end..];
    }
    out + rest
}

/// What the installation says with each row of the record once, and then with each row twice.
async fn once_and_twice() -> [BTreeMap<String, String>; 2] {
    let at_ms = record::now_ms();
    let matrix = matrix();
    let shape = matrix.shape.iter().find(|shape| shape.name == "default");
    let (db, names) = Box::pin(written(shape.unwrap())).await;
    closed_days(&db, &names[1]).await;
    // the first two minutes of an installation have a verdict of their own
    let old = "UPDATE schema_migrations SET applied = now() - interval '1 day'";
    record::pg(&db, old).await;
    count_again(&db).await;
    let (folder, env) = installed(&db, "").await;
    let (_role, addr, _) = serving(&env).await;
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let once = said(&db, (&folder, &env, addr), &names, at_ms).await;
    for table in TWICE {
        record::ch(&db, &format!("SYSTEM STOP MERGES {table}")).await;
        record::ch(&db, &format!("INSERT INTO {table} SELECT * FROM {table}")).await;
    }
    count_again(&db).await;
    let twice = said(&db, (&folder, &env, addr), &names, at_ms).await;
    [once, twice]
}

// Property: no page, no document of `/v1` and of `status`, and no row of a statistics table changes when each row of the
// record that can be there twice is there twice, and the jobs count it all again. Source of truth: the answers for the
// record with each row once, which the other tests compare with the rows; docs/spec/data.md#equal-rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_row_twice_changes_no_answer() {
    let [once, twice] = loop {
        let day = record::now_ms() / DAY;
        let both = Box::pin(once_and_twice()).await;
        // the answers name the last day that ended
        if record::now_ms() / DAY == day {
            break both;
        }
    };
    let mut wrong = String::new();
    for (of, once) in &once {
        let twice = twice.get(of).map_or("nothing", String::as_str);
        let same = once.chars().zip(twice.chars()).take_while(|(a, b)| a == b);
        let same = same.count();
        if once != twice {
            let near = |text: &str| -> String {
                text.chars()
                    .skip(same.saturating_sub(60))
                    .take(160)
                    .collect()
            };
            writeln!(
                wrong,
                "{of}\n  once:  {}\n  twice: {}",
                near(once),
                near(twice)
            )
            .unwrap();
        }
    }
    assert!(wrong.is_empty(), "of {} answers\n{wrong}", once.len());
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
