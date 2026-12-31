//! The frame of a question (`bigbrotr_query::question`), asked for the first question of `core::questions` and for one that
//! a test makes: what a reader gets is one answer, whole, of one count, or says why it is not there.

// Not every helper below is a #[test], where clippy.toml allows it.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;

use bigbrotr_core::doc::Answer;
use bigbrotr_core::questions::{
    Asked, Cell, Line, Order, QUESTIONS, Question, Row, Rows, Takes, Word,
};
use bigbrotr_core::time::Date;
use bigbrotr_query::question::{ask, file, read, sql};
use bigbrotr_query::{Budget, Query, ReadError};
use bigbrotr_store::testkit::TempDb;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use common::{ANSWER, database, maintain_says, query, run};

/// The closed day 2026-12-09.
const D: u16 = 20_796;
const TABLE: &str = "arrival_spread";

/// Events by month, kind, least number of relays, the end of their time, the day before whose end they are counted.
type Rows5 = (&'static str, u16, u8, u32, u16, i64);
const EVENTS: [Rows5; 11] = [
    ("2026-10", 1, 2, 1, D - 3, 1),
    ("2026-11", 1, 2, 1, D - 3, 1),
    ("2026-11", 1, 2, 8, D - 3, 4),
    ("2026-11", 1, 2, 1_024, D - 1, 1),
    ("2026-11", 1, 2, 32, D - 1, 4),
    // One more on the last day moves the time of half of the ten before it.
    ("2026-11", 1, 2, 32, D, 1),
    // Twenty events: 95 % of them are the first nineteen.
    ("2026-11", 1, 3, 128, D - 3, 19),
    ("2026-11", 1, 3, 536_870_912, D, 1),
    ("2026-11", 7, 50, 1_073_741_824, D - 3, 2),
    ("2026-12", 1, 5, 2, D, 3),
    // Of a month in which nobody wrote down for some days which relay had an event.
    (LOST, 1, 2, 8, D - 3, 7),
];
const LOST: &str = "2026-09";

/// `rows` as one more statement of the count, which has every day to `day` then.
async fn counts(db: &TempDb, day: u16, rows: &[Rows5]) {
    let none = "SELECT toDate(0), toDate(0), 0, 0, 0, 0 WHERE false".to_owned();
    let rows = rows.iter().map(|(month, kind, relays, under, of, events)| {
        format!(
            "SELECT toDate({of} - 8), toDate('{month}-01'), {kind}, {relays}, {under}, {events}"
        )
    });
    let rows: Vec<String> = std::iter::once(none).chain(rows).collect();
    db.counted(TABLE, day, &rows.join(" UNION ALL ")).await;
}

/// A count of all ends: the statement `fill` alone counts now, by the relay map `map`.
async fn ends(db: &TempDb, fill: u32, map: u32) {
    run(
        db,
        &format!(
            "INSERT INTO counted SELECT * REPLACE ([toUInt64({fill})] AS fills, {map} AS map, at + 1 AS at) \
             FROM counted FINAL WHERE table = '{TABLE}' AND state = 'stands'"
        ),
    )
    .await;
}

/// collect listens since the end of the day `day`.
async fn listens_since(db: &TempDb, day: u16, provenance: &str) {
    run(
        db,
        &format!("INSERT INTO config_log (at, provenance, levels) VALUES (toDateTime64({day} * 86400, 3), '{provenance}', '{{\"default\":\"full\"}}')"),
    )
    .await;
}

/// A database with `EVENTS`, where none of what stands beside the numbers is the default: a relay map, a removed month, one
/// without provenance, and a count of all on its way.
async fn world() -> TempDb {
    let db = database().await;
    let off = D - 90;
    for (day, provenance) in [(D - 365, "all"), (off, "off"), (off + 3, "all")] {
        listens_since(&db, day, provenance).await;
    }
    for sql in [
        format!("INSERT INTO kind_day (day, kind, ins, n) VALUES (toDate({off}), 1, {off}, 1)"),
        format!("INSERT INTO seen_day (month, ins, events) VALUES ('{LOST}-01', {off}, 1)"),
        "INSERT INTO relay_canon VALUES (4, 1, 3, '2026-12-05 10:00:00', 'test')".to_owned(),
        "INSERT INTO prune_log (at, what, arg) VALUES (now64(3), 'months', '[202610]')".to_owned(),
    ] {
        run(&db, &sql).await;
    }
    counts(&db, D, &EVENTS).await;
    maintain_says(&db, &json!({})).await;
    let counting = json!([{ "table": TABLE, "done": 1, "months": 3 }]);
    let says = "UPDATE role_status SET fields = jsonb_build_object('counting', $1::text::jsonb)";
    let said = db.postgres().execute(says, &[&counting.to_string()]);
    said.await.unwrap();
    db
}

fn asked(question: &Question, given: &str) -> Result<Asked, ReadError> {
    let pairs = given.split('&').filter_map(|pair| pair.split_once('='));
    let given: Vec<_> = pairs
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    read(question, &given)
}

async fn answer(q: &Query, given: &str) -> Result<Answer, ReadError> {
    ask(q, QUESTIONS[0], &asked(QUESTIONS[0], given)?, ANSWER).await
}

fn rows(answer: &Answer) -> Vec<Value> {
    answer
        .rows
        .iter()
        .map(|row| serde_json::from_str(row.get()).unwrap())
        .collect()
}

// Only the engine can show how it reads: one filled database for every question to it, and nobody writes there.
#[tokio::test]
async fn a_counted_table_answers() {
    let db = world().await;
    let q = query(&db).await;
    tokio::join!(
        a_row_has_the_time_of_its_events(&q),
        a_walk_is_the_whole_answer(&q),
        an_answer_says_what_it_is_of(&q),
        a_file_and_the_sql_have_every_row(&db, &q),
        a_number_is_whole_and_nothing_is_null(&q),
    );
}

/// The source of truth is the sorted list of every single event: the nearest rank in it, on the last day and on one before.
async fn a_row_has_the_time_of_its_events(q: &Query) {
    for (given, day) in [("", D), ("as_of=2026-12-08", D - 1), ("kinds=7", D)] {
        let mut events: BTreeMap<(&str, u16, u8), Vec<u32>> = BTreeMap::new();
        for (month, kind, relays, under, of, n) in EVENTS {
            if of <= day && month != LOST && (given != "kinds=7" || kind == 7) {
                let times = events.entry((month, kind, relays)).or_default();
                times.extend((0..n).map(|_| under));
            }
        }
        let mut wanted: Vec<Value> = Vec::new();
        for ((month, kind, relays), mut times) in events {
            times.sort_unstable();
            let rank = |percent: usize| times[(times.len() * percent).div_ceil(100) - 1];
            let steps = times
                .chunk_by(|a, b| a == b)
                .map(|step| json!([step[0], step.len()]));
            wanted.push(json!({
                "month": month, "kind": kind, "relays_from": relays, "events": times.len(),
                "half_under_ms": rank(50), "most_under_ms": rank(95), "all_under_ms": rank(100),
                "steps": steps.collect::<Vec<_>>(),
            }));
        }
        let place = |row: &Value| {
            (
                row["month"].as_str().unwrap().to_owned(),
                row["events"].as_u64(),
            )
        };
        wanted.sort_by_key(|row| std::cmp::Reverse(place(row)));
        let answer = answer(q, given).await.unwrap();
        assert_eq!(rows(&answer), wanted, "{given}");
        assert_eq!(answer.as_of, Some(Date::from_days(day.into()).to_string()));
        assert_eq!(
            answer.counted_to,
            Some(Date::from_days((day - 8).into()).to_string())
        );
        assert_eq!((answer.why_none, answer.next), (None, None));
    }
}

async fn a_walk_is_the_whole_answer(q: &Query) {
    for order in ["newest", "events"] {
        let given = format!("sort={order}");
        let whole = answer(q, &given).await.unwrap();
        let (mut walked, mut cursor) = (Vec::new(), String::new());
        loop {
            let page = format!("{given}&limit=2{cursor}");
            let answer = answer(q, &page).await.unwrap();
            walked.extend(rows(&answer));
            assert_eq!((&answer.as_of, &answer.cite), (&whole.as_of, &whole.cite));
            let Some(next) = answer.next else { break };
            cursor = format!("&cursor={next}");
        }
        assert_eq!(walked, rows(&whole), "{order}");
    }
}

// Only the engine can mix two states of a table in one statement, so this one writes while it reads.
/// A count of all ends again and again while readers ask: each answer has the numbers of the count that it names.
#[tokio::test]
async fn the_numbers_are_of_the_count_that_they_name() {
    let db = database().await;
    listens_since(&db, D - 365, "all").await;
    let q = query(&db).await;
    for map in 1..=2 {
        run(
            &db,
            &format!("INSERT INTO relay_canon VALUES (1, 1, {map}, now64(3), 'test')"),
        )
        .await;
        counts(&db, D, &[("2026-11", 1, 2, 8, D, 10 * map)]).await;
    }
    ends(&db, 1, 1).await;
    let counts = async {
        for of in [2, 1].into_iter().cycle().take(60) {
            ends(&db, of, of).await;
        }
    };
    let reads = async {
        for _ in 0..40 {
            let answer = answer(&q, "").await.unwrap();
            let map = answer.relay_map.as_ref().unwrap().version;
            assert_eq!(rows(&answer)[0]["events"], json!(10 * map));
        }
    };
    tokio::join!(counts, reads);
}

/// What a reader has to know beside the numbers, and the line to cite, whose command gives them again.
async fn an_answer_says_what_it_is_of(q: &Query) {
    let first = answer(q, "kinds=1&as_of=2026-12-08").await.unwrap();
    let map = first.relay_map.as_ref().unwrap();
    assert_eq!((map.version, map.of.as_str()), (3, "2026-12-05"));
    assert_eq!(first.months_removed, ["2026-10"]);
    assert_eq!(first.months_not_recorded, [LOST]);
    assert_eq!(first.counting.as_ref().unwrap().months, 3);
    let cite = first.cite.clone().unwrap();
    let rule = first.rule.clone().unwrap();
    let (names, command) = cite.rsplit_once(" · ").unwrap();
    let wanted = format!(" · as of 2026-12-08 · relay map 3 · rule {rule}");
    assert!(names.ends_with(&wanted), "{cite}");

    let words: Vec<&str> = command.split(' ').collect();
    assert_eq!(words[..3], ["bigbrotr", "stats", "arrival-spread"]);
    let given = words[3..].chunks(2).map(|pair| {
        let mut parameters = QUESTIONS[0].parameters();
        let of = parameters.find(|of| pair[0] == format!("--{}", of.flag));
        format!("{}={}", of.unwrap().name, pair[1])
    });
    let given = given.collect::<Vec<_>>().join("&");
    let again = answer(q, &given).await.unwrap();
    assert_eq!((rows(&again), again.cite), (rows(&first), first.cite));
}

/// A file has every row, whatever a page has, and the SQL of an answer gives its rows. A file that does not fit in its budget
/// is refused before its first byte.
async fn a_file_and_the_sql_have_every_row(db: &TempDb, q: &Query) {
    let question = QUESTIONS[0];
    let whole = answer(q, "sort=events").await.unwrap();
    let request = asked(question, "sort=events&format=csv").unwrap();
    let mut file = file(q, question, &request, ANSWER).await.unwrap();
    assert_eq!(
        file.name,
        "bigbrotr-observatory-arrival-spread-2026-01-2026-12-as-of-2026-12-09.csv"
    );
    let mut lines = Vec::new();
    while let Some(line) = file.next().await.unwrap() {
        lines.push(line);
    }
    let names = "\"month\",\"kind\",\"relays_from\",\"events\",\"half_under_ms\",\"most_under_ms\",\"all_under_ms\",\"steps\"\r\n";
    assert_eq!(file.header, names);
    let of_row = |row: &Value| {
        let numbers = [
            "kind",
            "relays_from",
            "events",
            "half_under_ms",
            "most_under_ms",
            "all_under_ms",
        ];
        let numbers = numbers.map(|name| row[name].to_string()).join(",");
        format!(
            "\"{}\",{numbers},\"{}\"\r\n",
            row["month"].as_str().unwrap(),
            row["steps"]
        )
    };
    assert_eq!(lines, rows(&whole).iter().map(of_row).collect::<Vec<_>>());

    let text = sql(question, &asked(question, "sort=events").unwrap(), &whole).unwrap();
    let text = format!(
        "SELECT formatRowNoNewline('JSONEachRow', *) FROM ({text}) SETTINGS output_format_json_quote_64bit_integers = 0"
    );
    let text = text.replace("bb.", &format!("{}.bb_", db.name()));
    let by_hand: Vec<String> = db.clickhouse().query(&text).fetch_all().await.unwrap();
    let of_answer: Vec<&str> = whole.rows.iter().map(|row| row.get()).collect();
    assert_eq!(by_hand, of_answer);

    let small = Budget {
        max_rows_to_read: 1,
        ..ANSWER
    };
    let refused = bigbrotr_query::question::file(q, question, &request, small).await;
    assert!(matches!(
        refused.err(),
        Some(ReadError::QueryTooBroad { .. })
    ));
}

/// A row with what a reader of JSON can lose: a whole number over 2^53, and a mean of nothing.
#[derive(Serialize, Deserialize, JsonSchema)]
struct Edge {
    month: String,
    large: u64,
    mean: Option<f64>,
}

impl Row for Edge {
    const COLUMNS: &'static [(&'static str, fn(&Edge) -> Cell)] =
        &[("Large", |row| Cell::Events(row.large))];
    const BY_MONTH: &'static str = "";
    const PICTURE: [&'static str; 2] = ["", ""];

    fn said(&self) -> Vec<Word> {
        Vec::new()
    }

    fn by_month(&self) -> (String, Cell, Cell) {
        (self.month.clone(), Cell::Kind(0), Cell::Events(self.large))
    }

    fn line(&self) -> Line {
        Line {
            of: Cell::Kind(0),
            events: self.large,
            within_ms: [0; 3],
        }
    }
}

async fn a_number_is_whole_and_nothing_is_null(q: &Query) {
    let question = Question {
        name: "edge",
        asks: "",
        how: &[],
        count: QUESTIONS[0].count,
        takes: &[Takes::Months],
        example: "",
        select: "SELECT '2026-11' AS month, toUInt64(9007199254740993) AS large, avg(events) AS mean \
                 FROM bb.arrival_spread WHERE day > {to:Date}",
        orders: &[Order {
            word: "month",
            by: "month",
        }],
        rows: Rows::of::<Edge>(),
        then: &[],
    };
    let request = asked(&question, "").unwrap();
    let answer = ask(q, &question, &request, ANSWER).await.unwrap();
    let row = r#"{"month":"2026-11","large":9007199254740993,"mean":null}"#;
    assert_eq!(answer.rows[0].get(), row);
    let mut file = file(q, &question, &request, ANSWER).await.unwrap();
    assert_eq!(file.header, "\"month\",\"large\",\"mean\"\r\n");
    assert_eq!(
        file.next().await.unwrap().unwrap(),
        "\"2026-11\",9007199254740993,\r\n"
    );
}
