//! The PostgreSQL user of the commands that only read (docs/spec/deploy.md#reader-service): `migrate` makes it and
//! sets its password from the secret file `pg_reader` at every start. It reads every table and every session, and has
//! no right to write.

use std::fmt;
use std::path::{Path, PathBuf};

use postgres_protocol::password::scram_sha_256;

use super::secret::{Refused, read_secret};
use crate::{Error, Store, pg_error, postgres_client};

/// The user, and the end of the name of its secret file, `pg_reader`.
pub const POSTGRES_READER: &str = "reader";

#[derive(Debug)]
pub enum UserError {
    /// The secret file of the user cannot be used: a configuration error, exit 2.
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

/// Makes the user `role` with the password in `<dir>/pg_reader`. A folder with no such file makes none: the development
/// stack has no service that logs in with it, and Compose starts no service of an installation whose secret is missing.
pub async fn set_reader(store: &Store, dir: &Path, role: &str) -> Result<(), UserError> {
    let file = dir.join("pg_reader");
    let refused = |reason: String| UserError::Secret {
        file: file.clone(),
        reason,
    };
    let secret = match read_secret(&file) {
        Ok(secret) => secret,
        Err(Refused::Missing) => return Ok(()),
        Err(rule) => return Err(refused(rule.to_string())),
    };
    let line = secret.line().map_err(|rule| refused(rule.to_owned()))?;
    make(store, role, line).await.map_err(UserError::Engine)
}

async fn make(store: &Store, role: &str, password: &str) -> Result<(), Error> {
    // What PostgreSQL stores in the place of the password: no statement, so no log of the server, holds the password.
    let verifier = scram_sha_256(password.as_bytes());
    let (client, _ended) = postgres_client(&store.pg_config).await?;
    // Users belong to the whole server, and two sessions that change one at once end with an error: they take turns.
    // The name comes from this binary and a verifier is base64, `$` and `:`, so neither needs a quote of its own.
    client
        .batch_execute(&format!(
            "BEGIN;
             LOCK TABLE pg_authid IN SHARE ROW EXCLUSIVE MODE;
             DO $$ BEGIN
               IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{role}') THEN CREATE ROLE {role}; END IF;
             END $$;
             ALTER ROLE {role} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS
               PASSWORD '{verifier}';
             ALTER ROLE {role} SET default_transaction_read_only = on;
             GRANT pg_read_all_data, pg_read_all_stats TO {role};
             DO $$ BEGIN
               EXECUTE format('REVOKE CREATE, TEMPORARY ON DATABASE %I FROM PUBLIC', current_database());
             END $$;
             REVOKE EXECUTE ON FUNCTION lo_create(oid), lo_creat(integer), lo_from_bytea(oid, bytea) FROM PUBLIC;
             COMMIT;"
        ))
        .await
        .map_err(pg_error(format!("make the PostgreSQL user {role}")))
}
