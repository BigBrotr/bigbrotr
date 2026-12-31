//! A command in the container of a role (docs/spec/config.md#in-a-role): the file there holds the keys of that role
//! alone, and none at its default, so a key that is not in it says nothing of what the installation has set.

use std::path::Path;

use bigbrotr_jobs::JobsCmd;
use bigbrotr_jobs::io::IoCmd;
use bigbrotr_store::StoreCmd;
use bigbrotr_store::ops::OpsCmd;
use bigbrotr_store::ops::backup::BackupCmd;

use super::Service;
use super::keys::{INSTALLED, KEYS, Key};
use crate::cli::read::{StatsArgs, StatsCmd};
use crate::cli::{Command, ConfigCmd, Failure, RelayCmd, StatusPart};
use crate::question::Word;
use crate::render::form::few;

/// The variable that `config env` gives the container of a role beside its file: `<service>:<path of the file>`. No role
/// reads it. Without it a command takes the file for a whole one. A name that ends with `_FILE` is that of a secret.
pub(crate) const FILE_OF_ROLE: &str = "BIGBROTR_FILE_OF_ROLE";

/// The keys of the first screen of `status` that a role can lack: it answers in the container of each one all the same.
const OF_STATUS: &[&str] = &[
    "resources.bandwidth",
    "resources.transfer_per_month",
    "resources.new_connections_per_second",
];

/// What a command wants of the file and the file of its container leaves out, because the role does not read it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct LeftOut {
    service: Service,
    /// `bandwidth`, or `[census.publish] enabled` where two tables have a key of the name; in the order of the table of the
    /// keys.
    names: Vec<String>,
}

impl LeftOut {
    /// Those of the keys `needs` that the file at `path` leaves out; `role_file` is the value of `FILE_OF_ROLE`. `None` for a
    /// file with all of them, as a whole one.
    pub(crate) fn of(
        path: &Path,
        role_file: Option<&str>,
        needs: impl Fn(&str) -> bool,
    ) -> Option<LeftOut> {
        let (name, file) = role_file?.split_once(':')?;
        let service = INSTALLED.into_iter().find(|s| s.name() == name)?;
        let lacks = KEYS
            .iter()
            .filter(|key| !key.read_by(service) && needs(&key.path()));
        let is_one = |name: &str| KEYS.iter().filter(|key| key.name == name).count() == 1;
        let name = |key: &Key| match is_one(key.name) {
            true => key.name.to_owned(),
            false => format!("[{}] {}", key.table, key.name),
        };
        let names: Vec<_> = lacks.map(name).collect();
        (Path::new(file) == path && !names.is_empty()).then_some(LeftOut { service, names })
    }

    /// `this container has not the setting bandwidth`.
    pub(crate) fn says(&self) -> String {
        let s = if self.names.len() == 1 { "" } else { "s" };
        let names = few(self.names.iter().map(String::as_str), 3);
        format!("this container has not the setting{s} {names}")
    }

    /// The failure of the command that `typed` names, as `bigbrotr status history`.
    pub(crate) fn refuses(&self, typed: &str) -> Failure {
        let service = self.service.name();
        Failure::config(
            self.says(),
            format!("its file holds what {service} reads of bigbrotr.toml, and no other key"),
            vec![format!("./{typed}")],
        )
    }
}

/// Those of `OF_STATUS` that the file at `path` leaves out.
pub(crate) fn of_status(path: &Path) -> Option<LeftOut> {
    of(path, |key| OF_STATUS.contains(&key))
}

/// What `command` shows of the file at `path`, or works by, and that file leaves out.
pub(crate) fn left_out(command: &Command, path: &Path) -> Option<LeftOut> {
    let (every, needs) = (needs_all(command), needs(command));
    of(path, |key| every || needs.contains(&key))
}

/// What the file at `path` leaves out of the keys that `command` answers without.
pub(crate) fn answers_without(command: &Command, path: &Path) -> Option<LeftOut> {
    let keys = without(command);
    of(path, |key| keys.contains(&key))
}

fn of(path: &Path, needs: impl Fn(&str) -> bool) -> Option<LeftOut> {
    LeftOut::of(path, crate::env(FILE_OF_ROLE).as_deref(), needs)
}

/// The commands that show or write the whole file.
fn needs_all(command: &Command) -> bool {
    match command {
        Command::Config(ConfigCmd::Check { file: None, .. } | ConfigCmd::Env) => true,
        Command::Store(StoreCmd::Migrate(migrate)) => migrate.dry_run,
        _ => false,
    }
}

/// The keys that a role can lack and that `command` answers without: a line on stderr names them.
fn without(command: &Command) -> &'static [&'static str] {
    match command {
        Command::Status(args) if args.part.is_none() => OF_STATUS,
        // It has one warning less, of a public serve with no proxy in front.
        Command::Store(StoreCmd::Ops(OpsCmd::Doctor { .. })) => &["serve.access"],
        _ => &[],
    }
}

/// The keys that a role can lack and that `command` shows or works by; none for a role, for `health` and for a read that no
/// such key changes. No role reads less than the keys that say what the record holds (`relays`, `networks`, `default`,
/// `kinds`), so a read of the record alone has no line here.
fn needs(command: &Command) -> &'static [&'static str] {
    match command {
        Command::Status(args) => match args.part {
            Some(StatusPart::Collect) => &[
                "resources.bandwidth",
                "resources.transfer_per_month",
                "resources.new_connections_per_second",
                "resources.memory",
            ],
            Some(StatusPart::History) => &["resources.bandwidth", "resources.transfer_per_month"],
            Some(StatusPart::Census) => &[
                "census.canary",
                "census.write_probe",
                "census.publish.enabled",
            ],
            Some(StatusPart::Disk) => &["resources.disk_free_min"],
            Some(StatusPart::Relays | StatusPart::Backup) | None => &[],
        },
        Command::Meta => &[
            "census.publish.enabled",
            "rank.seeds",
            "rank.publish.enabled",
            "rank.publish.relays",
            "serve.access",
        ],
        Command::Rank(_) => &["rank.seeds", "resources.memory"],
        // Their answer says the place in the ranking, or that no seeds are set.
        Command::Author(_)
        | Command::Stats(StatsArgs {
            question: Some(Word::Own(StatsCmd::Cited { .. })),
            ..
        }) => &["rank.seeds"],
        Command::Rebuild(_) => &["resources.disk_free_min", "resources.memory"],
        Command::Jobs(JobsCmd::Io(IoCmd::Export(_))) => {
            &["identity.licence", "rank.seeds", "resources.disk_free_min"]
        }
        Command::Jobs(JobsCmd::Io(IoCmd::Import(_))) => {
            &["collect.max_event_size", "resources.disk_free_min"]
        }
        Command::Jobs(JobsCmd::Io(IoCmd::Refetch(_))) => &["resources.disk_free_min"],
        // The probe judges the processor by the events that history brings at `bandwidth`, and the memory by the text index.
        Command::Store(StoreCmd::Ops(OpsCmd::Doctor { probe: true, .. })) => &[
            "resources.memory",
            "resources.cores",
            "resources.disk_free_min",
            "resources.bandwidth",
            "search.enabled",
        ],
        Command::Store(StoreCmd::Ops(OpsCmd::Doctor { .. })) => {
            &["resources.memory", "resources.disk_free_min"]
        }
        Command::Store(StoreCmd::Ops(OpsCmd::Backup(BackupCmd::Run { .. }))) => {
            &["resources.disk_free_min", "resources.backups"]
        }
        Command::Store(StoreCmd::Ops(OpsCmd::Backup(BackupCmd::Verify { .. }))) => {
            &["resources.disk_free_min"]
        }
        Command::Store(StoreCmd::Ops(OpsCmd::Prune(_))) => &["collect.since", "collect.keep"],
        // It makes every check of the census.
        Command::Relay(RelayCmd::Check { .. }) => &[
            "collect.auth",
            "resources.own_hosts",
            "census.canary",
            "census.write_probe",
            "serve.url",
        ],
        // A list of its sessions, checks or documents goes by no key.
        Command::Relay(RelayCmd::Show(args)) if !(args.sessions || args.checks || args.nip11) => {
            &["collect.auth", "resources.own_hosts"]
        }
        // Without `--dry-run` it only asks collect.
        Command::Relay(RelayCmd::Sync(args)) if args.dry_run => {
            &["resources.own_hosts", "serve.url"]
        }
        // One URL waits for no turn; a list is paced.
        Command::Relay(RelayCmd::Add(args)) if args.file.is_none() && args.urls.len() == 1 => {
            &["resources.own_hosts", "serve.url"]
        }
        Command::Relay(RelayCmd::Add(_)) => &[
            "resources.own_hosts",
            "resources.new_connections_per_second",
            "serve.url",
        ],
        Command::Relay(RelayCmd::Discover(_)) => &["serve.url"],
        // They say what each key file is for.
        Command::Key(_) => &[
            "collect.auth",
            "census.write_probe",
            "census.publish.enabled",
            "census.publish.key_file",
            "rank.seeds",
            "rank.publish.enabled",
        ],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::collections::BTreeSet;

    use bigbrotr_core::questions::QUESTIONS;
    use clap::{CommandFactory, Parser};

    use super::*;
    use crate::cli::Cli;

    const FILE: &str = "/etc/bigbrotr/bigbrotr.toml";

    fn command(words: &str) -> Command {
        let words = std::iter::once("bigbrotr").chain(words.split(' '));
        Cli::try_parse_from(words).unwrap().command
    }

    // Property: only a file that `config env` gave a role lacks a key, and only one that the role does not read. With no
    // variable, as on the host, in the services that have the whole file and in an installation whose Compose file is
    // older than it, with another file and with a value that names no role, nothing is missing. Source of truth: the
    // column "Read by" of docs/spec/config.md#reload (`bandwidth`: collect; `disk_free_min`: collect and maintain).
    #[test]
    fn only_the_file_of_a_role_lacks_a_key() {
        let lacks = |role_file: Option<&str>, path: &str| {
            let of = |key: &str| ["resources.bandwidth", "resources.disk_free_min"].contains(&key);
            LeftOut::of(Path::new(path), role_file, of).map(|left_out| left_out.names.join(", "))
        };
        for (service, names) in [
            ("collect", None),
            ("maintain", Some("bandwidth")),
            ("census", Some("disk_free_min, bandwidth")),
            ("serve", Some("disk_free_min, bandwidth")),
        ] {
            let found = lacks(Some(&format!("{service}:{FILE}")), FILE);
            assert_eq!(found.as_deref(), names, "{service}");
        }
        for role_file in [
            None,
            Some(""),
            Some("maintain"),
            Some("reader:/etc/bigbrotr/bigbrotr.toml"),
            Some("maintain:/another/file.toml"),
        ] {
            assert_eq!(lacks(role_file, FILE), None, "{role_file:?}");
        }
        assert_eq!(lacks(Some(&format!("maintain:{FILE}")), "mine.toml"), None);
    }

    // Property: in the container of collect, whose file has most keys, `relay check` lacks the two of the census, which it
    // would show and go by at their defaults ("not run: write_probe = false"); in that of maintain `doctor --probe` lacks
    // `bandwidth`, by which it judges the processor. `doctor`, which `compose.yaml` names as a command in
    // collect, answers there and in maintain, and only names `access`. A name that two tables have comes with its table. A
    // `relay sync` that only asks collect, and the lists of `relay show`, go by no key. Source of truth: the column "Read
    // by" of docs/spec/config.md#reload; census.md#checks; deploy.md#host-probe.
    #[test]
    fn a_command_names_every_key_that_it_goes_by() {
        let lacks = |service: &str, keys: &[&str]| {
            let role_file = format!("{service}:{FILE}");
            let left_out = LeftOut::of(Path::new(FILE), Some(&role_file), |k| keys.contains(&k));
            left_out.map(|left_out| left_out.names.join(", "))
        };
        for (service, words, names) in [
            (
                "collect",
                "relay check wss://relay.example.com",
                Some("canary, write_probe"),
            ),
            ("collect", "relay show 1", None),
            ("census", "relay show 1", Some("auth")),
            ("census", "relay show 1 --sessions", None),
            (
                "maintain",
                "relay sync 1 --month 2026-11 --dry-run",
                Some("own_hosts, url"),
            ),
            ("maintain", "relay sync 1 --month 2026-11", None),
            // its items hold no interval of the census, which alone goes by `own_hosts`
            ("maintain", "relay list", None),
            ("maintain", "relay list --candidates", None),
            ("serve", "relay add wss://a.example.com", None),
            (
                "serve",
                "relay add wss://a.example.com wss://b.example.com",
                Some("new_connections_per_second"),
            ),
            (
                "serve",
                "relay add --file urls",
                Some("new_connections_per_second"),
            ),
            ("collect", "doctor --probe", Some("[search] enabled")),
            ("maintain", "doctor --probe", Some("bandwidth")),
            ("collect", "doctor", None),
            ("maintain", "doctor", None),
            ("collect", "status history", None),
            (
                "maintain",
                "status census",
                Some("canary, write_probe, [census.publish] enabled"),
            ),
            ("serve", "meta", None),
            ("census", "author 1", Some("seeds")),
        ] {
            let found = lacks(service, needs(&command(words)));
            assert_eq!(found.as_deref(), names, "{service}: {words}");
        }
        for (service, words, names) in [
            ("collect", "doctor", Some("access")),
            ("serve", "doctor", None),
            ("collect", "status", None),
            (
                "maintain",
                "status",
                Some("bandwidth, transfer_per_month, new_connections_per_second"),
            ),
            ("maintain", "status history", None),
        ] {
            let found = lacks(service, without(&command(words)));
            assert_eq!(found.as_deref(), names, "{service}: {words}");
        }
        for (words, all) in [
            ("config check", true),
            ("config check mine.toml", false),
            ("config env", true),
            ("migrate --dry-run", true),
            ("migrate", false),
        ] {
            assert_eq!(needs_all(&command(words)), all, "{words}");
        }
    }

    /// The commands that go by no key of the file which a role can lack: the roles with their health checks, those that read
    /// or change the record alone, and those that read no file. For a new command: read which keys its code takes, and put
    /// it here or into `needs`.
    const GO_BY_NONE: &[&str] = &[
        "collect",
        "census",
        "maintain",
        "serve",
        "migrate",
        "health",
        "wait",
        "status",
        "status relays",
        "status backup",
        "stats",
        "stats events",
        "stats replication",
        "stats authors",
        "stats author-volume",
        "stats delay",
        "stats deletions",
        "stats overlap",
        "stats summary",
        "stats relay",
        "stats spot-checks",
        "stats deletion-compliance",
        "stats no-holder-left",
        "stats selective-absence",
        "stats relay-reach",
        "stats relay-census",
        "stats one-group",
        "stats zaps",
        "event",
        "kinds",
        "query",
        "coverage",
        "sql",
        "scrub",
        "reconcile",
        "restore",
        "backup list",
        "relay list",
        "relay alias",
        "relay block",
        "relay unblock",
        "relay normalize",
        "init",
        "upgrade",
        "open",
        "token new",
        "token list",
        "token remove",
        "notify test",
        "completions",
        "schema json",
        "schema metrics",
        "schema docs",
        "schema config",
        "schema alerts",
        "schema openapi",
        "schema changes",
    ];

    /// The others, each with arguments that its parser takes.
    const GO_BY_KEYS: &[&str] = &[
        "status collect",
        "status history",
        "status census",
        "status disk",
        "config check",
        "config env",
        "meta",
        "rank",
        "author 1",
        "stats cited",
        "rebuild id_index",
        "export --out folder",
        "import folder",
        "refetch --kinds 30023",
        "doctor",
        "backup run",
        "backup verify",
        "prune --before 2024-01",
        "key show",
        "key new nip85",
        "key import identity file",
        "relay show 1",
        "relay add wss://relay.example.com",
        "relay check wss://relay.example.com",
        "relay sync 1 --month 2026-11 --dry-run",
        "relay discover",
    ];

    /// The commands of the program below `command`, as `relay add`.
    fn tree(command: &clap::Command, path: &str, found: &mut BTreeSet<String>) {
        let below = command.get_subcommands().filter(|c| c.get_name() != "help");
        let below: Vec<_> = below.collect();
        if below.is_empty() || !command.is_subcommand_required_set() {
            found.insert(path.to_owned());
        }
        for c in below {
            tree(c, format!("{path} {}", c.get_name()).trim(), found);
        }
    }

    // Property: someone has looked at every command of the program: it goes by a key that a role can lack, and then each of
    // them is one of the file, or it goes by none, as every role and every health check, so that none of these ends for
    // what its file leaves out. Source of truth: the tree of the parser; the table of the keys.
    #[test]
    fn a_role_needs_no_key_of_another() {
        let mut every = BTreeSet::new();
        tree(&Cli::command(), "", &mut every);
        let path = |words: &str| {
            let of_it = |c: &&String| words == **c || words.starts_with(&format!("{c} "));
            every.iter().filter(of_it).max_by_key(|c| c.len()).cloned()
        };
        let mut seen: BTreeSet<String> = GO_BY_NONE.iter().map(|&c| c.to_owned()).collect();
        seen.extend(
            QUESTIONS
                .iter()
                .map(|question| format!("stats {}", question.name)),
        );
        for words in GO_BY_KEYS {
            let command = command(words);
            let needs = needs(&command);
            assert!(!needs.is_empty() || needs_all(&command), "{words}");
            for key in needs.iter().chain(without(&command)) {
                assert!(KEYS.iter().any(|k| k.path() == *key), "{words}: {key}");
            }
            let path = path(words).unwrap();
            assert!(seen.insert(path), "twice: {words}");
        }
        assert_eq!(seen, every);
        for words in ["collect", "census", "maintain", "serve", "migrate", "wait"] {
            let command = command(words);
            assert!(
                needs(&command).is_empty() && !needs_all(&command),
                "{words}"
            );
            assert_eq!(without(&command), [""; 0], "{words}");
        }
        for words in [
            "health",
            "health maintain",
            "status",
            "scrub",
            "notify test",
        ] {
            assert_eq!(needs(&command(words)), [""; 0], "{words}");
        }
    }
}
