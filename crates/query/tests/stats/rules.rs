//! What the numbers of a statistics document say of each other (docs/spec/statistics.md#v08, #relay-reach, #zap-month): each
//! answer of these tests is held against it, and a reader of a document does not count again.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

/// What names an item among those of its page.
const KEYS: [&str; 9] = [
    "month",
    "relay",
    "author",
    "kind",
    "k_band",
    "by",
    "name",
    "target_type",
    "target",
];

/// The questions with a rule here.
const HELD: [&str; 8] = [
    "arrival_spread",
    "deletion_compliance",
    "no_holder_left",
    "one_group",
    "relay_reach",
    "selective_absence",
    "spot_checks",
    "zaps",
];

type Item = Map<String, Value>;

fn items<'d>(doc: &'d Value, field: &str) -> impl Iterator<Item = &'d Item> {
    let items = doc[field].as_array().into_iter().flatten();
    items.map(|item| item.as_object().unwrap())
}

/// A count; one that is null counts as none.
fn n(item: &Item, field: &str) -> u64 {
    match &item[field] {
        Value::Null => 0,
        count => count.as_u64().unwrap(),
    }
}

/// `share` is `part / whole`, and null where `is_known` says that there is none.
fn is_share(share: &Value, part: u64, whole: u64, is_known: bool) -> bool {
    if !is_known || whole == 0 {
        return share.is_null();
    }
    let count = |n: u64| f64::from(u32::try_from(n).unwrap());
    let of = share.as_f64().unwrap();
    (of * count(whole) - count(part)).abs() < 1e-6 * count(whole)
}

/// `missing` of an item names `field` exactly where it is null.
fn is_named(item: &Item, field: &str, word: &str) -> bool {
    let given = item["missing"].get(field);
    given.is_some() == item[field].is_null() && given.is_none_or(|given| given == word)
}

/// The counts of an item of `selective-absence`, or of one of its author cells.
fn absence(item: &Item) -> bool {
    let (expected, refused) = (n(item, "expected"), n(item, "refused_or_never"));
    let (removed, audited) = (n(item, "removed"), n(item, "audited"));
    let is_known = audited > 0 || expected == 0;
    let is_said = is_known || refused > 0;
    // a cell of an author has no such number of its own
    let mut whole = ["refused_or_never", "authors_standing_out"].into_iter();
    whole.all(|field| item.get(field).is_none_or(|n| n.is_null() != is_said))
        && refused + removed <= expected
        && removed <= audited
        && audited <= expected
        && item["removed"].is_null() != is_known
        && is_share(&item["missing_share"], refused + removed, expected, is_said)
}

/// Two items of one page are not of one thing. Relays with a hidden path look alike and stay apart.
fn are_apart<'d>(items: impl Iterator<Item = &'d Item>) -> bool {
    let is_hidden = |item: &Item| {
        let mut names = ["relay", "name"]
            .into_iter()
            .filter_map(|of| item.get(of)?.as_str());
        names.any(|name| name.ends_with("/…"))
    };
    let mut keys = BTreeSet::new();
    items
        .filter(|item| !is_hidden(item))
        .map(|item| KEYS.map(|key| item.get(key).map(Value::to_string)))
        .all(|key| keys.insert(key))
}

fn fits(question: &str, params: &Value, item: &Item) -> bool {
    match question {
        "arrival_spread" => {
            let buckets = item["buckets"].as_array().unwrap();
            let from = |bucket: &Value| bucket["from_ms"].as_u64().unwrap();
            let events = buckets.iter().map(|b| b["events"].as_u64().unwrap());
            let ranks = ["p50_ms", "p95_ms", "max_ms"].map(|rank| from(&item[rank]));
            n(item, "events") > 0
                && events.sum::<u64>() == n(item, "events")
                && buckets.is_sorted_by_key(from)
                && ranks.is_sorted()
                && buckets.last().map(from) == Some(ranks[2])
        }
        "deletion_compliance" => {
            let classes = ["still_served", "still_announced", "removed", "unknown"];
            classes.map(|class| n(item, class)).iter().sum::<u64>() == n(item, "told")
                && is_named(item, "still_served", "not_measured")
        }
        "no_holder_left" => {
            let apart = ["none_left", "caused", "not_audited"];
            apart.map(|set| n(item, set)).iter().sum::<u64>() <= n(item, "events")
        }
        "one_group" => {
            let of = n(item, "of_events");
            n(item, "events") <= of
                && n(item, "notes") <= n(item, "events")
                && is_named(item, "events", "not_measured")
                && is_share(
                    &item["share"],
                    n(item, "events"),
                    of,
                    !item["events"].is_null(),
                )
        }
        "relay_reach" => {
            let (up, down) = (n(item, "reachable_s"), n(item, "unreachable_s"));
            let is_measured = n(item, "checks") >= params["min_checks"].as_u64().unwrap();
            is_share(&item["reachable_share"], up, up + down, is_measured)
        }
        "selective_absence" => {
            absence(item) && is_named(item, "removed", "not_audited") && {
                let states_none = item["stated_limit"].as_object().is_some_and(|limit| {
                    limit
                        .values()
                        .all(|of| of == &Value::from(false) || of == &Value::from(0))
                });
                !states_none
            }
        }
        "spot_checks" => {
            let least = params["min_answers"].as_u64().unwrap();
            let claims = [
                ("announced", "not_served", "not_served_share"),
                ("claimed_absent", "served", "served_share"),
            ];
            claims.into_iter().all(|(claim, part, share)| {
                let of = item[claim].as_object().unwrap();
                let all = n(of, "served") + n(of, "not_served");
                is_share(&of[share], n(of, part), all, all >= least)
            })
        }
        "zaps" => {
            let has_numbers = !item["receipts"].is_null();
            let median = item["p50_msat"].as_u64();
            let names_all = item["missing"].as_object().unwrap().len() == 8;
            let is_whole = item["target"].is_null() == item["target_type"].is_null();
            if has_numbers {
                item["missing"] == Value::Object(Map::new())
                    && is_whole
                    && median.is_some() == (n(item, "receipts") > 0)
                    && median.is_none_or(|median| median <= n(item, "msat"))
            } else {
                n(item, "unknown") > 0 && names_all && median.is_none()
            }
        }
        _ => true,
    }
}

/// The numbers of `doc` fit together, no two of its items are of one thing, and none is of a month that is not recorded.
pub(super) fn hold(doc: &Value) {
    let format = doc["format"].as_str().unwrap();
    let question = format.trim_start_matches("bigbrotr.stats.");
    let question = question.trim_end_matches("/1");
    let off = doc.get("not_recorded").and_then(Value::as_array);
    for item in items(doc, "items") {
        let month = item.get("month");
        assert!(
            month.is_none_or(|month| off.is_none_or(|off| !off.contains(month))),
            "{question}: a month not recorded: {item:?}"
        );
        assert!(fits(question, &doc["params"], item), "{question}: {item:?}");
    }
    if HELD.contains(&question) {
        assert!(
            are_apart(items(doc, "items")),
            "{question}: an item twice: {doc}"
        );
        for cell in items(doc, "authors") {
            let is_of_days = (1..=n(cell, "expected")).contains(&n(cell, "days"));
            assert!(absence(cell) && is_of_days, "{question}: {cell:?}");
        }
        assert!(are_apart(items(doc, "authors")), "{question}: a cell twice");
    }
    if question == "zaps" {
        let is_of_month = |item: &Item| item["target_type"].is_null() && item["target"].is_null();
        let mut of_months = items(doc, "items").map(is_of_month);
        let first = of_months.next();
        assert!(of_months.all(|of| Some(of) == first), "zaps: {doc}");
    }
}
