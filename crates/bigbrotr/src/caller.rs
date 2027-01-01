//! `./bigbrotr` on the host (docs/spec/deploy.md#wrapper): what it tells this program about its caller, and the
//! commands that it runs in the service `reader`, which stays up (docs/spec/deploy.md#reader-service). That container
//! gets no terminal: with one, the end of the caller is nothing that this program sees. So the wrapper names the
//! streams that are a terminal, and gives a stdin that stays open as long as the caller is there.

use std::borrow::Cow;
use std::fs::File;
use std::io::{IsTerminal, Read};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use bigbrotr_core::shell_word;
use bigbrotr_store::applied::Installed;
use clap::CommandFactory;
use tokio::signal::unix::{SignalKind, signal};

use crate::cli::{Cli, Failure, Out};

/// Set by the wrapper for a command in the service `reader`: the streams that are a terminal, of `1` and `2`.
const TERMINALS: &str = "BIGBROTR_TERMINALS";
/// How the person called the wrapper: `bigbrotr`, `./bigbrotr` or a path.
const NAME: &str = "BIGBROTR_NAME";
/// Set by the wrapper for `doctor`: what `docker compose version --short` prints on the host.
const COMPOSE: &str = "BIGBROTR_COMPOSE";
/// In the service `reader`: the hash of each role and engine, from the install folder that it does not see.
pub(crate) const ROLE_HASHES: &str = "BIGBROTR_ROLES";

/// The commands of a container of their own, by what the service `reader` does not have for them. Every other word runs
/// in `reader`: a read, and one that is no command, which has its answer at once and can write nothing.
pub(crate) const OWN: [(&str, &[&str]); 4] = [
    (
        "the right to write",
        &[
            "import",
            "migrate",
            "prune",
            "rebuild",
            "reconcile",
            "relay add",
            "relay alias",
            "relay block",
            "relay check",
            "relay discover",
            "relay sync",
            "relay unblock",
            "restore",
            "scrub",
        ],
    ),
    (
        "a secret",
        &[
            "backup list",
            "backup run",
            "backup verify",
            "doctor",
            "key import",
            "key new",
            "key show",
            "notify test",
            "open",
            "token list",
            "token new",
            "token remove",
        ],
    ),
    (
        "the install folder",
        &["config check", "config env", "export", "init", "upgrade"],
    ),
    (
        "nothing: Compose runs it",
        &["census", "collect", "maintain", "serve", "wait"],
    ),
];
/// The options with which a read needs a container of its own: a file of the install folder; a command that runs
/// until Ctrl-C; and `rank --from`, which reads the whole graph into its memory, up to the share that `serve` has for it,
/// more than the service `reader` has.
pub(crate) const NOT_WITH: [&str; 5] = ["-c", "--config", "--from", "--out", "--watch"];

/// The longest read: the most that a statement of the ClickHouse user `reader` can ask for (`max_execution_time`).
const LONGEST: Duration = Duration::from_secs(3600);

/// The reads that run at one time in the service `reader` (start value); the others wait for their turn. ClickHouse takes
/// 4 statements at once from this user on the smallest machine, and each read opens sessions of PostgreSQL that its part
/// of the memory does not hold for many at once.
const AT_ONCE: usize = 2;
/// The longest wait for a turn: after it a read runs beside the long ones that hold every place.
const TURN: Duration = Duration::from_secs(10);

fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// The wrapper runs this command: it goes on after an upgrade with the `config env` of the new release.
pub(crate) fn is_wrapper() -> bool {
    std::env::var_os(NAME).is_some()
}

/// The Compose plugin of the host, for `doctor`; `None` with no wrapper.
pub(crate) fn compose() -> Option<String> {
    variable(COMPOSE)
}

/// The wrapper runs this command in the service `reader`.
fn is_in_reader() -> bool {
    std::env::var_os(TERMINALS).is_some()
}

/// The command as it was typed: the steps after a stop or a refusal name it. A word that is no UTF-8 has no text to name.
pub(crate) fn typed() -> Result<String, Failure> {
    let mut line = "bigbrotr".to_owned();
    for word in std::env::args_os().skip(1) {
        let Some(word) = word.to_str() else {
            return Err(Failure::usage(
                format!("{} is not UTF-8", word.display()),
                "a command names its files in UTF-8".to_owned(),
                vec![
                    "give the file or the folder a name in UTF-8, and run the command again"
                        .to_owned(),
                ],
            ));
        };
        line.push(' ');
        line.push_str(&shell_word(word));
    }
    Ok(line)
}

pub(crate) fn stdout_is_terminal() -> bool {
    std::io::stdout().is_terminal() || of_caller('1')
}

pub(crate) fn stderr_is_terminal() -> bool {
    std::io::stderr().is_terminal() || of_caller('2')
}

fn of_caller(stream: char) -> bool {
    variable(TERMINALS).is_some_and(|streams| streams.contains(stream))
}

/// In the service `reader`: ends this process when its caller is gone, which closes stdin, and after `LONGEST`. Nothing
/// is lost: these commands write nothing.
pub(crate) fn follow() {
    if !is_in_reader() {
        return;
    }
    std::thread::spawn(|| {
        let mut stdin = std::io::stdin();
        while stdin.read(&mut [0; 64]).is_ok_and(|n| n > 0) {}
        std::process::exit(130)
    });
    std::thread::spawn(|| {
        std::thread::sleep(LONGEST);
        eprintln!("error: no whole answer in {} s", LONGEST.as_secs());
        std::process::exit(1)
    });
    turn();
}

/// Waits for one of the `AT_ONCE` places: a lock on a file of `/tmp`, which the kernel ends with this process.
fn turn() {
    let start = Instant::now();
    while start.elapsed() < TURN {
        for place in 0..AT_ONCE {
            let Ok(file) = File::create(std::env::temp_dir().join(format!("read.{place}"))) else {
                return;
            };
            if file.try_lock().is_ok() {
                std::mem::forget(file);
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `bigbrotr wait`, the program of the service `reader`: it holds the container open until SIGTERM.
pub(crate) fn wait(out: &Out) -> Result<u8, Failure> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build();
    let stopped = runtime.and_then(|runtime| {
        runtime.block_on(async {
            let mut term = signal(SignalKind::terminate())?;
            out.role("reader");
            tokio::select! {
                _ = term.recv() => Ok(0),
                done = tokio::signal::ctrl_c() => done.map(|()| 130),
            }
        })
    });
    stopped.map_err(|e| Failure::internal("this program cannot wait".into(), e.to_string()))
}

/// What the service `reader` knows of the install folder: the hash of each role and engine. The files are those of the
/// last `config env`, else the wrapper gives the command a container of its own. `None`: not that service.
pub(crate) fn installed() -> Option<Installed> {
    if !is_in_reader() {
        return None;
    }
    let roles = variable(ROLE_HASHES)?;
    let of = |role: &str| {
        let mut words = roles.split(' ');
        let hash = words.find_map(|word| word.strip_prefix(role)?.strip_prefix(':'));
        hash.unwrap_or_default().to_owned()
    };
    Some(Installed {
        collect: of("collect"),
        census: of("census"),
        serve: of("serve"),
        maintain: of("maintain"),
        clickhouse: of("clickhouse"),
        postgres: of("postgres"),
        current: true,
    })
}

/// `text` with the name that the person typed in each command of this program.
pub(crate) fn named(text: &str) -> Cow<'_, str> {
    static TYPED: LazyLock<Option<String>> =
        LazyLock::new(|| Some(shell_word(&variable(NAME)?).into_owned()));
    #[cfg(test)]
    if let Some(name) = TEST_NAME.get() {
        return with_name(text, name);
    }
    match &*TYPED {
        Some(name) => with_name(text, name),
        None => Cow::Borrowed(text),
    }
}

#[cfg(test)]
thread_local! {
    /// The name that a test of the texts gives instead.
    pub(crate) static TEST_NAME: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

/// The name of the program in a command.
const PROGRAM: &str = "bigbrotr";

/// `text` with `name` in the place of `PROGRAM` where a command of it starts: the word stands alone, and an option or a
/// command that a person types comes after it. So a path, a version, a file name and a role stay as they are.
fn with_name<'a>(text: &'a str, name: &str) -> Cow<'a, str> {
    static COMMANDS: LazyLock<Vec<String>> = LazyLock::new(|| {
        let of_compose = ["collect", "census", "serve", "maintain", "wait"];
        let all = Cli::command();
        let names = all.get_subcommands().map(|c| c.get_name().to_owned());
        names.filter(|n| !of_compose.contains(&&**n)).collect()
    });
    if name == PROGRAM || !text.contains(PROGRAM) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(PROGRAM) {
        let (before, after) = (&rest[..at], &rest[at + PROGRAM.len()..]);
        let last = before.chars().next_back().or(out.chars().next_back());
        let alone = last.is_none_or(|c| !c.is_alphanumeric() && !"-_./".contains(c));
        // The value of an option is a name, as that of a database.
        let option = before.trim_end().rsplit(char::is_whitespace).next();
        let of_option = option.is_some_and(|word| word.len() > 1 && word.starts_with('-'));
        let next = after.strip_prefix(' ').unwrap_or_default();
        let word = next.split(|c: char| !c.is_ascii_alphanumeric() && c != '-');
        let word = word.into_iter().next().unwrap_or_default();
        let types = word.starts_with('-') || COMMANDS.iter().any(|c| c == word);
        out.push_str(before);
        out.push_str(if alone && !of_option && types {
            name
        } else {
            PROGRAM
        });
        rest = after;
    }
    out.push_str(rest);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: each command of this program in a text has the name that the person typed, and nothing else changes: not
    // a path, a version, a file, a role that Compose runs, or a command that has a name already. Source of truth:
    // docs/spec/cli.md#grammar ("One command form"), the texts written here.
    #[test]
    fn a_command_has_the_name_that_was_typed() {
        for (text, want) in [
            ("bigbrotr status", "./b status"),
            (
                "bigbrotr config env && docker compose up -d",
                "./b config env && docker compose up -d",
            ),
            (
                "in \"bigbrotr doctor --full\", then bigbrotr --help.",
                "in \"./b doctor --full\", then ./b --help.",
            ),
            (
                "sudo -u '#1000' bigbrotr config env",
                "sudo -u '#1000' ./b config env",
            ),
        ] {
            assert_eq!(with_name(text, "./b"), want);
            assert_eq!(with_name(want, "./b"), want);
            assert_eq!(with_name(text, PROGRAM), text);
        }
        for same in [
            "bigbrotr",
            "bigbrotr 0.1.0",
            "bigbrotr.toml",
            "bigbrotr has another version",
            "bigbrotr collect holds the lock",
            "./bigbrotr status",
            "ghcr.io/bigbrotr/bigbrotr:0.1.0 -c bigbrotr.toml config env",
            "/usr/bin/bigbrotr status",
            "my-bigbrotr status",
            "clickhouse client --user reader --database bigbrotr --ask-password",
        ] {
            assert_eq!(with_name(same, "./b"), same);
        }
        // A name after a word of the last piece keeps its place.
        assert_eq!(
            with_name("bigbrotrbigbrotr status", "x"),
            "bigbrotrbigbrotr status"
        );
    }

    /// The commands that write nothing, need no file of the install folder but `bigbrotr.toml`, and log in as the readers
    /// of the two engines. A new command is a word here or in `OWN`.
    const READS: [&str; 29] = [
        "changes",
        "compare",
        "completions",
        "coverage",
        "data",
        "event",
        "events",
        "groups-of-relays",
        "guide",
        "health",
        "installation",
        "kind",
        "kinds",
        "overview",
        "pubkey",
        "pubkeys",
        "rank",
        "relay list",
        "relay normalize",
        "relay show",
        "relays",
        "schema",
        "search",
        "sql",
        "statistic",
        "statistics",
        "status",
        "tag",
        "tags",
    ];

    // Property: each command has its place: it is a read, which the service `reader` can run, or it is in `OWN` with what
    // it needs more. Source of truth: the command tree, and that list.
    #[test]
    fn each_command_has_its_place() {
        fn leaves(command: &clap::Command, path: &str, all: &mut Vec<String>) {
            for sub in command.get_subcommands().filter(|c| c.get_name() != "help") {
                let path = format!("{path}{}", sub.get_name());
                if sub.has_subcommands() && !READS.contains(&&*path) {
                    leaves(sub, &format!("{path} "), all);
                } else {
                    all.push(path);
                }
            }
        }
        let mut all = Vec::new();
        leaves(&Cli::command(), "", &mut all);
        all.sort();
        let mut placed: Vec<&str> = READS
            .into_iter()
            .chain(OWN.iter().flat_map(|(_, all)| *all).copied())
            .collect();
        placed.sort_unstable();
        assert_eq!(all, placed);
    }
}
