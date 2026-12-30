//! A command in the container of a role (docs/spec/config.md#in-a-role): the file there holds the keys of that role
//! alone, and none at its default, so a key that is not in it says nothing of what the installation has set.

use std::path::Path;

use bigbrotr_jobs::JobsCmd;
use bigbrotr_jobs::io::IoCmd;
use bigbrotr_store::StoreCmd;
use bigbrotr_store::ops::OpsCmd;
use bigbrotr_store::ops::backup::BackupCmd;

use super::Service;
use super::keys::{INSTALLED, KEYS};
use crate::cli::{Command, ConfigCmd, Failure, RelayCmd, StatusPart};
use crate::render::form::few;

/// The variable that `config env` gives the container of a role beside its file: `<service>:<path of the file>`. No role
/// reads it. Without it a command takes the file for a whole one. A name that ends with `_FILE` is that of a secret.
pub(crate) const FILE_OF_ROLE: &str = "BIGBROTR_FILE_OF_ROLE";

/// The keys of the first screen of `status` that a role can lack: it answers in the container of each one all the same.
const OF_STATUS: &[&str] = &["resources.bandwidth", "resources.transfer_per_month"];

/// What a command wants of the file and the file of its container leaves out, because the role does not read it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct LeftOut {
    service: Service,
    /// `bandwidth`, in the order of the table of the keys.
    names: Vec<&'static str>,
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
        let names: Vec<_> = lacks.map(|key| key.name).collect();
        (Path::new(file) == path && !names.is_empty()).then_some(LeftOut { service, names })
    }

    /// `this container has not the setting bandwidth`.
    pub(crate) fn says(&self) -> String {
        let s = if self.names.len() == 1 { "" } else { "s" };
        let names = few(self.names.iter().copied(), 3);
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
    let role_file = crate::env(FILE_OF_ROLE);
    LeftOut::of(path, role_file.as_deref(), |key| OF_STATUS.contains(&key))
}

/// What `command` shows of the file at `path`, or works by, and that file leaves out.
pub(crate) fn left_out(command: &Command, path: &Path) -> Option<LeftOut> {
    let role_file = crate::env(FILE_OF_ROLE);
    let every = matches!(
        command,
        Command::Config(ConfigCmd::Check { file: None, .. })
    );
    let needs = needs(command);
    LeftOut::of(path, role_file.as_deref(), |key| {
        every || needs.contains(&key)
    })
}

/// The keys that `command` shows or works by; none for a role, for `health` and for a read that no key changes.
fn needs(command: &Command) -> &'static [&'static str] {
    match command {
        Command::Status(args) => match args.part {
            Some(StatusPart::Collect) => &[
                "resources.bandwidth",
                "resources.transfer_per_month",
                "resources.new_connections_per_second",
                "resources.memory",
            ],
            Some(StatusPart::History) => OF_STATUS,
            Some(StatusPart::Census) => &["census.canary", "census.write_probe"],
            Some(StatusPart::Disk) => &["resources.disk_free_min"],
            Some(StatusPart::Relays | StatusPart::Backup) | None => &[],
        },
        Command::Meta => &[
            "census.publish.enabled",
            "rank.publish.enabled",
            "serve.access",
            "serve.surfaces",
        ],
        Command::Rank(_) => &["rank.seeds", "resources.memory"],
        Command::Rebuild(_) => &["resources.disk_free_min"],
        Command::Jobs(JobsCmd::Io(IoCmd::Export(_))) => {
            &["identity.licence", "rank.seeds", "resources.disk_free_min"]
        }
        Command::Jobs(JobsCmd::Io(IoCmd::Import(_))) => {
            &["collect.max_event_size", "resources.disk_free_min"]
        }
        Command::Jobs(JobsCmd::Io(IoCmd::Refetch(_))) => &["resources.disk_free_min"],
        Command::Store(StoreCmd::Ops(OpsCmd::Doctor { .. })) => {
            &["resources.memory", "resources.disk_free_min"]
        }
        Command::Store(StoreCmd::Ops(OpsCmd::Backup(BackupCmd::Run { .. }))) => {
            &["resources.disk_free_min", "resources.backups"]
        }
        Command::Store(StoreCmd::Ops(OpsCmd::Backup(BackupCmd::Verify { .. }))) => {
            &["resources.disk_free_min"]
        }
        Command::Store(StoreCmd::Ops(OpsCmd::Prune(_))) => &["collect.since"],
        Command::Relay(RelayCmd::Show(_) | RelayCmd::Check { .. } | RelayCmd::Sync(_)) => {
            &["collect.auth", "resources.own_hosts"]
        }
        Command::Relay(RelayCmd::Add(_)) => &["resources.own_hosts"],
        Command::Relay(RelayCmd::Discover(_)) => &["serve.url"],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use clap::Parser;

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
            LeftOut::of(Path::new(path), role_file, of).map(|left_out| left_out.names)
        };
        for (service, names) in [
            ("collect", None),
            ("maintain", Some(vec!["bandwidth"])),
            ("census", Some(vec!["disk_free_min", "bandwidth"])),
            ("serve", Some(vec!["disk_free_min", "bandwidth"])),
        ] {
            assert_eq!(lacks(Some(&format!("{service}:{FILE}")), FILE), names);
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

    // Property: each key that a command needs is one of the file; no role and no health check needs one, so none of them
    // ends for what its file leaves out. Source of truth: the table of the keys; the commands of the services in
    // `compose.yaml`.
    #[test]
    fn a_role_needs_no_key_of_another() {
        for words in [
            "collect",
            "census",
            "maintain",
            "serve",
            "migrate",
            "wait",
            "health",
            "health maintain",
            "status",
            "scrub",
            "config env",
        ] {
            assert_eq!(needs(&command(words)), [""; 0], "{words}");
        }
        for words in [
            "status collect",
            "status history",
            "status census",
            "status disk",
            "meta",
            "rank",
            "rebuild id_index",
            "export --out folder",
            "import folder",
            "doctor",
            "backup run",
            "relay show 1",
            "relay discover",
        ] {
            let needs = needs(&command(words));
            assert!(!needs.is_empty(), "{words}");
            for key in needs {
                assert!(KEYS.iter().any(|k| k.path() == *key), "{words}: {key}");
            }
        }
    }
}
