//! What a service takes from the configuration (docs/spec/config.md#reload): the start from the keys of its rows, the
//! file that holds those keys, and the hash of all that it runs on. The rows are `keys::KEYS`.

use std::path::Path;

use bigbrotr_store::ops::backup::target::Address;
use sha2::{Digest, Sha256};

use super::keys::{KEYS, Service};
use super::seeds::Seeds;
use super::{Config, Derived, File, Finding, NO_FILE};
use crate::cli::{Failure, Out};
use crate::date::Date;
use crate::key::{Keys, Needs};

/// What a service starts from.
#[derive(Debug)]
pub(crate) struct Start {
    /// The keys of its rows from the file, every other one at its default.
    pub(crate) config: Config,
    /// `None` for a service that does not read both `relays` and `memory`: the census and `migrate`.
    pub(crate) derived: Option<Derived>,
    /// The keys that its values need.
    pub(crate) needs: Needs,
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
        (config, derived)
    });
    // Serve reads the values that need a key, to show them, and signs with none.
    file.needs.all.retain(|need| need.role == service.name());
    match start {
        Some((config, derived)) if file.errors.is_empty() => Ok(Start {
            config,
            derived,
            needs: file.needs,
        }),
        _ => Err(File::sorted(file.errors)),
    }
}

/// `for_role` at the start of a role, with the keys that the role signs with, each logged by its npub. `Err` is the exit
/// code of a role that does not start, 2, after its log lines (docs/spec/config.md#errors); with `--json` a problem
/// document goes to stdout too.
pub(crate) fn start(
    path: &Path,
    service: Service,
    seeds: Option<Result<Seeds, String>>,
    out: &Out,
) -> Result<(Start, Keys), u8> {
    let started = for_role(path, service, crate::date::today(), seeds).and_then(|start| {
        let keys = start.needs.of_role(|name| std::env::var(name).ok())?;
        keys.log();
        Ok((start, keys))
    });
    started.map_err(|errors| {
        let fix = if errors.iter().any(|f| f.rule == NO_FILE) {
            "bigbrotr config env && docker compose up -d"
        } else {
            tracing::error!(errors = errors.len(), file = %path.display(), "configuration invalid");
            "bigbrotr config check"
        };
        let messages: Vec<&str> = errors.iter().map(|f| f.message.as_str()).collect();
        for message in &messages {
            tracing::error!("{message}");
        }
        tracing::info!("not started; run: {fix}");
        if out.json() {
            let title = format!("{} is not valid", path.display());
            let failure = Failure::config(title, messages.join("; "), vec![fix.to_owned()]);
            crate::cli::usage_doc(&failure.problem);
        }
        2
    })
}

/// The file of `service`: the keys of its rows that are not at their default, in the order of the table. Equal values
/// give equal bytes, and `for_role` reads them back.
#[cfg_attr(not(test), expect(dead_code, reason = "config env writes it (#2414)"))]
pub(crate) fn role_file(config: &Config, service: Service) -> String {
    let default = Config::default();
    let mut text = String::new();
    let mut table = "";
    for key in KEYS.iter().filter(|k| k.read_by(service)) {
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
    /// The names of the secret files that exist.
    pub(crate) secrets: &'a [&'a str],
}

/// The hash of `service`, 64 hex digits: SHA-256 over its file, its lines of `.env` and the names of its optional
/// secret files. It holds no credential: the backup target counts as parsed, and a line that the rules of the target
/// refuse is the word `refused`, whatever it says.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "config env names the file of a role with it (#2414)"
    )
)]
pub(crate) fn role_hash(config: &Config, service: Service, given: &Given<'_>) -> String {
    let (backup, instance, secrets): (bool, bool, &[&str]) = match service {
        Service::Collect | Service::Census | Service::Serve => (false, false, &[]),
        Service::Migrate => (true, false, &[]),
        Service::Maintain => (
            true,
            true,
            &["backup_credentials", "notify_url", "heartbeat_url"],
        ),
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
