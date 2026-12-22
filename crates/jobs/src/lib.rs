//! The jobs (docs/spec/code.md#workspace): `stats` (lane data) and `io` (lane data-io). Each lane adds its tables and
//! commands in its own module, so the two never meet in this file.

pub mod io;
pub mod stats;

/// The commands of this crate, which the binary flattens into its own.
#[derive(clap::Subcommand, Debug)]
pub enum JobsCmd {
    #[command(flatten)]
    Io(io::IoCmd),
}

#[derive(Debug)]
pub enum Error {
    /// The rows that a job sends inline, or the position that it keeps, are not the JSON that it writes.
    Json(serde_json::Error),
    /// The table lost its `derived` row while its step ran.
    NoCheckpoint {
        table: String,
    },
    /// A checkpoint before the first insert day that the record can hold, or after the last one.
    NoInsertDay {
        day: i32,
    },
    /// The number is no partition value of `created_at` (docs/spec/data.md#conventions, `mon`).
    NoMonth {
        month: u32,
    },
    /// `crates/jobs/sql/` has no file of this name: a bug of the caller.
    NoSql {
        name: String,
    },
    /// The session of a job does not hold its job lock `name` any more.
    LostLock {
        name: String,
    },
    Store(bigbrotr_store::Error),
    /// One event or one relay, named in `what`, needs more memory than a statement of the jobs may take, so no cut of
    /// its slice helps: more memory for ClickHouse does, or nothing.
    TooLarge {
        fill: &'static str,
        what: String,
        source: bigbrotr_store::Error,
    },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Json(e) => write!(f, "read or write the JSON of a job: {e}"),
            Error::NoCheckpoint { table } => write!(f, "{table} has no derived row"),
            Error::NoInsertDay { day } => write!(f, "{day} is no insert day"),
            Error::NoMonth { month } => write!(f, "{month} is no month of created_at"),
            Error::NoSql { name } => write!(f, "no job SQL file is named {name:?}"),
            Error::LostLock { name } => write!(f, "this session did not hold the job lock {name}"),
            Error::Store(e) => std::fmt::Display::fmt(e, f),
            Error::TooLarge { fill, what, source } => write!(
                f,
                "{what} alone needs more memory in {fill} than a statement of the jobs may take: {source}"
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Store(e) | Error::TooLarge { source: e, .. } => Some(e),
            Error::Json(e) => Some(e),
            Error::NoCheckpoint { .. }
            | Error::NoInsertDay { .. }
            | Error::NoMonth { .. }
            | Error::NoSql { .. }
            | Error::LostLock { .. } => None,
        }
    }
}

impl From<bigbrotr_store::Error> for Error {
    fn from(e: bigbrotr_store::Error) -> Error {
        Error::Store(e)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use clap::{CommandFactory, Parser};

    use super::{JobsCmd, io::IoCmd};

    #[derive(Parser, Debug)]
    struct Jobs {
        #[command(subcommand)]
        cmd: JobsCmd,
    }

    #[derive(Parser, Debug)]
    struct Io {
        #[command(subcommand)]
        cmd: IoCmd,
    }

    // Property: `JobsCmd` offers exactly the commands of `IoCmd`, at the top level of the binary (`bigbrotr export`,
    // never `bigbrotr io export`), so a command of lane data-io is a change of `io` alone; a word that is none of them
    // is refused. Source of truth: docs/spec/code.md#lanes ("`JobsCmd` with an empty `IoCmd`") and the tree of
    // docs/spec/cli.md#command-tree, which has no word `io`.
    #[test]
    fn io_commands_are_top_level() {
        fn names<P: CommandFactory>() -> Vec<String> {
            P::command()
                .get_subcommands()
                .map(|c| c.get_name().to_owned())
                .collect()
        }
        assert_eq!(names::<Jobs>(), names::<Io>());
        assert!(Jobs::try_parse_from(["bigbrotr", "io"]).is_err());
    }
}
