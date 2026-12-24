//! What an import counts, and the document `bigbrotr.import/1` that says it (docs/spec/cli.md#import, "The report").

use std::collections::BTreeMap;
use std::fmt;

use bigbrotr_core::doc::thousands;
use bigbrotr_core::verify::Reject;
use bigbrotr_store::ops::stop::Stop;
use bigbrotr_store::writer::BlockAck;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::io::folder::Source;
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
    /// `false` when a row was rejected.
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
    pub started_ms: i64,
    pub ended_ms: i64,
    /// Whether a person may stop the import, and what a stop leaves.
    pub stop: Stop,
    pub events: Events,
    /// The sightings that came with the import.
    pub sightings: Sightings,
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

/// `read` = `new` + `known` + `skipped` + `rejected`.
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
    /// Not admitted: in the file `rejects`, never in the record.
    pub rejected: u64,
    /// The rejected events by the reason.
    pub rejected_by: BTreeMap<String, u64>,
    /// The rows without their content that an export folder holds, `lean` and `meta`: their id cannot be computed again,
    /// so they are stored as the folder states them.
    pub not_verifiable: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Sightings {
    /// The sightings of the source that are stored with this import; for a file one for each event, also for one that
    /// it has on several lines.
    pub written: u64,
    /// The sightings of a folder that name no stored event, no address that can enter the registry, or a time after the
    /// cut of the folder.
    pub left_out: u64,
    /// The sightings of a public folder on a URL whose secret path it replaced: only its `views.sql` reads them.
    pub replaced: u64,
    /// The events of a folder with no sighting of this import or of collect: one each on the placeholder relay of the
    /// source.
    pub placeholder: u64,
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
    pub events: u64,
    pub sightings: u64,
}

/// The rows of one block before it is written, each in one counter.
#[derive(Debug, Default)]
pub(super) struct Tally {
    /// Given to the block.
    pub(super) admitted: u64,
    pub(super) skipped: u64,
    pub(super) not_verifiable: u64,
    pub(super) rejected_by: BTreeMap<&'static str, u64>,
}

impl Tally {
    pub(super) fn out(&mut self, why: &Reject) {
        match why {
            Reject::Skipped { .. } => self.skipped += 1,
            why => *self.rejected_by.entry(why.reason()).or_default() += 1,
        }
    }
}

impl Events {
    /// Adds the rows of an acknowledged block.
    pub(super) fn add(&mut self, t: &Tally, ack: &BlockAck) {
        let rejected: u64 = t.rejected_by.values().sum();
        self.read += t.admitted + t.skipped + rejected;
        self.new += ack.new;
        self.new_lean += ack.new_lean;
        self.new_meta += ack.new_meta;
        // A second copy of one id in a block is known too: the block wrote one body.
        self.known += t.admitted.saturating_sub(ack.new);
        self.richer += ack.richer;
        self.skipped += t.skipped;
        self.rejected += rejected;
        for (reason, n) in &t.rejected_by {
            *self.rejected_by.entry((*reason).to_owned()).or_default() += n;
        }
        self.not_verifiable += t.not_verifiable;
    }
}

/// The words of a reject reason for people.
fn words(reason: &str) -> &str {
    match reason {
        "bad_json" => "no JSON object",
        "duplicate_key" => "a key twice",
        "missing_field" => "a field missing",
        "bad_field" => "a field of a wrong form",
        "too_large" => "too large",
        "bad_id" => "id mismatch",
        "bad_sig" => "bad signature",
        reason => reason,
    }
}

impl Report {
    /// The exit code of docs/spec/cli.md#exit-codes: 3 with rejected rows.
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
            "✓ nothing to do: {what} {}…{}) is import {},\n  finished {} in {}.\n",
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
            "✓ {} is import {} · {}",
            self.name,
            self.import_id,
            span(self.ended_ms.saturating_sub(self.started_ms))
        )?;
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
            "  skipped   {} of a skip kind: counted, not stored",
            thousands(e.skipped)
        )?;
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
            writeln!(
                f,
                "            {} left out: of no stored event, of an address that the\n            URL rules refuse, or of a time after the cut",
                thousands(s.left_out)
            )?;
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
        writeln!(f, "  report    imports/{}.json", self.import_id)?;
        f.write_str(&self.undo())
    }
}
