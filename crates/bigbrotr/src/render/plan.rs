//! What a command that runs long prints before its first step: its plan, and last the line `stop`, which says whether a
//! person may stop it (docs/spec/cli.md#output).

use bigbrotr_store::ops::Plan;
use bigbrotr_store::ops::restore::PlanDoc;
use bigbrotr_store::ops::stop::{Stop, StopState};

use super::form::{bytes, counted, hour_minute, word};
use super::inert::inert_cut;
use crate::cli::Style;

/// The columns of a terminal (docs/spec/cli.md#first-screen).
const COLUMNS: usize = 80;
/// The column where the text of the line `stop` starts.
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
    s.push_str(&stop(&doc.stop, style));
    s
}

/// `stop     safe: …`, cut into lines of `COLUMNS` at its spaces on a terminal; in a pipe the state and the sentence.
pub(crate) fn stop(of: &Stop, style: &Style) -> String {
    if !style.tty {
        return format!("stop\t{}\t{}\n", word(&of.state), of.detail);
    }
    let state = match of.state {
        StopState::Safe => "safe",
        StopState::NotSafe => "do not stop",
    };
    let mut s = format!("{:<INDENT$}", "stop");
    let mut width = INDENT;
    for (i, w) in format!("{state}: {}", of.detail).split(' ').enumerate() {
        let chars = w.chars().count();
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
