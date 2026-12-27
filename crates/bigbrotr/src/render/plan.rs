//! What a command that runs long prints before its first step: its plan, and last the line `stop`, which says whether a
//! person may stop it (docs/spec/cli.md#output).

use bigbrotr_store::ops::Plan;
use bigbrotr_store::ops::restore::{Damaged, PlanDoc, Room};
use bigbrotr_store::ops::stop::{Stop, StopState};

use super::form::{bytes, counted, hour_minute, word};
use super::inert::{inert, inert_cut};
use super::screen::width as columns;
use crate::cli::Style;

/// The columns of a terminal (docs/spec/cli.md#first-screen).
const COLUMNS: usize = 80;
/// The column where the text of the lines `damaged` and `stop` starts.
const INDENT: usize = 9;
/// The longest tag, so the line of the backup ends within `COLUMNS`.
const TAG_CHARS: usize = 20;

pub(crate) fn begin(plan: &Plan, style: &Style) -> String {
    match plan {
        Plan::Restore(doc) => restore(doc, style),
        Plan::Stop(of) => stop(of, style),
        Plan::NextMinute(at) => format!(
            "a backup of this minute exists: the next one starts at {} UTC\n",
            hour_minute(at.saturating_mul(1_000))
        ),
        Plan::AfterLive => {
            "waits     live is late: each step of the backup starts when live is in time, or after 10 min\n".to_owned()
        }
    }
}

/// `restore --dry-run`, and the first lines of a restore (docs/spec/cli.md#backup). The names of the backup come from
/// its manifest, a file of the target, so they pass `inert`.
pub(crate) fn restore(doc: &PlanDoc, style: &Style) -> String {
    let id = inert_cut(&doc.id, TAG_CHARS);
    let (ch, pg) = (
        &doc.engines.clickhouse.version,
        &doc.engines.postgres.version,
    );
    let mut s = if style.tty {
        let tag = doc
            .tag
            .as_deref()
            .map_or_else(String::new, |t| format!("{}, ", inert_cut(t, TAG_CHARS)));
        format!(
            "Restore backup {id} ({tag}{}, {})\ninto clickhouse {ch} and postgres {pg}\nBoth are empty {}\n",
            counted(style, doc.partitions, "partition", "partitions"),
            bytes(doc.bytes),
            style.ok()
        )
    } else {
        let tag = doc
            .tag
            .as_deref()
            .map_or_else(String::new, |t| inert_cut(t, usize::MAX));
        format!(
            "backup\t{id}\t{tag}\t{}\t{}\nengines\t{ch}\t{pg}\tempty\n",
            doc.partitions, doc.bytes
        )
    };
    s.push_str(&lacks(doc, style));
    s.push_str(&room(&doc.room, style));
    s.push_str(&stop(&doc.stop, style));
    s
}

/// The room on the disk for the record and for what comes after it. A backup whose restore would not end there has no plan.
fn room(room: &Room, style: &Style) -> String {
    if !style.tty {
        return format!(
            "room\t{}\t{}\t{}\t{}\n",
            room.free_bytes, room.rebuilt_bytes, room.history_guard_bytes, room.missing_bytes
        );
    }
    let free = bytes(room.free_bytes);
    let rebuilt = format!(
        "the {} that are built again after it",
        bytes(room.rebuilt_bytes)
    );
    let text = match room.missing_bytes {
        0 => format!(
            "{free} are free: enough for the backup and {rebuilt} {}",
            style.ok()
        ),
        missing => format!(
            "{free} are free: enough for the backup, but {} are missing for {rebuilt} and the {} that stay free. \
             History and what is built again wait until there is room {}",
            bytes(missing),
            bytes(room.history_guard_bytes),
            style.attention()
        ),
    };
    sentence("room", &text)
}

/// The parts of the backup that lack a file at the target, and what the restore puts in the place of each: a plan reads
/// names and sizes alone, so it never says that the data is right.
fn lacks(doc: &PlanDoc, style: &Style) -> String {
    if doc.damaged.is_empty() {
        return match style.tty {
            true => format!("Every file of the backup is at the target {}\n", style.ok()),
            false => String::new(),
        };
    }
    let line = |d: &Damaged| {
        let name = format!("{} {}", inert(&d.table), inert(&d.name));
        let what = inert(&d.detail);
        let instead = match &d.instead {
            Some(id) => format!("it comes from the backup {}", inert(id)),
            None => "it stays empty".to_owned(),
        };
        match style.tty {
            true => sentence(
                "damaged",
                &format!("{name}: {what}; {instead} {}", style.fail()),
            ),
            false => format!("damaged\t{name}\t{what}\t{instead}\n"),
        }
    };
    doc.damaged.iter().map(line).collect()
}

/// `stop     safe: …` on a terminal; in a pipe the state and the sentence.
pub(crate) fn stop(of: &Stop, style: &Style) -> String {
    if !style.tty {
        return format!("stop\t{}\t{}\n", word(&of.state), of.detail);
    }
    let state = match of.state {
        StopState::Safe => "safe",
        StopState::NotSafe => "do not stop",
    };
    sentence("stop", &format!("{state}: {}", of.detail))
}

/// `text` after its label, cut into lines of `COLUMNS` at its spaces.
fn sentence(label: &str, text: &str) -> String {
    let mut s = format!("{label:<INDENT$}");
    let mut width = INDENT;
    for (i, w) in text.split(' ').enumerate() {
        let chars = columns(w);
        if i > 0 && width + 1 + chars > COLUMNS {
            s.push('\n');
            s.push_str(&" ".repeat(INDENT));
            width = INDENT;
        } else if i > 0 {
            s.push(' ');
            width += 1;
        }
        s.push_str(w);
        width += chars;
    }
    s.push('\n');
    s
}
