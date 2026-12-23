//! The commands that move the record in and out of an installation (docs/spec/code.md#lanes, lane data-io).

pub mod export;
pub mod folder;
pub mod keep;
mod time;

use std::fmt;

use bigbrotr_core::doc::{ProblemDoc, ProblemType, Sought};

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
    /// Did not end, and a later run can: exit 1.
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
        let detail = self.to_string();
        let fix = self.fix().map(str::to_owned).into_iter().collect();
        let (kind, title) = match self {
            Error::Refused { .. } => (ProblemType::ExportRefused, "nothing was exported"),
            Error::NotFound { .. } => {
                let title = "nothing was exported".to_owned();
                return ProblemDoc::not_found(Sought::Relay, title, detail, fix);
            }
            Error::Failed { .. } => (ProblemType::ExportFailed, "the export is not complete"),
            Error::Job(_) => (ProblemType::Internal, "the export is not complete"),
        };
        ProblemDoc::new(kind, title.to_owned(), detail, fix)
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
