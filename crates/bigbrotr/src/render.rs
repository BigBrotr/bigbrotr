//! The text of each document for people (docs/spec/cli.md#rules): a rendering of its JSON document and nothing more.
//! Each printer takes the document and the style, no store and no clock, so the same document gives the same text;
//! every string from a relay or an author passes `inert` (docs/spec/security.md#output).

use std::fmt::Write;

use bigbrotr_core::doc::ProblemDoc;
use bigbrotr_store::MigrateDoc;
use bigbrotr_store::ops::doctor::{DoctorDoc, Severity};
use bigbrotr_store::ops::prune::PruneDoc;
use bigbrotr_store::ops::scrub::ScrubDoc;
use bigbrotr_store::ops::{Marks, OpsReport};
use serde_json::Value;

use crate::cli::Style;
use crate::config::{Finding, kinds};
use crate::doc::{ConfigCheckDoc, Threshold};

pub(crate) mod census;
pub(crate) mod event;
pub(crate) mod form;
pub(crate) mod inert;
pub(crate) mod relay;
pub(crate) mod sql;
pub(crate) mod status;

#[cfg(test)]
mod examples;
#[cfg(test)]
mod golden_texts;
#[cfg(test)]
mod modes;

use form::{gb, gb1, labelled, mb, size, thousands};
pub(crate) use inert::{ascii, inert};

/// `config check`: the values with their origins, the memory split, what the collect share holds, then the
/// findings and their count (docs/spec/config.md#config-check).
pub(crate) fn config_check(doc: &ConfigCheckDoc, style: &Style) -> String {
    let mut s = String::new();
    if !style.quiet {
        let mark = if doc.errors.is_empty() {
            style.ok()
        } else {
            style.error()
        };
        line(&mut s, style, &[&mark, &doc.file]);
    }
    if !style.quiet && !doc.kinds.is_empty() {
        kind_table(&mut s, doc, style);
    } else if !style.quiet {
        let relays = doc.collect.as_ref().map_or(0, |c| c.relays);
        let rows: Vec<(&str, String, String)> = doc
            .values
            .iter()
            .map(|v| {
                // The sockets and the pace are one sentence in both forms: a total and its parts.
                let value = if style.tty || v.value.is_object() {
                    value_text(&v.key, &v.value, relays)
                } else {
                    bare(&v.value)
                };
                let origin = match &v.not_applied {
                    Some(why) => format!("{} · not applied in this build: {why}", v.origin),
                    None => v.origin.clone(),
                };
                (v.key.as_str(), value, origin)
            })
            .collect();
        let keys = rows.iter().map(|r| r.0.chars().count()).max().unwrap_or(0);
        let width = rows
            .iter()
            .map(|r| r.1.chars().count())
            .max()
            .unwrap_or(0)
            .max(5);
        if style.tty && !rows.is_empty() {
            let _ = writeln!(s, "{:<keys$}  {:<width$}  origin", "key", "value");
        }
        for (key, value, origin) in &rows {
            if style.tty {
                let _ = writeln!(s, "{key:<keys$}  {value:<width$}  {origin}");
            } else {
                let _ = writeln!(s, "{key}\t{value}\t{origin}");
            }
        }
        if let (Some(m), Some(c), Some(d), Some(t)) =
            (&doc.memory, &doc.collect, &doc.disk, &doc.traffic)
        {
            if style.tty {
                let _ = writeln!(
                    s,
                    "memory    {} GB → clickhouse {} GB · collect {} · serve {} · postgres {} · fixed first: census \
                     and maintain {}",
                    gb(m.memory_bytes),
                    gb(m.clickhouse_bytes),
                    gb(m.collect_bytes),
                    gb(m.serve_bytes),
                    gb(m.postgres_bytes),
                    gb(m.fixed_bytes),
                );
                let _ = writeln!(
                    s,
                    "collect   {} sockets × 576 KiB = {} GB · message pool {} · dedupe map {} ({} events a day, \
                     estimate) · work {} · pool floor {} · room for {} sockets",
                    thousands(c.sockets),
                    gb(c.sockets.saturating_mul(c.socket_bytes)),
                    gb(c.message_pool_bytes),
                    gb(c.dedupe_map_bytes),
                    thousands(c.events_per_day),
                    gb(c.working_memory_bytes),
                    gb(c.pool_floor_bytes),
                    thousands(c.socket_room),
                );
                let what = if c.discovered { "active" } else { "listed" };
                let out_of_live = c.relays - c.live;
                let live = if out_of_live == 0 {
                    format!("every {what} relay has a live socket")
                } else {
                    format!(
                        "{} {what} relays have no live socket (daily req revisit)",
                        thousands(out_of_live)
                    )
                };

                let _ = writeln!(
                    s,
                    "          {live}; history pool {} (floor {}) · live pool {} MB · history cap {} MB · cold \
                     buffers {} MB, {} MB per relay\n          message limit {} B (max_event_size + 1 KiB)",
                    thousands(c.history_pool),
                    c.history_floor,
                    mb(c.live_pool_bytes),
                    mb(c.history_cap_bytes),
                    mb(c.cold_total_bytes),
                    mb(c.cold_per_relay_bytes),
                    thousands(c.message_limit_bytes),
                );
                let _ = writeln!(
                    s,
                    "need      {} GB for every relay live and the full history pool → memory = \"{}GB\" (estimate; \
                     seed list {})",
                    gb1(c.need_bytes),
                    c.need_bytes.div_ceil(1_000_000_000),
                    c.seeds_date,
                );
                let _ = writeln!(
                    s,
                    "disk      inserts refused at {} free · live stops at {} · history stops at {} · alert at {}",
                    free(&d.refuse),
                    free(&d.collection_stop),
                    free(&d.history_stop),
                    free(&d.alert),
                );
                let _ = writeln!(
                    s,
                    "traffic   live about {} GB a month (estimate) · history at most {} · transfer {}",
                    gb(t.live_month_bytes),
                    t.bandwidth_bytes_per_s
                        .map_or("no limit".to_owned(), |b| format!("{} MB/s", mb(b))),
                    t.transfer_per_month_bytes
                        .map_or("no limit".to_owned(), |b| format!("{} GB a month", gb(b))),
                );
            } else {
                for (k, v) in [
                    ("memory.fixed_bytes", m.fixed_bytes),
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
            }
        }
    }
    if !style.quiet && doc.kinds.is_empty() {
        if let Some(f) = &doc.filters {
            labelled(
                &mut s,
                style,
                LABEL,
                "filters",
                &format!("live {} · history {}", f.live, f.history),
            );
        }
        labelled(&mut s, style, LABEL, "relays see", &doc.relays_see);
        for n in &doc.notes {
            labelled(&mut s, style, LABEL, "note", n);
        }
        if !doc.setup.is_empty() {
            labelled(
                &mut s,
                style,
                LABEL,
                "setup",
                &format!("{} ({})", doc.setup.join(" · "), setup_hints(&doc.setup)),
            );
        }
    }
    for f in &doc.errors {
        finding(&mut s, &style.error(), &doc.file, f);
    }
    for f in &doc.warnings {
        finding(&mut s, &style.warning(), &doc.file, f);
    }
    if !style.quiet {
        let mut count = format!(
            "{}, {}",
            plural(doc.errors.len(), "error"),
            plural(doc.warnings.len(), "warning")
        );
        if !doc.errors.is_empty() {
            count.push_str(" in ");
            count.push_str(&doc.file);
            // `collect-share` comes from the checks across keys and `this-build` after them: both mean they ran.
            if doc
                .errors
                .iter()
                .any(|f| f.rule != "collect-share" && f.rule != "this-build")
            {
                count.push_str(". Checks across keys did not run");
            }
            count.push_str(". Nothing was started.");
        }
        let _ = writeln!(s, "{count}");
    }
    s
}

/// `--kind`: the level of each kind asked, its rule, origin and class, then the two filters.
fn kind_table(s: &mut String, doc: &ConfigCheckDoc, style: &Style) {
    let rows = doc.kinds.iter().map(|k| {
        [
            k.kind.to_string(),
            k.level.clone(),
            k.rule.clone(),
            k.origin.clone(),
            match &k.not_applied {
                Some(why) => format!("{} · not applied in this build: {why}", k.class),
                None => k.class.clone(),
            },
        ]
    });
    if style.tty {
        let _ = writeln!(
            s,
            "{:<6} {:<6} {:<37} {:<16} NIP-01 class",
            "kind", "level", "rule", "origin"
        );
        for [kind, level, rule, origin, class] in rows {
            let _ = writeln!(s, "{kind:<6} {level:<6} {rule:<37} {origin:<16} {class}");
        }
    } else {
        for row in rows {
            let _ = writeln!(s, "{}", row.join("\t"));
        }
    }
    if let Some(f) = &doc.filters {
        labelled(s, style, LABEL, "live filter", &f.live);
        labelled(s, style, LABEL, "history filter", &f.history);
    }
}

/// Where each open gap is closed: the backup URL, then the secret files of the alert targets that are off.
fn setup_hints(gaps: &[String]) -> String {
    let mut hints = Vec::new();
    if gaps.iter().any(|g| g.starts_with("backup")) {
        hints.push("BIGBROTR_BACKUP_URL: deploy.md#backup".to_owned());
    }
    let secrets: Vec<&str> = [("notify", "notify_url"), ("heartbeat", "heartbeat_url")]
        .iter()
        .filter(|(gap, _)| gaps.iter().any(|g| g.starts_with(gap)))
        .map(|(_, file)| *file)
        .collect();
    if !secrets.is_empty() {
        let files = if secrets.len() == 1 { "file" } else { "files" };
        hints.push(format!(
            "secret {files} {}: deploy.md#monitoring",
            secrets.join(", ")
        ));
    }
    hints.join("; ")
}

/// The column of the labels of the summary of `config check`: the longest label and a space.
const LABEL: usize = 16;

fn finding(s: &mut String, mark: &str, file: &str, f: &Finding) {
    let _ = match (f.line, f.column) {
        (Some(l), Some(c)) => writeln!(s, "{mark} {file}:{l}:{c}: {}", f.message),
        _ => writeln!(s, "{mark} {file}: {}", f.message),
    };
}

/// One line: aligned with spaces on a terminal, tab-separated in a pipe.
fn line(s: &mut String, style: &Style, cells: &[&str]) {
    let _ = writeln!(s, "{}", cells.join(if style.tty { " " } else { "\t" }));
}

/// The value column for people; `relays`: the relays that `"discovered"` gives now.
fn value_text(key: &str, value: &Value, relays: u64) -> String {
    match (key, value) {
        ("collect.relays", Value::String(d)) => {
            format!("{d} → {} relays of the seed list", thousands(relays))
        }
        ("collect.kinds.encrypted", Value::String(level)) => {
            format!("{level} → {}", kinds::runs(kinds::ENCRYPTED))
        }
        ("ephemeral kinds", Value::String(level)) => format!("{level} → 20000-29999 unless named"),
        ("census.canary", Value::Array(list)) if list.is_empty() => {
            "[]: a pool of 9 active relays, 3 per probe".to_owned()
        }
        ("collect.relays", Value::Array(list)) => {
            let urls: Vec<String> = list.iter().map(bare).collect();
            format!("{}: {}", plural(urls.len(), "relay"), urls.join(", "))
        }
        ("collect.max_event_size", Value::Number(n)) => {
            format!("{} B", thousands(n.as_u64().unwrap_or(0)))
        }
        ("resources.memory", Value::Number(n)) => format!("{} GB", gb(n.as_u64().unwrap_or(0))),
        ("resources.connections", Value::Object(o)) => {
            let n = |k: &str| thousands(o.get(k).and_then(Value::as_u64).unwrap_or(0));
            format!(
                "{} → {} live + {} history",
                n("sockets"),
                n("live"),
                n("history")
            )
        }
        ("resources.new_connections_per_second", Value::Object(o)) => {
            let n = |k: &str| thousands(o.get(k).and_then(Value::as_u64).unwrap_or(0));
            format!(
                "{}/s → collect {} ms · census {} ms between opens",
                n("per_second"),
                n("collect_gap_ms"),
                n("census_gap_ms")
            )
        }
        ("resources.disk_free_min", Value::Number(n)) => {
            format!("{} GB", gb(n.as_u64().unwrap_or(0)))
        }
        ("resources.bandwidth", Value::Number(n)) => match n.as_u64().unwrap_or(0) {
            0 => "no limit".to_owned(),
            b => format!("{} MB/s", mb(b)),
        },
        ("resources.transfer_per_month", Value::Number(n)) => match n.as_u64().unwrap_or(0) {
            0 => "no limit".to_owned(),
            b => format!("{} GB", gb(b)),
        },
        _ => bare(value),
    }
}

/// A free-space threshold: GB with two decimals, or a percent of the volume.
fn free(t: &Threshold) -> String {
    match t {
        Threshold::Bytes(b) => format!("{} GB", gb(*b)),
        Threshold::Percent(p) => format!("{p:.2}% of the volume"),
    }
}

/// A value with no quotes: a list joined with commas, a number as digits.
fn bare(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(list) => list.iter().map(bare).collect::<Vec<_>>().join(","),
        other => other.to_string(),
    }
}

/// The document of an operations command.
pub(crate) fn ops(report: &OpsReport, style: &Style) -> String {
    match report {
        OpsReport::Doctor(doc) => doctor(doc, style),
        OpsReport::Scrub(doc) => scrub(doc, style),
        OpsReport::Prune(doc) => prune(doc, style),
        OpsReport::Reconcile(doc) => doc.text(),
        OpsReport::Backup(doc) => doc.render(Marks::PIPE),
        OpsReport::Restore(doc) => doc.render(Marks::PIPE),
    }
}

/// `prune` (docs/spec/cli.md#prune): the text of the store, with `✓` and `✗` on a terminal and words in a pipe.
pub(crate) fn prune(doc: &PruneDoc, style: &Style) -> String {
    let (ok, error) = (style.ok(), style.fail());
    doc.render(Marks {
        ok: &ok,
        error: &error,
    })
}

/// `migrate`: one line per migration applied, then the schema of each engine.
pub(crate) fn migrate(doc: &MigrateDoc, style: &Style) -> String {
    let mut s = String::new();
    if !style.quiet {
        for a in &doc.applied {
            let name = format!("{:04}_{}", a.version, a.name);
            line(&mut s, style, &[&style.ok(), &a.engine, &name, "applied"]);
        }
    }
    let result = if doc.applied.is_empty() {
        "nothing to apply"
    } else {
        "applied"
    };
    if style.tty {
        let _ = writeln!(
            s,
            "{} {result} · schema clickhouse {:04} · postgres {:04}",
            style.ok(),
            doc.schema.clickhouse,
            doc.schema.postgres
        );
    } else {
        let _ = writeln!(
            s,
            "schema\t{}\t{}",
            doc.schema.clickhouse, doc.schema.postgres
        );
    }
    s
}

/// `doctor`: one line per section, then the count, then each problem with its fixes (docs/spec/cli.md#doctor). `-q`:
/// the count and the problems. In a pipe each section line is one row per item: section, item, value, mark.
pub(crate) fn doctor(doc: &DoctorDoc, style: &Style) -> String {
    let mut s = String::new();
    let mark = |good: bool| if good { style.ok() } else { style.fail() };
    if !style.quiet {
        let e = &doc.engines;
        let (ch, pg) = (doc.schema.clickhouse, doc.schema.postgres);
        let mut sections: Vec<(&str, Vec<Item>)> = vec![
            (
                "engines",
                vec![
                    Item::check("clickhouse", &e.clickhouse.version, e.clickhouse.reachable),
                    Item::check("postgres", &e.postgres.version, e.postgres.reachable),
                ],
            ),
            (
                "schema",
                vec![
                    Item::schema("clickhouse", ch.applied, ch.applied == ch.expected),
                    Item::schema("postgres", pg.applied, pg.applied == pg.expected),
                    Item::check("hashes_match", "", ch.hashes_match && pg.hashes_match),
                ],
            ),
        ];
        if let Some(d) = &doc.data {
            sections.push((
                "data",
                [
                    ("events", d.events),
                    ("sightings", d.sightings),
                    ("relays_with_sightings", d.relays_with_sightings),
                ]
                .into_iter()
                .map(|(key, n)| Item::count(key, n, None))
                .collect(),
            ));
        }
        if let Some(inv) = &doc.invariants {
            sections.push((
                "invariants",
                inv.list()
                    .into_iter()
                    .map(|(key, n)| {
                        if doc.prune.is_some() && WRITE_CHAIN.contains(&key) {
                            Item::noted(key, n, "prune in progress")
                        } else {
                            Item::count(key, n, Some(n == 0))
                        }
                    })
                    .collect(),
            ));
        }
        for (section, items) in &sections {
            if style.tty {
                // The invariants go two to a line, as in the spec: six on one line do not fit 120 columns.
                let per_line = if *section == "invariants" {
                    2
                } else {
                    items.len()
                };
                for (i, chunk) in items.chunks(per_line).enumerate() {
                    let head = if i == 0 { *section } else { "" };
                    let words: Vec<String> = chunk.iter().map(|item| item.text(&mark)).collect();
                    let _ = writeln!(s, "{head:<11} {}", words.join(" · "));
                }
            } else {
                for item in items {
                    let _ = writeln!(s, "{section}\t{}", item.row(&mark));
                }
            }
        }
        if style.tty {
            let _ = writeln!(
                s,
                "disk        {} free · {:.1} % of the volume",
                size(doc.disk.free_bytes),
                doc.disk.free_ratio * 100.0
            );
        } else {
            let _ = writeln!(s, "disk\tfree_bytes\t{}", doc.disk.free_bytes);
            let _ = writeln!(s, "disk\tfree_ratio\t{}", doc.disk.free_ratio);
        }
    }
    let summary = &doc.summary;
    if style.tty {
        let _ = writeln!(
            s,
            "{} {} ok · {} · {}",
            mark(doc.ok),
            summary.ok,
            plural(count(summary.warn), "warning"),
            plural(count(summary.fail), "problem")
        );
    } else {
        let _ = writeln!(
            s,
            "{}\t{}\t{}\t{}",
            mark(doc.ok),
            summary.ok,
            summary.warn,
            summary.fail
        );
    }
    for f in &doc.findings {
        match (f.severity, style.tty) {
            // A warning goes on: its detail says what it is ("prune in progress: …"), and its fix is no repair.
            (Severity::Warning, true) => {
                let _ = writeln!(s, "{} {}", style.warning(), f.detail);
                for fix in &f.fix {
                    let _ = writeln!(s, "  {fix}");
                }
            }
            (Severity::Problem, true) => {
                // The spec names an invariant by itself: "cursors beyond acknowledged", not "invariants cursors ...".
                let name = f.key.replace(['.', '_'], " ");
                let name = name.strip_prefix("invariants ").unwrap_or(&name);
                let _ = writeln!(s, "{name}: {}", f.detail);
                let _ = writeln!(s, "Fix it without deleting anything:");
                for fix in &f.fix {
                    let _ = writeln!(s, "  {fix}");
                }
            }
            (severity, false) => {
                let mark = match severity {
                    Severity::Problem => style.fail(),
                    Severity::Warning => style.warning(),
                };
                let _ = writeln!(s, "{mark}\t{}\t{}", f.key, f.detail);
                for fix in &f.fix {
                    let _ = writeln!(s, "fix\t{}\t{fix}", f.key);
                }
            }
        }
    }
    s
}

/// The two invariants of the write chain: a prune between its steps raises them, so while one is `running` they are
/// shown with their note and no mark (docs/spec/data.md#prune-restart).
const WRITE_CHAIN: [&str; 2] = ["sightings_without_event", "events_without_sighting"];

/// One item of a `doctor` section: its key, its value for people and for a pipe, and its check when it has one.
struct Item {
    key: &'static str,
    text: String,
    bare: String,
    good: Option<bool>,
}

impl Item {
    fn check(key: &'static str, value: &str, good: bool) -> Item {
        Item {
            key,
            text: value.to_owned(),
            bare: if value.is_empty() {
                good.to_string()
            } else {
                value.to_owned()
            },
            good: Some(good),
        }
    }

    /// A schema version: `0014` for people, `14` in a pipe.
    fn schema(key: &'static str, applied: u32, good: bool) -> Item {
        Item {
            key,
            text: format!("{applied:04}"),
            bare: applied.to_string(),
            good: Some(good),
        }
    }

    fn count(key: &'static str, n: u64, good: Option<bool>) -> Item {
        Item {
            key,
            text: thousands(n),
            bare: n.to_string(),
            good,
        }
    }

    /// A count that is not judged now, with the reason: `events without sighting 5 (prune in progress)`.
    fn noted(key: &'static str, n: u64, note: &str) -> Item {
        Item {
            key,
            text: format!("{} ({note})", thousands(n)),
            bare: format!("{n}\t{note}"),
            good: None,
        }
    }

    /// `clickhouse 0014 ✓`, `hashes match ✓`.
    fn text(&self, mark: &impl Fn(bool) -> String) -> String {
        let mut words = vec![self.key.replace('_', " ")];
        if !self.text.is_empty() {
            words.push(self.text.clone());
        }
        if let Some(good) = self.good {
            words.push(mark(good));
        }
        words.join(" ")
    }

    /// `clickhouse\t14\tok`, `events\t1712408113`.
    fn row(&self, mark: &impl Fn(bool) -> String) -> String {
        match self.good {
            Some(good) => format!("{}\t{}\t{}", self.key, self.bare, mark(good)),
            None => format!("{}\t{}", self.key, self.bare),
        }
    }
}

/// `scrub`: the result line, then the first 100 bad ids, one per line (docs/spec/cli.md#short-commands). The text is
/// the result, so `-q` prints the same.
pub(crate) fn scrub(doc: &ScrubDoc, style: &Style) -> String {
    let mark = if doc.ok { style.ok() } else { style.fail() };
    let mut s = if style.tty {
        format!(
            "{mark} checked {} · bad id {} · bad signature {}\n",
            thousands(doc.checked),
            thousands(doc.bad_id),
            thousands(doc.bad_sig)
        )
    } else {
        format!("{mark}\t{}\t{}\t{}\n", doc.checked, doc.bad_id, doc.bad_sig)
    };
    for id in &doc.bad_ids {
        let _ = writeln!(s, "{id}");
    }
    s
}

/// A failed command, for stderr: what, why, the ways forward. The detail and the fixes can quote bytes of the record
/// (a ClickHouse error copies the values it failed on, docs/spec/cli.md#sql): each line is inert.
pub(crate) fn problem(p: &ProblemDoc, style: &Style) -> String {
    let detail: Vec<String> = p.detail.split('\n').map(inert).collect();
    let mut s = format!("{} {}\n{}\n", style.error(), p.title, detail.join("\n"));
    for fix in &p.fix {
        let _ = writeln!(s, "  {}", inert(fix));
    }
    s
}

/// A count of the document as the `usize` of `plural`.
fn count(n: u32) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

#[cfg(test)]
mod tests {
    use bigbrotr_store::ops::doctor::{
        Data, DiskFree, DoctorDoc, DoctorFormat, EngineState, Engines, Finding, Invariants,
        PruneInProgress, SchemaState, Schemas, Severity, Summary,
    };
    use bigbrotr_store::ops::prune::{PruneDoc, PruneFormat};
    use bigbrotr_store::ops::scrub::{ScrubDoc, ScrubFormat};

    use super::{doctor, prune, scrub, thousands};
    use crate::cli::Style;

    const TERMINAL: Style = Style {
        tty: true,
        color: false,
        quiet: false,
    };
    const PIPE: Style = Style {
        tty: false,
        color: false,
        quiet: false,
    };

    fn quiet(style: Style) -> Style {
        Style {
            quiet: true,
            ..style
        }
    }

    /// The `doctor/1` of the example of docs/spec/cli.md#doctor, cut to the sections of v0.1; `cursors`: the value of
    /// `cursors_beyond_acknowledged`, 41 in the example of a problem.
    fn doctor_doc(cursors: u64) -> DoctorDoc {
        let schema = |n| SchemaState {
            applied: n,
            expected: n,
            hashes_match: true,
        };
        let engine = |v: &str| EngineState {
            reachable: true,
            version: v.to_owned(),
        };
        let findings: Vec<Finding> = (cursors > 0)
            .then(|| Finding {
                key: "invariants.cursors_beyond_acknowledged".into(),
                severity: Severity::Problem,
                detail: "41 cursors claim history the record does not hold".into(),
                fix: vec!["bigbrotr reconcile".into(), "bigbrotr doctor".into()],
            })
            .into_iter()
            .collect();
        let fail = u32::try_from(findings.len()).unwrap_or(0);
        DoctorDoc {
            format: DoctorFormat::V1,
            ok: findings.is_empty(),
            engines: Engines {
                clickhouse: engine("26.8.59.11"),
                postgres: engine("18.1"),
            },
            schema: Schemas {
                clickhouse: schema(14),
                postgres: schema(9),
            },
            data: Some(Data {
                events: 1_712_408_113,
                sightings: 16_203_557_004,
                relays_with_sightings: 1688,
                first_seen_min: Some("2027-05-12T09:11:41Z".into()),
                first_seen_max: Some("2027-05-18T07:40:09Z".into()),
                span_s: Some(512_308),
            }),
            invariants: Some(Invariants {
                cursors_beyond_acknowledged: cursors,
                ..Invariants::default()
            }),
            invariants_checked_to: None,
            detached_parts: None,
            parts: None,
            disk: DiskFree {
                free_bytes: 3_190_000_000_000,
                free_ratio: 0.886,
                refuse_bytes: Some(31_000_000_000),
                collection_stop_bytes: Some(41_300_000_000),
                history_stop_bytes: Some(51_700_000_000),
            },
            backup: None,
            prune: None,
            findings,
            summary: Summary {
                ok: 10 - fail,
                warn: 0,
                fail,
            },
        }
    }

    // Property: on a terminal each section is one aligned line of symbols, the invariants two to a line, then the
    // count. Source of truth: the lines of the example of docs/spec/cli.md#doctor that v0.1 reports (no users, no
    // "in ./data", no stored invariants, no disk thresholds).
    #[test]
    fn doctor_terminal_is_the_spec_example() {
        assert_eq!(
            doctor(&doctor_doc(0), &TERMINAL),
            "\
engines     clickhouse 26.8.59.11 ✓ · postgres 18.1 ✓
schema      clickhouse 0014 ✓ · postgres 0009 ✓ · hashes match ✓
data        events 1,712,408,113 · sightings 16,203,557,004 · relays with sightings 1,688
invariants  sightings without event 0 ✓ · events without sighting 0 ✓
            sessions beyond data 0 ✓ · cursors beyond acknowledged 0 ✓
            relays missing in clickhouse 0 ✓ · identity sequences behind data 0 ✓
disk        3.19 TB free · 88.6 % of the volume
✓ 10 ok · 0 warnings · 0 problems
"
        );
    }

    // Property: a problem marks its line `✗`, the count says `1 problem`, and the problem follows with its fixes;
    // `-q` keeps only the count and the problems. Source of truth: the example of a problem of
    // docs/spec/cli.md#doctor and the `-q` row of docs/spec/cli.md#output ("the last line and the problems").
    #[test]
    fn doctor_terminal_problem_and_quiet() {
        let doc = doctor_doc(41);
        let text = doctor(&doc, &TERMINAL);
        assert!(
            text.contains(
                "\n            sessions beyond data 0 ✓ · cursors beyond acknowledged 41 ✗\n"
            ),
            "{text}"
        );
        let tail = "\
✗ 9 ok · 0 warnings · 1 problem
cursors beyond acknowledged: 41 cursors claim history the record does not hold
Fix it without deleting anything:
  bigbrotr reconcile
  bigbrotr doctor
";
        assert!(text.ends_with(tail), "{text}");
        assert_eq!(doctor(&doc, &quiet(TERMINAL)), tail);
    }

    // Property: in a pipe there is no symbol, no header and no separator in a number: one tab-separated row per item,
    // the marks as words. Source of truth: the "Pipe or file" row of docs/spec/cli.md#output and the values of the
    // document.
    #[test]
    fn doctor_pipe_rows_and_quiet() {
        let doc = doctor_doc(41);
        let text = doctor(&doc, &PIPE);
        assert_eq!(
            text,
            "\
engines\tclickhouse\t26.8.59.11\tok
engines\tpostgres\t18.1\tok
schema\tclickhouse\t14\tok
schema\tpostgres\t9\tok
schema\thashes_match\ttrue\tok
data\tevents\t1712408113
data\tsightings\t16203557004
data\trelays_with_sightings\t1688
invariants\tsightings_without_event\t0\tok
invariants\tevents_without_sighting\t0\tok
invariants\tsessions_beyond_data\t0\tok
invariants\tcursors_beyond_acknowledged\t41\terror:
invariants\trelays_missing_in_clickhouse\t0\tok
invariants\tidentity_sequences_behind_data\t0\tok
disk\tfree_bytes\t3190000000000
disk\tfree_ratio\t0.886
error:\t9\t0\t1
error:\tinvariants.cursors_beyond_acknowledged\t41 cursors claim history the record does not hold
fix\tinvariants.cursors_beyond_acknowledged\tbigbrotr reconcile
fix\tinvariants.cursors_beyond_acknowledged\tbigbrotr doctor
"
        );
        let quiet = doctor(&doc, &quiet(PIPE));
        assert!(text.ends_with(&quiet), "{quiet}");
        assert!(quiet.starts_with("error:\t9\t0\t1\n"), "{quiet}");
        assert!(!text.contains('✓') && !text.contains('✗') && !text.contains(','));
    }

    // Property: the color goes on the symbol only, never on the sentence. Source of truth: docs/spec/cli.md#output.
    #[test]
    fn doctor_color_on_the_symbol_only() {
        let colored = Style {
            color: true,
            ..TERMINAL
        };
        let text = doctor(&doctor_doc(0), &colored);
        assert!(
            text.ends_with("\x1b[32m✓\x1b[0m 10 ok · 0 warnings · 0 problems\n"),
            "{text}"
        );
    }

    /// The `doctor/1` of a database with a prune stopped after step 2: the events of its months have no sighting.
    fn stopped_prune() -> DoctorDoc {
        let mut doc = doctor_doc(0);
        doc.invariants = Some(Invariants {
            events_without_sighting: 6,
            ..Invariants::default()
        });
        doc.prune = Some(PruneInProgress {
            id: 1,
            what: "months".into(),
            months: vec![202_411, 202_412],
            step: 2,
        });
        doc.findings = vec![Finding {
            key: "prune".into(),
            severity: Severity::Warning,
            detail: "prune in progress: months 2024-11 → 2024-12, step 2 of 3".into(),
            fix: vec!["the next start of maintain finishes it".into()],
        }];
        doc.summary = Summary {
            ok: 10,
            warn: 1,
            fail: 0,
        };
        doc
    }

    // Property: while a prune runs, the two invariants of the write chain carry the note "prune in progress" and no
    // mark, the other four keep theirs, and the warning is printed as a warning with its fix, never under "Fix it
    // without deleting anything"; in a pipe the note is the fourth cell and the warning row starts with `warning:`.
    // Source of truth: docs/spec/cli.md#doctor ("warns `prune in progress: <what> <arg>, step <n> of 3` and does not
    // count events_without_sighting and sightings_without_event") and docs/spec/data.md#prune-restart.
    #[test]
    fn doctor_prune_in_progress() {
        let doc = stopped_prune();
        let text = doctor(&doc, &TERMINAL);
        assert!(
            text.contains(
                "invariants  sightings without event 0 (prune in progress) · events without sighting 6 (prune in \
                 progress)\n            sessions beyond data 0 ✓ · cursors beyond acknowledged 0 ✓\n"
            ),
            "{text}"
        );
        assert!(
            text.ends_with(
                "✓ 10 ok · 1 warning · 0 problems\nwarning: prune in progress: months 2024-11 → 2024-12, step 2 of \
                 3\n  the next start of maintain finishes it\n"
            ),
            "{text}"
        );
        assert!(!text.contains("Fix it without deleting anything"), "{text}");
        let pipe = doctor(&doc, &PIPE);
        assert!(
            pipe.contains("invariants\tevents_without_sighting\t6\tprune in progress\n"),
            "{pipe}"
        );
        assert!(
            pipe.ends_with(
                "warning:\tprune\tprune in progress: months 2024-11 → 2024-12, step 2 of 3\nfix\tprune\tthe next \
                 start of maintain finishes it\n"
            ),
            "{pipe}"
        );
        // With no prune running the same values are judged.
        let judged = doctor(
            &DoctorDoc {
                prune: None,
                ..stopped_prune()
            },
            &TERMINAL,
        );
        assert!(judged.contains("events without sighting 6 ✗"), "{judged}");
    }

    // Property: the result line of a prune has `✓` on a terminal and `ok` in a pipe. Source of truth: the example of
    // docs/spec/cli.md#prune ("✓ dropped 49 months · … · marker removed for 2020-11 → 2024-12") and the "Pipe or file"
    // row of docs/spec/cli.md#output.
    #[test]
    fn prune_marks_of_the_terminal() {
        let doc = PruneDoc {
            format: PruneFormat::V1,
            ok: true,
            what: "months".into(),
            before: Some("2025-01".into()),
            kind: None,
            to: None,
            from: Vec::new(),
            stores: None,
            author: None,
            event: None,
            dry_run: false,
            months: vec![202_011, 202_412],
            samples_months: Vec::new(),
            events: None,
            rows: 1_000,
            bytes: 412_000_000_000,
            id: Some(1),
            finished: Vec::new(),
            rebuilds: Vec::new(),
            free_bytes: Some(412_000_000_000),
        };
        let terminal = prune(&doc, &TERMINAL);
        let last = terminal.lines().last().unwrap();
        assert!(last.starts_with("✓ dropped 2 months"), "{terminal}");
        assert!(
            last.ends_with(
                "marker removed for 2020-11 → 2024-12 (presence there: unknown, removed)"
            ),
            "{terminal}"
        );
        let pipe = prune(&doc, &PIPE);
        assert!(
            pipe.lines().last().unwrap().starts_with("ok dropped"),
            "{pipe}"
        );
        assert!(!pipe.contains('✓'), "{pipe}");
    }

    fn scrub_doc(bad_ids: &[&str]) -> ScrubDoc {
        let bad = u64::try_from(bad_ids.len()).unwrap_or(u64::MAX);
        ScrubDoc {
            format: ScrubFormat::V1,
            ok: bad == 0,
            checked: 167_425_709,
            bad,
            bad_id: bad,
            bad_sig: 0,
            bad_ids: bad_ids.iter().map(|id| (*id).to_owned()).collect(),
        }
    }

    // Property: one result line `checked N · bad id N · bad signature N`, then the bad ids, one per line; in a pipe the
    // same line as words and bare numbers; `-q` prints the same result. Source of truth: the `scrub` row of
    // docs/spec/cli.md#short-commands and the rows of docs/spec/cli.md#output.
    #[test]
    fn scrub_terminal_pipe_and_quiet() {
        let good = scrub_doc(&[]);
        assert_eq!(
            scrub(&good, &TERMINAL),
            "✓ checked 167,425,709 · bad id 0 · bad signature 0\n"
        );
        assert_eq!(scrub(&good, &PIPE), "ok\t167425709\t0\t0\n");
        let id = "5d1e40aa".repeat(8);
        let bad = scrub_doc(&[&id]);
        let terminal = format!("✗ checked 167,425,709 · bad id 1 · bad signature 0\n{id}\n");
        assert_eq!(scrub(&bad, &TERMINAL), terminal);
        assert_eq!(scrub(&bad, &quiet(TERMINAL)), terminal);
        assert_eq!(
            scrub(&bad, &PIPE),
            format!("error:\t167425709\t1\t0\n{id}\n")
        );
        assert_eq!(scrub(&bad, &quiet(PIPE)), scrub(&bad, &PIPE));
    }

    #[test]
    fn thousands_groups_by_three() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(2212), "2,212");
        assert_eq!(thousands(167_425_709), "167,425,709");
    }
}
