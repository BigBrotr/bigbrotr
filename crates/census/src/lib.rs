//! The census role (docs/spec/census.md): the relay registry, its rounds and their checks, health and the life
//! cycle. It writes only its own tables, through its own epochs of the store writer (docs/spec/code.md#roles).
//!
//! The binary joins `CensusCmd` into its command tree with one flatten line (docs/spec/code.md#workspace). The loop
//! of rounds is `cycle`; the `open` + `read` checks of a round are `checks`, their rows `monitor`; the probe of this
//! host's own network is `canary`, the judgement of a round `judge`, its way to the store `epochs`; step 1 of the alias
//! test is `catch_all`; a NIP-11 document is read by `nip11`; the document of `census status` is `status`, the lines of a relay that refuses `refusal`; the
//! `bb_census_*` metrics are `metrics`. `installation` is the value that keeps two installations apart.

pub mod canary;
pub mod catch_all;
pub mod checks;
pub mod cycle;
pub mod epochs;
pub mod installation;
pub mod judge;
pub mod metrics;
pub mod monitor;
pub mod nip11;
pub mod refusal;
pub mod status;
pub mod validate;

use bigbrotr_core::doc::Document;

/// `bigbrotr census`, the role, and `bigbrotr census status` (docs/spec/cli.md#census). The role takes no argument
/// besides the global options (docs/spec/cli.md#short-commands).
#[derive(clap::Subcommand, Debug)]
pub enum CensusCmd {
    /// Keep the relay registry: checks, health, discovery, NIP-66 (docs/spec/census.md); status: the loop and counts
    Census {
        #[command(subcommand)]
        cmd: Option<CensusSub>,
    },
}

/// The commands under `census` (v0.3: `status`; v0.5 adds `discover`).
#[derive(clap::Subcommand, Debug)]
pub enum CensusSub {
    /// The census loop, the registry counts by state and health, the vantage and the canary
    Status,
}

impl CensusCmd {
    /// The role runs until a signal; `census status` is a command (docs/spec/code.md#roles).
    pub fn is_role(&self) -> bool {
        matches!(self, CensusCmd::Census { cmd: None })
    }

    /// The document types of the census commands, for `bigbrotr schema json` (docs/spec/cli.md#json-contract).
    pub fn documents() -> Vec<Document> {
        vec![Document {
            name: "census.status",
            major: 1,
            schema: || schemars::schema_for!(status::CensusStatusDoc),
        }]
    }
}

/// The errors of the census. A message names a round or a relay by its number, never a byte that a relay sent.
#[derive(Debug)]
pub enum Error {
    /// The census chain ended before the loop: its task stopped, so no row of the census can be written.
    ChainEnded,
    /// The PostgreSQL session that held the census lock ended (a terminated backend, a PostgreSQL restart): another
    /// census can hold the lock from then on, so this one stops at once and sends no further insert
    /// (docs/spec/census.md#life-cycle). An insert that the server already took still lands.
    LockLost,
    /// The connection that holds the schema lock in shared mode ended, or a read of the announcement on it failed: a
    /// `migrate` can apply from then on, so the census stops at once with no clean stop and sends no further insert
    /// (docs/spec/deploy.md#upgrade).
    SchemaLost,
    /// A read or the writer of the store failed.
    Store(bigbrotr_store::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::ChainEnded => {
                f.write_str("the census chain ended: no row of the census is written")
            }
            Error::LockLost => f.write_str(
                "the session of the census lock ended: another census can hold this database",
            ),
            Error::SchemaLost => f.write_str(
                "the connection of the schema lock ended: a migrate can apply beside this census",
            ),
            Error::Store(e) => std::fmt::Display::fmt(e, f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Store(e) => Some(e),
            Error::ChainEnded | Error::LockLost | Error::SchemaLost => None,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use clap::Parser;

    use super::{CensusCmd, CensusSub};

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        cmd: CensusCmd,
    }

    // Property: `census` alone is the role and `census status` the command; a word that is not a census command of
    // v0.3 (`discover` comes with v0.5) is refused, and so is an argument of the role.
    // Source of truth: the rows `census` and `census status` of docs/spec/cli.md#command-tree, and "the roles take no
    // arguments besides the global options" of docs/spec/cli.md#short-commands.
    #[test]
    fn role_and_status() {
        let role = Cli::try_parse_from(["bigbrotr", "census"]).unwrap().cmd;
        assert!(role.is_role());
        let status = Cli::try_parse_from(["bigbrotr", "census", "status"])
            .unwrap()
            .cmd;
        assert!(matches!(
            status,
            CensusCmd::Census {
                cmd: Some(CensusSub::Status)
            }
        ));
        assert!(!status.is_role());
        for refused in [
            &["bigbrotr", "census", "discover"][..],
            &["bigbrotr", "census", "--round", "5"],
            &["bigbrotr", "census", "status", "extra"],
        ] {
            assert!(Cli::try_parse_from(refused).is_err(), "{refused:?}");
        }
    }
}
