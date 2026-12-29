//! `bigbrotr status relays` (docs/spec/cli.md#status, "Parts"): the relays that collect does not read live now, in
//! five groups, each with its reason. A terminal shows the first of a long group, a pipe every record.

use bigbrotr_core::doc::{RoleState, refuses_live};
use bigbrotr_core::service::Service;

use super::super::form::{age_between, count, counted, minute};
use super::super::inert::{inert, inert_field};
use super::super::screen::Screen;
use super::{
    LABEL, NO_COLLECT, Next, fires, last_tick, reads_nothing, relay_facts, relays as relay_count,
    runs, told,
};
use crate::cli::Style;
use crate::status::relays::{Backoff, PauseState, PausedHost, RelaysDoc, Revisit, Spent};

/// What a relay of socket state `spent` waits for (docs/spec/collect.md#limits).
pub(crate) const SPENT: &str = "the shared budget of new connections is spent";

/// The command of the screen.
const OWN: &str = "bigbrotr status relays";
/// The items of a group on a terminal.
const SHOWN: usize = 10;

pub(crate) fn relays(doc: &RelaysDoc, style: &Style) -> String {
    let mut s = Screen::new(style, LABEL);
    let (sentence, next) = answer(doc, style);
    let alerts = doc.alerts.as_deref().unwrap_or_default();
    let sentence = told(alerts) + &sentence;
    super::answer(&mut s, Some(&doc.verdict), OWN, &sentence, next);
    fires(&mut s, style, &doc.verdict, alerts, OWN);
    // The pause of a host holds for the census too; the other groups are of the sockets of collect.
    if doc.collects {
        group(
            &mut s,
            style,
            "not live",
            &format!(
                "{} read each hour or each day",
                relay_count(style, n(doc.revisit.len()))
            ),
            doc.revisit.iter().map(revisit),
        );
        group(
            &mut s,
            style,
            "refuse",
            &format!(
                "{} what live asks: the next probe asks again",
                counted(
                    style,
                    n(doc.no_live.len()),
                    "relay refuses",
                    "relays refuse"
                )
            ),
            doc.no_live.iter().map(shut),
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
            "backoff",
            &format!(
                "{} after a failed connection",
                relay_count(style, n(doc.backoff.len()))
            ),
            doc.backoff.iter().map(|b| backoff(style, b, doc.as_of_ms)),
        );
    }
    s.more("bigbrotr relay show <relay>");
    s.end()
}

fn n(len: usize) -> u64 {
    u64::try_from(len).unwrap_or(u64::MAX)
}

/// How many relays are read live, and why the others are not.
fn answer(doc: &RelaysDoc, style: &Style) -> (String, Next) {
    if !doc.collects {
        return (NO_COLLECT.to_owned(), Next::Nothing);
    }
    let start = || Next::Run(vec![Service::Collect.start()]);
    let (Some(state), Some(of)) = (doc.collect, &doc.relays) else {
        let why = "Collect has not started yet: it reads no relay.";
        return (why.to_owned(), start());
    };
    let tick_age_s = doc.heartbeat_age_s.unwrap_or(0);
    if !runs(state) {
        let tick = last_tick(tick_age_s);
        let why = format!("Collect does not run: it reads no relay. The lists are of its {tick}.");
        return (why, start());
    }
    if let Some((why, next)) = reads_nothing(state, tick_age_s, doc.held_by.as_deref()) {
        let old = match state {
            RoleState::Late => " The lists are of its last tick.",
            _ => "",
        };
        return (format!("{why}{old}"), next);
    }
    let all = of.collected();
    let live = u64::from(of.live);
    if all == 0 {
        return (
            "Collect has no relay to read yet.".to_owned(),
            Next::Nothing,
        );
    }
    if live == all {
        return ("Every relay is read live.".to_owned(), Next::Nothing);
    }
    // The first fact is the total, which the sentence has.
    let others = relay_facts(style, of).split_off(1).join(", ");
    if live == 0 {
        let none = format!(
            "No relay is read live now, of {}: {others}.",
            relay_count(style, all)
        );
        // A relay with a spent budget had its connections, one before its first waits for its turn, and one that refuses
        // what live asks has answered: only one that cannot connect can be a fault of this host.
        let answered = of.spent > 0 || of.no_live.all() > 0;
        let waits = of.first_dial > 0 || answered && of.connecting == 0;
        if waits && of.backoff == 0 {
            let why = format!("{none} Each of these is asked by itself.");
            return (why, Next::Nothing);
        }
        let why = format!("{none} Look at the network and the DNS of this host first.");
        return (why, Next::Said);
    }
    let why = format!(
        "{} of {} are read live now: {others}. Each of these is asked again by itself.",
        count(style, live),
        relay_count(style, all),
    );
    (why, Next::Nothing)
}

/// A name and the facts beside it.
type Item = (String, Vec<String>);

/// On a terminal `head` and the first items under it; in a pipe one record of `label` for each item. An empty group is `none`, with
/// `-v` alone.
fn group(
    s: &mut Screen<'_>,
    style: &Style,
    label: &str,
    head: &str,
    items: impl ExactSizeIterator<Item = Item>,
) {
    let len = items.len();
    if len == 0 {
        s.some_row(label, &[vec!["none".to_owned()]]);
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
        Some("traffic_limit") => "over the traffic of the month (transfer_per_month)",
        _ => "over the limit of live relays, or of live relays at one address",
    }
}

fn revisit(r: &Revisit) -> Item {
    let reason = beyond(r.reason.as_deref()).to_owned();
    (inert(&r.url), vec![reason])
}

fn shut(r: &Revisit) -> Item {
    let why = refuses_live(r.reason.as_deref());
    let why = why.unwrap_or("refuses what live asks").to_owned();
    (inert(&r.url), vec![why])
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
