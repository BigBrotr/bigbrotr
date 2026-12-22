//! The commands that move the record in and out of an installation (docs/spec/code.md#lanes, lane data-io).

pub mod export;
pub mod folder;
mod time;

use std::fmt;

use bigbrotr_core::doc::ProblemDoc;

/// The commands of the lane: `JobsCmd` flattens them, so a command is a variant here alone.
#[derive(clap::Subcommand, Debug)]
pub enum IoCmd {
    /// Write Parquet or JSONL into a folder, with a manifest
    Export(export::ExportCmd),
}

/// Why a command of the lane did not end. `fix` is the way on, the one line that the terminal shows below the error
/// (docs/spec/cli.md#errors).
#[derive(Debug)]
pub enum Error {
    /// Refused before anything was written: exit 2.
    Refused {
        reason: String,
        fix: String,
    },
    /// The record does not hold what the command names: exit 4.
    NotFound {
        reason: String,
        fix: String,
    },
    /// Stopped after the first write: exit 1.
    Failed {
        reason: String,
        fix: String,
    },
    Job(crate::Error),
}

impl Error {
    /// The exit code of docs/spec/cli.md#exit-codes.
    pub fn exit_code(&self) -> u8 {
        match self {
            Error::Refused { .. } => 2,
            Error::NotFound { .. } => 4,
            Error::Job(crate::Error::Store(e)) => e.exit_code(),
            Error::Failed { .. } | Error::Job(_) => 1,
        }
    }

    /// The problem that the command prints (docs/spec/api.md#errors). The binary has its own one for an engine error.
    pub fn problem(&self) -> ProblemDoc {
        let (name, title, status) = match self {
            Error::Refused { .. } => ("export-refused", "nothing was exported", 400),
            Error::NotFound { .. } => ("not-found", "nothing was exported", 404),
            Error::Failed { .. } => ("export-failed", "the export is not complete", 503),
            Error::Job(_) => ("internal", "the export is not complete", 500),
        };
        let fix = self.fix().map(str::to_owned).into_iter().collect();
        ProblemDoc::new(name, title.to_owned(), status, self.to_string(), fix)
    }

    /// The way on; an engine error has none of its own.
    pub fn fix(&self) -> Option<&str> {
        match self {
            Error::Refused { fix, .. }
            | Error::NotFound { fix, .. }
            | Error::Failed { fix, .. } => Some(fix),
            Error::Job(_) => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Refused { reason, .. }
            | Error::NotFound { reason, .. }
            | Error::Failed { reason, .. } => f.write_str(reason),
            Error::Job(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Job(e) => Some(e),
            _ => None,
        }
    }
}

impl From<crate::Error> for Error {
    fn from(e: crate::Error) -> Error {
        Error::Job(e)
    }
}

impl From<bigbrotr_store::Error> for Error {
    fn from(e: bigbrotr_store::Error) -> Error {
        Error::Job(e.into())
    }
}
