//! `bigbrotr status history` (docs/spec/cli.md#status, docs/spec/flow.md#governor): how far history is, each input of
//! the history credit against its threshold, and what holds the credit.

use super::super::form::{age_between, bytes, count, disk_size, minute, percent_whole, ratio};
use super::super::inert::inert;
use super::super::mark::Mark;
use super::super::screen::Screen;
use super::{LABEL, history_done, no_collect, runs, start};
use crate::cli::Style;
use crate::status::parts::{DayTransfer, HistoryDoc, Input};
use crate::status::stages::{
    CHAIN_CALM, CHAIN_HOT, MERGES_CALM, MERGES_HOT, PARTS_CALM, PARTS_HOT, PARTS_STOP,
};

/// The column of the values of the inputs, after an indent of two spaces.
const VALUE: usize = 14;
/// A value that the last tick did not read (docs/spec/api.md#res-status).
const NOT_READ: &str = "not read";

pub(crate) fn history(doc: &HistoryDoc, style: &Style) -> String {
    let mut s = Screen::new(style, LABEL);
    if !doc.collects {
        no_collect(&mut s, false);
        return s.end();
    }
    s.row("history", &[done(doc, style), windows(doc, style)]);
    let credit = if doc.credit_cap_bytes == 0 {
        "no credit: the last tick is of a job, not of collect".to_owned()
    } else {
        let share = percent_whole(ratio(doc.credit_bytes, doc.credit_cap_bytes));
        match doc.credit_zero_since_ms {
            Some(since) => format!("credit {share} for {}", age_between(since, doc.as_of_ms)),
            None => format!("credit {share} of {}", bytes(doc.credit_cap_bytes)),
        }
    };
    s.row("governor", &[vec![credit]]);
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
    answer(&mut s, doc, style);
    s.end()
}

fn done(doc: &HistoryDoc, style: &Style) -> Vec<String> {
    match &doc.collect {
        Some(c) => history_done(style, c),
        None => vec!["collect has not given a first tick yet".to_owned()],
    }
}

/// `since all · open windows 2026-11 → 2027-05`.
fn windows(doc: &HistoryDoc, style: &Style) -> Vec<String> {
    let Some(since) = &doc.since else {
        return Vec::new();
    };
    let open = match (&doc.open_from, &doc.open_to) {
        (Some(from), Some(to)) if from == to => format!("open window {}", inert(from)),
        (Some(from), Some(to)) => format!(
            "open windows {} {} {}",
            inert(from),
            Mark::To.show(style),
            inert(to)
        ),
        _ => "no open window".to_owned(),
    };
    vec![format!("since {}", inert(since)), open]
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
            "parts max",
            doc.parts_max.map(|parts| format!("{}{place}", n(parts))),
            format!("halves above {PARTS_HOT:.0}, zero above {PARTS_STOP:.0}"),
        ),
        (
            Input::Merges,
            "merges",
            doc.merge_pool_share
                .map(|m| format!("{} of the pool", share(m))),
            format!("halves above {}", share(MERGES_HOT)),
        ),
        (
            Input::Chain,
            "chain",
            doc.chain_share.map(|chain| {
                format!(
                    "{:.2} s of {} s, {}",
                    chain * doc.epoch_s,
                    doc.epoch_s,
                    share(chain)
                )
            }),
            format!("halves above {}", share(CHAIN_HOT)),
        ),
        (
            Input::Delayed,
            "delayed",
            doc.delayed_inserts
                .map(|d| format!("{} inserts in the last tick", n(d))),
            "halves above 0".to_owned(),
        ),
        (
            Input::Wanted,
            "wanted",
            Some(n(doc.wanted)),
            format!("no new NIP-77 session above {}", n(doc.wanted_max)),
        ),
        (
            Input::Disk,
            "disk",
            Some(format!("{} free", disk_size(doc.disk_free_bytes))),
            format!("history stops below {}", disk_size(doc.history_guard_bytes)),
        ),
        (
            Input::Cold,
            "cold rows",
            doc.cold_bytes.map(bytes),
            format!("history waits at {}", bytes(doc.cold_quota_bytes)),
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
            "transfer",
            Some(format!("{} today", disk_size(t.today_bytes))),
            match t.quota_bytes {
                0 => "the cap leaves history none".to_owned(),
                quota => format!("history waits at {}", disk_size(quota)),
            },
        )
    }));
    all
}

/// What took the traffic of history, and when history goes on.
fn traffic(t: &DayTransfer, now_ms: i64) -> String {
    const DAY_MS: i64 = 86_400_000;
    let Some(at) = t.next_quota_ms else {
        return "live alone uses more than the cap gives: history waits until live takes less."
            .to_owned();
    };
    if t.quota_bytes > 0 && at.div_euclid(DAY_MS) == now_ms.div_euclid(DAY_MS) + 1 {
        return "history has used the traffic of today: it goes on at 00:00 UTC.".to_owned();
    }
    let at = minute(at);
    if t.month_bytes >= t.cap_bytes {
        format!("the traffic of this month is at its cap: history waits until {at} UTC.")
    } else {
        format!(
            "live alone uses what the cap leaves of this month: history waits, at this pace until {at} UTC."
        )
    }
}

/// The sentences of what holds the credit, each with when it ends and the command to go on with.
fn answer(s: &mut Screen<'_>, doc: &HistoryDoc, style: &Style) {
    let stopped = doc.collect.as_ref().is_none_or(|c| !runs(c.state));
    let arrow = format!("{} ", Mark::To.show(style));
    let mut say = |text: &str, more: &[String], fix: &[String]| {
        s.text(&arrow, text);
        for line in more {
            if style.tty {
                s.text("  ", line);
            } else {
                s.text(&arrow, line);
            }
        }
        s.fix(2, fix);
    };
    let held = |input| doc.held_by.contains(&input);
    let to = |command: &str| [command.to_owned()];
    // `wanted` holds the NIP-77 sessions, not the credit.
    let credit_held = doc.held_by.iter().any(|input| *input != Input::Wanted);
    if stopped {
        say(
            "collect does not run, so history does not go on.",
            &[],
            &start("collect"),
        );
        return;
    }
    if held(Input::Parts) || held(Input::Merges) || held(Input::Delayed) {
        say(
            "merges are behind the inserts.",
            &[
                format!(
                    "Credit comes back when parts < {PARTS_CALM:.0} and merges < {:.0} %.",
                    MERGES_CALM * 100.0
                ),
                "Usual cause: an HDD under ClickHouse, or memory below the computed need."
                    .to_owned(),
            ],
            &to("bigbrotr config check"),
        );
    }
    if held(Input::Chain) {
        say(
            "the write chain takes too much of its epoch.",
            &[format!(
                "Credit comes back when the chain is below {:.0} % of the epoch.",
                CHAIN_CALM * 100.0
            )],
            &to("bigbrotr status collect"),
        );
    }
    if held(Input::Wanted) {
        say(
            "no new NIP-77 session starts until wanted ids are fetched.",
            &[],
            &to("bigbrotr status collect"),
        );
    }
    if held(Input::Disk) {
        say(
            "the disk is at the history guard: history stops.",
            &[],
            &to("bigbrotr status disk"),
        );
    }
    if held(Input::Cold) {
        say(
            "the cold rows hold history: it waits until they are written.",
            &[format!(
                "History goes on below {}; more memory gives a larger quota.",
                bytes(doc.cold_quota_bytes / 4 * 3)
            )],
            &to("bigbrotr config check"),
        );
    }
    if held(Input::Memory) {
        let below = doc.memory_limit_bytes.map_or_else(
            || "3/4 of the limit of collect".to_owned(),
            |limit| bytes(limit / 4 * 3),
        );
        say(
            "the memory of history is full: its sessions have ended.",
            &[format!(
                "History goes on when its windows are closed and collect uses less than {below}; more memory gives it more."
            )],
            &to("bigbrotr config check"),
        );
    }
    if let Some(t) = doc.transfer.filter(|_| held(Input::Transfer)) {
        say(
            &traffic(&t, doc.as_of_ms),
            &["A higher transfer_per_month in bigbrotr.toml gives more:".to_owned()],
            &to("bigbrotr config env && docker compose up -d"),
        );
    }
    if credit_held {
        return;
    }
    if doc.credit_bytes < doc.credit_cap_bytes {
        say(
            "nothing holds the credit now.",
            &[format!(
                "It climbs 5 % at each calm tick: below {PARTS_CALM:.0} parts, {:.0} % of merges, {:.0} % of the epoch.",
                MERGES_CALM * 100.0,
                CHAIN_CALM * 100.0
            )],
            &[],
        );
    } else {
        say("nothing holds the credit.", &[], &[]);
    }
}
