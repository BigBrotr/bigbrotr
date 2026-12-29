//! `bigbrotr status history` (docs/spec/cli.md#status, docs/spec/flow.md#governor): what history does now, how far it
//! is, and each limit of its speed beside the value of the last tick.

use std::fmt::Write;

use bigbrotr_core::doc::{Broken, CollectStatus, HistoryWaits, PresentLeft};
use bigbrotr_core::service::Service;
use bigbrotr_net::actor::OwnFault;
use bigbrotr_store::ops::APPLY;
use bigbrotr_store::transfer::is_used;

use super::super::form::{
    age_between, bytes, count, disk_size, hour_minute, minute, percent_whole, ratio, rounded,
};
use super::super::inert::inert;
use super::super::screen::Screen;
use super::{LABEL, NO_COLLECT, Next, days_left, history_done, late, over, relays, runs};
use crate::cli::Style;
use crate::config::size;
use crate::status::PRUNE;
use crate::status::parts::{DayTransfer, HistoryDoc, Input};
use crate::status::stages::{
    CHAIN_CALM, CHAIN_HOT, MERGES_CALM, MERGES_HOT, PARTS_CALM, PARTS_HOT, PARTS_STOP, shared_limit,
};

/// The command of the screen.
const OWN: &str = "bigbrotr status history";
/// The key of the memory of every service.
const MEMORY: &str = "memory under [resources]";
/// The key of the memory of collect alone: beyond its most a higher `memory` gives it nothing.
const OF_COLLECT: &str = "collect under [resources.memory_parts]";
/// The column of the values of the limits, after an indent of two spaces.
const VALUE: usize = 14;
/// A value that the last tick did not read (docs/spec/api.md#res-status).
const NOT_READ: &str = "not read";

pub(crate) fn history(doc: &HistoryDoc, style: &Style) -> String {
    let mut s = Screen::new(style, LABEL);
    if !doc.collects {
        super::answer(&mut s, Some(&doc.verdict), OWN, NO_COLLECT, Next::Nothing);
        return s.end();
    }
    let (sentence, next) = answer(doc, style);
    super::answer(&mut s, Some(&doc.verdict), OWN, &sentence, next);
    s.row(
        "history",
        &[done(doc, style), months(doc, style), reached(doc)],
    );
    if let Some(c) = &doc.collect {
        progress(&mut s, doc, c, style);
    }
    let mut speed = vec![if doc.credit_cap_bytes == 0 {
        "not known: the last tick is of a job, not of collect".to_owned()
    } else {
        let share = percent_whole(speed(doc));
        match doc.credit_zero_since_ms {
            Some(since) => format!("{share} for {}", age_between(since, doc.as_of_ms)),
            None => share,
        }
    }];
    if style.detail {
        speed.push(format!(
            "credit {} of {}",
            bytes(doc.credit_bytes),
            bytes(doc.credit_cap_bytes)
        ));
    }
    s.row("speed", &[speed]);
    if !style.detail {
        s.more("bigbrotr status history -v");
        return s.end();
    }
    for (input, name, value, threshold) in inputs(doc, style) {
        // A value that is not read is past no threshold, and not under it either.
        let mark = if doc.held_by.contains(&input) {
            format!(" {}", style.attention())
        } else if value.is_some() {
            format!(" {}", style.ok())
        } else {
            String::new()
        };
        let value = value.unwrap_or_else(|| NOT_READ.to_owned());
        if style.tty {
            let name = format!("  {name:<w$}", w = VALUE - 2);
            s.text(&name, &format!("{value} ({threshold}){mark}"));
        } else {
            s.line(&format!("{name}\t{value}\t{threshold}\t{}", mark.trim()));
        }
    }
    s.end()
}

/// The end, what came, and what the relays with work left wait for.
fn progress(s: &mut Screen<'_>, doc: &HistoryDoc, c: &CollectStatus, style: &Style) {
    let h = &c.history;
    // After a restart only the minute that live lost can be left: that has no end to tell.
    let is_left = doc
        .months
        .zip(doc.months_done)
        .is_none_or(|(all, done)| done < all);
    let mut end: Vec<Vec<String>> = Vec::new();
    if c.relays.history_done < c.relays.history && is_left {
        let days = days_left(c).unwrap_or_else(|| not_known(c, doc.as_of_ms).to_owned());
        let set_by = h.end.as_deref().map(sets_the_end);
        end.push(std::iter::once(days).chain(set_by).collect());
    }
    end.extend(h.present.as_ref().map(|p| vec![present_left(p, style)]));
    if !end.is_empty() {
        s.row("end", &end);
    }
    let mut came: Vec<String> = Vec::new();
    if let Some(n) = h.received_events {
        let short = rounded(style, n).filter(|_| !style.detail);
        came.push(format!(
            "{} events",
            short.unwrap_or_else(|| count(style, n))
        ));
    }
    if let Some(n) = h.received_bytes.filter(|_| style.detail) {
        came.push(format!("{} without the events asked by id", disk_size(n)));
    }
    came.push(format!(
        "{:.1} MB/s in the last hour",
        h.bytes_per_s_1h.max(0.0) / 1e6
    ));
    s.row("received", &[came]);
    let w = &h.waits;
    let waits: Vec<String> = [
        (w.asked, "asked now"),
        (w.host_pace, "held by the pace of the host"),
        (w.hourly_connections, "without a new connection"),
        (w.relay_wait, "failed, asked again later"),
        (w.memory, "without memory"),
        (w.sockets, "without a free place"),
        (w.credit, "held until history goes on"),
        (by_proxy(w), "held by the Tor proxy"),
        (w.own_fault_clock, "held by the clock of this host"),
        (w.own_fault_path, "held by the network of this host"),
    ]
    .into_iter()
    .filter(|(relays, _)| *relays > 0)
    .map(|(relays, what)| format!("{} {what}", count(style, relays.into())))
    .collect();
    if !waits.is_empty() {
        s.row("relays", &[waits]);
    }
}

/// What the relays give after the rest: the days before it count none of this (docs/spec/collect.md#present-state).
fn present_left(p: &PresentLeft, style: &Style) -> String {
    let (before, relays) = (inert(&p.before), relays(style, p.relays.into()));
    if p.alone {
        format!(
            "the notes since {before} are done; the newest profiles and lists from before still come from {relays}"
        )
    } else {
        format!(
            "then the newest profiles and lists from before {before}, which {relays} already {}",
            if p.relays == 1 { "gives" } else { "give" }
        )
    }
}

/// `relay.example.com sets the end`, or the limit that all relays share.
fn sets_the_end(end: &str) -> String {
    let by = shared_limit(end).map_or_else(|| inert(end).to_string(), str::to_owned);
    format!("{by} sets the end")
}

/// Why no end is known at `now_ms` (docs/spec/flow.md#history-days).
fn not_known(c: &CollectStatus, now_ms: i64) -> &'static str {
    const HOUR_MS: i64 = 3_600_000;
    if c.history.held_by.as_deref() == Some("disk") {
        "not known: the disk is almost full"
    } else if now_ms.saturating_sub(c.since_ms) < HOUR_MS {
        "not known yet: collect has run for less than an hour"
    } else {
        "not known yet: too little came in the last 24 h to tell"
    }
}

/// Why history has no relay to ask, as in the first minute, and for as long as no relay gives its past; `None` while it
/// has one. `asks`: the file has a history to ask for.
pub(super) fn asks_nobody(c: &CollectStatus, asks: bool) -> Option<&'static str> {
    (c.relays.history == 0).then_some(match asks {
        true => {
            "History asks no relay yet: one that gives its past joins by itself after its first probe."
        }
        false => "There is no history to fetch: the file asks for none.",
    })
}

/// How fast history is and why no faster, by the limit that holds it, with the key that changes it or that none does
/// (docs/spec/flow.md#history-limit). `bandwidth`: the limit of the configuration, bytes a second; `chain`: the time of
/// the chain of history as a share of its epoch; `connections`: those of history that are open, and the most; `broken`:
/// over which addresses the network takes no new connection.
pub(super) fn why_no_faster(
    c: &CollectStatus,
    bandwidth: Option<u64>,
    chain: Option<f64>,
    connections: Option<(u32, u32)>,
    broken: Option<Broken>,
    style: &Style,
) -> String {
    const NO_KEY: &str = "No setting makes it faster.";
    const MEMORY: &str = "A higher memory in bigbrotr.toml makes it faster.";
    // Beyond the most of collect a higher `memory` gives it nothing (docs/spec/config.md#collect-most).
    const MORE_MEMORY: &str = "A higher memory, or collect under [resources.memory_parts], in bigbrotr.toml makes it \
                               faster.";
    let w = &c.history.waits;
    let wait = |n: u32| {
        let wait = if n == 1 { "waits" } else { "wait" };
        format!("{} {wait}", relays(style, n.into()))
    };
    match c.history.held_by.as_deref() {
        None => "No history is left to fetch.".to_owned(),
        Some("disk") => "History waits: the disk is almost full.".to_owned(),
        Some("transfer") => {
            "History waits: it has used the traffic that transfer_per_month gives it.".to_owned()
        }
        Some("memory") => format!("History is as fast as the memory allows. {MORE_MEMORY}"),
        Some("database") => {
            format!("History is as fast as the database writes. A faster disk helps. {MEMORY}")
        }
        Some("credit") => match c.governor.credit_share.filter(|share| *share > 0.0) {
            Some(share) => {
                let share = percent_whole(share);
                match not_calm(c, chain, style) {
                    None => {
                        format!("History goes on at {share} of its full speed and gets faster.")
                    }
                    Some(why) => format!(
                        "History is held at {share} of its full speed until the database is calmer: {why}."
                    ),
                }
            }
            None => "History waits until the database is calm, and then goes on.".to_owned(),
        },
        Some("processor") => {
            "History is as fast as the processor checks signatures. More cores make it faster."
                .to_owned()
        }
        Some("bandwidth") => {
            let limit = bandwidth.map_or_else(String::new, |b| format!(", {}/s", size::text(b)));
            format!("History is as fast as your limit allows: bandwidth{limit}.")
        }
        Some("sockets") => {
            let open = connections.map_or_else(String::new, |(open, most)| {
                let (open, most) = (count(style, open.into()), count(style, most.into()));
                format!("{open} of {most} are open, and ")
            });
            format!(
                "History is as fast as its connections allow: {open}{} for one. More bandwidth or memory in \
                 bigbrotr.toml gives it more, or collect under [resources.memory_parts], or a higher connections where \
                 the file sets it.",
                wait(w.sockets)
            )
        }
        Some("host_pace") => {
            let key = if w.host_pace_at_key > w.host_pace / 2 {
                "A higher requests_per_minute in bigbrotr.toml can make it faster."
            } else {
                NO_KEY
            };
            format!(
                "History is as fast as the hosts let it ask: {} for the pace of a host. {key}",
                wait(w.host_pace)
            )
        }
        Some("hourly_connections") => format!(
            "History is as fast as the relays let it connect: {} for a new connection. {NO_KEY}",
            wait(w.hourly_connections)
        ),
        Some("relay_wait") => {
            let failed = relays(style, w.relay_wait.into());
            format!(
                "Most of the history that is left is of relays that failed: collect asks {failed} again later. {NO_KEY}"
            )
        }
        Some("own_fault") => {
            let why = match most_wait_for(c) {
                OwnFault::Path => {
                    let over = broken.map_or("", over);
                    format!("Its network takes no new connection{over} now.")
                }
                OwnFault::Clock => {
                    let by = c.auth_clock_off_s.map(|s| format!(" by {s} s"));
                    let by = by.unwrap_or_default();
                    format!("Its clock is off{by}, so it answers no login. Set the clock right.")
                }
                OwnFault::Proxy => "Its Tor proxy does not answer.".to_owned(),
            };
            let left = relays(style, w.own_fault.into());
            format!("Most of the history that is left waits for this host: {left}. {why}")
        }
        Some(_) if c.relays.history_done >= c.relays.history => {
            "The history of every relay is done, but for events that collect still asks by id."
                .to_owned()
        }
        Some(_) => format!("History is as fast as the relays answer. {NO_KEY}"),
    }
}

/// The first signal of the governor that is not calm, with its value: the credit does not rise, though none is past its
/// limit (docs/spec/flow.md#governor). `None`: it rises.
fn not_calm(c: &CollectStatus, chain: Option<f64>, style: &Style) -> Option<String> {
    let g = &c.governor;
    let (Some(parts), Some(merges), Some(chain)) = (g.parts_max, g.merge_pool_share, chain) else {
        return Some("it did not answer the last tick".to_owned());
    };
    let share = percent_whole;
    if f64::from(parts) >= PARTS_CALM {
        let parts = count(style, parts.into());
        Some(format!("{parts} parts, not under {PARTS_CALM:.0}"))
    } else if merges >= MERGES_CALM {
        let (now, calm) = (share(merges), share(MERGES_CALM));
        Some(format!("{now} of its merge threads work, not under {calm}"))
    } else if chain >= CHAIN_CALM {
        let (now, calm) = (share(chain), share(CHAIN_CALM));
        Some(format!(
            "its writes take {now} of the time, not under {calm}"
        ))
    } else {
        None
    }
}

/// Of the relays that a fault of this host holds, those that wait for its proxy.
fn by_proxy(w: &HistoryWaits) -> u32 {
    let others = w.own_fault_clock.saturating_add(w.own_fault_path);
    w.own_fault.saturating_sub(others)
}

/// The fault that most of these relays wait for; of two with as many, the network before the proxy before the clock.
fn most_wait_for(c: &CollectStatus) -> OwnFault {
    let w = &c.history.waits;
    let (path, proxy, clock) = (w.own_fault_path, by_proxy(w), w.own_fault_clock);
    if path > 0 && path >= proxy.max(clock) {
        OwnFault::Path
    } else if clock > proxy {
        OwnFault::Clock
    } else {
        OwnFault::Proxy
    }
}

/// What to do beside `why_no_faster`.
pub(super) fn way_on(c: &CollectStatus) -> Next {
    match c.history.held_by.as_deref() {
        Some("disk") => Next::Run(vec!["bigbrotr status disk".to_owned()]),
        Some("own_fault") => match most_wait_for(c) {
            // It goes on by itself.
            OwnFault::Path => Next::Nothing,
            OwnFault::Clock => Next::Said,
            OwnFault::Proxy => Next::Run(vec!["docker compose up -d".to_owned()]),
        },
        _ => Next::Nothing,
    }
}

/// `half of the relays are done down to 2024-03-01`.
fn reached(doc: &HistoryDoc) -> Vec<String> {
    let day = doc
        .collect
        .as_ref()
        .and_then(|c| c.history.reached.as_deref());
    day.map(|day| format!("half of the relays are done down to {}", inert(day)))
        .into_iter()
        .collect()
}

/// The credit as a share of the most that it can be.
fn speed(doc: &HistoryDoc) -> f64 {
    ratio(doc.credit_bytes, doc.credit_cap_bytes)
}

fn done(doc: &HistoryDoc, style: &Style) -> Vec<String> {
    match &doc.collect {
        Some(c) => history_done(style, c),
        None => vec!["collect has not given a first tick yet".to_owned()],
    }
}

/// `since all · 98,204 of 152,208 months done`; no number before a relay is asked.
fn months(doc: &HistoryDoc, style: &Style) -> Vec<String> {
    let Some(since) = &doc.since else {
        return Vec::new();
    };
    let asked = doc.months.filter(|all| *all > 0);
    let done = asked.zip(doc.months_done).map(|(all, done)| {
        let of = |n: u32| count(style, u64::from(n));
        format!("{} of {} months done", of(done), of(all))
    });
    std::iter::once(format!("since {}", inert(since)))
        .chain(done)
        .collect()
}

/// Each input with its name, its value (`None`: not read) and its threshold.
fn inputs(doc: &HistoryDoc, style: &Style) -> Vec<(Input, &'static str, Option<String>, String)> {
    let n = |v: u64| count(style, v);
    let share = percent_whole;
    let place = doc.most_parts.as_ref().map_or_else(String::new, |p| {
        format!(" in {}/{}", inert(&p.table), inert(&p.partition))
    });
    let mut all = vec![
        (
            Input::Parts,
            "parts",
            doc.parts_max.map(|parts| format!("{}{place}", n(parts))),
            format!("half speed above {PARTS_HOT:.0}, none above {PARTS_STOP:.0}"),
        ),
        (
            Input::Merges,
            "merges",
            doc.merge_pool_share
                .map(|m| format!("{} of their threads busy", share(m))),
            format!("half speed above {}", share(MERGES_HOT)),
        ),
        (
            Input::Chain,
            "writes",
            doc.chain_share.map(|chain| {
                format!(
                    "{:.2} s of each {} s, {}",
                    chain * doc.epoch_s,
                    doc.epoch_s,
                    share(chain)
                )
            }),
            format!("half speed above {}", share(CHAIN_HOT)),
        ),
        (
            Input::Delayed,
            "slowed",
            doc.delayed_inserts
                .map(|d| format!("{} writes in the last tick", n(d))),
            "half speed above 0".to_owned(),
        ),
        (
            Input::Wanted,
            "to fetch",
            Some(format!("{} known ids", n(doc.wanted))),
            format!("the memory holds {}", n(doc.wanted_max)),
        ),
        (
            Input::Disk,
            "disk",
            Some(format!("{} free", disk_size(doc.disk_free_bytes))),
            format!("history stops below {}", disk_size(doc.history_guard_bytes)),
        ),
        (
            Input::Cold,
            "old months",
            doc.cold_bytes
                .map(|b| format!("{} not yet written", bytes(b))),
            doc.cold_quota_bytes.map_or_else(
                || "history waits when its half is full".to_owned(),
                |quota| format!("history waits when its half of {} is full", bytes(quota)),
            ),
        ),
        (
            Input::Memory,
            "memory",
            doc.memory_bytes.map(bytes),
            doc.memory_limit_bytes.map_or_else(
                || "history waits when its part is full".to_owned(),
                |limit| format!("history waits at {}", bytes(limit / 8 * 7)),
            ),
        ),
    ];
    all.extend(doc.transfer.map(|t| {
        (
            Input::Transfer,
            "traffic",
            Some(format!("{} today", disk_size(t.today_bytes))),
            match t.quota_bytes {
                0 => "the cap leaves history none".to_owned(),
                quota => format!(
                    "history waits at {} now, at {} in the day",
                    disk_size(t.come_bytes),
                    disk_size(quota)
                ),
            },
        )
    }));
    all
}

/// What took the traffic of history, and when it goes on.
fn traffic(t: &DayTransfer, now_ms: i64) -> String {
    const DAY_MS: i64 = 86_400_000;
    let Some(at) = t.goes_on_ms else {
        return "live alone uses more traffic than transfer_per_month gives".to_owned();
    };
    let days = at.div_euclid(DAY_MS) - now_ms.div_euclid(DAY_MS);
    if t.quota_bytes > 0 && days == 0 {
        let at = hour_minute(at);
        return format!("it has used the traffic that it has got so far, and goes on at {at} UTC");
    }
    if t.quota_bytes > 0 && days == 1 {
        return "it has used the traffic of today, and goes on at 00:00 UTC".to_owned();
    }
    let at = minute(at);
    if is_used(t.month_bytes, t.cap_bytes) {
        format!("the traffic of this month is at transfer_per_month, until {at} UTC")
    } else {
        format!("live alone uses what transfer_per_month leaves, at this pace until {at} UTC")
    }
}

/// How history gets on again, for one limit that holds it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    /// A command that says more.
    Look(&'static str),
    /// A larger value of a key of `bigbrotr.toml`, which is a decision of the person.
    Raise(&'static str),
}
use Way::{Look, Raise};

/// Why the speed is below its most, one reason for each limit that holds it, and the way on. `Wanted` holds the NIP-77
/// lists, not the speed.
fn held(doc: &HistoryDoc) -> Vec<(String, Way)> {
    let held = |input| doc.held_by.contains(&input);
    let mut why = Vec::new();
    if held(Input::Disk) {
        why.push((
            "the disk is almost full".to_owned(),
            Look("bigbrotr status disk"),
        ));
    }
    let slow = [Input::Parts, Input::Merges, Input::Chain, Input::Delayed];
    if slow.into_iter().any(held) {
        why.push((
            "the database cannot keep up with the writes, mostly because of a slow disk or too little memory"
                .to_owned(),
            Raise(MEMORY),
        ));
    }
    if held(Input::Cold) {
        why.push((
            "the events of old months fill their part of the memory until they are written"
                .to_owned(),
            Raise(MEMORY),
        ));
    }
    if held(Input::Memory) {
        let below = doc.memory_limit_bytes.map_or_else(
            || "3/4 of its limit".to_owned(),
            |limit| bytes(limit / 4 * 3),
        );
        why.push((
            format!("its part of the memory is full until collect uses less than {below}"),
            Raise(MEMORY),
        ));
    }
    if let Some(t) = doc.transfer.filter(|_| held(Input::Transfer)) {
        why.push((traffic(&t, doc.as_of_ms), Raise("transfer_per_month")));
    }
    why
}

/// What history does now, why it is slow, and how it goes on.
fn answer(doc: &HistoryDoc, style: &Style) -> (String, Next) {
    let Some(c) = doc.collect.as_ref().filter(|c| runs(c.state)) else {
        let why = "History does not go on, because collect does not run.";
        return (why.to_owned(), Next::Run(vec![Service::Collect.start()]));
    };
    if let Some((late, fix)) = late(c.state, c.heartbeat_age_s, c.held_by.as_deref()) {
        let why = format!("{late} The numbers below are of its last tick.");
        return (why, Next::Run(vec![fix]));
    }
    if c.held_by.as_deref() == Some(PRUNE) {
        let why = "History waits with collect for a prune, and goes on by itself when it ends.";
        return (why.to_owned(), Next::Nothing);
    }
    if let Some(why) = asks_nobody(c, doc.asks) {
        return (why.to_owned(), Next::Nothing);
    }
    let why = held(doc);
    if !why.is_empty() {
        let stopped = [Input::Disk, Input::Cold, Input::Memory, Input::Transfer]
            .iter()
            .any(|input| doc.held_by.contains(input));
        let how = if stopped || doc.credit_bytes == 0 {
            "History waits"
        } else {
            "History is slow"
        };
        let reasons: Vec<&str> = why.iter().map(|(reason, _)| reason.as_str()).collect();
        let mut ways: Vec<String> = Vec::new();
        let mut raise: Vec<&str> = Vec::new();
        // the reason of the traffic says when it goes on
        let itself = if why.iter().any(|(_, way)| *way == Raise(MEMORY)) {
            "It goes on by itself; a"
        } else {
            "A"
        };
        for (_, way) in &why {
            match way {
                Look(command) => ways.push((*command).to_owned()),
                Raise(key) if !raise.contains(key) => raise.push(key),
                Raise(_) => {}
            }
        }
        if [Input::Cold, Input::Memory]
            .iter()
            .any(|i| doc.held_by.contains(i))
        {
            raise.push(OF_COLLECT);
        }
        let mut more = String::new();
        if !raise.is_empty() {
            let _ = write!(
                more,
                " {itself} higher {} in bigbrotr.toml gives it more, once the file is applied.",
                raise.join(" or ")
            );
            ways.push(APPLY.to_owned());
        }
        if style.detail
            && [Input::Parts, Input::Merges, Input::Chain]
                .iter()
                .any(|i| doc.held_by.contains(i))
        {
            let _ = write!(
                more,
                " Full speed comes back below {PARTS_CALM:.0} parts, {:.0} % of the merge threads and {:.0} % of \
                 the time of a write.",
                MERGES_CALM * 100.0,
                CHAIN_CALM * 100.0
            );
        }
        let why = format!("{how}: {}.{more}", reasons.join("; "));
        return (why, Next::Run(ways));
    }
    if c.relays.history_done >= c.relays.history {
        let why = "The history of every relay is done.";
        return (why.to_owned(), Next::Nothing);
    }
    let wanted = if doc.held_by.contains(&Input::Wanted) {
        " It fetches the ids that it knows before it asks for more."
    } else {
        ""
    };
    let broken = doc.network_broken;
    let speed = why_no_faster(
        c,
        doc.bandwidth_bytes_per_s,
        doc.chain_share,
        doc.connections.zip(doc.connections_max),
        broken,
        style,
    );
    (format!("{speed}{wanted}"), way_on(c))
}
