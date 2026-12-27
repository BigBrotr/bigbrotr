//! What an import counts, and the document `bigbrotr.import/1` that says it (docs/spec/cli.md#import, "The report").

use std::collections::BTreeMap;
use std::fmt;

use bigbrotr_core::doc::thousands;
use bigbrotr_core::verify::Reject;
use bigbrotr_core::{Kind, KindPolicy, Level};
use bigbrotr_store::ops::stop::Stop;
use bigbrotr_store::writer::BlockAck;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::folder::Rows;
use crate::io::folder::{GRAPH, Source, TABLES};
use crate::io::text::{counted, labelled};
use crate::io::time;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ReportFormat {
    #[serde(rename = "bigbrotr.import/1")]
    V1,
}

/// `bigbrotr.import/1`: an import that ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Report {
    pub format: ReportFormat,
    /// `false` when a row of the source was wrong, or when no row of a table came in. A row that only a rule here leaves
    /// out, a `skip` kind or `max_event_size`, is not wrong.
    pub ok: bool,
    /// N: every sighting of the import has it.
    pub import_id: u16,
    /// What was read, as every answer names this import: `export:<name>` for an export folder, `jsonl:<name>` for a file.
    pub name: String,
    /// SHA-256 of the `MANIFEST.json` of a folder, or of the file.
    pub sha256: String,
    /// The installation that made the folder, as its manifest states it; `null` for a file, and when it states none.
    pub source: Option<Source>,
    /// `true` when `MANIFEST.sig` of the folder is the signature of its `MANIFEST.json` by the key `source.npub`: then the
    /// holder of that key made the folder. `false` for a folder with no signature, and for a file.
    pub signed: bool,
    /// The file of this document, below the install folder: `imports/<N>.json`, and for each `--again` one more.
    pub report: String,
    pub started_ms: i64,
    pub ended_ms: i64,
    /// Whether a person may stop the import, and what a stop leaves.
    pub stop: Stop,
    pub events: Events,
    /// The sightings that came with the import.
    pub sightings: Sightings,
    /// What the levels of this configuration do to the events of the source, counted before the start.
    pub levels: Levels,
    /// What a folder holds and no import takes; `null` for a file.
    pub not_read: Option<NotRead>,
    pub relays: Relays,
    /// The addresses whose state here is not the one of the folder: the row of the registry here stays.
    pub conflicts: Vec<Conflict>,
    /// The rows that the `MANIFEST.json` of a folder names; `null` for a file.
    pub manifest: Option<ManifestRows>,
    /// The file of the rejected rows, below the folder of the report; `null` with none.
    pub rejects: Option<String>,
    /// That file is at its largest size: it holds the first of the rejected rows, and `events` counts all of them.
    pub rejects_full: bool,
}

/// `read` = `new` + `known` + `skipped` + `too_large` + `rejected`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Events {
    /// The events that were read.
    pub read: u64,
    /// Stored: the record did not hold the id.
    pub new: u64,
    /// Those of `new` that are stored at the level `lean`, and at the level `meta`.
    pub new_lean: u64,
    /// The new events that are stored at the level `meta`.
    pub new_meta: u64,
    /// The record held the id already.
    pub known: u64,
    /// Those of `known` whose row here was poorer: the row of the source is stored in its place.
    pub richer: u64,
    /// Of a kind at the level `skip` here: not stored.
    pub skipped: u64,
    /// Larger than `max_event_size` here: in the file `rejects`, not stored.
    pub too_large: u64,
    /// Wrong, so not admitted: in the file `rejects`, never in the record.
    pub rejected: u64,
    /// The rejected events by the reason.
    pub rejected_by: BTreeMap<String, u64>,
    /// The rows without their content that an export folder holds, `lean` and `meta`: their id cannot be computed again,
    /// so they are stored as the folder states them.
    pub not_verifiable: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Sightings {
    /// The sightings of a folder that were read.
    pub read: u64,
    /// The sightings of the source that are stored with this import; for a file one for each event, also for one that
    /// it has on several lines.
    pub written: u64,
    /// The sightings of a folder that name nothing that the record can hold.
    pub left_out: u64,
    /// Those by the reason. Wrong in the row itself: `bad_field` (an id, a `created_at` or a kind that no event has),
    /// `unknown_method`, `unknown_access`, `bad_time` (before 1970, or after the cut of the folder). Right, with nothing
    /// here to stand on: `refused_url` (the URL rules refuse it), `unlisted_url` (the table of relays of the folder does
    /// not have it), `no_event` (its event is not stored: rejected, of a `skip` kind here, or not in the folder).
    pub left_out_by: BTreeMap<String, u64>,
    /// The sightings of a public folder on a URL whose secret path it replaced: only its `views.sql` reads them.
    pub replaced: u64,
    /// The events of a folder with no sighting of this import or of collect: one each on the placeholder relay of the
    /// source.
    pub placeholder: u64,
}

/// What the levels of `[collect.kinds]` and `content_max` do to the events of a source that have their content.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Levels {
    /// The events with a content that the record does not keep: their level here is `lean` or `meta`.
    pub without_content: u64,
    /// The events of a kind at `skip`, which the record does not store.
    pub not_stored: u64,
}

impl Levels {
    /// Adds `n` events of `kind` with a content of `bytes`.
    pub(super) fn add(&mut self, policy: &KindPolicy, kind: u16, bytes: usize, n: u64) {
        match policy.level_of(Kind(kind), bytes) {
            Level::Skip => self.not_stored += n,
            Level::Lean | Level::Meta if bytes > 0 => self.without_content += n,
            Level::Full | Level::Lean | Level::Meta => {}
        }
    }

    pub(super) fn join(&mut self, other: Levels) {
        self.without_content += other.without_content;
        self.not_stored += other.not_stored;
    }

    /// The line of the plan and of the result; `None`: every event keeps what it has.
    pub(super) fn words(self) -> Option<String> {
        let without = counted(self.without_content, "event");
        let not_stored = counted(self.not_stored, "event");
        let text = match (self.without_content, self.not_stored) {
            (0, 0) => return None,
            (_, 0) => format!("{without} without the content"),
            (0, _) => format!("{not_stored} not stored"),
            _ => format!("{without} without the content, {not_stored} not stored"),
        };
        Some(format!("{text}: the levels of [collect.kinds] here"))
    }
}

// docs/spec/data.md#import.
/// What a folder holds and no import takes: its coverage, its checks and its counts are not those of this installation,
/// which computes its own follows and ranks. `duckdb -init views.sql`, started in the folder, reads the others.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NotRead {
    /// The rows of each table that has one, by its name in the folder; the statistics files are not among them.
    pub rows: BTreeMap<String, u64>,
    /// The folder has statistics files.
    pub statistics: bool,
    /// The folder has a `views.sql`.
    pub views: bool,
}

impl NotRead {
    /// The line of the plan and of the result; `None`: nothing stays.
    pub(super) fn words(&self) -> Option<String> {
        // In the order of a folder, then the tables that this version does not know.
        let known = TABLES.iter().chain(&GRAPH).map(|table| table.name);
        let known: Vec<&str> = known.filter(|name| self.rows.contains_key(*name)).collect();
        let others = self.rows.keys().map(String::as_str);
        let others = others.filter(|name| !known.contains(name));
        let rows = |name: &str| self.rows.get(name).copied().unwrap_or(0);
        let counts = |names: Vec<&str>| -> Vec<String> {
            let one = |name: &str| match name {
                "sessions" | "transitions" | "samples" | "checks" => {
                    counted(rows(name), name.trim_end_matches('s'))
                }
                name => format!("{} of {name}", counted(rows(name), "row")),
            };
            names.into_iter().map(one).collect()
        };
        let (graph, facts): (Vec<&str>, Vec<&str>) = known
            .iter()
            .copied()
            .chain(others)
            .partition(|name| GRAPH.iter().any(|table| table.name == *name));
        let mut facts = counts(facts);
        if self.statistics {
            facts.push("the statistics".to_owned());
        }
        let mut what = Vec::new();
        if !facts.is_empty() {
            what.push(format!("in the folder: {}", facts.join(", ")));
            if self.views {
                what.push("to read them there: duckdb -init views.sql".to_owned());
            }
        }
        if !graph.is_empty() {
            let graph = counts(graph).join(", ");
            what.push(format!("computed here again: {graph}"));
        }
        (!what.is_empty()).then(|| what.join("; "))
    }
}

/// The addresses of a folder against the registry here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Relays {
    /// The relays that the import added.
    pub new: u64,
    /// The relays that the registry held already.
    pub known: u64,
    /// Not taken by the URL rules, so in no registry.
    pub refused: u64,
    /// The relays of a public folder whose URL has `/…` in place of a secret path: it names none, so they are in no
    /// registry.
    pub replaced: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Conflict {
    pub url: String,
    /// The state of the relay here, which stays.
    pub state_here: String,
    /// The state of the relay in the folder.
    pub state_folder: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ManifestRows {
    /// With the requests to delete and to vanish that the folder has beside the events of its filter.
    pub events: u64,
    pub sightings: u64,
}

/// The rows of one block before it is written, each in one counter.
#[derive(Debug, Default)]
pub(super) struct Tally {
    /// Given to the block.
    pub(super) admitted: u64,
    pub(super) skipped: u64,
    pub(super) too_large: u64,
    pub(super) not_verifiable: u64,
    pub(super) rejected_by: BTreeMap<&'static str, u64>,
}

impl Tally {
    pub(super) fn out(&mut self, why: &Reject) {
        match why {
            Reject::Skipped { .. } => self.skipped += 1,
            Reject::TooLarge(_) => self.too_large += 1,
            why => *self.rejected_by.entry(why.reason()).or_default() += 1,
        }
    }
}

impl Events {
    /// Adds the rows of an acknowledged block.
    pub(super) fn add(&mut self, t: &Tally, ack: &BlockAck) {
        let rejected: u64 = t.rejected_by.values().sum();
        self.read += t.admitted + t.skipped + t.too_large + rejected;
        self.new += ack.new;
        self.new_lean += ack.new_lean;
        self.new_meta += ack.new_meta;
        // A second copy of one id in a block is known too: the block wrote one body.
        self.known += t.admitted.saturating_sub(ack.new);
        self.richer += ack.richer;
        self.skipped += t.skipped;
        self.too_large += t.too_large;
        self.rejected += rejected;
        for (reason, n) in &t.rejected_by {
            *self.rejected_by.entry((*reason).to_owned()).or_default() += n;
        }
        self.not_verifiable += t.not_verifiable;
    }
}

impl Sightings {
    /// Adds the rows of an acknowledged block.
    pub(super) fn add(&mut self, rows: &Rows) {
        self.read += rows.read;
        self.replaced += rows.replaced;
        for (reason, n) in &rows.left_out {
            self.left_out += n;
            *self.left_out_by.entry((*reason).to_owned()).or_default() += n;
        }
    }

    /// The rows that are wrong themselves.
    fn wrong(&self) -> u64 {
        let of = |(reason, n): (&String, &u64)| WRONG.contains(&reason.as_str()).then_some(*n);
        self.left_out_by.iter().filter_map(of).sum()
    }
}

/// The reasons that say that a sighting is wrong, whatever this installation holds.
const WRONG: [&str; 4] = ["bad_field", "unknown_method", "unknown_access", "bad_time"];

/// The words of the reason why a sighting is left out.
fn why_left_out(reason: &str) -> &str {
    match reason {
        "bad_field" => "with an id, a created_at or a kind that no event has",
        "unknown_method" => "with a method that is none of live, req, neg, import",
        "unknown_access" => "with an access that is none of anon, auth",
        "bad_time" => "of a time before 1970 or after the cut",
        "refused_url" => "of a URL that the URL rules refuse",
        "unlisted_url" => "of a URL that its relays table does not have",
        "no_event" => "of an event that is not stored",
        reason => reason,
    }
}

/// Of a source with events and sightings: whether each row was right, and the tables of which no row came in.
pub(super) fn judged(events: &Events, sightings: &Sightings) -> bool {
    events.rejected == 0 && sightings.wrong() == 0 && nothing_of(events, sightings).is_empty()
}

fn nothing_of(e: &Events, s: &Sightings) -> Vec<&'static str> {
    let mut none = Vec::new();
    if e.read > 0 && e.new + e.known == 0 {
        none.push("event");
    }
    if s.read > 0 && s.read == s.left_out + s.replaced {
        none.push("sighting");
    }
    none
}

/// The words of a reject reason for people.
fn words(reason: &str) -> &str {
    match reason {
        "bad_json" => "no JSON object",
        "duplicate_key" => "a key twice",
        "missing_field" => "a field missing",
        "bad_field" => "a field of a wrong form",
        "bad_id" => "id mismatch",
        "bad_sig" => "bad signature",
        reason => reason,
    }
}

impl Report {
    /// The exit code of docs/spec/cli.md#exit-codes: 3 with wrong rows, or with no row of a table.
    pub fn exit_code(&self) -> u8 {
        if self.ok { 0 } else { 3 }
    }

    /// The counts against the manifest, one line each.
    fn against_manifest(&self) -> Vec<String> {
        let Some(manifest) = self.manifest else {
            return Vec::new();
        };
        [
            ("events", self.events.read, manifest.events),
            ("sightings", self.sightings.written, manifest.sightings),
        ]
        .map(|(name, here, there)| {
            if here == there {
                format!("{name} {} = manifest ✓", thousands(here))
            } else {
                format!(
                    "{name} {} of {} in the manifest",
                    thousands(here),
                    thousands(there)
                )
            }
        })
        .to_vec()
    }

    /// The screen of a source that was imported before.
    pub(super) fn nothing_to_do(&self) -> String {
        let what = match self.manifest {
            Some(_) => "this folder (manifest sha256",
            None => "this file (sha256",
        };
        let (from, to) = (self.sha256.get(..4), self.sha256.get(60..));
        let mut text = format!(
            "{} nothing to do: {what} {}…{}) is import {},\n  finished {} in {}.\n",
            self.mark(),
            from.unwrap_or_default(),
            to.unwrap_or_default(),
            self.import_id,
            time::date(u64::try_from(self.ended_ms / 86_400_000).unwrap_or(0)),
            span(self.ended_ms.saturating_sub(self.started_ms)),
        );
        for line in self.against_manifest() {
            text.push_str(&format!("  {line}\n"));
        }
        text.push_str(&format!("  rejected {}", thousands(self.events.rejected)));
        if self.manifest.is_some() {
            text.push_str(&format!(
                " · not verifiable {}",
                thousands(self.events.not_verifiable)
            ));
        }
        text.push_str("\n  --again reads it all and writes only missing rows\n  (a replay repeats work, never a row)\n");
        text.push_str(&self.undo());
        text
    }

    fn mark(&self) -> char {
        if self.ok { '✓' } else { '!' }
    }

    fn undo(&self) -> String {
        format!("  to undo it: bigbrotr prune --import {}\n", self.import_id)
    }
}

/// A span in words: `2 h 51 min`, `14 min 2 s`, `41 s`.
fn span(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    match (s / 3600, s / 60 % 60, s % 60) {
        (0, 0, s) => format!("{s} s"),
        (0, min, s) => format!("{min} min {s} s"),
        (h, min, _) => format!("{h} h {min} min"),
    }
}

/// The result of an import on a terminal.
impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (e, s) = (&self.events, &self.sightings);
        writeln!(
            f,
            "{} {} is import {} · {}",
            self.mark(),
            self.name,
            self.import_id,
            span(self.ended_ms.saturating_sub(self.started_ms))
        )?;
        if !self.ok {
            let mut why = Vec::new();
            if e.rejected + s.wrong() > 0 {
                why.push("wrong rows were left out".to_owned());
            }
            let none = nothing_of(e, s).into_iter();
            why.extend(none.map(|of| format!("no {of} of it came in")));
            f.write_str(&labelled("  not ok", 12, &why.join("; ")))?;
        }
        let full = e.new - e.new_lean - e.new_meta;
        writeln!(
            f,
            "  new       {} stored\n            full {} · lean {} · meta {}",
            thousands(e.new),
            thousands(full),
            thousands(e.new_lean),
            thousands(e.new_meta)
        )?;
        writeln!(
            f,
            "  known     {} already in the record",
            thousands(e.known)
        )?;
        if e.richer > 0 {
            writeln!(
                f,
                "            {} of them poorer than here: stored again, richer",
                thousands(e.richer)
            )?;
        }
        writeln!(
            f,
            "  skipped   {} of a skip kind or pruned by name: counted, not stored",
            thousands(e.skipped)
        )?;
        if e.too_large > 0 {
            writeln!(
                f,
                "  too large {} over max_event_size here: not stored",
                thousands(e.too_large)
            )?;
        }
        write!(f, "  invalid   {}", thousands(e.rejected))?;
        for (reason, n) in &e.rejected_by {
            write!(f, "\n            {} {}", words(reason), thousands(*n))?;
        }
        if let Some(rejects) = &self.rejects {
            write!(f, "\n            → {rejects}")?;
            if self.rejects_full {
                write!(f, ", the first of them: the file is full")?;
            }
        }
        writeln!(f)?;
        writeln!(
            f,
            "  sightings {} with src = {}",
            thousands(s.written),
            self.import_id
        )?;
        if s.left_out > 0 {
            writeln!(f, "            {} left out:", thousands(s.left_out))?;
        }
        for (reason, n) in &s.left_out_by {
            let text = format!("{} {}", thousands(*n), why_left_out(reason));
            f.write_str(&labelled("", 12, &text))?;
        }
        if s.replaced > 0 {
            writeln!(
                f,
                "            {} on a hidden path (/…): they stay in the folder",
                thousands(s.replaced)
            )?;
        }
        if s.placeholder > 0 {
            writeln!(
                f,
                "            {} events had none: one each on the placeholder relay",
                thousands(s.placeholder)
            )?;
        }
        let checked = self.against_manifest();
        if !checked.is_empty() {
            writeln!(f, "  checked   {}", checked.join("\n            "))?;
            writeln!(
                f,
                "            not verifiable {}",
                thousands(e.not_verifiable)
            )?;
        }
        if let Some(text) = self.levels.words() {
            f.write_str(&labelled("  levels", 12, &text))?;
        }
        if let Some(text) = self.not_read.as_ref().and_then(NotRead::words) {
            f.write_str(&labelled("  stays", 12, &text))?;
        }
        writeln!(f, "  report    {}", self.report)?;
        f.write_str(&self.undo())
    }
}
