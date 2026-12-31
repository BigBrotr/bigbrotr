//! A pair that stands: one process fills it, and every test that only asks reads it (docs/spec/code.md#filled). It stays
//! when the value that opened it goes, for its name does not start with `t_`. What a reader has to know of it stands with
//! it, as the comment of its PostgreSQL database. That is written last, so a pair with no comment is one whose making was
//! killed, and the next one makes it new.

use futures_util::{StreamExt, TryStreamExt, stream};
use tokio_postgres::{Client, Config, NoTls};

use super::{ALTERS_AT_ONCE, Holds, Shares, TempDb, clickhouse_admin, map_loader, postgres_url};

/// The right to make the pair `name`. It ends with this value, and with a killed process: its session holds the lock.
pub struct Making {
    name: String,
    pg: Client,
}

impl Making {
    /// Waits until nobody else makes `name`.
    pub async fn of(name: &str) -> Making {
        let pg = admin().await;
        let lock = "SELECT pg_advisory_lock(hashtextextended($1, 0))";
        pg.execute(lock, &[&name])
            .await
            .unwrap_or_else(|e| panic!("the lock of {name}: {e}"));
        Making {
            name: name.to_owned(),
            pg,
        }
    }
}

impl TempDb {
    /// The pair `name` that `stand` made, with users of this value alone, and what `stand` wrote with it. `None`: no such
    /// pair stands whole.
    pub async fn standing(name: &str) -> Option<(TempDb, String)> {
        let written =
            "SELECT shobj_description(oid, 'pg_database') FROM pg_database WHERE datname = $1";
        let row = admin().await.query_opt(written, &[&name]).await;
        let row = row.unwrap_or_else(|e| panic!("the pair {name}: {e}"))?;
        let says = row.get::<_, Option<String>>(0)?;
        let mut db = Box::pin(TempDb::open(
            name.to_owned(),
            clickhouse_admin(),
            postgres_url(),
        ))
        .await;
        (db.holds, db.shares) = (Holds::Migrated, Shares::Both);
        Some((db, says))
    }

    /// Makes the pair of `making` as this one is now, and writes `says` with it: every part of every table, merged or not,
    /// by hard links, so it costs no more for more rows. No role is at work here, and the connections to the PostgreSQL
    /// database of this pair end.
    pub async fn stand(&self, making: &Making, says: &str) {
        let (ch, Making { name, pg }) = (self.clickhouse(), making);
        let run = async |sql: String| {
            let done = ch.query_raw(&sql).execute().await;
            done.unwrap_or_else(|e| panic!("{sql}: {e}"));
        };
        let end = |database: &str| {
            format!(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{database}'"
            )
        };
        // What a killed making left.
        run(format!("DROP DATABASE IF EXISTS {name} SYNC")).await;
        let mut then = vec![
            format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"),
            end(&self.name),
        ];
        then.push(format!("CREATE DATABASE {name} TEMPLATE {}", self.name));
        then.push(format!(
            "COMMENT ON DATABASE {name} IS '{}'",
            says.replace('\'', "''")
        ));

        run(format!("CREATE DATABASE {name}")).await;
        let made = "SELECT name, create_table_query, endsWith(engine, 'MergeTree') FROM system.tables \
                    WHERE database = currentDatabase() ORDER BY name";
        let made: Vec<(String, String, bool)> =
            ch.query(made).fetch_all().await.expect("system.tables");
        let (tables, others): (Vec<_>, Vec<_>) = made.into_iter().partition(|(.., rows)| *rows);
        let clones = tables.iter().map(|(table, ..)| {
            let sql = format!("CREATE TABLE {name}.{table} CLONE AS {}.{table}", self.name);
            async move { ch.query(&sql).execute().await }
        });
        let cloned = stream::iter(clones)
            .buffer_unordered(ALTERS_AT_ONCE)
            .try_collect::<()>();
        cloned.await.expect("CREATE TABLE CLONE AS");
        for (_, sql, _) in others {
            run(sql.replace(&self.name, name)).await;
        }
        map_loader(ch, name).await;
        for sql in then {
            let done = pg.batch_execute(&sql).await;
            done.unwrap_or_else(|e| panic!("{}: {e}", &sql[..sql.len().min(120)]));
        }
    }
}

/// A session of the admin user in the database of `BB_TEST_POSTGRES`.
async fn admin() -> Client {
    let config: Config = postgres_url().parse().expect("BB_TEST_POSTGRES");
    let (pg, connection) = config
        .connect(NoTls)
        .await
        .expect("PostgreSQL of BB_TEST_POSTGRES");
    tokio::spawn(connection);
    pg
}
