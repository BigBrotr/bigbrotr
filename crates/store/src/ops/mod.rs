//! The operations commands of lane store-ops: backup, restore, compaction, prune, the repair, `doctor`, `scrub`
//! (docs/spec/code.md#lanes). `OpsCmd` is flattened into `StoreCmd`, so a new command is a variant here and an arm
//! of `run`, and `lib.rs` never changes.

use crate::{Error, Store};

/// Empty until the first operations command (`doctor`, #509).
#[derive(clap::Subcommand, Debug)]
pub enum OpsCmd {}

impl OpsCmd {
    pub async fn run(self, _store: &Store) -> Result<(), Error> {
        match self {}
    }
}
