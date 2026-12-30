//! `bigbrotr prune` (docs/spec/cli.md#prune): the plan, which a person reads before the question, then what the command
//! did.

use bigbrotr_store::ops::prune::{ImportDoc, KindDoc, MarkedDoc, PruneDoc, named_kinds};
use bigbrotr_store::ops::{LOCATORS, OpsReport};

use super::form::{count, counted, disk_size, few, minute, span};
use super::inert::inert;
use super::ops::ops;
use super::screen::Screen;
use crate::cli::Style;
use crate::date::Date;
use crate::rebuild::month_runs;

/// Where a removed author still stands (docs/spec/data.md#stays-removed).
const NAMED_BY_OTHERS: [&str; 2] = [
    "after this prune an answer names the author only where others do:",
    "in a follow list, a reaction, a zap;",
];
/// The same once it is done.
const LEFT_OUT: &str = "an answer names the author now only where others do";

/// The column of the facts.
const AT: usize = 9;

/// The plan, then the result.
pub(crate) fn prune(doc: &PruneDoc, style: &Style) -> String {
    if found(doc) {
        plan(doc, style) + &result(doc, style)
    } else {
        result(doc, style)
    }
}

/// The plan of a prune, before its question.
pub(crate) fn prune_plan(report: &OpsReport, style: &Style) -> String {
    match report {
        OpsReport::Prune(doc) => plan(doc, style),
        _ => ops(report, style),
    }
}

/// The end of a prune whose plan was read at the question.
pub(crate) fn prune_result(report: &OpsReport, style: &Style) -> String {
    match report {
        OpsReport::Prune(doc) => result(doc, style),
        _ => ops(report, style),
    }
}

/// With nothing to remove, that.
fn plan(doc: &PruneDoc, style: &Style) -> String {
    let mut s = Screen::new(style, AT);
    if !found(doc) {
        s.done(true, &nothing(doc));
        return s.end();
    }
    match doc.what.as_str() {
        "months" | "provenance" => drop_plan(&mut s, doc, style),
        "import" => import_plan(&mut s, doc, style),
        "author" if keeps_out(doc) => keep_out_plan(&mut s, doc),
        _ => match &doc.marked {
            Some(marked) => marked_plan(&mut s, doc, marked, style),
            None => rewrite_plan(&mut s, doc, style),
        },
    }
    if !keeps_out(doc) {
        s.row("backup", &held(doc, style));
    }
    // The forms that remove events (docs/spec/collect.md#prune-pause).
    if doc.what != "provenance" && doc.to.is_none() {
        let waits = [
            "stands still until the prune ends: no relay is read;",
            "then it asks the relays for the gap",
        ];
        s.row("collect", &waits.map(|line| vec![line.to_owned()]));
    }
    s.end()
}

/// Until when a backup gives back what goes, and whether that backup is proven.
fn held(doc: &PruneDoc, style: &Style) -> Vec<Vec<String>> {
    let Some(held) = &doc.held else {
        return vec![vec!["there is none: what goes is gone for good".to_owned()]];
    };
    let day = Date::from_days(held.until_ms.div_euclid(86_400_000));
    let of = counted(style, held.partitions, "partition", "partitions");
    vec![
        vec![format!(
            "{} holds it until {day}, but nothing that came after it",
            inert(&held.id)
        )],
        vec![match held.unproven {
            _ if held.damaged > 0 => format!(
                "that backup is damaged: {} did not pass the check {}",
                counted(style, held.damaged, "part", "parts"),
                style.attention()
            ),
            0 if held.partitions > 0 => format!("that backup is proven {}", style.ok()),
            n if n < held.partitions => format!(
                "that backup is proven in part: {} of {of} {}",
                count(style, held.partitions - n),
                style.attention()
            ),
            _ => format!("that backup is not proven yet {}", style.attention()),
        }],
    ]
}

/// What the command did, or that a dry run did nothing: all that is left to print once a person has read the plan.
fn result(doc: &PruneDoc, style: &Style) -> String {
    let mut s = Screen::new(style, AT);
    for id in &doc.finished {
        s.done(
            true,
            &format!("finished prune {id}, which had stopped in the middle"),
        );
    }
    if !found(doc) {
        s.done(true, &nothing(doc));
        return s.end();
    }
    let Some(free) = doc.free_bytes else {
        s.line("dry run: nothing was changed");
        return s.end();
    };
    match doc.what.as_str() {
        "months" | "provenance" => dropped(&mut s, doc, free, style),
        "import" => undone(&mut s, doc, style),
        "author" if keeps_out(doc) => {
            let first = "what the author dated up to this removal stays away";
            let out = moved(doc).unwrap_or_else(|| first.to_owned());
            s.done(true, &format!("no event was stored; {out}"));
            s.done(true, LEFT_OUT);
        }
        _ => rewritten(&mut s, doc, style),
    }
    s.end()
}

/// Whether the plan found a row to remove or to rewrite, or an author to keep out.
fn found(doc: &PruneDoc) -> bool {
    let run = doc.import.as_ref().is_some_and(|i| i.source.is_some());
    run || !doc.months.is_empty() || !doc.samples_months.is_empty() || keeps_out(doc)
}

/// Whether the removal is that of an author with no stored event, for what comes later.
fn keeps_out(doc: &PruneDoc) -> bool {
    doc.author.is_some() && doc.months.is_empty()
}

/// Of an author who was removed before: up to when that held, and that the end is now this removal.
fn moved(doc: &PruneDoc) -> Option<String> {
    let ms = doc.removed_at_ms?;
    Some(format!(
        "the author was out up to {} UTC, now up to this removal",
        minute(ms)
    ))
}

fn nothing(doc: &PruneDoc) -> String {
    let before = inert(doc.before.as_deref().unwrap_or_default());
    let kinds = || {
        let kinds: Vec<u16> = doc.kinds.iter().map(|k| k.kind).collect();
        named_kinds(&kinds)
    };
    if let Some(import) = &doc.import {
        return format!("nothing to remove: no import {}", import.import_id);
    }
    if let Some(marked) = &doc.marked {
        let to = inert(doc.to.as_deref().unwrap_or_default());
        return match &marked.until {
            Some(day) => format!(
                "nothing to lower: each event marked up to {} is at {to} or below it, for good",
                inert(day)
            ),
            None => "nothing to lower: no day is closed yet, so no mark is known".to_owned(),
        };
    }
    match (doc.what.as_str(), &doc.to, &doc.author, &doc.event) {
        ("months", ..) => format!("nothing to drop before {before}"),
        ("provenance", ..) => format!("no sightings and no transitions to drop before {before}"),
        ("id", _, _, Some(id)) => format!("nothing to remove: no stored event {}", inert(id)),
        (_, Some(to), ..) => format!(
            "nothing to rewrite: no row of {} above {}",
            kinds(),
            inert(to)
        ),
        _ => format!("nothing to remove: no stored event of {}", kinds()),
    }
}

/// `--before` and `--provenance`: whole months go, and their space comes back at once.
fn drop_plan(s: &mut Screen<'_>, doc: &PruneDoc, style: &Style) {
    let tables = match doc.what.as_str() {
        "provenance" => "their sightings and transitions; the events stay",
        _ => "their events, sightings, transitions, samples and indexes",
    };
    if doc.months.is_empty() {
        // Samples have the month in which they were asked, so they can be all that is left before the month.
        let before = inert(doc.before.as_deref().unwrap_or_default());
        s.row(
            "plan",
            &[
                vec![format!(
                    "drop the samples asked in {}",
                    month_runs(&doc.samples_months)
                )],
                vec![format!("no other row before {before} is left to drop")],
            ],
        );
    } else {
        s.row(
            "plan",
            &[
                vec![format!("drop {}", months(doc, style))],
                vec![tables.to_owned()],
            ],
        );
    }
    // What stays of a month is counted, and its bytes are not.
    let about = match doc.what == "months" && !doc.months.is_empty() {
        true => "about ",
        false => "",
    };
    s.row(
        "frees",
        &[vec![format!("{about}{} at once", disk_size(doc.bytes))]],
    );
    if !doc.months.is_empty() {
        let mut keeps = Vec::new();
        if doc.what == "months" {
            keeps.extend([
                vec!["the newest profile, contact list and relay list of each author,".to_owned()],
                vec!["and the requests to delete or to vanish that name one;".to_owned()],
            ]);
        }
        keeps.extend([
            vec![
                "the statistics, which count what was observed; to remove it there too:".to_owned(),
            ],
            vec!["bigbrotr rebuild <table> --drop-removed".to_owned()],
        ]);
        s.row("keeps", &keeps);
    }
    if !doc.not_counted_by.is_empty() {
        let n = number(doc.not_counted_by.len());
        let tables = counted(style, n, "statistics table is", "statistics tables are");
        s.row(
            "wait",
            &[
                vec![format!(
                    "{tables} behind or not built {}",
                    style.attention()
                )],
                vec![inert(&few(
                    doc.not_counted_by.iter().map(String::as_str),
                    3,
                ))],
                vec![
                    "what they lack goes now, uncounted: let maintain finish them first".to_owned(),
                ],
            ],
        );
    }
    // History asks for none of these months again.
    if let Some(since) = &doc.since {
        let since = inert(since);
        s.row(
            "check",
            &[vec![format!(
                "bigbrotr.toml: since = \"{since}\" {}",
                style.ok()
            )]],
        );
    }
}

/// `49 months, 2020-11 → 2024-12`.
fn months(doc: &PruneDoc, style: &Style) -> String {
    let n = number(doc.months.len());
    format!(
        "{}, {}",
        counted(style, n, "month", "months"),
        month_runs(&doc.months)
    )
}

fn dropped(s: &mut Screen<'_>, doc: &PruneDoc, free: u64, style: &Style) {
    let rows = counted(style, doc.rows, "row", "rows");
    let what = if doc.months.is_empty() {
        "the samples".to_owned()
    } else if doc.what == "provenance" {
        format!("the sightings and transitions of {}", months(doc, style))
    } else {
        months(doc, style)
    };
    s.done(
        true,
        &format!("dropped {what}: {rows}, {} are free now", disk_size(free)),
    );
    if !doc.months.is_empty() {
        s.row(
            "after",
            &[vec![
                "a read of these months says unknown, removed; never absent".to_owned(),
            ]],
        );
    }
}

fn import_plan(s: &mut Screen<'_>, doc: &PruneDoc, style: &Style) {
    let Some(import) = &doc.import else { return };
    let ImportDoc {
        import_id: run,
        sightings,
        events_kept: kept,
        start_over,
        ..
    } = import;
    let events = doc.events.unwrap_or_default();
    let mut lines = vec![
        vec![match (&import.source, &import.day) {
            (Some(source), Some(day)) => {
                format!("import {run}, from {} on {}", inert(source), inert(day))
            }
            _ => format!("import {run}, and no row says what it read"),
        }],
        vec![format!(
            "{} go: each one with src = {run}",
            counted(style, *sightings, "sighting", "sightings")
        )],
        vec![format!(
            "{} go: no other source has a sighting of them",
            counted(style, events, "event", "events")
        )],
    ];
    if *kept > 0 {
        lines.push(vec![format!(
            "{} stay: collect can have received them with no trace,",
            counted(style, *kept, "event", "events")
        )]);
        lines.push(vec![
            "as provenance was off or pruned since they came".to_owned(),
        ]);
    }
    lines.push(vec![
        "the relays that it added to the registry stay".to_owned(),
    ]);
    for other in start_over {
        lines.push(vec![format!(
            "import {other} did not end: it reads its source again when it goes on"
        )]);
    }
    s.row("plan", &lines);
    if !doc.months.is_empty() {
        s.row("frees", &compacted(doc, style));
    }
    s.row(
        "rebuild",
        &[
            vec![format!("every statistics table, without import {run}:")],
            vec!["an import is not an observation".to_owned()],
        ],
    );
}

fn undone(s: &mut Screen<'_>, doc: &PruneDoc, style: &Style) {
    let Some(import) = &doc.import else { return };
    s.done(
        true,
        &format!(
            "removed import {}: {}, {}",
            import.import_id,
            counted(style, import.sightings, "sighting", "sightings"),
            counted(style, doc.events.unwrap_or_default(), "event", "events")
        ),
    );
    let locators = LOCATORS.map(|l| format!("rebuild:{}", l.as_str()));
    let statistics = doc.rebuilds.iter().filter(|job| !locators.contains(job));
    let tables = number(statistics.count());
    s.row(
        "later",
        &[
            vec![format!(
                "maintain compacts {}",
                partitions(doc.months.len(), style)
            )],
            vec![format!(
                "and rebuilds {}",
                counted(style, tables, "statistics table", "statistics tables")
            )],
            vec!["progress: bigbrotr status".to_owned()],
        ],
    );
}

/// `--kinds`, `--kinds --to`, `--author`, `--id`: the forms that rewrite partitions. One line per kind, then what
/// goes of each row, when the space returns, and one check per kind.
fn rewrite_plan(s: &mut Screen<'_>, doc: &PruneDoc, style: &Style) {
    let mut lines: Vec<Vec<String>> = Vec::new();
    match (&doc.author, &doc.event) {
        (Some(npub), _) => lines.push(vec![format!("author {}", inert(npub))]),
        (_, Some(id)) => lines.push(vec![format!("event {}", inert(id))]),
        _ => lines.extend(kind_groups(doc).map(|g| kind_line(doc, g, style))),
    }
    if doc.kinds.is_empty() {
        lines.push(vec![
            counted(style, doc.events.unwrap_or_default(), "event", "events"),
            format!(
                "{} in {}",
                counted(style, doc.rows, "row", "rows"),
                partitions(doc.months.len(), style)
            ),
        ]);
    }
    let what: &[&str] = match doc.to.as_deref() {
        Some("meta") => &[
            "content, signature and the tags but d and expiration go;",
            "id, author, kind and time stay",
        ],
        Some(_) => &["content goes; id, author, time, tags and signature stay"],
        None if doc.event.is_some() => {
            &["the event goes, with its sightings, transitions and spot checks"]
        }
        None if doc.author.is_some() => {
            &["the events go, with their sightings, transitions and spot checks;"]
        }
        None => &["the events go, with their sightings, transitions and spot checks"],
    };
    lines.extend(what.iter().map(|&line| vec![line.to_owned()]));
    if doc.author.is_some() {
        lines.extend(NAMED_BY_OTHERS.map(|line| vec![line.to_owned()]));
    }
    if doc.kinds.is_empty() {
        let away: &[&str] = match doc.event {
            Some(_) => &["no copy of a relay or of an import brings it back"],
            None => &[
                "no copy of a relay or of an import brings one back;",
                "what the author dates later is collected as before",
            ],
        };
        lines.extend(moved(doc).map(|out| vec![out + ";"]));
        lines.extend(away.iter().map(|&line| vec![line.to_owned()]));
    }
    s.row("plan", &lines);
    let mut frees = compacted(doc, style);
    if doc.author.is_none() {
        frees.push(vec![
            "statistics keep these rows until bigbrotr rebuild <table>".to_owned(),
        ]);
    }
    s.row("frees", &frees);
    for group in kind_groups(doc) {
        let kinds: Vec<u16> = group.iter().map(|k| k.kind).collect();
        let stores = group.first().map(|k| inert(&k.stores)).unwrap_or_default();
        s.row(
            "check",
            &[vec![format!(
                "bigbrotr.toml stores {} as {stores} {}",
                named_kinds(&kinds),
                style.ok()
            )]],
        );
    }
}

/// `--author` of a key with no stored event (docs/spec/data.md#stays-removed).
fn keep_out_plan(s: &mut Screen<'_>, doc: &PruneDoc) {
    let npub = inert(doc.author.as_deref().unwrap_or_default());
    let mut lines = vec![
        format!("author {npub}"),
        "no event of the author is stored;".to_owned(),
    ];
    lines.extend(moved(doc).map(|out| out + ";"));
    let away = [
        "what the author dated up to now stays away for good:",
        "no relay and no import brings it in;",
        "what the author dates later is collected as before",
    ];
    lines.extend(NAMED_BY_OTHERS.into_iter().chain(away).map(str::to_owned));
    let lines: Vec<Vec<String>> = lines.into_iter().map(|line| vec![line]).collect();
    s.row("plan", &lines);
}

/// What maintain writes in a second when it compacts a partition, measured on the full-density month
/// (docs/spec/data.md#compaction).
const COMPACTS_BYTES_PER_S: u64 = 99_000_000;

/// `--marked --to`: what goes and stays of each event, by which mark, when the rest is gone, and what the command does
/// not do.
fn marked_plan(s: &mut Screen<'_>, doc: &PruneDoc, marked: &MarkedDoc, style: &Style) {
    let to = doc.to.as_deref().unwrap_or_default();
    let what: &[&str] = match to {
        "meta" => &[
            "content, signature and the tags but d and expiration go;",
            "id, author, kind, time, marks and sightings stay",
        ],
        _ => &[
            "content goes; id, author, time, tags, signature, marks and",
            "sightings stay",
        ],
    };
    let mut lines = vec![
        vec![format!(
            "events marked up to {} → {}, for good",
            inert(marked.until.as_deref().unwrap_or_default()),
            inert(to)
        )],
        vec![format!(
            "{} in {}",
            counted(style, doc.rows, "event", "events"),
            partitions(doc.months.len(), style)
        )],
        vec![
            format!("deleted {}", count(style, marked.deleted)),
            format!("expired {}", count(style, marked.expired)),
            format!("vanished {}", count(style, marked.vanished)),
        ],
    ];
    lines.extend(what.iter().map(|&line| vec![line.to_owned()]));
    lines.push(vec![
        "requests (kinds 5 and 62) and the events that this".to_owned(),
    ]);
    lines.push(vec!["installation signed stay as they are".to_owned()]);
    s.row("plan", &lines);
    let bytes = marked.compaction_bytes;
    let time = span((bytes / (COMPACTS_BYTES_PER_S / 1_000)).max(1_000));
    let mut gone = vec![
        "from every page, route and export now".to_owned(),
        format!(
            "from the disk as maintain compacts {},",
            partitions(doc.months.len(), style)
        ),
        "one at a time at its daily heavy hour, the current month".to_owned(),
        format!(
            "after its end: {} to write, about {time} (estimate)",
            disk_size(bytes)
        ),
    ];
    if let Some(held) = &doc.held {
        gone.extend([
            format!(
                "from the backups {} days after that; one with a tag keeps",
                held.kept_days
            ),
            "it, and the last proven one while a proof is late:".to_owned(),
            "bigbrotr backup list".to_owned(),
        ]);
    }
    let gone: Vec<_> = gone.into_iter().map(|line| vec![line]).collect();
    s.row("gone", &gone);
    let after = [
        "an event that becomes marked later stays whole until this",
        "command runs again",
    ];
    s.row("after", &after.map(|line| vec![line.to_owned()]));
}

/// What a form that rewrites partitions frees, and when.
fn compacted(doc: &PruneDoc, style: &Style) -> Vec<Vec<String>> {
    vec![
        vec![format!(
            "about {} (estimate), as maintain compacts",
            disk_size(doc.bytes)
        )],
        vec![format!(
            "{} ({}),",
            partitions(doc.months.len(), style),
            month_runs(&doc.months)
        )],
        vec!["one at a time at its daily heavy hour, above the history guard".to_owned()],
    ]
}

/// The kinds of the list, each alone; consecutive kinds with no row and one level in the file together, so a range
/// over kinds that the record does not hold is one line.
fn kind_groups(doc: &PruneDoc) -> impl Iterator<Item = &[KindDoc]> {
    doc.kinds.chunk_by(|a, b| {
        a.events == 0
            && b.events == 0
            && a.stores == b.stores
            && a.kind.checked_add(1) == Some(b.kind)
    })
}

/// `kind 4 full → lean · 12,804,117 rows in 61 partitions`, `kind 4 · 12 events, 36 rows in 4 partitions`.
fn kind_line(doc: &PruneDoc, group: &[KindDoc], style: &Style) -> Vec<String> {
    let kinds: Vec<u16> = group.iter().map(|k| k.kind).collect();
    let kinds = named_kinds(&kinds);
    let Some(of) = group.first().filter(|of| of.events > 0) else {
        return vec![kinds, "0 rows".to_owned()];
    };
    let rows = |n| {
        format!(
            "{} in {}",
            counted(style, n, "row", "rows"),
            partitions(of.months.len(), style)
        )
    };
    match &doc.to {
        Some(to) => vec![
            format!("{kinds} {} → {}", inert(&of.from.join(", ")), inert(to)),
            rows(of.events),
        ],
        None => vec![
            kinds,
            format!(
                "{}, {}",
                counted(style, of.events, "event", "events"),
                rows(of.rows)
            ),
        ],
    }
}

/// The result of a form that rewrites partitions: one line per kind that had a row, then the partitions.
fn rewritten(s: &mut Screen<'_>, doc: &PruneDoc, style: &Style) {
    for of in doc.kinds.iter().filter(|k| k.events > 0) {
        let text = match &doc.to {
            Some(to) => format!(
                "rewrote {} of kind {} to {}",
                counted(style, of.events, "row", "rows"),
                of.kind,
                inert(to)
            ),
            None => format!(
                "removed {} of kind {}",
                counted(style, of.rows, "row", "rows"),
                of.kind
            ),
        };
        s.done(true, &text);
    }
    match &doc.to {
        Some(to) if doc.marked.is_some() => s.done(
            true,
            &format!(
                "lowered {} to {}",
                counted(style, doc.rows, "event", "events"),
                inert(to)
            ),
        ),
        _ if doc.kinds.is_empty() => {
            let out = moved(doc).map_or_else(String::new, |out| format!("; {out}"));
            let rows = counted(style, doc.rows, "row", "rows");
            s.done(true, &format!("removed {rows}{out}"));
            if doc.author.is_some() {
                s.done(true, LEFT_OUT);
            }
        }
        _ => {}
    }
    let mut later = vec![vec![format!(
        "maintain compacts {}",
        partitions(doc.months.len(), style)
    )]];
    // Of these forms only that of an author who signed a zap receipt queues one of the statistics.
    if doc.rebuilds.iter().any(|job| job == "rebuild:zap_month") {
        later.push(vec![
            "and counts the zaps again, without the receipts of the author".to_owned(),
        ]);
    }
    later.push(vec!["progress: bigbrotr status".to_owned()]);
    s.row("later", &later);
}

fn number(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// `61 partitions`.
fn partitions(n: usize, style: &Style) -> String {
    counted(style, number(n), "partition", "partitions")
}
