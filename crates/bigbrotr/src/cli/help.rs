//! The help of every command (docs/spec/cli.md#command-tree): at most 80 columns, what the command does, its own
//! arguments first, the global options apart, then its examples. The words are those of the command tree in the code; the
//! groups of the first help and the examples are the two tables here.

use std::fmt::Write as _;
use std::sync::LazyLock;

use bigbrotr_store::Engine;
use bigbrotr_store::migrations::list;
use clap::{Arg, ArgMatches, Command, CommandFactory, Id};

use super::Cli;
use super::{Failure, Out, Shell};
use crate::render::form::DOT;
use crate::render::screen::{WIDTH, pad, width, words};
use crate::site::docs;

/// What the program is, in the two lines of the first help.
pub(super) const ABOUT: &str =
    "Discover, monitor and archive the Nostr network on your own machine,
with the relays where each event was found.";

/// The commands of the first help, in the order in which a person meets them.
const GROUPS: [(&str, &[&str]); 8] = [
    (
        "Start",
        &["init", "installation", "status", "login-link", "doctor"],
    ),
    (
        "Settings",
        &[
            "settings",
            "apply",
            "keep",
            "key",
            "token",
            "notify",
            "completions",
        ],
    ),
    ("Relays", &["relay"]),
    (
        "Read (read-only ClickHouse user)",
        &[
            "overview",
            "changes",
            "relays",
            "compare",
            "groups-of-relays",
            "event",
            "events",
            "pubkeys",
            "pubkey",
            "kinds",
            "kind",
            "tags",
            "tag",
            "search",
            "statistics",
            "statistic",
            "coverage",
            "rank",
            "sql",
            "data",
        ],
    ),
    ("Data in and out", &["export", "import"]),
    ("Care", &["backup", "restore", "upgrade", "prune"]),
    ("Reference", &["guide", "schema"]),
    (
        "Roles (Compose runs them, one per service)",
        &["collect", "census", "serve", "maintain"],
    ),
];

/// What the first help does not have: the healthcheck of Docker, and the commands that another text names when they are
/// the way forward.
const NOT_FIRST: [&str; 6] = [
    "wait",
    "health",
    "migrate",
    "rebuild",
    "relay check",
    "relay sync",
];

/// The options of a place that print one part of its page.
pub(crate) const PARTS: &str = "One part of it alone";

const EXIT_CODES: &str = "Exit codes: 0 ok · 1 runtime error · 2 usage or configuration
            3 a check found a problem · 4 not found · 130 interrupted";

/// The examples of each command that runs, each with what it is for.
const EXAMPLES: &[(&str, &[(&str, &str)])] = &[
    (
        "init",
        &[
            ("init", "two questions"),
            ("init --yes", "every default"),
            (
                "init --relays 20 --keep new",
                "a trial: 20 relays, from now on",
            ),
            (
                "init --relay wss://relay.example.com",
                "only your own relay",
            ),
            ("init --yes --set serve.port=7071", "any setting"),
        ],
    ),
    (
        "settings",
        &[
            ("settings", "what it is set to, and what that takes"),
            ("settings keep", "what the settings of a table do"),
            ("settings --all", "every setting"),
        ],
    ),
    (
        "apply",
        &[
            ("apply", "use a change of bigbrotr.toml"),
            ("apply --no-start", "write the files only"),
        ],
    ),
    (
        "keep",
        &[
            ("keep", "what would go, and the question"),
            ("keep --confirm=1a2b3c4d", "yes, in a script"),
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
    ("status history", &[("status history", "")]),
    ("status relays", &[("status relays", "")]),
    ("status census", &[("status census", "")]),
    ("status disk", &[("status disk", "")]),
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
    ("key", &[("key", "")]),
    (
        "key new",
        &[
            ("key new identity", ""),
            ("key new probe", "for [census] write_probe = true"),
        ],
    ),
    ("key import", &[("key import identity old-key.txt", "")]),
    ("notify", &[("notify", "")]),
    (
        "login-link",
        &[
            ("login-link", ""),
            (
                "login-link --token phone",
                "another token of the tokens file",
            ),
        ],
    ),
    ("token", &[("token", "")]),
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
    ("token remove", &[("token remove phone", "")]),
    ("completions", &[("completions bash", "")]),
    (
        "relays",
        &[
            ("relays --now online --kind 30023", ""),
            ("relays --csv --all", "every relay, as a file"),
        ],
    ),
    (
        "relay",
        &[
            ("relay nos.lol", ""),
            ("relay nos.lol --checks", "its checks alone"),
            ("relay nos.lol --json", "as /v1/relay/nos.lol"),
        ],
    ),
    (
        "installation",
        &[
            ("installation", "how it is, and what to do"),
            ("installation --watch", "again every 2 s"),
        ],
    ),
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
            ("relay show nos.lol --readings", ""),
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
            ("event note1… --relays --state not_found", "who lacks it"),
            (
                "event note1… --signed",
                "the signed event, for another client",
            ),
        ],
    ),
    (
        "events",
        &[
            (
                "events --author npub1… --kind 1",
                "the newest notes of a pubkey",
            ),
            (
                "events --tag t=ferry --since 30d --by day",
                "how many, day by day",
            ),
            ("events --follow --json", "the events that come, one a line"),
        ],
    ),
    (
        "kinds",
        &[
            ("kinds", ""),
            ("kinds --csv --all", "every kind, as a file"),
        ],
    ),
    ("kind", &[("kind 7", ""), ("kind 7 --relays", "who has it")]),
    (
        "pubkeys",
        &[
            ("pubkeys", "by rank"),
            ("pubkeys --rank 1000 --csv --all", "as a file"),
        ],
    ),
    (
        "pubkey",
        &[
            ("pubkey npub1…", ""),
            ("pubkey npub1… --followers", "who follows it"),
        ],
    ),
    ("tags", &[("tags", "")]),
    (
        "tag",
        &[
            ("tag t", "one name"),
            ("tag t nostr --relays", "one hashtag, and who has it"),
        ],
    ),
    (
        "search",
        &[
            ("search nos.lol", "a name, an id, an address, a URL"),
            ("search harbour lamp", "words"),
        ],
    ),
    ("overview", &[("overview", "")]),
    ("changes", &[("changes", "the last week")]),
    (
        "compare",
        &[("compare nos.lol relay.example", "side by side")],
    ),
    (
        "groups-of-relays",
        &[("groups-of-relays --countries", "one sort alone")],
    ),
    ("statistics", &[("statistics", "the word of each")]),
    (
        "statistic",
        &[
            ("statistic events", ""),
            ("statistic events-in-common --pairs", "one part alone"),
        ],
    ),
    (
        "guide",
        &[("guide --checks", "what a check of a relay asks")],
    ),
    ("data", &[("data --tables", "the tables of sql")]),
    (
        "coverage",
        &[
            ("coverage", "each relay"),
            ("coverage --by month --since 2026-01", ""),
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
        "sql",
        &[
            ("sql", "opens the ClickHouse client"),
            ("sql 'SHOW TABLES FROM bb'", ""),
            (
                "sql 'SELECT kind, count() FROM bb.events GROUP BY kind' --dry-run",
                "",
            ),
        ],
    ),
    (
        "export",
        &[
            (
                "export --kind 1 --since 30d > notes.jsonl",
                "signed events, one on a line",
            ),
            ("export --to data", "every table as Parquet, by month"),
        ],
    ),
    (
        "import",
        &[
            ("import events.jsonl.zst", ""),
            ("import - --name old-relay", "from standard input"),
        ],
    ),
    ("backup", &[("backup", "")]),
    (
        "backup now",
        &[
            ("backup now", ""),
            ("backup now --all", "everything anew, as at a new target"),
        ],
    ),
    ("backup check", &[("backup check", "")]),
    (
        "restore",
        &[
            (
                "restore",
                "the newest night of this target, after a question",
            ),
            ("restore --to 2026-12-20", "an earlier one"),
            ("restore s3://bucket/attic", "what another target has"),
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
    ("rebuild", &[("rebuild ids", "")]),
    (
        "schema json",
        &[
            ("schema json", "the name of every document"),
            ("schema json status", ""),
        ],
    ),
    ("schema metrics", &[("schema metrics", "")]),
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

/// `bigbrotr completions <shell>`: the completion script on stdout, from the command tree of this binary.
pub(crate) fn completions(shell: Shell, out: &Out) -> Result<u8, Failure> {
    use clap_complete::Shell as Of;
    let shell = match shell {
        Shell::Bash => Of::Bash,
        Shell::Zsh => Of::Zsh,
        Shell::Fish => Of::Fish,
    };
    let mut script = Vec::new();
    clap_complete::generate(shell, &mut command(), "bigbrotr", &mut script);
    let script = String::from_utf8(script).map_err(|e| {
        Failure::internal("the completion script is not text".into(), e.to_string())
    })?;
    Ok(out.raw(&script))
}

/// The command tree with the help and the usage line of each command.
pub(crate) fn command() -> Command {
    // The `cli` service names its engines; a binary beside no installation has no schema to name.
    static VERSION: LazyLock<String> = LazyLock::new(|| long_version(is_installed()));
    of(env!("CARGO_PKG_VERSION")).version(VERSION.as_str())
}

/// Whether this process runs in an installation, which names its engines.
fn is_installed() -> bool {
    let names = ["BIGBROTR_CLICKHOUSE_URL", "BIGBROTR_POSTGRES_URL"];
    names.iter().any(|name| std::env::var_os(name).is_some())
}

/// With what a person begins: in an installation, and where there is none yet.
const BEGIN: &[(&str, &str)] = &[
    ("installation", "how it is, and what to do"),
    ("overview", "what the record has"),
    ("search WORDS", "an event, a pubkey, a relay, or a text"),
    ("login-link", "the same pages in your browser"),
];
const BEGIN_NEW: &[(&str, &str)] = &[
    ("init", "make an installation in this folder"),
    ("init --relays 20 --keep new", "a small one, to try it"),
];

/// What `bigbrotr` with no word says.
pub(crate) fn begin() -> String {
    begin_in(is_installed())
}

fn begin_in(installed: bool) -> String {
    let version = bigbrotr_net::VERSION;
    let mut s = match installed {
        true => format!("BigBrotr {version} is installed here.\n\nBegin with:\n"),
        false => {
            format!("BigBrotr {version}. {ABOUT}\n\nThere is no installation here. Begin with:\n")
        }
    };
    commands(&mut s, if installed { BEGIN } else { BEGIN_NEW });
    s + "\nAll commands: bigbrotr --help\n"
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
    let at = column(
        shown()
            .filter(|a| a.get_help_heading().is_none())
            .map(|a| width(&name(a))),
    );
    options(
        &mut s,
        "Arguments",
        shown().filter(|a| a.is_positional()),
        at,
    );
    // a place has as many as its page has sections, and each says itself what it is
    let is_part = |a: &Arg| a.get_help_heading() == Some(PARTS);
    let own = shown().filter(|a| !a.is_positional() && !global(a) && !is_part(a));
    options(&mut s, "Options", own, at);
    let parts: Vec<String> = shown()
        .filter(|a| is_part(a))
        .map(ToString::to_string)
        .collect();
    if !parts.is_empty() {
        let _ = writeln!(s, "\n{PARTS}:");
        for line in words(&parts.join(" "), WIDTH - 2) {
            let _ = writeln!(s, "  {line}");
        }
    }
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

fn examples(s: &mut String, path: &str) {
    let Some((_, examples)) = EXAMPLES.iter().find(|(of, _)| *of == path) else {
        return;
    };
    let _ = writeln!(s, "\nExamples:");
    commands(s, examples);
}

/// Each command with what it is for, beside it where there is room.
fn commands(s: &mut String, commands: &[(&str, &str)]) {
    let lines: Vec<_> = commands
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
    use std::sync::LazyLock;

    use clap::{ArgMatches, Command, FromArgMatches};

    use super::{EXAMPLES, NOT_FIRST, listed, of};
    use crate::cli::Cli;

    /// The command tree of the release 0.5.0, made once: a test reads the help of each of its commands.
    static TREE: LazyLock<Command> = LazyLock::new(|| of("0.5.0"));

    /// The help of `path` in the release 0.5.0.
    fn help(path: &str) -> String {
        let command = path
            .split_whitespace()
            .fold(&*TREE, |c, name| c.find_subcommand(name).unwrap());
        command.clone().render_long_help().to_string()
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

    // Property: the first help has each command of this build but those of `NOT_FIRST`. Source of truth: the command tree.
    #[test]
    fn the_first_help_has_each_command() {
        let first = help("");
        let (shown, _) = first.split_once("\nGlobal options:\n").unwrap();
        // `config` has a line for each of its commands.
        let mut now: BTreeSet<String> = names(shown).into_iter().collect();
        for path in NOT_FIRST {
            match path.split_once(' ') {
                Some((of, under)) => {
                    let (_, rows) = shown.split_once(&format!("\n  {of} ")).unwrap();
                    let row = rows.lines().enumerate();
                    let mut row = row.take_while(|(n, l)| *n == 0 || l.starts_with("    "));
                    assert!(row.all(|(_, l)| !l.contains(under)), "{shown}");
                }
                None => assert!(now.insert(path.to_owned()), "{path} is in the first help"),
            }
        }
        let here = listed(&TREE).map(|c| c.get_name().to_owned());
        assert_eq!(now, here.collect::<BTreeSet<_>>());
    }

    // Property: the program alone says with what to begin, and each of these commands runs.
    #[test]
    fn the_program_alone_says_with_what_to_begin() {
        for (installed, first) in [(true, "installation"), (false, "init")] {
            let text = super::begin_in(installed);
            let begin = text.lines().filter_map(|l| l.strip_prefix("  bigbrotr "));
            let begin: Vec<&str> = begin.filter_map(|l| l.split("  ").next()).collect();
            assert_eq!(begin.first(), Some(&first), "{text}");
            for command in begin {
                parse(&shell(&format!("bigbrotr {command}"))).unwrap();
            }
        }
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
            assert!(have.remove(path.as_str()), "{path} has no example");
            let (_, examples) = EXAMPLES.iter().find(|(of, _)| *of == path).unwrap();
            let most = if path == "init" { 5 } else { 3 };
            assert!((1..=most).contains(&examples.len()), "{path}");
            let help = help(&path);
            let (_, shown) = help.split_once("\nExamples:\n").unwrap();
            for (example, _) in *examples {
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
                // `--jsonl` is another option than `--json`
                let is_it = |rest: &str| !rest.starts_with(char::is_alphanumeric);
                let of_line = |l: &str| l.trim_start().strip_prefix(option).is_some_and(is_it);
                let listed = |l: &str| l.starts_with("  ") && of_line(l);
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
