//! `scrub` and `reconcile` on a schema that is not this binary's, on an empty record, on a missing table, and the
//! bounds of `--sample` (docs/spec/cli.md#short-commands, docs/spec/cli.md#doctor).

use bigbrotr_store::ops::OpsCmd;

use clap::Parser;

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    cmd: OpsCmd,
}
