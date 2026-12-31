//! The pages of the questions (docs/spec/web.md#stats): each has the one form, and its numbers are those of the documents
//! that it names. Over a socket.

use std::collections::BTreeMap;
use std::net::SocketAddr;

use bigbrotr_core::doc::{QUESTIONS, SUMMARY_ASKS, thousands};
use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::{Kind, Level};
use bigbrotr_query::LOOK;
use bigbrotr_serve::{http, web};
use bigbrotr_store::pg::rows::governor;
use bigbrotr_store::testkit::TempDb;
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};

use crate::analytics::{fill, more_relays};
use crate::common::{OPS, app, asked, keeping, private, query_storing, start, tick};
use crate::markup::{Tag, said, tags, within};
use crate::recorded::{AUTHOR, D, world_with};
use crate::status::ROLES;
use crate::world::{self, R, ch};

/// Thirteen months with numbers, 2025-11 to 2026-11, and the start of 2026-12: March 2026 has low coverage. The first
/// insert day is the one before `D`.
pub(crate) async fn a_year() -> TempDb {
    let db = world_with(&[]).await;
    let first = "addMonths(toDate('2025-11-01'), number)";
    let month = format!("toYYYYMM({first})");
    for sql in [
        format!(
            "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) VALUES ({D} - 2, 5, {D} - 1, 1, 100, 0)"
        ),
        format!(
            "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
             SELECT {first} + 3, k.1, {D}, k.2 + number * k.3, 100, 0 FROM numbers(14) \
             ARRAY JOIN [(1, 15000, 900), (7, 23000, 1100), (6, 2100, 30), (5, 214, 4), (62, 3, 1), (30023, 40, 2)] AS k"
        ),
        format!(
            "INSERT INTO active_authors (period, start, n, as_of) \
             SELECT 'month', {first}, 30000 + number * 1000, {D} FROM numbers(14)"
        ),
        format!(
            "INSERT INTO active_authors (period, start, n, as_of) \
             SELECT 'week', toDate('2025-11-03') + number * 7, 12000 + number * 100, {D} FROM numbers(58)"
        ),
        format!(
            "INSERT INTO active_authors (period, start, n, as_of) \
             SELECT 'day', toDate({D} - number), 6000 - number, {D} FROM numbers(400)"
        ),
        format!(
            "INSERT INTO author_volume_month (month, scope, kind, label, b, authors, events, in_no_other, top, as_of) \
             SELECT {first}, 'kind', k.1, '', 0, k.2 + number * 100, k.3 + number * 900, k.2 / 10, \
                    arrayMap(i -> 40, range(200)), {D} \
             FROM numbers(13) ARRAY JOIN [(1, 9000, 15000), (7, 14000, 23000), (30023, 800, 2000)] AS k"
        ),
        format!(
            "INSERT INTO author_volume_month (month, scope, kind, label, b, authors, events, in_no_other, top, as_of) \
             SELECT toDate('2026-11-01'), s.1, 0, s.2, 0, s.3, s.4, 10, [90, 80, 70], {D} FROM numbers(1) \
             ARRAY JOIN [('family', 'note', 9100, 16000), ('family', 'reaction', 14000, 23000), ('nip', '01', 9000, 15000), \
                         ('nip', '', 12, 30), ('all', '', 21000, 40000)] AS s"
        ),
        format!(
            "INSERT INTO replication (month, kind, k, ins, delta) \
             SELECT {month}, kind, 1 + k, {D}, (if(kind = 7, 5000, 3000) + number * 100) / (1 + k) \
             FROM numbers(14) ARRAY JOIN [1, 7] AS kind ARRAY JOIN range(70) AS k"
        ),
        format!(
            "INSERT INTO delay_first (month, kind, b, late, ins, n) \
             SELECT {month}, kind, b, 'no', {first}, 4000 / (1 + b) FROM numbers(13) \
             ARRAY JOIN [1, 7] AS kind ARRAY JOIN range(12) AS b"
        ),
        format!(
            "INSERT INTO delay_first (month, kind, b, late, ins, n) \
             SELECT {month}, 1, 12 + b, ['sync', 'backdated', 'unclassified'][1 + b % 3], {D}, 300 - b * 20 \
             FROM numbers(13) ARRAY JOIN range(12) AS b"
        ),
        // the active days of the keys of each month that has ended
        format!(
            "INSERT INTO author_cohort (class, month, key, authors, as_of) \
             SELECT 'days', {first}, k.1, k.2 + number * k.3, {D} FROM numbers(13) \
             ARRAY JOIN [('1', 18000, 600), ('2-3', 9000, 300), ('16+', 3000, 100)] AS k"
        ),
        format!(
            "INSERT INTO derived_state (tbl, done_ins, epoch, canon, kept_months, state, updated) \
             SELECT 'author_cohort', {D}, 1, max(version), [], 'ok', now64(3) FROM relay_canon"
        ),
        // the weights of the relays in the coverage of a month
        format!(
            "INSERT INTO relay_kind_month (relay, month, kind, ins, n) \
             SELECT relay, {month}, kind, {D}, 5000 FROM numbers(12) ARRAY JOIN [1, 2] AS relay ARRAY JOIN [1, 7, 5] AS kind"
        ),
        format!(
            "INSERT INTO coverage_month (relay, month, access, method, covered_s, window_s, kinds_skipped, as_of) \
             SELECT relay, {month}, 'anon', 'req', if({month} = 202603 AND relay > 1, 1000, 2592000), 2592000, [], {D} \
             FROM numbers(13) ARRAY JOIN range(1, 19) AS relay"
        ),
        format!(
            "INSERT INTO headline_log (insert_day, name, start, value, relays_covered, relays_collected, low_coverage, at) \
             SELECT {D} - 9 + s * 9, n.1, {first}, (n.2 + number * n.3) * if(s = 0, 0.96, 1), 17, 18, \
                    {month} = 202603, now64(3) \
             FROM numbers(13) ARRAY JOIN [0, 1] AS s ARRAY JOIN \
             [('events_month', 40000, 1000), ('authors_month', 30000, 1000), ('authors_note_month', 9000, 100), \
              ('one_relay_share', 0.3, 0.001), ('relays_p50', 3, 0)] AS n"
        ),
    ] {
        ch(&db, &sql).await;
    }
    db
}

pub(crate) fn words(tags: &[Tag]) -> String {
    said(tags).split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn links(page: &[Tag]) -> Vec<&str> {
    page.iter().filter_map(|tag| tag.get("href")).collect()
}

/// The words beside a number of `month` in a table, by the coverage of `doc`: the month of `D` still runs.
fn note_of(doc: &Value, month: &str) -> &'static str {
    let coverage = doc["coverage"].as_array().unwrap();
    let is_low = |of: &Value| of["month"] == month && of["low_coverage"] == true;
    match (month, coverage.iter().any(is_low)) {
        ("2026-12", true) => "so far, low coverage",
        ("2026-12", false) => "so far",
        (_, true) => "low coverage",
        (_, false) => "",
    }
}

pub(crate) fn count(n: &Value) -> String {
    thousands(n.as_u64().unwrap())
}

/// The cells of the rows of the tables in the element `id`.
pub(crate) fn rows(page: &[Tag], id: &str) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut is_cell = false;
    for tag in within(page, id) {
        match tag.name.as_str() {
            "tr" => {
                rows.push(Vec::new());
                is_cell = false;
            }
            // a drawing repeats a number of its row
            "td" if tag.is("barc") => is_cell = false,
            "td" => {
                rows.last_mut().unwrap().push(tag.text.clone());
                is_cell = true;
            }
            "/table" => is_cell = false,
            _ if is_cell => {
                let cell = rows.last_mut().and_then(|row| row.last_mut());
                cell.unwrap().push_str(&tag.text);
            }
            _ => {}
        }
    }
    rows.retain(|row| !row.is_empty());
    for cell in rows.iter_mut().flatten() {
        *cell = cell.replace('\u{a0}', " ").trim().to_owned();
    }
    rows
}

pub(crate) async fn open(db: &TempDb) -> SocketAddr {
    start(app(db).await, http::api(), web::with_api(web::pages())).await
}

/// `open` with the memory of an installed serve: a page and the documents that it names are one read.
pub(crate) async fn open_keeping(db: &TempDb) -> SocketAddr {
    let pages = web::with_api(web::pages());
    start(keeping(db, LOOK).await, http::api(), pages).await
}

pub(crate) async fn page(addr: SocketAddr, target: &str) -> Vec<Tag> {
    let answer = asked(addr, target, OPS).await;
    assert_eq!(answer.status, 200, "{target}: {}", answer.text());
    let bytes = answer.text().len();
    assert!(bytes < 100_000, "{target}: {bytes} bytes");
    tags(answer.text())
}

/// The documents that a page names, in its order.
pub(crate) fn documents(page: &[Tag]) -> Vec<String> {
    let cite = links(within(page, "cite"));
    let of_api = cite.into_iter().filter(|href| href.starts_with("/v1/"));
    of_api
        .filter(|href| !href.contains("format=csv"))
        .map(str::to_owned)
        .collect()
}

pub(crate) async fn document(addr: SocketAddr, page: &[Tag], which: usize) -> Value {
    let documents = documents(page);
    asked(addr, &documents[which], OPS).await.ok()
}

/// The text of the element that begins at `at`, with that of the pieces in it: the number of an answer is one in the line
/// that cites it.
pub(crate) fn whole(tags: &[Tag], at: usize) -> String {
    let name = &tags[at].name;
    let end = tags[at..]
        .iter()
        .position(|tag| tag.name.strip_prefix('/') == Some(name));
    said(&tags[at..at + end.unwrap()])
}

/// Whether one line of `page` is `cite`, byte for byte: that of the answer has the number and its words before it.
pub(crate) fn has_cite(page: &[Tag], cite: &str) -> bool {
    let mut codes = (0..page.len()).filter(|at| page[*at].name == "code");
    codes.any(|at| {
        let line = whole(page, at);
        let before = line.strip_suffix(cite);
        before.is_some_and(|before| before.is_empty() || before.ends_with(" · "))
    })
}

/// The pages of the questions that this serve has, each with the parameters of a second request.
const PAGES: [(&str, &str, &str); 9] = [
    (
        "events",
        "/stats/events",
        "period=month&since=2026-03&kinds=1,7",
    ),
    ("authors", "/stats/authors", "period=week&compare=previous"),
    (
        "author_volume",
        "/stats/author-volume",
        "kinds=1,7&by=family&since=2026-02",
    ),
    (
        "replication",
        "/stats/replication",
        "kinds=1,7&compare=year",
    ),
    ("delay", "/stats/delay", "kinds=7&until=2026-10"),
    (
        "deletions",
        "/stats/deletions",
        "since=all&compare=previous",
    ),
    (
        "zaps",
        "/stats/zaps",
        "target_type=p&since=2026-10&until=2026-11",
    ),
    ("cited", "/stats/cited", "only=stored&limit=1"),
    (
        "summary",
        "/stats/summary",
        "since=2026-06&name=events_month",
    ),
];

/// The requests of one test at one time: each waits for the engine, one statement after the other.
pub(crate) const AT_ONCE: usize = 4;

// Property (`web::every_question_has_the_form`): each question page has the question of the core as its title, the closed
// parts, the cite line of its document byte for byte, and a link to each document that it reads; the form has the fields
// that its question takes and no other one; the address of the numbers of its insert day gives the same table, and a
// question that keeps only its last state says so in its place; each link of the page that changes it answers; its
// statement runs over the views; and no page is over its budget. Source of truth: the list of the questions, the documents
// of the API over the same socket, docs/spec/web.md#stats-page and #speed.
#[tokio::test]
async fn every_question_has_the_form() {
    let db = a_year().await;
    let addr = open_keeping(&db).await;
    let targets = PAGES.iter().flat_map(|(name, path, more)| {
        let targets = [(*path).to_owned(), format!("{path}?{more}")];
        targets.map(|target| (*name, *path, target))
    });
    let has_it = |(name, path, target)| has_the_form(&db, addr, name, path, target);
    stream::iter(targets)
        .for_each_concurrent(AT_ONCE, has_it)
        .await;
}

/// `target`, an address of the page `path` of the question `name`, has the form.
async fn has_the_form(db: &TempDb, addr: SocketAddr, name: &str, path: &str, target: String) {
    let of = QUESTIONS.iter().find(|of| of.name == name);
    let is_kept = of.is_none_or(|of| of.built.unwrap().question.per_insert_day());
    // the list of a day has no months, and no chart whose numbers stand apart
    let is_day = of.is_some_and(|of| of.built.unwrap().periods.is_empty());
    let (choice, table) = if is_day {
        ("replies", "events")
    } else {
        ("3 months", "numbers")
    };
    let page = page(addr, &target).await;
    let text = words(&page);
    if let Some(of) = of {
        assert!(
            text.contains(of.asks) && text.contains(of.meaning),
            "{target}: {text}"
        );
    }
    let first = document(addr, &page, 0).await;
    let cite = first["cite"].as_str().unwrap();
    assert!(has_cite(&page, cite), "{target}: {cite}: {text}");
    let command = cite.rsplit_once(" · ").unwrap().1;
    assert!(
        text.contains(&format!("in a terminal: {command}")),
        "{target}: {text}"
    );
    // the parts stand in one order: the question, what can be changed, its numbers, the closed parts
    let main = words(within(&page, "main"));
    let asks = of.map_or(SUMMARY_ASKS, |of| of.asks);
    let mut from = 0;
    for part in [
        "Statistics › ",
        asks,
        choice,
        "Other dates and filters",
        "Go on",
        if is_day { "" } else { "The numbers" },
        "How it is counted",
        "Cite, download, query",
        cite,
    ] {
        let at = main[from..].find(part);
        from += at.unwrap_or_else(|| panic!("{target}: {part}, after {from}: {main}"));
        from += part.len();
    }
    // a link of the period changes nothing else
    let kept = |href: &str| -> Vec<String> {
        let query = href.split_once('?').map_or("", |(_, query)| query);
        let times = ["since=", "until=", "month=", "cursor="];
        let mut kept: Vec<String> = query
            .split('&')
            .filter(|p| !p.is_empty() && !times.iter().any(|time| p.starts_with(time)))
            .map(|p| p.replace("%2C", ","))
            .collect();
        kept.sort_unstable();
        kept
    };
    let nav = page
        .iter()
        .position(|tag| tag.name == "nav" && tag.get("aria-label") == Some("Period"));
    assert_eq!(nav.is_none(), is_day, "{target}");
    let periods = page[nav.map_or(page.len(), |nav| nav + 1)..]
        .iter()
        .take_while(|tag| tag.name != "/nav");
    let periods: Vec<&str> = periods.filter_map(|tag| tag.get("href")).collect();
    assert_eq!(periods.len(), if is_day { 0 } else { 3 }, "{target}");
    for href in periods {
        assert_eq!(kept(href), kept(&target), "{target}: {href}");
    }
    for id in ["numbers", "method", "cite"]
        .into_iter()
        .skip(usize::from(is_day))
    {
        let fold = page
            .iter()
            .find(|tag| tag.name == "details" && tag.get("id") == Some(id));
        assert!(fold.unwrap().get("open").is_none(), "{target}: {id}");
    }
    for of in documents(&page) {
        let doc = asked(addr, &of, OPS).await;
        assert_eq!(doc.status, 200, "{target}: {of}: {}", doc.text());
    }

    // the fields are parameters of the document, and as_of only where an earlier day is exact
    let fields: Vec<&str> = page
        .iter()
        .filter(|tag| tag.name == "input" && tag.get("type") == Some("text"))
        .filter_map(|tag| tag.get("name"))
        .filter(|name| *name != "q")
        .collect();
    for time in ["since", "month"] {
        assert_eq!(fields.contains(&time), !is_day, "{target}: {fields:?}");
    }
    assert_eq!(fields.contains(&"as_of"), is_kept, "{target}: {fields:?}");
    for field in fields {
        let value = match field {
            "kinds" => "1",
            "name" => "events_month",
            "as_of" => "2026-12-09",
            "reference" => "reply",
            "target" => AUTHOR,
            _ => "2026-11",
        };
        let door = format!("/v1{path}?{field}={value}");
        let doc = asked(addr, &door, OPS).await;
        assert_eq!(doc.status, 200, "{door}: {}", doc.text());
    }

    let own: Vec<String> = links(&page)
        .into_iter()
        .filter(|href| href.starts_with(path) && !href.starts_with("/v1"))
        .map(str::to_owned)
        .collect();
    let later = own.iter().find(|href| href.contains("as_of=2026-12-09"));
    assert_eq!(later.is_some(), is_kept, "{target}: {own:?}");
    if let Some(later) = later {
        let again = self::page(addr, later).await;
        assert!(!rows(&page, table).is_empty(), "{target}");
        assert_eq!(rows(&again, table), rows(&page, table), "{later}");
    } else {
        assert!(
            text.contains("Only the last count is kept:"),
            "{target}: {text}"
        );
        // the recipe of the question, where the documentation has one
        let recipe = "The numbers of an earlier day, from the record: SQL recipe 12.";
        assert_eq!(text.contains(recipe), name == "authors", "{target}: {text}");
    }
    assert!(own.len() >= 3, "{target}: {own:?}");
    for href in own {
        let answer = asked(addr, href.split('#').next().unwrap(), OPS).await;
        assert_eq!(answer.status, 200, "{target}: {href}: {}", answer.text());
    }

    for sql in within(&page, "cite").iter().filter(|tag| tag.name == "pre") {
        let sql = sql.text.replace("bb.", &format!("{}.bb_", db.name()));
        let rows = format!("SELECT count() FROM ({sql})");
        let rows: u64 = db.clickhouse().query(&rows).fetch_one().await.unwrap();
        assert!(rows > 0, "{target}: {sql}");
    }
}

// Property (`web::a_month_that_nobody_was_asked_for_has_low_coverage`): a month before the history of the installation has
// no coverage in any document, and no page takes that for a month that was read whole: its number has the mark of low
// coverage in each chart and table, the line of the relays says that none was asked, and a change on it has no percent. A
// month with no number says nothing of its relays. Source of truth: the start of the history, written here, and
// docs/spec/web.md#state-of-a-period.
#[tokio::test]
async fn a_month_that_nobody_was_asked_for_has_low_coverage() {
    let db = a_year().await;
    for sql in [
        "TRUNCATE TABLE config_log".to_owned(),
        // from 2 July 2026 on
        "INSERT INTO config_log (at, provenance, levels, since) \
         VALUES ('2026-07-02 00:00:00', 'all', '{\"default\":\"full\"}', 1782950400)"
            .to_owned(),
        // two relays that hold events of 2025, so each month that they were asked for is whole
        "INSERT INTO relay_span (relay, first_ca, last_ca) SELECT number, 1735689600, 1796256000 FROM numbers(1, 2)"
            .to_owned(),
        // the log as it is of a month that no relay was asked for
        format!(
            "INSERT INTO headline_log (insert_day, name, start, value, relays_covered, relays_collected, low_coverage, at) \
             SELECT insert_day, name, start, value, 0, 0, false, now64(3) + 60 FROM headline_log FINAL \
             WHERE start = '2026-11-01' AND insert_day >= toDate({D} - 9)"
        ),
    ] {
        ch(&db, &sql).await;
    }
    let addr = open(&db).await;
    let is_asked = |month: &str| month >= "2026-07";
    for (target, table) in [
        ("/stats/events?period=month&since=all", "nums-over-time"),
        ("/stats/authors?period=month&since=all", "nums-over-time"),
        ("/stats/author-volume?kinds=1&since=all", "nums-over-time"),
        ("/stats/deletions?since=all", "numbers"),
        ("/stats/replication?kinds=1&since=all", "nums-over-time"),
        ("/kinds/1", "numbers"),
    ] {
        let page = page(addr, target).await;
        let table = rows(&page, table);
        let with_number = |row: &&Vec<String>| {
            row[0].starts_with("202") && row[1].starts_with(|c: char| c.is_ascii_digit())
        };
        let months: Vec<&Vec<String>> = table.iter().filter(with_number).collect();
        let before = months.iter().filter(|row| !is_asked(&row[0])).count();
        assert!(before >= 5 && before < months.len(), "{target}: {months:?}");
        for row in months {
            let is_low = !is_asked(&row[0]) || row[0] == "2026-12";
            let note = row.last().unwrap();
            assert_eq!(note.contains("low coverage"), is_low, "{target}: {row:?}");
        }
    }

    let nobody = "No relay was asked for the history of June 2026: low coverage";
    for target in [
        "/stats/events?month=2026-06",
        "/stats/authors?month=2026-06",
        "/stats/author-volume?month=2026-06",
        "/stats/deletions?month=2026-06",
    ] {
        let text = words(&page(addr, target).await);
        assert!(text.contains(nobody), "{target}: {text}");
        assert!(text.contains("June 2026 (low coverage)"), "{target}");
    }
    let text = words(&page(addr, "/stats/replication?kinds=1&month=2026-06").await);
    assert!(
        text.contains("No relay was asked for the history of June 2026 for kind 1"),
        "{text}"
    );
    // the month after it, which every relay gave
    let text = words(&page(addr, "/stats/authors?month=2026-07").await);
    assert!(
        text.contains("collected relays covered July 2026"),
        "{text}"
    );
    assert!(text.contains("June: 37,000, low coverage"), "{text}");
    // no number, and so no word of who gave it
    let text = words(&page(addr, "/stats/events?month=2026-06&kinds=12345").await);
    assert!(!text.contains("No relay was asked"), "{text}");

    let text = words(&page(addr, "/").await);
    assert!(
        text.contains("Events seen, November 2026 (low coverage)"),
        "{text}"
    );
    let summary = page(addr, "/stats/summary").await;
    let november = summary.iter().filter(|tag| tag.text == "low coverage");
    assert!(november.count() >= 5, "{}", words(&summary));
    let text = words(within(&page(addr, "/stats").await, "main"));
    assert!(
        text.contains("November 2026, low coverage"),
        "the list of the questions: {text}"
    );
}

// Property (`web::questions_equal_documents`): the numbers of each page are the items of its document, in the order of time,
// with "low coverage" beside a month that few relays gave and "so far" beside the one that runs. Source of truth: the
// documents that the page names, over the same socket.
#[tokio::test]
async fn questions_equal_documents() {
    let db = a_year().await;
    let addr = open(&db).await;

    // the keys: by month those on two days stand beside all of them
    let keys = page(addr, "/stats/authors?period=month&since=all").await;
    let doc = document(addr, &keys, 0).await;
    let low = |month: &str| {
        let coverage = doc["coverage"].as_array().unwrap();
        coverage
            .iter()
            .any(|of| of["month"] == month && of["low_coverage"] == true)
    };
    let wanted: Vec<[String; 3]> = doc["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            let month = &item["start"].as_str().unwrap()[..7];
            let days = match &item["two_days"] {
                Value::Null => "not counted yet".to_owned(),
                days => count(days),
            };
            [month.to_owned(), count(&item["authors"]), days]
        })
        .collect();
    let seen = rows(&keys, "nums-over-time");
    let cells: Vec<[String; 3]> = seen
        .iter()
        .map(|row| [row[0].clone(), row[1].clone(), row[2].clone()])
        .collect();
    assert_eq!(cells, wanted);
    assert_eq!(
        cells
            .iter()
            .filter(|cells| cells[2].contains("not counted yet"))
            .count(),
        1
    );
    assert!(low("2026-03"));
    for row in &seen {
        let note = row.last().unwrap();
        assert_eq!(note.contains("so far"), row[0] == "2026-12", "{row:?}");
        assert_eq!(note.contains("low coverage"), low(&row[0]), "{row:?}");
    }
    assert!(low("2026-12"), "the running month was read by none");
    let text = words(&keys);
    assert!(
        text.contains("42.0 k keys that signed an event in November 2026"),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "{} one-time keys are counted apart.",
            count(&doc["one_time_keys"])
        )),
        "{text}"
    );
    let weeks = page(addr, "/stats/authors?period=week&since=2026-11").await;
    let doc = document(addr, &weeks, 0).await;
    let starts: Vec<&str> = doc["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["start"].as_str().unwrap())
        .collect();
    let seen = rows(&weeks, "nums-over-time");
    assert_eq!(seen.iter().map(|row| &*row[0]).collect::<Vec<_>>(), starts);

    // the keys of each kind, NIP and family
    for by in ["", "?by=nip", "?by=family", "?by=all"] {
        let volume = page(addr, &format!("/stats/author-volume{by}")).await;
        let doc = document(addr, &volume, 2).await;
        let items = doc["items"].as_array().unwrap();
        let wanted: Vec<[String; 3]> = items
            .iter()
            .map(|item| ["authors", "events", "in_no_other"].map(|field| count(&item[field])))
            .collect();
        let seen: Vec<[String; 3]> = rows(&volume, "parts")
            .into_iter()
            .map(|row| [row[1].clone(), row[2].clone(), row[3].clone()])
            .collect();
        assert_eq!(seen, wanted, "{by}");
        assert!(!wanted.is_empty(), "{by}");
    }

    // the relays of each event: the share by month, the histogram of the last one
    let relays = page(addr, "/stats/replication").await;
    let doc = document(addr, &relays, 0).await;
    let items = doc["items"].as_array().unwrap();
    let share =
        |item: &Value| format!("{:.1} %", item["one_relay_share"].as_f64().unwrap() * 100.0);
    let seen = rows(&relays, "nums-over-time");
    assert_eq!(
        seen.iter().filter(|row| row[1] != "no event seen").count(),
        items.len()
    );
    for item in items {
        let row = seen
            .iter()
            .find(|row| row[0] == item["month"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            row[2..5],
            [
                count(&item["events"]),
                item["relays_p50"].to_string(),
                item["relays_p90"].to_string()
            ]
        );
    }
    let last = items
        .iter()
        .find(|item| item["month"] == "2026-11")
        .unwrap();
    let text = words(&relays);
    assert!(
        text.contains(&format!(
            "{} of the notes of November 2026 were seen on one relay only",
            share(last)
        )),
        "{text}"
    );
    let of = |from: u64, to: u64| {
        let buckets = last["buckets"].as_array().unwrap().iter();
        let own = buckets.filter(|b| (from..=to).contains(&b["relays_min"].as_u64().unwrap()));
        thousands(own.map(|b| b["events"].as_u64().unwrap()).sum())
    };
    let histogram = rows(&relays, "nums-relays");
    for (name, from, to) in [
        ("1", 1, 1),
        ("2", 2, 2),
        ("3 to 5", 3, 5),
        ("11 to 20", 11, 20),
        ("51 or more", 51, 100),
    ] {
        let row = histogram
            .iter()
            .find(|row| row[0] == name)
            .unwrap_or_else(|| panic!("{name}: {histogram:?}"));
        assert_eq!(row[1], of(from, to), "{name}");
    }
    assert_eq!(histogram.last().unwrap()[3], "100.0 %");

    // the delay: a histogram, whose months stand under it
    let delay = page(addr, "/stats/delay").await;
    let doc = document(addr, &delay, 0).await;
    let items = doc["items"].as_array().unwrap();
    let months = rows(&delay, "months");
    let wanted: Vec<[String; 3]> = items
        .iter()
        .map(|item| {
            let month = item["month"].as_str().unwrap();
            [
                match month {
                    "2026-12" => "2026-12 so far".to_owned(),
                    month => month.to_owned(),
                },
                count(&item["events"]),
                count(&item["events_live"]),
            ]
        })
        .collect();
    let seen: Vec<[String; 3]> = months
        .iter()
        .map(|row| [row[0].clone(), row[1].clone(), row[2].clone()])
        .collect();
    assert_eq!(seen, wanted);
    let last = items
        .iter()
        .find(|item| item["month"] == "2026-11")
        .unwrap();
    let under = format!("under {} s", last["p50_s"]["to_s"]);
    let row = months.iter().find(|row| row[0] == "2026-11").unwrap();
    assert_eq!(row[3], under);
    let chart = words(within(&delay, "over-time"));
    assert!(
        chart.contains("half by here") && chart.contains("95 % by here"),
        "{chart}"
    );
    assert!(
        words(&delay).contains(&format!(
            "{under} after its date, half of the notes of November 2026 that came live"
        )),
        "{}",
        words(&delay)
    );
    let late: u64 = last["buckets"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| b["late"] == "sync")
        .map(|b| b["events"].as_u64().unwrap())
        .sum();
    let shown: u64 = rows(&delay, "nums-delay")
        .iter()
        .map(|row| row[2].replace(',', "").parse::<u64>().unwrap())
        .sum();
    assert_eq!(shown, late);

    // the requests, and what they mark
    let requests = page(addr, "/stats/deletions").await;
    let doc = document(addr, &requests, 0).await;
    let seen = rows(&requests, "nums-over-time");
    let of = |month: &str, kind: u64| {
        let items = doc["items"].as_array().unwrap();
        items
            .iter()
            .find(|item| item["month"] == month && item["kind"] == kind)
            .map(|item| count(&item["requests"]))
    };
    for row in &seen {
        assert_eq!(of(&row[0], 5).as_ref(), Some(&row[1]), "{row:?}");
        assert_eq!(of(&row[0], 62).as_ref(), Some(&row[2]), "{row:?}");
        assert_eq!(row.last().unwrap(), note_of(&doc, &row[0]), "{row:?}");
    }
    assert_eq!(seen.len(), 12);
    let coverage = doc["coverage"].as_array().unwrap();
    let last = coverage.iter().find(|of| of["month"] == "2026-11").unwrap();
    let line = format!(
        "{} of {} collected relays covered November 2026",
        last["relays_covered"], last["relays_collected"]
    );
    let text = words(&requests);
    assert!(text.contains(&line), "{line}: {text}");
    for (id, fields) in [
        (
            "targets",
            &["id", "id_not_stored", "coordinate", "vanish"][..],
        ),
        (
            "marked",
            &[
                "deletion_requested_by_id",
                "deletion_requested_by_coordinate",
                "vanish_requested",
            ],
        ),
    ] {
        let wanted: Vec<String> = fields.iter().map(|field| count(&doc[id][field])).collect();
        let seen: Vec<String> = rows(&requests, id)
            .into_iter()
            .map(|row| row[1].clone())
            .collect();
        assert_eq!(seen, wanted, "{id}");
    }
}

// Property (`web::stats_part_not_kept`): at an earlier insert day a part that has no count of that day says so, with the way
// to the newest numbers, and no number stands in its place. Source of truth: `missing` of the document,
// docs/spec/web.md#states.
#[tokio::test]
async fn a_part_that_is_not_kept_says_so() {
    let db = a_year().await;
    let addr = open(&db).await;
    let target = "/stats/deletions?as_of=2026-12-08";
    let old = page(addr, target).await;
    let doc = document(addr, &old, 0).await;
    assert_eq!(
        doc["missing"]["targets"], "not_kept_per_insert_day",
        "{doc}"
    );
    for id in ["targets", "marked"] {
        assert!(rows(&old, id).is_empty(), "{id}");
        let block = within(&old, id);
        let text = words(block);
        assert!(text.contains("Not kept by day."), "{text}");
        assert_eq!(links(block), ["/stats/deletions"], "{id}");
    }
}

// Property (`web::stats_index_from_list`): the catalogue has each question of its one document under its theme, with the
// number that the document gives and its month; a question with a page leads to it, and no number is 0 where there is none.
// Source of truth: `/v1/stats` over the same socket, docs/spec/web.md#stats-index.
#[tokio::test]
async fn the_catalogue_is_the_list() {
    let db = a_year().await;
    let addr = open(&db).await;
    let index = page(addr, "/stats").await;
    assert_eq!(documents(&index), ["/v1/stats"]);
    let doc = document(addr, &index, 0).await;
    let items = doc["items"].as_array().unwrap();
    assert!(
        items.iter().filter(|item| item["now"].is_object()).count() >= 4,
        "{doc}"
    );
    // the rows of each group stand after its name
    let mut themes: BTreeMap<String, Vec<Vec<String>>> = BTreeMap::new();
    let mut theme = String::new();
    for row in rows(&index, "questions") {
        match row.as_slice() {
            [name] => theme.clone_from(name),
            _ => themes.entry(theme.clone()).or_default().push(row),
        }
    }
    let name_of = |token: &str| {
        let href = format!("#{token}");
        let link = index.iter().find(|tag| tag.get("href") == Some(&*href));
        link.unwrap_or_else(|| panic!("{href}")).text.clone()
    };
    // the question about one relay stands in the row of the list of the relays
    for item in items.iter().filter(|item| item["question"] != "relay") {
        let rows = &themes[&name_of(item["theme"].as_str().unwrap())];
        let asks = item["asks"].as_str().unwrap();
        let row = rows
            .iter()
            .find(|row| row[0] == asks)
            .unwrap_or_else(|| panic!("{asks}: {rows:?}"));
        if let Some(value) = item["now"]["value"].as_f64() {
            let value = match item["now"]["unit"].as_str() {
                Some("share") => format!("{:.1} %", value * 100.0),
                _ => count(&item["now"]["value"]),
            };
            assert!(
                row[1].starts_with(&value) && row[1].contains("November 2026"),
                "{asks}: {row:?}"
            );
        } else {
            assert!(!row[1].starts_with('0'), "{asks}: {row:?}");
        }
        // its page, or the command that has the answer
        let question = item["question"].as_str().unwrap();
        let path = format!("/stats/{question}");
        let has_page = links(within(&index, "questions")).contains(&&*path);
        let command = format!("bigbrotr stats {question}");
        assert!(has_page || row[1].contains(&command), "{asks}: {row:?}");
    }
    // the pages that are no question of the list have their answer from the page that they open
    let of = |asks: &str| {
        let row = themes.values().flatten().find(|row| row[0] == asks);
        row.unwrap_or_else(|| panic!("{asks}"))[1].clone()
    };
    let kinds = rows(&page(addr, "/kinds").await, "list");
    let first = format!(
        "{} has the most: {} events, November 2026",
        kinds[0][0], kinds[0][3]
    );
    assert_eq!(of("Kinds: which are in use"), first);
    let relays = asked(addr, "/v1/relays/count?by=network", OPS).await.ok();
    let most = relays["items"].as_array().unwrap();
    let most = most.iter().max_by_key(|item| item["relays"].as_u64());
    let most = most.unwrap();
    let place = of("Relays by country and network: where they are");
    let network = format!(
        "{} has the most: {} of ",
        most["value"].as_str().unwrap(),
        count(&most["relays"])
    );
    assert!(place.starts_with(&network), "{place}: {relays}");
    assert_eq!(
        of("Ranking: which keys the seeds trust"),
        "no ranking: no seeds"
    );
    let moved = |is: fn(f64) -> bool| {
        let now = items.iter().map(|item| &item["now"]);
        let now = now.filter(|now| now["coverage_changed"] != true);
        let changes = now.filter_map(|now| now["change"].as_f64());
        changes.filter(|change| is(*change)).count()
    };
    let (rose, fell) = (moved(|change| change > 0.0), moved(|change| change < 0.0));
    let change = of(SUMMARY_ASKS);
    let ends = format!(" that have a change, {rose} rose and {fell} fell");
    assert!(change.ends_with(&ends), "{change}: {doc}");
    assert_eq!(
        of("Relays: which there are, and what each offers"),
        "a list of relays"
    );
    // the label of the field, as its schema has it
    let text = words(within(&index, "questions"));
    for wanted in [
        "52,000 events, November 2026",
        "42,000 authors, November 2026",
        "31.2 % seen on one relay only, November 2026",
    ] {
        assert!(text.contains(wanted), "{wanted}: {text}");
    }
    // each way in is a page, and each group of the specification has its place, also under an anchor of before
    let has = |id: &str| index.iter().any(|tag| tag.get("id") == Some(id));
    for href in links(within(&index, "main")) {
        if let Some(group) = href.strip_prefix('#') {
            assert!(has(group), "{href}");
        } else if href.starts_with("/stats") {
            assert_eq!(asked(addr, href, OPS).await.status, 200, "{href}");
        }
    }
    for group in [
        "published",
        "keys",
        "relays",
        "spread",
        "removal",
        "size",
        "speed",
        "outbox",
        "protocol",
        "money",
    ] {
        assert!(has(group), "{group}");
    }
}

/// The answer in the row of `/stats` that asks `asks`.
pub(crate) fn answer_of(stats: &[Tag], asks: &str) -> String {
    let mut rows = rows(stats, "questions").into_iter();
    let row = rows.find(|row| row[0] == asks);
    row.unwrap_or_else(|| panic!("{asks}"))[1].clone()
}

// Property: where no number is comparable with the one before, the row of the changes says that, and not that
// a month is still to come. Source of truth: `/v1/stats` over the same socket, and the coverage written here.
#[tokio::test]
async fn numbers_of_other_relays_give_no_change() {
    let db = a_year().await;
    let low = "ALTER TABLE headline_log UPDATE low_coverage = 1 WHERE start = '2026-11-01' SETTINGS mutations_sync = 1";
    ch(&db, low).await;
    let addr = open(&db).await;
    let index = page(addr, "/stats").await;
    let doc = document(addr, &index, 0).await;
    let items = doc["items"].as_array().unwrap().iter();
    let changes = items
        .map(|item| &item["now"])
        .filter(|now| now["change"].is_number());
    let changes: Vec<&Value> = changes.collect();
    assert!(
        changes.len() == 4 && changes.iter().all(|now| now["coverage_changed"] == true),
        "{doc}"
    );
    assert_eq!(
        answer_of(&index, SUMMARY_ASKS),
        "not comparable: the last two months were read from different relays"
    );
}

// Property (`web::stats_index_states`): a question that this installation cannot answer says why in its row, with no number
// in its place: each one that needs the events where only the census runs, and the deletion requests where the events are
// stored without their tags, and what only the census measures where it does not run. Source of truth:
// docs/spec/web.md#states and #stats-index.
#[tokio::test]
async fn the_catalogue_says_why_there_is_no_number() {
    let numbers = async |db: &TempDb, level: Level| -> Vec<(Value, String)> {
        let store = db.store_as(&db.reader().await).await;
        let core = query_storing(db, store, KindPolicy::all(level)).await;
        let pages = web::with_api(web::pages());
        let addr = start(private(db, core).await, http::api(), pages).await;
        let index = page(addr, "/stats").await;
        let doc = document(addr, &index, 0).await;
        let shown = rows(&index, "questions");
        let has_shared = index.iter().any(|tag| tag.get("id") == Some("reasons"));
        let shared = match has_shared {
            true => words(within(&index, "reasons")),
            false => String::new(),
        };
        // a row with the word alone has its reason over the table, once
        let row = |item: &Value| {
            let own = shown.iter().find(|row| item["asks"] == row[0]);
            let own = own.unwrap_or_else(|| panic!("{item}"))[1].clone();
            // what stands after the word of a question with no page is no part of its reason
            let word = own.split("; no page yet").next().unwrap_or_default();
            match shared.find(&format!("{word}: ")) {
                Some(at) => shared[at..].to_owned(),
                None => own,
            }
        };
        for own in &shown {
            assert!(own.get(1).is_none_or(|now| !now.is_empty()), "{own:?}");
            let reason = own.get(1).and_then(|now| now.split_once(": "));
            let of = |row: &&Vec<String>| row.get(1) == own.get(1);
            let many = shown.iter().filter(of).count();
            assert!(reason.is_none() || many < 3, "{many}: {own:?}");
        }
        let items = doc["items"].as_array().unwrap();
        items
            .iter()
            .filter(|item| item["question"] != "relay")
            .map(|item| (item["question"].clone(), row(item)))
            .collect()
    };
    let census = TempDb::with_views().await;
    governor::upsert(census.postgres(), &tick()).await.unwrap();
    census.postgres().batch_execute(ROLES).await.unwrap();
    for (question, now) in numbers(&census, Level::Skip).await {
        assert!(!now.starts_with('0'), "{question}: {now}");
        // the two that the census itself answers wait for its first day
        let of_census = question == "relay-reach" || question == "relay-census";
        let wanted = "not collected: this installation runs only the census";
        assert_eq!(now.contains(wanted), !of_census, "{question}: {now}");
    }
    let lean = a_year().await;
    let no_census = "DELETE FROM role_status WHERE role = 'census'";
    lean.postgres().batch_execute(no_census).await.unwrap();
    let found = numbers(&lean, Level::Meta).await;
    let (_, now) = found
        .iter()
        .find(|(question, _)| question == "deletions")
        .unwrap();
    assert!(now.starts_with("not measured here: kinds 5, 62"), "{now}");
    assert!(
        found.iter().all(|(_, now)| !now.starts_with('0')),
        "{found:?}"
    );
    for of_census in ["relay-reach", "relay-census"] {
        let (_, now) = found.iter().find(|(q, _)| q == of_census).unwrap();
        assert!(
            now.contains("the census does not run"),
            "{of_census}: {now}"
        );
    }
    // the first rows of the arrival spread are later than the next count, but on an old installation that has its table
    // to build again
    for table in ["arrival_spread", "config_log"] {
        ch(&lean, &format!("TRUNCATE TABLE {table}")).await;
    }
    ch(
        &lean,
        "ALTER TABLE derived_state DELETE WHERE tbl = 'arrival_spread' SETTINGS mutations_sync = 1",
    )
    .await;
    for (days, wanted) in [
        (
            1,
            "not counted yet: an event has 7 days to arrive on other relays",
        ),
        (60, "not counted yet"),
    ] {
        let start = format!(
            "INSERT INTO config_log (at, provenance, levels, since) \
             VALUES (toDateTime(toDate({D} - {days})), 'all', '{{\"default\":\"full\"}}', 0)"
        );
        ch(&lean, &start).await;
        let found = numbers(&lean, Level::Full).await;
        let mut found = found.iter();
        let spread = found.find(|(question, _)| question == "arrival-spread");
        assert!(spread.unwrap().1.starts_with(wanted), "{spread:?}");
    }
}

// Property (`web::summary_rows_equal_log`): each month of each headline has the value that was shown last and the one that
// was shown first, with their days, the words of low coverage where the month has it, and the page of its number of today. Source of
// truth: the document that the page names, over the same socket.
#[tokio::test]
async fn the_summary_is_the_log() {
    let db = a_year().await;
    let addr = open(&db).await;
    let summary = page(addr, "/stats/summary").await;
    let doc = document(addr, &summary, 0).await;
    let items = doc["items"].as_array().unwrap();
    let table = rows(&summary, "months");
    let events: Vec<&Value> = items
        .iter()
        .filter(|item| item["name"] == "events_month")
        .collect();
    let row = table
        .iter()
        .find(|row| row[0].starts_with("Events seen"))
        .unwrap();
    assert_eq!(row.len(), 1 + events.len());
    // 2026-01 to 2026-12, whose last month has not ended
    assert_eq!(events.len(), 11);
    // the newest month first
    for (cell, item) in row[1..].iter().zip(events.iter().rev()) {
        let [last, first] = ["last", "first"].map(|of| count(&item[of]["value"]));
        assert!(cell.starts_with(&last), "{cell}: {item}");
        assert!(
            cell.contains(&format!("9 Decfirst {first}, 30 Nov")) || cell.contains("low coverage"),
            "{cell}"
        );
        let is_low = item["coverage"]["low_coverage"] == true;
        let words = cell.matches("low coverage").count();
        assert_eq!(words, usize::from(is_low), "{cell}: {item}");
    }
    let page_of = |item: &Value| item["links"]["now"].as_str().unwrap().replace("/v1", "");
    let named = links(within(&summary, "months"));
    for item in &events {
        assert!(named.contains(&&*page_of(item)), "{item}");
        assert_eq!(asked(addr, &page_of(item), OPS).await.status, 200);
    }
    // a headline that the log does not have says so, with no 0
    let new = table
        .iter()
        .find(|row| row[0] == "Keys seen for the first time");
    assert_eq!(new.unwrap()[1..], ["not in the log"]);
    // and one that this installation cannot make says why
    let store = db.store_as(&db.reader().await).await;
    let core = query_storing(&db, store, KindPolicy::all(Level::Skip)).await;
    let pages = web::with_api(web::pages());
    let skips = start(private(&db, core).await, http::api(), pages).await;
    let table = rows(&page(skips, "/stats/summary").await, "months");
    let new = table
        .iter()
        .find(|row| row[0] == "Keys seen for the first time");
    assert_eq!(new.unwrap()[1..], ["not collected"]);
    // the word of one number is not said of all of them, where the range has no month
    let before = words(&page(skips, "/stats/summary?until=2025-01").await);
    assert!(
        before.contains("The log has no month of this time.") && !before.contains("not collected"),
        "{before}"
    );

    // the file has the same values
    let csv = links(&summary)
        .into_iter()
        .find(|href| href.starts_with("/v1/stats/summary") && href.contains("format=csv"));
    let file = asked(addr, csv.unwrap(), OPS).await;
    let mut lines = file.text().lines();
    let cells = |line: &str| -> Vec<String> {
        line.split(',')
            .map(|cell| cell.trim_matches('"').to_owned())
            .collect()
    };
    let heads = cells(lines.next().unwrap());
    let at = |name: &str| {
        heads
            .iter()
            .position(|head| *head == name)
            .unwrap_or_else(|| panic!("{name}: {heads:?}"))
    };
    let (name, last, first) = (at("name"), at("last.value"), at("first.value"));
    let of_events: Vec<[String; 2]> = lines
        .map(cells)
        .filter(|cells| cells[name] == "events_month")
        .map(|cells| [cells[last].to_owned(), cells[first].to_owned()])
        .collect();
    let of_document = |item: &&Value| ["last", "first"].map(|of| item[of]["value"].to_string());
    assert_eq!(
        of_events,
        events.iter().map(of_document).collect::<Vec<_>>()
    );
}

// Property (`web::a_question_says_what_it_shows`): the chart of a request begins with it, also where the months that it
// stands against are not recorded; the row of the kinds names those of the chart; a list is read as its example is
// written; and the headline numbers of an installation that collects nothing say why there are none. Source of truth: the
// rows written here, and docs/spec/web.md#stats-page and #states.
#[tokio::test]
async fn a_question_says_what_it_shows() {
    let db = a_year().await;
    for sql in [
        "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
         SELECT 20150 + number * 30, 1, 20170 + number * 25, 50, 1, 0 FROM numbers(4)",
        "INSERT INTO seen_day (ins, month, events) \
         SELECT 20170 + number * 25, toStartOfMonth(toDate(20150 + number * 30)), 50 FROM numbers(4)",
        "INSERT INTO config_log (at, provenance, levels, since) VALUES \
         ('2025-03-10 00:00:00', 'off', '{\"default\":\"full\"}', 0), \
         ('2025-06-20 00:00:00', 'all', '{\"default\":\"full\"}', 0)",
    ] {
        ch(&db, sql).await;
    }
    let addr = open(&db).await;
    let relays = page(addr, "/stats/replication?compare=year").await;
    let doc = document(addr, &relays, 0).await;
    assert!(!doc["not_recorded"].as_array().unwrap().is_empty(), "{doc}");
    let seen = rows(&relays, "nums-over-time");
    assert_eq!((seen.len(), &*seen[0][0]), (12, "2026-01"));

    let volume = page(addr, "/stats/author-volume?kinds=7&family=note").await;
    let text = words(within(&volume, "over-time"));
    assert!(text.contains("noteskind 7"), "{text}");

    let written = "/stats/summary?name=events_month,%20authors_month";
    let written = asked(addr, written, OPS).await;
    let clean = "/stats/summary?name=events_month,authors_month";
    assert_eq!(
        (written.status, written.header("location")),
        (303, Some(clean))
    );
    page(addr, clean).await;

    let census = TempDb::with_views().await;
    governor::upsert(census.postgres(), &tick()).await.unwrap();
    census.postgres().batch_execute(ROLES).await.unwrap();
    let store = census.store_as(&census.reader().await).await;
    let core = query_storing(&census, store, KindPolicy::all(Level::Skip)).await;
    let pages = web::with_api(web::pages());
    let addr = start(private(&census, core).await, http::api(), pages).await;
    let text = words(&page(addr, "/stats/summary").await);
    assert!(
        text.contains("This installation runs only the census."),
        "{text}"
    );
}

/// The value of `at` in an item, as a table prints it.
fn printed(item: &Value, at: &str) -> String {
    match &item[at] {
        Value::Null => String::new(),
        share if at.ends_with("_share") => format!("{:.1} %", share.as_f64().unwrap() * 100.0),
        n => count(n),
    }
}

// Property (`web::a_comparison_is_that_of_the_document`): with `compare` each row has the number of the other period and the
// change of the document, and two kinds side by side have the numbers of each, on every page that takes them. Source of
// truth: the documents that the page names, over the same socket.
#[tokio::test]
async fn a_comparison_is_that_of_the_document() {
    let db = a_year().await;
    let addr = open(&db).await;
    // the page, the field that the change of its document is of, the columns of a kind and the places in them of that number,
    // of the other period's and of the change, and the kinds side by side
    let pages: [(&str, &str, [usize; 4], &[u64]); 6] = [
        ("/stats/events?period=month", "events", [3, 0, 1, 2], &[]),
        (
            "/stats/events?period=month&kinds=1,7",
            "events",
            [3, 0, 1, 2],
            &[1, 7],
        ),
        ("/stats/authors?period=month", "authors", [3, 0, 1, 2], &[]),
        // the chart has the share of the most active keys, and the change is that of the keys
        (
            "/stats/author-volume?kinds=1,7",
            "authors",
            [6, 2, 3, 4],
            &[1, 7],
        ),
        (
            "/stats/replication?kinds=1,7",
            "one_relay_share",
            [6, 0, 4, 5],
            &[1, 7],
        ),
        ("/stats/deletions", "requests", [3, 0, 1, 2], &[5, 62]),
    ];
    for (path, field, [columns, own, other, change], kinds) in pages {
        for compare in ["previous", "year"] {
            let sign = if path.contains('?') { '&' } else { '?' };
            let target = format!("{path}{sign}compare={compare}");
            let page = page(addr, &target).await;
            let doc = document(addr, &page, 0).await;
            let seen = rows(&page, "nums-over-time");
            let items = doc["items"].as_array().unwrap();
            let is_of = |item: &Value, kind: Option<&u64>| kind.is_none_or(|k| item["kind"] == *k);
            let lines: Vec<Option<&u64>> = match kinds {
                [] => vec![None],
                kinds => kinds.iter().map(Some).collect(),
            };
            // where every change has the same words, they stand once above the table
            let others = "not comparable";
            let known = items.iter().filter(|item| !item["change"].is_null());
            let is_once = known.clone().count() > 1
                && known.clone().all(|item| item["coverage_changed"] == true);
            let table = words(within(&page, "nums-over-time"));
            assert_eq!(table.contains(&format!(": {others}")), is_once, "{target}");
            let mut compared = 0;
            for item in items {
                let start = item["start"].as_str().or(item["month"].as_str()).unwrap();
                let row = seen.iter().find(|row| row[0] == start[..7]).unwrap();
                let line = lines.iter().position(|kind| is_of(item, *kind)).unwrap();
                let of_line = &row[1 + line * columns..];
                let number = of_line[own].split(' ').next().unwrap();
                match field {
                    // the chart has it as a number of percent
                    "one_relay_share" => {
                        let share = item[field].as_f64().unwrap() * 100.0;
                        assert!(
                            (number.parse::<f64>().unwrap() - share).abs() < 0.006,
                            "{row:?}"
                        );
                    }
                    _ => assert_eq!(number, count(&item[field]), "{target}: {row:?}"),
                }
                let then = &item["compared"];
                let changed = match &item["change"] {
                    _ if item["change"].is_null() => String::new(),
                    _ if is_once => "\u{2013}".to_owned(),
                    _ if item["coverage_changed"] == true => others.to_owned(),
                    change => {
                        let percent = change.as_f64().unwrap() * 100.0;
                        format!("{percent:+.1} %")
                    }
                };
                let cells = [printed(then, field), changed];
                let zero = cells[1].replace(['+', '-'], "");
                let shown = [&of_line[other], &of_line[change]];
                assert_eq!(*shown[0], cells[0], "{target}: {item}: {row:?}");
                assert!(
                    *shown[1] == cells[1] || zero == *shown[1],
                    "{target}: {item}: {row:?}"
                );
                if field == "authors" && columns == 6 {
                    let share = item["top100_share"].as_f64().unwrap() * 100.0;
                    let drawn: f64 = of_line[0].split(' ').next().unwrap().parse().unwrap();
                    assert!((drawn - share).abs() < 0.006, "{target}: {row:?}");
                    assert_eq!(of_line[1], printed(then, "top100_share"), "{row:?}");
                    assert_eq!(of_line[5], printed(item, "top10_share"), "{row:?}");
                }
                compared += usize::from(!then.is_null());
            }
            assert!(compared > 0, "{target}");
        }
    }
}

/// The months of ten years up to the one of `D`, each with six kinds of numbers of seven digits, and the days of a year.
pub(crate) async fn ten_years() -> TempDb {
    let db = world_with(&[]).await;
    let first = "addMonths(toDate('2016-12-01'), number)";
    let month = format!("toYYYYMM({first})");
    let kinds = "ARRAY JOIN [1, 3, 6, 7, 10002, 30023] AS kind";
    for sql in [
        format!(
            "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
             SELECT {first}, kind, {D}, 1234567 + number * 1000 + kind, 100, 0 FROM numbers(121) {kinds}"
        ),
        format!(
            "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
             SELECT toDate({D} - number), kind, {D} - 1, 123456 + number * 7, 100, 0 FROM numbers(400) {kinds}"
        ),
        format!(
            "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
             SELECT {first}, kind, {D}, 1234 + number, 100, 0 FROM numbers(121) ARRAY JOIN [5, 62] AS kind"
        ),
        format!(
            "INSERT INTO active_authors (period, start, n, as_of) \
             SELECT 'month', {first}, 1234567 + number, {D} FROM numbers(121)"
        ),
        format!(
            "INSERT INTO active_authors (period, start, n, as_of) \
             SELECT 'week', toDate('2016-12-05') + number * 7, 1234567 + number, {D} FROM numbers(523)"
        ),
        format!(
            "INSERT INTO active_authors (period, start, n, as_of) \
             SELECT 'day', toDate({D} - number), 123456 - number, {D} FROM numbers(800)"
        ),
        format!(
            "INSERT INTO author_volume_month (month, scope, kind, label, b, authors, events, in_no_other, top, as_of) \
             SELECT {first}, 'kind', kind, '', 0, 1234567 + number, 2345678, 1234, arrayMap(i -> 40, range(200)), {D} \
             FROM numbers(120) {kinds}"
        ),
        format!(
            "INSERT INTO replication (month, kind, k, ins, delta) \
             SELECT {month}, kind, 1 + k, {D}, 1234567 / (1 + k) FROM numbers(121) {kinds} ARRAY JOIN range(60) AS k"
        ),
        format!(
            "INSERT INTO delay_first (month, kind, b, late, ins, n) \
             SELECT {month}, kind, b, 'no', {first}, 123456 / (1 + b) FROM numbers(121) {kinds} ARRAY JOIN range(24) AS b"
        ),
        format!(
            "INSERT INTO relay_kind_month (relay, month, kind, ins, n) \
             SELECT relay, {month}, kind, {D}, 5000 FROM numbers(121) ARRAY JOIN [1, 2] AS relay {kinds}"
        ),
        // every second month has low coverage, whose hatch and words take the most bytes
        format!(
            "INSERT INTO coverage_month (relay, month, access, method, covered_s, window_s, kinds_skipped, as_of) \
             SELECT relay, {month}, 'anon', 'req', if(number % 2 = 0 AND relay > 1, 1000, 2592000), 2592000, [], {D} \
             FROM numbers(121) ARRAY JOIN range(1, 19) AS relay"
        ),
        format!(
            "INSERT INTO headline_log (insert_day, name, start, value, relays_covered, relays_collected, low_coverage, at) \
             SELECT {D} - 9 + s * 9, name, {first}, 1234567 + s, 17, 18, 1, now64(3) \
             FROM numbers(120) ARRAY JOIN [0, 1] AS s ARRAY JOIN \
             ['events_month', 'authors_month', 'authors_new_month', 'authors_two_days_month', 'authors_note_month', \
              'relays_month', 'relays_half', 'relays_90', 'one_relay_share', 'relays_p50'] AS name"
        ),
        // each target the receiver, the zapped event and the sender of receipts of every class
        format!(
            "INSERT INTO zap_month (month, target_type, target, ins, receipts, msat, amounts, invalid, repeated, implausible, \
                                    self_n, self_msat, recv_n, recv_msat) \
             SELECT {month}, of, if(target = 0, unhex('{AUTHOR}'), SHA256(toString(target))), {D}, 123456, 1234567890123456, \
                    [1234567890123], 123456, 123456, 123456, 123456, 1234567890123, 123456, 1234567890123 \
             FROM numbers(121) ARRAY JOIN ['p', 'e', 'P'] AS of ARRAY JOIN range(60) AS target"
        ),
        format!(
            "INSERT INTO zap_signer_month (month, signer, ins, receipts, invalid, repeated, implausible, self_n, recv_n, unknown) \
             SELECT {month}, SHA256(toString(signer)), {D}, 7654321, 123456, 123456, 123456, 123456, 123456, 123456 \
             FROM numbers(121) ARRAY JOIN range(12) AS signer"
        ),
    ] {
        // an insert takes 100 partitions at most, and a partition is a month
        let sql = format!("{sql} SETTINGS max_partitions_per_insert_block = 0");
        ch(&db, &sql).await;
    }
    more_relays(&db, 120).await;
    fill(&db, 121, 120).await;
    // the country of none of these relays is known, and each has the name of its URL
    let long: Vec<R> = (201..=260)
        .map(|n| {
            let path = "a".repeat(220);
            R::active(n, &format!("wss://r{n}.example/{path}"), n, "up")
        })
        .collect();
    world::registry(&db, &long).await;
    let groups = format!(
        "INSERT INTO holder_month (month, dim, key, position, events, notes, on_one_relay, as_of) \
         SELECT toDate('2026-11-01'), 'no_other_country', concat('relay:', toString(k)), 0, 1500, 9, 1500, {D} \
         FROM (SELECT arrayJoin(range(201, 261)) AS k)"
    );
    ch(&db, &groups).await;
    db
}

// Property (`web::the_largest_address_has_its_budget`): no address of a question page is over 100 KB, on ten years with one
// to six kinds, each month beside that of a year before: fewer kinds are not always fewer bytes, because a figure with
// fewer periods has the words of each one under the pointer. A table that has no room for every period has the newest 24,
// and links the document that has them all; and the answer is that of the last closed month also where the document of the
// chart does not go so far. Source of truth: docs/spec/web.md#speed, and the documents over the same socket.
#[tokio::test]
async fn the_largest_address_has_its_budget() {
    let db = ten_years().await;
    let addr = open_keeping(&db).await;
    let kinds = ["1", "3", "6", "7", "10002", "30023"];
    let mut targets = [
        "/stats/events?since=2025-11&compare=year",
        "/stats/events?since=2025-11",
        "/stats/events?period=month&since=all&compare=year",
        "/stats/authors?period=day&since=2025-11&compare=year",
        "/stats/authors?period=week&since=all&compare=year",
        "/stats/authors?period=month&since=all&compare=year",
        "/stats/authors?period=month&since=all",
        "/stats/author-volume?since=all&compare=year",
        "/stats/replication?since=all&compare=year",
        "/stats/deletions?since=all&compare=year",
        "/stats/overlap",
        "/stats/overlap?relay=wss://r1.example",
        "/stats/overlap?since=all&relay_a=wss://r1.example&relay_b=wss://r3.example",
        "/stats/arrival-spread?since=all",
        "/stats/arrival-spread?since=all&kinds=30023",
        "/stats/spot-checks",
        "/stats/spot-checks?since=all&relay=wss://r1.example",
        "/stats/relay-reach",
        "/stats/overlap?limit=500",
        "/stats/relay-reach?limit=500",
        "/stats/relay-census?since=2025-11",
        "/stats/relay-census?since=2025-11&by=software",
        "/stats/relay-census?since=2025-11&by=software&scope=known",
        "/stats/relay-census?by=software",
        "/stats/relay-census?by=version",
        "/stats/relay-census?since=2026-08&by=tls_issuer&limit=500",
        "/stats/one-group?since=all",
        "/stats/one-group?since=all&by=country",
        "/stats/one-group?since=all&by=software",
        "/stats/spot-checks?limit=500",
        "/relays/wss/r1.example?view=collection",
        "/stats/summary?since=all",
        "/stats/summary",
        "/stats/zaps?since=all",
        "/stats/zaps?since=all&target_type=p",
        "/stats/zaps?since=all&target_type=e",
        "/stats/zaps?since=all&target=1111111111111111111111111111111111111111111111111111111111111111",
        "/stats",
    ]
    .map(str::to_owned)
    .to_vec();
    for most in 1..=kinds.len() {
        let kinds = kinds[..most].join(",");
        let of = [
            "/stats/events?period=month&since=all&compare=year",
            "/stats/events?period=month&since=all",
            "/stats/events?since=2025-11&compare=year",
            "/stats/events?since=2025-11",
            "/stats/events?compare=year",
            "/stats/events?",
            "/stats/author-volume?since=all&compare=year",
            "/stats/author-volume?since=all",
            "/stats/replication?since=all&compare=year",
            "/stats/replication?since=all",
            "/stats/delay?since=all",
            "/stats/deletion-compliance?limit=500",
            "/stats/deletion-compliance?since=all&relay=wss://r1.example",
            "/stats/no-holder-left?since=all",
            "/stats/selective-absence?limit=500",
            "/stats/selective-absence?since=all&relay=wss://r1.example",
        ];
        let of = of.map(|target| format!("{target}&kinds={kinds}").replace("?&", "?"));
        targets.extend(of);
    }
    let sizes = stream::iter(&targets).map(|target| async move {
        let answer = asked(addr, target, OPS).await;
        assert_eq!(answer.status, 200, "{target}: {}", answer.text());
        if target.contains("compare=") {
            let page = tags(answer.text());
            let table = within(&page, "numbers");
            let text = words(table);
            let shown = rows(&page, "nums-over-time");
            assert_eq!(
                shown.len(),
                if text.contains(" in the JSON") {
                    24
                } else {
                    30
                },
                "{target}"
            );
            let json = links(table)
                .into_iter()
                .find(|href| href.starts_with("/v1/"));
            if let Some(json) = json {
                let doc = asked(addr, json, OPS).await.ok();
                assert!(
                    doc["items"].as_array().unwrap().len() > 24,
                    "{target}: {json}"
                );
            } else {
                assert_eq!(shown.len(), 30, "{target}");
            }
        }
        (target, answer.text().len())
    });
    let sizes: Vec<_> = sizes.buffer_unordered(AT_ONCE).collect().await;
    assert_eq!(sizes.len(), targets.len());
    let over: Vec<_> = sizes.iter().filter(|(_, size)| *size > 100_000).collect();
    assert!(over.is_empty(), "{over:#?}");

    // the headline numbers: each row has the newest 24 months whole, and the months before them are one link away
    let summary = page(addr, "/stats/summary?since=all").await;
    let table = rows(&summary, "months");
    assert_eq!(table.len(), 10);
    for row in &table {
        // the month that runs is not in the log
        assert_eq!(row.len(), 1 + 23, "{row:?}");
        assert!(!row.iter().any(|cell| cell.contains("log")), "{row:?}");
    }
    let before = links(&summary);
    let before = before.iter().find(|href| href.ends_with("until=2024-12"));
    let before = page(addr, before.unwrap()).await;
    assert_eq!(rows(&before, "months")[0].len(), 1 + 24);

    // so does the document of one relay, or of one pair
    let (six, one) = (kinds.join(","), "relay=wss://r1.example");
    // of the newest months up to the last closed one, and not of all ten years
    let ends_there = |doc: &Value| {
        let items = doc["items"].as_array().unwrap().iter();
        let months: Vec<&str> = items.map(|item| item["month"].as_str().unwrap()).collect();
        months.contains(&"2026-11") && months.iter().all(|month| *month > "2016-12")
    };
    for (target, wanted) in [
        (
            format!("/stats/deletion-compliance?since=all&kinds={six}&{one}"),
            "of the 8,990 notes of November 2026",
        ),
        (
            format!("/stats/selective-absence?since=all&kinds={six}&{one}"),
            "of the 699,100 notes of November 2026",
        ),
        (
            "/stats/overlap?since=all&relay_a=wss://r1.example&relay_b=wss://r3.example".to_owned(),
            "of the events of A of November 2026 were also on B",
        ),
    ] {
        let page = page(addr, &target).await;
        // the page has no room for the whole record: its document is of the newest months, and a link leads to the others
        let doc = document(addr, &page, 0).await;
        assert!(doc["next"].is_null() && ends_there(&doc), "{target}");
        let text = words(&page);
        assert!(text.contains("Earlier ones, from "), "{target}: {text}");
        assert!(text.contains(wanted), "{target}: {text}");
    }

    // and so has the delay, whose answer is of the same month
    let delay = page(addr, &format!("/stats/delay?since=all&kinds={six}")).await;
    let doc = document(addr, &delay, 0).await;
    assert!(ends_there(&doc), "{}", doc["cite"]);
    let text = words(&delay);
    assert!(
        text.contains("of the notes of November 2026 that came live had arrived here"),
        "{text}"
    );
    assert!(
        text.contains("half by here") || !within(&delay, "nums-delay").is_empty(),
        "{text}"
    );
}

// Property (`web::the_first_month_has_its_answer`): in the first month of an installation, and for the running month, each
// page gives the number of the month so far, with its name; a page whose table has a month after its end says that. Source
// of truth: the rows written here, docs/spec/web.md#stats-page, part 2.
#[tokio::test]
async fn the_first_month_has_its_answer() {
    let db = world_with(&[]).await;
    for table in [
        "kind_day",
        "active_authors",
        "author_volume_month",
        "replication",
        "replication_month",
        "delay_first",
        "headline_log",
    ] {
        ch(&db, &format!("TRUNCATE TABLE {table}")).await;
    }
    for sql in [
        format!(
            "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
             SELECT toDate('2026-12-03'), k.1, {D}, k.2, 100, 0 FROM numbers(1) ARRAY JOIN [(1, 4000), (5, 30)] AS k"
        ),
        format!(
            "INSERT INTO active_authors (period, start, n, as_of) \
             SELECT p.1, toDate(p.2), 700, {D} FROM numbers(1) \
             ARRAY JOIN [('month', '2026-12-01'), ('week', '2026-11-30'), ('day', '2026-12-03')] AS p"
        ),
        format!(
            "INSERT INTO replication (month, kind, k, ins, delta) VALUES (202612, 1, 1, {D}, 1000), (202612, 1, 4, {D}, 3000)"
        ),
        "INSERT INTO delay_first (month, kind, b, late, ins, n) VALUES (202612, 1, 3, 'no', 20788, 3200)".to_owned(),
    ] {
        ch(&db, &sql).await;
    }
    let addr = open(&db).await;
    for (target, answer) in [
        (
            "/stats/events",
            "events seen in December 2026 so far (low coverage)",
        ),
        (
            "/stats/events?period=month",
            "events seen in December 2026 so far",
        ),
        (
            "/stats/authors",
            "700 keys that signed an event in December 2026 so far",
        ),
        (
            "/stats/authors?period=week",
            "700 keys that signed an event in December 2026 so far",
        ),
        (
            "/stats/deletions",
            "deletion requests in December 2026 so far",
        ),
        (
            "/stats/replication",
            "of the notes of December 2026 were seen on one relay only so far",
        ),
        (
            "/stats/delay",
            "half of the notes of December 2026 so far that came live had arrived here",
        ),
        (
            "/stats/delay?month=2026-12",
            "half of the notes of December 2026 so far that came live had arrived here",
        ),
        (
            "/stats/author-volume?month=2026-11",
            "None has a date from 1 November 2026 to 30 November 2026.",
        ),
        (
            "/stats/delay?kinds=7",
            "No live arrival of the events of kind 7 reaction",
        ),
    ] {
        let text = words(&page(addr, target).await);
        assert!(text.contains(answer), "{target}: {text}");
    }
    let delay = page(addr, "/stats/delay").await;
    assert!(!rows(&delay, "nums-delay").is_empty());

    // the catalogue has the number of a whole month, and promises none for the next day
    let index = page(addr, "/stats").await;
    let asks = |name: &str| QUESTIONS.iter().find(|of| of.name == name).unwrap().asks;
    let shown = rows(&index, "questions");
    let now = |name: &str| {
        let row = shown.iter().find(|row| row[0] == asks(name));
        row.unwrap_or_else(|| panic!("{name}: {shown:?}"))[1].clone()
    };
    for name in ["events", "authors", "author_volume"] {
        assert_eq!(now(name), "not counted yet", "{name}");
    }
    let once = "not counted yet: a month is counted after its end";
    assert_eq!(words(within(&index, "reasons")), once);

    // a table that has a month after its end has no document yet: one word and its hour, and no second one for the month
    for target in [
        "/stats/author-volume",
        "/stats/replication?count_by=content_groups",
    ] {
        let text = words(&page(addr, target).await);
        for part in [
            "not counted yet",
            "A month is counted after its end, at the earliest at ",
        ] {
            assert!(text.contains(part), "{target}: {part}: {text}");
        }
        assert_eq!(
            text.matches("are not counted yet.").count(),
            1,
            "{target}: {text}"
        );
        let is_empty = ["none seen", "No notes", "None has a date"];
        assert!(
            is_empty.iter().all(|words| !text.contains(words)),
            "{target}: {text}"
        );
    }
}

// Property: a month has a delay when an event came live on its first day; else its notes came late, whatever their number,
// and the page says from when live ran in the place of the number, in the answer, in the list of the months and on the page
// of the kind; with no live arrival at all it says that. Source of truth: the rows written here,
// docs/spec/statistics.md#summary-views.
#[tokio::test]
async fn a_month_that_live_did_not_hear_has_no_delay() {
    let db = world_with(&[]).await;
    for table in ["kind_day", "delay_first"] {
        ch(&db, &format!("TRUNCATE TABLE {table}")).await;
    }
    let notes = "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
                 VALUES ('2026-11-03', 1, 20788, 8600, 100, 0), ('2026-11-03', 7, 20788, 40, 100, 0)";
    ch(&db, notes).await;
    let first = json!({"from_s": 4, "to_s": 8});
    // the kind and the insert day of a live arrival, in the order of the days
    let cases = [
        (vec![(1, "2026-11-20")], json!("2026-11-20"), Value::Null),
        // a day is of every kind
        (
            vec![(7, "2026-11-01"), (1, "2026-11-20")],
            json!("2026-11-01"),
            first,
        ),
        (vec![], Value::Null, Value::Null),
    ];
    for (arrivals, live_from, half) in cases {
        ch(&db, "TRUNCATE TABLE delay_first").await;
        for (kind, day) in &arrivals {
            let row = format!("(202611, {kind}, 3, 'no', toUInt16(toDate('{day}')), 30)");
            ch(
                &db,
                &format!("INSERT INTO delay_first (month, kind, b, late, ins, n) VALUES {row}"),
            )
            .await;
        }
        let addr = open(&db).await;
        let delay = page(addr, "/stats/delay").await;
        let item = document(addr, &delay, 0).await["items"][0].clone();
        assert_eq!((&item["kind"], &item["live_from"]), (&json!(1), &live_from));
        assert_eq!(
            (&item["p50_s"], &item["p95_s"]),
            (&half, &half),
            "{live_from}"
        );
        let is_live = arrivals.iter().any(|(kind, _)| *kind == 1);
        assert_eq!(item["events_live"], if is_live { 30 } else { 0 });
        let text = words(&delay);
        let of_kind = words(&page(addr, "/kinds/1").await);
        let (answer, cell) = match (is_live, half.is_null()) {
            (true, false) => (
                "half of the notes of November 2026 that came live",
                "under 8 s",
            ),
            (true, true) => (
                "No delay of the notes of November 2026",
                "live from 20 November 2026",
            ),
            (false, _) => ("No live arrival of the notes", "no live arrival"),
        };
        assert!(text.contains(answer), "{live_from}: {text}");
        assert_eq!(
            text.contains(" after its date, half of"),
            !half.is_null(),
            "{text}"
        );
        assert_eq!(rows(&delay, "months")[0][3..], [cell, cell]);
        // a month with no arrival has no number whose coverage could be low
        let coverage = if is_live { " (low coverage)" } else { "" };
        let tile = format!("First live arrival, November 2026{coverage}{cell}");
        assert!(of_kind.contains(&tile), "{tile}: {of_kind}");
    }

    // an installation of this month has its notes of November from history, those of its own month from live, and one that
    // is dated in the month to come
    let live = "INSERT INTO delay_first (month, kind, b, late, ins, n) \
                VALUES (202612, 1, 3, 'no', 20795, 30), (202701, 1, -1, 'no', 20795, 1)";
    let notes = "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
                 VALUES ('2026-12-08', 1, 20795, 40, 100, 0), ('2027-01-05', 1, 20795, 1, 100, 0)";
    for sql in [live, notes] {
        ch(&db, sql).await;
    }
    let delay = page(open(&db).await, "/stats/delay?until=2027-01").await;
    let last = rows(&delay, "months").pop().unwrap();
    assert_eq!(last[2..], ["1", "not known", "not known"], "{last:?}");
    let text = words(&delay);
    for part in [
        "No delay of the notes of December 2026",
        "the next one came on 8 December 2026",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(!text.contains("No live arrival of the notes"), "{text}");
}

// Property (`web::a_month_that_waits_is_no_failure`): while the last closed month waits for its count and an older one was
// counted again on a later day, a kind with no number gets the sentence of the counted months and of the one that waits,
// never "not read this time" and never "none" for that month. Source of truth: the rows written here,
// docs/spec/web.md#state-of-a-period.
#[tokio::test]
async fn a_month_that_waits_is_no_failure() {
    let db = world_with(&[]).await;
    for table in ["author_volume_month", "replication", "replication_month"] {
        ch(&db, &format!("TRUNCATE TABLE {table}")).await;
    }
    for sql in [
        format!(
            "INSERT INTO author_volume_month (month, scope, kind, label, b, authors, events, in_no_other, top, as_of) \
             VALUES ('2026-10-01', 'kind', 1, '', 0, 4, 10, 2, [4, 3, 2, 1], {D})"
        ),
        format!(
            "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) VALUES ('2026-11-03', 1, {D}, 50, 100, 0)"
        ),
        format!(
            "INSERT INTO replication_month (month, kind, count_by, k, n, as_of) \
             VALUES (202610, 1, 'content_groups', 1, 7, {D}), (202610, 1, 'held_at_last_audit', 1, 7, {D})"
        ),
        format!(
            "INSERT INTO replication (month, kind, k, ins, delta) VALUES (202610, 1, 1, {D}, 7), (202611, 1, 1, {D}, 9)"
        ),
    ] {
        ch(&db, &sql).await;
    }
    let addr = open(&db).await;
    for target in [
        "/stats/author-volume?kinds=9",
        "/stats/replication?count_by=content_groups&kinds=9",
        "/stats/replication?count_by=held_at_last_audit&kinds=9",
    ] {
        let page = page(addr, target).await;
        let text = words(&page);
        for part in [
            "to 31 October 2026.",
            "November 2026 is counted after its end.",
        ] {
            assert!(text.contains(part), "{target}: {part}: {text}");
        }
        assert!(!text.contains("read this time"), "{target}: {text}");
        let rows = rows(&page, "nums-over-time");
        // the two months that wait are one row
        let last = &rows.last().unwrap()[..2];
        assert_eq!(last, ["2026-11 to 2026-12", "not counted yet"], "{target}");
    }
}

// Property (`web::held_at_the_last_audit_is_said`): the count of the relays that still held each event is one of the links,
// and its page says what it counts and never "seen at any time": a relay that removed the event is out, and the events that
// every relay removed have a column, so the shares end at 100 %. Source of truth: the rows written here,
// docs/spec/statistics.md#replication-month.
#[tokio::test]
async fn held_at_the_last_audit_is_said() {
    let db = a_year().await;
    let rows_of = "(202611, 1, 'held_at_last_audit', 0, 30, 20796), (202611, 1, 'held_at_last_audit', 1, 50, 20796), \
                   (202611, 1, 'held_at_last_audit', 2, 20, 20796)";
    let insert = "INSERT INTO replication_month (month, kind, count_by, k, n, as_of) VALUES";
    ch(&db, &format!("{insert} {rows_of}")).await;
    let addr = open(&db).await;
    let target = "/stats/replication?count_by=held_at_last_audit";
    let seen = page(addr, "/stats/replication").await;
    assert!(links(&seen).contains(&target));

    let held = page(addr, target).await;
    let text = words(&held);
    let answer =
        "50.0 % of the notes of November 2026 were held by one relay only at its last audit";
    assert!(text.contains(answer), "{text}");
    assert!(
        text.contains("less those where an audit found it gone"),
        "{text}"
    );
    assert!(!text.contains("removed it later still counts"), "{text}");
    let histogram = rows(&held, "nums-relays");
    let of = |k: usize| {
        histogram
            .iter()
            .map(|row| row[k].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        (of(0), of(1)),
        (
            vec!["0".into(), "1".into(), "2".into()],
            vec!["30".into(), "50".into(), "20".into()]
        )
    );
    assert_eq!(histogram.last().unwrap()[3], "100.0 %");
}

// Property (`web::a_period_says_its_state`): only a counted 0 reads as "none seen": a kind that the question leaves out, one
// that is not collected and a month that is counted after its end each say so on the chart, in the table and in the place
// of the answer; and a running month is a ring beside a line, with "so far". Source of truth: docs/spec/web.md
// #state-of-a-period.
#[tokio::test]
async fn a_period_says_its_state() {
    let db = a_year().await;
    let store = db.store_as(&db.reader().await).await;
    let policy =
        KindPolicy::new(&[(Selector::Kind(Kind(20_001)), Level::Skip)], Level::Full).unwrap();
    let core = query_storing(&db, store, policy).await;
    let pages = web::with_api(web::pages());
    let addr = start(private(&db, core).await, http::api(), pages).await;
    let left = "not counted for this kind";
    let cells = |target: &'static str| async move {
        let page = page(addr, target).await;
        let rows = rows(&page, "nums-over-time");
        (rows, words(&page))
    };

    for (target, why) in [
        ("/stats/replication?kinds=4", "Kind 4 is not counted here"),
        (
            "/stats/author-volume?kinds=1059",
            "Kind 1059 is not counted here",
        ),
    ] {
        let (rows, text) = cells(target).await;
        assert!(rows.iter().all(|row| row[1] == left), "{target}: {rows:?}");
        assert!(
            text.contains(why) && !text.contains("seen on one relay only"),
            "{target}: {text}"
        );
    }
    for target in [
        "/stats/events?period=month&kinds=1,20001",
        "/stats/replication?kinds=1,20001",
        "/stats/author-volume?kinds=1,20001",
    ] {
        let (rows, text) = cells(target).await;
        // once above the table where every month has the words, else in each month that ended
        let is_said_once = text.contains("kind 20001: not collected");
        let skipped = |row: &Vec<String>| row.iter().any(|cell| cell == "not collected");
        let ended = rows.iter().filter(|row| row[0] != "2026-12");
        assert!(
            ended.clone().count() > 0 && (is_said_once || ended.clone().all(skipped)),
            "{target}: {rows:?}"
        );
        assert!(
            !rows.iter().flatten().any(|cell| cell.ends_with(" seen")),
            "{target}: {rows:?}"
        );
    }
    let (rows, _) = cells("/stats/author-volume").await;
    assert_eq!(rows.last().unwrap()[..], ["2026-12", "not counted yet"]);
    // a kind that is collected and has nothing
    let (rows, text) = cells("/stats/events?period=month&kinds=9").await;
    assert!(rows.iter().all(|row| row[1] == "no event seen"), "{rows:?}");
    assert!(
        text.contains("No events of kind 9 seenNone has a date from"),
        "{text}"
    );

    let keys = page(addr, "/stats/authors?period=month").await;
    let chart = within(&keys, "over-time");
    let rings = chart
        .iter()
        .filter(|tag| tag.name == "circle" && tag.is("band-out"));
    // in the wide form and in the narrow one
    assert_eq!(rings.count(), 2);
    let text = words(chart);
    assert!(
        text.contains("43,000 keys so far") || text.contains("43,000 so far"),
        "{text}"
    );
    // the key names both lines whole
    assert!(text.contains("on two days or more"), "{text}");

    // a page of one month alone is no month cut in two
    for target in [
        "/stats/replication?kinds=1,7&limit=2",
        "/stats/deletions?limit=1",
    ] {
        let page = page(addr, target).await;
        let rows = self::rows(&page, "nums-over-time");
        assert_eq!(rows.len(), 1, "{target}: {rows:?}");
        assert!(
            rows[0]
                .iter()
                .any(|cell| cell.contains("low") || cell.parse::<f64>().is_ok()),
            "{target}: {rows:?}"
        );
    }
}

// Property (`web::the_answer_goes_past_the_page`): where the document of a chart ends before the last closed month, and that
// month has no number, the answer is still that of the last month that has one, and no sentence says that nothing has a
// date; and a month that the log of the headlines will never have is not promised for the next day. Source of truth: the
// rows written here, docs/spec/web.md#stats-page, part 2.
#[tokio::test]
async fn the_answer_goes_past_the_page() {
    let db = a_year().await;
    for sql in [
        // an archive of 2024-01-01 to 2025-05-14, more days than a chart has
        "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
         SELECT toDate('2024-01-01') + number, 9, 20796, 1000, 100, 0 FROM numbers(500) \
         SETTINGS max_partitions_per_insert_block = 0",
        "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
         SELECT toDate('2025-09-01'), 8, 20796, 70, 100, 0",
        "INSERT INTO replication (month, kind, k, ins, delta) VALUES (202508, 6, 1, 20796, 5), (202509, 6, 1, 20796, 5)",
        "INSERT INTO delay_first (month, kind, b, late, ins, n) VALUES (202509, 8, 3, 'no', 20332, 60)",
        "INSERT INTO author_volume_month (month, scope, kind, label, b, authors, events, in_no_other, top, as_of) \
         VALUES ('2025-08-01', 'kind', 6, '', 0, 11, 40, 1, [9], 20796), \
                ('2025-09-01', 'kind', 6, '', 0, 12, 40, 1, [9], 20796)",
    ] {
        ch(&db, sql).await;
    }
    let addr = open(&db).await;
    for (target, answer) in [
        (
            "/stats/events?kinds=9&since=2024-01",
            "events of kind 9 seen in May 2025",
        ),
        (
            "/stats/replication?kinds=6,7&since=2025-01&limit=1",
            "of the events of kind 6 repost of September 2025",
        ),
        (
            "/stats/author-volume?kinds=6,7&since=2025-01&limit=1",
            "of the events of kind 6 repost of September 2025",
        ),
        (
            "/stats/delay?kinds=8,9&since=2024-01&limit=1",
            "of September 2025 that came live",
        ),
    ] {
        let page = page(addr, target).await;
        let doc = document(addr, &page, 0).await;
        assert!(doc["next"].is_string(), "{target}");
        let text = words(&page);
        assert!(
            text.contains(answer) && !text.contains("None has a date"),
            "{target}: {text}"
        );
    }
    let text = words(&page(addr, "/stats/summary?month=2024-01").await);
    assert!(
        text.contains("No headline number of this time") && !text.contains("not counted yet"),
        "{text}"
    );
}
