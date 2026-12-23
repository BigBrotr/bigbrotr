//! `bigbrotr status disk` (docs/spec/cli.md#errors, docs/spec/flow.md#disk): whether there is room, what stops at which
//! free space, what a prune can drop now, and the ways forward.

use bigbrotr_core::doc::RoleState;
use bigbrotr_store::ops::APPLY;

use super::super::form::{DOT, age_between, count, disk_size, percent_whole, ratio, word};
use super::super::inert::{inert, inert_line};
use super::super::screen::Screen;
use super::{
    LABEL, NOTHING_LOST, WAITS_FOR_PRUNE, days_words, last_tick, late, runs, start, state_mark,
};
use crate::cli::Style;
use crate::site::docs;
use crate::status::parts::{DiskDoc, Months};
use crate::status::{PRUNE, STALE_MS};

/// The columns of the table of thresholds, after an indent of two spaces.
const WHEN: usize = 21;
const WHAT: usize = 37;
/// The column of what a way forward does.
const EFFECT: usize = 22;

pub(crate) fn disk(doc: &DiskDoc, style: &Style) -> String {
    let mut s = Screen::new(style, LABEL);
    answer(&mut s, doc);
    let mark = if doc.free_bytes < doc.collection_guard_bytes {
        format!(" {}", style.fail())
    } else if doc.free_bytes < doc.alert_bytes {
        format!(" {}", style.attention())
    } else {
        String::new()
    };
    let mut free = vec![vec![format!(
        "{} free of {}{mark}",
        disk_size(doc.free_bytes),
        disk_size(doc.volume_bytes)
    )]];
    if old(doc) {
        let age = age_between(doc.governor_tick_ms, doc.as_of_ms);
        free.push(vec![format!("read {age} ago")]);
    }
    s.row("disk", &free);
    if !doc.collects {
        s.row(
            "collect",
            &[vec!["does not run: every kind is skip".to_owned()]],
        );
    } else if let Some(c) = doc.collect.as_ref().filter(|c| !runs(c.state)) {
        let tick = vec![last_tick(c.heartbeat_age_s)];
        s.state("collect", state_mark(c.state), &word(&c.state), &[tick]);
    }
    let of_volume = |bytes: u64| {
        format!(
            "{} ({})",
            disk_size(bytes),
            percent_whole(ratio(bytes, doc.volume_bytes))
        )
    };
    s.row(
        "used by",
        &[vec![
            format!("clickhouse {}", of_volume(doc.used_bytes)),
            format!("other files {}", of_volume(doc.other_bytes)),
        ]],
    );
    s.row("growth", &[growth(doc)]);
    s.text(&label(style, "guard"), &setting(doc));
    s.gap();
    thresholds(&mut s, style, doc);
    s.gap();
    months(&mut s, style, doc.months.as_ref());
    s.gap();
    ways(&mut s, style, doc);
    s.end()
}

/// Whether there is room, and what the disk stops now.
fn answer(s: &mut Screen<'_>, doc: &DiskDoc) {
    let held_by = doc.collect.as_ref().and_then(|c| c.held_by.as_deref());
    if held_by == Some(PRUNE) {
        s.answer::<&str>(
            &format!(
                "A prune runs, and the numbers below are not yet of its end. {WAITS_FOR_PRUNE}"
            ),
            &[],
        );
        return;
    }
    let ticks = |state| runs(state) && state != RoleState::Late;
    let runs = doc.collect.as_ref().is_some_and(|c| ticks(c.state)) && !old(doc);
    let text = if history_stops(doc) {
        let stops = match (runs, collection_stops(doc)) {
            (false, _) => "",
            (true, true) => ": nothing new is stored",
            (true, false) => ": history waits, and new events are still stored",
        };
        format!("The disk is almost full{stops}. {NOTHING_LOST} Make room: the ways are below.")
    } else if doc.free_bytes < doc.alert_bytes {
        format!(
            "The disk fills up: history stops when less than {} is free. Make room: the ways are below.",
            disk_size(doc.history_guard_bytes)
        )
    } else {
        let left = doc
            .days_to_history_guard
            .filter(|days| *days > 0)
            .map(|days| format!(", for about {} at this growth", days_words(days)));
        format!(
            "The disk has room{}. Nothing to do.",
            left.unwrap_or_default()
        )
    };
    if runs || !doc.collects {
        s.answer::<&str>(&text, &[]);
        return;
    }
    let text = text.trim_end_matches(" Nothing to do.");
    if let Some((late, fix)) = doc
        .collect
        .as_ref()
        .and_then(|c| late(c.state, c.heartbeat_age_s, c.held_by.as_deref()))
    {
        s.answer(&format!("{text} {late}"), &[fix]);
        return;
    }
    let collect = if doc.collect.is_some() {
        "Collect does not run: nothing new is stored."
    } else {
        "Collect has not started yet: nothing is stored."
    };
    s.answer(&format!("{text} {collect}"), &start("collect"));
}

/// A guard holds until the free space is above its margin (docs/spec/flow.md#disk), so the governor says it.
fn history_stops(doc: &DiskDoc) -> bool {
    doc.guard != "none" || doc.free_bytes < doc.history_guard_bytes
}

fn collection_stops(doc: &DiskDoc) -> bool {
    doc.guard == "collection" || doc.free_bytes < doc.collection_guard_bytes
}

/// The reading is of a governor that ticks no more, so it is not the state of now.
fn old(doc: &DiskDoc) -> bool {
    doc.as_of_ms.saturating_sub(doc.governor_tick_ms) > STALE_MS
}

fn label(style: &Style, name: &str) -> String {
    if style.tty {
        format!("{name:<LABEL$}")
    } else {
        name.to_owned()
    }
}

/// `clickhouse +1.4 GB/day over 7 days · about 6 years left`.
fn growth(doc: &DiskDoc) -> Vec<String> {
    let Some(per_day) = doc.growth_bytes_per_day else {
        return vec!["not known yet".to_owned()];
    };
    let mut facts = vec![format!(
        "clickhouse +{}/day over 7 days",
        disk_size(per_day)
    )];
    facts.extend(
        doc.days_to_history_guard
            .filter(|days| *days > 0)
            .map(|days| format!("about {} left", days_words(days))),
    );
    facts
}

/// `disk_free_min = auto: 1.2 × the largest record partition (events/202705, 26 GB) = 31 GB`.
fn setting(doc: &DiskDoc) -> String {
    let min = &doc.disk_free_min;
    let bytes = disk_size(min.bytes);
    let why = match (&min.largest_partition, min.setting.as_str()) {
        (Some(p), "auto") => format!(
            "auto: 1.2 × the largest record partition ({}/{}, {}), 10 GB at least = {bytes}",
            inert(&p.table),
            inert(&p.partition),
            disk_size(p.bytes)
        ),
        (None, "auto") => format!("auto = {bytes}"),
        (_, size) => format!("{} = {bytes}", inert(size)),
    };
    format!("disk_free_min = {why}")
}

/// One row for each threshold, the highest first: what stops there, and what holds now.
fn thresholds(s: &mut Screen<'_>, style: &Style, doc: &DiskDoc) {
    let room = |at: u64, reached: bool, word: &str| {
        if reached {
            word.to_owned()
        } else {
            format!("{} above it", disk_size(doc.free_bytes.saturating_sub(at)))
        }
    };
    let rows = [
        (
            doc.alert_bytes,
            "alert DiskLow",
            room(doc.alert_bytes, doc.free_bytes < doc.alert_bytes, "firing"),
        ),
        (
            doc.history_guard_bytes,
            "history, audit, rebuild, compaction",
            room(doc.history_guard_bytes, history_stops(doc), "stopped"),
        ),
        (
            doc.collection_guard_bytes,
            "every live subscription",
            room(doc.collection_guard_bytes, collection_stops(doc), "stopped"),
        ),
        (
            doc.refuse_bytes,
            "ClickHouse refuses inserts",
            room(
                doc.refuse_bytes,
                doc.free_bytes < doc.refuse_bytes,
                "refused",
            ),
        ),
    ];
    if style.tty {
        s.line(&format!(
            "  {:<WHEN$}{:<WHAT$}{}",
            "when free space is",
            "what stops",
            if old(doc) { "then" } else { "now" }
        ));
    }
    for (at, what, now) in rows {
        if style.tty {
            let when = format!("  below {}", disk_size(at));
            s.line(&format!("  {when:<WHEN$}{what:<WHAT$}{now}"));
        } else {
            s.line(&format!("below\t{at}\t{what}\t{now}"));
        }
    }
}

/// The whole months that go at once, the oldest first, then the sum of the rest.
fn months(s: &mut Screen<'_>, style: &Style, months: Option<&Months>) {
    let title = "whole months that prune --before can drop at once";
    let Some(m) = months.filter(|m| m.count > 0) else {
        let none = if months.is_some() {
            "no whole month before this one"
        } else {
            "whole months to drop: not read"
        };
        s.line(none);
        return;
    };
    if style.tty {
        s.line(title);
    }
    let mut row = |name: &str, events: u64, sightings: u64| {
        let facts = [
            format!("events {}", disk_size(events)),
            format!("sightings {}", disk_size(sightings)),
        ];
        if style.tty {
            s.line(&format!("  {name:<13}{}", facts.join(DOT)));
        } else {
            s.line(&format!("month\t{name}\t{}", facts.join("\t")));
        }
    };
    let (mut events, mut sightings) = (m.events_bytes, m.sightings_bytes);
    for month in &m.oldest {
        row(
            &inert_line(&month.month),
            month.events_bytes,
            month.sightings_bytes,
        );
        events = events.saturating_sub(month.events_bytes);
        sightings = sightings.saturating_sub(month.sightings_bytes);
    }
    let named = u64::try_from(m.oldest.len()).unwrap_or(u64::MAX);
    if m.count > named {
        let more = format!("{} more", count(style, m.count - named));
        row(&more, events, sightings);
    }
}

/// What a person can do, the most likely first: each a whole command or act, and what it does under it.
fn ways(s: &mut Screen<'_>, style: &Style, doc: &DiskDoc) {
    let resumes = match (doc.guard.as_str(), &doc.collect) {
        ("none", _) => "more room before each threshold",
        ("collection", Some(c)) if runs(c.state) => {
            "collection resumes within 60 s; nothing to restart"
        }
        (_, Some(c)) if runs(c.state) => "history resumes within 60 s; nothing to restart",
        _ => "nothing resumes until collect runs again",
    };
    let mut ways = vec![(
        "free space on this file system, or grow it".to_owned(),
        resumes.to_owned(),
    )];
    if let Some(before) = doc.months.as_ref().and_then(|m| m.before.as_deref()) {
        let before = inert_line(before);
        ways.push((
            format!("bigbrotr prune --before {before} --dry-run"),
            format!(
                "what dropping the months before {before} frees (move since forward first); the other prune forms \
                 free space only above the history guard"
            ),
        ));
    }
    ways.push((
        "a lower level in [collect.kinds]".to_owned(),
        format!("keep less from now on, after\n{APPLY}"),
    ));
    ways.push((
        "move the data to a bigger disk".to_owned(),
        docs(&doc.bigbrotr, "disk#move"),
    ));
    if style.tty {
        s.line("ways forward");
    }
    for (way, effect) in ways {
        if style.tty {
            s.line(&format!("    {way}"));
            for part in effect.lines() {
                s.text(&" ".repeat(EFFECT), part);
            }
        } else {
            s.line(&format!("way\t{way}\t{}", effect.replace('\n', " ")));
        }
    }
}
