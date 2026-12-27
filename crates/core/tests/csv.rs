//! The CSV form of a list (docs/spec/api.md#res-stats, "As a file, and against another period") against the documents of
//! api.md in `tests/golden/`.

#![allow(clippy::unwrap_used, clippy::panic)]

use bigbrotr_core::csv::Items;
use bigbrotr_core::doc::{
    ArrivalSpreadDoc, AuthorVolumeDoc, AuthorsDoc, CitedDoc, DeletionComplianceDoc, DeletionsDoc,
    NoHolderLeftDoc, OneGroupDoc, OverlapDoc, RelayCensusDoc, RelayReachDoc, RelaysDoc,
    ReplicationDoc, SelectiveAbsenceDoc, SpotChecksDoc, StatsDelayDoc, StatsEventsDoc,
    StatsSummaryDoc, ZapTarget, Zaps, ZapsDoc,
};
use schemars::JsonSchema;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn golden(name: &str) -> Value {
    let path = format!("{}/tests/golden/{name}-1.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// The rows of a CSV text, each cell with whether it was quoted: the grammar of RFC 4180, read by hand.
fn parsed(csv: &str) -> Vec<Vec<(String, bool)>> {
    let (mut rows, mut row, mut cell) = (Vec::new(), Vec::new(), (String::new(), false));
    let mut chars = csv.chars().peekable();
    let mut inside = false;
    while let Some(c) = chars.next() {
        match c {
            '"' if inside && chars.peek() == Some(&'"') => {
                cell.0.push('"');
                chars.next();
            }
            '"' => {
                inside = !inside;
                cell.1 = true;
            }
            ',' if !inside => row.push(std::mem::take(&mut cell)),
            '\r' if !inside => {
                assert_eq!(chars.next(), Some('\n'));
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
            }
            c => cell.0.push(c),
        }
    }
    assert!(!inside && row.is_empty() && cell.0.is_empty(), "{csv}");
    rows
}

/// The value of a cell, the leading `'` of a text that a spreadsheet would run taken off.
fn value((cell, quoted): &(String, bool), like: &Value) -> Value {
    match like {
        Value::Array(_) | Value::Object(_) => serde_json::from_str(cell).unwrap(),
        _ if !quoted && cell.is_empty() => Value::Null,
        _ if !quoted => serde_json::from_str(cell).unwrap(),
        _ => match cell.strip_prefix('\'') {
            Some(rest) if rest.starts_with(['=', '+', '-', '@', '\t', '\r']) => rest.into(),
            _ => cell.as_str().into(),
        },
    }
}

/// The names and the values of `item`, a field of an object by its path: in the order of the text of the JSON, which is
/// the order of the type.
fn leaves(item: &Value, path: &str, out: &mut Vec<(String, Value)>) {
    match item {
        Value::Object(fields) if !path.ends_with("missing") => {
            for (key, value) in fields {
                let path = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                leaves(value, &path, out);
            }
        }
        value => out.push((path.to_owned(), value.clone())),
    }
}

fn check<D: Serialize + DeserializeOwned + JsonSchema>(name: &str, page: &Value) {
    let doc: D = serde_json::from_value(page.clone()).unwrap();
    let file = Items::of(&doc).unwrap();
    let text = file.header() + &file.rows(&doc).unwrap().0;
    let rows = parsed(&text);
    let written: Value = serde_json::from_str(&serde_json::to_string(&doc).unwrap()).unwrap();
    let items = written["items"].as_array().unwrap();
    assert_eq!(rows.len(), items.len() + 1, "{name}: {text}");
    let header: Vec<&str> = rows[0].iter().map(|(cell, _)| cell.as_str()).collect();
    for (row, item) in rows[1..].iter().zip(items) {
        let mut want = Vec::new();
        leaves(item, "", &mut want);
        for (field, want) in &want {
            let columns = header.iter().enumerate().filter(|(_, h)| *h == field);
            let columns: Vec<usize> = columns.map(|(i, _)| i).collect();
            match columns[..] {
                [i] => assert_eq!(value(&row[i], want), *want, "{name} {field}"),
                // an object that is null: each of its columns is empty
                _ => {
                    assert!(want.is_null(), "{name}: {field} is no column of {header:?}");
                    let of_it = header
                        .iter()
                        .zip(row)
                        .filter(|(h, _)| h.starts_with(&format!("{field}.")));
                    let of_it: Vec<_> = of_it.collect();
                    assert!(!of_it.is_empty(), "{name} {field}");
                    assert!(
                        of_it
                            .iter()
                            .all(|(_, cell)| **cell == (String::new(), false)),
                        "{name} {field}"
                    );
                }
            }
        }
    }
    // The order of the item: that of the text of its JSON.
    let json = serde_json::to_string(&doc).unwrap();
    let from = json.find("\"items\":").unwrap();
    let tops: Vec<&str> = header
        .iter()
        .map(|h| h.split('.').next().unwrap())
        .collect();
    let places: Vec<usize> = tops
        .iter()
        .map(|top| from + json[from..].find(&format!("\"{top}\":")).unwrap())
        .collect();
    assert!(places.is_sorted(), "{name}: {header:?}");
}

// Property: a file has one row per item of the JSON page, with the values of its fields under their names, a field of an
// object under its path, in the order of the item; `null` is an empty cell and an empty text is `""`; a list is its
// JSON text. Source of truth: the JSON of the same document, and RFC 4180, read by the parser above.
#[test]
fn equals_json() {
    check::<StatsEventsDoc>("stats.events", &golden("stats.events"));
    check::<ReplicationDoc>("stats.replication", &golden("stats.replication"));
    check::<AuthorsDoc>("stats.authors", &golden("stats.authors"));
    check::<AuthorVolumeDoc>("stats.author_volume", &golden("stats.author_volume"));
    check::<CitedDoc>("stats.cited", &golden("stats.cited"));
    check::<StatsDelayDoc>("stats.delay", &golden("stats.delay"));
    let mut families = golden("stats.events");
    families["params"]["by"] = "family".into();
    for item in families["items"].as_array_mut().unwrap() {
        for key in ["kind", "name", "nip"] {
            item.as_object_mut().unwrap().remove(key);
        }
    }
    check::<StatsEventsDoc>("stats.events by family", &families);
    check::<StatsEventsDoc>("stats.events compared", &compared());
    check::<DeletionsDoc>("stats.deletions", &golden("stats.deletions"));
    check::<OverlapDoc>("stats.overlap", &golden("stats.overlap"));
    check::<StatsSummaryDoc>("stats.summary", &golden("stats.summary"));
    // the first items are of a month that is not recorded, with no value but the month
    check::<ArrivalSpreadDoc>("stats.arrival_spread", &golden("stats.arrival_spread"));
    check::<NoHolderLeftDoc>("stats.no_holder_left", &golden("stats.no_holder_left"));
    check::<SpotChecksDoc>("stats.spot_checks", &golden("stats.spot_checks"));
    let name = "stats.deletion_compliance";
    check::<DeletionComplianceDoc>(name, &golden(name));
    let name = "stats.selective_absence";
    check::<SelectiveAbsenceDoc>(name, &golden(name));
    check::<RelayReachDoc>("stats.relay_reach", &golden("stats.relay_reach"));
    check::<RelayCensusDoc>("stats.relay_census", &golden("stats.relay_census"));
    check::<OneGroupDoc>("stats.one_group", &golden("stats.one_group"));
    check::<ZapsDoc>("stats.zaps", &golden("stats.zaps"));
    // a month with no number first: a cell of each number is empty, and `missing` says why
    let mut zaps = golden("stats.zaps");
    zaps["items"][0] = json!(Zaps::not_measured(
        "2026-10".to_owned(),
        (Some(ZapTarget::Receiver), None),
        2
    ));
    check::<ZapsDoc>("stats.zaps, not known", &zaps);
    let doc: ZapsDoc = serde_json::from_value(zaps).unwrap();
    let (rows, _) = Items::of(&doc).unwrap().rows(&doc).unwrap();
    let first = format!("\"2026-10\",\"p\",{}2,\"{{", ",".repeat(11));
    assert!(rows.starts_with(&first), "{rows}");
    let why = "\"\"receipts\"\":\"\"not_measured\"\"";
    assert_eq!(rows.matches(why).count(), 1, "{rows}");
    let mut relays = golden("relays");
    check::<RelaysDoc>("relays", &relays);
    // stranger text, an empty one, and objects that are null
    let item = &mut relays["items"][0];
    item["software"] = "=HYPERLINK(\"https://evil.example\",\"x\")".into();
    item["version"] = "".into();
    item["last_check_reason"] = "two\r\nlines, \"quoted\"".into();
    for object in ["seen_on_no_other", "removals", "live"] {
        item[object] = Value::Null;
    }
    check::<RelaysDoc>("relays, hostile", &relays);
    let doc: RelaysDoc = serde_json::from_value(relays).unwrap();
    let file = Items::of(&doc).unwrap();
    let (rows, _) = file.rows(&doc).unwrap();
    assert!(
        rows.contains("\"'=HYPERLINK(\"\"https://evil.example\"\",\"\"x\"\")\",\"\","),
        "{rows}"
    );
}

/// The events of three days, each against the day before: the first one has none.
fn compared() -> Value {
    let mut doc = golden("stats.events");
    doc["params"]["compare"] = "previous".into();
    for (n, item) in (0_u64..).zip(doc["items"].as_array_mut().unwrap()) {
        let then = json!({ "start": "2026-11-27", "events": n * 100, "received_bytes": n });
        item["compared"] = if n == 0 { Value::Null } else { then };
        item["change"] = if n == 0 { Value::Null } else { json!(-0.125) };
        item["coverage_changed"] = (n == 2).into();
    }
    doc
}

// Property: a page with no item is its header alone, the same header as with items. Source of truth: the names of the
// fields in docs/spec/api.md#res-stats, written by hand.
#[test]
fn header_of_no_item() {
    let mut page = golden("stats.events");
    page["items"] = json!([]);
    let doc: StatsEventsDoc = serde_json::from_value(page).unwrap();
    let file = Items::of(&doc).unwrap();
    assert_eq!(
        file.header(),
        "\"start\",\"kind\",\"name\",\"nip\",\"family\",\"events\",\"received_bytes\"\r\n"
    );
    assert_eq!(file.rows(&doc).unwrap(), (String::new(), 0));
    let mut page = compared();
    page["items"] = json!([]);
    let none: StatsEventsDoc = serde_json::from_value(page).unwrap();
    let against = file.header().replace("\r\n", "")
        + ",\"compared.start\",\"compared.events\",\"compared.received_bytes\",\"change\",\"coverage_changed\"\r\n";
    assert_eq!(Items::of(&none).unwrap().header(), against);
    let some: StatsEventsDoc = serde_json::from_value(compared()).unwrap();
    assert_eq!(Items::of(&some).unwrap().header(), against);
    // the first page of the months of a walk: none stands against another one, and one of a later page can
    let mut page = compared();
    page["params"]["period"] = "month".into();
    for item in page["items"].as_array_mut().unwrap() {
        (item["disk_bytes"], item["compared"]) = (7.into(), Value::Null);
    }
    let months: StatsEventsDoc = serde_json::from_value(page).unwrap();
    let header = Items::of(&months).unwrap().header();
    let end =
        "\"compared.received_bytes\",\"compared.disk_bytes\",\"change\",\"coverage_changed\"\r\n";
    assert!(header.ends_with(end), "{header}");
    let whole: StatsEventsDoc = serde_json::from_value(golden("stats.events")).unwrap();
    assert_eq!(Items::of(&whole).unwrap(), file);
    let (first, n) = file.rows(&whole).unwrap();
    assert_eq!(n, 3);
    assert!(
        first.starts_with(
            "\"2026-11-28\",1,\"short text note\",\"10\",\"note\",502118,141204410\r\n"
        ),
        "{first}"
    );
}
