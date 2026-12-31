//! The list of the questions, `bigbrotr.stats/1` (docs/spec/api.md#res-stats-index).

use std::collections::BTreeSet;

use super::*;
use crate::common::anonymous;

/// The statement of the job that writes the rows of a day, so that the log holds what the views of the questions say.
const LOG: &str = include_str!("../../../jobs/sql/headline.sql");

/// The job of the log on the closed insert day `day`, for every headline.
async fn log(db: &TempDb, day: u16) {
    let target = Target::of(db.store().clickhouse()).await.unwrap();
    let names = Headline::ALL.map(Headline::as_str).join("', '");
    let sql = LOG
        .replace("{d:UInt16}", &day.to_string())
        .replace("{kept_from:UInt16}", "0")
        .replace("{names:Array(String)}", &format!("['{names}']"));
    run(db, &target.statement(&sql)).await;
}

// Property: each number that the job writes down is in the list of the headlines, and no other: the answers have
// no number for a row whose name the list does not have. Source of truth: the statement of the job.
#[test]
fn headlines_of_the_job() {
    let written = LOG
        .split("SELECT '")
        .filter_map(|part| part.split_once("' AS name"));
    let written: BTreeSet<&str> = written.map(|(name, _)| name).collect();
    assert_eq!(written, BTreeSet::from(Headline::ALL.map(Headline::as_str)));
}

// Property: a reader can ask each view that a question names: it is there, and stands with its parameters when it takes
// some. Source of truth: `bb.help` of the schema.
#[tokio::test]
async fn views_are_there() {
    let db = database().await;
    db.make_views().await;
    let target = Target::of(db.store().clickhouse()).await.unwrap();
    let help = target.statement("SELECT view, ifNull(parameters, '') FROM bb.help");
    let help: Vec<(String, String)> = db.clickhouse().query(&help).fetch_all().await.unwrap();
    let help: BTreeSet<String> = help
        .into_iter()
        .map(|(view, parameters)| {
            let names: Vec<&str> = parameters
                .split(", ")
                .filter_map(|p| p.split_once(' ').map(|(name, _)| name))
                .collect();
            match names.as_slice() {
                [] => view,
                names => format!("{view}({})", names.join(", ")),
            }
        })
        .map(|view| target.written(&view))
        .collect();
    for item in index(&query(&db).await).await["items"].as_array().unwrap() {
        for view in item["views"].as_array().unwrap() {
            assert!(help.contains(view.as_str().unwrap()), "{view}: {help:?}");
        }
    }
}

async fn index(q: &Query) -> Value {
    doc_of(stats::index(q, ANSWER).await)
}

fn of<'d>(index: &'d Value, question: &str) -> &'d Value {
    let mut items = index["items"].as_array().unwrap().iter();
    let found = items.find(|i| i["question"] == question);
    found.unwrap_or_else(|| panic!("{question}: {index}"))
}

/// The questions that a request can ask with no parameter.
const ALONE: [&str; 17] = [
    "events",
    "replication",
    "authors",
    "author-volume",
    "cited",
    "delay",
    "deletions",
    "overlap",
    "arrival-spread",
    "spot-checks",
    "deletion-compliance",
    "no-holder-left",
    "selective-absence",
    "relay-reach",
    "relay-census",
    "one-group",
    "zaps",
];

/// Each question of `index` against its own document: the sentence, whether it has a list of items, the word that says
/// why not, and the last insert day. Gives `missing` of the index without the numbers of now.
async fn as_the_documents(db: &TempDb, q: &Query, index: &Value) -> Value {
    let mut missing = index["missing"].as_object().unwrap().clone();
    missing.retain(|field, _| !field.ends_with(".now"));
    for question in ALONE {
        let item = of(index, question);
        assert_eq!(item["links"]["self"], format!("/v1/stats/{question}"));
        let (has_items, word, complete_to) = match ask(db, q, question, WHOLE).await {
            Ok(doc) => {
                assert_eq!(item["meaning"], doc["meaning"], "{question}");
                let word = doc["missing"].get("items").cloned();
                (doc["items"].is_array(), word, doc["complete_to"].clone())
            }
            Err(e) => {
                let kind = e.problem().kind;
                assert_eq!(kind, "/docs/problems#statistics-unavailable", "{question}");
                (false, Some(json!("not_yet")), Value::Null)
            }
        };
        assert_eq!(item["available"], has_items, "{question}");
        assert_eq!(missing.get(question).cloned(), word, "{question}");
        assert_eq!(item["complete_to"], complete_to, "{question}");
    }
    Value::Object(missing)
}

// Property: `now` of a question with a headline is the newest row of the log for it, and the one item that `links.now`
// asks for holds the same number in `field`; `change`, `series` and the coverage are those of the periods of the log. The
// log is read once for all questions. A question with no headline has no number and no word for it. Source of truth: the
// log itself, written by the statement of the job; the documents of the questions; the changes by hand.
#[tokio::test]
async fn now_is_the_newest_item() {
    let db = world().await;
    db.make_views().await;
    log(&db, D).await;
    // what the day before showed, of the same month and of the one before
    insert(
        &db,
        "headline_log",
        "insert_day, name, start, value, relays_covered, relays_collected, low_coverage, at",
        &[
            "20795, 'events_month', '2026-11-01', 900, 2, 3, 0, now64(3)",
            "20795, 'events_month', '2026-08-01', 4, 2, 3, 0, now64(3)",
            "20795, 'authors_month', '2026-11-01', 901, 2, 3, 0, now64(3)",
        ],
    )
    .await;
    let q = query(&db).await;
    let index = index(&q).await;
    let of_log = "SELECT query FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
                  AND query_kind = 'Select' AND query LIKE '%.headline_log %' AND query NOT LIKE '%system.query_log%'";
    let reads: Vec<String> = db.query_log(of_log, 1).await;
    assert_eq!(reads.len(), 1, "{reads:?}");

    let mut with_number = 0;
    for item in index["items"].as_array().unwrap() {
        let headline = match item["question"].as_str().unwrap() {
            "events" => "events_month",
            "authors" => "authors_month",
            "author-volume" => "authors_note_month",
            "replication" => "one_relay_share",
            _ => {
                assert_eq!(
                    (&item["now"], &item["links"]["now"]),
                    (&Value::Null, &Value::Null)
                );
                continue;
            }
        };
        let newest = format!(
            "SELECT toString(start), value, toString(insert_day) FROM headline_log FINAL \
             WHERE name = '{headline}' ORDER BY start DESC, insert_day DESC LIMIT 1"
        );
        let newest = db.clickhouse().query(&newest);
        let (start, value, day): (String, f64, String) = newest.fetch_one().await.unwrap();
        let now = &item["now"];
        assert_eq!(
            (&now["start"], now["value"].as_f64(), &now["as_of"]),
            (&json!(start), Some(value), &json!(day)),
            "{headline}"
        );
        assert_eq!((start.as_str(), day.as_str()), ("2026-11-01", "2026-12-09"));

        let link = item["links"]["now"].as_str().unwrap();
        let (route, params) = link.split_once('?').unwrap();
        let flags = params
            .split('&')
            .map(|p| format!("--{}", p.replace('=', " ")));
        let flags: Vec<String> = flags.collect();
        let command = format!(
            "{} {}",
            route.strip_prefix("/v1/stats/").unwrap(),
            flags.join(" ")
        );
        let answer = whole(&db, &q, &command).await;
        let items = answer["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{command}");
        let field = now["field"].as_str().unwrap();
        assert_eq!(items[0][field].as_f64(), Some(value), "{command}");
        with_number += 1;
    }
    assert_eq!(with_number, 4);
    assert_eq!(index["missing"], json!({}));

    // 29 events in 2026-11 and 2 in 2026-10; no row of 2026-09, and one of 2026-08; 2 of 3 relays covered 2026-11
    let events = &of(&index, "events")["now"];
    assert_eq!(events["value"], json!(29));
    assert_eq!(events["change"].as_f64(), Some(13.5));
    assert_eq!(events["series"], json!([4, null, 2, 29]));
    assert_eq!(
        (&events["unit"], &events["field"]),
        (&json!("events"), &json!("events"))
    );
    assert_eq!(events["coverage_changed"], true);
}

// Property: a question is `available` when its document, asked with no parameter, has a list of items, and else `missing`
// has the word of that document: also on an installation that runs only the census, with provenance off, with a kind at
// `skip` or at `meta`, and before the first closed day. The number of an answered question that the log does not have is
// null and `missing` names it, never 0. Source of truth: the documents of the questions; docs/spec/api.md#conventions,
// "Missing words".
#[tokio::test]
async fn available_as_the_documents() {
    let db = world().await;
    let q = query(&db).await;
    let first = index(&q).await;
    assert_eq!(as_the_documents(&db, &q, &first).await, json!({}));
    let not = "not_yet";
    assert_eq!(
        first["missing"],
        json!({"events.now": not, "replication.now": not, "authors.now": not, "author-volume.now": not})
    );
    for item in first["items"].as_array().unwrap() {
        assert_eq!(
            (&item["available"], &item["now"]),
            (&json!(true), &Value::Null)
        );
    }

    // the tables of one headline are done and those of the others are not: its row says nothing of them
    insert(
        &db,
        "headline_log",
        "insert_day, name, start, value, relays_covered, relays_collected, low_coverage, at",
        &["20796, 'events_total', '1970-01-01', 31, 0, 0, 0, now64(3)"],
    )
    .await;
    turns(&db, &[Headline::EventsTotal]).await;
    assert_eq!(index(&q).await["missing"], first["missing"]);
    // the job has shown a day whose last two months hold no event, as after an import of old ones: a number that no day
    // is sure to bring has no word that promises it
    turns(&db, &Headline::ALL).await;
    let old = index(&q).await;
    assert_eq!(old["missing"], json!({}));
    assert_eq!(of(&old, "events")["now"], Value::Null);
    run(&db, "TRUNCATE TABLE headline_log").await;
    turns(&db, &[]).await;

    // no kind 1: its share and its authors come never, the others only not yet
    let at = |level: Level, kinds: &[u16]| {
        let kinds: Vec<_> = kinds
            .iter()
            .map(|k| (Selector::Kind(Kind(*k)), level))
            .collect();
        KindPolicy::new(&kinds, Level::Full).unwrap()
    };
    let skips = |kinds: &[u16]| at(Level::Skip, kinds);
    let without_notes = index(&query_storing(&db, skips(&[1])).await).await;
    let never = "not_collected";
    assert_eq!(
        without_notes["missing"],
        json!({"events.now": not, "replication.now": never, "authors.now": not, "author-volume.now": never})
    );

    // a reference is in the tags of its event, which `meta` does not keep: `cited` has the levels of its insert day, and
    // `zaps` those of now, for each of its months says what it lacks
    let references = Reference::Any.kinds();
    for (level, word) in [(Level::Meta, "not_measured"), (Level::Skip, never)] {
        let q = query_storing(&db, at(level, references)).await;
        let of: Vec<_> = references.iter().map(|kind| (*kind, level)).collect();
        for (levels, missing) in [
            (&[][..], json!({"zaps": word})),
            (&of, json!({"cited": word, "zaps": word})),
        ] {
            levels_from_the_start(&db, levels).await;
            let index = index(&q).await;
            assert_eq!(as_the_documents(&db, &q, &index).await, missing);
        }
    }
    levels_from_the_start(&db, &[]).await;

    // one table behind: the day of the question is that of its document
    done(&db, "deletion_log", D - 1, "ok").await;
    done(&db, "overlap", 0, "rebuilding").await;
    let behind = index(&q).await;
    assert_eq!(
        as_the_documents(&db, &q, &behind).await,
        json!({"overlap": not})
    );
    assert_eq!(of(&behind, "deletions")["complete_to"], "2026-12-08");
    assert_eq!(of(&behind, "overlap")["complete_to"], Value::Null);

    // closed days with no event at all
    close(&db, &DAILY, D).await;
    close(&db, &MONTHLY, D).await;
    for table in [
        "kind_day",
        "cited_day",
        "seen_day",
        "relay_day",
        "relay_span",
        "replication",
        "active_authors",
        "author_volume_month",
        "overlap",
        "arrival_spread",
        "id_checks",
        "deletion_compliance",
        "no_holder_left",
        "selective_absence",
        "relay_reach",
        "relay_census_day",
        "holder_month",
        "zap_month",
        "zap_signer_month",
    ] {
        run(&db, &format!("TRUNCATE TABLE {table}")).await;
    }
    let empty = index(&q).await;
    assert_eq!(as_the_documents(&db, &q, &empty).await, json!({}));

    let no_deletions = query_storing(&db, skips(&[5, 62])).await;
    let empty = index(&no_deletions).await;
    let missing = as_the_documents(&db, &no_deletions, &empty).await;
    let requests = json!({"deletions": never, "deletion-compliance": never});
    assert_eq!(missing, requests);
    let census = Collect {
        runs: false,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: Relays::Discovered,
    };
    let census = query_of(&db, census).await;
    let empty = index(&census).await;
    let missing = as_the_documents(&db, &census, &empty).await;
    // every question but the two that the census measures
    assert_eq!(missing.as_object().unwrap().len(), 16, "{missing}");
    let measured = ["relay-reach", "relay-census"];
    let words = ["relay", "relay-reach", "relay-census"].map(|q| &missing[q]);
    assert_eq!(words, [&json!(never), &Value::Null, &Value::Null]);
    // the word of a question says it for its number too
    assert_eq!(empty["missing"], missing);

    // events of a month that has not ended: the first rebuild gives the tables of the months their day with no month
    insert(
        &db,
        "kind_day",
        "day, kind, ins, n",
        &["20790, 1, 20796, 1"],
    )
    .await;
    let pair = ["202612, 1, 1, 20796, 1"];
    insert(&db, "replication", "month, kind, k, ins, delta", &pair).await;
    let of_months = [
        "overlap",
        "author-volume",
        "deletion-compliance",
        "no-holder-left",
        "selective-absence",
        "one-group",
    ];
    let waits: Value = of_months
        .map(|question| (question, not))
        .into_iter()
        .collect();
    close(&db, &MONTHLY, D).await;
    let first_days = index(&q).await;
    assert_eq!(as_the_documents(&db, &q, &first_days).await, waits);
    // where collect does not run, an import has brought them
    let imports = index(&census).await;
    let missing = as_the_documents(&db, &census, &imports).await;
    for question in of_months {
        assert_eq!(missing[question], not, "{question}: {missing}");
    }
    for table in ["kind_day", "replication"] {
        run(&db, &format!("TRUNCATE TABLE {table}")).await;
    }

    run(&db, "TRUNCATE TABLE derived_state").await;
    let before = index(&q).await;
    let missing = as_the_documents(&db, &q, &before).await;
    assert_eq!(missing.as_object().unwrap().len(), 18, "{missing}");
    assert_eq!(before["missing"], missing);
    assert!(!before.to_string().contains("1970"), "{before}");

    // an installation that is to store nothing waits for no job: its days are closed, and it has no number
    run(&db, "TRUNCATE TABLE headline_log").await;
    let nothing = self::index(&census).await;
    let missing = as_the_documents(&db, &census, &nothing).await;
    assert_eq!(nothing["missing"], missing);
    // its census runs, and waits for its first ended day
    let mut words = missing.as_object().unwrap().clone();
    for question in measured {
        assert_eq!(words.remove(question), Some(json!("not_yet")), "{question}");
    }
    assert_eq!(words.len(), 16, "{missing}");
    assert!(words.values().all(|word| word == never), "{missing}");
    // that day is an answer of both, and says nothing of the events
    close(&db, &["relay_reach", "relay_census_day"], D).await;
    let ended = self::index(&census).await;
    let missing = as_the_documents(&db, &census, &ended).await;
    assert_eq!(missing, Value::Object(words));
    let summary = stats::summary(&census, &SummaryAsk::default(), WHOLE, ANSWER).await;
    let summary = doc_of(summary);
    assert_eq!(
        (&summary["items"], &summary["changes"]),
        (&json!([]), &json!([]))
    );
}

// Property: with provenance off, a question over sightings that has no recorded month left is not available and says
// `not_recorded`, as its document; the questions that count events are not touched. Source of truth: the documents.
#[tokio::test]
async fn available_without_provenance() {
    let db = world().await;
    db.make_views().await;
    log(&db, D).await;
    provenance_off(&db).await;
    let q = query(&db).await;
    let index = index(&q).await;
    // the months of before the switch have their numbers
    assert_eq!(as_the_documents(&db, &q, &index).await, json!({}));
    run(&db, "TRUNCATE TABLE replication").await;
    run(&db, "TRUNCATE TABLE headline_log").await;
    let index = self::index(&q).await;
    let off = "not_recorded";
    assert_eq!(
        as_the_documents(&db, &q, &index).await,
        json!({"replication": off})
    );
    let not = "not_yet";
    assert_eq!(
        index["missing"],
        json!({"events.now": not, "replication": off, "authors.now": not, "author-volume.now": not})
    );
}

// Property: a caller without a token, whose user takes no setting and has the row limit of its profile, gets each
// document of the statistics as the operator does. Source of truth: the documents of the operator.
#[tokio::test]
async fn same_without_a_token() {
    let db = world().await;
    db.make_views().await;
    log(&db, D).await;
    let (operator, visitor) = (query(&db).await, anonymous(&db).await);
    assert_eq!(index(&visitor).await, index(&operator).await);
    let ask_all = SummaryAsk::default();
    let summary = async |q: &Query| doc_of(stats::summary(q, &ask_all, WHOLE, ANSWER).await);
    assert_eq!(summary(&visitor).await, summary(&operator).await);
    for command in COMMANDS {
        let (shown, all) = (
            whole(&db, &visitor, command).await,
            whole(&db, &operator, command).await,
        );
        assert_eq!(shown, all, "{command}");
    }
}

/// One start of collect before every day, with the kinds `of` at their levels and each other one at `full`.
async fn levels_from_the_start(db: &TempDb, of: &[(u16, Level)]) {
    let of = of
        .iter()
        .map(|(kind, level)| format!(",\"{kind}\":\"{}\"", level.as_str()));
    let of: String = of.collect();
    run(db, "TRUNCATE TABLE config_log").await;
    let row = format!("1, 'all', '{{\"default\":\"full\"{of}}}', 0");
    insert(db, "config_log", "at, provenance, levels, since", &[&row]).await;
}

// Property: a question over sightings whose every month has an event of a day without provenance has no answer, although
// its tables have rows; one with a month that was recorded has. Source of truth: the documents of the questions, and the
// insert days of `world` by hand.
#[tokio::test]
async fn available_with_no_month_recorded() {
    let db = world().await;
    db.make_views().await;
    log(&db, D).await;
    run(&db, "TRUNCATE TABLE config_log").await;
    insert(
        &db,
        "config_log",
        "at, provenance, levels, since",
        &["1, 'off', '{\"default\":\"full\"}', 0"],
    )
    .await;
    let q = query(&db).await;
    let index = index(&q).await;
    let off = "not_recorded";
    assert_eq!(
        as_the_documents(&db, &q, &index).await,
        json!({"replication": off, "delay": off, "overlap": off, "arrival-spread": off, "deletion-compliance": off,
               "no-holder-left": off, "selective-absence": off, "one-group": off})
    );
}

/// The starts of collect on these insert days, each with its provenance.
async fn starts(db: &TempDb, of: [(u16, &str); 2]) {
    run(db, "TRUNCATE TABLE config_log").await;
    let row = |(day, provenance): (u16, &str)| {
        let ms = u64::from(day) * DAY;
        format!("{ms}, '{provenance}', '{{\"default\":\"full\"}}', 0")
    };
    let rows = of.map(row);
    let rows = rows.each_ref().map(String::as_str);
    insert(db, "config_log", "at, provenance, levels, since", &rows).await;
}

// Property: days without provenance that no month of a document lacks are no reason for its empty list: in the first week of an
// installation that turned provenance off today, the arrival spread waits for its first day. Source of truth: its document, and
// the first day by hand.
#[tokio::test]
async fn waits_with_provenance_off_since_today() {
    let db = world().await;
    db.make_views().await;
    log(&db, D).await;
    starts(&db, [(D - 3, "all"), (D + 1, "off")]).await;
    run(&db, "TRUNCATE TABLE arrival_spread").await;
    let q = query(&db).await;
    let index = index(&q).await;
    let doc = whole(&db, &q, "arrival-spread").await;
    assert_eq!(index["missing"], json!({"arrival-spread": "not_yet"}));
    assert_eq!(doc["missing"], json!({"items": "not_yet"}));
    for document in [of(&index, "arrival-spread"), &doc] {
        assert_eq!(document["first_day"], "2026-12-14");
    }
}

// Property: a question whose last 12 months have events of days without provenance is not available, also when an older month
// was recorded: its document, asked with no parameter, has no list. Source of truth: the documents of the questions, and the
// insert days written here.
#[tokio::test]
async fn not_available_by_an_older_month() {
    let db = world().await;
    db.make_views().await;
    log(&db, D).await;
    starts(&db, [(FIRST - 30, "all"), (FIRST - 10, "off")]).await;
    let old = format!("202501, 1, 2, 6, {}, 9", FIRST - 20);
    insert(&db, "arrival_spread", "month, kind, kb, b, ins, n", &[&old]).await;
    let old = format!("202501, 1, 1, {}, 9", FIRST - 20);
    insert(&db, "replication", "month, kind, k, ins, delta", &[&old]).await;
    let q = query(&db).await;
    let index = index(&q).await;
    let off = "not_recorded";
    assert_eq!(
        as_the_documents(&db, &q, &index).await,
        json!({"replication": off, "delay": off, "overlap": off, "arrival-spread": off, "deletion-compliance": off,
               "no-holder-left": off, "selective-absence": off, "one-group": off})
    );
}
