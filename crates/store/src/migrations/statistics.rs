//! The file `statistics.sql`: the tables that maintain can count again from the record, and the working tables of its jobs
//! (docs/spec/data.md#statistics-file). A table is that of this binary when its own comment, the mark, names the table and
//! the statement of the file; `migrate` makes every other table of the file new. The statement that makes a table writes
//! its mark, and a copy of the table, by which a step puts its rows in place, has it too, so no stop parts a table from its
//! mark. A copy of a step goes with its table; one that a person made stays.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use super::{Target, fingerprint, statements};
use crate::client::Client;
use crate::disk::OF_A_STEP;
use crate::ops::rebuild::{self, Left};
use crate::pg::lock::{JobLock, Key};
use crate::pg::rows::{derived, job};
use crate::{Error, Store, ch_error, pg_error};

pub const STATISTICS: &str = include_str!("../../../../migrations/clickhouse/statistics.sql");

/// The start of each mark; the name of the table and the fingerprint of its statement follow (docs/spec/data.md#fingerprint).
const MARK: &str = "statistics.sql ";

/// The wait for the last sessions of maintain, which has let go of the schema lock, to end.
const LET_GO: Duration = Duration::from_secs(5);

/// A table as the file makes it.
struct Table<'a> {
    statement: &'a str,
    mark: String,
}

/// The tables of `file`, by their names.
fn wanted(file: &str) -> BTreeMap<&str, Table<'_>> {
    let mut tables = BTreeMap::new();
    for statement in statements(file) {
        let tokens = tokens(statement);
        if let Some(name) = tokens.iter().skip_while(|t| **t != "EXISTS").nth(1) {
            let table = Table {
                statement,
                mark: format!("{MARK}{name} {}", fingerprint::of(statement)),
            };
            tables.insert(*name, table);
        }
    }
    tables
}

fn tokens(sql: &str) -> Vec<&str> {
    (fingerprint::tokens(sql.as_bytes()).into_iter())
        .filter_map(|token| std::str::from_utf8(token).ok())
        .collect()
}

/// The tables that a run makes new, and those that the file has no more, by their names.
#[derive(Debug, Default)]
pub(crate) struct Change {
    made: Vec<String>,
    gone: Vec<String>,
}

/// What a run of `file` changes on this database; `None`: nothing.
pub(super) async fn change(ch: &Client, file: &str) -> Result<Option<Change>, Error> {
    let marks: Vec<(String, String)> = ch
        .query(
            "SELECT name, comment FROM system.tables WHERE database = currentDatabase() AND startsWith(comment, ?)",
        )
        .bind(MARK)
        .fetch_all()
        .await
        .map_err(ch_error("read the marks of the statistics"))?;
    let marks: BTreeMap<String, String> = marks.into_iter().collect();
    let wanted = wanted(file);
    let other = (wanted.iter()).filter(|(name, table)| marks.get(**name) != Some(&table.mark));
    let made: Vec<String> = other.map(|(name, _)| (*name).to_owned()).collect();
    // A copy of a table has its mark: that of a step goes with it, and that of a person is theirs.
    let of = |(name, mark): (&String, &String)| {
        // What a `CREATE OR REPLACE` leaves whose engine stopped.
        if name.starts_with("_tmp_replace_") {
            return Some(name.clone());
        }
        let table = mark.strip_prefix(MARK)?.split(' ').next()?;
        let end = name.strip_prefix(table)?;
        let is_ours = end.is_empty() || OF_A_STEP.contains(&end);
        (is_ours && !wanted.contains_key(table)).then(|| table.to_owned())
    };
    let gone: BTreeSet<String> = marks.iter().filter_map(of).collect();
    let gone: Vec<String> = gone.into_iter().collect();
    Ok((!made.is_empty() || !gone.is_empty()).then_some(Change { made, gone }))
}

/// The tables that are counted again after `change`: those that lose their rows.
pub(super) async fn counted_again(store: &Store, change: &Change) -> Result<Vec<String>, Error> {
    let mut names = derived::names(store.postgres()).await?;
    names.retain(|name| change.made.contains(name));
    Ok(names)
}

/// Makes each table of `file` that is not there as this file has it, and returns the tables that are counted again for
/// that. They wait for their count from before the first change, so none of them is ever empty and `ok`, also after a
/// stop.
pub(super) async fn apply(
    store: &Store,
    file: &str,
    target: &Target,
) -> Result<Vec<String>, Error> {
    let ch = store.clickhouse();
    // To the end of the run; the one of a prune first: it can wait for the others.
    let mut locks = Vec::new();
    for key in [Key::PRUNE, Key::DAY_PASS] {
        locks.push(no_count_beside(store, key).await?);
    }
    let Some(change) = change(ch, file).await? else {
        return Ok(Vec::new());
    };
    let counted_again = counted_again(store, &change).await?;
    wait_for_count(store, &change, &counted_again).await?;
    let wanted = wanted(file);
    for name in &change.made {
        let Some(Table {
            statement, mark, ..
        }) = wanted.get(name.as_str())
        else {
            continue;
        };
        let (from, to) = ("CREATE TABLE IF NOT EXISTS", "CREATE OR REPLACE TABLE");
        let statement = target.statement(statement).replacen(from, to, 1);
        let sql = format!("{statement} COMMENT '{mark}'");
        of_any_size(ch, &sql, format!("make the table {name}")).await?;
    }
    for name in &change.gone {
        for end in OF_A_STEP.iter().chain(&[""]) {
            let table = format!("{name}{end}");
            let sql = format!("DROP TABLE IF EXISTS `{table}` SYNC");
            of_any_size(ch, &sql, format!("drop the table {table}")).await?;
        }
    }
    Ok(counted_again)
}

/// The job lock `key`, one of those that a rebuild or a prune holds while it writes statistics. No role holds one here, but
/// a command that a person started holds no schema lock: a rebuild would put a table of the build before in the place of
/// the new one, and a prune of an author find no table to take its rows out of.
async fn no_count_beside(store: &Store, key: Key) -> Result<JobLock, Error> {
    let lock = JobLock::take_within(store, key, LET_GO).await?;
    lock.ok_or_else(|| Error::MigrateRefused {
        reason: "a rebuild or a prune that a person started writes the statistics, and this release makes tables of them \
                 new"
        .to_owned(),
        fix: "end that command with Ctrl-C, or let it end, then: docker compose up -d; the roles of this release do not \
              start before"
            .to_owned(),
    })
}

/// Runs `sql`, which can drop a table of any size.
async fn of_any_size(ch: &Client, sql: &str, at: String) -> Result<(), Error> {
    ch.query_raw(sql)
        .with_setting("max_table_size_to_drop", "0")
        .with_setting("max_partition_size_to_drop", "0")
        .execute()
        .await
        .map_err(ch_error(at))
}

/// The state that a restore leaves, whose tables are empty too: no day done, and a queued rebuild. Of a table that goes
/// there is no state.
async fn wait_for_count(
    store: &Store,
    change: &Change,
    counted_again: &[String],
) -> Result<(), Error> {
    let at = "write the state of the statistics";
    let mut connection = crate::pg::Connection::new(store.pg_config.clone(), None);
    let tx = connection.client().await?.transaction().await;
    let tx = tx.map_err(pg_error(at))?;
    let rows = rebuild::statistics_lost(&tx, counted_again, Left::Nothing).await?;
    let of = |name: &String| format!("rebuild:{name}");
    let jobs: Vec<String> = counted_again.iter().map(of).collect();
    job::queue(&tx, &jobs, &serde_json::json!({ "cause": "schema" })).await?;
    let gone: Vec<String> = change.gone.iter().map(of).collect();
    tx.execute("DELETE FROM derived WHERE tbl = ANY($1)", &[&change.gone])
        .await
        .map_err(pg_error(at))?;
    tx.execute(
        "DELETE FROM job WHERE name = ANY($1) AND state IN ('queued', 'running')",
        &[&gone],
    )
    .await
    .map_err(pg_error(at))?;
    for row in &rows {
        rebuild::copy_state(store, row).await?;
    }
    if !change.gone.is_empty() {
        store
            .clickhouse()
            .query("DELETE FROM derived_state WHERE tbl IN ?")
            .bind(&change.gone)
            .execute()
            .await
            .map_err(ch_error(at))?;
    }
    tx.commit().await.map_err(pg_error(at))
}
