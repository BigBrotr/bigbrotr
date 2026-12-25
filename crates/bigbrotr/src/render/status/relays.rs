//! `bigbrotr status relays` (docs/spec/cli.md#status, "Parts"): the relays that collect does not read live now, in
//! four groups, each with its reason. A terminal shows the first of a long group, a pipe every record.

use bigbrotr_core::doc::RoleState;

use super::super::form::{age_between, count, counted, minute};
use super::super::inert::{inert, inert_field};
use super::super::screen::Screen;
use super::{LABEL, NO_COLLECT, last_tick, reads_nothing, relays as relay_count, runs, start};
use crate::cli::Style;
use crate::status::relays::{Backoff, PauseState, PausedHost, RelaysDoc, Revisit, Spent};

/// What a relay of socket state `spent` waits for (docs/spec/collect.md#limits).
pub(crate) const SPENT: &str = "the shared budget of new connections is spent";

/// The items of a group on a terminal.
const SHOWN: usize = 10;

pub(crate) fn relays(doc: &RelaysDoc, style: &Style) -> String {
    let mut s = Screen::new(style, LABEL);
    answer(&mut s, doc, style);
    // The pause of a host holds for the census too; the other groups are of the sockets of collect.
    if doc.collects {
        group(
            &mut s,
            style,
            "daily",
            &format!(
                "{} read once a day",
                relay_count(style, n(doc.revisit.len()))
            ),
            doc.revisit.iter().map(revisit),
        );
    }
    group(
        &mut s,
        style,
        "waiting",
        &counted(
            style,
            n(doc.paused.len()),
            "host that refused",
            "hosts that refused",
        ),
        doc.paused.iter().map(|p| paused(style, p, doc.as_of_ms)),
    );
    if doc.collects {
        group(
            &mut s,
            style,
            "spent",
            &format!(
                "{} with no new connection left",
                relay_count(style, n(doc.spent.len()))
            ),
            doc.spent.iter().map(|r| spent(r, doc.as_of_ms)),
        );
        group(
            &mut s,
            style,
            "down",
            &format!(
                "{} after a failed connection",
                relay_count(style, n(doc.backoff.len()))
            ),
            doc.backoff.iter().map(|b| backoff(style, b, doc.as_of_ms)),
        );
    }
    s.row("more", &[vec!["bigbrotr relay show <relay>".to_owned()]]);
    s.end()
}

fn n(len: usize) -> u64 {
    u64::try_from(len).unwrap_or(u64::MAX)
}

/// How many relays are not read live, and why.
fn answer(s: &mut Screen<'_>, doc: &RelaysDoc, style: &Style) {
    if !doc.collects {
        s.answer::<&str>(NO_COLLECT, &[]);
        return;
    }
    let Some(state) = doc.collect else {
        s.answer(
            "Collect has not started yet: it reads no relay.",
            &start("collect"),
        );
        return;
    };
    if !runs(state) {
        let tick = last_tick(doc.heartbeat_age_s.unwrap_or(0));
        s.answer(
            &format!("Collect does not run: it reads no relay. The lists are of its {tick}."),
            &start("collect"),
        );
        return;
    }
    let tick_age_s = doc.heartbeat_age_s.unwrap_or(0);
    if let Some((why, fix)) = reads_nothing(state, tick_age_s, doc.held_by.as_deref()) {
        let old = match state {
            RoleState::Late => " The lists are of its last tick.",
            _ => "",
        };
        s.answer(&format!("{why}{old}"), fix.as_slice());
        return;
    }
    let hosts = |state: PauseState| {
        let of = doc.paused.iter().filter(|p| p.state == state);
        of.map(|p| n(p.relays.len())).sum::<u64>()
    };
    let parts = [
        (
            n(doc.revisit.len()),
            "is read once a day",
            "are read once a day",
        ),
        (hosts(PauseState::Paused), "waits", "wait"),
        (hosts(PauseState::Refusing), "refuses", "refuse"),
        (
            n(doc.spent.len()),
            "has no new connection left",
            "have no new connection left",
        ),
        (n(doc.backoff.len()), "is down", "are down"),
    ];
    let all: u64 = parts.iter().map(|(n, ..)| n).sum();
    if all == 0 {
        s.answer::<&str>("Every relay is read live. Nothing to do.", &[]);
        return;
    }
    let named: Vec<String> = parts
        .into_iter()
        .filter(|(n, ..)| *n > 0)
        .map(|(n, one, many)| counted(style, n, one, many))
        .collect();
    s.answer::<&str>(
        &format!(
            "{} not read live now: {}. Nothing to do: each is asked again by itself.",
            counted(style, all, "relay is", "relays are"),
            named.join(", ")
        ),
        &[],
    );
}

/// A name and the facts beside it.
type Item = (String, Vec<String>);

/// On a terminal `head` and the first items under it; in a pipe one record of `label` for each item, or `none`.
fn group(
    s: &mut Screen<'_>,
    style: &Style,
    label: &str,
    head: &str,
    items: impl ExactSizeIterator<Item = Item>,
) {
    let len = items.len();
    if len == 0 {
        s.row(label, &[vec!["none".to_owned()]]);
        return;
    }
    if !style.tty {
        for (name, facts) in items {
            s.row(label, &[vec![name], facts]);
        }
        return;
    }
    s.row(label, &[vec![head.to_owned()]]);
    for (name, facts) in items.take(SHOWN) {
        s.name(&format!("  {name}"), &facts);
    }
    if len > SHOWN {
        let more = count(style, n(len - SHOWN));
        s.line(&format!("  {more} more: bigbrotr status relays --json"));
    }
}

/// Why a relay has no live socket, from the word of its row.
pub(crate) fn beyond(reason: Option<&str>) -> &'static str {
    match reason {
        Some("live_budget") => "over the limit of live relays",
        Some("address_cap") => "over the limit of live relays at one address",
        _ => "over the limit of live relays, or of live relays at one address",
    }
}

fn revisit(r: &Revisit) -> Item {
    let reason = beyond(r.reason.as_deref()).to_owned();
    (inert(&r.url), vec![reason])
}

fn paused(style: &Style, p: &PausedHost, now_ms: i64) -> Item {
    let mut facts = vec![match p.state {
        PauseState::Paused => "waits (rate limit)".to_owned(),
        PauseState::Refusing => "refuses this installation".to_owned(),
    }];
    facts.extend(p.reasons.iter().map(|r| inert_field(style, r)));
    facts.push(format!("ends in {}", age_between(now_ms, p.until_ms)));
    facts.extend(
        p.refused_since_ms
            .map(|since| format!("since {} UTC", minute(since))),
    );
    facts.push(relay_count(style, n(p.relays.len())));
    (inert(&p.host), facts)
}

fn next(at_ms: i64, now_ms: i64) -> String {
    if at_ms <= now_ms {
        "next attempt due now".to_owned()
    } else {
        format!("next attempt in {}", age_between(now_ms, at_ms))
    }
}

fn spent(r: &Spent, now_ms: i64) -> Item {
    let facts = [SPENT.to_owned()].into_iter();
    let facts = facts.chain(r.next_attempt_ms.map(|at| next(at, now_ms)));
    (inert(&r.url), facts.collect())
}

fn backoff(style: &Style, b: &Backoff, now_ms: i64) -> Item {
    let mut facts: Vec<String> = b.reason.iter().map(|r| inert_field(style, r)).collect();
    let attempts = u64::try_from(b.attempts).unwrap_or(0);
    facts.push(counted(
        style,
        attempts,
        "attempt failed",
        "attempts failed",
    ));
    facts.extend(b.next_attempt_ms.map(|at| next(at, now_ms)));
    (inert(&b.url), facts)
}
