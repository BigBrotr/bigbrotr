//! The five questions on what relays give and keep (docs/spec/statistics.md#v08), on tables written by hand. The tests
//! of the jobs fill the same tables from a record.

use bigbrotr_core::PubKey;
use bigbrotr_store::ops::prune::Month;

use super::common::bodies;
use super::*;

/// Events of `arrival_spread`: month, kind, band, bucket, insert day, events.
const SPREADS: [(u32, u16, u8, u8, u16, u32); 12] = [
    (202_610, 1, 2, 0, FIRST, 1),
    (202_611, 1, 2, 0, FIRST, 1),
    (202_611, 1, 2, 3, FIRST, 4),
    (202_611, 1, 2, 5, D - 1, 4),
    (202_611, 1, 2, 10, D - 1, 1),
    // one more on the last insert day moves the median of the ten before it, and the largest
    (202_611, 1, 2, 5, D, 1),
    (202_611, 1, 2, 11, D, 1),
    // twenty events: the 95th percentile is the one before the largest
    (202_611, 1, 3, 7, FIRST, 19),
    (202_611, 1, 3, 30, D, 1),
    // a bucket with no event left, and the last bucket that there is
    (202_611, 7, 50, 2, FIRST, 0),
    (202_611, 7, 50, 52, FIRST, 2),
    (202_612, 1, 5, 1, D, 3),
];

/// Answers of `id_checks`: relay, month, claim, insert day, served, not served, not checkable.
const ANSWERS: [(u32, u32, &str, u16, [u32; 3]); 12] = [
    // twenty classified answers, the least that a share needs, in two insert days
    (1, 202_611, "announced", FIRST, [18, 0, 5]),
    (1, 202_611, "announced", D, [0, 2, 0]),
    // an address of 1 counts as 1
    (1, 202_611, "known", FIRST, [1, 29, 0]),
    (4, 202_611, "known", FIRST, [2, 8, 1]),
    (1, 202_611, "elsewhere", FIRST, [0, 10, 0]),
    // one answer too few, and a share that is a measured 0
    (2, 202_611, "announced", FIRST, [10, 9, 4]),
    (2, 202_611, "known", FIRST, [0, 25, 0]),
    (2, 202_610, "announced", FIRST, [0, 20, 0]),
    (3, 202_611, "announced", FIRST, [15, 5, 0]),
    (3, 202_611, "elsewhere", FIRST, [4, 15, 0]),
    (3, 202_612, "announced", D, [20, 0, 0]),
    // a target of a deletion request: no answer of this question
    (2, 202_611, "deleted_target", D, [30, 30, 0]),
];

/// The rows of the month tables of 2026-10, which the job counted on the insert day `run`.
async fn october(db: &TempDb, run: u16) {
    insert(
        db,
        "deletion_compliance",
        "month, relay, kind, told, still_served, still_announced, removed, as_of",
        &[&format!("202610, 1, 1, 4, 0, 1, 2, {run}")],
    )
    .await;
    insert(
        db,
        "no_holder_left",
        "month, kind, events, not_audited, caused, none_left, as_of",
        &[&format!("202610, 1, 2, 1, 1, 0, {run}")],
    )
    .await;
    insert(
        db,
        "selective_absence",
        "month, relay, kind, expected, refused_or_never, removed, audited, as_of",
        &[&format!("202610, 1, 1, 10, 0, 0, 10, {run}")],
    )
    .await;
}

/// The job of the month counts 2026-10 again on the insert day `day`.
pub(super) async fn run_again(db: &TempDb, day: u16) {
    let tables = [
        "deletion_compliance",
        "no_holder_left",
        "selective_absence",
        "selective_absence_author",
    ];
    for table in tables {
        run(db, &format!("ALTER TABLE {table} DROP PARTITION 202610")).await;
        close(db, &[table], day).await;
    }
    october(db, day).await;
}

/// The rows of the tables of these questions, over the relays and the insert days of `world`.
pub(super) async fn fill(db: &TempDb) {
    let spreads = SPREADS
        .map(|(month, kind, band, b, ins, n)| format!("{month}, {kind}, {band}, {b}, {ins}, {n}"));
    let spreads = spreads.each_ref().map(String::as_str);
    insert(db, "arrival_spread", "month, kind, kb, b, ins, n", &spreads).await;
    let answers = ANSWERS.map(
        |(relay, month, claim, ins, [served, not_served, unknown])| {
            format!("{relay}, {month}, '{claim}', {ins}, {served}, {not_served}, {unknown}")
        },
    );
    let answers = answers.each_ref().map(String::as_str);
    let columns = "relay, month, claim, ins, served, not_served, not_checkable";
    insert(db, "id_checks", columns, &answers).await;

    october(db, FIRST).await;
    insert(
        db,
        "deletion_compliance",
        "month, relay, kind, told, still_served, still_announced, removed, as_of",
        &[
            // two slices of the month
            "202611, 1, 1, 7, 0, 2, 3, 20796",
            "202611, 1, 1, 3, 0, 1, 2, 20796",
            "202611, 2, 1, 6, 2, 1, 1, 20796",
            "202611, 2, 30023, 3, 0, 0, 3, 20796",
            "202611, 3, 7, 5, 0, 0, 0, 20796",
        ],
    )
    .await;
    insert(
        db,
        "no_holder_left",
        "month, kind, events, not_audited, caused, none_left, as_of",
        &[
            "202611, 1, 12, 3, 2, 1, 20796",
            "202611, 1, 8, 2, 1, 1, 20796",
            "202611, 7, 4, 4, 0, 0, 20796",
        ],
    )
    .await;
    insert(
        db,
        "selective_absence",
        "month, relay, kind, expected, refused_or_never, removed, audited, as_of",
        &[
            "202611, 1, 1, 600, 20, 10, 500, 20796",
            "202611, 1, 1, 400, 10, 0, 400, 20796",
            "202611, 2, 1, 1000, 100, 50, 800, 20796",
            "202611, 3, 7, 50, 0, 1, 10, 20796",
        ],
    )
    .await;
    let cell = |relay: u32, author: &str, counts: &str| {
        format!(
            "202611, {relay}, unhex('{}'), 1, {counts}, 20796",
            author.repeat(32)
        )
    };
    insert(
        db,
        "selective_absence_author",
        "month, relay, author, kind, expected, days, refused_or_never, removed, audited, as_of",
        &[
            // nine tenths of the events of one author, the least that stands out, and a little less of another
            &cell(1, "aa", "20, 5, 16, 2, 20"),
            &cell(1, "bb", "20, 6, 17, 0, 20"),
            // of a relay that misses a seventh of the kind anyway
            &cell(2, "cc", "30, 7, 30, 0, 30"),
        ],
    )
    .await;
}

/// The relay `relay` states `facts` in its NIP-11 document.
async fn states(db: &TempDb, relay: u32, facts: &str) {
    let key = format!("unhex(repeat('{relay:02x}', 32))");
    run(
        db,
        &format!("INSERT INTO docs VALUES ({key}, '{{}}', now64(3), '{facts}', 1)"),
    )
    .await;
    run(
        db,
        &format!(
            "INSERT INTO relay_latest (host, relay, type, port, at, status, reason, ms, doc, health) \
             VALUES (1, {relay}, 'nip11', 0, now64(3), 'ok', '', 9, {key}, '')"
        ),
    )
    .await;
}

/// The item of one month, relay and kind.
fn item<'d>(doc: &'d Value, month: &str, relay: &str, kind: u16) -> &'d Value {
    let mut items = doc["items"].as_array().unwrap().iter();
    let found = items.find(|i| i["month"] == month && i["relay"] == relay && i["kind"] == kind);
    found.unwrap_or_else(|| panic!("{month} {relay} {kind}: {doc}"))
}

// Property: each month, kind and band is one item, two bands never pooled, with the buckets of the median, of the 95th
// percentile and of the largest spread, and its whole histogram; the same at an earlier insert day. Source of truth:
// the nearest rank in the sorted list of every single event of `SPREADS`, by hand.
#[tokio::test]
async fn arrival_spread_percentiles() {
    let db = world().await;
    let q = query(&db).await;
    let bounds = |b: u8| {
        let from = if b == 0 { 0 } else { 1_u64 << (b - 1) };
        json!({"from_ms": from, "to_ms": 1_u64 << b})
    };
    for (command, day) in [
        ("arrival-spread", D),
        ("arrival-spread --as-of 2026-12-08", D - 1),
    ] {
        let mut events: BTreeMap<(u32, u16, u8), Vec<u8>> = BTreeMap::new();
        for (month, kind, band, b, ins, n) in SPREADS {
            if ins <= day && n > 0 {
                let of = events.entry((month, kind, band)).or_default();
                of.extend((0..n).map(|_| b));
            }
        }
        let doc = whole(&db, &q, command).await;
        let items = doc["items"].as_array().unwrap();
        assert_eq!(items.len(), events.len(), "{doc}");
        for (((month, kind, band), mut spreads), item) in events.into_iter().zip(items) {
            spreads.sort_unstable();
            let rank = |percent: usize| (spreads.len() * percent).div_ceil(100);
            let mut buckets = Vec::new();
            for chunk in spreads.chunk_by(|a, b| a == b) {
                let mut bucket = bounds(chunk[0]);
                bucket["events"] = json!(chunk.len());
                buckets.push(bucket);
            }
            let expected = json!({
                "month": format!("{}-{}", month / 100, month % 100),
                "kind": kind,
                "k_band": band,
                "events": spreads.len(),
                "p50_ms": bounds(spreads[rank(50) - 1]),
                "p95_ms": bounds(spreads[rank(95) - 1]),
                "max_ms": bounds(*spreads.last().unwrap()),
                "buckets": buckets,
            });
            assert_eq!(item, &expected);
        }
    }
}

// Property: the ids that a relay announced and those that it said not to have are two shares, over the classified
// answers alone; a share of fewer answers than `min_answers` is null, never 0, and one with none served is 0. The pages
// go by the asked share, the largest first, with the null ones last and two equal ones by relay and month. An answer to
// the check of a deletion target is in no share. Source of truth: the sums of `ANSWERS` on paper.
#[tokio::test]
async fn spot_checks_two_shares() {
    let db = world().await;
    let q = query(&db).await;
    let fields = ["relay", "month", "announced", "claimed_absent"];
    let shares = async |command: &str| -> Value {
        let doc = whole(&db, &q, command).await;
        let short = |i: Value| json!([i[0], i[1], i[2]["not_served_share"], i[3]["served_share"]]);
        let rows = items(&doc, &fields);
        rows.as_array()
            .unwrap()
            .iter()
            .cloned()
            .map(short)
            .collect()
    };
    let doc = whole(&db, &q, "spot-checks").await;
    assert_eq!(doc["params"], json!({"min_answers": 20}));
    assert_eq!(
        items(&doc, &fields)[2],
        json!([
            B,
            "2026-11",
            {"served": 18, "not_served": 2, "not_checkable": 5, "not_served_share": 0.1},
            {"served": 3, "not_served": 47, "not_checkable": 1, "served_share": 0.06},
        ])
    );
    let by_not_served = json!([
        [A, "2026-10", 1.0, null],
        [C, "2026-11", 0.25, null],
        [B, "2026-11", 0.1, 0.06],
        [C, "2026-12", 0.0, null],
        [A, "2026-11", null, 0.0],
    ]);
    assert_eq!(shares("spot-checks").await, by_not_served);
    assert_eq!(
        shares("spot-checks --sort served_share").await,
        json!([
            [B, "2026-11", 0.1, 0.06],
            [A, "2026-11", null, 0.0],
            [A, "2026-10", 1.0, null],
            [C, "2026-11", 0.25, null],
            [C, "2026-12", 0.0, null],
        ])
    );
    assert_eq!(
        shares("spot-checks --sort relay --min-answers 21").await,
        json!([
            [A, "2026-10", null, null],
            [A, "2026-11", null, 0.0],
            [B, "2026-11", null, 0.06],
            [C, "2026-11", null, null],
            [C, "2026-12", null, null],
        ])
    );
    // with one answer enough, only a group that nothing was asked of has no share
    assert_eq!(
        shares("spot-checks --month 2026-11 --min-answers 0").await,
        json!([
            [A, "2026-11", 0.47368421052631576, 0.0],
            [C, "2026-11", 0.25, 0.21052631578947367],
            [B, "2026-11", 0.1, 0.06],
        ])
    );
    // an address of a relay asks for the relay
    assert_eq!(
        shares("spot-checks --relay wss://old.example.com").await,
        json!([[B, "2026-11", 0.1, 0.06]])
    );
    // two of its answers came on the last insert day
    assert_eq!(
        shares("spot-checks --as-of 2026-12-08 --relay wss://b.example.com").await,
        json!([[B, "2026-11", null, 0.06]])
    );
}

// Property: with `sort` `events` the items of one month go by their events, of the delays by those that came live, by the
// targets that a relay was told of, or by the expected events, the most first and two equal ones in the order of `start`, page after page, each once. Source of truth:
// the same items in the order of `start`, put in order here; docs/spec/api.md#res-stats.
#[tokio::test]
async fn most_events_first() {
    let db = world().await;
    let q = query(&db).await;
    let same = [
        "202611, 4, 7, 5, 0, 0, 0, 20796",
        "202611, 4, 1, 5, 0, 0, 0, 20796",
    ];
    let columns = "month, relay, kind, told, still_served, still_announced, removed, as_of";
    insert(&db, "deletion_compliance", columns, &same).await;
    let bands = ["202611, 9, 5, 4, 20796, 8", "202611, 7, 2, 4, 20796, 8"];
    insert(&db, "arrival_spread", "month, kind, kb, b, ins, n", &bands).await;
    // the last kind has the most, the one before it as many as another; an import alone brought those of 64,999
    let days = [
        "20785, 65000, 20796, 900, 1",
        "20785, 64999, 20796, 5000, 1",
        "20785, 64998, 20796, 2, 1",
    ];
    insert(&db, "kind_day", "day, kind, ins, n, bytes", &days).await;
    let live = [
        "202611, 65000, 1, 'no', 20796, 900",
        "202611, 64998, 1, 'no', 20796, 2",
    ];
    insert(&db, "delay_first", "month, kind, b, late, ins, n", &live).await;
    let relays = [
        "202611, 65000, 1, 20796, 700",
        "202611, 65000, 2, 20796, 200",
        "202611, 64998, 1, 20796, 4",
    ];
    insert(&db, "replication", "month, kind, k, ins, delta", &relays).await;
    let held = [
        "202611, 65000, 900, 1, 0, 0, 20796",
        "202611, 64998, 3, 0, 0, 0, 20796",
        "202611, 64997, 3, 0, 0, 0, 20796",
    ];
    let columns = "month, kind, events, none_left, caused, not_audited, as_of";
    insert(&db, "no_holder_left", columns, &held).await;
    for (question, count) in [
        ("replication", "events"),
        ("delay", "events_live"),
        ("no-holder-left", "events"),
        ("arrival-spread", "events"),
        ("deletion-compliance", "told"),
        ("selective-absence", "expected"),
    ] {
        let command = format!("{question} --month 2026-11");
        let mut every = whole(&db, &q, &command).await["items"].take();
        let every = every.as_array_mut().unwrap();
        every.sort_by_key(|item| std::cmp::Reverse(item[count].as_u64()));
        assert!(every.len() >= 3);
        for limit in [1, 2, 100] {
            let pages = walk(&db, &q, &format!("{command} --sort events"), limit).await;
            let walked = pages
                .iter()
                .flat_map(|page| page["items"].as_array().unwrap());
            assert_eq!(walked.collect::<Vec<_>>(), every.iter().collect::<Vec<_>>());
        }
    }
}

// Property: `told` is the sum of what became of the targets and of `unknown`; `still_served` is null, with
// `not_measured`, for a relay that no spot check had asked for a deleted target when its month was counted, and a number,
// also 0, for one that a check had asked. Source of truth: the rows by hand; docs/spec/statistics.md#deletion-compliance.
#[tokio::test]
async fn deletion_compliance_unknown() {
    let db = world().await;
    let q = query(&db).await;
    let fields = [
        "month",
        "as_of",
        "relay",
        "kind",
        "told",
        "still_served",
        "still_announced",
        "removed",
        "unknown",
        "missing",
    ];
    let not = json!({"still_served": "not_measured"});
    let (first, last) = ("2026-12-06", "2026-12-09");
    let doc = whole(&db, &q, "deletion-compliance").await;
    assert_eq!(
        items(&doc, &fields),
        json!([
            ["2026-10", first, B, 1, 4, null, 1, 2, 1, not],
            ["2026-11", last, A, 1, 6, 2, 1, 1, 2, {}],
            ["2026-11", last, A, 30023, 3, 0, 0, 3, 0, {}],
            ["2026-11", last, B, 1, 10, null, 3, 5, 2, not],
            ["2026-11", last, C, 7, 5, null, 0, 0, 5, not],
        ])
    );
    // the check of 2026-12-09 is of no use to a month that was counted before it
    insert(
        &db,
        "id_checks",
        "relay, month, claim, ins, served, not_served, not_checkable",
        &["1, 202612, 'deleted_target', 20796, 0, 4, 0"],
    )
    .await;
    let doc = whole(&db, &q, "deletion-compliance --relay wss://b.example.com").await;
    assert_eq!(
        items(&doc, &["month", "still_served", "missing"]),
        json!([["2026-10", null, not], ["2026-11", 0, {}]])
    );
}

// Property: the numbers of a month and kind are the sums of its slices, and a month with nothing gone has a 0. Source of
// truth: the rows by hand.
#[tokio::test]
async fn no_holder_left_counts() {
    let db = world().await;
    let q = query(&db).await;
    let doc = whole(&db, &q, "no-holder-left").await;
    let fields = [
        "month",
        "as_of",
        "kind",
        "events",
        "none_left",
        "caused",
        "not_audited",
    ];
    assert_eq!(
        items(&doc, &fields),
        json!([
            ["2026-10", "2026-12-06", 1, 2, 0, 1, 1],
            ["2026-11", "2026-12-09", 1, 20, 2, 3, 5],
            ["2026-11", "2026-12-09", 7, 4, 0, 0, 4],
        ])
    );
}

// Property: each month, relay and kind has its missing share; an author stands out with at least `author_share` missing
// while the share of the item is below `relay_share`, and both change the cells and nothing else; the other
// explanations stand in the document, and what a relay states of itself is beside its number, from its current NIP-11
// document, null with `not_measured` when no census reads one. Source of truth: the shares of the rows by hand.
#[tokio::test]
async fn analytics_read_parameters() {
    let db = world().await;
    let limits = r#"{"limitation":{"payment_required":true,"restricted_writes":false,"min_pow_difficulty":0}}"#;
    states(&db, 1, limits).await;
    // a document that states no limit
    states(&db, 2, r#"{"software":"x"}"#).await;
    let q = query(&db).await;
    let cells = async |command: &str| {
        let doc = whole(&db, &q, command).await;
        let cells = rows(&doc["authors"], &["relay", "author", "missing_share"]);
        (cells, doc)
    };
    let of = |author: &str| author.repeat(32);
    let (standing_out, doc) = cells("selective-absence").await;
    assert_eq!(standing_out, json!([[B, of("aa"), 0.9]]));
    assert_eq!(
        doc["authors"][0],
        json!({"month": "2026-11", "relay": B, "author": of("aa"), "kind": 1, "expected": 20, "days": 5,
               "refused_or_never": 16, "removed": 2, "audited": 20, "missing_share": 0.9})
    );
    assert_eq!(
        items(
            &doc,
            &[
                "month",
                "relay",
                "kind",
                "expected",
                "missing_share",
                "authors_standing_out"
            ]
        ),
        json!([
            ["2026-10", B, 1, 10, 0.0, 0],
            ["2026-11", A, 1, 1000, 0.15, 0],
            ["2026-11", B, 1, 1000, 0.04, 1],
            ["2026-11", C, 7, 50, 0.02, 0],
        ])
    );
    assert_eq!(doc["explanations"].as_array().unwrap().len(), 3, "{doc}");
    let paid =
        json!({"payment_required": true, "restricted_writes": false, "min_pow_difficulty": 0});
    assert_eq!(item(&doc, "2026-11", B, 1)["stated_limit"], paid);
    for relay in [(A, 1), (C, 7)] {
        let item = item(&doc, "2026-11", relay.0, relay.1);
        assert_eq!(
            (&item["stated_limit"], &item["missing"]),
            (&Value::Null, &json!({}))
        );
    }

    let (less, _) = cells("selective-absence --author-share 0.85").await;
    assert_eq!(less, json!([[B, of("aa"), 0.9], [B, of("bb"), 0.85]]));
    let (more, _) = cells("selective-absence --relay-share 0.2").await;
    assert_eq!(more, json!([[A, of("cc"), 1.0], [B, of("aa"), 0.9]]));
    // 0.15 is not below 0.15
    let (same, _) = cells("selective-absence --relay-share 0.15").await;
    assert_eq!(same, standing_out);
    let (none, doc) = cells("selective-absence --month 2026-11 --kinds 7").await;
    assert_eq!(
        (none, doc["items"].as_array().unwrap().len()),
        (json!([]), 1)
    );

    db.postgres()
        .batch_execute("UPDATE role_status SET state = 'stopped' WHERE role = 'census'")
        .await
        .unwrap();
    let doc = whole(&db, &q, "selective-absence --month 2026-11").await;
    let item = item(&doc, "2026-11", B, 1);
    assert_eq!(
        (&item["stated_limit"], &item["missing"]),
        (&Value::Null, &json!({"stated_limit": "not_measured"}))
    );
}

// Property: an author with no stored event, because `keep` took the months, is removed by name all the same: the dry run
// and the removal say that no event is stored, `prune_log` has the row, and from then on the answer does not name the
// author. The same removal again has its own row and says when the first was. Source of truth:
// docs/spec/data.md#stays-removed; the cell of the author that `fill` writes.
#[tokio::test]
async fn an_author_whose_months_went_is_removed() {
    let db = world().await;
    let q = query(&db).await;
    let gone = "aa".repeat(32);
    let of = |byte: &str| format!("unhex(repeat('{byte}', 32))");
    // `keep` leaves the 3 newest months that the record holds
    for (month, author) in [("08", "aa"), ("09", "dd"), ("10", "dd"), ("11", "dd")] {
        let at = format!("toUnixTimestamp('2026-{month}-10 12:00:00', 'UTC') + number");
        bodies(&db, month, 2, ["1", &of(author), &at, "[]"]).await;
    }
    let named = async || {
        let doc = whole(&db, &q, "selective-absence --month 2026-11").await;
        let told = item(&doc, "2026-11", B, 1)["authors_standing_out"].clone();
        (rows(&doc["authors"], &["author"]), told)
    };
    let kept = prune::keep(db.store(), Month::parse("2026-08").unwrap()).await;
    assert_eq!(kept.unwrap().rows, 2);
    let before = (json!([[gone]]), json!(1));
    assert_eq!(named().await, before);

    let action = Action::Author(PubKey([0xaa; 32]));
    let name = action.name();
    let removal = async |dry_run: bool| {
        let doc = prune::apply(db.store(), action.clone(), Some(&name), dry_run).await;
        doc.unwrap()
    };
    let plan = removal(true).await;
    assert_eq!((plan.events, plan.id), (Some(0), None));
    assert_eq!(named().await, before);
    let done = removal(false).await;
    assert_eq!((done.events, done.rows, done.id), (Some(0), 0, Some(2)));
    assert_eq!(named().await, (json!([]), json!(0)));
    let again = removal(false).await;
    let at =
        "SELECT toUnixTimestamp64Milli(at) FROM prune_log FINAL WHERE what = 'author' ORDER BY id";
    let at: Vec<i64> = db.clickhouse().query(at).fetch_all().await.unwrap();
    assert_eq!((again.id, again.removed_at_ms), (Some(3), Some(at[0])));
    assert_eq!(at.len(), 2);
    assert_eq!(named().await, (json!([]), json!(0)));
}

// Property: a page of selective absence holds 1,000 cells of authors at most: it ends before the item whose cells do not
// fit, however many items were asked, and an item with more is a page of its own that shows those with the most missing
// events and says how many there are. Source of truth: the authors written here.
#[tokio::test]
async fn cells_of_a_page() {
    let db = world().await;
    let q = query(&db).await;
    run(&db, "TRUNCATE TABLE selective_absence_author").await;
    let many = |relay: u32, n: u32| {
        format!(
            "INSERT INTO selective_absence_author SELECT 202611, {relay}, unhex(leftPad(hex(number), 64, '0')), \
             {kind}, 1000 + number, 5, 1000 + number, 0, 0, {D} FROM numbers({n})",
            kind = if relay == 3 { 7 } else { 1 },
        )
    };
    run(&db, &many(1, 1_002)).await;
    run(&db, &many(3, 999)).await;
    let pages = walk(&db, &q, "selective-absence --month 2026-11", 500).await;
    let of_page = |page: &Value| {
        let shown = page["authors"].as_array().unwrap();
        let standing_out = items(page, &["relay", "authors_standing_out"]);
        (
            standing_out,
            shown.len(),
            shown.last().map(|c| c["refused_or_never"].clone()),
        )
    };
    let pages: Vec<_> = pages.iter().map(of_page).collect();
    assert_eq!(
        pages,
        [
            (json!([[A, 0]]), 0, None),
            // the last cell shown misses more events than the two that are left out
            (json!([[B, 1002]]), 1_000, Some(json!(1_002))),
            (json!([[C, 999]]), 999, Some(json!(1_000))),
        ]
    );
}

// Property: while provenance is off a month is not known: no item is of it and `not_recorded` names it on every page, the items
// of the other months stay as they were, and the list of such months alone is null with the word. The spot checks ask relays,
// so they lose no month. Source of truth: the insert days of `world`; rule 7 of docs/spec/statistics.md#rules, and
// #arrival-spread for the first rows of the spread.
#[tokio::test]
async fn a_month_not_recorded_is_listed() {
    let db = world().await;
    let q = query(&db).await;
    let october = |doc: &Value| -> Vec<Value> {
        let items = doc["items"].as_array().unwrap().iter();
        items.filter(|i| i["month"] == "2026-10").cloned().collect()
    };
    let sources = [
        "arrival-spread",
        "deletion-compliance",
        "no-holder-left",
        "selective-absence",
        "one-group",
    ];
    let mut before = Vec::new();
    for command in sources {
        let doc = whole(&db, &q, command).await;
        assert_eq!(doc["not_recorded"], json!([]), "{command}");
        before.push(october(&doc));
    }
    let checks = whole(&db, &q, "spot-checks").await;
    provenance_off(&db).await;
    assert_eq!(
        whole(&db, &q, "spot-checks").await["items"],
        checks["items"]
    );
    let lost = json!(["2026-11", "2026-12"]);
    for (command, recorded) in sources.iter().zip(before) {
        let doc = whole(&db, &q, command).await;
        assert_eq!(doc["items"], json!(recorded), "{command}");
        assert_eq!(doc["not_recorded"], lost, "{command}");
        assert_eq!((&doc["missing"], &doc["next"]), (&json!({}), &Value::Null));
        for limit in 1..=3 {
            let pages = walk(&db, &q, command, limit).await;
            assert!(pages.iter().all(|p| p["not_recorded"] == lost), "{command}");
            let list = |p: &Value| p["items"].as_array().unwrap().clone();
            let walked: Vec<Value> = pages.iter().flat_map(list).collect();
            assert_eq!(json!(walked), doc["items"], "{command} by {limit}");
        }
        // a month with no event has none to lose; but collect started fewer than 8 days ago, so an event of any month can
        // still be in the 7 days of its spread
        let january = whole(&db, &q, &format!("{command} --month 2026-01")).await;
        let none = match *command {
            "arrival-spread" => (Value::Null, json!({ "items": "not_yet" })),
            _ => (json!([]), json!({})),
        };
        assert_eq!(
            (&january["items"], &january["missing"]),
            (&none.0, &none.1),
            "{command}"
        );
        assert_eq!(january["not_recorded"], json!([]), "{command}");
        let november = whole(&db, &q, &format!("{command} --month 2026-11")).await;
        assert_eq!(november["items"], Value::Null, "{command}");
        assert_eq!(november["missing"]["items"], "not_recorded", "{command}");
        assert_eq!(november["not_recorded"], json!(["2026-11"]), "{command}");
    }
}

/// collect started for the first time on the insert day `day`.
async fn started(db: &TempDb, day: u16) {
    let row = format!(
        "{}, unhex('{}'), 'all', '{{\"default\":\"full\"}}', 0",
        u64::from(day) * DAY,
        "ab".repeat(32)
    );
    insert(
        db,
        "config_log",
        "at, config_hash, provenance, levels, since",
        &[&row],
    )
    .await;
}

// Property: no spread is counted before the seventh day after the first start of collect has ended, and until then an
// empty answer names the insert day that brings the first rows; from that day on it is an empty list. Source of truth:
// docs/spec/statistics.md#arrival-spread, an event of insert day a is counted on day a + 8; the starts written here.
#[tokio::test]
async fn arrival_spread_names_its_first_day() {
    let db = world().await;
    let q = query(&db).await;
    run(&db, "TRUNCATE TABLE arrival_spread").await;
    let doc = whole(&db, &q, "arrival-spread").await;
    assert_eq!(
        (&doc["items"], &doc["first_day"]),
        (&Value::Null, &json!("2026-12-14"))
    );
    assert_eq!(doc["missing"], json!({"items": "not_yet"}));
    for (day, first_day) in [(D - 7, json!("2026-12-10")), (D - 8, Value::Null)] {
        started(&db, day).await;
        let doc = whole(&db, &q, "arrival-spread").await;
        let items = if first_day.is_null() {
            json!([])
        } else {
            Value::Null
        };
        assert_eq!(
            (&doc["items"], &doc["first_day"]),
            (&items, &first_day),
            "{day}"
        );
        let index = doc_of(stats::index(&q, ANSWER).await);
        let mut of_index = index["items"].as_array().unwrap().iter();
        let own = of_index.find(|item| item["question"] == "arrival-spread");
        assert_eq!(own.unwrap()["first_day"], first_day, "{day}");
    }
}

// Property: of expected events of which none was audited nobody knows whether one was removed: `removed` is null, and
// so are the share, the refusals and the authors that stand out when no refusal is known either; a known refusal is the least of what is missing, and its share
// stands. Source of truth: docs/spec/api.md#res-stats, "Absence"; the counts written here.
#[tokio::test]
async fn an_absence_that_nobody_audited_is_not_known() {
    let db = world().await;
    insert(
        &db,
        "selective_absence",
        "month, relay, kind, expected, refused_or_never, removed, audited, as_of",
        &[
            "202611, 3, 1, 50, 0, 0, 0, 20796",
            "202611, 3, 5, 50, 10, 0, 0, 20796",
        ],
    )
    .await;
    let doc = whole(&db, &query(&db).await, "selective-absence --month 2026-11").await;
    let of = |kind| item(&doc, "2026-11", C, kind);
    let not = json!("not_audited");
    let fields = [
        "removed",
        "missing_share",
        "refused_or_never",
        "authors_standing_out",
    ];
    let read = |i: &Value| fields.map(|field| (i[field].clone(), i["missing"][field].clone()));
    assert_eq!(read(of(1)), fields.map(|_| (Value::Null, not.clone())));
    let known = |n: Value| (n, Value::Null);
    let refused = [
        (Value::Null, not),
        known(json!(0.2)),
        known(json!(10)),
        known(json!(0)),
    ];
    assert_eq!(read(of(5)), refused);
}

// Property: an empty list says why it is empty, the list of the authors too: `[]` when nothing exists, `not_collected`
// for a kind that is not stored, for requests that are not stored, and for a relay that collect does not read. Source of
// truth: docs/spec/api.md#res-stats, "An empty answer".
#[tokio::test]
async fn analytics_empty_says_why() {
    let db = world().await;
    // the first week has ended
    started(&db, D - 30).await;
    let q = query(&db).await;
    let empty = async |q: &Query, command: &str, word: Option<&str>| {
        let doc = whole(&db, q, command).await;
        let missing = doc["missing"].get("items").and_then(Value::as_str);
        assert_eq!(missing, word, "{command}");
        let list = if word.is_none() {
            json!([])
        } else {
            Value::Null
        };
        assert_eq!(doc["items"], list, "{command}");
        if command.starts_with("selective") {
            assert_eq!(
                (&doc["authors"], &doc["missing"]["authors"]),
                (&list, &json!(word))
            );
        }
        assert_eq!(doc["next"], Value::Null);
    };
    let nothing = [
        "arrival-spread --month 2026-01",
        "spot-checks --month 2026-01",
        "deletion-compliance --month 2026-01",
        "no-holder-left --month 2026-01",
        "selective-absence --month 2026-01",
        "arrival-spread --kinds 8",
        "deletion-compliance --kinds 8",
        "no-holder-left --kinds 8",
        "selective-absence --kinds 8",
        "spot-checks --relay wss://outside.example.com",
    ];
    for command in nothing {
        empty(&q, command, None).await;
    }
    let not = Some("not_collected");
    for command in ["spot-checks", "deletion-compliance", "selective-absence"] {
        let command = format!("{command} --relay wss://dormant.example.com");
        empty(&q, &command, not).await;
    }
    let off = Collect {
        runs: false,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: Relays::Discovered,
    };
    let census = query_of(&db, off).await;
    for command in nothing {
        empty(&census, command, not).await;
    }
    let skips = |kinds: &[u16]| {
        let skip = |k: &u16| (Selector::Kind(Kind(*k)), Level::Skip);
        let kinds: Vec<_> = kinds.iter().map(skip).collect();
        KindPolicy::new(&kinds, Level::Full).unwrap()
    };
    let q = query_storing(&db, skips(&[8])).await;
    for question in [
        "arrival-spread",
        "deletion-compliance",
        "no-holder-left",
        "selective-absence",
    ] {
        empty(&q, &format!("{question} --kinds 8"), not).await;
        empty(&q, &format!("{question} --kinds 8,9"), None).await;
    }
    // with no request there is no target, of whatever kind
    let q = query_storing(&db, skips(&[5, 62])).await;
    empty(&q, "deletion-compliance --kinds 8", not).await;
    let kept = whole(&db, &q, "deletion-compliance --month 2026-11").await;
    assert_eq!(kept["items"].as_array().unwrap().len(), 4);
    // an event that its author asked to delete has no cause then, so what is missing by itself is not known
    for question in ["no-holder-left", "selective-absence"] {
        let command = format!("{question} --month 2026-11");
        empty(&q, &command, not).await;
        // and no cursor goes on in a list that is not shown
        let one = ask(&db, &q, &command, page(1, None)).await.unwrap();
        assert_eq!((&one["items"], &one["next"]), (&Value::Null, &Value::Null));
    }
}

// Property: the part of a relay URL that can be a token is in no answer to a reader who may not see it: neither in an
// item, in an author cell, in `reach`, nor in a page of one item each, which has the relays in the same order. Two such
// relays of one host stay two items. Source of truth: docs/spec/api.md#access; the relays written here.
#[tokio::test]
async fn secret_paths_are_hidden() {
    let db = world().await;
    let keys = [
        "0123456789abcdef0123456789abcdef",
        "fedcba9876543210fedcba9876543210",
    ];
    for (id, key) in (8..).zip(keys) {
        let relay =
            format!("{id}, 'wss://paid.example.com/{key}', 'clearnet', 1, 1, now64(3), 'test'");
        let columns = "id, url, network, host, secret_path, discovered_at, discovered_source";
        insert(&db, "relays", columns, &[&relay]).await;
        for sql in [
            format!("id_checks VALUES ({id}, 202611, 'announced', {D}, 18, 2, 1)"),
            format!("deletion_compliance VALUES (202611, {id}, 1, 5, 0, 1, 2, {D})"),
            format!("selective_absence VALUES (202611, {id}, 1, 1000, 20, 0, 900, {D})"),
            format!(
                "selective_absence_author VALUES (202611, {id}, unhex(repeat('dd', 32)), 1, 20, 5, 20, 0, 20, {D})"
            ),
            format!("relay_reach VALUES ({id}, {D}, 86000, 400, 0, 0, 6, [80, 90], [120])"),
            format!(
                "holder_month VALUES ('2026-11-01', 'no_other_country', 'relay:{id}', 0, 1, 1, 1, {D})"
            ),
        ] {
            run(&db, &format!("INSERT INTO {sql}")).await;
        }
    }
    let q = query(&db).await;
    let reader = q.hiding_paths();
    for command in [
        "spot-checks",
        "deletion-compliance",
        "selective-absence",
        "relay-reach",
        "one-group --by country",
    ] {
        let all = whole(&db, &q, command).await.to_string();
        assert!(keys.iter().all(|key| all.contains(key)), "{command}: {all}");
        let shown = whole(&db, &reader, command).await;
        let text = shown.to_string();
        assert!(
            !keys.iter().any(|key| text.contains(key)),
            "{command}: {text}"
        );
        let field = if command.starts_with("one-group") {
            "name"
        } else {
            "relay"
        };
        let hidden = |i: &&Value| i[field] == "wss://paid.example.com/…";
        let items = shown["items"].as_array().unwrap();
        assert_eq!(items.iter().filter(hidden).count(), 2, "{command}: {text}");
        let pages = walk(&db, &reader, command, 1).await;
        let list = |p: &Value| p["items"].as_array().unwrap().clone();
        let walked: Vec<Value> = pages.iter().flat_map(list).collect();
        assert_eq!(&walked, items, "{command}");
        assert!(
            !json!(pages).to_string().contains(&keys[0][..12]),
            "{command}"
        );
    }
}

// Property: with `author_share` 0 the answer names each author whose share is known, and leaves out one of whom no event
// was audited and none refused: the job writes such a cell beside others of the item, and it has no share to compare.
// Source of truth: docs/spec/statistics.md#selective-absence; the cells written here.
#[tokio::test]
async fn an_author_that_nobody_audited_does_not_stand_out() {
    let db = world().await;
    insert(
        &db,
        "selective_absence",
        "month, relay, kind, expected, refused_or_never, removed, audited, as_of",
        &["202611, 3, 1, 500, 5, 0, 30, 20796"],
    )
    .await;
    let (unknown, refused, kept) = ("ab".repeat(32), "cd".repeat(32), "ef".repeat(32));
    let cell = |author: &str, counts: &str| {
        format!("202611, 3, unhex('{author}'), 1, 25, 6, {counts}, 20796")
    };
    insert(
        &db,
        "selective_absence_author",
        "month, relay, author, kind, expected, days, refused_or_never, removed, audited, as_of",
        &[
            &cell(&unknown, "0, 0, 0"),
            &cell(&refused, "5, 0, 0"),
            &cell(&kept, "0, 0, 25"),
        ],
    )
    .await;
    let command = "selective-absence --month 2026-11 --kinds 1 --author-share 0";
    let doc = whole(&db, &query(&db).await, command).await;
    let of_c = doc["authors"].as_array().unwrap().iter();
    let of_c: Vec<_> = of_c.filter(|cell| cell["relay"] == C).collect();
    let shares: Vec<_> = of_c
        .iter()
        .map(|c| (&c["author"], &c["missing_share"]))
        .collect();
    assert_eq!(
        shares,
        [(&json!(refused), &json!(0.2)), (&json!(kept), &json!(0.0))]
    );
    assert_eq!(item(&doc, "2026-11", C, 1)["authors_standing_out"], 2);
}
