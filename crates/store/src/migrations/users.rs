//! The user step of `migrate` (docs/spec/deploy.md#secrets): each SQL user of ClickHouse takes its password from its
//! secret file `ch_<user>` at every start, so a new file takes effect at the next `migrate`. Each file is read under the
//! file rules of docs/spec/security.md#secrets (`secret::read_secret`).
//!
//! The migration files create the users with the password of the engine URL, because their grants need the user;
//! this step creates a user that is still missing and sets the password of each one.

use std::fmt;
use std::path::{Path, PathBuf};

use super::secret::read_secret;
use crate::{Error, Store, ch_error};

/// The SQL users that `migrate` keeps, each with its secret file `ch_<user>`.
pub const USERS: [&str; 3] = ["collect", "census", "reader"];

#[derive(Debug)]
pub enum UserError {
    /// The secret file of a user cannot be used: a configuration error, exit 2.
    Secret {
        file: PathBuf,
        reason: String,
    },
    Engine(Error),
}

impl UserError {
    /// The exit code of docs/spec/cli.md#exit-codes.
    pub fn exit_code(&self) -> u8 {
        match self {
            UserError::Secret { .. } => 2,
            UserError::Engine(e) => e.exit_code(),
        }
    }
}

impl fmt::Display for UserError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UserError::Secret { file, reason } => {
                write!(f, "secret file {}: {reason}", file.display())
            }
            UserError::Engine(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for UserError {}

/// Creates each user of `users` that is missing and sets its password from `<dir>/ch_<user>`. Every file is read
/// before the first change, so a file that is missing or breaks the file rules changes no user.
pub async fn set_users(store: &Store, dir: &Path, users: &[&str]) -> Result<(), UserError> {
    let mut passwords = Vec::with_capacity(users.len());
    for user in users {
        let file = dir.join(format!("ch_{user}"));
        let password = read_secret(&file)
            .map_err(|refused| refused.to_string())
            .and_then(|secret| password(secret.bytes()).map_err(str::to_owned))
            .map_err(|reason| UserError::Secret { file, reason })?;
        passwords.push((user, password));
    }
    let ch = store.clickhouse();
    for (user, password) in passwords {
        // The name comes from the list of the binary; the password goes as a parameter, never into the text.
        for sql in [
            format!(
                "CREATE USER IF NOT EXISTS `{user}` IDENTIFIED WITH sha256_password BY {{password:String}}"
            ),
            format!("ALTER USER `{user}` IDENTIFIED WITH sha256_password BY {{password:String}}"),
        ] {
            ch.query_raw(&sql)
                .param("password", &password)
                .execute()
                .await
                .map_err(ch_error(format!("set the password of the user {user}")))
                .map_err(UserError::Engine)?;
        }
    }
    Ok(())
}

/// The password of a secret file: its one line of UTF-8 text, without the newline that ends it.
fn password(bytes: &[u8]) -> Result<String, &'static str> {
    let text = std::str::from_utf8(bytes).map_err(|_| "not UTF-8 text")?;
    let line = text.strip_suffix('\n').unwrap_or(text);
    if line.is_empty() {
        return Err("empty");
    }
    if line.contains('\n') {
        return Err("more than one line");
    }
    Ok(line.to_owned())
}

#[cfg(test)]
mod tests {
    use super::password;

    // Property: a secret file is one line of UTF-8 text, then at most one newline. Source of truth: the key file format
    // of docs/spec/security.md#secrets, read by hand.
    #[test]
    fn password_is_one_line() {
        assert_eq!(password(b"s3cret\n"), Ok("s3cret".to_owned()));
        assert_eq!(password(b"s3cret"), Ok("s3cret".to_owned()));
        assert_eq!(password(b" a b "), Ok(" a b ".to_owned()));
        assert_eq!(password(b""), Err("empty"));
        assert_eq!(password(b"\n"), Err("empty"));
        assert_eq!(password(b"a\n\n"), Err("more than one line"));
        assert_eq!(password(b"a\nb\n"), Err("more than one line"));
        assert_eq!(password(b"\xff\xfe\n"), Err("not UTF-8 text"));
    }
}
