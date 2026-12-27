//! The census role (docs/spec/census.md): the relay registry, its rounds and their checks, health and the life
//! cycle. It writes only its own tables, through its own epochs of the store writer (docs/spec/code.md#roles).
//!
//! The binary joins `CensusCmd` into its command tree with one flatten line (docs/spec/code.md#workspace). The loop
//! of rounds is `cycle`; the checks of a round are `checks`, their rows `monitor`; the probe of this host's own network
//! is `canary`, the judgement of a round `judge`, its way to the store `epochs`; the alias test is `alias`, and its
//! step 1 `catch_all`; `discover` finds the URLs of new relays; a NIP-11 document is read by `nip11`, and `documents`
//! chooses the versions of it that are stored; a certificate is read by `certificates`, and `places` looks the
//! addresses up in the databases of the user; the document of `status census` is `status`, the lines of a relay that
//! refuses `refusal`; every check of one relay for a person who asks is `by_hand`; the `bb_census_*` metrics are `metrics`; the NIP-66 events are built by `nip66`, and `own` signs
//! and sends the own events, while `offset` finds the clock of this host right. `installation` is the value that keeps
//! two installations apart.

pub mod alias;
pub mod by_hand;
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

use bigbrotr_core::doc::{Document, ProblemDoc, ProblemType, schema_of};
use bigbrotr_core::service::Service;

/// `bigbrotr census`, the role (docs/spec/cli.md#short-commands): no argument besides the global options.
#[derive(clap::Subcommand, Debug)]
pub enum CensusCmd {
    /// Keep the relay registry: checks, health, discovery, NIP-66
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

impl Error {
    /// The problem that `bigbrotr census` prints for a run that ended by itself (docs/spec/api.md#errors).
    pub fn problem(&self) -> ProblemDoc {
        let (kind, title, fix) = match self {
            Error::Store(e) => return e.problem(),
            Error::LockLost => (
                ProblemType::CensusLockLost,
                "the census lost its lock",
                vec![Service::Census.start(), Service::Census.log()],
            ),
            Error::SchemaLost => (
                ProblemType::SchemaLost,
                "the census lost its schema lock and ended with no clean stop",
                vec![Service::Census.start(), Service::Migrate.log()],
            ),
            Error::ChainEnded => (ProblemType::Internal, "the census chain ended", Vec::new()),
        };
        ProblemDoc::new(kind, title.into(), self.to_string(), fix)
    }

    /// The exit code of docs/spec/cli.md#exit-codes: that of the store for its errors, else 1.
    pub fn exit_code(&self) -> u8 {
        match self {
            Error::Store(e) => e.exit_code(),
            Error::LockLost | Error::SchemaLost | Error::ChainEnded => 1,
        }
    }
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
mod errors {
    use bigbrotr_store::Error as StoreError;

    use super::*;

    // Property: each error of the census has the type, title, status, fix and exit code of this table, an error of the
    // store those of the store. Source of truth: this table, written by hand from docs/spec/api.md#errors
    // (`census-lock-lost`, `schema-lost`, `internal`: exit 1; `schema-mismatch`: 3 for a schema that is behind).
    #[test]
    fn every_census_problem() {
        let behind = StoreError::Behind {
            details: vec!["postgres 0001".into()],
        };
        for (e, (kind, status, exit), title, fix) in [
            (
                Error::LockLost,
                ("census-lock-lost", 503, 1),
                "the census lost its lock",
                &[
                    "docker compose up -d --no-recreate census",
                    "docker compose logs census --tail 50",
                ][..],
            ),
            (
                Error::SchemaLost,
                ("schema-lost", 503, 1),
                "the census lost its schema lock and ended with no clean stop",
                &[
                    "docker compose up -d --no-recreate census",
                    "docker compose logs migrate --tail 50",
                ],
            ),
            (
                Error::ChainEnded,
                ("internal", 500, 1),
                "the census chain ended",
                &[],
            ),
            (
                Error::Store(behind),
                ("schema-mismatch", 409, 3),
                "the schema is older than this binary",
                &["bigbrotr migrate"],
            ),
        ] {
            let p = e.problem();
            assert_eq!(p.kind, format!("/docs/problems#{kind}"));
            assert_eq!((p.status, e.exit_code()), (status, exit), "{kind}");
            assert_eq!((p.title.as_str(), p.detail), (title, e.to_string()));
            assert_eq!(p.fix, fix, "{kind}");
        }
    }
}
