//! The operations commands of lane store-ops: backup, restore, compaction, prune, the repair, `doctor`, `scrub`
//! (docs/spec/code.md#lanes). `OpsCmd` is flattened into `StoreCmd`, so a new command is a variant here and an arm
//! of `run`, its document a variant of `OpsReport` and a row of `DOCUMENTS`, and `lib.rs` never changes.

pub mod reconcile;

use bigbrotr_core::doc::Document;
use serde::Serialize;

use crate::{Error, Store};

#[derive(clap::Subcommand, Debug)]
pub enum OpsCmd {
    /// Rebuild cursors and identities from the record
    Reconcile,
}

/// The document of each operations command, one variant per command; it serializes as that document.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum OpsReport {
    Reconcile(reconcile::ReconcileDoc),
}

impl OpsCmd {
    /// The document types of these commands, for `bigbrotr schema json`.
    pub const DOCUMENTS: &[Document] = &[Document {
        name: "reconcile",
        major: 1,
        schema: || schemars::schema_for!(reconcile::ReconcileDoc),
    }];

    pub async fn run(self, store: &Store) -> Result<OpsReport, Error> {
        match self {
            OpsCmd::Reconcile => reconcile::run(store).await.map(OpsReport::Reconcile),
        }
    }
}

impl OpsReport {
    /// The exit code of a command that ran to its end (docs/spec/cli.md#exit-codes).
    pub fn exit_code(&self) -> u8 {
        match self {
            // It repairs what the record proves and says what it did: 0 (docs/spec/cli.md#short-commands).
            OpsReport::Reconcile(_) => 0,
        }
    }

    /// The text for people, rendered from the document alone.
    pub fn text(&self) -> String {
        match self {
            OpsReport::Reconcile(r) => r.text(),
        }
    }
}
