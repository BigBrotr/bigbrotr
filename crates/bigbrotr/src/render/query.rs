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
