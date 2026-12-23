//! The arguments of the commands of lane app and deploy (docs/spec/cli.md#command-tree); the read commands of v0.4 are
//! in `read`. Each handler is the work of its own issue; this file fixes only what each command reads.

use std::path::PathBuf;

use bigbrotr_core::time::{self, Axis, DayOrMonth, End, Time};
use bigbrotr_store::ops::page::Page;
use clap::{ArgGroup, Subcommand, ValueEnum};

use crate::date::Date;

/// `event <ref> [--at T] [--raw] [--absence] [--scan --since D]` (docs/spec/cli.md#event).
#[derive(clap::Args, Debug)]
#[command(
    mut_arg("limit", |a| a.requires("absence")),
    mut_arg("cursor", |a| a.requires("absence")),
    mut_arg("all", |a| a.requires("absence")),
    after_help = "Examples:\n  bigbrotr event note1… --absence --json --all | jq -c '.items[]'"
)]
pub(crate) struct EventArgs {
    /// hex, note1…, nevent1…, naddr1… or kind:pubkey:d
    // Text, not a parsed value: clap repeats a refused value in its error, and the input can be an nsec1… key. The
    // handler decodes it with core::nip19, whose reason never holds the input.
    #[arg(value_name = "REF")]
    pub(crate) reference: String,
    /// The presence at an earlier time: Unix seconds, a day, a month, a UTC time or a span (24h, 30d); default: now
    #[arg(long, value_name = "T", value_parser = clock_since)]
    pub(crate) at: Option<Time>,
    /// Print the signed event as one JSON line
    #[arg(long, conflicts_with = "absence")]
    pub(crate) raw: bool,
    /// List the collected relays where the event is absent, each with its proof
    #[arg(long)]
    pub(crate) absence: bool,
    /// Search the record directly, not the id index (slow)
    #[arg(long, requires = "since")]
    pub(crate) scan: bool,
    /// The oldest created_at that --scan reads: Unix seconds, a day, a month, a UTC time or a span (24h, 180d)
    #[arg(long, value_name = "T", value_parser = created_since, requires = "scan")]
    pub(crate) since: Option<Time>,
    #[command(flatten)]
    pub(crate) page: Page,
}

/// `relay list` (docs/spec/cli.md#relay): the filters and the order of `GET /v1/relays` (docs/spec/api.md).
#[derive(clap::Args, Debug)]
#[command(after_help = "Examples:\n  bigbrotr relay list --json --all | jq -c '.items[]'")]
pub(crate) struct RelayListArgs {
    /// collected: the relays that collect reads; known: every relay of the registry
    #[arg(long, value_enum)]
    pub(crate) scope: Option<Scope>,
    /// State words, comma-separated
    #[arg(long, value_enum, value_delimiter = ',')]
    pub(crate) state: Vec<State>,
    /// Health words, comma-separated
    #[arg(long, value_enum, value_delimiter = ',')]
    pub(crate) health: Vec<Health>,
    /// Socket states of collect, comma-separated; shows the socket columns
    #[arg(long, value_enum, value_delimiter = ',')]
    pub(crate) socket: Vec<Socket>,
    /// Networks, comma-separated
    #[arg(long, value_enum, value_delimiter = ',')]
    pub(crate) network: Vec<Network>,
    /// A NIP: the tested value where a test exists, else the declared one
    #[arg(long, value_name = "N")]
    pub(crate) nip: Option<u16>,
    /// The software of NIP-11
    #[arg(long)]
    pub(crate) software: Option<String>,
    /// Relays that require it
    #[arg(long, value_enum)]
    pub(crate) requires: Option<Requires>,
    /// The order
    #[arg(long, value_enum)]
    pub(crate) sort: Option<Sort>,
    #[command(flatten)]
    pub(crate) page: Page,
    /// List the URLs that are found and not validated instead: no relays, so no filter and no order of relays
    #[arg(long, conflicts_with_all = [
        "aliases", "scope", "state", "health", "socket", "network", "nip", "software", "requires", "sort",
    ])]
    pub(crate) candidates: bool,
    /// List the aliases instead
    #[arg(long)]
    pub(crate) aliases: bool,
}

/// `relay show <relay> [--sessions] [--checks [--type T] [--since D] [--until D]]`.
#[derive(clap::Args, Debug)]
#[command(
    group(ArgGroup::new("listed").args(["sessions", "checks"])),
    mut_arg("limit", |a| a.requires("listed")),
    mut_arg("cursor", |a| a.requires("listed")),
    mut_arg("all", |a| a.requires("listed")),
    after_help = "Examples:\n  bigbrotr relay show nos.lol --checks --json --all | jq -c '.items[]'"
)]
pub(crate) struct RelayShowArgs {
    /// A URL, a host (read as wss://) or a relay number
    pub(crate) relay: String,
    /// List the sessions of the relay, newest first
    #[arg(long)]
    pub(crate) sessions: bool,
    /// List the checks of the relay, newest first
    #[arg(long)]
    pub(crate) checks: bool,
    /// The check type
    #[arg(long = "type", value_enum, value_name = "T", requires = "checks")]
    pub(crate) check_type: Option<CheckType>,
    /// The oldest check: Unix seconds, a day, a month, a UTC time or a span (24h, 30d)
    #[arg(long, value_name = "T", value_parser = clock_since, requires = "checks")]
    pub(crate) since: Option<Time>,
    /// The newest check, included: the same forms
    #[arg(long, value_name = "T", value_parser = clock_until, requires = "checks")]
    pub(crate) until: Option<Time>,
    #[command(flatten)]
    pub(crate) page: Page,
}

/// `relay alias <url> --of <url>` · `relay alias <url> --none`.
#[derive(clap::Args, Debug)]
#[command(group(ArgGroup::new("target").required(true).args(["of", "none"])))]
pub(crate) struct RelayAliasArgs {
    /// The address
    pub(crate) url: String,
    /// The relay that the address becomes an alias of
    #[arg(long, value_name = "URL")]
    pub(crate) of: Option<String>,
    /// Make the address a relay of its own again
    #[arg(long)]
    pub(crate) none: bool,
    /// The address, in a script
    #[arg(long, value_name = "URL")]
    pub(crate) confirm: Option<String>,
}

/// `relay block <relay> [--dry-run] [--confirm=<name>]`.
#[derive(clap::Args, Debug)]
pub(crate) struct RelayBlockArgs {
    /// A URL, a host (read as wss://) or a relay number
    pub(crate) relay: String,
    /// Print what the block ends and change nothing
    #[arg(long)]
    pub(crate) dry_run: bool,
    /// The host or the URL of the relay, in a script
    #[arg(long, value_name = "NAME")]
    pub(crate) confirm: Option<String>,
}

/// `relay sync <relay> --month <M> | --since <D> --until <D> [--dry-run]`.
#[derive(clap::Args, Debug)]
#[command(group(ArgGroup::new("window").required(true).args(["month", "since"])))]
pub(crate) struct RelaySyncArgs {
    /// A URL, a host (read as wss://) or a relay number
    pub(crate) relay: String,
    /// The month of the window, YYYY-MM (UTC)
    #[arg(long, value_name = "M", value_parser = parse_month, conflicts_with = "until")]
    pub(crate) month: Option<Date>,
    /// The first created_at, with --until: a day YYYY-MM-DD or a month YYYY-MM (UTC)
    #[arg(long, value_name = "D", value_parser = DayOrMonth::parse, requires = "until")]
    pub(crate) since: Option<DayOrMonth>,
    /// The last created_at, with --since: a day or a month, to its end
    #[arg(long, value_name = "D", value_parser = DayOrMonth::parse, requires = "since")]
    pub(crate) until: Option<DayOrMonth>,
    /// Print the plan and write nothing
    #[arg(long)]
    pub(crate) dry_run: bool,
}

impl RelaySyncArgs {
    /// The first and the last period of `created_at` of the window, both included: `--month M` is `--since M --until M`
    /// (docs/spec/cli.md#grammar). clap refuses the arguments with neither form.
    pub(crate) fn window(&self) -> Option<(DayOrMonth, DayOrMonth)> {
        let month = self.month.map(DayOrMonth::Month);
        month.map(|m| (m, m)).or(self.since.zip(self.until))
    }
}

/// `relay add <url>… [--file F|-]`.
#[derive(clap::Args, Debug)]
pub(crate) struct RelayAddArgs {
    /// The relay URLs
    #[arg(required_unless_present = "file")]
    pub(crate) urls: Vec<String>,
    /// A file of URLs, one per line; - reads stdin
    #[arg(long, value_name = "F")]
    pub(crate) file: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Scope {
    Collected,
    Known,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum State {
    Active,
    Dormant,
    Alias,
    Blocked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Health {
    Up,
    Flaky,
    Down,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Socket {
    Probe,
    Connected,
    Backoff,
    Refused,
    Revisit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Network {
    Clearnet,
    Tor,
    I2p,
    Loki,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Requires {
    Auth,
    Payment,
}

/// The orders of v0.3; `unexplained_share` is v0.5, `reachable_share` v0.10.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "snake_case")]
pub(crate) enum Sort {
    // snake_case would write `events30d`.
    #[value(name = "events_30d")]
    Events30d,
    Url,
    OpenP50Ms,
    LastCheckMs,
}

/// The check types of v0.3: `open` and `read`; the others are v0.5.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum CheckType {
    Open,
    Read,
}

/// `key show` · `key new identity` · `key import identity <file>` (docs/spec/cli.md#key).
#[derive(Subcommand, Debug)]
pub(crate) enum KeyCmd {
    /// The keys of this installation: npubs and files, never a secret
    Show,
    /// Make a new key; the old file stays beside it
    New {
        /// The key
        #[arg(value_enum)]
        key: KeyName,
        /// The key name, in a script: --confirm=identity
        #[arg(long, value_name = "KEY")]
        confirm: Option<String>,
    },
    /// Import a key from a file: nsec1… or 64 hex characters, one line
    Import {
        /// The key
        #[arg(value_enum)]
        key: KeyName,
        /// The key file
        file: PathBuf,
    },
}

/// The keys of v0.3: `probe` is v0.5, `nip85` v0.10.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum KeyName {
    Identity,
}

/// `upgrade <version> | --from <dir> [--confirm=<version>]` (docs/spec/cli.md#upgrade).
#[derive(clap::Args, Debug)]
#[command(group(ArgGroup::new("target").required(true).args(["version", "from"])))]
pub(crate) struct UpgradeArgs {
    /// The next release, as 0.5.0
    #[arg(value_parser = parse_version)]
    pub(crate) version: Option<String>,
    /// A folder with the compose.yaml and SHA256SUMS of a candidate build
    #[arg(long, value_name = "DIR")]
    pub(crate) from: Option<PathBuf>,
    /// The version, in a script without a backup target
    #[arg(long, value_name = "VERSION")]
    pub(crate) confirm: Option<String>,
}

/// `rebuild <table> [--drop-removed [--confirm=<table>] [--dry-run]]` (docs/spec/cli.md#rebuild).
#[derive(clap::Args, Debug)]
pub(crate) struct RebuildArgs {
    /// A locator (id_index, tags, by_time, by_author) or a statistics table
    pub(crate) table: String,
    /// Leave out the months whose record rows prune or keep removed
    #[arg(long)]
    pub(crate) drop_removed: bool,
    /// The table, in a script
    #[arg(long, value_name = "TABLE", requires = "drop_removed")]
    pub(crate) confirm: Option<String>,
    /// Print the months and the rows that would go, and change nothing
    #[arg(long, requires = "drop_removed")]
    pub(crate) dry_run: bool,
}

/// The shells of `completions` (docs/spec/cli.md#short-commands).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Shell {
    Bash,
    Zsh,
    Fish,
}

/// A start on `created_at` (docs/spec/api.md#time-values).
pub(crate) fn created_since(text: &str) -> Result<Time, String> {
    time::parse(text, Axis::CreatedAt, End::First)
}

/// A start on the clock of this installation, and `--at`.
pub(crate) fn clock_since(text: &str) -> Result<Time, String> {
    time::parse(text, Axis::Clock, End::First)
}

/// An end on the clock of this installation.
pub(crate) fn clock_until(text: &str) -> Result<Time, String> {
    time::parse(text, Axis::Clock, End::Last)
}

/// `--month`: one month, YYYY-MM.
pub(crate) fn parse_month(text: &str) -> Result<Date, String> {
    Date::parse_month(text).ok_or_else(|| "not a month 2026-11".to_owned())
}

/// `X.Y.Z`, three decimal numbers: a release (docs/spec/cli.md#upgrade).
fn parse_version(text: &str) -> Result<String, String> {
    let parts: Vec<&str> = text.split('.').collect();
    let decimal = |p: &&str| {
        !p.is_empty()
            && p.bytes().all(|b| b.is_ascii_digit())
            && (p.len() == 1 || !p.starts_with('0'))
    };
    if parts.len() == 3 && parts.iter().all(decimal) {
        Ok(text.to_owned())
    } else {
        Err(format!("\"{text}\" is not a release version as 0.5.0"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the two forms of the window of `relay sync` give the same first and last time, and the earlier flag
    // `--window` is a usage error (exit 2). Source of truth: docs/spec/cli.md#grammar ("both ends of a range are
    // included, and `--month M` equals `--since M --until M`") and #command-tree (`relay sync`).
    #[test]
    fn relay_sync_window_flags() {
        use clap::Parser;
        let parsed = |flags: &str| {
            let line = format!("bigbrotr relay sync nos.lol {flags}");
            crate::cli::Cli::try_parse_from(line.split_whitespace())
        };
        let window = |flags: &str| match parsed(flags).unwrap().command {
            crate::cli::Command::Relay(crate::cli::RelayCmd::Sync(args)) => {
                let (since, until) = args.window().unwrap();
                (since.first(), until.last())
            }
            other => panic!("not relay sync: {other:?}"),
        };
        let month = window("--month 2026-11");
        assert_eq!(month, window("--since 2026-11-01 --until 2026-11-30"));
        assert_eq!(month, window("--since 2026-11 --until 2026-11"));
        assert_eq!(parsed("--window 2026-11").unwrap_err().exit_code(), 2);
    }

    // Property: the help of each command that prints a list ends with an example of `--all`, and the example parses as
    // that command. Source of truth: docs/spec/cli.md#command-tree ("one to three examples under `Examples`").
    #[test]
    fn list_examples_parse() {
        use clap::{CommandFactory, Parser};
        for path in [
            &["relay", "list"][..],
            &["relay", "show"],
            &["event"],
            &["backup", "list"],
        ] {
            let mut root = crate::cli::Cli::command();
            let command = path
                .iter()
                .fold(&mut root, |c, name| c.find_subcommand_mut(name).unwrap());
            let help = command.render_long_help().to_string();
            let (_, examples) = help.split_once("\nExamples:\n").unwrap();
            for example in examples.lines() {
                let line = example.trim().split(" | ").next().unwrap();
                assert!(line.contains("--all"), "{line}");
                assert!(
                    line.starts_with(&format!("bigbrotr {}", path.join(" "))),
                    "{line}"
                );
                crate::cli::Cli::try_parse_from(line.split(' ')).unwrap();
            }
        }
    }

    // Property: a release version has three decimal numbers. Source of truth: docs/spec/cli.md#upgrade.
    #[test]
    fn versions() {
        assert_eq!(parse_version("0.5.0"), Ok("0.5.0".to_owned()));
        for bad in ["v0.5.0", "0.5", "0.05.0", "0.5.0-rc1", "0..0"] {
            assert!(parse_version(bad).is_err(), "{bad}");
        }
    }
}
