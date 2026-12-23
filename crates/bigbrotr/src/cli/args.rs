//! The arguments of the commands of lane app and deploy (docs/spec/cli.md#command-tree); the read commands of v0.4 are
//! in `read`. Each handler is the work of its own issue; this file fixes only what each command reads.

use std::path::PathBuf;

use bigbrotr_core::time::{self, Axis, DayOrMonth, End, Time};
use bigbrotr_query::country_code;
use bigbrotr_store::ops::page::Page;
use clap::{ArgGroup, Subcommand, ValueEnum};

use crate::date::Date;
use crate::upgrade::Version;

/// `init` (docs/spec/cli.md#init): a flag for each question, and those that no question asks.
// The answers are text, not parsed values: clap repeats a refused value in its error, and a URL can hold a password.
#[derive(clap::Args, Clone, Debug, Default, PartialEq, Eq)]
#[command(after_help = "Examples:
  bigbrotr init                                the whole network, all history
  bigbrotr init --relays seeds:20 --since 7d   a trial: 20 relays, one week
  bigbrotr init --relay wss://my.relay --encrypted full
                                               a full copy of your own relay
  bigbrotr init --kinds 0,3,10002,10050        profiles, follow and relay lists")]
pub(crate) struct InitArgs {
    /// Which relays: discovered, or the best N of the seed list as seeds:N
    #[arg(long, value_name = "WHICH", conflicts_with = "relay")]
    pub(crate) relays: Option<String>,
    /// Only this relay; repeat it for more than one
    #[arg(long, value_name = "URL")]
    pub(crate) relay: Vec<String>,
    /// What to store of each event
    #[arg(long, value_enum, value_name = "LEVEL")]
    pub(crate) store: Option<StoreLevel>,
    /// How far back history goes: all, 180d, 2025-01, 2025-01-01 or none
    #[arg(long, value_name = "SINCE")]
    pub(crate) since: Option<String>,
    /// The memory of the whole installation, as 11GB; default: the computed need
    #[arg(long, value_name = "SIZE")]
    pub(crate) memory: Option<String>,
    /// Only these kinds: numbers and ranges, as 0,3,30000-30099
    #[arg(long, value_name = "LIST")]
    pub(crate) kinds: Option<String>,
    /// The level of the encrypted kinds; full keeps the ciphertext
    #[arg(long, value_enum, value_name = "LEVEL")]
    pub(crate) encrypted: Option<KeepLevel>,
    /// off: no record of which relay sent which event
    #[arg(long, value_enum, value_name = "off")]
    pub(crate) provenance: Option<Off>,
    /// The data folder; default: ./data
    #[arg(long, value_name = "DIR")]
    pub(crate) data: Option<String>,
    /// The backup target: file:///<folder> or s3://<bucket>/<prefix>
    #[arg(long, value_name = "URL")]
    pub(crate) backup: Option<String>,
    /// Ask nothing: every question without its flag takes its default
    #[arg(long)]
    pub(crate) yes: bool,
    /// Write the files on a machine below the smallest supported memory, for another host
    #[arg(long)]
    pub(crate) force: bool,
    /// Write only the secret files that are missing
    #[arg(long, exclusive = true)]
    pub(crate) secrets: bool,
}

/// `--store`: the answers of question 2.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum StoreLevel {
    Full,
    Lean,
    Meta,
    /// Measure relays only
    Nothing,
}

/// Any level (docs/spec/config.md#levels).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum KeepLevel {
    Full,
    Lean,
    Meta,
    Skip,
}

/// The one value of a flag that turns a default off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Off {
    Off,
}

/// `event <ref> [--at T] [--raw] [--relays [--presence L] [--relay R]] [--scan --since D]` (docs/spec/cli.md#event).
#[derive(clap::Args, Debug)]
#[command(
    mut_arg("limit", |a| a.requires("relays")),
    mut_arg("cursor", |a| a.requires("relays")),
    mut_arg("all", |a| a.requires("relays")),
    after_help = "Examples:\n  bigbrotr event note1… --relays --presence absent,unknown --json --all | jq -c '.items[]'"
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
    #[arg(long, conflicts_with = "relays")]
    pub(crate) raw: bool,
    /// List the collected relays, each with its presence word, its sightings and the proof of an absence
    #[arg(long, conflicts_with = "scan")]
    pub(crate) relays: bool,
    /// With --relays: the presence words to list, comma-separated; default: served,announced
    #[arg(long, value_enum, value_delimiter = ',', requires = "relays")]
    pub(crate) presence: Vec<PresenceWord>,
    /// With --relays: this one relay, whatever its presence word: URL, host or relay number
    #[arg(long, requires = "relays", conflicts_with_all = ["presence", "cursor", "all"])]
    pub(crate) relay: Option<String>,
    /// Search the record directly, not the id index (slow)
    #[arg(long, requires = "since")]
    pub(crate) scan: bool,
    /// The oldest created_at that --scan reads: Unix seconds, a day, a month, a UTC time or a span (24h, 180d)
    #[arg(long, value_name = "T", value_parser = created_since, requires = "scan")]
    pub(crate) since: Option<Time>,
    #[command(flatten)]
    pub(crate) page: Page,
}

/// The words of docs/spec/api.md#presence.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum PresenceWord {
    Served,
    Announced,
    Absent,
    Unknown,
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
    /// Countries, comma-separated: the code of two letters, as DE
    #[arg(long, value_name = "CODE", value_delimiter = ',', value_parser = country_code)]
    pub(crate) country: Vec<String>,
    /// Count the relays per value of this field instead
    #[arg(long, value_enum, value_name = "FIELD", conflicts_with_all = [
        "sort", "limit", "cursor", "all", "candidates",
    ])]
    pub(crate) count_by: Option<RelaysBy>,
    /// The order
    #[arg(long, value_enum)]
    pub(crate) sort: Option<Sort>,
    #[command(flatten)]
    pub(crate) page: Page,
    /// List the URLs that are found and not validated instead: no relays, so no filter and no order of relays
    #[arg(long, conflicts_with_all = [
        "aliases", "scope", "state", "health", "socket", "network", "nip", "software", "requires", "country", "sort",
    ])]
    pub(crate) candidates: bool,
    /// List the aliases instead
    #[arg(long)]
    pub(crate) aliases: bool,
}

/// `relay show <relay> [--sessions] [--checks [--type T] [--since D] [--until D]] [--nip11]`.
#[derive(clap::Args, Debug)]
#[command(
    group(ArgGroup::new("listed").args(["sessions", "checks", "nip11"])),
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
    /// List the versions of its NIP-11 document, the one it gave last first
    #[arg(long)]
    pub(crate) nip11: bool,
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

/// `relay discover [--dry-run] [--since D]`.
#[derive(clap::Args, Debug)]
pub(crate) struct RelayDiscoverArgs {
    /// Print what the pass finds and write nothing
    #[arg(long)]
    pub(crate) dry_run: bool,
    /// Read again the events that arrived from here on: a day, a month, a duration (24h, 30d) or a time, from the start
    /// of its day; default: what the last pass left
    #[arg(long, value_name = "D", value_parser = clock_since)]
    pub(crate) since: Option<Time>,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum RelaysBy {
    State,
    Health,
    Network,
    Country,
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
    UnexplainedShare,
}

/// The check types of v0.3: `open` and `read`; the others are v0.5.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum CheckType {
    Open,
    Read,
}

/// `key show` · `key new identity|probe|nip85` · `key import identity <file>` (docs/spec/cli.md#key).
#[derive(Subcommand, Debug)]
pub(crate) enum KeyCmd {
    /// The keys of this installation: npubs and files, never a secret
    Show,
    /// Make a new key; the old file stays beside it
    New {
        /// The key
        #[arg(value_enum)]
        key: NewKey,
        /// The key name, in a script: --confirm=identity
        #[arg(long, value_name = "KEY")]
        confirm: Option<String>,
    },
    /// Import a key from a file: nsec1… or 64 hex characters, one line
    Import {
        /// The key
        #[arg(value_enum)]
        key: ImportKey,
        /// The key file
        file: PathBuf,
    },
}

/// `token new <name>` · `token list` · `token remove <name>` (docs/spec/cli.md#short-commands).
#[derive(Subcommand, Debug)]
pub(crate) enum TokenCmd {
    /// Make a token and print its secret, once
    New {
        /// The name: 1 to 32 characters of a-z, 0-9, - and _
        name: String,
        /// It opens the status, the configuration and the paths of paid relays too
        #[arg(long)]
        ops: bool,
        /// The rows that its requests may read in a minute, as 200M or 2G
        #[arg(long, value_name = "N", default_value = bigbrotr_serve::tokens::UNLIMITED)]
        rows_per_minute: String,
    },
    /// The name, the quota and the scope of each token, never a secret
    List,
    /// End a token and every session made with it
    Remove {
        /// The name of the token
        name: String,
        /// The name again, in a script: --confirm=reader
        #[arg(long, value_name = "NAME")]
        confirm: Option<String>,
    },
}

/// The keys that `key new` makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum NewKey {
    /// The one name of the installation
    Identity,
    /// The key of the test writes of [census] write_probe
    Probe,
    /// The secret of the keys that sign the ranking, for [rank.publish]
    Nip85,
}

/// The one key that another installation can hold already.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum ImportKey {
    Identity,
}

/// `upgrade [<version> | --from <dir>] [--dry-run] [--confirm=<version>]` (docs/spec/cli.md#upgrade).
#[derive(clap::Args, Debug)]
#[command(group(ArgGroup::new("target").args(["version", "from"])))]
pub(crate) struct UpgradeArgs {
    /// The release to move to, as 0.5.0; without it, print which one is next
    pub(crate) version: Option<Version>,
    /// A folder with the compose.yaml and SHA256SUMS of a candidate build
    #[arg(long, value_name = "DIR")]
    pub(crate) from: Option<PathBuf>,
    /// Check the release, print the backup and the files, and change nothing
    #[arg(long, requires = "target")]
    pub(crate) dry_run: bool,
    /// The version, in a script without a backup target
    #[arg(long, value_name = "VERSION", requires = "target")]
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

#[cfg(test)]
mod tests {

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
}
