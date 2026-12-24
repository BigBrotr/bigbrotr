//! The census role (docs/spec/census.md): the relay registry, its rounds and their checks, health and the life
//! cycle. It writes only its own tables, through its own epochs of the store writer (docs/spec/code.md#roles).
//!
//! The binary joins `CensusCmd` into its command tree with one flatten line (docs/spec/code.md#workspace). The loop
//! of rounds is `cycle`; the checks of a round are `checks`, their rows `monitor`; the probe of this host's own network
//! is `canary`, the judgement of a round `judge`, its way to the store `epochs`; the alias test is `alias`, and its
//! step 1 `catch_all`; `discover` finds the URLs of new relays; a NIP-11 document is read by `nip11`, and `documents`
//! chooses the versions of it that are stored; a certificate is read by `certificates`, and `places` looks the
//! addresses up in the databases of the user; the document of `status census` is `status`, the lines of a relay that
//! refuses `refusal`; the `bb_census_*` metrics are `metrics`; the NIP-66 events are built by `nip66`, and `own` signs
//! and sends the own events, while `offset` finds the clock of this host right. `installation` is the value that keeps
//! two installations apart.

pub mod alias;
pub mod canary;
pub mod catch_all;
pub mod certificates;
pub mod checks;
pub mod cycle;
pub mod discover;
pub mod documents;
pub mod epochs;
pub mod installation;
pub mod judge;
pub mod metrics;
pub mod monitor;
pub mod nip11;
pub mod nip66;
mod offset;
pub mod own;
pub mod part;
pub mod places;
pub mod probe;
pub mod refusal;
pub mod status;
pub mod validate;

use bigbrotr_core::doc::{Document, schema_of};

/// `bigbrotr census`, the role (docs/spec/cli.md#short-commands): no argument besides the global options.
#[derive(clap::Subcommand, Debug)]
pub enum CensusCmd {
    /// Keep the relay registry: checks, health, discovery, NIP-66 (docs/spec/census.md)
    Census,
}

impl CensusCmd {
    /// The document types of the census, for `bigbrotr schema json` (docs/spec/cli.md#json-contract).
    pub fn documents() -> Vec<Document> {
        vec![Document {
            name: "status.census",
            major: 1,
            schema: schema_of::<status::CensusStatusDoc>,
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
