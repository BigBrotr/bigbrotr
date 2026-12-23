//! The commands that move the record in and out of an installation (docs/spec/code.md#lanes, lane data-io).

pub mod keep;

/// Empty until the first command of the lane: `JobsCmd` flattens it already, so a command is a variant here alone.
#[derive(clap::Subcommand, Debug)]
pub enum IoCmd {}
