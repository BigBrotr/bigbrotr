//! `bigbrotr status disk` (docs/spec/cli.md#errors, docs/spec/flow.md#disk): whether there is room, which tables take it,
//! what stops at which free space, what a prune can drop now, and the ways forward.

use bigbrotr_core::doc::RoleState;
use bigbrotr_core::service::Service;
use bigbrotr_store::ops::APPLY;

use super::super::form::{
    Columns, DASH, DOT, age_between, bytes, count, disk_size, percent_whole, ratio, table, whole,
    word,
};
use super::super::inert::{inert, inert_line};
use super::super::screen::{Screen, words};
use super::{
    LABEL, NOTHING_LOST, Next, WAITS_FOR_PRUNE, days_words, fires, last_tick, late, runs,
    state_mark, told,
};
use crate::alerts::DISK_DAYS;
use crate::cli::Style;
use crate::site::docs;
use crate::status::parts::{DiskDoc, Fires, Months};
use crate::status::{PRUNE, STALE_MS};

/// The columns of the table of thresholds, after an indent of two spaces.
const WHEN: usize = 21;
const WHAT: usize = 37;
/// The column of what a way forward does.
const EFFECT: usize = 22;
/// The tables that a terminal names.
const NAMED: usize = 8;

pub(crate) fn disk(doc: &DiskDoc, style: &Style) -> String {
    let mut s = Screen::new(style, LABEL);
    let (sentence, next) = answer(doc);
    let others: Vec<Fires> = doc
        .alerts
        .iter()
        .flatten()
        .filter(|a| a.name != LOW)
        .cloned()
        .collect();
    let sentence = told(&others) + &sentence;
    super::answer(&mut s, Some(&doc.verdict), super::DISK, &sentence, next);
    let alerts = doc.alerts.as_deref().unwrap_or_default();
    fires(&mut s, style, &doc.verdict, alerts, super::DISK);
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
        let age = age_between(doc.free_ms, doc.as_of_ms);
        free.push(vec![format!("read {age} ago")]);
    }
    s.row("disk", &free);
    if !doc.collects {
        s.row("collect", &[vec!["does not run".to_owned()]]);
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
    // While there is room, nobody has to make some: a terminal has the two free spaces that matter, and `-v` the rest.
    if style.tty && !style.detail && has_room(doc) {
        let below = |what: &str, at: u64| format!("{what} below {} free", disk_size(at));
        s.row(
            "stops",
            &[vec![
                below("history", doc.history_guard_bytes),
                below("live", doc.collection_guard_bytes),
            ]],
        );
        s.gap();
        tables(&mut s, style, doc);
        s.gap();
        s.more(DETAIL);
        return s.end();
    }
    s.text(&label(style, "guard"), &setting(doc));
    s.gap();
    thresholds(&mut s, style, doc);
    s.gap();
    months(&mut s, style, doc.months.as_ref());
    s.gap();
    tables(&mut s, style, doc);
    s.gap();
    ways(&mut s, style, doc);
    s.end()
}

/// The command of the whole screen.
const DETAIL: &str = "bigbrotr status disk -v";

/// The alert of the disk, whose sentence is that of the numbers.
const LOW: &str = "DiskLow";

/// The alert fires, also while every threshold is far: the growth reaches the first one in some days.
fn is_low(doc: &DiskDoc) -> bool {
    doc.alerts.iter().flatten().any(|a| a.name == LOW)
}

/// The growth reaches the history guard as soon as the alert says, also while no maintain evaluates it.
fn fills(doc: &DiskDoc) -> bool {
    let days = doc.days_to_history_guard;
    is_low(doc) || days.is_some_and(|days| u64::from(days) < DISK_DAYS)
}

/// No threshold is reached, none holds, and none is near.
fn has_room(doc: &DiskDoc) -> bool {
    doc.free_bytes >= doc.alert_bytes && !history_stops(doc) && !fills(doc)
}

/// What each table holds, the largest first; without `-v` a terminal names the first ones and sums the others.
fn tables(s: &mut Screen<'_>, style: &Style, doc: &DiskDoc) {
    let Some(all) = &doc.tables else {
        s.line("the sizes of the tables: not read");
        return;
    };
    if all.is_empty() {
        s.line("no table has a row yet");
        return;
    }
    let size = |n: u64| {
        if style.tty { bytes(n) } else { n.to_string() }
    };
    let named = if style.tty && !style.detail {
        NAMED
    } else {
        usize::MAX
    };
    let mut rows: Vec<Vec<String>> = all
        .iter()
        .take(named)
        .map(|t| {
            vec![
                inert_line(&t.table),
                count(style, t.rows),
                size(t.bytes),
                each_row(t.bytes, t.rows),
            ]
        })
        .collect();
    let others = all.get(named..).unwrap_or_default();
    if !others.is_empty() {
        let bytes = others.iter().map(|t| t.bytes).sum();
        let others = u64::try_from(others.len()).unwrap_or(u64::MAX);
        let name = format!("{} more", count(style, others));
        rows.push(vec![name, String::new(), size(bytes), String::new()]);
    }
    if !style.tty {
        for row in rows {
            s.line(&format!("table\t{}", row.join("\t")));
        }
        return;
    }
    let columns = Columns {
        header: &["TABLE", "ROWS", "SIZE", "EACH ROW"],
        right: &[1, 2, 3],
        cut: Some(0),
        ..Columns::default()
    };
    let mut text = String::new();
    table(&mut text, style, "  ", &columns, &rows);
    for line in text.lines() {
        s.line(line);
    }
}

/// `270 B`, `8.6 B`: what a row takes; `—` for a table with no row.
fn each_row(bytes: u64, rows: u64) -> String {
    if rows == 0 {
        return DASH.to_owned();
    }
    let each = ratio(bytes, rows);
    if each < 99.95 {
        format!("{each:.1} B")
    } else {
        super::super::form::bytes(whole(each.round()))
    }
}

/// Whether there is room, and what the disk stops now.
fn answer(doc: &DiskDoc) -> (String, Next) {
    let collect = doc.collect.as_ref();
    if collect.and_then(|c| c.held_by.as_deref()) == Some(PRUNE) {
        let why = "A prune runs, and the numbers below are not yet of its end.";
        return (format!("{why} {WAITS_FOR_PRUNE}"), Next::Nothing);
    }
    let ticks = collect.is_some_and(|c| runs(c.state) && c.state != RoleState::Late);
    let (text, next) = if history_stops(doc) {
        let stops = match (ticks, collection_stops(doc)) {
            (false, _) => "",
            (true, true) => ": nothing new is stored",
            (true, false) => ": history waits, and new events are still stored",
        };
        let refusal = match doc.refusal_off {
            true => format!(
                "ClickHouse refuses no insert until {} are free again, so that a removal can end. ",
                disk_size(doc.refuse_bytes)
            ),
            false => String::new(),
        };
        let ways = "Make room: the ways are below.";
        let text = format!("The disk is almost full{stops}. {NOTHING_LOST} {refusal}{ways}");
        (text, Next::Said)
    } else if doc.free_bytes < doc.alert_bytes {
        let text = format!(
            "The disk fills up: history stops when less than {} is free. Make room: the ways are below.",
            disk_size(doc.history_guard_bytes)
        );
        (text, Next::Said)
    } else if fills(doc) {
        let when = match doc.days_to_history_guard {
            None => ".".to_owned(),
            Some(0) => ": at this growth history stops within a day.".to_owned(),
            Some(days) => {
                let days = days_words(days);
                format!(": at this growth history stops in about {days}.")
            }
        };
        let text = format!("The disk fills up{when} Make room: the ways are below.");
        (text, Next::Said)
    } else {
        let left = doc
            .days_to_history_guard
            .map(|days| format!(", for about {} at this growth", days_words(days)));
        let text = format!("The disk has room{}.", left.unwrap_or_default());
        (text, Next::Nothing)
    };
    if ticks || !doc.collects {
        return (text, next);
    }
    if let Some((late, fix)) =
        collect.and_then(|c| late(c.state, c.heartbeat_age_s, c.held_by.as_deref()))
    {
        return (format!("{text} {late}"), Next::Run(vec![fix]));
    }
    let collect = match collect {
        Some(_) => "Collect does not run: nothing new is stored.",
        None => "Collect has not started yet: nothing is stored.",
    };
    (
        format!("{text} {collect}"),
        Next::Run(vec![Service::Collect.start()]),
    )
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
    doc.as_of_ms.saturating_sub(doc.free_ms) > STALE_MS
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
            "nothing yet: the alert fires",
            room(
                doc.alert_bytes,
                doc.free_bytes < doc.alert_bytes || is_low(doc),
                "firing",
            ),
        ),
        (
            doc.history_guard_bytes,
            "history, audit, imports, rebuilds, compaction, ranking, monthly statistics",
            room(doc.history_guard_bytes, history_stops(doc), "stopped"),
        ),
        (
            doc.collection_guard_bytes,
            "every live subscription, daily statistics",
            room(doc.collection_guard_bytes, collection_stops(doc), "stopped"),
        ),
        (
            doc.refuse_bytes,
            "ClickHouse refuses inserts",
            room(
                doc.refuse_bytes,
                doc.free_bytes < doc.refuse_bytes,
                if doc.refusal_off { "off" } else { "refused" },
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
            let mut lines = words(what, WHAT - 2).into_iter();
            let first = lines.next().unwrap_or_default();
            s.line(&format!("  {when:<WHEN$}{first:<WHAT$}{now}"));
            for more in lines {
                s.line(&format!("  {:<WHEN$}{more}", ""));
            }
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
            s.line(&format!("  {name:<11}  {}", facts.join(DOT)));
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
