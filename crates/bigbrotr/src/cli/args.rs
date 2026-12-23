//! The arguments of the commands of lane app and deploy (docs/spec/cli.md#command-tree); the read commands of v0.4 are
//! in `read`. Each handler is the work of its own issue; this file fixes only what each command reads.

use std::path::PathBuf;

use bigbrotr_store::ops::page::Page;
use clap::{ArgGroup, Subcommand, ValueEnum};

use crate::date::Date;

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
    /// The presence at an earlier instant: a day, a month or an RFC 3339 time (UTC); default: now
    #[arg(long, value_name = "T", value_parser = parse_at)]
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
    /// The oldest created_at that --scan reads: a day, a month or a duration (24h, 180d)
    #[arg(long, value_name = "D", value_parser = parse_since, requires = "scan")]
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
    /// The order
    #[arg(long, value_enum)]
    pub(crate) sort: Option<Sort>,
    #[command(flatten)]
    pub(crate) page: Page,
    /// List the candidates instead
    #[arg(long, conflicts_with = "aliases")]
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
    /// The oldest check: a day, a month or a duration (24h, 30d)
    #[arg(long, value_name = "D", value_parser = parse_since, requires = "checks")]
    pub(crate) since: Option<Time>,
    /// The newest check: a day or a month
    #[arg(long, value_name = "D", value_parser = parse_until, requires = "checks")]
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
    #[arg(long, value_name = "D", value_parser = parse_until, requires = "until")]
    pub(crate) since: Option<Time>,
    /// The last created_at, with --since: a day or a month, to its end
    #[arg(long, value_name = "D", value_parser = parse_until, requires = "since")]
    pub(crate) until: Option<Time>,
    /// Print the plan and write nothing
    #[arg(long)]
    pub(crate) dry_run: bool,
}

impl RelaySyncArgs {
    /// The first and the last `created_at` time of the window, both included: `--month M` is `--since M --until M`
    /// (docs/spec/cli.md#grammar). clap refuses the arguments with neither form.
    pub(crate) fn window(&self) -> Option<(Time, Time)> {
        let month = self.month.map(Time::Month);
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
    /// Read again the events that arrived from here on: a day, a month or a duration (24h, 30d), from the start of its
    /// day; default: what the last pass left
    #[arg(long, value_name = "D", value_parser = parse_since)]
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

/// `key show` · `key new identity|probe` · `key import identity <file>` (docs/spec/cli.md#key).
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

/// The keys that `key new` makes: `nip85` is v0.10.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum NewKey {
    /// The one name of the installation
    Identity,
    /// The key of the test writes of [census] write_probe
    Probe,
}

/// The one key that another installation can hold already.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum ImportKey {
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

/// A time argument (docs/spec/cli.md#grammar). A month means its first day for a start and its end for an end; the
/// handler that reads it resolves it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Time {
    Day(Date),
    Month(Date),
    /// A duration back from now, in hours: `24h`, `180d`.
    Back {
        hours: u32,
    },
    /// An RFC 3339 time in UTC, in milliseconds since 1970.
    Instant {
        ms: i64,
    },
}

impl Time {
    /// The first millisecond of a start: a day or a month from midnight UTC, a duration back from `now_ms`.
    pub(crate) fn first_ms(self, now_ms: i64) -> i64 {
        match self {
            Time::Day(day) | Time::Month(day) => day.days() * 86_400_000,
            Time::Instant { ms } => ms,
            Time::Back { hours } => now_ms - i64::from(hours) * 3_600_000,
        }
    }

    /// The last millisecond of an end, which the range includes: the end of the day, or of the month.
    pub(crate) fn last_ms(self, now_ms: i64) -> i64 {
        match self {
            Time::Day(day) => (day.days() + 1) * 86_400_000 - 1,
            Time::Month(month) => month.next_month().days() * 86_400_000 - 1,
            Time::Instant { .. } | Time::Back { .. } => self.first_ms(now_ms),
        }
    }
}

/// `--since`: a day, a month or a duration back from now.
pub(crate) fn parse_since(text: &str) -> Result<Time, String> {
    day_or_month(text).or_else(|| back(text)).ok_or_else(|| {
        format!("\"{text}\" is not a day YYYY-MM-DD, a month YYYY-MM or a duration as 24h or 180d")
    })
}

/// `--until`: a day or a month.
pub(crate) fn parse_until(text: &str) -> Result<Time, String> {
    day_or_month(text)
        .ok_or_else(|| format!("\"{text}\" is not a day YYYY-MM-DD or a month YYYY-MM"))
}

/// `--month`: one month, YYYY-MM.
pub(crate) fn parse_month(text: &str) -> Result<Date, String> {
    Date::parse_month(text).ok_or_else(|| format!("\"{text}\" is not a month YYYY-MM"))
}

/// `--at`: a day, a month or an RFC 3339 time in UTC.
pub(crate) fn parse_at(text: &str) -> Result<Time, String> {
    day_or_month(text).or_else(|| instant(text)).ok_or_else(|| {
        format!("\"{text}\" is not a day YYYY-MM-DD, a month YYYY-MM or a UTC time as 2027-05-14T09:41:12Z")
    })
}

/// `--arrived-until`: the forms of `parse_arrived`. An end given to the second includes its last millisecond
/// (docs/spec/api.md#time-values).
pub(crate) fn parse_arrived_until(text: &str) -> Result<Time, String> {
    parse_arrived(text).map(|time| match time {
        Time::Instant { ms } if !text.contains('.') => Time::Instant { ms: ms + 999 },
        time => time,
    })
}

/// `--arrived-since`: every form of docs/spec/api.md#time-values but `now`. An integer is seconds; one after the year
/// 3000 is a value in milliseconds.
pub(crate) fn parse_arrived(text: &str) -> Result<Time, String> {
    const YEAR_3001: i64 = 32_535_216_000;
    if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
        return match text.parse::<i64>() {
            Ok(s) if s < YEAR_3001 => Ok(Time::Instant { ms: s * 1000 }),
            _ => Err(format!(
                "{text} is after the year 3000: an integer is seconds"
            )),
        };
    }
    // The axis is in milliseconds: a finer instant is refused, never cut.
    let whole_ms = text
        .split_once('.')
        .is_none_or(|(_, fraction)| fraction.len() <= "250Z".len());
    day_or_month(text)
        .or_else(|| back(text))
        .or_else(|| instant(text).filter(|_| whole_ms))
        .ok_or_else(|| {
            format!(
                "\"{text}\" is not a day YYYY-MM-DD, a month YYYY-MM, a UTC time as 2027-05-14T09:41:12Z, Unix \
                 seconds or a duration as 24h or 30d"
            )
        })
}

fn day_or_month(text: &str) -> Option<Time> {
    Date::parse_day(text)
        .map(Time::Day)
        .or_else(|| Date::parse_month(text).map(Time::Month))
}

/// A whole number and a unit, `h` or `d`; never 0, which would be no window.
fn back(text: &str) -> Option<Time> {
    let (number, hours_per_unit) = match text.split_at_checked(text.len().checked_sub(1)?)? {
        (n, "h") => (n, 1),
        (n, "d") => (n, 24),
        _ => return None,
    };
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours = number.parse::<u32>().ok()?.checked_mul(hours_per_unit)?;
    (hours > 0).then_some(Time::Back { hours })
}

/// `YYYY-MM-DDTHH:MM:SS[.fraction]Z`: UTC only, as every time of the CLI (docs/spec/cli.md#output).
fn instant(text: &str) -> Option<Time> {
    let (day, rest) = text.split_once('T')?;
    let clock = rest.strip_suffix('Z')?;
    let (hms, fraction) = clock.split_once('.').unwrap_or((clock, ""));
    let fields: Vec<&str> = hms.split(':').collect();
    let [h, m, s] = fields[..] else {
        return None;
    };
    let field = |t: &str, max: i64| -> Option<i64> {
        (t.len() == 2 && t.bytes().all(|b| b.is_ascii_digit()))
            .then(|| t.parse().ok())
            .flatten()
            .filter(|v| *v <= max)
    };
    let seconds = field(h, 23)? * 3600 + field(m, 59)? * 60 + field(s, 59)?;
    if !fraction.bytes().all(|b| b.is_ascii_digit()) || (clock.contains('.') && fraction.is_empty())
    {
        return None;
    }
    // Whole milliseconds, as the sighting times (docs/spec/cli.md#output): later digits are cut.
    let ms: i64 = format!("{:0<3}", fraction.get(..3).unwrap_or(fraction))
        .parse()
        .ok()?;
    let days = Date::parse_day(day)?.days();
    Some(Time::Instant {
        ms: (days * 86_400 + seconds) * 1000 + ms,
    })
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
                (since.first_ms(0), until.last_ms(0))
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

    // Property: a day and a month start at their first millisecond and end at their last, on the last day of the
    // calendar too; a duration and an instant are one millisecond at both ends. Source of truth:
    // docs/spec/api.md#time-values, and `date -u -d <time> +%s` of GNU coreutils: 2026-11-01T00:00:00Z is 1793491200,
    // 2026-11-30T00:00:00Z 1795996800, 2026-11-30T23:59:59Z 1796083199, 9999-12-31T23:59:59Z 253402300799.
    #[test]
    fn time_bounds() {
        let bounds = |t: Time| (t.first_ms(1_796_083_199_999), t.last_ms(1_796_083_199_999));
        let month = Date::parse_month("2026-11").map(Time::Month);
        assert_eq!(
            month.map(bounds),
            Some((1_793_491_200_000, 1_796_083_199_999))
        );
        let day = Date::parse_day("2026-11-30").map(Time::Day);
        assert_eq!(
            day.map(bounds),
            Some((1_795_996_800_000, 1_796_083_199_999))
        );
        for last in [
            Date::parse_day("9999-12-31").map(Time::Day),
            Date::parse_month("9999-12").map(Time::Month),
        ] {
            assert_eq!(last.map(|t| t.last_ms(0)), Some(253_402_300_799_999));
        }
        let back = bounds(Time::Back { hours: 24 });
        assert_eq!(back, (1_795_996_799_999, 1_795_996_799_999));
        let instant = Time::Instant {
            ms: 1_795_874_591_250,
        };
        assert_eq!(bounds(instant), (1_795_874_591_250, 1_795_874_591_250));
    }

    // Property: each time form of the grammar parses to its value, and every other text is refused. Source of truth:
    // docs/spec/cli.md#grammar, #event (`--at`) and docs/spec/api.md#time-values (`--arrived-since`); the instant
    // 2027-05-14T09:41:12.104Z is 1810287672104 ms, from `date -u -d 2027-05-14T09:41:12Z +%s` = 1810287672 of GNU
    // coreutils, which gives 1795874591 for 2026-11-28T14:03:11Z and 32535216000 for the start of 3001.
    #[test]
    fn time_forms() {
        let day = |t| Date::parse_day(t).map(Time::Day);
        assert_eq!(parse_since("2026-11-03").ok(), day("2026-11-03"));
        assert_eq!(
            parse_since("2026-11").ok(),
            Date::parse_month("2026-11").map(Time::Month)
        );
        assert_eq!(parse_since("24h"), Ok(Time::Back { hours: 24 }));
        assert_eq!(parse_since("30d"), Ok(Time::Back { hours: 720 }));
        for bad in [
            "0d",
            "d",
            "-3d",
            "3w",
            "1.5d",
            "180 days",
            "all",
            "",
            "99999999999d",
        ] {
            assert!(parse_since(bad).is_err(), "{bad}");
        }
        assert!(parse_until("30d").is_err());
        assert_eq!(
            parse_at("2027-05-14T09:41:12.104Z"),
            Ok(Time::Instant {
                ms: 1_810_287_672_104
            })
        );
        assert_eq!(
            parse_at("2027-05-14T09:41:12Z"),
            Ok(Time::Instant {
                ms: 1_810_287_672_000
            })
        );
        assert_eq!(
            parse_at("2027-05-14T09:41:12.1049Z"),
            Ok(Time::Instant {
                ms: 1_810_287_672_104
            })
        );
        for bad in [
            "2027-05-14T09:41:12+02:00",
            "2027-05-14T24:00:00Z",
            "2027-05-14T09:41Z",
            "2027-05-14T09:41:12.Z",
            "2027-05-14 09:41:12Z",
            "24h",
        ] {
            assert!(parse_at(bad).is_err(), "{bad}");
        }
        for bad in ["1795874591000", "32535216000", "now", "all", "", "-1", "+1"] {
            assert!(parse_arrived(bad).is_err(), "{bad}");
        }
        for (text, ms) in [
            ("0", 0),
            ("1795874591", 1_795_874_591_000),
            ("32535215999", 32_535_215_999_000),
            ("2026-11-28T14:03:11.250Z", 1_795_874_591_250),
        ] {
            assert_eq!(parse_arrived(text), Ok(Time::Instant { ms }));
        }
        for (text, ms) in [
            ("1795874591", 1_795_874_591_999),
            ("2026-11-28T14:03:11Z", 1_795_874_591_999),
            ("2026-11-28T14:03:11.000Z", 1_795_874_591_000),
        ] {
            assert_eq!(parse_arrived_until(text), Ok(Time::Instant { ms }));
        }
        assert!(parse_arrived("2026-11-28T14:03:11.2501Z").is_err());
        assert_eq!(parse_arrived("24h"), Ok(Time::Back { hours: 24 }));
        assert_eq!(parse_arrived("2026-11-28").ok(), day("2026-11-28"));
        assert_eq!(parse_version("0.5.0"), Ok("0.5.0".to_owned()));
        for bad in ["v0.5.0", "0.5", "0.05.0", "0.5.0-rc1", "0..0"] {
            assert!(parse_version(bad).is_err(), "{bad}");
        }
    }
}
