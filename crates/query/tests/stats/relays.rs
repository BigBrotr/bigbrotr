//! `stats relay-census` and `stats one-group`: how many relays there are, and the events that relays with something in
//! common hold alone (docs/spec/statistics.md#relay-census-day, #holder-month).

use super::*;

/// An operator that states its key on two relays.
const OPERATOR: &str = "abababababababababababababababababababababababababababababababab";

/// The relays of the days 2026-12-08 and 2026-12-09, and of 2026-11-09, the day before the last 30; the holders of
/// 2026-10 and 2026-11.
pub(super) async fn fill(db: &TempDb) {
    let of_operator = format!("20796, 'answered', 'operator', '{OPERATOR}', 2, 4, 2, 0");
    insert(
        db,
        "relay_census_day",
        "day, scope, dim, value, relays, counted, addresses, addresses_cdn",
        &[
            "20766, 'answered', 'all', '', 2, 2, 2, 0",
            "20795, 'answered', 'all', '', 4, 4, 3, 0",
            "20796, 'answered', 'all', '', 5, 5, 3, 1",
            "20796, 'known', 'all', '', 6, 6, 4, 1",
            "20795, 'answered', 'software', 'strfry', 3, 3, 3, 0",
            // two of the same number, and one relay with no NIP-11 document
            "20796, 'answered', 'software', 'nostream', 1, 4, 1, 0",
            "20796, 'answered', 'software', 'khatru', 1, 4, 0, 1",
            "20796, 'answered', 'software', 'strfry', 2, 4, 2, 0",
            "20796, 'known', 'software', 'strfry', 3, 5, 3, 0",
            "20796, 'answered', 'operator', '', 2, 4, 2, 0",
            &of_operator,
            // each of the four documents says nothing of what the relay asks for
            "20796, 'answered', 'retention_declared', 'no', 4, 4, 3, 1",
            // a day whose every dim but one has a relay
            "20796, 'known', 'cdn', 'cloudflare', 0, 0, 0, 0",
        ],
    )
    .await;
    insert(db, "hosts", "id, name", &["1, 'example.com'"]).await;
    october(db, FIRST).await;
    insert(
        db,
        "holder_month",
        "month, dim, key, position, events, notes, on_one_relay, as_of",
        &[
            "'2026-11-01', 'rank', '1', 1, 25, 0, 0, 20796",
            "'2026-11-01', 'rank', '2', 2, 14, 0, 0, 20796",
            "'2026-11-01', 'cover', '1', 1, 25, 15, 10, 20796",
            "'2026-11-01', 'cover', '2', 2, 7, 5, 5, 20796",
            // the only host of the relays, and no other
            "'2026-11-01', 'no_other_host', '1', 0, 32, 20, 15, 20796",
            "'2026-11-01', 'no_other_network', 'clearnet', 0, 32, 20, 15, 20796",
            // the country of the relay 3 is not known
            "'2026-11-01', 'no_other_country', 'DE', 0, 12, 10, 6, 20796",
            "'2026-11-01', 'no_other_country', 'cdn:cloudflare', 0, 2, 1, 0, 20796",
            "'2026-11-01', 'no_other_country', 'relay:3', 0, 2, 2, 2, 20796",
            "'2026-11-01', 'no_other_software', 'strfry', 0, 8, 5, 3, 20796",
            // the census had no database of the networks
            "'2026-11-01', 'no_other_asn', 'relay:3', 0, 2, 2, 2, 20796",
        ],
    )
    .await;
}

/// The holders of 2026-10, counted on the insert day `day`.
async fn october(db: &TempDb, day: u16) {
    let row = |dim: &str, key: &str, counts: &str| {
        format!("'2026-10-01', '{dim}', '{key}', 0, {counts}, {day}")
    };
    let rows = [
        row("cover", "1", "4, 4, 1"),
        row("cover", "2", "1, 1, 1"),
        row("no_other_country", "DE", "5, 5, 2"),
    ];
    let columns = "month, dim, key, position, events, notes, on_one_relay, as_of";
    let rows = rows.each_ref().map(String::as_str);
    insert(db, "holder_month", columns, &rows).await;
}

/// The monthly job counts 2026-10 again on the insert day `day`.
pub(super) async fn run_again(db: &TempDb, day: u16) {
    run(db, "ALTER TABLE holder_month DROP PARTITION '2026-10-01'").await;
    close(db, &["holder_month"], day).await;
    october(db, day).await;
}

const COUNTED: [&str; 5] = ["day", "value", "relays", "counted", "share"];

// Property: with no parameter an item is a day, the oldest of the last 30 first, with the relays that answered; `by` gives
// one item for each value, the most relays first and equal ones by the value; `scope` counts every known relay. The keys
// that one relay each states stand under no value; the share is null where the fact is known of no relay. A list is empty
// only when a check or a document says that no relay has a value: a fact that is known of no relay of the days has its
// word. Source of truth: the rows by hand and docs/spec/statistics.md#not-known.
#[tokio::test]
async fn relays_of_each_day() {
    let db = world().await;
    let q = query(&db).await;
    let doc = whole(&db, &q, "relay-census").await;
    assert_eq!(doc["params"], json!({"by": "all", "scope": "answered"}));
    assert_eq!(
        items(&doc, &COUNTED),
        json!([
            ["2026-12-08", null, 4, 4, 1.0],
            ["2026-12-09", null, 5, 5, 1.0]
        ])
    );
    assert_eq!(
        items(&doc, &["addresses", "addresses_cdn"]),
        json!([[3, 0], [3, 1]])
    );
    let cite = doc["cite"].as_str().unwrap();
    assert!(
        cite.contains(" 2026-11-10..2026-12-09") && cite.contains(" · by all · scope answered · "),
        "{cite}"
    );
    let month = whole(&db, &q, "relay-census --month 2026-11").await;
    assert_eq!(
        items(&month, &["day", "relays"]),
        json!([["2026-11-09", 2]])
    );

    let software = whole(&db, &q, "relay-census --by software").await;
    assert_eq!(
        items(&software, &COUNTED),
        json!([
            ["2026-12-08", "strfry", 3, 3, 1.0],
            ["2026-12-09", "strfry", 2, 4, 0.5],
            ["2026-12-09", "khatru", 1, 4, 0.25],
            ["2026-12-09", "nostream", 1, 4, 0.25],
        ])
    );
    let known = whole(&db, &q, "relay-census --by software --scope known").await;
    assert_eq!(
        items(&known, &COUNTED),
        json!([["2026-12-09", "strfry", 3, 5, 0.6]])
    );
    let operators = whole(&db, &q, "relay-census --by operator").await;
    assert_eq!(
        items(&operators, &COUNTED),
        json!([
            ["2026-12-09", null, 2, 4, 0.5],
            ["2026-12-09", OPERATOR, 2, 4, 0.5]
        ])
    );
    let none = whole(&db, &q, "relay-census --by cdn --scope known").await;
    assert_eq!(items(&none, &["relays", "share"]), json!([[0, null]]));
    // no relay is behind a CDN, and no document asks for a thing
    for by in ["cdn", "requires"] {
        let none = whole(&db, &q, &format!("relay-census --by {by}")).await;
        assert_eq!(
            (&none["items"], &none["missing"]),
            (&json!([]), &json!({})),
            "{by}"
        );
    }
    // no database of the places, no check, no probe
    for (by, word) in [
        ("country", "not_measured"),
        ("nip_tested", "not_measured"),
        ("write", "not_tested"),
    ] {
        let unknown = whole(&db, &q, &format!("relay-census --by {by}")).await;
        assert_eq!(
            (&unknown["items"], &unknown["missing"]),
            (&Value::Null, &json!({"items": word})),
            "{by}"
        );
    }
}

const HELD: [&str; 8] = [
    "month",
    "by",
    "name",
    "events",
    "notes",
    "on_one_relay",
    "not_known",
    "of_events",
];

// Property: with no parameter an item is a month and a property, in the order of the list, also one with no such event;
// the share is of the events of the month with a holder, each once. With `by` an item is one group, the most events
// first: a host by its name, a relay of which the property is not known by its URL and among `not_known`. A property
// that the census knew of no relay has no number and no group, and says so; one that it knew has a 0. Source of truth:
// the rows by hand and docs/spec/statistics.md#not-known.
#[tokio::test]
async fn events_in_one_group() {
    let db = world().await;
    let q = query(&db).await;
    let doc = whole(&db, &q, "one-group --month 2026-11").await;
    assert_eq!(doc["params"], json!({}));
    assert_eq!(
        items(&doc, &HELD),
        json!([
            ["2026-11", "host", null, 32, 20, 15, 0, 32],
            ["2026-11", "address", null, 0, 0, 0, 0, 32],
            ["2026-11", "asn", null, null, null, 2, 2, 32],
            ["2026-11", "country", null, 16, 13, 8, 2, 32],
            ["2026-11", "network", null, 32, 20, 15, 0, 32],
            ["2026-11", "operator", null, 0, 0, 0, 0, 32],
            ["2026-11", "software", null, 8, 5, 3, 0, 32],
        ])
    );
    assert_eq!(
        items(&doc, &["share"]),
        json!([[1.0], [0.0], [null], [0.5], [1.0], [0.0], [0.25]])
    );
    let not = "not_measured";
    assert_eq!(
        doc["items"][2]["missing"],
        json!({"events": not, "notes": not, "share": not})
    );
    assert_eq!(doc["items"][1]["missing"], json!({}));
    assert_eq!(rows(&doc["coverage"], &["month"]), json!([["2026-11"]]));

    let countries = whole(&db, &q, "one-group --by country").await;
    assert_eq!(countries["params"], json!({"by": "country"}));
    let mut groups = items(&countries, &HELD).as_array().unwrap().clone();
    // two groups of two events: in the order of the page, whichever it is
    groups[2..].sort_by_key(|group| group[2].to_string());
    assert_eq!(
        json!(groups),
        json!([
            ["2026-10", "country", "DE", 5, 5, 2, 0, 5],
            ["2026-11", "country", "DE", 12, 10, 6, 0, 32],
            ["2026-11", "country", "cdn:cloudflare", 2, 1, 0, 0, 32],
            ["2026-11", "country", C, 2, 2, 2, 2, 32],
        ])
    );
    let hosts = whole(&db, &q, "one-group --month 2026-11 --by host").await;
    assert_eq!(
        items(&hosts, &["name", "events"]),
        json!([["example.com", 32]])
    );
    let addresses = whole(&db, &q, "one-group --by address").await;
    assert_eq!(
        (&addresses["items"], &addresses["missing"]),
        (&json!([]), &json!({}))
    );
    let networks = whole(&db, &q, "one-group --by asn").await;
    assert_eq!(
        (&networks["items"], &networks["missing"]),
        (&Value::Null, &json!({"items": "not_measured"}))
    );
    assert_eq!(networks["next"], Value::Null);

    // with kind 1 at `skip` a group with no note has no number of them, and the notes that are stored stand
    let skipped = KindPolicy::new(&[(Selector::Kind(Kind(1)), Level::Skip)], Level::Full).unwrap();
    let q = query_storing(&db, skipped).await;
    let doc = whole(&db, &q, "one-group --month 2026-11").await;
    let notes = items(&doc, &["notes"]);
    assert_eq!(
        notes,
        json!([[20], [null], [null], [13], [20], [null], [5]])
    );
    let of = |n: usize| doc["items"][n]["missing"].clone();
    assert_eq!(of(1), json!({"notes": "not_collected"}));
    assert_eq!(
        of(2),
        json!({"events": not, "notes": "not_collected", "share": not})
    );
}
