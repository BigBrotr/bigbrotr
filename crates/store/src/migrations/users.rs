//! The user step of `migrate` (docs/spec/deploy.md#secrets): each SQL user of ClickHouse takes its password from its
//! secret file `ch_<user>` at every start, so a new file takes effect at the next `migrate`.
//!
//! The migration files create the users with the password of the engine URL, because their grants need the user;
//! this step creates a user that is still missing and sets the password of each one.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::{Error, Store, ch_error};

/// The SQL users that `migrate` keeps, each with its secret file `ch_<user>`. `reader` comes with the `bb.*` views.
pub const USERS: [&str; 2] = ["collect", "census"];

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
/// before the first change, so a missing file changes no user.
pub async fn set_users(store: &Store, dir: &Path, users: &[&str]) -> Result<(), UserError> {
    let mut passwords = Vec::with_capacity(users.len());
    for user in users {
        let file = dir.join(format!("ch_{user}"));
        let password = match std::fs::read_to_string(&file) {
            Ok(text) => password(&text).map_err(|reason| UserError::Secret {
                file: file.clone(),
                reason: reason.to_owned(),
            })?,
            Err(e) => {
                let reason = match e.kind() {
                    std::io::ErrorKind::NotFound => "missing".to_owned(),
                    _ => e.to_string(),
                };
                return Err(UserError::Secret { file, reason });
            }
        };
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

/// The password of a secret file: its one line, without the newline that ends it.
fn password(text: &str) -> Result<String, &'static str> {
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

    // Property: a secret file is one line, then at most one newline. Source of truth: the key file format of
    // docs/spec/security.md#secrets, read by hand.
    #[test]
    fn password_is_one_line() {
        assert_eq!(password("s3cret\n"), Ok("s3cret".to_owned()));
        assert_eq!(password("s3cret"), Ok("s3cret".to_owned()));
        assert_eq!(password(" a b "), Ok(" a b ".to_owned()));
        assert_eq!(password(""), Err("empty"));
        assert_eq!(password("\n"), Err("empty"));
        assert_eq!(password("a\n\n"), Err("more than one line"));
        assert_eq!(password("a\nb\n"), Err("more than one line"));
    }
}
