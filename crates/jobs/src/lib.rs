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
    /// `crates/jobs/sql/` has no file of this name: a bug of the caller.
    NoSql {
        name: String,
    },
    Store(bigbrotr_store::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NoSql { name } => write!(f, "no job SQL file is named {name:?}"),
            Error::Store(e) => std::fmt::Display::fmt(e, f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Store(e) => Some(e),
            Error::NoSql { .. } => None,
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
