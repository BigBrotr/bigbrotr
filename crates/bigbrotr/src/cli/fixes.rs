//! Every command that a text of this program tells the person to run is one that runs: of this binary, by its own
//! command tree, or of Docker Compose.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use clap::CommandFactory;
use clap::error::ErrorKind;

use super::Cli;
use crate::alerts;
use crate::status::tests::firing;

/// What a placeholder of a command can stand for.
const VALUES: [&str; 15] = [
    "collect",
    "postgres",
    "0.5.0",
    "wss://relay.example.org",
    "2025-01",
    "a095f20f9395650cf9380b8edb224a6b248a1e924e8fd0ae2e1a9492a3305f18",
    "id_index",
    "identity",
    "--yes",
    "--before 2025-01",
    "4,30023",
    "50",
    " --to lean",
    " --out /mnt/x",
    "",
];

/// The subcommands of Compose that the texts name, with the options that take no value and those that take one
/// (docs.docker.com/reference/cli/docker/compose).
const COMPOSE: [(&str, &[&str], &[&str]); 11] = [
    (
        "up",
        &["-d", "--wait", "--force-recreate", "--no-recreate"],
        &[],
    ),
    ("ps", &["-a"], &["--status"]),
    ("logs", &["-f"], &["--tail", "--since"]),
    ("restart", &["--no-deps"], &[]),
    ("start", &[], &[]),
    ("stop", &[], &[]),
    ("kill", &[], &["-s"]),
    ("pull", &[], &[]),
    ("down", &[], &[]),
    ("exec", &["-T"], &[]),
    ("run", &["--rm"], &["-v"]),
];

/// The services of the release `compose.yaml` (docs/spec/deploy.md#compose-yaml): the keys under `services:` of the
/// file, and that of each piece that a line `# join: <path>` puts there.
static SERVICES: LazyLock<Vec<String>> = LazyLock::new(|| {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let read = |path: &str| std::fs::read_to_string(root.join(path)).unwrap();
    let key = |line: &str| {
        let name = line.split_once(':')?.0;
        let is_key = name.starts_with(|c: char| c.is_ascii_lowercase());
        is_key.then(|| name.to_owned())
    };
    let release = read("crates/bigbrotr/src/deploy/release.yaml");
    let (_, services) = release.split_once("\nservices:\n").unwrap();
    let mut found = Vec::new();
    for line in services
        .lines()
        .map_while(|l| l.strip_prefix("  ").or(l.is_empty().then_some(l)))
    {
        match line.strip_prefix("# join: ") {
            Some(piece) => found.extend(read(piece).lines().filter_map(key)),
            None => found.extend(key(line)),
        }
    }
    found
});

/// Literals that start with the name of this program or of Compose and go on as a sentence or a title, with the command
/// that each names.
const SENTENCES: [(&str, &str); 14] = [
    ("bigbrotr has another version", "bigbrotr"),
    (
        "bigbrotr init {}{DOT}this folder becomes an installation",
        "bigbrotr init",
    ),
    ("bigbrotr {command} does not run yet", "bigbrotr {command}"),
    (
        "bigbrotr prune [OPTIONS] --before",
        "bigbrotr prune --before <YYYY-MM>",
    ),
    (
        "bigbrotr init --secrets writes a missing one",
        "bigbrotr init --secrets",
    ),
    (
        "bigbrotr event <ref> --json prints the stored row",
        "bigbrotr event <ref> --json",
    ),
    (
        "bigbrotr relay list prints the collected relays",
        "bigbrotr relay list",
    ),
    (
        "bigbrotr relay list shows the relays of the registry",
        "bigbrotr relay list",
    ),
    // The suggestion for a word that is no command of its group.
    ("bigbrotr {} takes {}", "bigbrotr schema"),
    ("bigbrotr init writes it", "bigbrotr init"),
    (
        "bigbrotr prune --before YYYY-MM frees space",
        "bigbrotr prune --before <YYYY-MM>",
    ),
    (
        "bigbrotr migrate --dry-run prints each pending migration with its full name and type",
        "bigbrotr migrate --dry-run",
    ),
    (
        "bigbrotr backup list names the complete backups",
        "bigbrotr backup list",
    ),
    ("bigbrotr backup run makes one", "bigbrotr backup run"),
];

/// The words of `command` as a shell gives them: spaces apart, with single and double quotes.
fn words(command: &str) -> Vec<String> {
    let (mut words, mut word, mut quote, mut any) = (Vec::new(), String::new(), None, false);
    for c in command.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => word.push(c),
            (None, '\'' | '"') => (quote, any) = (Some(c), true),
            (None, c) if c.is_whitespace() => {
                if any || !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
                any = false;
            }
            (None, c) => word.push(c),
        }
    }
    if any || !word.is_empty() {
        words.push(word);
    }
    words
}

/// The command tree of the binary, made once: each command is tried with the values of its placeholders.
static TREE: LazyLock<clap::Command> = LazyLock::new(Cli::command);

/// Why `command`, with no placeholder left, does not run.
fn refused(command: &str) -> Option<String> {
    let words = words(command);
    let of: Vec<&str> = words.iter().map(String::as_str).collect();
    match of.as_slice() {
        ["bigbrotr" | "./bigbrotr", ..] => match TREE.clone().try_get_matches_from(&words) {
            Err(e) => match e.kind() {
                ErrorKind::DisplayHelp | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
                    None
                }
                _ => Some(e.to_string()),
            },
            Ok(_) => None,
        },
        ["docker", "compose", sub, args @ ..] => {
            let Some((_, flags, valued)) = COMPOSE.iter().find(|(name, ..)| name == sub) else {
                return Some(format!("{sub} is no subcommand of Compose"));
            };
            let mut args = args.iter();
            while let Some(arg) = args.next() {
                if valued.contains(arg) {
                    if args.next().is_none() {
                        return Some(format!("{arg} has no value"));
                    }
                } else if SERVICES.iter().any(|s| s == arg) {
                    // After the service of `exec`: the command in the container.
                    if *sub == "exec" {
                        break;
                    }
                    // After the service of `run`: the arguments of its entrypoint, this binary.
                    if *sub == "run" {
                        let own: Vec<&str> = args.copied().collect();
                        return refused(&format!("bigbrotr {}", own.join(" ")));
                    }
                } else if !flags.contains(arg) {
                    return Some(format!("{arg} is no option and no service"));
                }
            }
            None
        }
        _ => Some("no command of this binary and none of Compose".to_owned()),
    }
}

/// `command` with `first` for its first placeholder and `others` for each other one: those of `format!`, and the `<url>`
/// that a person fills in.
fn filled(command: &str, first: &str, others: &str) -> String {
    let (mut out, mut rest, mut value) = (String::new(), command, first);
    while let Some(at) = rest.find(['{', '<']) {
        let end = if rest[at..].starts_with('{') {
            '}'
        } else {
            '>'
        };
        out.push_str(&rest[..at]);
        out.push_str(value);
        value = others;
        rest = rest[at..].split_once(end).map_or("", |(_, rest)| rest);
    }
    out + rest
}

/// Why no value makes `text` a command that runs, for each command that it chains with `&&`, without the file that its
/// output goes to; `unbuilt`: the commands whose arguments this build reads and whose work it does not have.
fn wrong(text: &str, unbuilt: &[String]) -> Option<String> {
    text.split(" && ").find_map(|command| {
        let command = command.split(" > ").next().unwrap_or(command);
        let away = |name: &String| {
            command
                .strip_prefix("bigbrotr ")
                .is_some_and(|c| c.starts_with(name.as_str()))
        };
        if unbuilt.iter().any(away) {
            return Some("this build does not run it".to_owned());
        }
        let mut why = None;
        for first in VALUES {
            for others in VALUES {
                why = Some(refused(&filled(command, first, others))?);
                if !command.contains(['{', '<']) {
                    return why;
                }
            }
        }
        why
    })
}

/// The Rust files under `dir` that hold no test alone.
fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap();
        if path.is_dir() && name != "tests" {
            sources(&path, out);
        } else if name.ends_with(".rs") && !["tests.rs", "testkit.rs", "fixes.rs"].contains(&name) {
            out.push(path);
        }
    }
}

/// The string literals of `source` up to its test module, with their escapes read; no comment.
fn literals(source: &str) -> Vec<String> {
    let source = ["mod", "pub(crate) mod", "pub(super) mod"]
        .iter()
        .fold(source, |s, tests| {
            let head = format!("#[cfg(test)]\n{tests} tests");
            s.split(head.as_str()).next().unwrap()
        });
    let (mut found, mut rest) = (Vec::new(), source);
    while let Some(at) = rest.find(['"', '/', '\'']) {
        let here = &rest[at..];
        rest = if here.starts_with("//") {
            here.split_once('\n').map_or("", |(_, rest)| rest)
        } else if let Some(rest) = here.strip_prefix("'\"'") {
            rest
        } else if let Some(body) = here.strip_prefix('"') {
            let (mut text, mut chars) = (String::new(), body.char_indices());
            let mut end = here.len();
            while let Some((i, c)) = chars.next() {
                match c {
                    '"' => {
                        end = i + 2;
                        break;
                    }
                    '\\' => match chars.next() {
                        Some((_, '\n')) => {
                            let next = chars.clone().find(|(_, c)| !c.is_whitespace());
                            while next.is_some_and(|(n, _)| {
                                chars.clone().next().is_some_and(|(i, _)| i < n)
                            }) {
                                chars.next();
                            }
                        }
                        Some((_, 'n')) => text.push('\n'),
                        Some((_, c)) => text.push(c),
                        None => {}
                    },
                    c => text.push(c),
                }
            }
            found.push(text);
            &here[end..]
        } else {
            &here[1..]
        };
    }
    found
}

// fixes::exist_where_printed. Property: each command that a rule, a refusal or a check gives as its way forward parses
// as a command of this binary or of Compose, and is one that this build runs: none is a typing error, a command that
// went or a service that is not there. The commands of the texts are read from the sources of the crates of the
// program: each literal that starts with one, up to a `:`, `;`, `(` or `,` after it. The fix of a role that is down or
// late names that role and holds no placeholder, and that of an engine that is down asks no engine. A command that
// starts one service leaves every container that runs as it is. Source of truth: the command tree of clap, the options
// of Compose in its reference, the services of docs/spec/deploy.md#compose-yaml.
#[test]
fn exist_where_printed() {
    for service in ["clickhouse", "collect", "tor", "cli", "prometheus", "proxy"] {
        let of = SERVICES.iter().filter(|s| *s == service).count();
        assert_eq!(of, 1, "{service}: {:?}", *SERVICES);
    }
    assert!(refused("docker compose ps -a nginx").is_some());
    let mut files = Vec::new();
    for entry in std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("..")).unwrap() {
        let path = entry.unwrap().path();
        // `replay` is the relay of the tests and the load test: it prints nothing to a person who runs BigBrotr.
        if path.join("src").is_dir() && !path.ends_with("replay") {
            sources(&path.join("src"), &mut files);
        }
    }
    let texts: Vec<(String, String)> = files
        .iter()
        .map(|f| (f.display().to_string(), std::fs::read_to_string(f).unwrap()))
        .collect();
    let unbuilt: Vec<String> = texts
        .iter()
        .flat_map(|(_, text)| text.split("Failure::unbuilt(\"").skip(1))
        .filter_map(|rest| rest.split_once('"'))
        .map(|(name, _)| name.to_owned())
        .filter(|name| name != "x")
        .collect();
    assert!(!unbuilt.is_empty());

    let mut bad = Vec::new();
    let mut check = |of: &str, command: &str| {
        if let Some(why) = wrong(command, &unbuilt) {
            bad.push(format!("{of}: {command}: {}", why.lines().next().unwrap()));
        }
    };
    for rule in alerts::RULES {
        // The two commands of the host that a rule names.
        let of_the_host = ["timedatectl status", "sudo dmesg --level err,warn"];
        for command in rule
            .commands()
            .iter()
            .filter(|c| !of_the_host.contains(&c.as_str()))
        {
            check(rule.name, command);
            if rule.name == "EngineDown" {
                assert!(command.starts_with("docker compose "), "{command}");
            }
        }
    }
    for role in ["collect", "census", "maintain", "serve"] {
        for (rule, value) in [
            ("RoleDown", format!("{role} status row 40 s old")),
            ("RoleDown", format!("{role} restarted 4 times in 10 min")),
            ("RoleDown", format!("{role} has no status row")),
            ("RoleDown", format!("{role} late 700 s")),
            ("RoleLate", format!("{role} late 40 s, census late 40 s")),
        ] {
            let fix = alerts::fix(alerts::rule(rule).unwrap(), &firing(rule, &value));
            assert!(fix.iter().any(|c| c.contains(role)), "{value}: {fix:?}");
            for command in fix {
                assert!(!command.contains('<'), "{value}: {command}");
                check(rule, &command);
            }
        }
    }
    let (mut read, mut starts) = (0, Vec::new());
    for (file, text) in &texts {
        for literal in literals(text) {
            if !["bigbrotr ", "./bigbrotr ", "docker compose "]
                .iter()
                .any(|p| literal.starts_with(p))
            {
                continue;
            }
            read += 1;
            let sentence = SENTENCES.iter().find(|(s, _)| literal.starts_with(s));
            let command = sentence.map_or_else(
                || literal.split([':', ';', '(', ',', '\n']).next().unwrap(),
                |s| s.1,
            );
            // `status` names its parts in one word: `status collect|history|…`.
            let command = command.split('|').next().unwrap().trim_end();
            // Compose makes a container whose settings changed again, and with it those that it depends on.
            let one = command.strip_prefix("docker compose up -d ");
            if one.is_some_and(|service| !service.starts_with('-')) {
                starts.push(format!("{file}: {command}"));
            }
            // A title names the command that this build does not run.
            if command != "bigbrotr {command}" {
                check(file, command);
            }
        }
    }
    assert!(read > 100, "{read} literals: the sources are not read");
    assert!(bad.is_empty(), "{bad:#?}");
    assert!(starts.is_empty(), "no --no-recreate: {starts:#?}");
}

// fixes::rank_has_its_own_repair. Property: an installation with no ranking says what to set and how to apply
// it, with the steps that the setup gap of `status` gives; each of its commands is one that this build runs, and no
// problem of `rank` offers `rank`, which has just failed. Source of truth: docs/spec/deploy.md#setup-gaps,
// docs/spec/cli.md#repairs, and the command tree of clap.
#[test]
fn rank_has_its_own_repair() {
    use bigbrotr_core::doc::{SetupId, Sought};
    use bigbrotr_query::ReadError;

    let gaps = bigbrotr_query::status::setup_gaps(true, true, true, false);
    let [gap] = gaps.as_slice() else {
        panic!("{gaps:?}");
    };
    assert_eq!(gap.id, SetupId::Ranking);
    let none = ReadError::NotFound {
        what: Sought::Ranking,
    };
    assert_eq!(none.problem().fix, gap.fix);
    assert!(gap.fix[0].contains("[rank] seeds"), "{:?}", gap.fix);
    let no_run = ReadError::RankUnavailable {
        last: None,
        over: None,
        first: None,
    };
    for problem in [none.problem(), no_run.problem()] {
        assert!(!problem.fix.is_empty());
        for fix in problem.fix {
            assert!(!fix.contains("bigbrotr rank"), "{fix}");
            if fix.starts_with("bigbrotr ") || fix.starts_with("docker compose ") {
                assert_eq!(wrong(&fix, &[]), None, "{fix}");
            }
        }
    }
}
