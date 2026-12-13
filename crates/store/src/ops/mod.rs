//! The operations commands of lane store-ops: backup, restore, compaction, prune, the repair, `doctor`, `scrub`
//! (docs/spec/code.md#lanes). `OpsCmd` is flattened into `StoreCmd`, so a new command is a variant here and an arm
//! of `run`, its document a variant of `OpsReport` and a row of `DOCUMENTS`, and `lib.rs` never changes.

use bigbrotr_core::doc::Document;

use crate::{Error, Store};

/// Empty until the first operations command (`doctor`, #509).
#[derive(clap::Subcommand, Debug)]
pub enum OpsCmd {}

/// The document of each operations command, one variant per command.
#[derive(Debug)]
pub enum OpsReport {}

impl OpsCmd {
    /// The document types of these commands, for `bigbrotr schema json`.
    pub const DOCUMENTS: &[Document] = &[];

    pub async fn run(self, _store: &Store) -> Result<OpsReport, Error> {
        match self {}
    }
}
