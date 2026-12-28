//! The text of `bigbrotr.config.check/1` (docs/spec/config.md#config-check): the count of errors and warnings, then
//! them, then what the file gives and its values under their tables, in 80 columns; in a pipe one tab-separated row per
//! value, never cut.

use std::fmt::Write;

use bigbrotr_query::config::{
    CollectPlan, FilterPlan, MemoryPart, MemorySplit, Threshold, TrafficPlan,
};
use bigbrotr_store::applied::engines;
use serde_json::Value;

use super::form::{
    Columns, DOT, about, about_bytes, backup_need, count, counted, disk_size, first_items, gb,
    gb_short, gb1, minute, runway, table, text_index, thousands,
};
use super::inert::{inert, wide};
use super::mark::Mark;
use super::screen::{Screen, WIDTH, words};
use crate::cli::Style;
use crate::config::exposed::{ExposedDoc, MARKED, restricted_events};
use crate::config::{Cause, Finding, NO_FILE, Setting, kinds};
use crate::date::Date;
use crate::deploy::{self, FilesPlan};
use crate::doc::{
    ConfigCheckDoc, EstimateDoc, KeepPlan, LargePlan, PublishPlan, RankPlan, RankPublishPlan,
    SearchPlan, Source,
};
use crate::site::here;

/// The columns of the values on a terminal: a key starts at 2, its value and its origin here.
const VALUE: usize = 16;
const ORIGIN: usize = 58;
/// The column of the values of a change, whose key has its table: `collect.kinds."30000-30099"` fits.
const CHANGE: usize = 30;
/// The column of the text of a summary line, after its label.
const SUMMARY: usize = 12;
/// The most characters of an origin in the table of `--kinds`: `bigbrotr.toml:999`.
const KIND_ORIGIN: usize = 17;

/// The style of a first screen: `summary` writes it.
const FIRST: Style = Style {
    tty: true,
    color: false,
    quiet: false,
    detail: false,
    cite: false,
    width: WIDTH,
};

/// A file that is refused prints the count of its findings and them, and nothing that it would have decided.
pub(crate) fn config_check(doc: &ConfigCheckDoc, style: &Style) -> String {
    let mut s = String::new();
    if !style.quiet && !doc.errors.iter().any(|f| f.rule == NO_FILE) {
        let mut answer_of = Screen::new(style, SUMMARY);
        answer_of.answer::<&str>(&answer(doc, style), &[]);
        s = answer_of.end();
    }
    for f in &doc.errors {
        finding(&mut s, style, &style.error(), "error:", doc, f);
    }
    for f in &doc.warnings {
        finding(&mut s, style, &style.warning(), "warning:", doc, f);
    }
    if style.quiet || !doc.errors.is_empty() {
        return s;
    }
    let is_first = is_first(style) && doc.kinds.is_empty();
    if !is_first {
        header(&mut s, doc, style);
    }
    changes(&mut s, doc, style);
    if let Some(x) = &doc.exposed {
        exposed(&mut s, x, style);
    }
    apply(&mut s, doc, style);
    then(&mut s, doc, style);
    if is_first {
        costs(&mut s, doc);
        open(&mut s, doc, style);
        s.push_str("more: bigbrotr config check -v\n");
    } else if doc.kinds.is_empty() {
        effects(&mut s, doc, style);
        values(&mut s, doc, style);
    } else {
        kind_table(&mut s, doc, style);
    }
    s
}

/// On a terminal with no `-v`: what a stranger can reach, what the file costs and what is not set up. A pipe has every
/// row.
fn is_first(style: &Style) -> bool {
    style.tty && !style.detail
}

/// The memory, the disk and the traffic that the file asks for, each in a line or two.
fn costs(s: &mut String, doc: &ConfigCheckDoc) {
    let (Some(c), Some(e)) = (&doc.collect, &doc.estimate) else {
        return;
    };
    let style = &FIRST;
    let memory = doc.values.iter().find(|v| v.key == "resources.memory");
    if let Some(memory) = memory {
        let whole = format!("{} for the whole installation", memory.written);
        summary(s, style, "memory", &[whole]);
    }
    if !e.collects {
        return;
    }
    let mut disk = vec![match (e.once(), e.monthly()) {
        (Some(once), Some(month)) if e.history_bytes > Some(0) => {
            format!("history {once} once, then {month} a month")
        }
        (Some(_), Some(month)) => format!("{month} a month"),
        _ => "size unknown until 24 h of collection".to_owned(),
    }];
    if let Some(search) = &e.search
        && let Some(once) = search.disk_bytes
        && search.largest_text_bytes > Some(0)
    {
        disk.push(text_index(once, search.month_bytes, search.at_most));
    }
    let free = doc.files.as_ref().and_then(|f| f.free_bytes);
    let mut room: Vec<String> = Vec::new();
    room.extend(free.map(|free| format!("{} free now", disk_size(free))));
    if let Some(months) = e.months_to_history_guard {
        room.push(format!("history guard {}", runway(months)));
    } else if free.is_some() && e.history_guard_bytes.is_some() {
        room.push("less than history needs".to_owned());
    }
    if !room.is_empty() {
        disk.push(room.join(DOT));
    }
    summary(s, style, "disk", &disk);
    let mut traffic = vec![format!(
        "live about {} a month",
        about_bytes(c.live_month_bytes)
    )];
    let history = e.history_download.as_ref();
    traffic.extend(history.map(|download| format!("history {}", download.total())));
    if let Some(last) = traffic.last_mut() {
        last.push_str(" (estimate)");
    }
    summary(s, style, "traffic", &traffic);
    if let Some(keep) = &doc.keep {
        summary(s, style, "keep", &keep_lines(keep));
    }
}

/// `0 errors, 1 warning in bigbrotr.toml. The roles can run with it.`
fn answer(doc: &ConfigCheckDoc, style: &Style) -> String {
    let mut text = format!(
        "{}, {} in {}.",
        plural(doc.errors.len(), "error"),
        plural(doc.warnings.len(), "warning"),
        inert(file(doc, style))
    );
    let next = match (doc.errors.is_empty(), doc.warnings.is_empty()) {
        (true, _) if !doc.not_applied.is_empty() => " It is not applied yet.",
        (true, _) if !doc.apply.is_empty() => " The files that config env made of it are old.",
        (true, true) => " The file needs no change.",
        (true, false) => " The roles can run with it.",
        (false, _) => {
            // The checks across keys give `collect-share`; `secret-file` and the rules of the install folder are no
            // errors of the file: with these alone they ran.
            let ran = |rule| {
                ["collect-share", "secret-file"].contains(&rule) || deploy::RULES.contains(&rule)
            };
            if doc.errors.iter().any(|f| !ran(f.rule.as_str())) {
                text.push_str(" Checks across keys did not run.");
            }
            " Nothing was started."
        }
    };
    text + next
}

/// The file as its origins name it on a terminal, as the command line names it in a pipe.
fn file<'a>(doc: &'a ConfigCheckDoc, style: &Style) -> &'a str {
    if !style.tty {
        return &doc.file;
    }
    let name = std::path::Path::new(&doc.file).file_name();
    name.and_then(|n| n.to_str()).unwrap_or(&doc.file)
}

/// `text` on a terminal in lines of 80 columns that start at `indent`.
fn paragraph(s: &mut String, indent: usize, text: &str) {
    for line in words(text, WIDTH - indent) {
        let _ = writeln!(s, "{:indent$}{line}", "");
    }
}

fn header(s: &mut String, doc: &ConfigCheckDoc, style: &Style) {
    let set = doc.values.iter().filter(|v| v.set).count();
    let hash = doc.hash.as_deref().unwrap_or_default();
    let set = plural(set, "key");
    let roles = (!doc.not_applied.is_empty())
        .then(|| format!("not applied: {}", doc.not_applied.join(", ")));
    if !style.tty {
        let what = roles.unwrap_or_else(|| format!("{set} set"));
        let _ = writeln!(s, "file\t{}\thash {hash}\t{what}", inert(&doc.file));
        return;
    }
    let mut lines = Vec::new();
    if let Some(roles) = roles {
        lines.push(format!("hash {hash}{DOT}{roles}"));
    } else {
        lines.push(format!(
            "hash {hash}{DOT}{set} set, every other one a default"
        ));
    }
    if let Some(since) = doc.collect_since_ms {
        lines.push(format!("collect has run since {} UTC", minute(since)));
    }
    summary(s, style, "file", &lines);
}

/// The values that the file sets under the table that holds the key of each; with `-v` every value.
fn values(s: &mut String, doc: &ConfigCheckDoc, style: &Style) {
    let relays = match (doc.registry_relays, &doc.collect) {
        (Some(active), _) => format!("{} active relays", thousands(active)),
        (None, Some(c)) => format!("{} relays (seed list)", thousands(c.relays)),
        (None, None) => String::new(),
    };
    let mut table = "";
    for v in &doc.values {
        if !style.detail && !v.set {
            continue;
        }
        let (value, below) = value_text(v, &relays, style);
        if !style.tty {
            let value = std::iter::once(value).chain(below).collect::<Vec<_>>();
            let _ = write!(s, "{}\t{}\t{}", v.key, value.join(" "), v.origin);
            let _ = match &v.not_applied {
                Some(why) => writeln!(s, "{DOT}not applied yet: {why}"),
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
                .map(|why| format!("not applied yet: {why}")),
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
        ("resources.own_hosts", Value::Array(list)) if list.is_empty() => "none".to_owned(),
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
        ("resources.page_max", _) if v.value["events"] == v.value["at_this_memory"] => {
            format!("{} events", n("events"))
        }
        ("resources.page_max", _) => format!(
            "{} → {} events at this memory",
            n("events"),
            n("at_this_memory")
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
    if !style.tty && style.detail {
        computed(s, doc);
    }
    if let Some(f) = &doc.filters {
        summary(s, style, "filters", &filter_lines(doc, f));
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
    publication(s, doc.publish.as_ref(), style);
    if let Some(rank) = &doc.rank {
        ranking(s, rank, style);
    }
    open(s, doc, style);
}

/// The notes, the targets of the alerts, what is not set up, and the files of the install folder: on the first screen
/// only where something is wrong with them.
fn open(s: &mut String, doc: &ConfigCheckDoc, style: &Style) {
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
        let how = format!("how: {}", here("setup"));
        let gaps = doc.setup.join(DOT);
        if style.tty {
            summary(s, style, "setup", &[gaps, how]);
        } else {
            summary(s, style, "setup", &[format!("{gaps}{DOT}{how}")]);
        }
    }
    let is_wrong = |f: &&FilesPlan| !f.generated_current || !f.not_mounted.is_empty();
    let files = doc.files.as_ref();
    if let Some(files) = files.filter(|f| !is_first(style) || is_wrong(f)) {
        let lines = file_lines(files);
        if style.tty {
            summary(s, style, "files", &lines);
        } else {
            summary(s, style, "files", &[lines.join(DOT)]);
        }
    }
}

/// The block `exposed`: a label and its lines; in a pipe one row for each label.
fn exposed(s: &mut String, x: &ExposedDoc, style: &Style) {
    if style.tty {
        s.push_str("exposed\n");
    }
    for (label, mut lines) in exposed_lines(x, style) {
        if is_first(style) {
            // the numbers of a budget, and who gets the events of a party
            let is_limit = ["one request", "one address", "all readers", "events"].contains(&label);
            if is_limit {
                continue;
            }
            if label == "relay" && lines.len() > 1 {
                lines.pop();
            }
        }
        if !style.tty {
            let _ = writeln!(s, "exposed\t{label}\t{}", lines.join(" "));
            continue;
        }
        let lines = lines.iter().flat_map(|l| words(l, WIDTH - VALUE));
        for (i, line) in lines.enumerate() {
            let head = if i == 0 {
                format!("  {label}")
            } else {
                String::new()
            };
            let _ = writeln!(s, "{head:<VALUE$}{line}");
        }
    }
}

/// Who reads what from the archive relay.
fn relay_readers(x: &ExposedDoc) -> Vec<String> {
    let has_url = x.relay_url.is_some();
    let is_public = x.anonymous.is_some();
    let mut lines = match (is_public, has_url) {
        (true, _) => vec![
            "to anyone, read-only:".to_owned(),
            "only events that are stored full, each as its author signed it".to_owned(),
        ],
        (false, true) => vec![
            "with a token, or after a login with a key of the tokens file".to_owned(),
            "(NIP-42)".to_owned(),
        ],
        (false, false) => vec!["with a token only".to_owned()],
    };
    let of_a_party = restricted_events();
    lines.push(if has_url {
        format!("{of_a_party}: only to their author and to the keys that they name, after a login with that key")
    } else {
        let keys = match is_public {
            true => "",
            false => "no key of the tokens file opens the relay, and ",
        };
        format!("no url in [serve]: a Nostr client cannot log in with its key, so {keys}nobody gets {of_a_party}")
    });
    lines
}

fn exposed_lines(x: &ExposedDoc, style: &Style) -> Vec<(&'static str, Vec<String>)> {
    let on = |surface: &str| x.surfaces.iter().any(|s| s == surface);
    let surfaces = match (on("web"), on("api")) {
        (true, true) => Some(("pages, api", "the status and configuration pages,")),
        (true, false) => Some(("pages", "the status and configuration pages,")),
        (false, true) => Some(("api", "the status and the configuration,")),
        (false, false) => None,
    };
    let published = [("NIP-66", x.publishes_nip66), ("NIP-85", x.publishes_nip85)];
    let (Some(limits), Some(proxy)) = (&x.anonymous, &x.proxy) else {
        let with = surfaces.map(|(label, _)| (label, vec!["with a token only".to_owned()]));
        let mut lines = Vec::from_iter(with);
        if on("relay") {
            lines.push(("relay", relay_readers(x)));
        }
        let on = published.iter().filter(|(_, on)| *on);
        let on: Vec<String> = on.map(|(name, _)| format!("{name} on")).collect();
        if !on.is_empty() {
            lines.push(("published", vec![on.join(DOT)]));
        }
        return lines;
    };
    let (mark, proxy) = match (proxy.profile, proxy.domain) {
        (true, true) => (
            Mark::Done,
            "COMPOSE_PROFILES holds proxy · BIGBROTR_DOMAIN is set",
        ),
        (true, false) => (
            Mark::Attention,
            "COMPOSE_PROFILES holds proxy · BIGBROTR_DOMAIN is empty",
        ),
        (false, _) if proxy.trusted_proxies > 0 => {
            (Mark::Done, "your own, by [serve] trusted_proxies")
        }
        (false, _) => (
            Mark::Attention,
            "none, so no HTTPS: COMPOSE_PROFILES does not hold proxy",
        ),
    };
    let published = published.map(|(name, on)| format!("{name} {}", if on { "on" } else { "off" }));
    let pages = surfaces.map(|(label, operators)| {
        let lines = vec![
            "to anyone, read-only: the record as it is stored".to_owned(),
            format!("with a token only: {operators}"),
            "the path of a relay with a secret path,".to_owned(),
            restricted_events(),
            "never on this port: SQL, /metrics".to_owned(),
        ];
        (label, lines)
    });
    let mut lines = Vec::from_iter(pages);
    lines.extend([
        (
            "one request",
            vec![format!(
                "at most {} rows, {} s, {} GB",
                rounded(limits.request_rows),
                limits.request_s,
                gb_short(limits.request_memory_bytes)
            )],
        ),
        (
            "one address",
            vec![format!(
                "{} rows a minute, {} requests at once",
                rounded(limits.address_rows_per_minute),
                limits.address_requests
            )],
        ),
        (
            "all readers",
            vec![
                format!(
                    "with no token, together: {} rows a minute (then 429),",
                    rounded(limits.rows_per_minute)
                ),
                format!(
                    "{} requests at once and {} waiting (then 503)",
                    limits.requests, limits.waiting
                ),
            ],
        ),
    ]);
    if x.events.is_some() {
        lines.push(("events", MARKED.map(str::to_owned).to_vec()));
    }
    lines.extend([
        (
            "relay",
            match on("relay") {
                true => relay_readers(x),
                false => vec!["off: \"relay\" is not in [serve] surfaces".to_owned()],
            },
        ),
        ("published", vec![published.join(DOT)]),
        ("proxy", vec![format!("{} {proxy}", mark.show(style))]),
    ]);
    lines
}

/// A limit as docs/spec/api.md writes it: `20 M`, `2 G`.
fn rounded(n: u64) -> String {
    [(1_000_000_000, "G"), (1_000_000, "M")]
        .into_iter()
        .find(|(unit, _)| n >= *unit && n.is_multiple_of(*unit))
        .map_or_else(
            || thousands(n),
            |(unit, sign)| format!("{} {sign}", n / unit),
        )
}

/// Each key that changes against the file of the last `config env`, and what the change does; no line with none.
fn changes(s: &mut String, doc: &ConfigCheckDoc, style: &Style) {
    if !doc.changes.is_empty() && style.tty {
        let _ = writeln!(s, "changes since the last bigbrotr config env");
    }
    for change in &doc.changes {
        let values = format!("{} → {}", side(&change.old), side(&change.new));
        if !style.tty {
            let effects = change.effects.iter();
            let effects = effects.flat_map(|e| [Some(e.text.as_str()), e.run.as_deref()]);
            let effects: Vec<&str> = effects.flatten().collect();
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
        for effect in &change.effects {
            paragraph(s, 6, &effect.text);
            // Whole on one line, for a copy: a list of kinds has no place to break.
            if let Some(run) = &effect.run {
                let _ = writeln!(s, "{:8}{run}", "");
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

/// The one way to apply the file, and what it starts again; no line with nothing to apply.
fn apply(s: &mut String, doc: &ConfigCheckDoc, style: &Style) {
    if doc.apply.is_empty() {
        return;
    }
    let mut lines = vec![doc.apply.join(" && ")];
    let services: Vec<&str> = doc.not_applied.iter().map(String::as_str).collect();
    let engines = engines(&services);
    let collect = services.contains(&"collect");
    let stops = collect && doc.estimate.as_ref().is_some_and(|e| !e.collects);
    // Compose stops every role before it makes an engine again, and starts them after it.
    let mut roles = services;
    if !engines.is_empty() {
        roles.clone_from(&engines);
        roles.push(if stops {
            "every other role"
        } else {
            "every role"
        });
    }
    if stops {
        roles.retain(|role| *role != "collect");
        lines.push("it stops collect, so no relay is read".to_owned());
    }
    if let Some((last, others)) = roles.split_last() {
        let roles = if others.is_empty() {
            (*last).to_owned()
        } else {
            format!("{} and {last}", others.join(", "))
        };
        // Only collect holds live sockets.
        let gap = if stops {
            ""
        } else if !engines.is_empty() {
            ": no relay is read until the engines answer again, and the gap is fetched again as req"
        } else if collect {
            ": live sockets close for a few seconds, and the gap is fetched again as req"
        } else {
            ""
        };
        lines.push(format!("it restarts {roles}{gap}"));
    }
    if style.tty {
        summary(s, style, "apply", &lines);
    } else {
        summary(s, style, "apply", &[lines.join(DOT)]);
    }
}

/// The checks from another network after `apply`: each command whole, for a copy.
fn then(s: &mut String, doc: &ConfigCheckDoc, style: &Style) {
    let from = "from another network:";
    let checks = doc.then.iter().map(|p| (inert(&p.run), p.status));
    let checks: Vec<(String, u16)> = checks.collect();
    let Some(width) = checks.iter().map(|(run, _)| run.chars().count()).max() else {
        return;
    };
    if !style.tty {
        let checks: Vec<String> = checks.iter().map(|(r, n)| format!("{r} → {n}")).collect();
        let _ = writeln!(s, "then\t{from} {}", checks.join(DOT));
        return;
    }
    summary(s, style, "then", &[from.to_owned()]);
    for (run, status) in checks {
        let _ = writeln!(s, "{:14}{run:<width$} → {status}", "");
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
fn filter_lines(doc: &ConfigCheckDoc, f: &FilterPlan) -> Vec<String> {
    if doc.estimate.as_ref().is_some_and(|e| !e.collects) {
        return vec!["none: collect does not run".to_owned()];
    }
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
    let written = |key: &str| {
        let value = doc.values.iter().find(|v| v.key == key);
        value.map_or("", |v| v.written.as_str())
    };
    let part = |p: &MemoryPart| format!("{:<11}{:>6} GB  {}", p.service, gb(p.bytes), p.why);
    let whole = format!(
        "{} for the whole installation:",
        written("resources.memory")
    );
    let memory: Vec<String> = [whole]
        .into_iter()
        .chain(m.parts.iter().map(part))
        .collect();
    summary(s, style, "memory", &memory);

    if e.collects {
        summary(s, style, "collect", &collect_lines(m, c, style));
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
        summary(
            s,
            style,
            "traffic",
            &traffic_lines(t, c.live_month_bytes, e, &written),
        );
        let free = doc.files.as_ref().and_then(|f| f.free_bytes);
        summary(s, style, "estimate", &estimate_lines(e, free.is_some()));
        if let Some(large) = &e.large_content {
            summary(s, style, "large", &large_lines(large, e.events_at_most));
        }
    }
    if let Some(search) = &e.search {
        let lines = search_lines(
            search,
            m.bytes("clickhouse"),
            e.seeds_date.as_deref().unwrap_or_default(),
        );
        summary(s, style, "search", &lines);
    }
    if let Some(keep) = &doc.keep {
        summary(s, style, "keep", &keep_lines(keep));
    }
}

/// What the share of collect holds, and the relays that it reads live.
fn collect_lines(m: &MemorySplit, c: &CollectPlan, style: &Style) -> Vec<String> {
    let reserve = c.sockets.saturating_mul(c.socket_bytes);
    let parts = [
        c.message_pool_bytes,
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
    let mut collect = vec![format!(
        "needs {} of its {} GB",
        gb(needs),
        gb(m.bytes("collect"))
    )];
    let of_needs = [
        format!(
            "sockets {} × {} KiB = {} GB{DOT}message pool {}",
            thousands(c.sockets),
            c.socket_bytes / 1024,
            gb(reserve),
            gb(c.message_pool_bytes)
        ),
        format!(
            "work {}{DOT}pool floor {}",
            gb(c.working_memory_bytes),
            gb(c.pool_floor_bytes)
        ),
        format!(
            "of the rest: dedupe map {}{DOT}live {}{DOT}history {}{DOT}cold {}",
            gb(c.dedupe_map_bytes),
            gb(c.live_pool_bytes),
            gb(c.history_cap_bytes),
            gb(c.cold_total_bytes)
        ),
    ];
    collect.extend(of_needs.into_iter().filter(|_| style.detail));
    collect.extend([
        live,
        format!(
            "history pool {} (room for {} sockets)",
            thousands(c.history_pool),
            thousands(c.socket_room)
        ),
    ]);
    collect
}

/// What live and history may take from the network; `written` gives the text of a key.
fn traffic_lines<'a>(
    t: &TrafficPlan,
    live_month: u64,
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
    let live = format!("live about {} a month (estimate)", about_bytes(live_month));
    let leaves = t.live_relays.map(|n| {
        let cap = written("resources.transfer_per_month");
        format!(
            "{cap} leaves about {} relays live, the others are read each hour or each day",
            thousands(n)
        )
    });
    let outside = e
        .live_month_bytes
        .is_none()
        .then(|| crate::config::AS_THE_LARGEST.to_owned());
    let mut traffic: Vec<String> = [Some(live), outside, leaves, Some(history)]
        .into_iter()
        .flatten()
        .collect();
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

/// The lines of one subject. On a terminal they stand under the heading `of`, in a pipe each names it.
fn block(s: &mut String, style: &Style, of: &str, lines: Vec<(&str, Vec<String>)>) {
    if style.tty {
        let _ = writeln!(s, "{of}");
    }
    for (label, text) in lines {
        let label = if style.tty {
            format!("  {label}")
        } else {
            format!("{of} {label}")
        };
        summary(s, style, &label, &text);
    }
}

/// The NIP-66 publication, one line for each question of docs/spec/nip66.md#enable.
fn publication(s: &mut String, publish: Option<&PublishPlan>, style: &Style) {
    let effect = |word: &str| ("effect", vec![format!("census publishes NIP-66: {word}")]);
    let Some(p) = publish else {
        return block(s, style, "publication", vec![effect("no")]);
    };
    let file = match &p.key_file {
        Some(path) => format!("{} ([census.publish] key_file)", inert(path)),
        None => "identity_key (BIGBROTR_IDENTITY_KEY_FILE)".to_owned(),
    };
    let mode = p.key_mode.as_deref().unwrap_or("not known");
    let every = match p.report_every_s {
        3_600 => "hour".to_owned(),
        s => format!("{} min", s / 60),
    };
    let reports = match (p.reports_per_day, p.relays_up) {
        (Some(events), Some(relays)) => format!(
            "about {} events/day at {}",
            count(style, events),
            counted(style, relays, "relay", "relays")
        ),
        _ => "events/day not known: the registry is not read".to_owned(),
    };
    let extended = match p.extended {
        true => "on (TLS, DNS, network, HTTP and write facts in the format bigbrotr-1)",
        false => "off (the facts stay in SQL and the API; extended = true publishes them)",
    };
    let profile = match &p.name {
        Some(name) => format!("name \"{}\"", inert(name)),
        None => "no name ([identity] name is not set): it says what the key is".to_owned(),
    };
    let place = match p.places {
        false => "none: there is no [census] geo_database",
        true => {
            "at most 4 characters (39 × 20 km), fewer by the accuracy radius of geo_database; none for CDN addresses"
        }
    };
    let vantage = match (&p.vantage, p.vantage_auto) {
        (Some(cell), true) => format!("{cell} in the 10166 (auto: egress address in geo_database)"),
        (Some(cell), false) => format!("{cell} in the 10166"),
        (None, true) => "not known here (auto: egress address in geo_database)".to_owned(),
        (None, false) => "none in the 10166 (vantage = \"\")".to_owned(),
    };
    let lines = vec![
        effect("yes"),
        (
            "key",
            vec![format!("{file}{DOT}mode {mode}"), p.key.clone()],
        ),
        ("served", served("signing", p.served.as_deref())),
        ("relays", publish_relays(p)),
        (
            "30166",
            vec![format!("every {every} per relay{DOT}{reports}")],
        ),
        (
            "10166",
            vec![format!("on change{DOT}checks {}", p.checks.join(" "))],
        ),
        ("extended", vec![extended.to_owned()]),
        ("kind 0", vec![profile]),
        ("g tag", vec![place.to_owned()]),
        ("vantage", vec![vantage]),
    ];
    block(s, style, "publication", lines);
}

/// The relays of the publication, the limits of the strictest one that gets the 30166, and each one that does not.
fn publish_relays(p: &PublishPlan) -> Vec<String> {
    if p.relays.is_empty() {
        return vec!["none ([census.publish] relays is empty)".to_owned()];
    }
    let urls: Vec<&str> = p.relays.iter().map(|r| r.url.as_str()).collect();
    let mut lines = vec![first_items("relay", &urls)];
    let to = || p.relays.iter().filter(|r| r.gets_30166);
    let limits = [
        (
            "max_event_tags",
            to().filter_map(|r| r.max_event_tags).min(),
        ),
        (
            "max_message_length",
            to().filter_map(|r| r.max_message_length).min(),
        ),
    ];
    let limits: Vec<String> = limits
        .iter()
        .filter_map(|(name, least)| Some(format!("{name} {}", (*least)?)))
        .collect();
    lines.push(match limits.is_empty() {
        true => "no limit known".to_owned(),
        false => format!("strictest {}", limits.join(DOT)),
    });
    for relay in p.relays.iter().filter(|r| !r.gets_30166) {
        let below = |limit: Option<u64>, size: usize| {
            limit.filter(|limit| u64::try_from(size).is_ok_and(|size| *limit < size))
        };
        let why = match below(relay.max_event_tags, p.smallest_tags) {
            Some(max) => format!(
                "max_event_tags {max}, the smallest event has {} tags",
                p.smallest_tags
            ),
            None => format!(
                "max_message_length {}, the smallest event has {} bytes",
                relay.max_message_length.unwrap_or_default(),
                p.smallest_bytes
            ),
        };
        lines.push(format!(
            "left out of the 30166 delivery: {} ({why})",
            relay.url
        ));
    }
    lines
}

/// The view of the seeds and what `[rank.publish]` does with it, one line for each question of
/// docs/spec/nip85.md#enable.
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
    block(s, style, "ranking", lines);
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
    [
        ("service", service),
        ("served", served("service", publish.served.as_deref())),
        ("pushed", pushed),
    ]
}

/// Whether the relay interface answers with the events of a publication, which the `key` signs, and to whom.
fn served(key: &str, access: Option<&str>) -> Vec<String> {
    let by_key = format!("the relay interface answers REQ by the {key} key");
    match access {
        None => vec!["no ([serve] surfaces has no \"relay\")".to_owned()],
        Some("private") => vec![
            format!("{by_key} (access private:"),
            "a token, or NIP-42 with a key of the tokens file and [serve] url)".to_owned(),
        ],
        Some(access) => vec![format!("{by_key} (access {access})")],
    }
}

/// The bytes of an event, what the record takes on the disk and when history stops, by the header of the seed list;
/// `free_known`: the free space of the data folder is.
fn estimate_lines(e: &EstimateDoc, free_known: bool) -> Vec<String> {
    let Some(per_event) = &e.bytes_per_event else {
        let why = e.bytes_unknown.as_deref().unwrap_or_default();
        return vec![format!("not read: {why}")];
    };
    let low = e.bytes_per_event_low.as_ref().map(|low| low.total);
    let each = e.sized(low, per_event.total, |bytes| format!("{bytes} B"));
    let mut first = format!("{each} per event");
    let mut then = Vec::new();
    match (e.once(), e.monthly()) {
        (Some(once), Some(month)) if e.history_bytes > Some(0) => {
            let _ = write!(first, "{DOT}history {once} once");
            then.push(format!("then {month} a month"));
        }
        (Some(_), Some(month)) => then.push(format!("{month} a month")),
        _ => then.push("size unknown until 24 h of collection".to_owned()),
    }
    let present = e.present();
    let target = backup_need(e);
    if let Some(months) = e.months_to_history_guard {
        then.push(format!("history guard {}", runway(months)));
    } else if free_known && e.history_guard_bytes.is_some() {
        then.push("less free space than history needs".to_owned());
    }
    let seeds = match &e.seeds_date {
        Some(date) => format!("(estimate; seeds.txt {date})"),
        None => "(this build has no seed list)".to_owned(),
    };
    [
        Some(first),
        present,
        Some(then.join(DOT)),
        target,
        Some(seeds),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// What `content_max` saves (docs/spec/config.md#content-max); `at_most`: the events of the estimate are an upper bound.
fn large_lines(p: &LargePlan, at_most: bool) -> Vec<String> {
    let word = if at_most { "at most" } else { "about" };
    let much = match (p.events, p.month_bytes) {
        (Some(events), _) => format!(
            "about {} in {} events of this archive",
            disk_size(p.bytes),
            thousands(events)
        ),
        (None, month) => {
            let month = format!(
                "{} a month (estimate)",
                disk_size(month.unwrap_or_default())
            );
            if p.bytes > 0 {
                format!("{word} {} of history, then {month}", disk_size(p.bytes))
            } else {
                format!("{word} {month}")
            }
        }
    };
    vec![
        "contents above 16 KiB of kinds that people do not read:".to_owned(),
        much,
        "to leave them out: content_max = \"16KiB\" in [collect]".to_owned(),
    ]
}

/// The disk and the memory of the text index (docs/spec/config.md#search-cost); `share`: that of ClickHouse.
fn search_lines(p: &SearchPlan, share: u64, seeds_date: &str) -> Vec<String> {
    let (Some(disk), Some(largest), Some(index)) =
        (p.disk_bytes, p.largest_text_bytes, p.index_memory_bytes)
    else {
        let why = p.unknown.as_deref().unwrap_or_default();
        return vec![format!("the cost of the text index: {why}")];
    };
    let least = if p.at_least { "at least " } else { "" };
    let (part, basis) = match p.source {
        Source::Estimate => (
            "a month",
            format!("(estimate; seeds.txt {seeds_date}; the archive gives its own numbers)"),
        ),
        Source::Archive => ("the largest part", "(archive)".to_owned()),
    };
    vec![
        text_index(disk, p.month_bytes, p.at_most),
        format!(
            "memory {least}{} GB of the clickhouse part {} GB,",
            gb(index),
            gb(share)
        ),
        format!("for {} of text in {part}", disk_size(largest)),
        basis,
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
    if k.first_kept.is_some() && k.free_at_size_bytes.is_none() {
        // A duration: the first month of a size is the oldest one that the record holds now.
        lines.push("history asks no month before it, whatever since says,".to_owned());
        lines.push("but for the newest profiles, contact and relay lists".to_owned());
    }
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
    let (Some(m), Some(c), Some(d)) = (&doc.memory, &doc.collect, &doc.disk) else {
        return;
    };
    for part in &m.parts {
        let _ = writeln!(s, "memory.parts.{}\t{}\tcomputed", part.service, part.bytes);
    }
    for (k, v) in [
        ("memory.rank_bytes", m.rank_bytes),
        ("collect.dedupe_map_bytes", c.dedupe_map_bytes),
        ("collect.socket_room", c.socket_room),
        ("collect.live", c.live),
        ("collect.history_pool", c.history_pool),
        ("collect.live_pool_bytes", c.live_pool_bytes),
        ("collect.history_cap_bytes", c.history_cap_bytes),
        ("collect.cold_total_bytes", c.cold_total_bytes),
        ("collect.message_limit_bytes", c.message_limit_bytes),
        ("collect.need_bytes", c.need_bytes),
        ("collect.live_month_bytes", c.live_month_bytes),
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
    let search = e.search.as_ref();
    for (k, v) in [
        (
            "bytes_per_event.total",
            e.bytes_per_event.as_ref().map(|b| b.total),
        ),
        (
            "bytes_per_event_low.total",
            e.bytes_per_event_low.as_ref().map(|b| b.total),
        ),
        ("month_bytes", e.month_bytes),
        ("month_bytes_low", e.month_bytes_low),
        ("history_bytes", e.history_bytes),
        ("history_bytes_low", e.history_bytes_low),
        ("history_present_bytes", e.history_present_bytes),
        (
            "large_content.bytes",
            e.large_content.as_ref().map(|l| l.bytes),
        ),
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
        ("search.disk_bytes", search.and_then(|p| p.disk_bytes)),
        ("search.month_bytes", search.and_then(|p| p.month_bytes)),
        (
            "search.largest_text_bytes",
            search.and_then(|p| p.largest_text_bytes),
        ),
        (
            "search.index_memory_bytes",
            search.and_then(|p| p.index_memory_bytes),
        ),
        ("search.memory_bytes", search.and_then(|p| p.memory_bytes)),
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
        summary(s, style, "filters", &filter_lines(doc, f));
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

/// `1 error`, `2 errors`.
fn plural(n: usize, word: &str) -> String {
    let end = if n == 1 { "" } else { "s" };
    format!("{n} {word}{end}")
}
