//! The text of each document for people (docs/spec/cli.md#rules): a rendering of its JSON document and nothing more.
//! Each printer takes the document and the style, no store and no clock, so the same document gives the same text;
//! every string from a relay or an author passes `inert` (docs/spec/security.md#output).

use std::fmt::Write;

use bigbrotr_core::doc::ProblemDoc;

use crate::cli::Style;

pub(crate) mod census;
pub(crate) mod checked;
pub(crate) mod doctor;
pub(crate) mod form;
pub(crate) mod host;
pub(crate) mod inert;
pub(crate) mod mark;
pub(crate) mod migrate;
mod ops;
pub(crate) mod plan;
mod prune;
pub(crate) mod reference;
pub(crate) mod relay;
pub(crate) mod relay_facts;
pub(crate) mod screen;
pub(crate) mod sql;
pub(crate) mod status;
pub(crate) mod upgrade;

/// The clause of a problem as a sentence.
pub(crate) fn sentence(clause: &str) -> String {
    let mut chars = clause.chars();
    let first = chars.next().map(char::to_uppercase);
    let mut said: String = first.into_iter().flatten().chain(chars).collect();
    if !said.ends_with('.') {
        said.push('.');
    }
    said
}

#[cfg(test)]
pub(crate) mod screens;

pub(crate) use inert::{ascii, inert};
pub(crate) use ops::ops;
pub(crate) use prune::{prune_plan, prune_result};

/// A failed command, for stderr: what, why, the ways forward with what each shows (docs/spec/cli.md#errors). The detail
/// and the fixes can quote bytes of the record (a ClickHouse error copies the values it failed on,
/// docs/spec/cli.md#sql): each line is inert.
pub(crate) fn problem(p: &ProblemDoc, style: &Style) -> String {
    let failed = sql::failed(p).filter(|_| !style.detail);
    let what = match (&failed, &p.engine, &p.address) {
        (Some(line), ..) => line.clone(),
        (None, Some(engine), Some(address)) => {
            let engine = match engine.as_str() {
                "clickhouse" => "ClickHouse",
                _ => "PostgreSQL",
            };
            format!("cannot reach {engine} at {}", inert(address))
        }
        _ => p.title.clone(),
    };
    let mut s = format!("{} {what}\n", style.error());
    match failed {
        // The position says where a syntax error is.
        Some(line) if line.contains("Syntax error: ") => return s,
        Some(_) => {}
        None => {
            for line in p.detail.split('\n').filter(|line| !line.is_empty()) {
                let _ = writeln!(s, "{}", inert(line));
            }
        }
    }
    if let Some(wait) = p.retry_after_s {
        let _ = writeln!(s, "retry in {}", form::span(u64::from(wait) * 1_000));
    }
    // the reason of a refused field says its right form: only a command has more to say
    let has_more = |fix: &&String| p.errors.is_empty() || fix.starts_with("bigbrotr ");
    let ways: Vec<&String> = p.fix.iter().filter(has_more).collect();
    if !ways.is_empty() {
        s.push_str("ways forward:\n");
    }
    for fix in ways {
        let way = format!("    {}", inert(fix));
        let _ = match shows(fix) {
            None => writeln!(s, "{way}"),
            Some(what) if screen::width(&way) < SHOWS => writeln!(s, "{way:SHOWS$}{what}"),
            Some(what) => writeln!(s, "{way}\n{:SHOWS$}{what}", ""),
        };
    }
    s
}

/// The column of what a way forward shows.
const SHOWS: usize = 22;

/// What a command of a way forward shows; `None` for a sentence and for a command that says it.
fn shows(command: &str) -> Option<&'static str> {
    match command {
        "bigbrotr doctor" => Some("engines and users"),
        "bigbrotr status collect" => Some("the memory of ClickHouse against its limit"),
        "bigbrotr status disk" => Some("the free space, and what to do"),
        _ if command.starts_with("docker compose up -d --no-recreate ") => {
            Some("starts it when it does not run")
        }
        "bigbrotr kinds" => Some("the number of each kind"),
        _ if command.starts_with("bigbrotr search ") => Some("finds the pubkey"),
        _ if command.starts_with("docker compose ps ") => Some("running? restarting?"),
        _ if command.starts_with("docker compose logs ") => Some("the last error"),
        _ => None,
    }
}
