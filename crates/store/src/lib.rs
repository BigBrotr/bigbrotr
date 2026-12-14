//! ClickHouse and PostgreSQL: migrations, the write chain, the dedupe map, the governor, the database commands. The only crate that writes the record.
//!
//! The sub-lanes have their own entry points, so they never edit this file: `migrations` and `pg::rows` (lane
//! store-schema), `ops` with `OpsCmd` (lane store-ops) (docs/spec/code.md#lanes).

pub mod chain;
pub mod dedupe;
pub mod disk;
pub mod governor;
pub mod metrics;
pub mod migrations;
pub mod ops;
pub mod pg;
#[cfg(feature = "testkit")]
pub mod testkit;
pub mod transfer;
mod url;
pub mod writer;

use std::fmt;

use bigbrotr_core::doc::Document;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use url::ClickHouseUrl;

// The dependency set of v0.1 and v0.2: cargo warns on a dependency that no code uses. Each line goes when code uses its crate.
use blake3 as _;

/// The two engines. The name is the folder of its migrations and the word of every message about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    ClickHouse,
    Postgres,
}

impl Engine {
    pub fn name(self) -> &'static str {
        match self {
            Engine::ClickHouse => "clickhouse",
            Engine::Postgres => "postgres",
        }
    }
}

impl fmt::Display for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The errors of the store. A message never holds an engine URL: it can hold a password.
#[derive(Debug)]
pub enum Error {
    /// An engine URL that cannot be read.
    Url {
        engine: Engine,
        reason: &'static str,
    },
    /// A ClickHouse request failed; `at` says which step.
    ClickHouse {
        at: String,
        source: clickhouse::error::Error,
    },
    /// A PostgreSQL request failed; `at` says which step.
    Postgres {
        at: String,
        source: tokio_postgres::Error,
    },
    /// The ledger holds a SHA-256 for `file` that differs from the file of this binary, or a version that this
    /// binary has no file for: a merged migration is never edited (docs/spec/data.md#migrations).
    Changed { engine: Engine, file: String },
    /// The ledger holds a version above the last migration that this binary knows.
    Newer {
        engine: Engine,
        ledger: u32,
        known: u32,
    },
    /// Another process holds the collect lock of this database (docs/spec/collect.md#role).
    CollectLocked,
    /// A row of an epoch cites a relay id that the registry does not hold, so its `relays` copy cannot be written.
    NoRelay { relay: u32 },
    /// The PostgreSQL transaction of an epoch did not answer in 5 s (docs/spec/flow.md#epoch).
    Timeout { at: String },
}

impl Error {
    /// The exit code of docs/spec/cli.md#exit-codes: 2 for configuration and schema, 1 for an engine.
    pub fn exit_code(&self) -> u8 {
        match self {
            Error::Url { .. } | Error::Changed { .. } | Error::Newer { .. } => 2,
            Error::ClickHouse { .. }
            | Error::Postgres { .. }
            | Error::CollectLocked
            | Error::NoRelay { .. }
            | Error::Timeout { .. } => 1,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Url { engine, reason } => write!(f, "the {engine} URL cannot be read: {reason}"),
            Error::ClickHouse { at, source } => write!(f, "clickhouse: {at}: {source}"),
            Error::Postgres { at, source } => match source.as_db_error() {
                Some(db) => write!(f, "postgres: {at}: {}", db.message()),
                None => write!(f, "postgres: {at}: {source}"),
            },
            Error::Changed { engine, file } => write!(
                f,
                "migrations/{engine}/{file}: the SHA-256 in the {engine} ledger differs from the file of this binary; \
                 a merged migration is never edited"
            ),
            Error::Newer {
                engine,
                ledger,
                known,
            } => write!(
                f,
                "schema is newer than this binary: {engine} {ledger:04}; this binary knows up to {engine} {known:04}"
            ),
            Error::CollectLocked => f.write_str("another collect holds this database"),
            Error::NoRelay { relay } => write!(f, "relay {relay} is not in the registry"),
            Error::Timeout { at } => write!(f, "postgres: {at}: no answer in 5 s"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::ClickHouse { source, .. } => Some(source),
            Error::Postgres { source, .. } => Some(source),
            Error::Url { .. }
            | Error::Changed { .. }
            | Error::Newer { .. }
            | Error::CollectLocked
            | Error::NoRelay { .. }
            | Error::Timeout { .. } => None,
        }
    }
}

pub(crate) fn ch_error(at: impl Into<String>) -> impl FnOnce(clickhouse::error::Error) -> Error {
    let at = at.into();
    move |source| Error::ClickHouse { at, source }
}

pub(crate) fn pg_error(at: impl Into<String>) -> impl FnOnce(tokio_postgres::Error) -> Error {
    let at = at.into();
    move |source| Error::Postgres { at, source }
}

/// One installation: the ClickHouse database of the record and the PostgreSQL database of coordination.
pub struct Store {
    ch: clickhouse::Client,
    /// One connection: `migrate` holds its advisory lock and its transactions on it.
    pg: tokio_postgres::Client,
    /// The PostgreSQL URL: the writer opens its own connection with it, for its transactions.
    pg_config: tokio_postgres::Config,
    /// The password of the ClickHouse URL. The SQL users that a migration creates take it until `init` writes the
    /// secret files (v0.3, docs/spec/code.md#isolation).
    ch_password: String,
}

impl Store {
    /// `clickhouse_url`: `http://user:password@host:port/database`; `postgres_url`: a libpq URL. Both connect as the
    /// admin user of the engine.
    pub async fn connect(clickhouse_url: &str, postgres_url: &str) -> Result<Store, Error> {
        let ch = ClickHouseUrl::parse(clickhouse_url).map_err(|reason| Error::Url {
            engine: Engine::ClickHouse,
            reason,
        })?;
        let pg = postgres_url
            .parse::<tokio_postgres::Config>()
            .map_err(|_| Error::Url {
                engine: Engine::Postgres,
                reason: "not a PostgreSQL URL",
            })?;
        Store::open(&ch, &pg).await
    }

    pub(crate) async fn open(
        ch: &ClickHouseUrl,
        pg: &tokio_postgres::Config,
    ) -> Result<Store, Error> {
        let client = clickhouse_client(ch);
        // The client connects at the first request: this one fails at once on a wrong address, user or database.
        client
            .query("SELECT 1")
            .execute()
            .await
            .map_err(ch_error("connect"))?;
        let (pg_client, connection) = pg
            .connect(tokio_postgres::NoTls)
            .await
            .map_err(pg_error("connect"))?;
        tokio::spawn(async move {
            if let Err(e) = connection.await {
                tracing::warn!(error = %e, "postgres connection ended");
            }
        });
        Ok(Store {
            ch: client,
            pg: pg_client,
            pg_config: pg.clone(),
            ch_password: ch.password.clone(),
        })
    }

    /// The writer of the record, with the ClickHouse user of this store and a PostgreSQL connection of its own.
    pub async fn writer(&self) -> Result<writer::Writer, Error> {
        writer::Writer::open(self.ch.clone(), self.pg_config.clone()).await
    }

    pub(crate) fn clickhouse(&self) -> &clickhouse::Client {
        &self.ch
    }

    pub(crate) fn postgres(&self) -> &tokio_postgres::Client {
        &self.pg
    }
}

pub(crate) fn clickhouse_client(url: &ClickHouseUrl) -> clickhouse::Client {
    let client = clickhouse::Client::default()
        .with_url(&url.origin)
        .with_user(&url.user)
        .with_password(&url.password);
    match &url.database {
        Some(db) => client.with_database(db),
        None => client,
    }
}

/// The database commands of the binary, flattened into its command tree (docs/spec/code.md#workspace).
#[derive(clap::Subcommand, Debug)]
pub enum StoreCmd {
    /// Apply the pending migrations of both engines, then exit (docs/spec/cli.md#migrate)
    Migrate,
    #[command(flatten)]
    Ops(ops::OpsCmd),
}

/// The document of a database command that ran to its end; the binary prints it as JSON or renders its text.
#[derive(Debug)]
pub enum Report {
    Migrate(MigrateDoc),
    Ops(ops::OpsReport),
}

impl StoreCmd {
    pub async fn run(self, store: &Store) -> Result<Report, Error> {
        match self {
            StoreCmd::Migrate => {
                let steps = migrations::migrate(store, migrations::Mode::Apply).await?;
                for step in &steps {
                    tracing::info!(engine = %step.engine, version = step.version, name = step.name, "migration applied");
                }
                Ok(Report::Migrate(MigrateDoc::new(steps)))
            }
            StoreCmd::Ops(cmd) => cmd.run(store).await.map(Report::Ops),
        }
    }

    /// The document types of the database commands, for `bigbrotr schema json` (docs/spec/cli.md#json-contract).
    pub fn documents() -> Vec<Document> {
        let migrate = Document {
            name: "migrate",
            major: 1,
            schema: || schemars::schema_for!(MigrateDoc),
        };
        std::iter::once(migrate)
            .chain(ops::OpsCmd::DOCUMENTS.iter().copied())
            .collect()
    }
}

/// `bigbrotr.migrate/1`: what one `migrate` applied (docs/spec/cli.md#migrate).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MigrateDoc {
    // The first two keys of a command document (docs/spec/cli.md#json-contract): serde writes the fields in order.
    pub format: MigrateFormat,
    pub ok: bool,
    /// The migrations this run applied, in order; empty when nothing was pending.
    pub applied: Vec<Applied>,
    /// The last migration of each engine after the run: the last one this binary knows.
    pub schema: SchemaAfter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum MigrateFormat {
    #[serde(rename = "bigbrotr.migrate/1")]
    V1,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Applied {
    /// `clickhouse` or `postgres`.
    pub engine: String,
    pub version: u32,
    /// The name part of the file, `record` of `0001_record.sql`.
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SchemaAfter {
    pub clickhouse: u32,
    pub postgres: u32,
}

impl MigrateDoc {
    fn new(steps: Vec<migrations::Step>) -> MigrateDoc {
        let last = |engine| migrations::list(engine).last().map_or(0, |m| m.version);
        MigrateDoc {
            format: MigrateFormat::V1,
            ok: true,
            applied: steps
                .into_iter()
                .map(|s| Applied {
                    engine: s.engine.name().to_owned(),
                    version: s.version,
                    name: s.name.to_owned(),
                })
                .collect(),
            schema: SchemaAfter {
                clickhouse: last(Engine::ClickHouse),
                postgres: last(Engine::Postgres),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, Parser};

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        cmd: super::StoreCmd,
    }

    #[derive(Parser)]
    struct OpsCli {
        #[command(subcommand)]
        cmd: super::ops::OpsCmd,
    }

    fn names<C: CommandFactory>() -> Vec<String> {
        C::command()
            .get_subcommands()
            .map(|c| c.get_name().to_owned())
            .collect()
    }

    // Property: OpsCmd is flattened into StoreCmd, so the tree is `migrate`, then each command of OpsCmd in its
    // order; a new command of lane store-ops changes no line here. Source of truth: the tree of OpsCmd parsed alone.
    #[test]
    fn store_cmd_flattens_ops() {
        let ops = names::<OpsCli>();
        assert!(!ops.is_empty());
        let want: Vec<String> = std::iter::once("migrate".to_owned()).chain(ops).collect();
        assert_eq!(names::<Cli>(), want);
        assert!(matches!(
            Cli::try_parse_from(["bigbrotr", "migrate"]).unwrap().cmd,
            super::StoreCmd::Migrate
        ));
    }
}
