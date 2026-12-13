//! The `bigbrotr` binary: the CLI and the roles. Subcommands arrive with the v0.1 issues.

use std::io::Write;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut out = std::io::stdout();
    if std::env::args().nth(1).as_deref() == Some("--version") {
        return match writeln!(out, "bigbrotr {}", env!("CARGO_PKG_VERSION")) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::from(1),
        };
    }
    // Exit code 2: wrong usage (docs/spec/cli.md).
    let _ = writeln!(std::io::stderr(), "usage: bigbrotr --version");
    ExitCode::from(2)
}

// The edges of the layer table (tests/layers.rs) until code uses them.
use bigbrotr_core as _;
use bigbrotr_net as _;
use bigbrotr_store as _;

// The dependency set of v0.1 and v0.2: cargo warns on a dependency that no code uses. Each line goes when code uses its crate.
use clap as _;
use prometheus_client as _;
use serde as _;
use serde_json as _;
use toml as _;
use tracing_subscriber as _;
