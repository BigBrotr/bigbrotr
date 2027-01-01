//! What the environment of this process names for the copies: the target of this installation, and the files that a
//! person wrote.

use std::path::{Path, PathBuf};

use super::place::Target;
use crate::Error;
use crate::migrations::secret::read_secret;

/// The folder of the copies that `config env` makes of the files of the installation, from the install folder, and its
/// place in the container of maintain, which has no install folder.
pub const COPIES: &str = "deploy/config";
pub const COPIES_MOUNTED: &str = "/etc/bigbrotr/install";
/// The copies: `bigbrotr.toml` as `config env` checked it, and the lines of `.env` that a person wrote.
pub const COPIED: [&str; 2] = ["bigbrotr.toml", "env"];

fn refused(reason: String, fix: &str) -> Error {
    Error::BackupRefused {
        reason,
        fix: fix.to_owned(),
    }
}

/// `BIGBROTR_BACKUP_URL`. `None`: it is empty or not set, as Compose gives a line that `.env` does not have.
pub fn url() -> Option<String> {
    let url = std::env::var("BIGBROTR_BACKUP_URL").ok()?;
    Some(url.trim().to_owned()).filter(|url| !url.is_empty())
}

/// The target of this installation; `None`: it has none. `data`: a folder on the disk of the data. Copies on that disk
/// would be lost with it, so a target there is refused.
pub fn target(data: Option<&Path>) -> Result<Option<Target>, Error> {
    let Some(target) = url().map(|url| target_of(&url)).transpose()? else {
        return Ok(None);
    };
    match data.is_some_and(|data| target.is_beside(data)) {
        false => Ok(Some(target)),
        true => Err(refused(
            format!(
                "{} is on the disk of the data, and would be lost with it",
                target.shown()
            ),
            "set BIGBROTR_BACKUP_URL to a folder on another disk, then: bigbrotr config env && docker compose up -d",
        )),
    }
}

/// The target `named`, with the keys of this installation. A folder is one that `config env` mounted, so it is no other one.
pub fn target_of(named: &str) -> Result<Target, Error> {
    if named.starts_with("file://") && url().as_deref() != Some(named) {
        return Err(refused(
            format!("the folder of {named} is not mounted here"),
            "set BIGBROTR_BACKUP_URL to it in .env, then: bigbrotr config env",
        ));
    }
    Target::parse(named, || {
        let file = std::env::var_os("BIGBROTR_BACKUP_CREDENTIALS_FILE").map_or_else(
            || PathBuf::from("/run/secrets/backup_credentials"),
            PathBuf::from,
        );
        credentials(&file)
    })
}

/// The text of the file with the keys of an object store. A refusal names the file and the rule, never a byte of it.
fn credentials(file: &Path) -> Result<String, Error> {
    let why = match read_secret(file) {
        Ok(secret) => match std::str::from_utf8(secret.bytes()) {
            Ok(text) => return Ok(text.to_owned()),
            Err(_) => "not UTF-8 text".to_owned(),
        },
        Err(why) => why.to_string(),
    };
    Err(refused(
        format!("the backup credentials file {}: {why}", file.display()),
        "write it with one line, <key id> <secret>, mode 0600, owned by the uid that runs bigbrotr",
    ))
}

/// The files of this installation that go into each state.
pub fn files() -> Result<Vec<(String, Vec<u8>)>, Error> {
    let mounted = Path::new(COPIES_MOUNTED);
    let folder = match mounted.is_dir() {
        true => mounted,
        false => Path::new(COPIES),
    };
    files_in(folder)
}

/// The copies in `folder`. Without each of them there is no state: an installation that came back would have no settings.
fn files_in(folder: &Path) -> Result<Vec<(String, Vec<u8>)>, Error> {
    let read = |name: &str| {
        let path = folder.join(name);
        // A read of a file that is no regular one can wait for ever.
        let bytes = match std::fs::metadata(&path) {
            Ok(of) if of.is_file() => std::fs::read(&path).map_err(|e| e.kind().to_string()),
            Ok(_) => Err("not a regular file".to_owned()),
            Err(e) => Err(e.kind().to_string()),
        };
        let bytes = bytes.map_err(|why| {
            refused(
                format!(
                    "{}, the copy of the settings that a backup holds: {why}",
                    path.display()
                ),
                "bigbrotr config env",
            )
        })?;
        Ok((name.to_owned(), bytes))
    };
    COPIED.into_iter().map(read).collect()
}

#[cfg(test)]
mod tests;
