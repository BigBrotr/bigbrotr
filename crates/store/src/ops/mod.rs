//! The operations commands of lane store-ops: backup, restore, compaction, prune, the repair, `doctor`, `scrub`
//! (docs/spec/code.md#lanes). `OpsCmd` is flattened into `StoreCmd`, so a new command is a variant here and an arm
//! of `run`, its document a variant of `OpsReport` and a row of `DOCUMENTS`, and `lib.rs` never changes.

pub mod doctor;
pub mod progress;
pub mod reconcile;
pub mod scrub;

use bigbrotr_core::doc::Document;
use serde::Serialize;

use crate::{Error, Store};

#[derive(clap::Subcommand, Debug)]
pub enum OpsCmd {
    /// Check engines, schema, data and the invariants of the record (docs/spec/cli.md#doctor)
    Doctor,
    /// Rebuild cursors and identities from the record
    Reconcile,
    /// Compute ids and verify signatures of stored events again (docs/spec/cli.md#short-commands)
    Scrub {
        /// Check N random events instead of every one
        #[arg(long, value_name = "N")]
        sample: Option<u64>,
    },
}

/// The document of each operations command, one variant per command; it serializes as that document.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum OpsReport {
    Doctor(Box<doctor::DoctorDoc>),
    Reconcile(reconcile::ReconcileDoc),
    Scrub(scrub::ScrubDoc),
}

impl OpsCmd {
    /// The document types of these commands, for `bigbrotr schema json`.
    pub const DOCUMENTS: &[Document] = &[
        Document {
            name: "doctor",
            major: 1,
            schema: || schemars::schema_for!(doctor::DoctorDoc),
        },
        Document {
            name: "reconcile",
            major: 1,
            schema: || schemars::schema_for!(reconcile::ReconcileDoc),
        },
        Document {
            name: "scrub",
            major: 1,
            schema: || schemars::schema_for!(scrub::ScrubDoc),
        },
    ];

    pub async fn run(self, store: &Store) -> Result<OpsReport, Error> {
        match self {
            OpsCmd::Doctor => doctor::run(store)
                .await
                .map(|d| OpsReport::Doctor(Box::new(d))),
            OpsCmd::Reconcile => reconcile::run(store).await.map(OpsReport::Reconcile),
            OpsCmd::Scrub { sample } => scrub::run(store, sample).await.map(OpsReport::Scrub),
        }
    }
}

impl OpsReport {
    /// docs/spec/cli.md#exit-codes: 3 when a check completed and found a problem, else 0.
    pub fn exit_code(&self) -> u8 {
        let ok = match self {
            OpsReport::Doctor(d) => d.ok,
            // It repairs what the record proves and says what it did: 0 (docs/spec/cli.md#short-commands).
            OpsReport::Reconcile(_) => true,
            OpsReport::Scrub(s) => s.ok,
        };
        if ok { 0 } else { 3 }
    }

    /// The text for people, rendered from the document and the marks alone.
    pub fn render(&self, marks: Marks) -> String {
        match self {
            OpsReport::Doctor(d) => d.render(marks),
            OpsReport::Reconcile(r) => r.text(),
            OpsReport::Scrub(s) => s.render(marks),
        }
    }

    /// The text in a pipe. The binary calls `render` with the marks of its `Style` to print the terminal form.
    pub fn text(&self) -> String {
        self.render(Marks::PIPE)
    }
}

/// The marks of a report line (docs/spec/cli.md#output): `✓`, `✗` and `!` on a terminal, `ok`, `error:` and
/// `warning:` in a pipe. The binary knows the terminal and the color, so it gives them.
#[derive(Clone, Copy, Debug)]
pub struct Marks<'a> {
    pub ok: &'a str,
    pub error: &'a str,
    pub warning: &'a str,
}

impl Marks<'static> {
    pub const PIPE: Self = Marks {
        ok: "ok",
        error: "error:",
        warning: "warning:",
    };
}

impl Marks<'_> {
    fn of(&self, good: bool) -> &str {
        if good { self.ok } else { self.error }
    }
}

/// A `FINAL` read merges inside each partition only, as the scan views do (docs/spec/data.md#exact-counts).
const PER_PARTITION: &str = "SETTINGS do_not_merge_across_partitions_select_final = 1";

/// `12,345,678`: the exact count of a result (docs/spec/cli.md#output).
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::thousands;

    // Property: groups of three digits from the right. Source of truth: the counts of docs/spec/cli.md#doctor.
    #[test]
    fn thousands_groups_three_digits() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_000), "1,000");
        assert_eq!(thousands(1_712_408_113), "1,712,408,113");
    }
}
