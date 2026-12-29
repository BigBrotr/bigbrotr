//! The texts of `backup run`, `backup verify`, `restore`, `reconcile` and `scrub` (docs/spec/cli.md#backup,
//! #short-commands): what is done, or what is not, then the facts. The names of a backup come from its manifest, a file
//! of the target, so they pass `inert`.

use std::collections::BTreeSet;

use bigbrotr_core::shell_word;
use bigbrotr_store::ops::OpsReport;
use bigbrotr_store::ops::backup::verify::{NoRoom, PartitionProof, VerifyDoc, Way};
use bigbrotr_store::ops::backup::{Expired, Report, RunDoc, TableDone};
use bigbrotr_store::ops::reconcile::ReconcileDoc;
use bigbrotr_store::ops::restore::{Damaged, PublicationOff, RestoreDoc};
use bigbrotr_store::ops::scrub::ScrubDoc;
use bigbrotr_store::pg::rows::job::TargetRoom;

use super::doctor::doctor;
use super::form::{Listing, bytes, count, counted, span, thousands};
use super::inert::inert;
use super::prune::prune;
use super::screen::{Screen, WIDTH, words};
use super::{backup, plan};
use crate::cli::Style;

/// The column of the facts.
const AT: usize = 12;
/// The items of a list on a terminal; a pipe and `--json` have them all.
const SHOWN: usize = 3;

/// The document of an operations command.
pub(crate) fn ops(report: &OpsReport, style: &Style) -> String {
    match report {
        OpsReport::Doctor(doc) => doctor(doc, style),
        OpsReport::Scrub(doc) => scrub(doc, style),
        OpsReport::Prune(doc) => prune(doc, style),
        OpsReport::Reconcile(doc) => reconcile(doc, style),
        OpsReport::Backup(Report::Run(doc)) => backup_run(doc, style),
        OpsReport::Backup(Report::Verify(doc)) => backup_verify(doc, style),
        OpsReport::Backup(Report::List(doc)) => backup::list(doc, style, &mut Listing::default()),
        OpsReport::RestorePlan(doc) => plan::restore(doc, style),
        OpsReport::Restore(doc) => restore(doc, style),
    }
}

/// `202705, 202704, 202703 … 17 more`.
fn names<T: AsRef<str>>(items: &[T], style: &Style) -> String {
    let shown = if style.tty { SHOWN } else { items.len() };
    let mut text: Vec<String> = items
        .iter()
        .take(shown)
        .map(|i| inert(i.as_ref()))
        .collect();
    let more = items.len().saturating_sub(shown);
    let last = text.pop().unwrap_or_default();
    text.push(match more {
        0 => last,
        n => format!("{last} … {n} more"),
    });
    text.join(", ")
}

fn number(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// `backup 2027-05-16T0911Z`, with its tag.
fn named(id: &str, tag: Option<&str>) -> String {
    match tag {
        Some(tag) => format!("backup {} ({})", inert(id), inert(tag)),
        None => format!("backup {}", inert(id)),
    }
}

pub(crate) fn backup_run(doc: &RunDoc, style: &Style) -> String {
    let mut s = Screen::new(style, AT);
    s.done(
        doc.ok,
        &format!(
            "{} is complete: {} written in {}",
            named(&doc.id, doc.tag.as_deref()),
            bytes(doc.bytes_written),
            span(doc.elapsed_s.saturating_mul(1000))
        ),
    );
    s.whole("target", &inert(&doc.target));
    for t in &doc.tables {
        s.row(&inert(&t.table), &copied(t, style));
    }
    s.row("room", &[room(&doc.room, style)]);
    let pg = &doc.postgres;
    s.row(
        "postgres",
        &[vec![
            counted(style, pg.tables, "table", "tables"),
            counted(style, pg.rows, "row", "rows"),
            bytes(pg.bytes),
        ]],
    );
    s.row(
        "config",
        &[vec![match doc.config.is_empty() {
            true => "no file found".to_owned(),
            false => format!("{} (no secrets)", names(&doc.config, style)),
        }]],
    );
    s.row(
        "manifest",
        &[vec![
            counted(style, doc.pieces, "piece", "pieces"),
            format!(
                "{} of them from earlier backups",
                count(style, doc.pieces_shared)
            ),
        ]],
    );
    let removed = [
        expired("before the copy", doc.expiry_before, style),
        expired("after it", doc.expiry_after, style),
    ];
    let removed: Vec<Vec<String>> = removed
        .into_iter()
        .filter(|facts| !facts.is_empty())
        .collect();
    s.row(
        "removed",
        &match removed.is_empty() {
            true => vec![vec![
                "nothing: every backup is in the time that is kept".to_owned(),
            ]],
            false => removed,
        },
    );
    if !doc.unreadable.is_empty() {
        let mut lines: Vec<_> = doc
            .unreadable
            .iter()
            .map(|u| vec![inert(&u.id), super::backup::why(u)])
            .collect();
        lines.push(vec![
            "while the target keeps them, no older piece there is removed".to_owned(),
        ]);
        s.row("unread", &lines);
    }
    s.end()
}

/// `1.20 TB used · 3.00 TB free · about 2.10 TB in 30 days`: an object store gives no free bytes, and one backup says
/// nothing of the next days. A mark when the target is full before the 30 days end.
pub(super) fn room(room: &TargetRoom, style: &Style) -> Vec<String> {
    let mut facts = vec![format!("{} used", bytes(room.used_bytes))];
    facts.extend(room.free_bytes.map(|free| format!("{} free", bytes(free))));
    if let Some(later) = room.in_30_days_bytes {
        let is_full = room
            .free_bytes
            .is_some_and(|free| later > room.used_bytes.saturating_add(free));
        let mark = if is_full {
            format!(" {}", style.attention())
        } else {
            String::new()
        };
        facts.push(format!("about {} in 30 days{mark}", bytes(later)));
    }
    facts.extend(room.kept_days.map(|days| format!("each kept {days} days")));
    facts
}

/// What a run copied of one table: whole partitions, and increments on the piece of an earlier backup.
fn copied(t: &TableDone, style: &Style) -> Vec<Vec<String>> {
    let changed = number(t.bases.len() + t.increments.len());
    let mut facts = vec![vec![match changed {
        0 => format!(
            "nothing new in {}",
            counted(style, t.partitions, "partition", "partitions")
        ),
        n => format!(
            "{} of {} copied",
            count(style, n),
            counted(style, t.partitions, "partition", "partitions")
        ),
    }]];
    for (what, partitions) in [("whole", &t.bases), ("what is new in", &t.increments)] {
        if !partitions.is_empty() {
            facts.push(vec![format!("{what} {}", names(partitions, style))]);
        }
    }
    facts
}

fn expired(when: &str, e: Expired, style: &Style) -> Vec<String> {
    let mut facts = Vec::new();
    for (n, one, many) in [
        (e.backups, "old backup", "old backups"),
        (
            e.incomplete,
            "backup that did not end",
            "backups that did not end",
        ),
        (
            e.pieces,
            "piece that no backup names",
            "pieces that no backup names",
        ),
    ] {
        if n > 0 {
            facts.push(counted(style, n, one, many));
        }
    }
    if let Some(first) = facts.first_mut() {
        *first = format!("{when}: {first}");
    }
    facts
}

pub(crate) fn backup_verify(doc: &VerifyDoc, style: &Style) -> String {
    let mut s = Screen::new(style, AT);
    let record = doc.partitions.iter().all(|p| p.ok) && doc.postgres.iter().all(|p| p.ok);
    let name = named(&doc.backup, None);
    s.done(
        doc.ok,
        &match (doc.ok, record) {
            (true, _) => format!("{name}: what this step proved is as it was written"),
            (_, true) if doc.config_missing.is_empty() => {
                format!("{name}: what this step proved is as it was written, but no other machine will know it")
            }
            (_, true) => format!("{name} can be restored, but its config files cannot"),
            _ => format!("{name} cannot be restored as a whole"),
        },
    );
    if !record || !doc.config_missing.is_empty() {
        s.fix(0, &["bigbrotr backup run"]);
        s.answered();
    } else if !doc.ok {
        s.fix(
            0,
            &["let the target take files, then bigbrotr backup verify"],
        );
        s.answered();
    }
    for of_table in doc.partitions.chunk_by(|a, b| a.table == b.table) {
        proofs(&mut s, of_table, style);
    }
    let no_room = |e: &NoRoom| {
        vec![format!(
            "{}/{} needs {} above the history guard",
            inert(&e.table),
            inert(&e.partition),
            bytes(e.bytes)
        )]
    };
    if !doc.no_room.is_empty() {
        let lines: Vec<_> = doc.no_room.iter().map(no_room).collect();
        s.row("no room", &lines);
    }
    let mark = |good| if good { style.ok() } else { style.fail() };
    let (good, bad): (Vec<_>, Vec<_>) = doc.postgres.iter().partition(|p| p.ok);
    let mut lines = Vec::new();
    if !good.is_empty() || bad.is_empty() {
        let rows = good.iter().filter_map(|p| p.loaded).sum();
        lines.push(vec![
            counted(style, number(good.len()), "table", "tables"),
            format!(
                "{} as written {}",
                counted(style, rows, "row", "rows"),
                mark(true)
            ),
        ]);
    }
    lines.extend(bad.iter().map(|p| {
        let loaded = p
            .loaded
            .map_or_else(|| "none".to_owned(), |n| count(style, n));
        vec![
            inert(&p.table),
            format!(
                "{loaded} of {} loaded",
                counted(style, p.rows, "row", "rows")
            ),
            format!(
                "{} {}",
                inert(p.detail.as_deref().unwrap_or_default()),
                mark(false)
            ),
        ]
    }));
    s.row("postgres", &lines);
    if !doc.config_missing.is_empty() {
        let missing = names(&doc.config_missing, style);
        s.row(
            "config",
            &[vec![format!(
                "not at the target: {missing} {}",
                mark(false)
            )]],
        );
    }
    if let Some(why) = &doc.unwritten {
        let why = vec![format!("{} {}", inert(why), mark(false))];
        s.row(
            "proofs",
            &[vec!["not written at the target".to_owned()], why],
        );
    }
    s.row(
        "proven",
        &[vec![format!(
            "{} of {} in cycle {}",
            count(style, doc.cycle_done),
            counted(style, doc.cycle_total, "partition", "partitions"),
            doc.cycle
        )]],
    );
    s.end()
}

/// The proofs of one table: together those that passed, then each one that did not. A pipe has one record for each.
fn proofs(s: &mut Screen<'_>, all: &[PartitionProof], style: &Style) {
    let mark = |good| if good { style.ok() } else { style.fail() };
    let table = all.first().map(|p| inert(&p.table)).unwrap_or_default();
    if !style.tty {
        for p in all {
            let restored = p
                .restored
                .map_or_else(|| "none".to_owned(), |n| n.to_string());
            let mut facts = vec![
                inert(&p.partition),
                mark(p.ok),
                match p.way {
                    Way::Restore => format!("{restored} of {} rows", p.rows),
                    Way::Read => format!("the files of {} rows read", p.rows),
                },
                format!("piece {} and {} on it", inert(&p.piece), p.chain),
                format!("{} bytes", p.bytes),
                format!("{} events checked", p.sampled),
            ];
            facts.extend(p.detail.as_deref().map(inert));
            s.row(&table, &[facts]);
        }
        return;
    }
    let (good, bad): (Vec<_>, Vec<_>) = all.iter().partition(|p| p.ok);
    let (read, good): (Vec<_>, Vec<_>) = good.into_iter().partition(|p| p.way == Way::Read);
    let mut lines = Vec::new();
    if !good.is_empty() {
        let partitions: Vec<&str> = good.iter().map(|p| p.partition.as_str()).collect();
        let sum = |of: fn(&PartitionProof) -> u64| good.iter().map(|p| of(p)).sum::<u64>();
        let rows = counted(style, sum(|p| p.restored.unwrap_or(0)), "row", "rows");
        lines.push(vec![
            names(&partitions, style),
            format!("{rows} as written {}", mark(true)),
        ]);
        let pieces = good.iter().map(|p| p.chain + 1).sum();
        let mut from = vec![
            format!(
                "restored from {}",
                counted(style, pieces, "piece", "pieces")
            ),
            bytes(sum(|p| p.bytes)),
        ];
        if sum(|p| p.sampled) > 0 {
            from.push(format!(
                "id and signature of {} checked",
                counted(style, sum(|p| p.sampled), "event", "events")
            ));
        }
        lines.push(from);
    }
    if !read.is_empty() {
        let partitions: Vec<&str> = read.iter().map(|p| p.partition.as_str()).collect();
        lines.push(vec![
            names(&partitions, style),
            format!("every file as written {}", mark(true)),
        ]);
        lines.push(vec![
            "read, not restored: a restore passed before".to_owned(),
        ]);
    }
    for p in bad {
        let rows = match p.restored {
            None if p.way == Way::Read => "a file is not as written".to_owned(),
            None => format!("not restored: {} rows were written", thousands(p.rows)),
            Some(n) => format!("{} of {} rows", thousands(n), thousands(p.rows)),
        };
        lines.push(vec![inert(&p.partition), format!("{rows} {}", mark(false))]);
        lines.extend(p.detail.iter().flat_map(|d| wrong(&inert(d), AT)));
    }
    s.row(&table, &lines);
}

/// What is wrong with a part, as lines from the column `at` on. The path of a file is wider than a line: it goes on in
/// the next one, where a row would cut it before the name of the file.
pub(super) fn wrong(detail: &str, at: usize) -> Vec<Vec<String>> {
    let lines = words(detail, WIDTH - at);
    lines.into_iter().map(|line| vec![line]).collect()
}

pub(crate) fn restore(doc: &RestoreDoc, style: &Style) -> String {
    let mut s = Screen::new(style, AT);
    let name = named(&doc.id, doc.tag.as_deref());
    s.done(
        doc.ok,
        &format!(
            "{name} is restored{}{}; next:",
            damage(&doc.damaged, style),
            match (doc.scrub.ok, doc.damaged.is_empty()) {
                (true, _) => "",
                (false, true) => ", and some of its events are bad",
                (false, false) => ", and some of the other events are bad",
            }
        ),
    );
    let mut next = Vec::new();
    // The restore of a folder of `init --restore` has put it there, and ran config env.
    let placed = doc.config.as_deref() == Some("bigbrotr.toml");
    if let Some(path) = doc.config.as_ref().filter(|_| !placed) {
        next.push(inert(&format!("mv {} bigbrotr.toml", shell_word(path))));
    }
    next.push(match placed {
        true => "docker compose up -d".to_owned(),
        false => "bigbrotr config env && docker compose up -d".to_owned(),
    });
    next.push("bigbrotr doctor".to_owned());
    for command in &next {
        match style.tty {
            true => s.text("    ", command),
            false => s.line(&format!("next\t{command}")),
        }
    }
    s.answered();
    if !doc.damaged.is_empty() {
        s.row("damaged", &damaged(&doc.damaged, style));
    }
    s.row(
        "config",
        &[vec![match &doc.config {
            Some(_) if placed => {
                "bigbrotr.toml is the file of the backup: read its memory and its folders"
                    .to_owned()
            }
            Some(path) => format!(
                "{} is the file of the backup: compare it first",
                inert(path)
            ),
            None => "the backup has no bigbrotr.toml: write one before config env".to_owned(),
        }]],
    );
    if !doc.publication_off.is_empty() {
        let all = |of: fn(&PublicationOff) -> &str| {
            let all: Vec<String> = doc.publication_off.iter().map(|p| inert(of(p))).collect();
            all.join(", ")
        };
        s.row(
            "publish",
            &[
                vec![format!("off after a restore: {}", all(|p| &p.name))],
                vec![format!(
                    "to publish again: enabled = true in {}",
                    all(|p| &p.table)
                )],
            ],
        );
    }
    s.row(
        "backups",
        &[
            vec!["off after a restore: the target is the one of the old installation".to_owned()],
            vec!["its machine is gone: bigbrotr backup run --take-over".to_owned()],
            vec!["it still runs: another BIGBROTR_BACKUP_URL in .env for this one".to_owned()],
        ],
    );
    s.row(
        "schema",
        &[vec![
            format!("clickhouse {:04}", doc.schema_clickhouse),
            format!("postgres {:04}", doc.schema_postgres),
            "the first start brings both to this release".to_owned(),
        ]],
    );
    s.row(
        "postgres",
        &[vec![
            counted(style, doc.postgres_tables, "table", "tables"),
            counted(style, doc.postgres_rows, "row", "rows"),
        ]],
    );
    for t in &doc.tables {
        s.row(
            &inert(&t.table),
            &[vec![
                counted(style, t.partitions, "partition", "partitions"),
                counted(style, t.rows, "row", "rows"),
            ]],
        );
    }
    repaired(&mut s, &doc.reconcile, style);
    let sample = &doc.scrub;
    let mark = if sample.ok { style.ok() } else { style.fail() };
    let mut checked = vec![vec![match sample.checked {
        0 => format!("no event to check {mark}"),
        n => format!(
            "{} checked: {} {mark}",
            counted(style, n, "event", "events"),
            bad(sample, style)
        ),
    }]];
    checked.extend(sample.bad_ids.iter().map(|id| vec![inert(id)]));
    s.row("sample", &checked);
    let orphans = match doc.orphans_removed {
        0 => vec!["none: each event has a sighting in the backup".to_owned()],
        n => vec![
            format!(
                "{} with no sighting in the backup removed",
                counted(style, n, "event", "events")
            ),
            "they came while it was written; collect fetches them again".to_owned(),
        ],
    };
    let orphans: Vec<_> = orphans.into_iter().map(|line| vec![line]).collect();
    s.row("orphans", &orphans);
    let mut index = vec![
        vec!["no backup holds them: maintain builds each one again, id_index".to_owned()],
        vec!["first and by_arrival last; until then a search that misses says".to_owned()],
        vec!["\"index incomplete\", never \"not found\"".to_owned()],
        vec!["to build one now: bigbrotr rebuild <index>".to_owned()],
    ];
    if doc.days_marked > 0 {
        index.push(vec![format!(
            "{} marked for them",
            counted(style, doc.days_marked, "insert day", "insert days")
        )]);
    }
    if !doc.statistics_queued.is_empty() {
        index.push(vec![format!(
            "statistics after them: {}",
            names(&doc.statistics_queued, style)
        )]);
    }
    if !doc.statistics_unknown.is_empty() {
        index.push(vec![format!(
            "this release has no table {}: not built",
            names(&doc.statistics_unknown, style)
        )]);
    }
    s.row("indexes", &index);
    let mut later = vec![
        "what a prune removed or lowered after this backup is back,",
        "that of bigbrotr prune --marked too: run each of them again",
    ];
    if doc.damaged.iter().any(|d| d.instead.is_some()) {
        later.push("for a month of an older backup: each prune after that one too");
    }
    let later: Vec<_> = later
        .into_iter()
        .map(|line| vec![line.to_owned()])
        .collect();
    s.row("pruned", &later);
    s.end()
}

/// `, with 1 damaged month`; nothing with none. A run of the ranking is no month.
fn damage(all: &[Damaged], style: &Style) -> String {
    let names: BTreeSet<&str> = all.iter().map(|d| d.name.as_str()).collect();
    let (one, many) = match names.iter().any(|name| name.starts_with("run ")) {
        true => ("damaged part", "damaged parts"),
        false => ("damaged month", "damaged months"),
    };
    match names.len() {
        0 => String::new(),
        n => format!(", with {}", counted(style, number(n), one, many)),
    }
}

/// Each damaged part of a restored backup, what stands in its place, and what the record says of it now.
fn damaged(all: &[Damaged], style: &Style) -> Vec<Vec<String>> {
    let mut lines = Vec::new();
    for d in all {
        lines.push(vec![
            format!("{} {}", inert(&d.table), inert(&d.name)),
            match &d.instead {
                Some(id) => format!("as in the backup {}", inert(id)),
                None => "empty: no older backup has it whole".to_owned(),
            },
        ]);
        let detail = inert(&d.detail);
        if style.tty {
            lines.extend(wrong(&detail, AT));
        } else {
            lines.push(vec![format!("detail: {detail}")]);
        }
    }
    if all
        .iter()
        .any(|d| matches!(d.table.as_str(), "events" | "sightings"))
    {
        lines.push(vec![
            "an answer on such a month is \"unknown\", never \"not seen\"".to_owned(),
        ]);
        lines.push(vec![
            "until collect has asked the relays for it again".to_owned(),
        ]);
    }
    lines
}

/// `reconcile`: what it repaired from the record.
pub(crate) fn reconcile(doc: &ReconcileDoc, style: &Style) -> String {
    let mut s = Screen::new(style, AT);
    let r = &doc.relays;
    let nothing = doc.cursors.moved_back == 0
        && r.to_clickhouse == 0
        && r.to_postgres == 0
        && r.conflicts.is_empty()
        && doc.sequences.is_empty();
    s.done(
        doc.ok,
        match (nothing, r.conflicts.is_empty()) {
            (true, _) => "Nothing to repair: PostgreSQL and the record agree",
            (_, true) => "PostgreSQL is repaired from the record; nothing was deleted",
            (_, false) => {
                "PostgreSQL is repaired but for the relays that were not copied; nothing was deleted"
            }
        },
    );
    repaired(&mut s, doc, style);
    s.end()
}

fn repaired(s: &mut Screen<'_>, doc: &ReconcileDoc, style: &Style) {
    let c = &doc.cursors;
    s.row(
        "cursors",
        &[vec![format!(
            "{} of {} moved back to the last live moment that is stored",
            count(style, c.moved_back),
            count(style, c.checked)
        )]],
    );
    let r = &doc.relays;
    let mut relays = Vec::new();
    if r.to_clickhouse > 0 || r.to_postgres > 0 || !style.tty {
        relays.push(vec![
            format!("{} copied to clickhouse", count(style, r.to_clickhouse)),
            format!("{} copied to postgres", count(style, r.to_postgres)),
        ]);
    }
    if !r.conflicts.is_empty() {
        let ids: Vec<String> = r.conflicts.iter().map(u32::to_string).collect();
        relays.push(vec![
            format!("not copied: relay {}", names(&ids, style)),
            "postgres has another number for the URL or the host".to_owned(),
        ]);
    }
    if relays.is_empty() {
        relays.push(vec![
            "each one is in both engines, with one number".to_owned(),
        ]);
    }
    s.row("relays", &relays);
    let moved: Vec<Vec<String>> = doc
        .sequences
        .iter()
        .map(|m| {
            vec![format!(
                "the next {} is {}, not {}",
                inert(&m.name),
                m.to,
                m.from
            )]
        })
        .collect();
    s.row(
        "numbers",
        &match moved.is_empty() {
            true => vec![vec!["each next number is above the record".to_owned()]],
            false => moved,
        },
    );
}

/// `every id and signature is right`, `1 wrong id, 2 wrong signatures`.
fn bad(doc: &ScrubDoc, style: &Style) -> String {
    if doc.bad == 0 {
        return "every id and signature is right".to_owned();
    }
    format!(
        "{}, {}",
        counted(style, doc.bad_id, "wrong id", "wrong ids"),
        counted(style, doc.bad_sig, "wrong signature", "wrong signatures")
    )
}

/// `scrub`: the result, then the first 100 bad ids, one per line (docs/spec/cli.md#short-commands). The text is the
/// result, so `-q` prints the same.
pub(crate) fn scrub(doc: &ScrubDoc, style: &Style) -> String {
    let mut s = Screen::new(style, AT);
    if style.tty {
        s.done(
            doc.ok,
            &format!(
                "{} checked: {}",
                counted(style, doc.checked, "event", "events"),
                bad(doc, style)
            ),
        );
    } else {
        let mark = if doc.ok { style.ok() } else { style.fail() };
        s.line(&format!(
            "{mark}\t{}\t{}\t{}",
            doc.checked, doc.bad_id, doc.bad_sig
        ));
    }
    for id in &doc.bad_ids {
        match style.tty && !style.quiet {
            true => s.text("  ", &inert(id)),
            false => s.line(&inert(id)),
        }
    }
    s.answered();
    s.end()
}

#[cfg(test)]
pub(crate) mod tests;
