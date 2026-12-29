//! The headline numbers over time, `bigbrotr.stats.summary/1` (docs/spec/api.md#res-stats-summary). The rows of the log
//! are written by hand, each at the insert day that showed it.

use bigbrotr_query::RowCount;

use super::*;

// Property: an answer from memory costs its reader no row, also the one who looks at the state of the tables for it, and
// the first reader pays for the answer. Source of truth: docs/spec/api.md#kept, and the count that the quota of a reader
// takes.
#[tokio::test]
async fn an_answer_from_memory_costs_no_row() {
    let db = world().await;
    // each question looks at the state of the tables
    let q = query(&db).await.keeping(Duration::ZERO);
    let ask = SummaryAsk::default();
    let cost = async || {
        let count = RowCount::new(u64::MAX);
        let doc = count
            .over(stats::summary(&q, &ask, WHOLE, ANSWER))
            .await
            .unwrap();
        (count.rows(), doc.page.cost.rows.unwrap())
    };
    let (paid, told) = cost().await;
    assert!(paid > 0);
    assert_eq!(told, paid);
    assert_eq!(cost().await, (0, 0));
}

/// A row of the log: the insert day, the headline, the first day of its period, the value, and the relays that covered
/// the month of those collected.
type Shown<'a> = (&'a str, &'a str, &'a str, f64, (u32, u32));

async fn shown(db: &TempDb, rows: &[Shown<'_>]) {
    let rows = rows
        .iter()
        .map(|(day, name, start, value, (covered, collected))| {
            format!("'{day}', '{name}', '{start}', {value}, {covered}, {collected}, 0, now64(3)")
        });
    let rows: Vec<String> = rows.collect();
    insert(
        db,
        "headline_log",
        "insert_day, name, start, value, relays_covered, relays_collected, low_coverage, at",
        &rows.iter().map(String::as_str).collect::<Vec<_>>(),
    )
    .await;
}

const ALL_TIME: &str = "1970-01-01";
const NONE: (u32, u32) = (0, 0);

async fn summary_of(q: &Query, ask: &SummaryAsk) -> Value {
    doc_of(stats::summary(q, ask, WHOLE, ANSWER).await)
}

fn of(names: &[Headline]) -> SummaryAsk {
    SummaryAsk {
        names: names.to_vec(),
        ..SummaryAsk::default()
    }
}

/// `name`, `start`, and the value and the day of `first` and of `last`, of each item.
fn first_and_last(doc: &Value) -> Vec<(String, Value, [Value; 4])> {
    let items = doc["items"].as_array().unwrap().iter();
    items
        .map(|i| {
            let of = |end: &str, field: &str| i[end][field].clone();
            let shown = [
                of("first", "value"),
                of("first", "as_of"),
                of("last", "value"),
                of("last", "as_of"),
            ];
            (
                i["name"].as_str().unwrap().to_owned(),
                i["start"].clone(),
                shown,
            )
        })
        .collect()
}

// Property: a period has the first and the last value that the log holds for it, each with its insert day, one value as
// both when it has one row; after an import changes the month and no row is written, both stay, and the request of
// `links.now` gives the new number. With `as_of` between the two cuts the answer is the log up to that day, so the first
// value is the last one, as the document said on that day; a day before the first row cannot be asked. Source of truth:
// the rows by hand; docs/spec/statistics.md#headline-log.
#[tokio::test]
async fn summary_keeps_what_was_shown() {
    let db = world().await;
    let full = (2, 3);
    shown(
        &db,
        &[
            ("2026-12-07", "events_month", "2026-11-01", 20.0, full),
            ("2026-12-09", "events_month", "2026-11-01", 25.0, full),
            ("2026-12-07", "authors_month", "2026-11-01", 5.0, full),
        ],
    )
    .await;
    let q = query(&db).await;
    let both = of(&[
        Headline::AuthorsMonth,
        Headline::EventsMonth,
        Headline::EventsMonth,
    ]);
    let november = json!("2026-11-01");
    let twice = [
        json!(20),
        json!("2026-12-07"),
        json!(25),
        json!("2026-12-09"),
    ];
    let once = [json!(5), json!("2026-12-07"), json!(5), json!("2026-12-07")];
    let want = vec![
        ("events_month".to_owned(), november.clone(), twice),
        ("authors_month".to_owned(), november.clone(), once.clone()),
    ];
    let before = summary_of(&q, &both).await;
    assert_eq!(first_and_last(&before), want);
    assert_eq!(before["complete_to"], "2026-12-09");
    assert_eq!(before["cut"]["as_of"], "2026-12-09");
    assert_eq!(
        before["params"]["name"],
        json!(["events_month", "authors_month"])
    );

    // an import brings 1,000 events of the month, and its insert day is not closed yet for the log
    insert(
        &db,
        "kind_day",
        "day, kind, ins, n, bytes",
        &["20785, 1, 20795, 1000, 1"],
    )
    .await;
    assert_eq!(summary_of(&q, &both).await, before);
    let now = "events --period month --by all --month 2026-11";
    let now = whole(&db, &q, now).await;
    assert_eq!(now["items"][0]["events"], 1029);

    let between = SummaryAsk {
        as_of: Some(D - 1),
        ..both.clone()
    };
    let early = summary_of(&q, &between).await;
    let first = [
        json!(20),
        json!("2026-12-07"),
        json!(20),
        json!("2026-12-07"),
    ];
    assert_eq!(
        first_and_last(&early),
        vec![
            ("events_month".to_owned(), november.clone(), first),
            ("authors_month".to_owned(), november, once),
        ]
    );
    assert_eq!(early["cut"]["as_of"], "2026-12-08");
    let cite = early["cite"].as_str().unwrap();
    assert!(
        cite.ends_with(
            " · bigbrotr stats summary --name events_month,authors_month --as-of 2026-12-08"
        ),
        "{cite}"
    );

    for day in [FIRST, D + 1] {
        let ask = SummaryAsk {
            as_of: Some(day),
            ..SummaryAsk::default()
        };
        let (kind, problem) = refused(stats::summary(&q, &ask, WHOLE, ANSWER).await);
        assert_eq!(kind, "cut-not-kept");
        assert_eq!(
            problem["available"],
            json!({"from": "2026-12-07", "to": "2026-12-09", "month_ends": []})
        );
        assert_eq!(problem["methods"], "/docs/methods#summary");
    }
}

// Property: an ended period whose value moved by 1% or more within 7 days is in `changes` as `revised`, up or down, also
// when a request asks for other headlines; one that moved by 0.9% is not, nor one whose value 7 days before is the only
// one, nor a value of all time. A last month whose share of covered relays is more than 5 points under that of the month
// before is `coverage_fell`; exactly 5 points is not. The newest cut comes first. Source of truth: the percents by hand;
// docs/spec/api.md#res-stats-summary.
#[tokio::test]
async fn summary_changes() {
    let db = world().await;
    let (october, november) = ((90, 100), (84, 100));
    let (o, n) = ("2026-10-01", "2026-11-01");
    shown(
        &db,
        &[
            // 7 days before the newest cut is 2026-12-02: the older row of before it does not count
            ("2026-12-01", "events_month", o, 500.0, october),
            ("2026-12-02", "events_month", o, 700.0, october),
            ("2026-12-09", "events_month", o, 707.0, october),
            ("2026-12-01", "events_month", n, 1000.0, november),
            ("2026-12-09", "events_month", n, 991.0, november),
            ("2026-12-02", "authors_month", n, 400.0, november),
            ("2026-12-08", "authors_month", n, 200.0, november),
            ("2026-12-02", "authors_note_month", n, 0.0, november),
            ("2026-12-09", "authors_note_month", n, 3.0, november),
            ("2026-12-01", "relays_month", n, 7.0, november),
            ("2026-12-05", "relays_p50", n, 1.0, november),
            ("2026-12-09", "relays_p50", n, 2.0, november),
            ("2026-12-01", "events_total", ALL_TIME, 1.0, NONE),
            ("2026-12-09", "events_total", ALL_TIME, 9.0, NONE),
        ],
    )
    .await;
    let q = query(&db).await;
    let doc = summary_of(&q, &of(&[Headline::EventsTotal])).await;
    let change = |what: &str,
                  name: Value,
                  start: &str,
                  before: (Value, &str),
                  last: (Value, &str)| {
        json!({"what": what, "name": name, "start": start,
               "before": {"value": before.0, "as_of": before.1}, "last": {"value": last.0, "as_of": last.1}})
    };
    let (two, eight, nine) = ("2026-12-02", "2026-12-08", "2026-12-09");
    let revised = |name: &str, start, before: u16, last: (u16, _)| {
        change(
            "revised",
            json!(name),
            start,
            (json!(before), two),
            (json!(last.0), last.1),
        )
    };
    assert_eq!(
        doc["changes"],
        json!([
            revised("authors_note_month", n, 0, (3, nine)),
            change(
                "coverage_fell",
                Value::Null,
                n,
                (json!(0.9), nine),
                (json!(0.84), nine)
            ),
            revised("events_month", o, 700, (707, nine)),
            revised("authors_month", n, 400, (200, eight)),
        ])
    );
    let total = &doc["items"][0];
    assert_eq!(doc["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        (
            &total["start"],
            &total["change"],
            &total["coverage"],
            &total["coverage_changed"]
        ),
        (&Value::Null, &Value::Null, &Value::Null, &Value::Null)
    );
    assert_eq!(
        (&total["first"]["value"], &total["last"]["value"]),
        (&json!(1), &json!(9))
    );

    // of the two months: a fall of 0.9% that is no revision, over two coverages
    let doc = summary_of(&q, &of(&[Headline::EventsMonth])).await;
    let of_november = &doc["items"][1];
    assert_eq!(of_november["compared"], json!({"start": o, "value": 707}));
    assert_eq!(
        of_november["change"].as_f64(),
        Some((991.0 - 707.0) / 707.0)
    );
    assert_eq!(of_november["coverage_changed"], true);
    assert_eq!(doc["items"][0]["coverage_changed"], Value::Null);

    // exactly 5 points, in numbers that no binary fraction holds
    run(&db, "TRUNCATE TABLE headline_log").await;
    let rows = [
        ("2026-12-09", "events_month", o, 100.0, (90, 100)),
        ("2026-12-09", "events_month", n, 100.0, (85, 100)),
    ];
    shown(&db, &rows).await;
    let doc = summary_of(&q, &SummaryAsk::default()).await;
    assert_eq!(doc["changes"], json!([]));
    assert_eq!(doc["items"][1]["coverage_changed"], false);
}

// Property: a name of the log that is no headline of this build is in `unknown_names`, once for all its rows and also
// when a request asks for one headline, from the day of its first row on; it is no item and no change, and the known
// names have their numbers, in the index too. Source of truth: the rows by hand; the list of
// docs/spec/statistics.md#headline-log, which has neither name.
#[tokio::test]
async fn summary_says_unknown_names() {
    let db = world().await;
    let (november, c) = ("2026-11-01", (2, 3));
    shown(
        &db,
        &[
            ("2026-12-02", "relays_to_come", november, 1.0, c),
            ("2026-12-09", "relays_to_come", november, 9.0, c),
            ("2026-12-09", "relays_to_come", "2026-10-01", 9.0, c),
            ("2026-12-09", "relays_gone", ALL_TIME, 4.0, NONE),
            ("2026-12-08", "events_month", november, 20.0, c),
        ],
    )
    .await;
    let q = query(&db).await;
    for names in [&[][..], &[Headline::EventsMonth], &[Headline::EventsDay]] {
        let doc = summary_of(&q, &of(names)).await;
        assert_eq!(
            doc["unknown_names"],
            json!(["relays_gone", "relays_to_come"])
        );
        assert_eq!(doc["changes"], json!([]));
        let known = names != [Headline::EventsDay];
        assert_eq!(doc["items"].as_array().unwrap().len(), usize::from(known));
    }
    let before = SummaryAsk {
        as_of: Some(D - 1),
        ..SummaryAsk::default()
    };
    let before = summary_of(&q, &before).await;
    assert_eq!(before["unknown_names"], json!(["relays_to_come"]));
    let index = doc_of(stats::index(&q, ANSWER).await);
    assert_eq!(index["items"][0]["now"]["value"], 20);
}

// Property: a headline whose tables are not done is `not_yet` under `missing`, by its name, while the ones that are done
// have their items; one that had its turn and has no row has no event in its periods, and no word. So it is for the names
// and the periods that a request asks for, and at the newest cut alone: a past day gets no more headlines. A number of a
// role that does not run waits for no job. Source of truth: the rows by hand; docs/spec/api.md#res-stats-summary.
#[tokio::test]
async fn summary_names_what_is_to_come() {
    let db = world().await;
    let none = summary_of(&query(&db).await, &SummaryAsk::default()).await;
    let named = |doc: &Value| doc["missing"].as_object().unwrap().len();
    assert_eq!(named(&none), Headline::ALL.len());

    let (day, before, c) = ("2026-12-09", "2026-12-08", (2, 3));
    shown(
        &db,
        &[
            (before, "authors_day", before, 3.0, c),
            (day, "events_total", ALL_TIME, 31.0, NONE),
            (day, "events_day", day, 4.0, c),
        ],
    )
    .await;
    let done = [
        Headline::EventsTotal,
        Headline::EventsDay,
        Headline::EventsMonth,
    ];
    turns(&db, &done).await;
    let q = query(&db).await;
    let doc = summary_of(&q, &SummaryAsk::default()).await;
    assert_eq!(doc["items"].as_array().unwrap().len(), 3);
    assert_eq!(named(&doc), Headline::ALL.len() - 3, "{}", doc["missing"]);
    let words = doc["missing"].as_object().unwrap();
    assert_eq!(words["authors_month"], "not_yet");
    for name in ["events_month", "events_total", "events_day"] {
        assert!(!words.contains_key(name), "{name}");
    }

    let asked = [Headline::EventsMonth, Headline::RelaysP50];
    let doc = summary_of(&q, &of(&asked)).await;
    assert_eq!(
        (&doc["items"], &doc["missing"]),
        (&json!([]), &json!({"relays_p50": "not_yet"}))
    );
    let of_days = SummaryAsk {
        names: vec![Headline::AuthorsTotal, Headline::AuthorsWeek],
        range: Range {
            since: Since::At(When::Day(D - 9)),
            until: None,
        },
        ..SummaryAsk::default()
    };
    // a total has no period
    let doc = summary_of(&q, &of_days).await;
    assert_eq!(doc["missing"], json!({"authors_week": "not_yet"}));
    // the log gets the last period that has ended and the one before it: none of the week that runs, and none of the past
    for range in [
        Range {
            since: Since::At(When::Day(D - 2)),
            until: None,
        },
        Range {
            since: Since::At(When::Month(202_401)),
            until: Some(When::Month(202_401)),
        },
    ] {
        let ask = SummaryAsk {
            names: Vec::new(),
            range,
            ..SummaryAsk::default()
        };
        let doc = summary_of(&q, &ask).await;
        let words = doc["missing"].as_object().unwrap();
        let of_days = words
            .keys()
            .all(|name| name.ends_with("_day") || name == "relays_answered");
        assert!(of_days, "{words:?}");
        assert_eq!(words.is_empty(), range.until.is_some(), "{words:?}");
    }
    let past = SummaryAsk {
        as_of: Some(D - 1),
        ..SummaryAsk::default()
    };
    assert_eq!(summary_of(&q, &past).await["missing"], json!({}));

    // The number of the day before stands, and the word says that it is not the one of the newest day.
    let of_keys = async || summary_of(&q, &of(&[Headline::AuthorsDay])).await;
    let doc = of_keys().await;
    assert_eq!(doc["complete_to"], day);
    assert_eq!(doc["items"][0]["last"]["as_of"], before);
    assert_eq!(doc["missing"], json!({"authors_day": "not_yet"}));
    let next = "UPDATE job SET checkpoint = $1::text::jsonb WHERE name = 'headline'";
    for (of_day, written, missing) in [
        (D, json!(["authors_day"]), json!({})),
        // The job of the next day began: none of this day comes any more.
        (D + 1, json!([]), json!({})),
    ] {
        let mark = json!({ "day": of_day, "written": written }).to_string();
        db.postgres().execute(next, &[&mark]).await.unwrap();
        assert_eq!(of_keys().await["missing"], missing, "{mark}");
    }

    let census = Collect {
        runs: false,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: Relays::Discovered,
    };
    let asked = of(&[Headline::RelaysP50, Headline::RelaysAnswered]);
    let doc = summary_of(&query_of(&db, census).await, &asked).await;
    assert_eq!(
        doc["missing"],
        json!({"relays_p50": "not_collected", "relays_answered": "not_yet"})
    );
}

// Property: a headline that had its turn and got no number has the reason of this installation for a word, and is no 0:
// the kind that it counts is at `skip`, or no arrival was recorded on some day that it reads. A number of an earlier
// day that stands keeps the word, for no job brings a newer one. Source of truth: docs/spec/statistics.md#not-known;
// the kinds, the starts of collect and the marks of the job written here.
#[tokio::test]
async fn summary_says_why_a_headline_has_no_number() {
    let db = world().await;
    turns(&db, &Headline::ALL).await;
    let words = async |q: &Query| summary_of(q, &SummaryAsk::default()).await["missing"].clone();
    let full = query(&db).await;
    let unrecorded = json!({"events_on_relays_total": "not_recorded"});
    assert_eq!(words(&full).await, unrecorded, "no event came from a relay");

    let kinds = KindPolicy::new(&[(Selector::Kind(Kind(1)), Level::Skip)], Level::Full).unwrap();
    let notes = query_storing(&db, kinds).await;
    let mut of_notes = unrecorded.clone();
    for name in ["authors_note_month", "one_relay_share", "relays_p50"] {
        of_notes[name] = json!("not_collected");
    }
    assert_eq!(words(&notes).await, of_notes);
    let (day, before) = ("2026-12-09", "2026-12-08");
    shown(
        &db,
        &[
            (before, "authors_note_month", "2026-11-01", 3.0, NONE),
            (day, "events_total", ALL_TIME, 31.0, NONE),
            (day, "events_on_relays_total", ALL_TIME, 30.0, NONE),
        ],
    )
    .await;
    of_notes
        .as_object_mut()
        .unwrap()
        .remove("events_on_relays_total");
    assert_eq!(words(&notes).await, of_notes);
    assert_eq!(words(&full).await, json!({}));

    let off = format!(
        "{}, unhex('{}'), 'off', '{{\"default\":\"full\"}}', 0",
        u64::from(D - 40) * DAY,
        "ab".repeat(32)
    );
    insert(
        &db,
        "config_log",
        "at, config_hash, provenance, levels, since",
        &[&off],
    )
    .await;
    let arrivals = [
        "one_relay_share",
        "relays_90",
        "relays_half",
        "relays_month",
        "relays_p50",
    ];
    let of_arrivals: BTreeMap<&str, &str> = arrivals
        .iter()
        .map(|name| (*name, "not_recorded"))
        .collect();
    assert_eq!(words(&query(&db).await).await, json!(of_arrivals));
}

// Property: the pages of a walk hold each item of the whole answer once, by headline in the order of the list and then
// from the oldest period; a total of authors whose first month a removal moved is one item, with the oldest month that
// it still covers; `since`, `until` and `month` keep the periods that start in them and leave out what has no period;
// `links.now` is null where no question has the headline. A cursor of another request, and of a cut that the log does not
// have, is refused. An empty log has an empty list and every headline to come, and before the first closed day there is no
// answer. Source of truth: the rows by hand; docs/spec/api.md#res-stats-summary and #pagination.
#[tokio::test]
async fn summary_pages() {
    let db = world().await;
    let c = (2, 3);
    shown(
        &db,
        &[
            ("2026-12-09", "relays_p50", "2026-11-01", 2.0, c),
            ("2026-12-09", "events_day", "2026-12-09", 4.0, c),
            ("2026-12-08", "events_day", "2026-12-08", 3.0, c),
            ("2026-12-09", "authors_week", "2026-11-30", 6.0, c),
            ("2026-12-09", "authors_week", "2026-11-23", 3.0, c),
            ("2026-12-09", "events_month", "2026-10-01", 2.0, c),
            ("2026-12-08", "authors_total", ALL_TIME, 8.0, NONE),
            ("2026-12-09", "authors_total", "2026-10-01", 5.0, NONE),
            ("2026-12-09", "received_bytes_total", ALL_TIME, 900.0, NONE),
        ],
    )
    .await;
    let q = query(&db).await;
    let whole = summary_of(&q, &SummaryAsk::default()).await;
    let keys = |doc: &Value| -> Vec<(Value, Value)> {
        let items = doc["items"].as_array().unwrap().iter();
        items
            .map(|i| (i["name"].clone(), i["start"].clone()))
            .collect()
    };
    let key = |name: &str, start: Option<&str>| (json!(name), json!(start));
    let want = vec![
        key("received_bytes_total", None),
        key("authors_total", Some("2026-10-01")),
        key("events_day", Some("2026-12-08")),
        key("events_day", Some("2026-12-09")),
        key("events_month", Some("2026-10-01")),
        key("authors_week", Some("2026-11-23")),
        key("authors_week", Some("2026-11-30")),
        key("relays_p50", Some("2026-11-01")),
    ];
    assert_eq!(keys(&whole), want);
    let total = &whole["items"][1];
    assert_eq!(total["first"], json!({"value": 8, "as_of": "2026-12-08"}));
    assert_eq!(total["last"], json!({"value": 5, "as_of": "2026-12-09"}));
    assert_eq!(
        whole["items"][6]["compared"],
        json!({"start": "2026-11-23", "value": 3})
    );
    assert_eq!(whole["items"][3]["change"].as_f64(), Some(1.0 / 3.0));
    let links: Vec<bool> = whole["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["links"]["now"].is_string())
        .collect();
    assert_eq!(
        links,
        [false, false, false, false, true, false, false, false]
    );

    for limit in [1, 3, 8] {
        let (mut found, mut after): (Vec<Value>, Option<String>) = (Vec::new(), None);
        loop {
            let paging = page(limit, after.as_deref());
            let doc = stats::summary(&q, &SummaryAsk::default(), paging, ANSWER).await;
            let doc = doc_of(doc);
            assert_eq!(doc["cite"], whole["cite"]);
            found.extend(doc["items"].as_array().unwrap().iter().cloned());
            after = doc["next"].as_str().map(str::to_owned);
            if after.is_none() {
                break;
            }
        }
        assert_eq!(json!(found), whole["items"], "{limit}");
    }

    let ranged = |range: Range| SummaryAsk {
        range,
        ..SummaryAsk::default()
    };
    let november = ranged(Range::month(202_611));
    let doc = summary_of(&q, &november).await;
    assert_eq!(keys(&doc), want[5..]);
    let range = json!({"since": "2026-11", "until": "2026-11", "wider": null});
    assert_eq!(doc["range"], range);
    let since = ranged(Range {
        since: Since::At(When::Day(D)),
        until: None,
    });
    assert_eq!(keys(&summary_of(&q, &since).await), want[3..4]);

    let first = stats::summary(&q, &SummaryAsk::default(), page(1, None), ANSWER).await;
    let next = first.unwrap().page.next.unwrap();
    let after = page(1, Some(&next));
    for ask in [&november, &of(&[Headline::EventsDay])] {
        let (kind, _) = refused(stats::summary(&q, ask, after, ANSWER).await);
        assert_eq!(kind, "cursor-filter-mismatch");
    }
    run(&db, "TRUNCATE TABLE headline_log").await;
    let older = [("2026-12-08", "events_day", "2026-12-08", 3.0, c)];
    shown(&db, &older).await;
    let (kind, _) = refused(stats::summary(&q, &SummaryAsk::default(), after, ANSWER).await);
    assert_eq!(kind, "cursor-filter-mismatch");
    run(&db, "TRUNCATE TABLE headline_log").await;
    let doc = summary_of(&q, &SummaryAsk::default()).await;
    assert_eq!((&doc["items"], &doc["changes"]), (&json!([]), &json!([])));
    let to_come: BTreeMap<&str, &str> = (Headline::ALL.iter())
        .map(|name| (name.as_str(), "not_yet"))
        .collect();
    assert_eq!(doc["missing"], json!(to_come));
    assert_eq!(doc["next"], Value::Null);
    run(&db, "TRUNCATE TABLE derived_state").await;
    let (kind, _) = refused(stats::summary(&q, &SummaryAsk::default(), WHOLE, ANSWER).await);
    assert_eq!(kind, "statistics-unavailable");
}
