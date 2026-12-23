//! The text of `bigbrotr.config.check/1` (docs/spec/config.md#config-check): on a terminal the values under the tables
//! of the file, then what they give, in 80 columns; in a pipe one tab-separated row per value, never cut.

use std::fmt::Write;

use serde_json::Value;

use super::form::{
    Columns, DOT, about, about_bytes, disk_size, first_items, gb, gb_short, gb1, minute, runway,
    table, thousands,
};
use super::inert::{inert, wide};
use super::plural;
use super::screen::{WIDTH, words};
use crate::cli::Style;
use crate::config::edit::Change;
use crate::config::{Cause, Finding, GIB, NO_FILE, Setting, kinds};
use crate::date::Date;
use crate::deploy::{self, FilesPlan};
use crate::doc::{
    CollectPlan, ConfigCheckDoc, EstimateDoc, FilterPlan, KeepPlan, MemorySplit, RankPlan,
    RankPublishPlan, Threshold, TrafficPlan,
};

/// The columns of the values on a terminal: a key starts at 2, its value and its origin here.
const VALUE: usize = 16;
const ORIGIN: usize = 58;
/// The column of the values of a change, whose key has its table: `collect.kinds."30000-30099"` fits.
const CHANGE: usize = 30;
/// The column of the text of a summary line, after its label.
const SUMMARY: usize = 12;
/// The most characters of an origin in the table of `--kinds`: `bigbrotr.toml:999`.
const KIND_ORIGIN: usize = 17;

/// A file that is refused prints its findings and their count, and nothing that it would have decided.
pub(crate) fn config_check(doc: &ConfigCheckDoc, style: &Style) -> String {
    let mut s = String::new();
    let refused = !doc.errors.is_empty();
    if !style.quiet && !refused {
        header(&mut s, doc, style);
        if doc.kinds.is_empty() {
            values(&mut s, doc, style);
            effects(&mut s, doc, style);
        } else {
            kind_table(&mut s, doc, style);
        }
        changes(&mut s, doc, style);
        apply(&mut s, doc, style);
    }
    for f in &doc.errors {
        finding(&mut s, style, &style.error(), "error:", doc, f);
    }
    for f in &doc.warnings {
        finding(&mut s, style, &style.warning(), "warning:", doc, f);
    }
    if !style.quiet && !doc.errors.iter().any(|f| f.rule == NO_FILE) {
        let mut count = format!(
            "{}, {}",
            plural(doc.errors.len(), "error"),
            plural(doc.warnings.len(), "warning")
        );
        if refused {
            let _ = write!(count, " in {}.", file(doc, style));
            // The checks across keys give `collect-share`; `secret-file` and the rules of the install folder are no
            // errors of the file: with these alone they ran.
            let ran = |rule| {
                ["collect-share", "secret-file"].contains(&rule) || deploy::RULES.contains(&rule)
            };
            if doc.errors.iter().any(|f| !ran(f.rule.as_str())) {
                count.push_str(" Checks across keys did not run.");
            }
            count.push_str(" Nothing was started.");
        }
        paragraph(&mut s, style, "", 0, &count);
    }
    s
}

/// The file as its origins name it on a terminal, as the command line names it in a pipe.
fn file<'a>(doc: &'a ConfigCheckDoc, style: &Style) -> &'a str {
    if !style.tty {
        return &doc.file;
    }
    let name = std::path::Path::new(&doc.file).file_name();
    name.and_then(|n| n.to_str()).unwrap_or(&doc.file)
}

/// `text` after `head`: on a terminal in lines of 80 columns, the ones after the first at `indent`; in a pipe one line.
fn paragraph(s: &mut String, style: &Style, head: &str, indent: usize, text: &str) {
    if !style.tty {
        let _ = writeln!(s, "{head}{text}");
        return;
    }
    for (i, line) in words(text, WIDTH - indent).iter().enumerate() {
        let _ = match i {
            0 => writeln!(s, "{head}{line}"),
            _ => writeln!(s, "{:indent$}{line}", ""),
        };
    }
}

fn header(s: &mut String, doc: &ConfigCheckDoc, style: &Style) {
    let set = doc.values.iter().filter(|v| v.set).count();
    let hash = doc.hash.as_deref().unwrap_or_default();
    let roles = (!doc.not_applied.is_empty())
        .then(|| format!("not applied: {}", doc.not_applied.join(", ")));
    if style.tty {
        let what = roles
            .unwrap_or_else(|| format!("{} set, every other one a default", plural(set, "key")));
        let text = format!("{}{DOT}hash {hash}{DOT}{what}", file(doc, style));
        paragraph(s, style, &format!("{} ", style.ok()), 2, &text);
    } else {
        let what = roles.unwrap_or_else(|| format!("{} set", plural(set, "key")));
        let _ = writeln!(s, "{}\t{}\thash {hash}\t{what}", style.ok(), doc.file);
    }
}

/// Every value under the table that holds its key.
fn values(s: &mut String, doc: &ConfigCheckDoc, style: &Style) {
    let relays = match (doc.registry_relays, &doc.collect) {
        (Some(active), _) => format!("{} active relays", thousands(active)),
        (None, Some(c)) => format!("{} relays (seed list)", thousands(c.relays)),
        (None, None) => String::new(),
    };
    let mut table = "";
    for v in &doc.values {
        let (value, below) = value_text(v, &relays, style);
        if !style.tty {
            let value = std::iter::once(value).chain(below).collect::<Vec<_>>();
            let _ = write!(s, "{}\t{}\t{}", v.key, value.join(" "), v.origin);
            let _ = match &v.not_applied {
                Some(why) => writeln!(s, "{DOT}not applied in this build: {why}"),
                None => writeln!(s),
            };
            continue;
        }
        // A rule of `[collect.kinds]` has its left side as the key; the ephemeral rule stands with them.
        let (of, key) = match v.key.strip_prefix("collect.kinds.") {
            Some(rule) => ("collect.kinds", rule),
            None if v.key == "ephemeral kinds" => ("collect.kinds", "ephemeral"),
            None => v.key.rsplit_once('.').unwrap_or(("", &v.key)),
        };
        if of != table {
            table = of;
            let _ = writeln!(s, "[{table}]");
        }
        // `computed: <inputs>`: the inputs are a line of their own.
        let (origin, inputs) = match v.origin.split_once(": ") {
            Some((origin, inputs)) => (origin, Some(inputs)),
            None => (v.origin.as_str(), None),
        };
        let mut below = below;
        below.extend(inputs.map(|inputs| format!("from: {inputs}")));
        below.extend(
            v.not_applied
                .iter()
                .map(|why| format!("not applied in this build: {why}")),
        );
        row(s, key, VALUE, &value, origin, &below);
    }
}

/// One value on a terminal, from the column `at`. A key that is wider than its column stands on a line of its own.
fn row(s: &mut String, key: &str, at: usize, value: &str, origin: &str, below: &[String]) {
    let mut key = format!("  {key}");
    if key.chars().count() >= at {
        let _ = writeln!(s, "{key}");
        key.clear();
    }
    let width = ORIGIN - at;
    let origin = end_of(origin, WIDTH - ORIGIN);
    for (i, line) in words(value, width - 2).iter().enumerate() {
        // `{:<width$}` counts a wide character as one column.
        let width = width - line.chars().filter(|c| wide(*c)).count();
        let _ = match i {
            0 => writeln!(s, "{key:<at$}{line:<width$}{origin}"),
            _ => writeln!(s, "{:at$}{line}", ""),
        };
    }
    for line in below.iter().flat_map(|b| words(b, WIDTH - at)) {
        let _ = writeln!(s, "{:at$}{line}", "");
    }
}

/// The last `width` characters of an origin: a long file name loses its start, never the number of the line.
fn end_of(origin: &str, width: usize) -> String {
    let n = origin.chars().count();
    if n <= width {
        return origin.to_owned();
    }
    let end: String = origin.chars().skip(n - width + 1).collect();
    format!("…{end}")
}

/// A value in the unit that the file writes for it, and the lines under it; `relays`: the relays that `"discovered"`
/// gives now. A list is its count and its first three items on a terminal, whole in a pipe.
fn value_text(v: &Setting, relays: &str, style: &Style) -> (String, Vec<String>) {
    let n = |k: &str| thousands(v.value.get(k).and_then(Value::as_u64).unwrap_or(0));
    let text = match (v.key.as_str(), &v.value) {
        ("collect.relays", Value::String(d)) => {
            format!("{d} → {relays}")
        }
        ("collect.relays", Value::Array(list)) if style.tty => first_items("relay", &texts(list)),
        ("census.canary", Value::Array(list)) if list.is_empty() => {
            "none → a pool of 9 active relays, 3 per probe".to_owned()
        }
        ("census.canary" | "census.publish.relays" | "rank.publish.relays", Value::Array(list))
            if style.tty =>
        {
            first_items("relay", &texts(list))
        }
        ("rank.seeds", Value::Array(list)) if list.is_empty() => "none: no ranking".to_owned(),
        ("rank.seeds", Value::Array(list)) if style.tty => plural(list.len(), "key"),
        (_, Value::Array(list)) => texts(list).join(if style.tty { ", " } else { "," }),
        // The day that a duration means today.
        ("collect.since", Value::String(day)) if *day != v.written => {
            format!("{} → from {day}", v.written)
        }
        ("collect.kinds.encrypted", _) => {
            let kinds = format!("→ {}", kinds::encrypted());
            return (v.written.clone(), vec![kinds]);
        }
        ("ephemeral kinds", Value::String(level)) => format!("{level} → 20000-29999"),
        ("resources.cores", _) if v.written == "auto" => "every core but one".to_owned(),
        ("resources.connections", _) => format!(
            "{} → {} live + {} history",
            n("sockets"),
            n("live"),
            n("history")
        ),
        ("resources.new_connections_per_second", _) => format!(
            "{} → collect {} ms{DOT}census {} ms between opens",
            n("per_second"),
            n("collect_gap_ms"),
            n("census_gap_ms")
        ),
        ("resources.disk_free_min", Value::Number(bytes)) if v.written == "auto" => {
            format!("{}GB", gb_short(bytes.as_u64().unwrap_or(0)))
        }
        ("resources.bandwidth" | "resources.transfer_per_month", Value::Number(limit))
            if limit.as_u64() == Some(0) =>
        {
            "no limit".to_owned()
        }
        _ => v.written.clone(),
    };
    (text, Vec::new())
}

fn texts(list: &[Value]) -> Vec<&str> {
    list.iter().filter_map(Value::as_str).collect()
}

/// What the values give: the filters, what relays see, the shares, then the notes and the open setup gaps.
fn effects(s: &mut String, doc: &ConfigCheckDoc, style: &Style) {
    if !style.tty {
        computed(s, doc);
    }
    if let Some(f) = &doc.filters {
        summary(s, style, "filters", &filter_lines(f));
    }
    // After the software and its page comes who runs the installation, on a line of its own.
    let see = match doc.relays_see.split_once("; ") {
        Some((software, contact)) => format!("{software};\n{contact}"),
        None => doc.relays_see.replacen(", ", ",\n", 1),
    };
    summary(s, style, "relays see", &lines(&see));
    if style.tty {
        shares(s, doc, style);
    }
    if let Some(rank) = &doc.rank {
        ranking(s, rank, style);
    }
    for note in &doc.notes {
        summary(s, style, "note", &lines(&note.replacen("; ", ";\n", 1)));
    }
    // What is on: the `setup` line names what is off, so with both targets off it says all.
    let on = |target: &str| !doc.setup.iter().any(|gap| gap.starts_with(target));
    let (notify, heartbeat) = (on("notify"), on("heartbeat"));
    if notify || heartbeat {
        let word = |on: bool| if on { "on" } else { "off" };
        let text = format!("notify {}{DOT}heartbeat {}", word(notify), word(heartbeat));
        summary(s, style, "alerts", &[text]);
    }
    if !doc.setup.is_empty() {
        let how = format!("how: https://bigbrotr.com/docs/{}/setup", release());
        let gaps = doc.setup.join(DOT);
        if style.tty {
            summary(s, style, "setup", &[gaps, how]);
        } else {
            summary(s, style, "setup", &[format!("{gaps}{DOT}{how}")]);
        }
    }
    if let Some(files) = &doc.files {
        let lines = file_lines(files);
        if style.tty {
            summary(s, style, "files", &lines);
        } else {
            summary(s, style, "files", &[lines.join(DOT)]);
        }
    }
}

/// Each key that changes against the file of the last `config env`, and what the change does; no line with none.
fn changes(s: &mut String, doc: &ConfigCheckDoc, style: &Style) {
    if let Some(since) = doc.collect_since_ms.filter(|_| style.tty) {
        let _ = writeln!(s, "  collect has run since {} UTC", minute(since));
    }
    if !doc.changes.is_empty() && style.tty {
        let _ = writeln!(s, "changes since the last bigbrotr config env");
    }
    for change in &doc.changes {
        let values = format!("{} → {}", side(&change.old), side(&change.new));
        let mut effects: Vec<(String, Option<&str>)> = change
            .effects
            .iter()
            .map(|e| (e.text.clone(), e.run.as_deref()))
            .collect();
        effects.extend(items(change).map(|text| (text, None)));
        if !style.tty {
            let effects = effects
                .into_iter()
                .flat_map(|(text, run)| std::iter::once(text).chain(run.map(str::to_owned)));
            let effects: Vec<String> = effects.collect();
            let _ = writeln!(
                s,
                "change\t{}\t{values}\t{}\t{}",
                change.key,
                change.origin,
                effects.join(DOT)
            );
            continue;
        }
        row(s, &change.key, CHANGE, &values, &change.origin, &[]);
        for (text, run) in effects {
            paragraph(s, style, &format!("{:6}", ""), 6, &text);
            if let Some(run) = run {
                paragraph(s, style, &format!("{:8}", ""), 8, run);
            }
        }
    }
}

/// One side of a change: a text bare, a list with more than one item as its count.
fn side(value: &Value) -> String {
    match value {
        Value::Null => "not set".to_owned(),
        Value::String(text) if text.is_empty() => "not set".to_owned(),
        Value::String(text) => inert(text),
        Value::Array(list) => match list.as_slice() {
            [] => "none".to_owned(),
            [Value::String(one)] => inert(one),
            _ => plural(list.len(), "item"),
        },
        other => other.to_string(),
    }
}

/// What a list gains and loses.
fn items(change: &Change) -> impl Iterator<Item = String> {
    let list = |value: &Value| -> Vec<String> {
        let items = value.as_array().into_iter().flatten();
        items
            .map(|item| match item {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            })
            .collect()
    };
    let [old, new] = [&change.old, &change.new].map(list);
    let only = |of: &[String], other: &[String]| -> Vec<String> {
        of.iter().filter(|i| !other.contains(i)).cloned().collect()
    };
    let moved = [("added", only(&new, &old)), ("removed", only(&old, &new))];
    let order =
        !old.is_empty() && !new.is_empty() && moved.iter().all(|(_, items)| items.is_empty());
    let said = moved.into_iter().filter(|(_, items)| !items.is_empty());
    let said = said.map(|(did, items)| {
        let items: Vec<&str> = items.iter().map(String::as_str).collect();
        format!("{did} {}", first_items("item", &items))
    });
    said.chain(order.then(|| "the same items in another order".to_owned()))
}

/// The one way to apply the file, and what it starts again; no line with nothing to apply.
fn apply(s: &mut String, doc: &ConfigCheckDoc, style: &Style) {
    if doc.apply.is_empty() {
        return;
    }
    let mut lines = vec![doc.apply.join(" && ")];
    if let Some((last, others)) = doc.not_applied.split_last() {
        let roles = if others.is_empty() {
            last.clone()
        } else {
            format!("{} and {last}", others.join(", "))
        };
        // Only collect holds live sockets.
        let gap = if doc.not_applied.iter().any(|r| r == "collect") {
            ": live sockets close for a few seconds, and the gap is fetched again as req"
        } else {
            ""
        };
        lines.push(format!("it restarts {roles}{gap}"));
    }
    if style.tty {
        for (i, line) in lines.iter().enumerate() {
            let head = if i == 0 { "apply   " } else { "        " };
            paragraph(s, style, head, head.len(), line);
        }
    } else {
        summary(s, style, "apply", &[lines.join(DOT)]);
    }
}

/// Whether the generated files are those of this file, and who owns the folders that the services write in.
fn file_lines(files: &FilesPlan) -> Vec<String> {
    let block = if files.generated_current {
        ".env generated block matches"
    } else {
        "generated files stale"
    };
    let mut lines = vec![block.to_owned()];
    if files.not_mounted.is_empty() {
        lines.push(format!(
            "bind sources under {} owned by uid {}",
            files.data, files.uid
        ));
    }
    lines.extend(
        files
            .not_mounted
            .iter()
            .map(|folder| format!("{folder} is not mounted here: its owner is not checked")),
    );
    lines
}

fn lines(text: &str) -> Vec<String> {
    text.lines().map(str::to_owned).collect()
}

/// `<major>.<minor>` of this binary, the version of its documentation.
fn release() -> &'static str {
    let version = env!("CARGO_PKG_VERSION");
    version.rsplit_once('.').map_or(version, |(minor, _)| minor)
}

/// A label and its lines, which start in one column; in a pipe one row.
fn summary(s: &mut String, style: &Style, label: &str, lines: &[String]) {
    if !style.tty {
        let _ = writeln!(s, "{label}\t{}", lines.join(" "));
        return;
    }
    let lines = lines.iter().flat_map(|l| words(l, WIDTH - SUMMARY));
    for (i, line) in lines.enumerate() {
        let label = if i == 0 { label } else { "" };
        let _ = writeln!(s, "{label:<SUMMARY$}{line}");
    }
}

/// What the filters of live and of history ask for, in the words of docs/spec/config.md#filters.
fn filter_lines(f: &FilterPlan) -> Vec<String> {
    let who = match &f.history_kinds {
        Some(kinds) if kinds.is_empty() => "live asks",
        _ => "live and history ask",
    };
    let mut text = match &f.live_kinds {
        None if f.live_known => vec![
            "live asks for the known kinds, history for all;".to_owned(),
            "skipped kinds are dropped at admission".to_owned(),
        ],
        None => vec![
            format!("{who} for all kinds;"),
            "skipped kinds are dropped at admission".to_owned(),
        ],
        Some(kinds) if kinds.is_empty() => vec!["no kind: collect does not run".to_owned()],
        Some(kinds) => vec![format!(
            "{who} for kinds {} only",
            kinds::runs(kinds.iter().copied())
        )],
    };
    if f.live_only.is_empty() {
        return text;
    }
    let live = kinds::runs(f.live_only.iter().copied());
    let (be, they) = if f.live_only.len() == 1 {
        ("is", "it")
    } else {
        ("are", "them")
    };
    text.push(format!(
        "{live} {be} ephemeral: only live asks for {they}, history does not"
    ));
    text
}

/// The memory split, what the collect share holds, the disk thresholds and the traffic.
fn shares(s: &mut String, doc: &ConfigCheckDoc, style: &Style) {
    let (Some(m), Some(c), Some(d), Some(t), Some(e)) = (
        &doc.memory,
        &doc.collect,
        &doc.disk,
        &doc.traffic,
        &doc.estimate,
    ) else {
        return;
    };
    let tor = if m.tor_bytes > 0 {
        format!("{DOT}tor {}", gb(m.tor_bytes))
    } else {
        String::new()
    };
    let written = |key: &str| {
        let value = doc.values.iter().find(|v| v.key == key);
        value.map_or("", |v| v.written.as_str())
    };
    let memory = [
        format!(
            "{} → clickhouse {} GB{DOT}collect {}{DOT}serve {}",
            written("resources.memory"),
            gb(m.clickhouse_bytes),
            gb(m.collect_bytes),
            gb(m.serve_bytes),
        ),
        format!(
            "postgres {}{DOT}fixed first: census {}{DOT}maintain {}{tor}",
            gb(m.postgres_bytes),
            gb(GIB),
            gb(m.fixed_bytes - m.tor_bytes - GIB),
        ),
    ];
    let memory = memory.into_iter().chain((m.rank_bytes > 0).then(|| {
        format!(
            "(maintain with {} for the ranking, 1/16 of memory)",
            gb(m.rank_bytes)
        )
    }));
    let memory: Vec<String> = memory.collect();
    summary(s, style, "memory", &memory);

    if e.collects {
        summary(s, style, "collect", &collect_lines(m, c));
    }

    let mut disk = vec![
        format!(
            "inserts refused at {} free{DOT}live stops at {}",
            free(&d.refuse),
            free(&d.collection_stop)
        ),
        format!("history stops at {}", free(&d.history_stop)),
    ];
    if let Some(FilesPlan {
        data,
        free_bytes: Some(free),
        ..
    }) = &doc.files
    {
        // TB from 10^12 B, with the decimal of the thresholds.
        let (free, unit) = match free / 1000 {
            thousandth if thousandth >= crate::config::GB => (thousandth, "TB"),
            _ => (*free, "GB"),
        };
        disk.push(format!("{data} has {} {unit} free", gb1(free)));
    }
    // Before the first partition `"auto"` is its floor; it grows with the largest one.
    if let (Threshold::Bytes(now), Some(refuse), Some(guard)) = (
        &d.history_stop,
        e.disk_free_min_bytes,
        e.history_guard_bytes,
    ) && guard > *now
    {
        disk.push(format!(
            "at {} events a day the guard grows to about {}:",
            about(e.events_per_day),
            disk_size(refuse)
        ));
        disk.push(format!(
            "history stops at about {} free (estimate)",
            disk_size(guard)
        ));
    }
    summary(s, style, "disk", &disk);

    if e.collects {
        summary(s, style, "traffic", &traffic_lines(t, e, &written));
        let free = doc.files.as_ref().and_then(|f| f.free_bytes);
        summary(s, style, "estimate", &estimate_lines(e, free.is_some()));
    }
    if let Some(keep) = &doc.keep {
        summary(s, style, "keep", &keep_lines(keep));
    }
}

/// What the share of collect holds, and the relays that it reads live.
fn collect_lines(m: &MemorySplit, c: &CollectPlan) -> Vec<String> {
    let reserve = c.sockets.saturating_mul(c.socket_bytes);
    let parts = [
        c.message_pool_bytes,
        c.dedupe_map_bytes,
        c.working_memory_bytes,
        c.pool_floor_bytes,
    ];
    let needs = parts.iter().fold(reserve, |a, b| a.saturating_add(*b));
    let what = if c.discovered { "active" } else { "listed" };
    let live = match c.relays - c.live {
        0 => format!("every {what} relay has a live socket;"),
        1 => format!("1 {what} relay has no live socket (daily req revisit);"),
        n => format!(
            "{} {what} relays have no live socket (daily req revisit);",
            thousands(n)
        ),
    };
    vec![
        format!("needs {} of its {} GB", gb(needs), gb(m.collect_bytes)),
        format!(
            "sockets {} × 576 KiB = {} GB{DOT}message pool {}",
            thousands(c.sockets),
            gb(reserve),
            gb(c.message_pool_bytes)
        ),
        format!(
            "dedupe map {} ({} events a day){DOT}work {}",
            gb(c.dedupe_map_bytes),
            about(c.events_per_day),
            gb(c.working_memory_bytes)
        ),
        format!("pool floor {}", gb(c.pool_floor_bytes)),
        live,
        format!(
            "history pool {} (room for {} sockets)",
            thousands(c.history_pool),
            thousands(c.socket_room)
        ),
    ]
}

/// What live and history may take from the network; `written` gives the text of a key.
fn traffic_lines<'a>(
    t: &TrafficPlan,
    e: &EstimateDoc,
    written: &dyn Fn(&str) -> &'a str,
) -> Vec<String> {
    let mut history = match t.bandwidth_bytes_per_s {
        Some(_) => format!("history at most {}", written("resources.bandwidth")),
        None => "history with no limit of bandwidth".to_owned(),
    };
    if t.transfer_per_month_bytes.is_some() {
        let cap = written("resources.transfer_per_month");
        let _ = write!(history, ", in what live leaves of {cap} a month");
    }
    let live = format!(
        "live about {} a month (estimate)",
        about_bytes(t.live_month_bytes)
    );
    let mut traffic = vec![live, history];
    if let Some(download) = &e.history_download {
        let end = match download.cause {
            Cause::LargestHosts => "set by the largest hosts",
            Cause::Bandwidth => "bandwidth can set the end",
        };
        traffic.push(format!("{},", download.total()));
        traffic.push(format!("{end} (estimate)"));
    }
    traffic
}

/// The view of the seeds and what `[rank.publish]` does with it, one line for each question of
/// docs/spec/nip85.md#enable. On a terminal the lines stand under one heading, in a pipe each names it.
fn ranking(s: &mut String, rank: &RankPlan, style: &Style) {
    let hash = &rank.seeds_sha256;
    let seeds = format!(
        "{}{DOT}sha256 {}…{}{DOT}algorithm {}",
        plural(usize::try_from(rank.seeds).unwrap_or(usize::MAX), "key"),
        &hash[..4],
        &hash[hash.len() - 4..],
        rank.algorithm
    );
    let floor = match (rank.floor, rank.last_run) {
        (Some(floor), Some(run)) => {
            format!(
                "{} keys above the uniform score in run {run}",
                thousands(floor)
            )
        }
        _ => "not known: no run has converged, or the runs were not read".to_owned(),
    };
    let mut lines = vec![("seeds", vec![seeds])];
    if let Some(publish) = &rank.publish {
        lines.insert(
            0,
            (
                "effect",
                vec![
                    "maintain signs NIP-85 assertions of the floor set after each run: yes"
                        .to_owned(),
                ],
            ),
        );
        let mode = publish.secret_mode.as_deref().unwrap_or("not known");
        lines.insert(
            1,
            (
                "secret",
                vec![format!(
                    "nip85_key (BIGBROTR_NIP85_KEY_FILE){DOT}mode {mode}"
                )],
            ),
        );
        lines.extend(published(publish));
    }
    lines.push(("floor", vec![floor]));
    if style.tty {
        let _ = writeln!(s, "ranking");
    }
    for (label, text) in lines {
        let label = if style.tty {
            format!("  {label}")
        } else {
            format!("ranking {label}")
        };
        summary(s, style, &label, &text);
    }
}

/// The key that signs, and where its events go.
fn published(publish: &RankPublishPlan) -> [(&'static str, Vec<String>); 3] {
    let mut service = vec![publish.service_key.clone()];
    service.extend(
        publish
            .service_key_new
            .iter()
            .map(|why| format!("(new: {why})")),
    );
    let mut pushed = Vec::new();
    match (publish.relays.as_slice(), publish.first_push_events) {
        ([], _) => pushed.push("none ([rank.publish] relays is empty)".to_owned()),
        (relays, first) => {
            let relays: Vec<&str> = relays.iter().map(String::as_str).collect();
            pushed.push(first_items("relay", &relays));
            if let (Some(events), Some(bytes)) = (first, publish.first_push_bytes) {
                pushed.push(format!(
                    "first push {} events, about {} (estimate)",
                    thousands(events),
                    about_bytes(bytes)
                ));
                pushed.push("then the daily change set".to_owned());
            }
        }
    }
    let served = "no: the relay interface comes with v0.9".to_owned();
    [
        ("service", service),
        ("served", vec![served]),
        ("pushed", pushed),
    ]
}

/// The bytes of an event, what the record takes on the disk and when history stops, by the header of the seed list;
/// `free_known`: the free space of the data folder is.
fn estimate_lines(e: &EstimateDoc, free_known: bool) -> Vec<String> {
    let Some(per_event) = &e.bytes_per_event else {
        let why = e.bytes_unknown.as_deref().unwrap_or_default();
        return vec![format!("not read: {why}")];
    };
    let word = if e.at_most { "at most" } else { "about" };
    let mut first = format!("{word} {} B per event", per_event.total);
    let mut then = Vec::new();
    match (e.history_bytes, e.month_bytes) {
        (Some(0), Some(month)) => then.push(format!("{word} {} a month", disk_size(month))),
        (Some(once), Some(month)) => {
            let _ = write!(first, "{DOT}history {word} {} once", disk_size(once));
            then.push(format!("then {word} {} a month", disk_size(month)));
        }
        _ => then.push("size unknown until 24 h of collection".to_owned()),
    }
    if let Some(months) = e.months_to_history_guard {
        then.push(format!("history guard {}", runway(months)));
    } else if free_known && e.history_guard_bytes.is_some() {
        then.push("less free space than history needs".to_owned());
    }
    vec![
        first,
        then.join(DOT),
        format!("(estimate; seeds.txt {})", e.seeds_date),
    ]
}

/// The first month that stays, the next one that goes, and what a size leaves free.
fn keep_lines(k: &KeepPlan) -> Vec<String> {
    let first = match &k.first_kept {
        Some(month) => format!("{month} is the first month kept"),
        None if k.read => "the record holds no month yet".to_owned(),
        None => "the first month kept is not known here".to_owned(),
    };
    let mut lines = vec![format!("{} → {first}", k.written)];
    match &k.next {
        Some(next) => lines.push(format!(
            "{} goes on {}",
            next.month,
            Date::from_days(next.at_ms.div_euclid(86_400_000))
        )),
        None if k.first_kept.is_some() => lines.push("no month goes now".to_owned()),
        None => {}
    }
    if let Some(bytes) = k.waiting_bytes {
        lines.push(format!(
            "{} of removed months wait for the rebuild of the locators",
            disk_size(bytes)
        ));
    }
    if let (Some(free), Some(guard)) = (k.free_at_size_bytes, k.history_guard_bytes) {
        lines.push(format!(
            "{} free when the data reaches it;",
            disk_size(free)
        ));
        lines.push(format!(
            "history stops at {} free (estimate)",
            disk_size(guard)
        ));
    }
    lines.push("after a rebuild relay_span, author_kind and".to_owned());
    lines.push("author_relay cover only the months still in the record".to_owned());
    lines
}

/// The computed numbers of a pipe: whole bytes and sockets, by the names of the document.
fn computed(s: &mut String, doc: &ConfigCheckDoc) {
    let (Some(m), Some(c), Some(d), Some(t)) = (&doc.memory, &doc.collect, &doc.disk, &doc.traffic)
    else {
        return;
    };
    for (k, v) in [
        ("memory.fixed_bytes", m.fixed_bytes),
        ("memory.tor_bytes", m.tor_bytes),
        ("memory.rank_bytes", m.rank_bytes),
        ("memory.clickhouse_bytes", m.clickhouse_bytes),
        ("memory.collect_bytes", m.collect_bytes),
        ("memory.serve_bytes", m.serve_bytes),
        ("memory.postgres_bytes", m.postgres_bytes),
        ("collect.dedupe_map_bytes", c.dedupe_map_bytes),
        ("collect.socket_room", c.socket_room),
        ("collect.live", c.live),
        ("collect.history_pool", c.history_pool),
        ("collect.live_pool_bytes", c.live_pool_bytes),
        ("collect.history_cap_bytes", c.history_cap_bytes),
        ("collect.cold_total_bytes", c.cold_total_bytes),
        ("collect.message_limit_bytes", c.message_limit_bytes),
        ("collect.need_bytes", c.need_bytes),
        ("traffic.live_month_bytes", t.live_month_bytes),
    ] {
        let _ = writeln!(s, "{k}\t{v}\tcomputed");
    }
    for (k, v) in [
        ("disk.refuse", &d.refuse),
        ("disk.collection_stop", &d.collection_stop),
        ("disk.history_stop", &d.history_stop),
        ("disk.alert", &d.alert),
    ] {
        let _ = writeln!(s, "{k}\t{}\tcomputed", free(v));
    }
    if let Some(free) = doc.files.as_ref().and_then(|f| f.free_bytes) {
        let _ = writeln!(s, "files.free_bytes\t{free}\tcomputed");
    }
    let Some(e) = &doc.estimate else {
        return;
    };
    let download = e.history_download.as_ref();
    for (k, v) in [
        (
            "bytes_per_event.total",
            e.bytes_per_event.as_ref().map(|b| b.total),
        ),
        ("month_bytes", e.month_bytes),
        ("history_bytes", e.history_bytes),
        ("disk_free_min_bytes", e.disk_free_min_bytes),
        ("history_guard_bytes", e.history_guard_bytes),
        ("months_to_history_guard", e.months_to_history_guard),
        (
            "history_download.bytes_low",
            download.and_then(|d| d.bytes_low),
        ),
        (
            "history_download.bytes_high",
            download.and_then(|d| d.bytes_high),
        ),
        ("history_download.days_low", download.map(|d| d.days_low)),
        ("history_download.days_high", download.map(|d| d.days_high)),
    ] {
        if let Some(v) = v {
            let _ = writeln!(s, "estimate.{k}\t{v}\tcomputed");
        }
    }
    if let Some(keep) = &doc.keep {
        let of_text = [
            ("first_kept", keep.first_kept.clone()),
            ("next_month", keep.next.as_ref().map(|n| n.month.clone())),
        ];
        let of_number = [
            (
                "next_at_ms",
                keep.next.as_ref().map(|n| n.at_ms.to_string()),
            ),
            ("above_bytes", keep.above_bytes.map(|n| n.to_string())),
            ("waiting_bytes", keep.waiting_bytes.map(|n| n.to_string())),
            ("newest_bytes", keep.newest_bytes.map(|n| n.to_string())),
            (
                "free_at_size_bytes",
                keep.free_at_size_bytes.map(|n| n.to_string()),
            ),
        ];
        for (k, v) in of_text.into_iter().chain(of_number) {
            if let Some(v) = v {
                let _ = writeln!(s, "keep.{k}\t{v}\tcomputed");
            }
        }
    }
    if let Some(why) = &e.bytes_unknown {
        let _ = writeln!(s, "estimate\tnot read: {why}\tcomputed");
    }
}

/// `--kinds`: the level of each kind asked, its rule, origin and class, then what the filters ask for.
fn kind_table(s: &mut String, doc: &ConfigCheckDoc, style: &Style) {
    let rows: Vec<Vec<String>> = doc
        .kinds
        .iter()
        .map(|k| {
            let origin = if style.tty {
                end_of(&k.origin, KIND_ORIGIN)
            } else {
                k.origin.clone()
            };
            vec![
                k.kind.to_string(),
                k.level.clone(),
                k.rule.clone(),
                origin,
                k.class.clone(),
            ]
        })
        .collect();
    let head = ["kind", "level", "rule", "origin", "class"];
    let columns = Columns {
        header: &head,
        ..Columns::default()
    };
    table(s, style, "", &columns, &rows);
    if let Some(f) = &doc.filters {
        summary(s, style, "filters", &filter_lines(f));
    }
}

/// A finding with its place. The path that holds no file has the two ways to name one in place of a place.
fn finding(
    s: &mut String,
    style: &Style,
    mark: &str,
    word: &str,
    doc: &ConfigCheckDoc,
    f: &Finding,
) {
    let no_file = f.rule == NO_FILE;
    let file = file(doc, style);
    let place = match (f.line, f.column) {
        _ if no_file || deploy::RULES.contains(&f.rule.as_str()) => String::new(),
        (Some(l), Some(c)) => format!("{file}:{l}:{c}: "),
        _ => format!("{file}: "),
    };
    // The first line holds the mark too, whose color codes take no column.
    let text = format!("{word} {place}{}", f.message);
    let lines = if style.tty {
        words(&text, WIDTH - 2)
    } else {
        vec![text]
    };
    for (i, line) in lines.iter().enumerate() {
        let _ = match line.strip_prefix(word).filter(|_| i == 0) {
            Some(rest) => writeln!(s, "{mark}{rest}"),
            None => writeln!(s, "  {line}"),
        };
    }
    if no_file {
        s.push_str("  in an install folder: ./bigbrotr config check\n");
        s.push_str("  another file:         bigbrotr config check <FILE>\n");
    }
}

/// A free-space threshold: whole GB, or one decimal; or a percent of the volume.
fn free(t: &Threshold) -> String {
    match t {
        Threshold::Bytes(b) if b.is_multiple_of(crate::config::GB) => {
            format!("{} GB", gb_short(*b))
        }
        Threshold::Bytes(b) => format!("{} GB", gb1(*b)),
        Threshold::Percent(p) => format!("{p:.2}% of the volume"),
    }
}
