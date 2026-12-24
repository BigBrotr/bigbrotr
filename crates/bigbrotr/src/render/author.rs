//! The text of `author` (docs/spec/cli.md#author-coverage-query): the summary of one author, a line for each group of
//! facts. The profile is stranger text: it passes `inert`.

use bigbrotr_core::doc::{AuthorDoc, AuthorMarked, DeclaredRelay, FoundOn, Marker, Stored};
use serde_json::Value;

use super::form::{count, counted, day, or_dash, percent_whole, secs_ms, window, word};
use super::inert::{inert, inert_field, inert_line};
use super::screen::Screen;
use super::stats::missing;
use crate::cli::Style;

/// The column of the facts, after the labels.
const LABEL: usize = 11;
/// The kinds, the months and the relays with events that a terminal names; a pipe has all of them.
const KINDS: usize = 10;
const MONTHS: usize = 5;
const FOUND: usize = 5;

/// The npub first: it is what a person copies, and all that `-q` prints.
pub(crate) fn author(doc: &AuthorDoc, npub: &str, style: &Style) -> String {
    if style.quiet {
        return format!("{npub}\n");
    }
    let mut screen = Screen::new(style, LABEL);
    let mut row = |label: &str, groups: &[Vec<String>]| {
        if groups.iter().any(|facts| !facts.is_empty()) {
            screen.row(label, groups);
        }
    };
    let n = |n: u64| count(style, n);
    let most = |all: usize, shown: usize| if style.tty { shown.min(all) } else { all };

    row("npub", &[vec![npub.to_owned()]]);
    row("hex", &[vec![inert_line(&doc.pubkey)]]);
    row("profile", &profile(doc, style));
    if let Some(e) = &doc.events {
        let marked = doc.marked.as_ref();
        let requested = marked.and_then(|m| m.deletion_requested).unwrap_or(0);
        let with = format!(", {} of them with a deletion request", n(requested));
        let with = if requested > 0 { with } else { String::new() };
        let mut events = vec![format!("{} published{with}", n(e.total))];
        events.extend(marked.map(|m| marks(m, style)).unwrap_or_default());
        let first = day(secs_ms(e.first_created_at));
        let created = format!("created {first} to {}", day(secs_ms(e.last_created_at)));
        row("events", &[events, vec![created]]);
    } else if doc.one_time_key {
        let only = "none published: a one-time key, of kinds 445 and 1059 alone";
        row("events", &[vec![only.to_owned()]]);
    }
    if let Some(kinds) = &doc.kinds {
        let shown = most(kinds.len(), KINDS);
        let kind = |k: &bigbrotr_core::doc::KindEvents| match k.level {
            // The level says what is kept of these events, so it stands where it is not all.
            Some(Stored::Full) | None => format!("{}: {}", k.kind, n(k.events)),
            Some(level) => format!("{}: {} ({})", k.kind, n(k.events), word(&level)),
        };
        let mut facts: Vec<String> = kinds.iter().take(shown).map(kind).collect();
        facts.extend(more(kinds.len() - shown, "kinds"));
        row("kinds", &[facts]);
    }
    if let Some(months) = &doc.months {
        let shown = most(months.len(), MONTHS);
        let newest = months.iter().rev().take(shown);
        let month = |m: &bigbrotr_core::doc::MonthEvents| {
            format!("{}: {}", inert_line(&m.month), n(m.events))
        };
        let mut facts: Vec<String> = newest.map(month).collect();
        facts.extend(more(months.len() - shown, "months"));
        row("months", &[facts]);
    }
    if let Some(follows) = doc.follows {
        row("follows", &[vec![counted(style, follows, "key", "keys")]]);
    }
    let last = window(&doc.last);
    let relays = doc.relay_list.as_deref().unwrap_or_default();
    let (reads, writes): (Vec<&DeclaredRelay>, Vec<_>) =
        relays.iter().partition(|r| r.marker == Marker::Read);
    let writes: Vec<Vec<String>> = writes.iter().map(|r| declared(r, &last, style)).collect();
    row("writes to", &writes);
    let reads: Vec<Vec<String>> = reads.iter().map(|r| vec![inert(&r.relay)]).collect();
    row("reads from", &reads);
    if doc.found_on.is_some() {
        let found: Vec<&FoundOn> = doc.listed().collect();
        let shown = most(found.len(), FOUND);
        let mut relays: Vec<Vec<String>> = found
            .iter()
            .take(shown)
            .map(|f| {
                let share = f.declared_share.map(|share| {
                    let of = "of the authors with events there declare it";
                    format!("{} {of}", percent_whole(share))
                });
                let mut facts = vec![inert(&f.relay), counted(style, f.events, "event", "events")];
                facts.extend((!f.declared).then(|| "not declared".to_owned()));
                facts.extend(share.filter(|_| !f.declared));
                facts
            })
            .collect();
        relays.extend(more(found.len() - shown, "relays").map(|more| vec![more]));
        row("found on", &relays);
    }
    row("rank", &rank(doc, style));
    if let Some(c) = &doc.follows_change {
        let changed = [
            format!("{} gained", n(c.gained)),
            format!("{} lost", n(c.lost)),
        ];
        row("followers", &[changed.to_vec()]);
    }
    let words = missing(&doc.missing).into_iter();
    let words: Vec<Vec<String>> = words.map(|(_, facts)| facts).collect();
    row("missing", &words);
    let to = or_dash(doc.complete_to.as_deref(), inert_line);
    row("complete", &[vec![format!("to insert day {to}")]]);
    if style.tty {
        let hex = inert_line(&doc.pubkey);
        screen.text("more:      ", &format!("bigbrotr query --authors {hex}"));
    }
    screen.end()
}

fn more(n: usize, what: &str) -> Option<String> {
    (n > 0).then(|| format!("… {n} more {what}"))
}

/// The marks beside the deletion requests, those with an event.
fn marks(m: &AuthorMarked, style: &Style) -> Vec<String> {
    let counts = [
        (m.vanish_requested.unwrap_or(0), "with a vanish request"),
        (m.expired, "expired"),
        (m.replaced, "replaced"),
    ];
    let some = counts.iter().filter(|(n, _)| *n > 0);
    some.map(|(n, what)| format!("{} {what}", count(style, *n)))
        .collect()
}

/// The fields of the kind 0 that a person knows an author by, when its content is the object of NIP-01; one line each.
fn profile(doc: &AuthorDoc, style: &Style) -> Vec<Vec<String>> {
    let Some(p) = &doc.profile else {
        return Vec::new();
    };
    let fields: Value = p
        .content
        .as_deref()
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_default();
    let text = |name: &str| {
        let value = fields.get(name).and_then(Value::as_str)?.trim();
        (!value.is_empty()).then(|| inert_field(style, value))
    };
    let mut lines = Vec::new();
    let names: Vec<String> = ["name", "nip05"].into_iter().filter_map(text).collect();
    if !names.is_empty() {
        lines.push(names);
    }
    lines.extend(text("about").map(|about| vec![format!("\"{about}\"")]));
    let versions = counted(style, p.versions.get(), "version", "versions");
    let kept = (p.level != Stored::Full).then(|| format!("stored {}", word(&p.level)));
    let mut row = vec![
        format!("kind 0 of {}", day(secs_ms(p.created_at))),
        versions,
    ];
    row.extend(kept);
    lines.push(row);
    lines
}

/// A relay that the author declares for writes: how many of the events of the last days it was seen to hold.
fn declared(r: &DeclaredRelay, last: &str, style: &Style) -> Vec<String> {
    let mut facts = vec![inert(&r.relay)];
    match (r.seen, r.expected, r.share) {
        (Some(seen), Some(expected), Some(share)) => facts.push(format!(
            "seen {} of {} in {last} ({})",
            count(style, seen),
            count(style, expected),
            percent_whole(share)
        )),
        _ => facts.push(or_dash(r.reason.as_ref(), |why| {
            word(why).replace('_', " ")
        })),
    }
    facts
}

fn rank(doc: &AuthorDoc, style: &Style) -> Vec<Vec<String>> {
    if let Some(r) = &doc.rank {
        return vec![vec![
            format!("{} of 100", r.rank),
            format!("position {}", count(style, r.position.into())),
            format!("run {} of {}", r.run.run, inert_line(&r.run.as_of)),
        ]];
    }
    let state = doc.rank_state.iter();
    state.map(|s| vec![word(s).replace('_', " ")]).collect()
}
