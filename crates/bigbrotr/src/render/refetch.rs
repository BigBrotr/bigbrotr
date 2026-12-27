//! `bigbrotr refetch` (docs/spec/cli.md#refetch): the plan of each kind, then what the command did, from
//! `bigbrotr.refetch/1`.

use bigbrotr_jobs::io::refetch::{Action, KindPlan, RefetchDoc};

use super::form::{count, counted, day, disk_size, percent, ratio};
use super::inert::inert_line;
use super::screen::Screen;
use crate::cli::Style;

/// The column of the facts: that of `prune`.
const AT: usize = 9;

pub(crate) fn refetch(doc: &RefetchDoc, style: &Style) -> String {
    let mut s = Screen::new(style, AT);
    let asked = doc.kinds.iter().any(|k| k.events > k.no_holder);
    for k in &doc.kinds {
        match doc.action {
            Action::Cancelled => s.row("stopped", &[vec![format!("kind {}", k.kind)]]),
            Action::Planned | Action::Started => {
                s.row("plan", &plan(k, doc.since.unwrap_or(0), style));
            }
        }
    }
    if asked {
        let pace = "with the part of the bandwidth that history has: live is not slowed";
        s.row("pace", &[vec![pace.to_owned()]]);
    }
    match doc.action {
        Action::Cancelled if doc.kinds.is_empty() => s.done(true, "no refetch runs or waits"),
        Action::Cancelled => s.done(true, "stopped: the rows made richer so far stay"),
        Action::Planned => s.line("dry run: nothing was changed"),
        Action::Started if doc.kinds.is_empty() => {
            s.done(
                true,
                "nothing to ask again: no event of these kinds is stored",
            );
        }
        Action::Started => {
            s.done(true, "started");
            for (label, command) in [
                ("progress", "bigbrotr status"),
                ("stop", "bigbrotr refetch --cancel"),
            ] {
                s.row(label, &[vec![command.to_owned()]]);
            }
        }
    }
    s.end()
}

/// The events of one kind below its level, those that a relay can give again, and those that stay as they are.
fn plan(k: &KindPlan, since: u64, style: &Style) -> Vec<Vec<String>> {
    let (events, no_holder) = (k.events.unwrap_or(0), k.no_holder.unwrap_or(0));
    let from = k.from.as_deref().unwrap_or_default().join(" and ");
    let from = match from.is_empty() {
        true => String::new(),
        false => format!("{} → ", inert_line(&from)),
    };
    let created = match since {
        0 => String::new(),
        at => {
            let at_ms = i64::try_from(at.saturating_mul(1_000)).unwrap_or(i64::MAX);
            format!(" created since {}", day(at_ms))
        }
    };
    let below = counted(style, events, "event", "events");
    let first = vec![
        format!("kind {} {from}{}", k.kind, inert_line(&k.level)),
        format!("{below} below it{created}"),
    ];
    if events == 0 {
        return vec![first];
    }
    let held = events.saturating_sub(no_holder);
    let mut lines = vec![first];
    if held > 0 {
        let bytes = disk_size(k.content_bytes.unwrap_or(0));
        let (of, share) = (count(style, held), percent(ratio(held, events)));
        lines.push(vec![
            format!("{of} of them ({share}) on a relay to ask"),
            format!("about {bytes} of content (estimate)"),
        ]);
    }
    if no_holder > 0 {
        let rest = counted(style, no_holder, "event has", "events have");
        let stay = if no_holder == 1 {
            "it stays as it is"
        } else {
            "they stay as they are"
        };
        lines.push(vec![format!("{rest} no known holder: {stay}")]);
    }
    lines
}
