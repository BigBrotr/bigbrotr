//! The file `statistics.sql`: the tables that maintain can count again from the record, and the working tables of its jobs
//! (docs/spec/data.md#statistics-file). A table is that of this binary when its own comment, the mark, names the table and
//! the statement of the file; `migrate` makes every other table of the file new. The statement that makes a table writes
//! its mark, and a copy of the table, by which a step puts its rows in place, has it too, so no stop parts a table from its
//! mark. A copy under another name, also one that a person made, is not the table that its mark names, and stays.
//!
//! The numbers of a month that a prune removed are the one thing that no count gives again. They stand in the record as
//! rows of the table (docs/spec/data.md#prune-stats), which fit no other columns, so `migrate` refuses such a file.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use super::{Target, fingerprint, statements};
use crate::client::Client;
use crate::disk::OF_A_STEP;
use crate::ops::prune::statistics::copies;
use crate::ops::rebuild::{self, Left};
use crate::pg::lock::{JobLock, Key};
use crate::pg::rows::{derived, job};
use crate::problem::OLD_RELEASE;
use crate::{Error, Store, ch_error, pg_error};

pub const STATISTICS: &str = include_str!("../../../../migrations/clickhouse/statistics.sql");

/// The start of each mark; the name of the table and the fingerprint of its statement follow (docs/spec/data.md#fingerprint).
const MARK: &str = "statistics.sql ";

/// The wait for the last sessions of maintain, which has let go of the schema lock, to end.
const LET_GO: Duration = Duration::from_secs(5);

/// What the monthly tables read.
const OF_A_MONTH: &[&str] = &["relay_day", "current", "deletion", "write_relay_span"];

/// The tables that are made from other ones of the file, each with those that it reads: a table counted by another rule
/// gives them other numbers. The steps of `crates/jobs` say the same, and a test there compares the two.
pub const READS: [(&str, &[&str]); 19] = [
    ("active_authors", &["author_day"]),
    ("relay_removal_month", &["current", "deletion"]),
    ("relay_lag", &["write_relay_span"]),
    ("relay_first", &["write_relay_span"]),
    ("zap_month", &["zap_invoice"]),
    ("zap_signer_month", &["zap_invoice"]),
    (
        "relay_list_stats",
        &["author_day", "current", "write_relay_span"],
    ),
    ("relay_declared", &["write_relay_span", "author_relay"]),
    ("overlap", OF_A_MONTH),
    ("seen_only_here", OF_A_MONTH),
    (
        "replication_month",
        &[
            "relay_day",
            "current",
            "deletion",
            "write_relay_span",
            "overlap",
        ],
    ),
    ("holder_month", OF_A_MONTH),
    ("author_volume_month", &["kind_day"]),
    ("deletion_compliance", OF_A_MONTH),
    ("no_holder_left", OF_A_MONTH),
    ("selective_absence", OF_A_MONTH),
    ("selective_absence_author", OF_A_MONTH),
    ("author_cohort", &["author_day"]),
    (
        "author_dist",
        &[
            "author_kind",
            "author_relay",
            "list_span",
            "current",
            "author_counts",
        ],
    ),
];

/// A table as the file makes it.
struct Table<'a> {
    statement: &'a str,
    mark: String,
    /// The columns that a row has, each with its type, in their order.
    columns: String,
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
                columns: columns(&tokens),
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

/// The columns of a `CREATE TABLE` that a row has: no index, and no column that the engine computes.
fn columns(tokens: &[&str]) -> String {
    let (mut columns, mut item, mut depth) = (Vec::new(), Vec::new(), 0);
    for &token in tokens.iter().skip_while(|t| **t != "(").skip(1) {
        match token {
            "(" => depth += 1,
            ")" => depth -= 1,
            _ => {}
        }
        if depth >= 0 && (depth, token) != (0, ",") {
            item.push((token, depth));
            continue;
        }
        columns.extend(column(&std::mem::take(&mut item)));
        if depth < 0 {
            break;
        }
    }
    columns.join(", ")
}

/// A column of a statement, each token with the brackets around it, as its name and type.
fn column(item: &[(&str, i32)]) -> Option<String> {
    let is = |words: &[&str], (token, depth): (&str, i32)| depth == 0 && words.contains(&token);
    if is(&["INDEX", "PROJECTION", "CONSTRAINT"], *item.first()?)
        || (item.iter()).any(|t| is(&["MATERIALIZED", "ALIAS"], *t))
    {
        return None;
    }
    let of = (item.iter()).take_while(|t| !is(&["DEFAULT", "CODEC"], **t));
    let tokens: Vec<&str> = of.map(|(token, _)| *token).collect();
    Some(tokens.join(" "))
}

/// The columns of each table of `STATISTICS`.
pub(crate) fn columns_now() -> BTreeMap<&'static str, String> {
    let tables = wanted(STATISTICS).into_iter();
    tables.map(|(name, table)| (name, table.columns)).collect()
}

/// The columns, on this database, of each table of which the record holds the numbers of a removed month, as
/// `columns_now` writes them; none of a table that is not there.
pub(crate) async fn kept_columns(ch: &Client) -> Result<BTreeMap<String, String>, Error> {
    #[derive(clickhouse::Row, serde::Deserialize)]
    struct Kept {
        tbl: String,
        columns: Vec<String>,
    }
    let rows: Vec<Kept> = ch
        .query(
            "SELECT k.tbl AS tbl, \
                    arrayMap(c -> concat(c.2, ' ', c.3), arraySort(groupArray((c.position, c.name, c.type)))) AS columns \
             FROM (SELECT DISTINCT tbl FROM prune_stats WHERE row = '') AS k \
             LEFT JOIN (SELECT table, position, name, type FROM system.columns WHERE database = currentDatabase() \
                        AND default_kind NOT IN ('ALIAS', 'MATERIALIZED')) AS c ON c.table = k.tbl \
             GROUP BY k.tbl",
        )
        .fetch_all()
        .await
        .map_err(ch_error("read the columns of the removed months"))?;
    let column = |column: &String| tokens(column).join(" ");
    let of = |k: Kept| {
        let columns: Vec<String> = k.columns.iter().map(column).collect();
        (k.tbl, columns.join(", "))
    };
    Ok(rows.into_iter().map(of).collect())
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
    let is_marked = |name: &str, mark: &str| mark.starts_with(&format!("{MARK}{name} "));
    let gone: Vec<String> = (marks.into_iter())
        .filter(|(name, mark)| is_marked(name, mark) && !wanted.contains_key(name.as_str()))
        .map(|(name, _)| name)
        .collect();
    Ok((!made.is_empty() || !gone.is_empty()).then_some(Change { made, gone }))
}

/// `tables` and every table that is made from one of them.
fn with_readers(mut tables: BTreeSet<String>) -> BTreeSet<String> {
    loop {
        let more: Vec<&str> = READS
            .iter()
            .filter(|(name, reads)| {
                !tables.contains(*name) && reads.iter().any(|read| tables.contains(*read))
            })
            .map(|(name, _)| *name)
            .collect();
        if more.is_empty() {
            return tables;
        }
        tables.extend(more.into_iter().map(str::to_owned));
    }
}

/// The tables whose numbers `change` counts again: those that lose their rows, and those that are made from them. Refuses
/// a file with no place for the numbers of a removed month: one that gives their table other columns, or has it no more.
/// The columns are compared and not the statements, because a row fits a table with another key or codec.
pub(super) async fn check(
    store: &Store,
    file: &str,
    change: &Change,
) -> Result<Vec<String>, Error> {
    let wanted = wanted(file);
    let mut lost = Vec::new();
    for (table, columns) in kept_columns(store.clickhouse()).await? {
        if (wanted.get(table.as_str())).is_some_and(|to| to.columns == columns) {
            continue;
        }
        let months: Vec<String> = (copies(store, &table).await?.iter())
            .map(|copy| rebuild::shown(&copy.month.to_string()))
            .collect();
        let months = match months.as_slice() {
            [first, .., last] => format!("{} months, {first} to {last}", months.len()),
            one => one.concat(),
        };
        lost.push((table, months));
    }
    if !lost.is_empty() {
        let tables: Vec<String> = (lost.iter())
            .map(|(table, months)| format!("{table} ({months})"))
            .collect();
        let gives_up = (lost.iter()).map(|(table, _)| {
            format!("\nbigbrotr rebuild {table} --drop-removed --confirm={table}")
        });
        return Err(Error::MigrateRefused {
            reason: format!(
                "this release has other columns in tables of the statistics, and the numbers of months that a prune \
                 removed stand only in rows of the old ones: {}",
                tables.join("; ")
            ),
            fix: format!(
                "{OLD_RELEASE}\nthat release goes on with every number; or give up those of these months there, then \
                 upgrade again:{}",
                gives_up.collect::<String>()
            ),
        });
    }
    let changed = (change.made.iter().chain(&change.gone)).cloned().collect();
    let changed = with_readers(changed);
    let mut names = derived::names(store.postgres()).await?;
    names.retain(|name| changed.contains(name) && !change.gone.contains(name));
    Ok(names)
}

/// Makes each table of `file` that is not there as this file has it, and returns the tables that are counted again for
/// that. Whatever was read before counts no more: a prune can copy a month while a run waits for its locks. The tables
/// wait for their count from before the first change, so none of them is ever empty and `ok`, also after a stop.
pub(super) async fn apply(
    store: &Store,
    file: &str,
    target: &Target,
) -> Result<Vec<String>, Error> {
    let ch = store.clickhouse();
    // To the end of the run; the one of a prune first: it can wait for the others.
    let mut locks = Vec::new();
    for key in [Key::PRUNE, Key::DAY_JOB, Key::DAY_PASS] {
        locks.push(no_count_beside(store, key).await?);
    }
    let Some(change) = change(ch, file).await? else {
        return Ok(Vec::new());
    };
    let counted_again = check(store, file, &change).await?;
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
        // The table itself last: without it no run looks for the others.
        for end in OF_A_STEP.iter().chain(&[""]) {
            let table = format!("{name}{end}");
            let sql = format!("DROP TABLE IF EXISTS `{table}` SYNC");
            of_any_size(ch, &sql, format!("drop the table {table}")).await?;
        }
    }
    Ok(counted_again)
}

/// The job lock `key`, one of those that a rebuild or a prune holds while it writes or copies statistics. No role holds
/// one here, but a command that a person started holds no schema lock: a rebuild would put a table of the build before in
/// the place of the new one, and a prune copy an empty table as the numbers of the month that it removes.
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

/// The state that a restore leaves, whose tables are empty too: no day done, and a queued rebuild. A table that keeps its
/// rows keeps its day with them, and of one that goes there is no state.
async fn wait_for_count(
    store: &Store,
    change: &Change,
    counted_again: &[String],
) -> Result<(), Error> {
    let at = "write the state of the statistics";
    let mut connection = crate::pg::Connection::new(store.pg_config.clone(), None);
    let tx = connection.client().await?.transaction().await;
    let tx = tx.map_err(pg_error(at))?;
    let (emptied, stay): (Vec<String>, Vec<String>) =
        (counted_again.iter().cloned()).partition(|name| change.made.contains(name));
    let mut rows = rebuild::statistics_lost(&tx, &emptied, Left::Nothing).await?;
    rows.extend(rebuild::statistics_lost(&tx, &stay, Left::Rows).await?);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::TempDb;

    // Property: the columns that decide whether the rows of a removed month fit are read from a file as from the engine, by
    // name, type and order, without what the engine computes and without an index. Source of truth: the engine, which made
    // the tables of the file.
    #[tokio::test]
    async fn the_columns_are_those_of_the_engine() {
        const ODD: &str = "CREATE TABLE IF NOT EXISTS odd (
            a UInt8 DEFAULT 1 CODEC(LZ4), -- a, b
            b String MATERIALIZED toString(a) COMMENT 'b, c',
            c Array(Tuple(x UInt8, y Enum8('(,' = 1, ')' = 2))) COMMENT 'c',
            d UInt8 ALIAS a + 1,
            e Map(LowCardinality(String), Array(UInt64)),
            INDEX i a TYPE minmax,
            PROJECTION p (SELECT a, c ORDER BY a)
        ) ENGINE = MergeTree ORDER BY a;";
        let db = TempDb::new().await;
        let file = format!("{STATISTICS}\n{ODD}");
        let wanted: BTreeMap<String, String> = (wanted(&file).into_iter())
            .map(|(name, table)| (name.to_owned(), table.columns))
            .collect();
        assert_eq!(wanted.len(), statements(STATISTICS).len() + 1);
        let ch = db.store().clickhouse();
        ch.query_raw(ODD).execute().await.unwrap();
        let copy = "INSERT INTO prune_stats (tbl, month, at) SELECT arrayJoin(?), 202211, 1";
        let names: Vec<&String> = wanted.keys().collect();
        ch.query(copy).bind(names).execute().await.unwrap();
        assert_eq!(kept_columns(ch).await.unwrap(), wanted);
    }
}
