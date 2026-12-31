//! The help of every command (docs/spec/cli.md#command-tree): at most 80 columns, what the command does, its own
//! arguments first, the global options apart, then its examples. The words are those of the command tree in the code; the
//! groups of the first help and the examples are the two tables here.

use std::fmt::Write as _;
use std::sync::LazyLock;

use bigbrotr_core::questions::QUESTIONS;
use bigbrotr_store::Engine;
use bigbrotr_store::migrations::list;
use clap::{Arg, ArgMatches, Command, CommandFactory, Id};

use super::Cli;
use crate::render::form::DOT;
use crate::render::screen::{WIDTH, pad, width, words};
use crate::site::docs;

/// What the program is, in the two lines of the first help.
pub(super) const ABOUT: &str = "Discover, monitor and archive the Nostr network, with provenance,
on your own machine.";

/// The commands of the first help, in the order in which a person meets them.
const GROUPS: [(&str, &[&str]); 8] = [
    (
        "Start",
        &["init", "status", "doctor", "config check", "meta"],
    ),
    (
        "Configure",
        &[
            "config env",
            "key",
            "token",
            "notify",
            "open",
            "completions",
        ],
    ),
    ("Relays", &["relay"]),
    (
        "Read (read-only ClickHouse user)",
        &[
            "event", "author", "kinds", "query", "coverage", "stats", "rank", "sql",
        ],
    ),
    ("Data in and out", &["export", "import"]),
    ("Care", &["backup", "restore", "upgrade", "prune", "scrub"]),
    ("Reference", &["schema"]),
    (
        "Roles (Compose runs them, one per service)",
        &["collect", "census", "serve", "maintain"],
    ),
];

/// What the first help does not have: the healthcheck of Docker, and the commands that another text names when they are
/// the way forward.
const NOT_FIRST: [&str; 8] = [
    "wait",
    "health",
    "migrate",
    "rebuild",
    "reconcile",
    "refetch",
    "relay check",
    "relay sync",
];

const EXIT_CODES: &str = "Exit codes: 0 ok · 1 runtime error · 2 usage or configuration
            3 a check found a problem · 4 not found · 130 interrupted";

/// The examples of each command that runs, each with what it is for.
const EXAMPLES: &[(&str, &[(&str, &str)])] = &[
    (
        "init",
        &[
            ("init", "the whole network, all history"),
            (
                "init --relays seeds:20 --since 7d",
                "a trial: 20 relays, one week",
            ),
            (
                "init --relay wss://my.relay --encrypted full",
                "a full copy of your own relay",
            ),
            (
                "init --kinds 0,3,10002,10050",
                "profiles, follow and relay lists",
            ),
            ("init --store nothing", "measure relays, store no event"),
        ],
    ),
    (
        "status",
        &[
            ("status", "the first screen"),
            ("status --watch", "the same, drawn again every 2 s"),
            ("status disk", "one part of it"),
        ],
    ),
    ("status collect", &[("status collect", "")]),
    (
        "meta",
        &[("meta", "what a citation of this installation names")],
    ),
    ("status history", &[("status history", "")]),
    ("status relays", &[("status relays", "")]),
    ("status census", &[("status census", "")]),
    ("status disk", &[("status disk", "")]),
    ("status backup", &[("status backup", "")]),
    (
        "doctor",
        &[
            ("doctor", ""),
            ("doctor --strict", "in a script: a warning exits 3 too"),
            ("doctor --report > report.json", "to attach to an issue"),
        ],
    ),
    ("health", &[("health collect", "")]),
    ("wait", &[("wait", "")]),
    (
        "config check",
        &[
            ("config check", "the file that the roles run"),
            ("config check new.toml --strict", "a file before its use"),
            ("config check --kinds 4,30023", "why a kind has its level"),
        ],
    ),
    ("config env", &[("config env", "")]),
    ("key show", &[("key show", "")]),
    (
        "key new",
        &[
            ("key new identity", ""),
            ("key new probe", "for [census] write_probe = true"),
        ],
    ),
    ("key import", &[("key import identity old-key.txt", "")]),
    ("notify test", &[("notify test", "")]),
    (
        "open",
        &[
            ("open", ""),
            ("open --token phone", "another token of the tokens file"),
        ],
    ),
    (
        "token new",
        &[
            ("token new phone", "it reads the pages and the API"),
            (
                "token new laptop --ops",
                "the status and the configuration too",
            ),
            ("token new site --rows-per-minute 200M", ""),
        ],
    ),
    ("token list", &[("token list", "")]),
    ("token remove", &[("token remove phone", "")]),
    ("completions", &[("completions bash", "")]),
    (
        "relay list",
        &[
            ("relay list --health down", ""),
            ("relay list --candidates", "found, not validated yet"),
            ("relay list --json --all | jq -c '.items[]'", ""),
        ],
    ),
    (
        "relay show",
        &[
            ("relay show nos.lol", ""),
            ("relay show nos.lol --sessions", ""),
            (
                "relay show nos.lol --checks --json --all | jq -c '.items[]'",
                "",
            ),
        ],
    ),
    (
        "relay add",
        &[
            ("relay add wss://nos.lol", ""),
            ("relay add --file relays.txt", "one URL a line"),
        ],
    ),
    (
        "relay block",
        &[
            ("relay block nos.lol --dry-run", "what the block ends"),
            ("relay block nos.lol", ""),
            ("relay block nos.lol --confirm=nos.lol", "in a script"),
        ],
    ),
    ("relay unblock", &[("relay unblock nos.lol", "")]),
    (
        "relay alias",
        &[
            (
                "relay alias wss://relay.nos.lol --of wss://nos.lol",
                "one relay at two addresses",
            ),
            (
                "relay alias wss://relay.nos.lol --none",
                "its own relay again",
            ),
        ],
    ),
    (
        "relay discover",
        &[(
            "relay discover --dry-run --since 24h",
            "what a pass finds, written nowhere",
        )],
    ),
    ("relay check", &[("relay check nos.lol", "")]),
    (
        "relay sync",
        &[
            (
                "relay sync nos.lol --month 2026-11 --dry-run",
                "what the month would bring",
            ),
            (
                "relay sync nos.lol --month 2026-11",
                "collect asks it before other history",
            ),
            ("relay sync nos.lol --since 2023-01 --until 2023-03", ""),
        ],
    ),
    (
        "relay normalize",
        &[("relay normalize WSS://Nos.lol:443/", "")],
    ),
    (
        "event",
        &[
            ("event note1…", ""),
            (
                "event note1… --relays --presence absent,unknown",
                "who lacks it",
            ),
            ("event note1… --relays --json --all | jq -c '.items[]'", ""),
        ],
    ),
    (
        "query",
        &[
            ("query --authors npub1… --kinds 1 --since 30d", ""),
            ("query --kinds 30023 --count", "how many"),
            (
                "query '{\"kinds\":[1],\"limit\":20}' --json",
                "a filter of NIP-01",
            ),
        ],
    ),
    ("author", &[("author npub1…", "")]),
    (
        "kinds",
        &[
            ("kinds", "every line of the registry"),
            ("kinds --family note", ""),
        ],
    ),
    (
        "coverage",
        &[
            ("coverage", "each relay"),
            ("coverage --by month --since 2026-01", ""),
        ],
    ),
    (
        "stats",
        &[
            ("stats", "every question with its answer now"),
            ("stats events --month 2026-11", "one question"),
        ],
    ),
    (
        "rank",
        &[
            ("rank", "the first keys, with the run and its seeds"),
            ("rank npub1…", "one key"),
            ("rank --from npub1…", "the ranking as seen from that key"),
        ],
    ),
    (
        "stats events",
        &[
            ("stats events --kinds 1 --since 2026-11-01", ""),
            (
                "stats events --by all --period month --format csv",
                "the whole past as a file",
            ),
        ],
    ),
    (
        "stats replication",
        &[("stats replication --month 2026-11 --kinds 1", "")],
    ),
    ("stats authors", &[("stats authors --period month", "")]),
    (
        "stats author-volume",
        &[("stats author-volume --month 2026-11 --by family", "")],
    ),
    (
        "stats cited",
        &[
            ("stats cited --day 2026-12-09", ""),
            (
                "stats cited --reference zap",
                "the most zapped of the last closed day",
            ),
        ],
    ),
    (
        "stats delay",
        &[("stats delay --month 2026-11 --kinds 1", "")],
    ),
    (
        "stats deletions",
        &[("stats deletions --since 2026-01", "")],
    ),
    (
        "stats overlap",
        &[("stats overlap --month 2026-11 --relay nos.lol", "")],
    ),
    (
        "stats summary",
        &[
            ("stats summary --name events_month", ""),
            (
                "stats summary --as-of 2026-11-30",
                "the numbers as shown on that day",
            ),
        ],
    ),
    ("stats relay", &[("stats relay nos.lol", "")]),
    (
        "stats spot-checks",
        &[
            ("stats spot-checks --month 2026-11", ""),
            (
                "stats spot-checks --relay nos.lol --min-answers 50",
                "one relay, and a share only from 50 answers on",
            ),
        ],
    ),
    (
        "stats deletion-compliance",
        &[("stats deletion-compliance --relay nos.lol", "")],
    ),
    (
        "stats no-holder-left",
        &[("stats no-holder-left --since 2026-01 --kinds 1", "")],
    ),
    (
        "stats selective-absence",
        &[(
            "stats selective-absence --month 2026-11 --relay nos.lol",
            "",
        )],
    ),
    (
        "stats relay-reach",
        &[
            ("stats relay-reach", "the last 30 days"),
            ("stats relay-reach --days 7 --network tor", ""),
        ],
    ),
    (
        "stats relay-census",
        &[
            ("stats relay-census", "each of the last 30 days"),
            ("stats relay-census --by software --month 2026-11", ""),
        ],
    ),
    (
        "stats one-group",
        &[
            ("stats one-group", "each of the last 12 months"),
            (
                "stats one-group --month 2026-11 --by country",
                "the countries of a month",
            ),
        ],
    ),
    (
        "stats zaps",
        &[
            ("stats zaps", "each of the last 12 months"),
            (
                "stats zaps --month 2026-11 --target-type p",
                "the receivers of a month",
            ),
        ],
    ),
    (
        "sql",
        &[
            ("sql", "opens the ClickHouse client"),
            ("sql 'SHOW TABLES FROM bb'", ""),
            (
                "sql 'SELECT kind, count() FROM bb.event GROUP BY kind' --dry-run",
                "",
            ),
        ],
    ),
    (
        "export",
        &[
            ("export --out exports/2027-05 --month 2027-05", ""),
            ("export --out notes --kinds 1 --format jsonl --dry-run", ""),
        ],
    ),
    (
        "import",
        &[
            ("import exports/2027-05", ""),
            ("import events.jsonl --source old-relay", ""),
        ],
    ),
    (
        "backup run",
        &[
            ("backup run", ""),
            (
                "backup run --tag before-disk-swap",
                "kept longer than the daily ones",
            ),
            (
                "backup run --take-over",
                "the target of a machine that is gone",
            ),
        ],
    ),
    (
        "backup list",
        &[
            ("backup list", ""),
            ("backup list --json --all | jq -c '.items[]'", ""),
        ],
    ),
    (
        "backup verify",
        &[
            ("backup verify", "the next partition of the newest"),
            ("backup verify 2027-05-16T0911Z --all", ""),
        ],
    ),
    (
        "restore",
        &[
            ("restore 2027-05-16T0911Z --dry-run", "the plan"),
            ("restore pre-0.5.0", "by its tag"),
        ],
    ),
    (
        "upgrade",
        &[
            ("upgrade", "which release is next"),
            ("upgrade 0.5.0 --dry-run", "the plan"),
            ("upgrade 0.5.0", ""),
        ],
    ),
    (
        "migrate",
        &[("migrate --dry-run", "the plan"), ("migrate", "")],
    ),
    (
        "prune",
        &[
            ("prune --before 2026-01 --dry-run", "the plan"),
            ("prune --kinds 4,1059 --to lean", ""),
            ("prune --import 2", "undo one import"),
        ],
    ),
    (
        "refetch",
        &[
            ("refetch --kinds 30023 --dry-run", "the plan"),
            ("refetch --kinds 30023", ""),
            ("refetch --cancel", ""),
        ],
    ),
    (
        "rebuild",
        &[
            ("rebuild id_index", ""),
            ("rebuild relay_day --drop-removed --dry-run", ""),
        ],
    ),
    ("reconcile", &[("reconcile", "")]),
    (
        "scrub",
        &[
            ("scrub --sample 10000", ""),
            ("scrub", "every event of the record"),
        ],
    ),
    (
        "schema json",
        &[
            ("schema json", "the name of every document"),
            ("schema json status", ""),
        ],
    ),
    ("schema metrics", &[("schema metrics", "")]),
    ("schema config", &[("schema config", "")]),
    ("schema alerts", &[("schema alerts", "")]),
    ("schema docs", &[("schema docs", "")]),
    ("schema openapi", &[("schema openapi", "")]),
    (
        "schema changes",
        &[("schema changes openapi-0.1.json openapi-0.2.json", "")],
    ),
    ("collect", &[("collect --config bigbrotr.toml", "")]),
    ("census", &[("census --config bigbrotr.toml", "")]),
    ("serve", &[("serve --config bigbrotr.toml", "")]),
    ("maintain", &[("maintain --config bigbrotr.toml", "")]),
];

/// The command line of this process. Only one that prints a help or a usage line needs them, and the help of the whole
/// tree is most of the time of a short command: so that one is read again with `command`.
pub(crate) fn matches() -> Result<ArgMatches, clap::Error> {
    let plain = Cli::command().try_get_matches();
    plain.or_else(|_| command().try_get_matches())
}

/// The command tree with the help and the usage line of each command.
pub(crate) fn command() -> Command {
    // The `cli` service names its engines; a binary beside no installation has no schema to name.
    static VERSION: LazyLock<String> = LazyLock::new(|| {
        let engine = |name| std::env::var_os(name).is_some();
        long_version(engine("BIGBROTR_CLICKHOUSE_URL") || engine("BIGBROTR_POSTGRES_URL"))
    });
    of(env!("CARGO_PKG_VERSION")).version(VERSION.as_str())
}

/// `0.5.0 · schema ch 0014 pg 0009 · x86_64-linux-musl`: the version that relays see, in an installation the schema to
/// which `migrate` of this binary brings each engine, and the target of the build.
fn long_version(installed: bool) -> String {
    let mut parts = vec![bigbrotr_net::VERSION.to_owned()];
    if installed {
        let newest = |engine| list(engine).last().map_or(0, |m| m.version);
        parts.push(format!(
            "schema ch {:04} pg {:04}",
            newest(Engine::ClickHouse),
            newest(Engine::Postgres)
        ));
    }
    let libc = if cfg!(target_env = "musl") {
        "musl"
    } else {
        "gnu"
    };
    parts.push(format!(
        "{}-{}-{libc}",
        std::env::consts::ARCH,
        std::env::consts::OS
    ));
    parts.join(DOT)
}

/// The command tree of the release `version`, whose pages the first help names.
fn of(version: &str) -> Command {
    // clap knows the whole path and the global options of a command only in a tree that is built.
    let root = Cli::command();
    let mut built = root.clone();
    built.build();
    let global: Vec<Id> = root.get_arguments().map(|a| a.get_id().clone()).collect();
    with_help(root, &mut built, "", (version, &global))
}

/// `command` and every command under it; `built` is the same command in the built tree and `path` its words after
/// `bigbrotr`. `of`: the release, and the global options of the root.
fn with_help(command: Command, built: &mut Command, path: &str, of: (&str, &[Id])) -> Command {
    let usage = built.render_usage().to_string();
    let usage = usage.trim_start_matches("Usage: ").to_owned();
    let help = if path.is_empty() {
        first(built, &usage, of.0)
    } else {
        page(built, &usage, path, of.1)
    };
    let names: Vec<String> = built
        .get_subcommands()
        .map(|c| c.get_name().to_owned())
        .collect();
    let mut command = command.override_usage(usage).override_help(help);
    // `help`, which clap adds, is in the built tree alone.
    for name in names.iter().filter(|name| *name != "help") {
        if let Some(under) = built.find_subcommand_mut(name) {
            let path = format!("{path} {name}");
            command = command.mut_subcommand(name, |c| with_help(c, under, path.trim_start(), of));
        }
    }
    command
}

/// The help of `bigbrotr` itself: the groups in place of one long list.
fn first(root: &Command, usage: &str, version: &str) -> String {
    let mut s = format!("{ABOUT}\n\nUsage: {usage}\n\n");
    for (group, names) in GROUPS {
        let _ = writeln!(s, "{group}:");
        for path in names {
            let mut words = path.split(' ');
            let command = words.try_fold(root, |c, name| c.find_subcommand(name));
            let Some(command) = command.filter(|c| !c.is_hide_set()) else {
                continue;
            };
            // A group says what is in it; `status` is a command too.
            let mut says = Vec::new();
            if !command.is_subcommand_required_set() {
                says.push(about(command));
            }
            let under: Vec<&str> = listed(command)
                .map(Command::get_name)
                .filter(|name| !NOT_FIRST.contains(&&*format!("{path} {name}")))
                .collect();
            if !under.is_empty() {
                says.push(under.join(" | "));
            }
            row(&mut s, path, &says, 16);
        }
    }
    options(&mut s, "Global options", root.get_arguments(), 23);
    let docs = docs(version, "");
    let _ = write!(s, "\n{EXIT_CODES}\nDocs: {docs}\n");
    s
}

/// The commands under `command` that its help lists: not `help`, and not one that this build does not have.
fn listed(command: &Command) -> impl Iterator<Item = &Command> {
    command
        .get_subcommands()
        .filter(|c| !c.is_hide_set() && c.get_name() != "help")
}

fn page(command: &Command, usage: &str, path: &str, global: &[Id]) -> String {
    let mut s = String::new();
    for line in words(&about(command), WIDTH) {
        let _ = writeln!(s, "{line}");
    }
    let _ = writeln!(s, "\nUsage: {usage}");

    let commands: Vec<_> = listed(command).collect();
    if !commands.is_empty() {
        let at = column(commands.iter().map(|c| width(c.get_name())));
        let title = command.get_subcommand_help_heading();
        let _ = writeln!(s, "\n{}:", title.unwrap_or("Commands"));
        for command in commands {
            row(&mut s, command.get_name(), &[about(command)], at);
        }
    }

    let global = |arg: &Arg| arg.get_id() == "help" || global.contains(arg.get_id());
    let shown = || command.get_arguments().filter(|a| !a.is_hide_set());
    let at = column(shown().map(|a| width(&name(a))));
    options(
        &mut s,
        "Arguments",
        shown().filter(|a| a.is_positional()),
        at,
    );
    let own = shown().filter(|a| !a.is_positional() && !global(a));
    options(&mut s, "Options", own, at);
    options(&mut s, "Global options", shown().filter(|a| global(a)), at);
    if let Some(more) = command.get_after_help() {
        let _ = writeln!(s, "\n{more}");
    }
    examples(&mut s, path);
    s
}

/// The column of the texts beside names of these widths. A name that is wider than most has its text on the next line.
fn column(names: impl Iterator<Item = usize>) -> usize {
    names.filter(|w| *w <= 28).max().unwrap_or(0) + 4
}

/// One line of a list: `name`, then what it is, from the column `at` on.
fn row(s: &mut String, name: &str, says: &[String], at: usize) {
    let mut lines = says
        .iter()
        .flat_map(|text| words(text, WIDTH - at))
        .collect::<Vec<_>>()
        .into_iter();
    if width(name) + 4 > at {
        let _ = writeln!(s, "  {name}");
    } else {
        let line = format!(
            "  {}{}",
            pad(name, at - 2),
            lines.next().unwrap_or_default()
        );
        let _ = writeln!(s, "{}", line.trim_end());
    }
    for line in lines {
        let _ = writeln!(s, "{:at$}{line}", "");
    }
}

/// The arguments under the heading `title`, or nothing when there is none.
fn options<'a>(s: &mut String, title: &str, args: impl Iterator<Item = &'a Arg>, at: usize) {
    for (i, arg) in args.enumerate() {
        if i == 0 {
            let _ = writeln!(s, "\n{title}:");
        }
        row(s, &name(arg), &says(arg), at);
    }
}

/// `-c, --config <FILE>`; an argument with no letter keeps its place free.
fn name(arg: &Arg) -> String {
    match arg.get_short() {
        _ if arg.is_positional() => arg.to_string(),
        Some(letter) => format!("-{letter}, {arg}"),
        None => format!("    {arg}"),
    }
}

/// The text of an argument, then the values that it takes.
fn says(arg: &Arg) -> Vec<String> {
    let mut text = match arg.get_id().as_str() {
        // clap says on some of its own that `--help` has more, which holds for none here.
        "help" => "Print help".to_owned(),
        _ => arg.get_help().map(ToString::to_string).unwrap_or_default(),
    };
    if let Some(variable) = arg.get_env() {
        let _ = write!(text, " [env: {}]", variable.to_string_lossy());
    }
    let values = arg.get_possible_values();
    if !arg.get_action().takes_values() || arg.is_hide_possible_values_set() || values.is_empty() {
        return vec![text];
    }
    let of = |v: &clap::builder::PossibleValue| {
        let help = v.get_help().map(|help| format!("{}: {help}", v.get_name()));
        help.unwrap_or_else(|| v.get_name().to_owned())
    };
    let shown: Vec<_> = values.iter().filter(|v| !v.is_hide_set()).collect();
    if shown.iter().any(|v| v.get_help().is_some()) {
        return std::iter::once(text)
            .chain(shown.iter().map(|v| of(v)))
            .collect();
    }
    let names: Vec<_> = shown.iter().map(|v| v.get_name()).collect();
    let _ = write!(text, " [{}]", names.join(", "));
    vec![text]
}

fn about(command: &Command) -> String {
    command
        .get_about()
        .map(ToString::to_string)
        .unwrap_or_default()
}

/// The examples of the command `path`, each with what it is for.
fn examples_of(path: &str) -> Vec<(String, &'static str)> {
    let question = QUESTIONS
        .iter()
        .find(|of| format!("stats {}", of.name) == path);
    if let Some(question) = question {
        return vec![(format!("{path} {}", question.example), "")];
    }
    let examples = EXAMPLES.iter().filter(|(of, _)| *of == path);
    let examples = examples.flat_map(|(_, examples)| *examples);
    examples
        .map(|(command, says)| ((*command).to_owned(), *says))
        .collect()
}

fn examples(s: &mut String, path: &str) {
    let examples = examples_of(path);
    if examples.is_empty() {
        return;
    }
    let _ = writeln!(s, "\nExamples:");
    let lines: Vec<_> = examples
        .iter()
        .map(|(command, says)| (format!("bigbrotr {command}"), says))
        .collect();
    let longest = lines.iter().map(|(_, says)| width(says)).max().unwrap_or(0);
    let beside = lines
        .iter()
        .filter(|(_, says)| !says.is_empty())
        .map(|(command, _)| width(command))
        .filter(|w| 5 + w + longest <= WIDTH);
    let at = beside.max().map_or(0, |w| w + 5);
    for (command, says) in &lines {
        if says.is_empty() {
            let _ = writeln!(s, "  {command}");
        } else if width(command) + 5 <= at {
            let _ = writeln!(s, "  {}{says}", pad(command, at - 2));
        } else {
            let _ = writeln!(s, "  {command}\n{:at$}{says}", "");
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used)]

    use std::collections::BTreeSet;
    use std::path::Path;
    use std::sync::LazyLock;

    use clap::{ArgMatches, Command, FromArgMatches};

    use super::{EXAMPLES, NOT_FIRST, examples_of, listed, of};
    use crate::cli::Cli;
    use crate::render::screens::Reference;

    /// The command tree of the release 0.5.0, made once: a test reads the help of each of its commands.
    static TREE: LazyLock<Command> = LazyLock::new(|| of("0.5.0"));

    /// The help of `path` in the release 0.5.0.
    fn help(path: &str) -> String {
        let command = path
            .split_whitespace()
            .fold(&*TREE, |c, name| c.find_subcommand(name).unwrap());
        command.clone().render_long_help().to_string()
    }

    /// The screens of the help: the first one, a group, a command with parts and one with many options.
    pub(crate) fn references() -> Vec<Reference> {
        let screen = |name, path: &'static str| {
            let typed = format!("bigbrotr {path} --help").replace("  ", " ");
            Reference::fixed(name, typed, move |_| help(path))
        };
        vec![
            screen("help/bigbrotr", ""),
            screen("help/init", "init"),
            screen("help/relay", "relay"),
            screen("help/relay-list", "relay list"),
            screen("help/status", "status"),
        ]
    }

    /// Every command that a help lists, by its words after `bigbrotr`.
    fn every(command: &Command, path: &str, found: &mut Vec<(String, Command)>) {
        for under in listed(command) {
            let path = format!("{path} {}", under.get_name())
                .trim_start()
                .to_owned();
            found.push((path.clone(), under.clone()));
            every(under, &path, found);
        }
    }

    fn commands() -> Vec<(String, Command)> {
        let mut found = Vec::new();
        every(&TREE, "", &mut found);
        assert!(found.len() > 40, "{}", found.len());
        found
    }

    fn parse(line: &[String]) -> Result<ArgMatches, clap::Error> {
        static BINARY: LazyLock<Command> = LazyLock::new(super::command);
        BINARY.clone().try_get_matches_from(line)
    }

    /// The words of a command line as a shell reads them, up to the first pipe or the file of its output.
    pub(crate) fn shell(line: &str) -> Vec<String> {
        let (mut words, mut quoted) = (vec![String::new()], false);
        let own = line.split(" | ").next().unwrap();
        for c in own.split(" > ").next().unwrap().chars() {
            match c {
                '\'' => quoted = !quoted,
                ' ' if !quoted => words.push(String::new()),
                c => words.last_mut().unwrap().push(c),
            }
        }
        assert!(!quoted, "{line}");
        words
    }

    /// The commands of the lines `  name  text` of `text`.
    fn names(text: &str) -> Vec<String> {
        let lines = text.lines().filter_map(|l| l.strip_prefix("  "));
        let names = lines.filter(|l| l.starts_with(|c: char| c.is_ascii_lowercase()));
        names
            .map(|l| l.split_whitespace().next().unwrap().to_owned())
            .collect()
    }

    // Property: the first help has each command of this build but those of `NOT_FIRST`, and together they are the commands
    // of the table of docs/spec/cli.md#command-tree. Source of truth: that table, read as text.
    #[test]
    fn root_matches_spec() {
        let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/spec/cli.md");
        let page = std::fs::read_to_string(page).unwrap();
        let at = |mark: &str| page.find(mark).unwrap_or_else(|| panic!("no {mark}"));
        let tree = &page[at("<a id=\"command-tree\"></a>")..at("<a id=\"exit-codes\"></a>")];
        let rows = tree.lines().filter(|l| l.starts_with("| `"));
        let table: BTreeSet<String> = rows
            .flat_map(|row| {
                row.split(" | ")
                    .next()
                    .unwrap()
                    .split('`')
                    .skip(1)
                    .step_by(2)
            })
            .map(|command| command.split_whitespace().next().unwrap().to_owned())
            // `· --kinds` of a row is one more form of its command.
            .filter(|word| !word.starts_with('-'))
            .collect();

        let first = help("");
        let (shown, _) = first.split_once("\nGlobal options:\n").unwrap();
        // `config` has a line for each of its commands.
        let mut now: BTreeSet<String> = names(shown).into_iter().collect();
        for path in NOT_FIRST {
            match path.split_once(' ') {
                Some((_, under)) => assert!(!shown.contains(&format!("| {under}")), "{shown}"),
                None => assert!(now.insert(path.to_owned()), "{path} is in the first help"),
            }
        }
        let here = listed(&TREE).map(|c| c.get_name().to_owned());
        assert_eq!(now, here.collect::<BTreeSet<_>>());
        assert_eq!(now, table);
    }

    // Property: each command that runs has one to three examples (`init`, whose flags are its questions, up to five), and
    // each is a line of that command that the binary takes. Source of truth: docs/spec/cli.md#command-tree, and the
    // parser of the binary.
    #[test]
    fn examples_parse() {
        let mut have: BTreeSet<&str> = EXAMPLES.iter().map(|(path, _)| *path).collect();
        assert_eq!(have.len(), EXAMPLES.len(), "a command twice");
        for (path, command) in commands() {
            if command.is_subcommand_required_set() {
                continue;
            }
            have.remove(path.as_str());
            let examples = examples_of(&path);
            let most = if path == "init" { 5 } else { 3 };
            assert!((1..=most).contains(&examples.len()), "{path}");
            let help = help(&path);
            let (_, shown) = help.split_once("\nExamples:\n").unwrap();
            for (example, _) in &examples {
                assert!(shown.contains(&format!("  bigbrotr {example}")), "{shown}");
                assert!(
                    format!("{example} ").starts_with(&format!("{path} ")),
                    "{example}"
                );
                let line = shell(&format!("bigbrotr {example}"));
                let read = parse(&line).and_then(|m| Cli::from_arg_matches(&m));
                assert!(read.is_ok(), "{example}: {}", read.unwrap_err());
            }
        }
        assert!(have.is_empty(), "examples of no command: {have:?}");
    }

    // Property: every help fits 80 columns, names no file of the repository, and has the options of its command before
    // the global ones, which stand under their own heading and nowhere else; a usage error prints the usage line of the
    // help, with no option in it. Source of truth: docs/spec/cli.md#command-tree and #rules.
    #[test]
    fn global_options_apart() {
        let global = [
            "--config",
            "--json",
            "--quiet",
            "--verbose",
            "--color",
            "--help",
        ];
        let commands = commands();
        for path in commands.iter().map(|(path, _)| path.as_str()).chain([""]) {
            let help = help(path);
            for line in help.lines() {
                assert!(crate::render::screen::width(line) <= 80, "{path}: {line}");
            }
            for path_of_file in ["docs/spec", ".md#", "crates/"] {
                assert!(!help.contains(path_of_file), "{path}: {help}");
            }
            let (own, rest) = help.split_once("\nGlobal options:\n").unwrap();
            for option in global {
                assert!(rest.contains(option), "{path} lacks {option}");
                let listed = |l: &str| l.starts_with("  ") && l.trim_start().starts_with(option);
                assert!(!own.lines().any(listed), "{path}: {option} among its own");
            }
            assert!(
                !rest.contains("\nOptions:"),
                "{path}: its own options after them"
            );
        }
        let line = ["bigbrotr", "relay", "block"].map(str::to_owned);
        let wrong = parse(&line).unwrap_err().to_string();
        let usage = "Usage: bigbrotr relay block [OPTIONS] <RELAY>\n";
        assert!(wrong.contains(usage), "{wrong}");
        assert!(help("relay block").contains(usage));
    }

    // Property: `completions --help` has the line that installs the script of each shell. Source of truth:
    // docs/spec/cli.md#short-commands, and the folders that bash-completion, zsh and fish read.
    #[test]
    fn completions_install_lines() {
        let help = help("completions").replace("\\\n          ", "");
        for line in [
            "bigbrotr completions bash > ~/.local/share/bash-completion/completions/bigbrotr\n",
            "bigbrotr completions zsh > ~/.zfunc/_bigbrotr\n",
            "bigbrotr completions fish > ~/.config/fish/completions/bigbrotr.fish\n",
        ] {
            assert!(help.contains(line), "{help}");
        }
    }
}
