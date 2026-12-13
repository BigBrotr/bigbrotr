//! The text of each document for people (docs/spec/cli.md#rules): a rendering of its JSON document and nothing more.

use std::fmt::Write;

use bigbrotr_store::MigrateDoc;
use serde_json::Value;

use crate::cli::Style;
use crate::config::{Finding, gb};
use crate::doc::{ConfigCheckDoc, ProblemDoc};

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
        let rows: Vec<(&str, String, &str)> = doc
            .values
            .iter()
            .map(|v| {
                let value = if style.tty {
                    value_text(&v.key, &v.value)
                } else {
                    bare(&v.value)
                };
                (v.key.as_str(), value, v.origin.as_str())
            })
            .collect();
        let width = rows
            .iter()
            .map(|r| r.1.chars().count())
            .max()
            .unwrap_or(0)
            .max(5);
        if style.tty && !rows.is_empty() {
            let _ = writeln!(s, "{:<24} {:<width$}  origin", "key", "value");
        }
        for (key, value, origin) in &rows {
            if style.tty {
                let _ = writeln!(s, "{key:<24} {value:<width$}  {origin}");
            } else {
                let _ = writeln!(s, "{key}\t{value}\t{origin}");
            }
        }
        if let (Some(m), Some(c)) = (&doc.memory, &doc.collect) {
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
                     estimate) · work {} · pool floor {} · room for {} sockets\n          message limit {} B (max_event_size + 1 KiB)",
                    thousands(c.sockets),
                    gb(c.sockets.saturating_mul(c.socket_bytes)),
                    gb(c.message_pool_bytes),
                    gb(c.dedupe_map_bytes),
                    thousands(c.events_per_day),
                    gb(c.working_memory_bytes),
                    gb(c.pool_floor_bytes),
                    thousands(c.socket_room),
                    thousands(c.message_limit_bytes),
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
                    ("collect.message_limit_bytes", c.message_limit_bytes),
                ] {
                    let _ = writeln!(s, "{k}\t{v}\tcomputed");
                }
            }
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
            if doc.errors.iter().any(|f| f.rule != "collect-share") {
                count.push_str(". Checks across keys did not run");
            }
            count.push_str(". Nothing was started.");
        }
        let _ = writeln!(s, "{count}");
    }
    s
}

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

fn value_text(key: &str, value: &Value) -> String {
    match (key, value) {
        ("collect.relays", Value::Array(list)) => {
            let urls: Vec<String> = list.iter().map(bare).collect();
            format!("{}: {}", plural(urls.len(), "relay"), urls.join(", "))
        }
        ("collect.max_event_size", Value::Number(n)) => {
            format!("{} B", thousands(n.as_u64().unwrap_or(0)))
        }
        ("resources.memory", Value::Number(n)) => format!("{} GB", gb(n.as_u64().unwrap_or(0))),
        ("resources.connections", Value::Number(n)) => {
            format!("{} live", thousands(n.as_u64().unwrap_or(0)))
        }
        _ => bare(value),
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

/// A failed command, for stderr: what, why, the ways forward.
pub(crate) fn problem(p: &ProblemDoc, style: &Style) -> String {
    let mut s = format!("{} {}\n{}\n", style.error(), p.title, p.detail);
    for fix in &p.fix {
        let _ = writeln!(s, "  {fix}");
    }
    s
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

/// 2212 as `2,212`.
pub(crate) fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::thousands;

    #[test]
    fn thousands_groups_by_three() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(2212), "2,212");
        assert_eq!(thousands(167_425_709), "167,425,709");
    }
}
