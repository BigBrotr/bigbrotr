//! The commands that move the record in and out of an installation (docs/spec/code.md#lanes, lane data-io).

pub mod export;
pub mod folder;
pub mod import;
pub mod keep;
mod place;
pub mod refetch;
mod text;
mod time;

use std::fmt;
use std::io;
use std::path::Path;

use bigbrotr_core::doc::{ProblemDoc, ProblemType, Sought};

pub use place::in_cli_service;

/// The commands of the lane: `JobsCmd` flattens them, so a command is a variant here alone.
#[derive(clap::Subcommand, Debug)]
pub enum IoCmd {
    /// Write Parquet or JSONL into a folder, with a manifest
    Export(export::ExportCmd),
    /// Read an export folder, or a file of signed events, as one numbered import
    Import(import::ImportCmd),
    /// Fetch richer bodies of kinds after a level raise
    Refetch(refetch::RefetchCmd),
}

/// A command of the lane by its name, which its problems name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Name {
    Export,
    Import,
    Refetch,
}

impl IoCmd {
    pub fn name(&self) -> Name {
        match self {
            IoCmd::Export(_) => Name::Export,
            IoCmd::Import(_) => Name::Import,
            IoCmd::Refetch(_) => Name::Refetch,
        }
    }

    /// Refuses a path whose files would end with the container of the command (docs/spec/cli.md#import, "Which path"),
    /// before anything is read or written. `command` is the command as it was typed.
    pub fn check_place(&self, command: &str) -> Result<(), Error> {
        let path: &Path = match self {
            IoCmd::Export(cmd) => &cmd.out,
            IoCmd::Import(cmd) => &cmd.path,
            IoCmd::Refetch(_) => return Ok(()),
        };
        place::check(path, command)
    }
}

/// Why a command of the lane did not end. `fix` is the way on, the lines that the terminal shows below the error
/// (docs/spec/cli.md#errors).
#[derive(Debug)]
pub enum Error {
    /// Refused before anything was written: exit 2.
    Refused {
        reason: String,
        fix: String,
    },
    /// The path ends with the container of the command: exit 2.
    Place {
        path: String,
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
            Error::Refused { .. } | Error::Place { .. } => 2,
            Error::NotFound { .. } => 4,
            Error::Job(crate::Error::Store(e)) => e.exit_code(),
            Error::Failed { .. } | Error::Job(_) => 1,
        }
    }

    /// The problem that the command `of` prints (docs/spec/api.md#errors). The binary has its own one for an engine
    /// error.
    pub fn problem(&self, of: Name) -> ProblemDoc {
        let detail = self.to_string();
        let fix = self
            .fix()
            .map(|fix| fix.lines().map(str::to_owned).collect())
            .unwrap_or_default();
        let (refused, failed, nothing, not_whole) = match of {
            Name::Export => (
                ProblemType::ExportRefused,
                ProblemType::ExportFailed,
                "nothing was exported",
                "the export is not complete",
            ),
            Name::Import => (
                ProblemType::ImportRefused,
                ProblemType::ImportStopped,
                "nothing was imported",
                "the import is not complete",
            ),
            Name::Refetch => (
                ProblemType::RefetchRefused,
                ProblemType::Internal,
                "no refetch was started",
                "the refetch did not start",
            ),
        };
        let (kind, title) = match self {
            Error::Refused { .. } => (refused, nothing.to_owned()),
            Error::Place { path, .. } => (
                refused,
                format!("{path} is not on a disk that this command sees"),
            ),
            Error::NotFound { .. } => {
                return ProblemDoc::not_found(Sought::Relay, nothing.to_owned(), detail, fix);
            }
            Error::Failed { .. } => (failed, not_whole.to_owned()),
            Error::Job(_) => (ProblemType::Internal, not_whole.to_owned()),
        };
        ProblemDoc::new(kind, title, detail, fix)
    }

    /// The way on; an engine error has none of its own.
    pub fn fix(&self) -> Option<&str> {
        match self {
            Error::Refused { fix, .. }
            | Error::Place { fix, .. }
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
            | Error::Place { reason, .. }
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

/// Why the work of a command stopped, before the command says what it left.
enum Stop {
    Disk(io::Error),
    Job(crate::Error),
    Command(Error),
    Text(String),
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Stop::Disk(e) => e.fmt(f),
            Stop::Job(e) => e.fmt(f),
            Stop::Command(e) => e.fmt(f),
            Stop::Text(text) => f.write_str(text),
        }
    }
}

impl From<io::Error> for Stop {
    fn from(e: io::Error) -> Stop {
        Stop::Disk(e)
    }
}

impl From<crate::Error> for Stop {
    fn from(e: crate::Error) -> Stop {
        Stop::Job(e)
    }
}

impl From<bigbrotr_store::Error> for Stop {
    fn from(e: bigbrotr_store::Error) -> Stop {
        Stop::Job(e.into())
    }
}

impl From<Error> for Stop {
    fn from(e: Error) -> Stop {
        Stop::Command(e)
    }
}
