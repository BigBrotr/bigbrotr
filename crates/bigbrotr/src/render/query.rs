//! The text of `query` (docs/spec/cli.md#author-coverage-query): a page of `bigbrotr.events/1`, and `bigbrotr.count/1`.
//! The content is stranger text: it passes `inert`, one line for an event.

use std::collections::HashSet;
use std::fmt::Write;

use bigbrotr_core::doc::{
    CountDoc, CountGroup, EventsDoc, GroupBy, KindRange, Missing, thousands, without_tags,
};
use bigbrotr_core::time::{AFTER_9999, created};

use super::event::{content, npub, short as short_id};
use super::facts::{Fact, cite, missing};
use super::form::{Columns, DASH, Listing, age, count as number, or_dash, second, table, word};
use super::inert::{inert, inert_line};
use super::screen::{WIDTH, words};
use crate::cli::Style;

/// One row per event: its id, which `event` takes, and its author, by arrival the time at which it arrived here, and with
/// `--with relays` the number of its relays; `--quiet` prints the ids alone. A page of a filter with ids or coordinates
/// ends with how many of them are not stored: `--json` names them. `limit`: of the page.
pub(crate) fn events(doc: &EventsDoc, limit: u16, style: &Style, listing: &mut Listing) -> String {
    let mut s = String::new();
    let items = doc.items.as_deref().unwrap_or_default();
    if style.quiet {
        for item in items {
            let _ = writeln!(s, "{}", inert(&item.event.id));
        }
        return s;
    }
    let by_arrival = items.iter().any(|i| i.arrived_ms.is_some());
    let with_relays = items.iter().any(|i| i.relays.is_some());
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|i| {
            let name = |whole: String| if style.tty { short_id(&whole) } else { whole };
            let mut row = vec![name(inert(&i.event.id)), name(npub(&i.event.pubkey))];
            if by_arrival {
                row.push(or_dash(i.arrived_ms, second));
            }
            row.extend([
                created(i.event.created_at),
                i.event.kind.to_string(),
                word(&i.level),
            ]);
            if let Some(relays) = &i.relays {
                row.push(or_dash(relays.as_deref(), |seen| {
                    // a relay has a row for each method
                    let relays: HashSet<&str> = seen.iter().map(|s| s.relay.as_str()).collect();
                    relays.len().to_string()
                }));
            }
            row.push(or_dash(i.event.content.as_deref(), |text| {
                content(text, style)
            }));
            row
        })
        .collect();
    // A page that found no event has no row to align, so the first page with one prints the header.
    if !rows.is_empty() {
        let mut header = vec!["ID", "AUTHOR"];
        if by_arrival {
            header.push("ARRIVED (UTC)");
        }
        let created = header.len();
        header.extend(["CREATED (UTC)", "KIND", "LEVEL"]);
        let (mut right, level) = (vec![created + 1], (created + 2, 96));
        if with_relays {
            right.push(header.len());
            header.push("RELAYS");
        }
        header.push("CONTENT");
        let columns = Columns {
            header: &header,
            right: &right,
            from: if by_arrival {
                &[level, (3, 120)]
            } else {
                &[level]
            },
            cut: Some(header.len() - 1),
        };
        listing.rows(&mut s, style, &columns, &rows);
    }
    if !style.tty || listing.more {
        return s;
    }
    let end = doc.until.filter(|_| !items.is_empty() && !by_arrival);
    let end = end.map(created);
    if let Some(end) = end.filter(|end| end != AFTER_9999) {
        let _ = writeln!(s, "newest first, from {end} UTC back");
    }
    if let Some(why) = no_list(doc) {
        for line in words(&format!("{DASH}  {why}"), WIDTH) {
            let _ = writeln!(s, "{line}");
        }
    } else if let Some(short) = short(doc, limit) {
        for line in words(&short, WIDTH) {
            let _ = writeln!(s, "{line}");
        }
    } else if listing.first() && doc.page.next.is_some() {
        let _ = writeln!(s, "no events in this part of the walk; it goes on");
    } else if listing.first() {
        let _ = writeln!(s, "no events");
    } else if !doc.skipped_kinds.is_empty() {
        let _ = writeln!(s, "not stored: {}", skipped(&doc.skipped_kinds));
    }
    for line in missed(doc).iter().flat_map(|why| words(why, WIDTH)) {
        let _ = writeln!(s, "{line}");
    }
    if let Some(searched) = searched(doc) {
        let _ = writeln!(s, "{searched}");
    }
    if let Some(absent) = doc.not_found.as_deref().filter(|ids| !ids.is_empty()) {
        // A coordinate has a `:`, an id is hex.
        let addresses = absent.iter().filter(|name| name.contains(':')).count();
        let counts = [
            (absent.len() - addresses, "ids"),
            (addresses, "coordinates"),
        ];
        let counts: Vec<String> = counts
            .iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, what)| format!("{n} {what}"))
            .collect();
        let _ = writeln!(s, "not found: {}", counts.join(", "));
    }
    if let Some(behind) = doc.behind_ms.filter(|ms| *ms > 0) {
        let _ = writeln!(
            s,
            "behind: {} of arrivals; for a whole copy: bigbrotr export",
            age(behind)
        );
    }
    listing.next(&mut s, style, doc.page.next.as_ref());
    s
}

/// What a pipe says beside a page with no event.
pub(crate) fn no_event(doc: &EventsDoc) -> String {
    match doc.items {
        None => format!(
            "no kind of this filter is stored ({})",
            skipped(&doc.skipped_kinds)
        ),
        Some(_) => "no event matches".to_owned(),
    }
}

/// What a list of the newest events leaves out: the events dated after its `end`, counted in `doc`, and how to see them,
/// in the lines of a terminal. `None` without one.
pub(crate) fn later(doc: &CountDoc, end: u64, style: &Style) -> Option<String> {
    let n = doc.count.filter(|n| *n > 0)?;
    let (events, them) = if n == 1 {
        ("event is", "it")
    } else {
        ("events are", "them")
    };
    let said = format!(
        "{}{} {events} dated later than {} UTC, where this list ends; --since {} --until {} shows {them}",
        at_least(doc),
        thousands(n),
        created(end),
        end.saturating_add(1),
        u64::MAX
    );
    Some(match style.tty {
        true => words(&said, WIDTH).join("\n"),
        false => said,
    })
}

/// From when on a search read the events, while its index is built; `None` for a page that read its whole range.
pub(crate) fn searched(doc: &EventsDoc) -> Option<String> {
    let from = created(doc.searched_from?);
    Some(format!(
        "searched from {from} UTC on: the index of the older months is being built"
    ))
}

/// What a page says that its budget ended before it had `limit` events; `None` for any other page.
pub(crate) fn short(doc: &EventsDoc, limit: u16) -> Option<String> {
    let n = doc.items.as_ref().map_or(0, Vec::len);
    let to = doc.read_to.filter(|_| n < usize::from(limit))?;
    let to = created(to);
    let read = if n == 0 { "no events" } else { "read" };
    let faster = doc.fix.iter().flatten().map(String::as_str);
    let faster = faster.collect::<Vec<_>>().join(", ");
    let faster = match faster.is_empty() {
        true => faster,
        false => format!("; to get there in fewer requests: {faster}"),
    };
    Some(format!(
        "{read} down to {to}, where the budget of the request ended; the walk goes on{faster}"
    ))
}

/// The number, and on a terminal what stands behind it (`CountDoc::said`) and the line to cite it with. With `--by` one
/// row per group; a pipe and `--quiet` have the rows alone.
pub(crate) fn count(doc: &CountDoc, style: &Style) -> String {
    let n = or_dash(doc.count, |n| number(style, n));
    let groups = doc.items.iter().flatten();
    let rows: Vec<Vec<String>> = groups.map(|group| group_cells(group, style)).collect();
    let mut s = String::new();
    if !rows.is_empty() {
        let is_of_kinds = matches!(doc.by, Some(GroupBy::Kind));
        let columns = Columns {
            header: &[if is_of_kinds { "KIND" } else { "FROM (UTC)" }, "EVENTS"],
            right: if is_of_kinds { &[0, 1] } else { &[1] },
            from: &[],
            cut: None,
        };
        table(&mut s, style, "", &columns, &rows);
    }
    if !style.tty || style.quiet {
        return if doc.by.is_some() && doc.count.is_some() {
            s
        } else {
            format!("{n}\n")
        };
    }
    if doc.count.is_none() {
        let why = unknown(&doc.untagged_kinds, &doc.skipped_kinds);
        return words(&format!("{n}  {why}"), WIDTH).join("\n") + "\n";
    }
    let number = format!("{}{n} {}", at_least(doc), inert_line(&doc.said()));
    for line in words(&number, WIDTH) {
        let _ = writeln!(s, "{line}");
    }
    if !doc.skipped_kinds.is_empty() {
        let _ = writeln!(s, "not stored: {}", skipped(&doc.skipped_kinds));
    }
    if let Some(text) = doc.cite.as_ref().filter(|_| style.cites()) {
        s.push_str("\ncite\n");
        for line in cite(text) {
            let _ = writeln!(s, "{line}");
        }
    }
    for (label, parts) in no_cite(doc, style) {
        let _ = writeln!(s, "{label:<11}{}", parts.concat());
    }
    s
}

/// The words before a number that a filter by a lost tag makes too low.
fn at_least(doc: &CountDoc) -> &'static str {
    if doc.is_at_least() { "at least " } else { "" }
}

/// Why a count that was asked how to cite it has no citation.
fn no_cite(doc: &CountDoc, style: &Style) -> Vec<Fact> {
    let of_cite = doc.missing.0.iter().filter(|(field, _)| field == "cite");
    missing(&Missing(
        of_cite.filter(|_| style.cites()).cloned().collect(),
    ))
}

/// The lines of a pipe for stderr: what stands behind the number, and the citation unchanged or why there is none.
pub(crate) fn beside_count(doc: &CountDoc, style: &Style) -> Vec<String> {
    let said = match doc.count {
        Some(_) if doc.is_at_least() => {
            format!("at least this number; {}", inert_line(&doc.said()))
        }
        Some(_) => inert_line(&doc.said()),
        None => unknown(&doc.untagged_kinds, &doc.skipped_kinds),
    };
    let cite = doc
        .cite
        .as_ref()
        .filter(|_| style.cites())
        .map(|text| format!("cite\t{}", inert(text)));
    let no_cite = no_cite(doc, style).into_iter();
    let no_cite = no_cite.map(|(label, parts)| format!("{label}\t{}", parts.concat()));
    let said = [format!("count\t{said}")].into_iter();
    said.chain(cite).chain(no_cite).collect()
}

/// The first day or the kind of a group, and its events.
fn group_cells(group: &CountGroup, style: &Style) -> Vec<String> {
    let (of, count) = match group {
        CountGroup::Day(day) => {
            let after = || AFTER_9999.to_owned();
            (day.start.clone().unwrap_or_else(after), day.count)
        }
        CountGroup::Kind(kind) => (kind.kind.to_string(), kind.count),
    };
    vec![of, number(style, count)]
}

/// Why there is no list: in a pipe, no row says it.
pub(crate) fn no_list(doc: &EventsDoc) -> Option<String> {
    let why = || unknown(&doc.untagged_kinds, &doc.skipped_kinds);
    doc.items.is_none().then(why)
}

/// Why a list that stands can have fewer events than are stored.
pub(crate) fn missed(doc: &EventsDoc) -> Option<String> {
    let why = without_tags(&doc.untagged_kinds).filter(|_| doc.items.is_some())?;
    Some(format!("there can be more: {why}"))
}

/// Why nothing is known of the filter: the kinds of it that can be without their tags, or that are not stored.
fn unknown(untagged: &[KindRange], skipped_kinds: &[u16]) -> String {
    match without_tags(untagged) {
        Some(why) => format!("not known: {why}"),
        None => format!(
            "no kind of this filter is stored ({})",
            skipped(skipped_kinds)
        ),
    }
}

/// `kind 4, 1059`: the kinds that `[collect.kinds]` stores at `skip`.
fn skipped(kinds: &[u16]) -> String {
    let kinds: Vec<String> = kinds.iter().map(u16::to_string).collect();
    format!("kind {}", kinds.join(", "))
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::doc::{CountDoc, EventsDoc, KindRange, MissingWord};
    use serde_json::json;

    use super::{Listing, beside_count, count, events};
    use crate::cli::Style;

    const TTY: Style = Style {
        tty: true,
        color: false,
        quiet: false,
        detail: false,
        cite: false,
        width: 80,
    };

    fn page(items: serde_json::Value, not_found: &[&str], next: Option<&str>) -> EventsDoc {
        let skipped = if items.is_null() {
            vec![4, 1059]
        } else {
            vec![]
        };
        serde_json::from_value(json!({
            "format": "bigbrotr.events/1", "items": items, "skipped_kinds": skipped, "untagged_kinds": [], "restricted_kinds": [], "not_found": not_found,
            "missing": {}, "next": next, "plan": "id_index",
            "cost": { "rows": 1_204, "ms": 18 }, "as_of_ms": 1_796_812_937_104_i64,
            "links": { "self": null }
        }))
        .unwrap()
    }

    fn show(doc: &EventsDoc, style: &Style) -> String {
        events(doc, 2, style, &mut Listing::default())
    }

    fn item(id: &str, content: &str) -> serde_json::Value {
        json!({
            "event": { "id": id, "pubkey": "ab", "created_at": 1_795_874_591, "kind": 1, "tags": [],
                       "content": content, "sig": "cd" },
            "level": "full",
            "marks": { "deletion_requested": false, "expired": false, "vanish_requested": false, "replaced": false },
        })
    }

    // Property: on a terminal a page says what its filter asked for and did not get, and how to go on: the ids and the
    // coordinates of `not_found` by their number, the kinds that are not stored, the cursor whole; a page with no
    // event says so, and that the walk goes on when it does. A pipe has the rows alone, and `--quiet` the ids. Source of
    // truth: docs/spec/cli.md#author-coverage-query (`not found`) and docs/spec/api.md#res-events (null `items`).
    #[test]
    fn what_a_page_says() {
        let cursor = "x".repeat(300);
        let doc = page(
            json!([item("e1", "gm")]),
            &["00", "01", "30023:ab:a"],
            Some(&cursor),
        );
        let text = show(&doc, &TTY);
        assert!(text.contains("CREATED (UTC)"), "{text}");
        assert!(text.contains("2026-11-28 14:03:11"), "{text}");
        assert!(
            text.contains("\nnot found: 2 ids, 1 coordinates\n"),
            "{text}"
        );
        assert!(
            text.ends_with(&format!("next: --cursor {cursor}\n")),
            "{text}"
        );
        let pipe = Style { tty: false, ..TTY };
        assert_eq!(
            show(&doc, &pipe),
            "e1\tab\t2026-11-28 14:03:11\t1\tfull\tgm\n"
        );
        let quiet = Style {
            quiet: true,
            ..pipe
        };
        assert_eq!(show(&doc, &quiet), "e1\n");

        assert_eq!(show(&page(json!([]), &[], None), &TTY), "no events\n");
        // The budget ended the page: also when it has an event, and when its last event is where it stopped; not when it
        // has as many as it was asked for.
        let ended = |doc: EventsDoc, to: u64| EventsDoc {
            until: None,
            read_to: Some(to),
            ..doc
        };
        let none = show(
            &ended(page(json!([]), &[], Some("abc")), 1_795_874_591),
            &TTY,
        );
        let where_ended = "down to 2026-11-28 14:03:11, where the budget of the request ended; the walk goes on\n";
        let lines = where_ended.replace("ended; ", "ended;\n");
        assert_eq!(none, format!("no events {lines}next: --cursor abc\n"));
        let one = page(json!([item("e1", "gm")]), &[], Some("abc"));
        assert_eq!(super::short(&ended(one.clone(), 1_795_874_591), 1), None);
        let there = super::short(&ended(one.clone(), 1_795_874_591), 2);
        assert_eq!(there, Some(format!("read {}", where_ended.trim_end())));
        let some = show(&ended(one, 1_795_874_590), &TTY);
        assert!(
            some.contains("\nread down to 2026-11-28 14:03:10, where"),
            "{some}"
        );
        // A search in the middle of the build of its index: no match is not said alone.
        let mut searched = page(json!([]), &[], None);
        searched.searched_from = Some(1_790_812_800);
        let from = "searched from 2026-10-01 00:00:00 UTC on: the index of the older months is being built";
        assert_eq!(super::searched(&searched).as_deref(), Some(from));
        assert_eq!(show(&searched, &TTY), format!("no events\n{from}\n"));
        assert_eq!(show(&searched, &pipe), "");
        // A walk by arrival can find none in a page and more in the next one.
        let walks = show(&page(json!([]), &[], Some("abc")), &TTY);
        let goes_on = "no events in this part of the walk; it goes on\nnext: --cursor abc\n";
        assert_eq!(walks, goes_on);
        let behind = |ms| EventsDoc {
            behind_ms: Some(ms),
            ..page(json!([item("e1", "gm")]), &[], Some("abc"))
        };
        let text = show(&behind(11_520_000), &TTY);
        let end = "\nbehind: 3 h 12 min of arrivals; for a whole copy: bigbrotr export\nnext: --cursor abc\n";
        assert!(text.ends_with(end), "{text}");
        assert!(!show(&behind(0), &TTY).contains("behind"));
        let skipped = "—  no kind of this filter is stored (kind 4, 1059)\n";
        let mut none = page(json!(null), &[], None);
        assert_eq!(show(&none, &TTY), skipped);
        none.missing.0 = vec![("items".to_owned(), MissingWord::NotMeasured)];
        none.untagged_kinds = vec![KindRange::One(7)];
        let bare = "—  not known: stored events of kind 7 can be without their tags, so a filter by\na tag can miss them\n";
        assert_eq!(show(&none, &TTY), bare);
        // with events the list stands, and says that there can be more
        let mut some = page(json!([item("e1", "gm")]), &[], None);
        some.untagged_kinds = vec![KindRange::One(1), KindRange::Range([5, 7])];
        let more = "\nthere can be more: stored events of kinds 1, 5-7 can be without their tags, so a\nfilter by a tag can miss them\n";
        assert!(show(&some, &TTY).ends_with(more), "{}", show(&some, &TTY));
        assert_eq!(super::missed(&none), None);
    }

    // Property: with `--with relays` each row has the number of the relays of its event before the content, a relay with
    // two methods once, `0` for none and `—` where it is not recorded, also in a pipe; without it no column is there.
    // Source of truth: docs/spec/cli.md#author-coverage-query, written by hand.
    #[test]
    fn a_page_with_its_relays() {
        let seen = |relays: serde_json::Value| {
            let mut item = item("e1", "gm");
            item["relays"] = relays;
            item
        };
        let on = |relay: &str, method: &str| json!({ "relay": relay, "method": method, "first_seen_ms": 5 });
        let both = json!([
            on("wss://a.example", "live"),
            on("wss://a.example", "req"),
            on("wss://b.example", "neg")
        ]);
        let doc = page(
            json!([seen(both), seen(json!([])), seen(json!(null))]),
            &[],
            None,
        );
        let want = "ID  AUTHOR  CREATED (UTC)        KIND  RELAYS  CONTENT\n\
                    e1  ab      2026-11-28 14:03:11     1       2  gm\n\
                    e1  ab      2026-11-28 14:03:11     1       0  gm\n\
                    e1  ab      2026-11-28 14:03:11     1       —  gm\n";
        assert_eq!(show(&doc, &TTY), want);
        let pipe = Style { tty: false, ..TTY };
        let rows = |relays: &str| format!("e1\tab\t2026-11-28 14:03:11\t1\tfull\t{relays}\tgm\n");
        assert_eq!(show(&doc, &pipe), ["2", "0", "—"].map(rows).concat());
        assert!(!show(&page(json!([item("e1", "gm")]), &[], None), &TTY).contains("RELAYS"));
    }

    // Property: `--count` prints the bare number in a pipe; with every kind of the filter at `skip`, or with nothing
    // found by a tag that a kind can have lost, there is no number, and never 0; a number by such a tag is "at least".
    // Source of truth: docs/spec/api.md#counts and docs/spec/cli.md#output ("Not measured").
    #[test]
    fn a_count_that_cannot_be_said() {
        let doc = |count: Option<u64>, skipped: &[u16]| -> CountDoc {
            serde_json::from_value(json!({
                "format": "bigbrotr.count/1", "count": count, "basis": "distinct_ids", "skipped_kinds": skipped,
                "untagged_kinds": [], "restricted_kinds": [],
                "missing": {}, "plan": "by_time", "cost": { "rows": 1_204, "ms": 18 }, "as_of_ms": 1,
                "links": { "self": null }
            }))
            .unwrap()
        };
        let pipe = Style { tty: false, ..TTY };
        assert_eq!(count(&doc(Some(12_345), &[]), &pipe), "12345\n");
        assert_eq!(count(&doc(None, &[4]), &pipe), "—\n");
        let some = count(&doc(Some(12), &[4]), &TTY);
        assert_eq!(some, "12 stored here so far\nnot stored: kind 4\n");
        assert!(count(&doc(None, &[4]), &TTY).starts_with("—  no kind"));
        let mut none = doc(None, &[]);
        none.missing.0 = vec![("count".to_owned(), MissingWord::NotMeasured)];
        none.untagged_kinds = vec![KindRange::One(7)];
        let why =
            "stored events of kind 7 can be without their tags, so a filter by a tag can miss them";
        let lines = why.replace("filter by ", "filter by\n");
        assert_eq!(count(&none, &TTY), format!("—  not known: {lines}\n"));
        assert_eq!(
            beside_count(&none, &pipe),
            [format!("count\tnot known: {why}")]
        );
        let some = CountDoc {
            count: Some(12),
            missing: Default::default(),
            ..none
        };
        assert_eq!(count(&some, &pipe), "12\n");
        let said = format!("stored here so far; {why}");
        assert_eq!(
            beside_count(&some, &pipe),
            [format!("count\tat least this number; {said}")]
        );
        let text = count(&some, &TTY).replace('\n', " ");
        assert_eq!(text, format!("at least 12 {said} "));
    }

    // Property: a count that was asked how to cite it, and has no citation because the number left no time for it, says so,
    // on a terminal and on stderr of a pipe; one that was not asked says nothing of it. Source of truth:
    // docs/spec/api.md#counts (`cite`), and the form of `missing` on the screens of `stats` (stats/stats.txt).
    #[test]
    fn a_count_with_no_time_for_its_citation() {
        let doc: CountDoc = serde_json::from_value(json!({
            "format": "bigbrotr.count/1", "count": 12, "basis": "distinct_ids", "coverage": null, "cite": null,
            "skipped_kinds": [], "untagged_kinds": [], "restricted_kinds": [],
            "missing": { "coverage": "over_budget", "cite": "over_budget" }, "plan": "by_time",
            "cost": { "rows": 1_204, "ms": 18 }, "as_of_ms": 1, "links": { "self": null }
        }))
        .unwrap();
        let number = "12 stored here so far; how many relays gave it is not known";
        assert_eq!(count(&doc, &TTY), format!("{number}\n"));
        let asked = Style { cite: true, ..TTY };
        let want = format!("{number}\nmissing    cite: over budget\n");
        assert_eq!(count(&doc, &asked), want);
        let beside = |cite: bool| {
            let pipe = Style {
                tty: false,
                cite,
                ..TTY
            };
            assert_eq!(count(&doc, &pipe), "12\n");
            beside_count(&doc, &pipe)[1..].join("\n")
        };
        assert_eq!(beside(false), "");
        assert_eq!(beside(true), "missing\tcite: over budget");
    }

    // Property: `--by` prints a row for each group, on a terminal under a header and with the whole number after them, in
    // a pipe and with `--quiet` the rows alone; the group after the year 9999 has words for its date; a number from the
    // statistics says up to which day it is complete. Source of truth: docs/spec/api.md#counts and docs/spec/cli.md
    // #output.
    #[test]
    fn a_count_of_groups() {
        let doc = |by: &str, items: serde_json::Value| -> CountDoc {
            serde_json::from_value(json!({
                "format": "bigbrotr.count/1", "count": 1_234, "basis": "statistics", "by": by, "items": items,
                "complete_to": "2026-12-09", "cut": null, "skipped_kinds": [], "untagged_kinds": [], "restricted_kinds": [],
                "missing": {}, "plan": "kind_day",
                "cost": { "rows": 1_204, "ms": 18 },
                "as_of_ms": 1, "links": { "self": null }
            }))
            .unwrap()
        };
        let days = doc(
            "day",
            json!([{ "start": "2026-11-01", "count": 1_230 }, { "start": null, "count": 4 }]),
        );
        let pipe = Style { tty: false, ..TTY };
        assert_eq!(
            count(&days, &pipe),
            "2026-11-01\t1230\nafter year 9999\t4\n"
        );
        let text = count(&days, &TTY);
        assert!(text.starts_with("FROM (UTC)"), "{text}");
        let whole = "\n1,234 stored here up to 2026-12-09\n";
        assert!(text.ends_with(whole), "{text}");
        let kinds = doc("kind", json!([{ "kind": 7, "count": 1_234 }]));
        assert_eq!(count(&kinds, &pipe), "7\t1234\n");
        assert_eq!(count(&doc("kind", json!([])), &pipe), "");
    }
}
