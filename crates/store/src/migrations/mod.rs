//! `migrate`: the numbered SQL files of `migrations/` applied once each, in order, and recorded in the ledger
//! `schema_migrations` of each engine (docs/spec/data.md#migrations, docs/spec/cli.md#migrate).
//!
//! The binary embeds the files, so an installer needs no source. A file is never edited after it merges: the ledger
//! keeps the SHA-256 of each applied file, and a ledger that differs from the files of this binary, or that names a
//! version above the last one it knows, is refused before anything is applied.

pub mod users;

use sha2::{Digest, Sha256};

use crate::{Engine, Error, Store, ch_error, pg_error};

/// One file `migrations/<engine>/NNNN_<name>.sql`.
pub struct Migration {
    pub version: u32,
    pub name: &'static str,
    pub sql: &'static str,
}

impl Migration {
    /// The file name, `NNNN_<name>.sql`.
    pub fn file(&self) -> String {
        format!("{:04}_{}.sql", self.version, self.name)
    }

    /// The fingerprint of the ledger: the SHA-256 of the file bytes, lower-case hex.
    pub fn sha256(&self) -> String {
        hex::encode(Sha256::digest(self.sql.as_bytes()))
    }
}

/// The files of `migrations/clickhouse/`, in order. The test `list_equals_directory` checks it against the folder.
pub const CLICKHOUSE: &[Migration] = &[
    Migration {
        version: 1,
        name: "record",
        sql: include_str!("../../../../migrations/clickhouse/0001_record.sql"),
    },
    Migration {
        version: 2,
        name: "keep",
        sql: include_str!("../../../../migrations/clickhouse/0002_keep.sql"),
    },
    Migration {
        version: 3,
        name: "census",
        sql: include_str!("../../../../migrations/clickhouse/0003_census.sql"),
    },
    Migration {
        version: 4,
        name: "disk_reads",
        sql: include_str!("../../../../migrations/clickhouse/0004_disk_reads.sql"),
    },
    Migration {
        version: 5,
        name: "governor_reads",
        sql: include_str!("../../../../migrations/clickhouse/0005_governor_reads.sql"),
    },
];

/// The files of `migrations/postgres/`, in order.
pub const POSTGRES: &[Migration] = &[
    Migration {
        version: 1,
        name: "record",
        sql: include_str!("../../../../migrations/postgres/0001_record.sql"),
    },
    Migration {
        version: 2,
        name: "coordination",
        sql: include_str!("../../../../migrations/postgres/0002_coordination.sql"),
    },
];

pub fn list(engine: Engine) -> &'static [Migration] {
    match engine {
        Engine::ClickHouse => CLICKHOUSE,
        Engine::Postgres => POSTGRES,
    }
}

/// `Apply` applies what is pending (the command `migrate`); `Check` only reads the ledgers, so a role refuses a
/// schema it does not know before it starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Apply,
    Check,
}

/// A migration that was pending: applied by `Apply`, still pending after `Check`.
#[derive(Debug, PartialEq, Eq)]
pub struct Step {
    pub engine: Engine,
    pub version: u32,
    pub name: &'static str,
}

/// The ledger tables of docs/spec/data.md#migrations. They are no migration: the first migration needs them.
const LEDGER_CLICKHOUSE: &str = "CREATE TABLE IF NOT EXISTS schema_migrations (
  version UInt32 CODEC(LZ4),
  name    String CODEC(LZ4),
  sha256  FixedString(64) CODEC(LZ4),
  applied DateTime64(3) CODEC(LZ4)
) ENGINE = MergeTree ORDER BY version
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1";

const LEDGER_POSTGRES: &str = "CREATE TABLE IF NOT EXISTS schema_migrations (
  version integer PRIMARY KEY,
  name    text NOT NULL,
  sha256  char(64) NOT NULL,
  applied timestamptz NOT NULL
)";

/// `pg_advisory_lock` key of `migrate`, "bbmigrat": two `migrate` of one installation never interleave. An
/// advisory lock belongs to one database, so test databases never wait for each other.
const LOCK: i64 = 0x6262_6d69_6772_6174;

/// One applied file as the ledger records it.
struct Row {
    version: u32,
    name: String,
    sha256: String,
}

/// Returns the steps that were pending, in the order of application: ClickHouse first, then PostgreSQL, each by
/// version. With nothing pending it writes nothing.
pub async fn migrate(store: &Store, mode: Mode) -> Result<Vec<Step>, Error> {
    match mode {
        Mode::Check => Ok(steps(pending(store).await?)),
        Mode::Apply => {
            let pg = store.postgres();
            pg.execute("SELECT pg_advisory_lock($1)", &[&LOCK])
                .await
                .map_err(pg_error("take the migrate lock"))?;
            let applied = apply(store).await;
            let unlocked = pg.execute("SELECT pg_advisory_unlock($1)", &[&LOCK]).await;
            let applied = applied?;
            unlocked.map_err(pg_error("release the migrate lock"))?;
            Ok(steps(applied))
        }
    }
}

/// Reads both ledgers and refuses before it applies anything: first a fingerprint that differs, then a newer
/// schema (docs/spec/deploy.md#upgrade).
async fn pending(store: &Store) -> Result<Vec<(Engine, &'static Migration)>, Error> {
    let ledgers = [
        (Engine::ClickHouse, clickhouse_ledger(store).await?),
        (Engine::Postgres, postgres_ledger(store).await?),
    ];
    for (engine, rows) in &ledgers {
        check_fingerprints(*engine, rows)?;
    }
    for (engine, rows) in &ledgers {
        let known = list(*engine).last().map_or(0, |m| m.version);
        if let Some(r) = rows.iter().find(|r| r.version > known) {
            return Err(Error::Newer {
                engine: *engine,
                ledger: r.version,
                known,
            });
        }
    }
    let mut todo = Vec::new();
    for (engine, rows) in &ledgers {
        for m in list(*engine)
            .iter()
            .filter(|m| !rows.iter().any(|r| r.version == m.version))
        {
            todo.push((*engine, m));
        }
    }
    Ok(todo)
}

fn steps(todo: Vec<(Engine, &'static Migration)>) -> Vec<Step> {
    todo.into_iter()
        .map(|(engine, m)| Step {
            engine,
            version: m.version,
            name: m.name,
        })
        .collect()
}

/// Every ledger row up to the last known version names a file of this binary, with its name and its SHA-256.
fn check_fingerprints(engine: Engine, rows: &[Row]) -> Result<(), Error> {
    let known = list(engine).last().map_or(0, |m| m.version);
    for r in rows.iter().filter(|r| r.version <= known) {
        match list(engine).iter().find(|m| m.version == r.version) {
            Some(m) if m.name == r.name && m.sha256() == r.sha256 => {}
            Some(m) => {
                return Err(Error::Changed {
                    engine,
                    file: m.file(),
                });
            }
            None => {
                return Err(Error::Changed {
                    engine,
                    file: format!("{:04}_{}.sql", r.version, r.name),
                });
            }
        }
    }
    Ok(())
}

async fn apply(store: &Store) -> Result<Vec<(Engine, &'static Migration)>, Error> {
    let todo = pending(store).await?;
    let mut database = String::new();
    if todo.iter().any(|(e, _)| *e == Engine::ClickHouse) {
        let ch = store.clickhouse();
        ch.query_raw(LEDGER_CLICKHOUSE)
            .execute()
            .await
            .map_err(ch_error("create the ledger"))?;
        database = ch
            .query("SELECT currentDatabase()")
            .fetch_one()
            .await
            .map_err(ch_error("read the database name"))?;
    }
    if todo.iter().any(|(e, _)| *e == Engine::Postgres) {
        store
            .postgres()
            .batch_execute(LEDGER_POSTGRES)
            .await
            .map_err(pg_error("create the ledger"))?;
    }
    for (engine, m) in &todo {
        match engine {
            Engine::ClickHouse => apply_clickhouse(store, m, &database).await?,
            Engine::Postgres => apply_postgres(store, m).await?,
        }
    }
    Ok(todo)
}

/// `statement` with each `bigbrotr.` replaced by `<database>.`. A file names no database for its own objects, but
/// a name inside a string, such as the source query of a dictionary, is read in another session that has no current
/// database: there the file writes `bigbrotr.`, and a test database puts its own name in its place.
pub fn in_database(statement: &str, database: &str) -> String {
    statement.replace("bigbrotr.", &format!("{database}."))
}

/// ClickHouse has no transaction: the statements run one by one, and the ledger row is written after the last, so
/// a file that stopped half way is not recorded as applied. Each statement of a file is safe to run again
/// (`CREATE TABLE IF NOT EXISTS`, `CREATE OR REPLACE DICTIONARY`, `ADD COLUMN IF NOT EXISTS`, `CREATE USER IF NOT
/// EXISTS`, `GRANT`, `REVOKE`), so the next `migrate` runs the file again
/// whole and writes its row (docs/spec/data.md#migrations; the test `migrate::stopped_file_finishes`).
async fn apply_clickhouse(store: &Store, m: &Migration, database: &str) -> Result<(), Error> {
    let ch = store.clickhouse();
    for (i, statement) in statements(m.sql).into_iter().enumerate() {
        ch.query_raw(&in_database(statement, database))
            // A user that the file creates takes the password of the engine URL (docs/spec/code.md#isolation).
            .param("password", &store.ch_password)
            .execute()
            .await
            .map_err(ch_error(format!(
                "migrations/clickhouse/{} statement {}",
                m.file(),
                i + 1
            )))?;
    }
    ch.query_raw(
        "INSERT INTO schema_migrations (version, name, sha256, applied) \
         VALUES ({version:UInt32}, {name:String}, {sha256:String}, now64(3))",
    )
    .param("version", m.version)
    .param("name", m.name)
    .param("sha256", m.sha256())
    .execute()
    .await
    .map_err(ch_error(format!(
        "ledger row of migrations/clickhouse/{}",
        m.file()
    )))
}

/// One transaction: the file and its ledger row commit together or not at all.
async fn apply_postgres(store: &Store, m: &Migration) -> Result<(), Error> {
    let pg = store.postgres();
    let at = format!("migrations/postgres/{}", m.file());
    // The ledger column is a PostgreSQL integer.
    let version = i32::try_from(m.version).map_err(|_| Error::Changed {
        engine: Engine::Postgres,
        file: m.file(),
    })?;
    pg.batch_execute("BEGIN")
        .await
        .map_err(pg_error(at.clone()))?;
    let done = async {
        pg.batch_execute(m.sql).await?;
        pg.execute(
            "INSERT INTO schema_migrations (version, name, sha256, applied) VALUES ($1, $2, $3, now())",
            &[&version, &m.name, &m.sha256()],
        )
        .await?;
        pg.batch_execute("COMMIT").await
    }
    .await;
    if done.is_err() {
        // The session must leave the failed transaction: the lock is released on it next.
        let _ = pg.batch_execute("ROLLBACK").await;
    }
    done.map_err(pg_error(at))
}

async fn clickhouse_ledger(store: &Store) -> Result<Vec<Row>, Error> {
    let ch = store.clickhouse();
    let exists: u64 = ch
        .query("SELECT count() FROM system.tables WHERE database = currentDatabase() AND name = 'schema_migrations'")
        .fetch_one()
        .await
        .map_err(ch_error("read the ledger"))?;
    if exists == 0 {
        return Ok(Vec::new());
    }
    let rows: Vec<(u32, String, String)> = ch
        .query(
            "SELECT version, name, CAST(sha256 AS String) FROM schema_migrations ORDER BY version",
        )
        .fetch_all()
        .await
        .map_err(ch_error("read the ledger"))?;
    Ok(rows
        .into_iter()
        .map(|(version, name, sha256)| Row {
            version,
            name,
            sha256,
        })
        .collect())
}

async fn postgres_ledger(store: &Store) -> Result<Vec<Row>, Error> {
    let pg = store.postgres();
    let exists: bool = pg
        .query_one("SELECT to_regclass('schema_migrations') IS NOT NULL", &[])
        .await
        .map_err(pg_error("read the ledger"))?
        .get(0);
    if !exists {
        return Ok(Vec::new());
    }
    let rows = pg
        .query(
            "SELECT version, name, sha256 FROM schema_migrations ORDER BY version",
            &[],
        )
        .await
        .map_err(pg_error("read the ledger"))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let version: i32 = row.get(0);
        let name: String = row.get(1);
        // A negative version is no file of any binary.
        let Ok(version) = u32::try_from(version) else {
            return Err(Error::Changed {
                engine: Engine::Postgres,
                file: format!("{version}_{name}.sql"),
            });
        };
        out.push(Row {
            version,
            name,
            sha256: row.get(2),
        });
    }
    Ok(out)
}

/// The statements of a ClickHouse file, because its HTTP interface takes one statement per request. The file is
/// cut at each `;` outside a string, a quoted name and a comment; a piece of only comments and blanks is dropped.
pub fn statements(sql: &str) -> Vec<&str> {
    let b = sql.as_bytes();
    let (mut out, mut start, mut i, mut code) = (Vec::new(), 0, 0, false);
    while i < b.len() {
        match b[i] {
            b'-' if b.get(i + 1) == Some(&b'-') => {
                i = b[i..]
                    .iter()
                    .position(|&c| c == b'\n')
                    .map_or(b.len(), |p| i + p);
                continue;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = b[i + 2..]
                    .windows(2)
                    .position(|w| w == b"*/")
                    .map_or(b.len(), |p| i + 2 + p + 2);
                continue;
            }
            q @ (b'\'' | b'"' | b'`') => {
                code = true;
                i += 1;
                while i < b.len() && b[i] != q {
                    // A backslash escapes the next byte; a doubled quote is the quote itself and passes as two.
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
            }
            b';' => {
                if code {
                    out.push(sql[start..i].trim());
                }
                start = i + 1;
                code = false;
            }
            c if !c.is_ascii_whitespace() => code = true,
            _ => {}
        }
        i += 1;
    }
    if code {
        out.push(sql[start..].trim());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::statements;

    // Property: a `;` cuts only outside strings, quoted names and comments. Source of truth: the SQL lexical rules
    // of ClickHouse (strings in '', names in "" and ``, -- and /* */ comments), read by hand.
    #[test]
    fn statements_cut_outside_quotes_and_comments() {
        let sql = "-- a; comment\nCREATE TABLE a (x String DEFAULT 'a;b''c\\';d') ENGINE = Log;\n\
                   /* b; */ SELECT `x;y`, \"z;w\" FROM a -- trailing; \n;\n-- only a comment;\n  ;\nSELECT 1";
        assert_eq!(
            statements(sql),
            [
                "-- a; comment\nCREATE TABLE a (x String DEFAULT 'a;b''c\\';d') ENGINE = Log",
                "/* b; */ SELECT `x;y`, \"z;w\" FROM a -- trailing;",
                "SELECT 1",
            ]
        );
    }

    #[test]
    fn statements_of_an_empty_file() {
        assert!(statements("").is_empty());
        assert!(statements("-- online\n\n/* x */\n").is_empty());
    }

    // The ClickHouse file of v0.1 cuts into its statements: 7 tables, the user and the grant. Source of truth: the count of
    // CREATE and GRANT statements in migrations/clickhouse/0001_record.sql, read by hand.
    #[test]
    fn record_file_has_nine_statements() {
        let s = statements(super::CLICKHOUSE[0].sql);
        assert_eq!(s.len(), 9);
        assert!(s.iter().all(|x| x.contains("CREATE TABLE")
            || x.contains("CREATE USER")
            || x.contains("GRANT")));
    }
}
