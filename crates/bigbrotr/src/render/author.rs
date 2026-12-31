//! The text of `author` (docs/spec/cli.md#author-coverage-query): the summary of one author, a line for each group of
//! facts. The profile is stranger text: it passes `inert`.

use bigbrotr_core::doc::{
    AuthorCounts, AuthorDoc, AuthorMarked, CHECKED_EVENTS, DeclaredRelay, DeletionRequest,
    DeletionRequests, Marker, RelaysPerEvent, Stored,
};
use serde_json::Value;

use super::form::{count, counted, day, or_dash, percent, percent_whole, secs_ms, window, word};
use super::inert::{inert, inert_field, inert_line};
use super::rank::{graph, score as of_score};
use super::screen::Screen;
use super::stats::{missing, relays_of};
use crate::cli::Style;

/// The column of the facts, after the labels.
const LABEL: usize = 11;
/// The kinds, the months and the relays with events that a terminal names; a pipe has all of them.
const KINDS: usize = 10;
const MONTHS: usize = 5;
const FOUND: usize = 5;
/// The numbers of relays, and the targets of deletion requests, that a terminal names.
const HELD: usize = 8;
const ASKED: usize = 5;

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
    let checked = match doc.checked_from {
        Some(from) => {
            let newest = count(style, CHECKED_EVENTS.into());
            format!("its newest {newest} since {}", day(secs_ms(from)))
        }
        None => last.clone(),
    };
    let writes = writes.iter().map(|r| declared(r, &checked, style));
    let writes: Vec<Vec<String>> = writes.collect();
    row("writes to", &writes);
    let reads: Vec<Vec<String>> = reads.iter().map(|r| vec![inert(&r.relay)]).collect();
    row("reads from", &reads);
    if let Some(found) = &doc.found_on {
        let shown = most(found.len(), FOUND);
        let mut relays: Vec<Vec<String>> = found
            .iter()
            .take(shown)
            .map(|f| {
                let share = f.declared_share.map(|share| {
                    let of = "of its events are of authors who declare it";
                    format!("{} {of}", percent(share))
                });
                let mut facts = vec![inert(&f.relay), counted(style, f.events, "event", "events")];
                facts.extend((f.declared == Some(false)).then(|| "not declared".to_owned()));
                facts.extend(share);
                facts
            })
            .collect();
        relays.extend(more(found.len() - shown, "relays").map(|more| vec![more]));
        row("found on", &relays);
    }
    if let Some(held) = &doc.relays_per_event {
        row("per event", &per_event(held, &last, style));
    }
    if let Some(asked) = &doc.deletions {
        row("deletions", &deletions(asked, style));
    }
    if let Some(c) = &doc.counts {
        row("counts", &counts(c, style));
    }
    if let Some(c) = &doc.follows_change {
        let lost = format!("{} lost since {}", n(c.lost), inert_line(&c.since));
        let changed = vec![format!("{} gained", n(c.gained)), lost];
        let stored = "only the kind 3 versions this installation stored count";
        row("followers", &[changed, vec![stored.to_owned()]]);
    }
    row("rank", &rank(doc, style));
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

/// On how many relays the events of the last days were seen.
fn per_event(held: &RelaysPerEvent, last: &str, style: &Style) -> Vec<Vec<String>> {
    let n = |n: u64| count(style, n);
    if held.events == 0 {
        return Vec::new();
    }
    // the others are of no known relay, so no number is of them
    let of = held.events.saturating_sub(held.not_recorded);
    let mut alone = vec![format!(
        "{} of {} in {last} on one relay only",
        n(held.on_one_relay),
        counted(style, of, "event", "events")
    )];
    let declared = held.declared.filter(|declared| *declared > 0);
    if let Some(none) = declared.and(held.on_no_declared) {
        let none = n(none);
        alone.push(format!("{none} on no relay that it declared"));
    }
    let shown = match style.tty {
        true => held.buckets.len().min(HELD),
        false => held.buckets.len(),
    };
    let mut on: Vec<String> = held
        .buckets
        .iter()
        .take(shown)
        .map(|b| {
            let noun = if b.relays_max == 1 { "relay" } else { "relays" };
            format!("on {} {noun}: {}", relays_of(b), n(b.events))
        })
        .collect();
    let over = held.buckets.iter().skip(shown).map(|b| b.events);
    let over: u64 = over.sum();
    on.extend((over > 0).then(|| format!("on more: {}", n(over))));
    let unknown = held.not_recorded;
    let mut left = Vec::new();
    left.extend((unknown > 0).then(|| format!("{} with no relay in the record", n(unknown))));
    left.extend(
        (held.of_events > held.events)
            .then(|| format!("the newest of {} events", n(held.of_events))),
    );
    vec![alone, on, left]
}

/// The newest requests to delete, with what the record says of the relays of each target since.
fn deletions(asked: &DeletionRequests, style: &Style) -> Vec<Vec<String>> {
    if asked.requests == 0 {
        return Vec::new();
    }
    let mut requests = vec![counted(style, asked.requests, "request", "requests")];
    let read = u64::try_from(asked.items.len()).unwrap_or(u64::MAX);
    requests.extend((read < asked.requests).then(|| format!("the newest {read} are read")));
    let targets = |r: &DeletionRequest| -> Vec<Vec<String>> {
        let at = format!("asked {}", day(secs_ms(r.created_at)));
        if r.named.is_none() {
            // the request itself is all that there is to look at
            let why = "stored without its tags: what it names is not known";
            return vec![vec![inert_field(style, &r.id), at, why.to_owned()]];
        }
        let of = r.targets.iter().map(|t| {
            let id = t.event.as_ref().unwrap_or(&t.target);
            let mut facts = vec![inert_field(style, id), at.clone()];
            facts.extend(t.kind.map(|kind| format!("kind {kind}")));
            let relays = [
                (t.not_returned, "did not return it when asked"),
                (t.still_served, "still served it"),
                (t.still_announced, "still announced it"),
                (t.not_known, "not known"),
            ];
            facts.extend(
                t.event
                    .is_none()
                    .then(|| "no published event of this author here".to_owned()),
            );
            let relays = relays.into_iter().filter_map(|(n, what)| Some((n?, what)));
            facts.extend(relays.map(|(n, what)| format!("{} {what}", count(style, n))));
            facts
        });
        of.collect()
    };
    let every: Vec<Vec<String>> = asked.items.iter().flat_map(targets).collect();
    let shown = match style.tty {
        true => every.len().min(ASKED),
        false => every.len(),
    };
    // a request can name more than the answer has
    let over = asked.items.iter().map(|r| {
        let named = r.named.and_then(|n| usize::try_from(n).ok()).unwrap_or(0);
        named.saturating_sub(r.targets.len())
    });
    let left = every.len() - shown + over.sum::<usize>();
    let left = more(left, "that it asked to delete");
    let mut rows = vec![requests];
    rows.extend(every.into_iter().take(shown));
    rows.extend(left.map(|left| vec![left]));
    rows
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

/// The measured counts that are known; `missing` names the others.
fn counts(c: &AuthorCounts, style: &Style) -> Vec<Vec<String>> {
    let n = |n: Option<u64>, one: &str, many: &str| n.map(|n| counted(style, n, one, many));
    let of_others = [
        n(c.followers, "follower", "followers"),
        n(c.muted_by, "mute", "mutes"),
        n(c.reports_recd, "report received", "reports received"),
        n(c.reports_sent, "report sent", "reports sent"),
    ];
    let replies = c.replies.map_or(String::new(), |replies| {
        format!(", {} of them replies", count(style, replies))
    });
    let notes = n(c.notes, "note", "notes").map(|notes| notes + &replies);
    let first = c.first_created_at;
    let of_events = [
        notes,
        n(c.reactions_recd, "reaction received", "reactions received"),
        first.map(|at| format!("first event {}", day(secs_ms(at)))),
    ];
    let cut = format!("at insert day {}", inert_line(&c.as_of));
    vec![
        of_others.into_iter().flatten().collect(),
        of_events.into_iter().flatten().collect(),
        vec![cut],
    ]
}

/// The rank with its run and whose opinion it is, or why there is none.
fn rank(doc: &AuthorDoc, style: &Style) -> Vec<Vec<String>> {
    let Some(r) = &doc.rank else {
        let state = doc.rank_state.iter();
        return state.map(|s| vec![s.sentence().to_owned()]).collect();
    };
    let run = &r.run;
    let seeds = u64::try_from(run.seeds.len()).unwrap_or(u64::MAX);
    let nodes = [run.nodes, run.listed, run.dangling].map(u64::from);
    let passes = counted(style, run.passes.into(), "pass", "passes");
    vec![
        vec![
            format!("{} of 100", r.rank),
            format!("position {}", count(style, r.position.into())),
            format!("score {}", of_score(r.score, style)),
        ],
        vec![format!(
            "an opinion from the point of view of {}: bigbrotr rank",
            counted(style, seeds, "seed", "seeds")
        )],
        vec![
            format!("run {} of insert day {}", run.run, inert_line(&run.as_of)),
            format!("converged after {passes}"),
        ],
        graph(style, nodes, run.edges),
    ]
}

#[cfg(test)]
mod tests {
    use super::super::screens::PIPE;
    use super::*;

    // Property: where the record names no relay of some of the events, the others are the base; and what the author
    // declared is not said while it is not known. Source of truth: docs/spec/api.md#res-author (`relays_per_event`).
    #[test]
    fn events_with_no_relay_in_the_record() {
        let held = RelaysPerEvent {
            events: 61,
            of_events: 61,
            not_recorded: 7,
            buckets: Vec::new(),
            on_one_relay: 4,
            declared: None,
            on_no_declared: None,
        };
        assert_eq!(
            per_event(&held, "90 d", &PIPE).concat().join(" · "),
            "4 of 54 events in 90 d on one relay only · 7 with no relay in the record"
        );
    }
}
