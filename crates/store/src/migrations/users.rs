//! The user step of `migrate` (docs/spec/deploy.md#secrets): each SQL user of ClickHouse takes its password from its
//! secret file `ch_<user>` at every start, so a new file takes effect at the next `migrate`. Each file is read under the
//! file rules of docs/spec/security.md#secrets (`secret::read_secret`).
//!
//! The migration files create the users with the password of the engine URL, because their grants need the user;
//! this step makes again what those files made for the users, then sets the password of each one. ClickHouse 26.8
//! writes the file of a user, a settings profile or a workload with no fsync, so a power loss can empty such a file or
//! take it back to an older state, while the ledger names its migration as applied (docs/spec/deploy.md#power-loss,
//! #1969); the next start repairs it. Last, it sets the reader limits of the machine (docs/spec/flow.md#reader-limits):
//! the statements made again set the profile `bb_reader` of the file, so the limits come after them.

use std::fmt;
use std::path::{Path, PathBuf};

use super::limits::{self, Machine, ReaderLimits};
use super::secret::read_secret;
use super::{CLICKHOUSE, Target, clickhouse_ledger, statements};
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

/// The statements of the ClickHouse files that make what a SQL user needs: the user, its grants and revokes, its
/// settings profiles, and the CPU resource and workloads that a profile names.
const ACCESS: [&str; 8] = [
    "CREATE USER",
    "ALTER USER",
    "GRANT",
    "REVOKE",
    "CREATE SETTINGS PROFILE",
    "ALTER SETTINGS PROFILE",
    "CREATE OR REPLACE RESOURCE",
    "CREATE OR REPLACE WORKLOAD",
];

/// The code of ClickHouse 26.8 for an access entity whose file cannot be read (`INCORRECT_ACCESS_ENTITY_DEFINITION`):
/// an empty user file. The server starts, and each statement on that user fails with it, so no `GRANT` or `ALTER`
/// repairs the user; a `DROP` does.
const UNREADABLE: &str = "Code: 515.";

/// Makes each user of `users` again and sets its password from `<dir>/ch_<user>`. Every file is read before the first
/// change, so a file that is missing or breaks the file rules changes no user. Then a user whose file ClickHouse cannot
/// read is dropped, the statements of the applied ClickHouse files that make the users run again (`access`), and each
/// password is set. Last, with a `machine` (the ClickHouse share that the binary read from its configuration file),
/// the reader limits of that machine; with none, the profile keeps the values of the file.
pub async fn set_users(
    store: &Store,
    dir: &Path,
    users: &[&str],
    machine: Option<Machine>,
) -> Result<(), UserError> {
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
    for (user, _) in &passwords {
        // The name comes from the list of the binary, never from a file.
        if let Err(e) = ch
            .query(&format!("SHOW CREATE USER `{user}`"))
            .execute()
            .await
            && e.to_string().contains(UNREADABLE)
        {
            tracing::warn!(user = %user, "the file of a SQL user cannot be read; the user is made again");
            ch.query(&format!("DROP USER IF EXISTS `{user}`"))
                .execute()
                .await
                .map_err(ch_error(format!("drop the unreadable user {user}")))
                .map_err(UserError::Engine)?;
        }
    }
    access(store).await.map_err(UserError::Engine)?;
    for (user, password) in passwords {
        // The password goes as a parameter, never into the text.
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
    if let Some(m) = machine {
        limits::set(ch, &ReaderLimits::of(m))
            .await
            .map_err(UserError::Engine)?;
    }
    Ok(())
}

/// Runs again, in file order, each statement of the applied ClickHouse files that makes what a SQL user needs
/// (`ACCESS`), as `migrate` ran it, but those that set a password, which the user step sets from the secret files. So a
/// user, a grant, a profile or a workload that a power loss took away comes back, with nothing to type. Each statement
/// gives its object the definition of the file again (`CREATE ... IF NOT EXISTS`, `CREATE OR REPLACE`, `GRANT`,
/// `REVOKE`, `ALTER` to the same values; docs/spec/data.md#global-objects), so a server that held another one, of an
/// earlier content of the file, holds this one after a start.
async fn access(store: &Store) -> Result<(), Error> {
    let applied: Vec<u32> = clickhouse_ledger(store)
        .await?
        .iter()
        .map(|r| r.version)
        .collect();
    let ch = store.clickhouse();
    let target = Target::of(ch).await?;
    for m in CLICKHOUSE.iter().filter(|m| applied.contains(&m.version)) {
        for (i, statement) in statements(m.parts().0).into_iter().enumerate() {
            let code = code(statement);
            let password = code.starts_with("ALTER USER") && code.contains(" IDENTIFIED ");
            if password || !ACCESS.iter().any(|k| code.starts_with(k)) {
                continue;
            }
            ch.query_raw(&target.statement(statement))
                .param("password", &store.ch_password)
                .execute()
                .await
                .map_err(ch_error(format!(
                    "make the users again: migrations/clickhouse/{} statement {}",
                    m.file(),
                    i + 1
                )))?;
        }
    }
    Ok(())
}

/// A statement without its comment lines, trimmed.
fn code(statement: &str) -> String {
    let lines: Vec<&str> = statement
        .lines()
        .filter(|l| !l.trim_start().starts_with("--"))
        .collect();
    lines.join(" ").trim().to_owned()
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
