//! `bigbrotr status history` (docs/spec/cli.md#status, docs/spec/flow.md#governor): what history does now, how far it
//! is, and each limit of its speed beside the value of the last tick.

use std::fmt::Write;

use bigbrotr_core::service::Service;
use bigbrotr_store::ops::APPLY;
use bigbrotr_store::transfer::is_used;

use super::super::form::{
    age_between, bytes, count, disk_size, hour_minute, minute, percent_whole, ratio,
};
use super::super::inert::inert;
use super::super::screen::Screen;
use super::{LABEL, NO_COLLECT, Next, history_done, late, runs};
use crate::cli::Style;
use crate::status::PRUNE;
use crate::status::parts::{DayTransfer, HistoryDoc, Input};
use crate::status::stages::{
    CHAIN_CALM, CHAIN_HOT, MERGES_CALM, MERGES_HOT, PARTS_CALM, PARTS_HOT, PARTS_STOP,
};

/// The command of the screen.
const OWN: &str = "bigbrotr status history";
/// The key of the memory of every service.
const MEMORY: &str = "memory under [resources]";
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
    s.row("history", &[done(doc, style), months(doc, style)]);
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
    if c.relays.history == 0 {
        let why = match doc.asks {
            true => {
                "History has asked no relay yet: each one waits for its first probe, and joins by itself."
            }
            false => "There is no history to fetch: the file asks for none.",
        };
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
    let why = if doc.credit_bytes < doc.credit_cap_bytes {
        let speed = percent_whole(speed(doc));
        format!("History goes on at {speed} of its full speed and gets faster.{wanted}")
    } else {
        format!("History goes on at full speed.{wanted}")
    };
    (why, Next::Nothing)
}
