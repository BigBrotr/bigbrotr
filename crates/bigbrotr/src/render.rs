//! The text of each document for people (docs/spec/cli.md#rules): a rendering of its JSON document and nothing more.
//! Each printer takes the document and the style, no store and no clock, so the same document gives the same text;
//! every string from a relay or an author passes `inert` (docs/spec/security.md#output).

use std::fmt::Write;

use bigbrotr_core::doc::ProblemDoc;

use crate::cli::Style;

pub(crate) mod backup;
pub(crate) mod census;
mod config;
pub(crate) mod doctor;
pub(crate) mod event;
pub(crate) mod form;
pub(crate) mod inert;
pub(crate) mod mark;
pub(crate) mod migrate;
mod ops;
pub(crate) mod plan;
mod prune;
pub(crate) mod query;
pub(crate) mod reference;
pub(crate) mod relay;
pub(crate) mod screen;
pub(crate) mod sql;
pub(crate) mod status;
pub(crate) mod upgrade;

#[cfg(test)]
pub(crate) mod examples;
#[cfg(test)]
mod golden_texts;
#[cfg(test)]
mod modes;
#[cfg(test)]
pub(crate) mod screens;

pub(crate) use config::config_check;
pub(crate) use inert::{ascii, inert};
pub(crate) use ops::ops;
pub(crate) use prune::{prune_plan, prune_result};

/// A failed command, for stderr: what, why, the ways forward. The detail and the fixes can quote bytes of the record
/// (a ClickHouse error copies the values it failed on, docs/spec/cli.md#sql): each line is inert.
pub(crate) fn problem(p: &ProblemDoc, style: &Style) -> String {
    let failed = sql::failed(p).filter(|_| !style.detail);
    let detail: Vec<String> = p.detail.split('\n').map(inert).collect();
    let mut s = match &failed {
        Some(line) => format!("{} {line}\n", style.error()),
        None => format!("{} {}\n{}\n", style.error(), p.title, detail.join("\n")),
    };
    // The position says where a syntax error is.
    if failed.is_some_and(|line| line.contains("Syntax error: ")) {
        return s;
    }
    for fix in &p.fix {
        let _ = writeln!(s, "  {}", inert(fix));
    }
    s
}
