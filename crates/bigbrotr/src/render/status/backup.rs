//! `bigbrotr status backup` (docs/spec/cli.md#status, "Parts"): whether there is a good backup and the commands to go on,
//! then the target, the last backup and its error, the verify cycle and its failures.

use super::super::form::{age_between, count, counted, minute};
use super::super::inert::{inert, inert_line};
use super::super::ops::{room, wrong};
use super::super::screen::Screen;
use super::{LABEL, Next, inert_all, proven};
use bigbrotr_store::pg::rows::job::BACKUP_RUN;

use crate::cli::Style;
use crate::status::backup::{BackupDoc, NO_TARGET, RunRow, RunState, late};

pub(crate) fn backup(doc: &BackupDoc, style: &Style) -> String {
    let mut s = Screen::new(style, LABEL);
    let next = if doc.fix.is_empty() && doc.running.is_none() {
        Next::Nothing
    } else {
        Next::Run(inert_all(&doc.fix))
    };
    let own = "bigbrotr status backup";
    super::answer(&mut s, Some(&doc.verdict), own, &answer(doc, style), next);
    let ago = |at: i64| format!("{} ago", age_between(at, doc.as_of_ms));
    let target = match doc.target.as_deref() {
        None => "maintain has not given a first tick yet".to_owned(),
        Some(NO_TARGET) => "none: this installation has no backup".to_owned(),
        Some(kind) => inert_line(kind),
    };
    s.row("target", &[vec![target]]);
    if let Some(of) = &doc.room {
        s.row("room", &[room(of, style)]);
    }
    let last = match doc.last_ok_ms {
        None => vec!["none yet".to_owned()],
        Some(at) => {
            let mut facts = vec![ago(at), format!("{} UTC", minute(at))];
            facts.extend(doc.last_ok.as_deref().map(inert_line));
            facts
        }
    };
    s.some_row("last ok", &[last]);
    let (unproven, total) = doc.cycle.map_or((0, 0), |c| (c.unproven, c.total));
    if let Some(proven) = proven(style, doc.last_proven_ms, unproven, total, doc.as_of_ms) {
        let at = doc.last_proven_ms.map(|at| format!("{} UTC", minute(at)));
        s.row("proven", &[[proven].into_iter().chain(at).collect()]);
    }
    if let Some(r) = &doc.refused {
        let facts = vec![inert_line(&r.command), ago(r.at_ms)];
        s.row("refused", &[facts, vec![inert(&r.error)]]);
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
            let mut lines = vec![vec![name, inert_line(&f.backup)]];
            match f.detail.as_deref() {
                Some(d) if style.tty => lines.extend(wrong(&inert_line(d), LABEL)),
                d => lines.extend(d.map(|d| vec![inert(d)])),
            }
            let label = if style.tty { "" } else { "failed" };
            s.row(label, &lines);
        }
    }
    s.end()
}

/// Whether there is a good backup, and what went wrong with the last one.
fn answer(doc: &BackupDoc, style: &Style) -> String {
    let old = |at: i64| age_between(at, doc.as_of_ms);
    let failed = |run: &Option<RunRow>| run.as_ref().is_some_and(|r| r.state == RunState::Failed);
    let good = doc.last_ok_ms.map_or_else(
        || "There is no good backup yet.".to_owned(),
        |at| format!("The newest good one is {} old.", old(at)),
    );
    let text = if doc.target.as_deref() == Some(NO_TARGET) {
        "There is no backup: if the disk is lost, everything is lost.".to_owned()
    } else if doc.failures > 0 {
        let parts = counted(style, doc.failures, "part", "parts");
        format!("The backup is damaged: {parts} did not pass the check.")
    } else if let Some(refused) = &doc.refused {
        match refused.command == BACKUP_RUN {
            true => format!("The last backup did not start: it was refused. {good}"),
            false => format!("The last check of the backup did not start: it was refused. {good}"),
        }
    } else if failed(&doc.run) {
        format!("The last backup failed. {good}")
    } else if failed(&doc.verify_run) {
        format!("The last check of the backup failed. {good}")
    } else if let Some(at) = doc.last_ok_ms {
        let waits = doc.verify_run.as_ref().is_some_and(|r| r.waits.is_some());
        match (doc.late_proof_ms, late(at, doc.as_of_ms)) {
            (_, true) => format!("The backup is late. {good}"),
            (Some(proof), _) => format!(
                "The check of the backup is late: a part of it did not pass one for {}. {good}",
                old(proof)
            ),
            _ => known(doc, &old(at), waits, style),
        }
    } else if doc.target.is_none() {
        "Maintain has not started yet: no backup was made.".to_owned()
    } else {
        good
    };
    match &doc.running {
        _ if !doc.fix.is_empty() => text,
        // Its row stays after its process died, so only its start is known.
        Some(r) => format!(
            "{text} A run that started {} ago has not ended yet.",
            old(r.started_ms)
        ),
        None => text,
    }
}

/// What is known of the newest backup, `old` old: that it works is said only of one whose every part passed a check.
fn known(doc: &BackupDoc, old: &str, waits: bool, style: &Style) -> String {
    let newest = format!("The newest backup is {old} old");
    let text = match doc.cycle {
        Some(c) if c.total > 0 && c.unproven == 0 => {
            return match waits {
                true => format!("The backup works, but a check of it waits. {newest}."),
                false => format!("The backup works: the newest is {old} old."),
            };
        }
        Some(c) if c.unproven < c.total => format!(
            "{newest} and proven in part: {} of {} partitions.",
            count(style, c.total - c.unproven),
            count(style, c.total)
        ),
        _ => format!("{newest} and not proven yet."),
    };
    match waits {
        true => format!("{text} A check of it waits."),
        false => format!("{text} Each day proves a part of it."),
    }
}
