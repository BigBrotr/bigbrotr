//! The commands that move the record in and out of an installation: `export`, `import`, `keep`, `refetch`
//! (docs/spec/code.md#lanes, lane data-io). A new command is a variant of `IoCmd`, and `lib.rs` never changes.

/// The io commands, flattened into `JobsCmd`. Empty until the first of them.
#[derive(clap::Subcommand, Debug)]
pub enum IoCmd {}
