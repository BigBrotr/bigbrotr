//! The jobs (docs/spec/code.md#workspace): `stats` and `graph` (lane data) and `io` (lane data-io). Each lane adds its
//! tables and commands in its own module, so the two never meet in this file.

use bigbrotr_core::doc::{Document, schema_of};

pub mod count;
pub mod graph;
pub mod io;
pub mod nip85;
pub mod stats;

/// The commands of this crate, which the binary flattens into its own.
#[derive(clap::Subcommand, Debug)]
pub enum JobsCmd {
    #[command(flatten)]
    Io(io::IoCmd),
}

impl JobsCmd {
    /// The document types of these commands, for `bigbrotr schema json` (docs/spec/cli.md#json-contract).
    pub fn documents() -> Vec<Document> {
        vec![
            Document {
                name: "export.plan",
                major: 1,
                schema: schema_of::<io::export::PlanDoc>,
            },
            Document {
                name: "import",
                major: 1,
                schema: schema_of::<io::import::report::Report>,
            },
            Document {
                name: "refetch",
                major: 1,
                schema: schema_of::<io::refetch::RefetchDoc>,
            },
        ]
    }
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
    /// No insert day is closed yet, so a rebuild has no day to read up to.
    NoClosedDay,
    /// No day has ended for the census yet, so a table of its days has none to hold.
    NoRound,
    /// The number is no partition value of `created_at` (docs/spec/data.md#conventions, `mon`).
    NoMonth {
        month: u32,
    },
    /// `overlap` did not run for the month, so its content groups are not known.
    NoOverlap {
        month: u32,
    },
    /// `crates/jobs/sql/` has no file of this name: a bug of the caller.
    NoSql {
        name: String,
    },
    /// `table` has no rebuild that ended, or its rebuild of this run failed, so a table that reads it was not made.
    NotBuilt {
        table: String,
    },
    /// A table that `table` reads is `failed`, is rebuilt or is worked on now, so `table` was not made.
    Waits {
        table: String,
    },
    NoRoom(NoRoom),
    /// A job of maintain ended at the history guard, and nothing of its step is in place.
    HistoryGuard,
    /// Each of these canonical relays has more in a coverage table than a statement holds, so it has its row of an earlier
    /// day, or none, while the others go on.
    LeftOut {
        relays: Vec<u32>,
    },
    /// Another relay map was loaded while the rows of `table` were counted, so they can count by both.
    MapMoved {
        table: String,
    },
    /// The name is of no statistics table.
    NoTable {
        name: String,
    },
    /// The session of a job does not hold its job lock `name` any more.
    LostLock {
        name: String,
    },
    /// The pairs of the engine are no graph: a bug of the numbering.
    Graph(bigbrotr_core::rank::GraphError),
    /// Two reads of the graph at one cut gave two counts of its follows.
    GraphChanged,
    /// No counter byte gives a service key of the view: no input is known for it.
    NoServiceKey,
    Store(bigbrotr_store::Error),
}

/// A run that did not start: the disk has no room for its working tables, and nothing changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoRoom {
    /// The table of the run; `statistics`: the daily ones together.
    pub table: &'static str,
    /// The bytes that the working tables take at most.
    pub need: u64,
    /// The free space that is missing: with it, the run leaves the disk above the history guard, and that of
    /// `statistics` above the collection guard.
    pub missing: u64,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Json(e) => write!(f, "read or write the JSON of a job: {e}"),
            Error::NoCheckpoint { table } => write!(f, "{table} has no derived row"),
            Error::NoInsertDay { day } => write!(f, "{day} is no insert day"),
            Error::NoClosedDay => f.write_str("no insert day is closed yet"),
            Error::NoRound => {
                f.write_str("no census round has finished after the end of its day yet")
            }
            Error::NoMonth { month } => write!(f, "{month} is no month of created_at"),
            Error::NoOverlap { month } => write!(f, "overlap has no run of the month {month}"),
            Error::NoSql { name } => write!(f, "no job SQL file is named {name:?}"),
            Error::NotBuilt { table } => write!(f, "it reads {table}, whose rebuild did not end"),
            Error::Waits { table } => {
                write!(
                    f,
                    "a table that {table} reads is failed, rebuilt or worked on now"
                )
            }
            Error::NoRoom(NoRoom {
                table,
                need,
                missing,
            }) => {
                let megabytes = |bytes: &u64| bytes.div_ceil(1_000_000);
                write!(
                    f,
                    "{table} waits for {} MB of free space, {} MB more than the disk has above the history guard",
                    megabytes(need),
                    megabytes(missing)
                )
            }
            Error::HistoryGuard => f.write_str("the disk is past the history guard"),
            Error::LeftOut { relays } => left_out(relays, f),
            Error::MapMoved { table } => write!(
                f,
                "another relay map was loaded while {table} was counted: it is counted again"
            ),
            Error::NoTable { name } => write!(f, "no statistics table is named {name:?}"),
            Error::LostLock { name } => write!(f, "this session did not hold the job lock {name}"),
            Error::Graph(e) => write!(f, "the graph of the ranking: {e}"),
            Error::GraphChanged => f.write_str("the follows of the ranking changed during its run"),
            Error::NoServiceKey => {
                f.write_str("the NIP-85 secret gives no service key of the view")
            }
            Error::Store(e) => std::fmt::Display::fmt(e, f),
        }
    }
}

/// `there was not enough memory for relay 7 alone: it has its numbers up to an earlier day, or none, and the others go on`. Every
/// reader can see it, so it has the ids and no address: each of them, for nothing else says which relays these are.
fn left_out(relays: &[u32], f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    let named: Vec<String> = relays.iter().map(u32::to_string).collect();
    let named = named.join(", ");
    let (relays, have) = match relays.len() {
        1 => (format!("relay {named} alone"), "it has its"),
        n => (
            format!("{n} relays, each alone ({named})"),
            "they have their",
        ),
    };
    write!(
        f,
        "there was not enough memory for {relays}: {have} numbers up to an earlier day, or none, and the others go on"
    )
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Store(e) => Some(e),
            Error::Json(e) => Some(e),
            Error::Graph(e) => Some(e),
            Error::NoCheckpoint { .. }
            | Error::NoInsertDay { .. }
            | Error::NoClosedDay
            | Error::NoRound
            | Error::LeftOut { .. }
            | Error::NoMonth { .. }
            | Error::NoOverlap { .. }
            | Error::NoSql { .. }
            | Error::NotBuilt { .. }
            | Error::Waits { .. }
            | Error::NoRoom(_)
            | Error::HistoryGuard
            | Error::MapMoved { .. }
            | Error::NoTable { .. }
            | Error::GraphChanged
            | Error::NoServiceKey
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

    use super::{Error, JobsCmd, io::IoCmd};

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

    // Property: the words of the relays that were left out name each of them: nothing else says which they are, so a relay with no
    // name here reads as one of the others. Source of truth: the relays written here; docs/spec/statistics.md#left-out.
    #[test]
    fn each_relay_left_out_is_named() {
        for n in [1, 4, 16] {
            let relays: Vec<u32> = (101..101 + n).collect();
            let says = Error::LeftOut {
                relays: relays.clone(),
            }
            .to_string();
            for relay in relays {
                assert!(says.contains(&relay.to_string()), "{relay}: {says}");
            }
        }
    }
}
