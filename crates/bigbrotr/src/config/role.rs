//! What a service takes from the configuration (docs/spec/config.md#reload): the start from the keys of its rows, the
//! file that holds those keys, and the hash of all that it runs on. The rows are `keys::KEYS`.

use std::path::Path;

use bigbrotr_store::ops::APPLY;
use bigbrotr_store::ops::backup::target::Address;
use sha2::{Digest, Sha256};

use super::keys::{KEYS, Service};
use super::seeds::Seeds;
use super::{Config, Derived, File, Finding, NO_FILE};
use crate::alerts::notify::{HEARTBEAT_FILE, NOTIFY_FILE};
use crate::cli::{Failure, Out};
use crate::date::Date;
use crate::key::KeyFile;

/// The two lines of `.env` that a service can have as a variable.
pub(crate) const BACKUP_URL: &str = "BIGBROTR_BACKUP_URL";
pub(crate) const INSTANCE: &str = "BIGBROTR_INSTANCE";

/// One use of a key file: the service that reads it, and the value of `bigbrotr.toml` that needs it. The check of the
/// file (docs/spec/config.md#errors) and the mounts of `config env` read this one table.
pub(crate) struct KeyUse {
    pub(crate) file: KeyFile,
    pub(crate) service: Service,
    /// The path of the key that has the value, and the value as an error names it.
    pub(super) key: &'static str,
    pub(super) what: &'static str,
    pub(crate) on: fn(&Config) -> bool,
}

/// Which service gets which key file (docs/spec/security.md#secrets).
pub(crate) const KEY_USES: [KeyUse; 3] = [
    KeyUse {
        file: KeyFile::Identity,
        service: Service::Collect,
        key: "collect.auth",
        what: "auth = \"on\"",
        on: |c| c.auth,
    },
    KeyUse {
        file: KeyFile::Identity,
        service: Service::Census,
        key: "census.publish.enabled",
        what: "enabled = true in [census.publish]",
        on: |c| c.publish.enabled && c.publish.key_file.is_none(),
    },
    KeyUse {
        file: KeyFile::Probe,
        service: Service::Census,
        key: "census.write_probe",
        what: "write_probe = true",
        on: |c| c.census.write_probe,
    },
];

/// What a service starts from.
#[derive(Debug)]
pub(crate) struct Start {
    /// The keys of its rows from the file, every other one at its default.
    pub(crate) config: Config,
    /// `None` for a service that does not read both `relays` and `memory`: the census and `migrate`.
    pub(crate) derived: Option<Derived>,
    /// `role_hash` of what this process has: `config`, the lines of its environment and the alert targets that it was
    /// given. A role writes it into its status row at each tick (`bigbrotr_store::applied::LOADED`).
    pub(crate) loaded: String,
}

/// Reads for `service` the file at `path`, its own file or a whole `bigbrotr.toml`: both give the same start. The
/// value of a key that the service does not read is not looked at, so it can hold an error; a key that no service
/// reads is an error for each. `Err`: every error that `config check` would print for these keys.
pub(crate) fn for_role(
    path: &Path,
    service: Service,
    today: Date,
    seeds: Option<Result<Seeds, String>>,
) -> Result<Start, Vec<Finding>> {
    let mut file = File::read(path, today, Some(service));
    let start = file.config().map(|config| {
        let derived = file.derived(&config, seeds);
        let loaded = loaded(&config, service);
        Start {
            config,
            derived,
            loaded,
        }
    });
    start
        .filter(|_| file.errors.is_empty())
        .ok_or_else(|| File::sorted(file.errors))
}

fn loaded(config: &Config, service: Service) -> String {
    let [backup_url, instance] = [BACKUP_URL, INSTANCE].map(crate::env);
    let secrets = [
        ("notify_url", NOTIFY_FILE),
        ("heartbeat_url", HEARTBEAT_FILE),
    ];
    let secrets = secrets
        .into_iter()
        .filter(|(_, file)| crate::env(file).is_some());
    let given = Given {
        backup_url: backup_url.as_deref(),
        instance: instance.as_deref(),
        secrets: &secrets.map(|(name, _)| name).collect::<Vec<_>>(),
    };
    role_hash(config, service, &given)
}

/// `for_role` at the start of a role. `Err` is the exit code of a role that does not start, 2, after its log lines
/// (docs/spec/config.md#errors); with `--json` a problem document goes to stdout too.
pub(crate) fn start(
    path: &Path,
    service: Service,
    seeds: Option<Result<Seeds, String>>,
    out: &Out,
) -> Result<Start, u8> {
    for_role(path, service, crate::date::today(), seeds).map_err(|errors| {
        if !no_file(&errors) {
            tracing::error!(errors = errors.len(), file = %path.display(), "configuration invalid");
        }
        for error in &errors {
            tracing::error!("{}", error.message);
        }
        let problem = refused(path, &errors).problem;
        tracing::info!("not started; run: {}", problem.fix.join(" "));
        if out.json() {
            crate::cli::usage_doc(&problem);
        }
        2
    })
}

/// The problem of a service whose file `path` has `errors`: exit 2.
pub(crate) fn refused(path: &Path, errors: &[Finding]) -> Failure {
    let messages: Vec<&str> = errors.iter().map(|f| f.message.as_str()).collect();
    let fix = if no_file(errors) {
        APPLY
    } else {
        "bigbrotr config check"
    };
    let title = format!("{} is not valid", path.display());
    Failure::config(title, messages.join("; "), vec![fix.to_owned()])
}

fn no_file(errors: &[Finding]) -> bool {
    errors.iter().any(|f| f.rule == NO_FILE)
}

/// The file of `service`: the keys of its rows that are not at their default, in the order of the table. Equal values
/// give equal bytes, and `for_role` reads them back.
pub(crate) fn role_file(config: &Config, service: Service) -> String {
    let default = Config::default();
    let mut text = String::new();
    let mut table = "";
    for key in KEYS.iter().filter(|k| k.readers.contains(&service)) {
        let value = (key.write)(config);
        let Some(written) = value.as_ref().filter(|_| value != (key.write)(&default)) else {
            continue;
        };
        if key.table != table {
            table = key.table;
            text.push_str(&format!("[{table}]\n"));
        }
        text.push_str(&format!("{} = {written}\n", key.name));
    }
    text
}

/// What an installation gives its services beside `bigbrotr.toml`, from which `role_hash` takes the part of one.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Given<'a> {
    /// The line `BIGBROTR_BACKUP_URL` of `.env`; a blank one is none.
    pub(crate) backup_url: Option<&'a str>,
    /// The line `BIGBROTR_INSTANCE`; a blank one is none.
    pub(crate) instance: Option<&'a str>,
    /// The names of the alert targets that maintain is given. The credentials of the backup are no input: an `s3://`
    /// target has them, and no other.
    pub(crate) secrets: &'a [&'a str],
}

/// The hash of `service`, 64 hex digits: SHA-256 over its file, its lines of `.env` and the names of its optional
/// secret files. It holds no credential: the backup target counts as parsed, and a line that the rules of the target
/// refuse is the word `refused`, whatever it says.
pub(crate) fn role_hash(config: &Config, service: Service, given: &Given<'_>) -> String {
    let (backup, instance, secrets): (bool, bool, &[&str]) = match service {
        Service::Collect | Service::Census => (false, false, &[]),
        Service::Migrate => (true, false, &[]),
        Service::Maintain => (true, true, &["notify_url", "heartbeat_url"]),
    };
    let line = |read: bool, line: Option<&str>| {
        line.filter(|l| read && !l.trim().is_empty())
            .map(str::to_owned)
    };
    let mut inputs = Vec::new();
    if let Some(url) = line(backup, given.backup_url) {
        let target = Address::parse(&url).map_or_else(|_| "refused".to_owned(), |a| a.to_string());
        inputs.push(("backup_url", target));
    }
    if let Some(name) = line(instance, given.instance) {
        inputs.push(("instance", name));
    }
    let exist = secrets.iter().filter(|s| given.secrets.contains(s));
    inputs.extend(exist.map(|s| ("secret", (*s).to_owned())));
    let mut hash = Sha256::new();
    hash.update(role_file(config, service));
    for (name, value) in &inputs {
        // Neither TOML nor a line of `.env` holds the byte 0, so no value reads as the start of the next one.
        hash.update(format!("\0{name}\0{value}"));
    }
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}
