//! `bigbrotr status backup` (docs/spec/cli.md#status, "Parts"): the target, the last backup and its error, the verify
//! cycle and its failures, and the commands to go on.

use super::super::form::{age_between, count, counted, minute};
use super::super::inert::{inert, inert_field, inert_line};
use super::super::screen::Screen;
use super::{LABEL, inert_all, proven};
use crate::cli::Style;
use crate::status::backup::{BackupDoc, NO_TARGET, RunRow, RunState};

pub(crate) fn backup(doc: &BackupDoc, style: &Style) -> String {
    let mut s = Screen::new(style, LABEL);
    let ago = |at: i64| format!("{} ago", age_between(at, doc.as_of_ms));
    let target = match doc.target.as_deref() {
        None => "maintain has not given a first tick yet".to_owned(),
        Some(NO_TARGET) => "none: this installation has no backup".to_owned(),
        Some(kind) => inert_line(kind),
    };
    s.row("target", &[vec![target]]);
    let last = match doc.last_ok_ms {
        None => vec!["none yet".to_owned()],
        Some(at) => {
            let mut facts = vec![ago(at), format!("{} UTC", minute(at))];
            facts.extend(doc.last_ok.as_deref().map(inert_line));
            facts
        }
    };
    s.row("last ok", &[last]);
    let (unproven, total) = doc.cycle.map_or((0, 0), |c| (c.unproven, c.total));
    if let Some(proven) = proven(style, doc.last_proven_ms, unproven, total, doc.as_of_ms) {
        let at = doc.last_proven_ms.map(|at| format!("{} UTC", minute(at)));
        s.row("proven", &[[proven].into_iter().chain(at).collect()]);
    }
    if let Some(r) = &doc.running {
        s.row(
            "running",
            &[vec![
                inert_line(&r.command),
                format!("started {}, no end yet", ago(r.started_ms)),
            ]],
        );
    }
    let mut run = |label: &str, run: Option<&RunRow>| {
        let Some(run) = run else {
            return;
        };
        let at = ago(run.ended_ms.unwrap_or(run.started_ms));
        if run.state == RunState::Failed {
            s.row(label, &[vec![format!("{} failed {at}", style.fail())]]);
            // The whole text: it says what to repair.
            let error = run.error.as_deref().map_or_else(
                || "its process ended before it wrote an error".to_owned(),
                inert,
            );
            let head = if style.tty {
                " ".repeat(LABEL)
            } else {
                "error".to_owned()
            };
            s.text(&head, &error);
        } else {
            s.row(label, &[vec![format!("{} ended {at}", style.ok())]]);
        }
        if let Some(waits) = &run.waits {
            s.text(&format!("{:LABEL$}", "waits"), &inert(waits));
        }
    };
    run("backup", doc.run.as_ref());
    run("verify", doc.verify_run.as_ref());
    if let Some(c) = doc.cycle.filter(|c| c.total > 0) {
        s.row(
            "cycle",
            &[vec![format!(
                "verified {} of {} partitions",
                count(style, c.done),
                count(style, c.total)
            )]],
        );
    }
    if doc.failures > 0 {
        let head = format!(
            "{} {}",
            style.fail(),
            counted(style, doc.failures, "failed proof", "failed proofs")
        );
        let newest = doc
            .last_failure_ms
            .map(|at| format!("the newest {} UTC", minute(at)));
        s.row("failures", &[std::iter::once(head).chain(newest).collect()]);
        for f in &doc.failed {
            let name = if f.partition.is_empty() {
                inert_line(&f.table)
            } else {
                format!("{}/{}", inert_line(&f.table), inert_line(&f.partition))
            };
            let mut facts = vec![name, inert_line(&f.backup)];
            facts.extend(f.detail.as_deref().map(|d| inert_field(style, d)));
            let label = if style.tty { "" } else { "failed" };
            s.row(label, &[facts]);
        }
    }
    s.fix(LABEL, &inert_all(&doc.fix));
    s.end()
}
