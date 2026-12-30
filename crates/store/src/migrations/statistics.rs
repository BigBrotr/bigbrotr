//! The file `statistics.sql`: the tables that maintain can count again from the record, and the working tables of its jobs
//! (docs/spec/data.md#statistics-file). `migrate` makes a table new when its statement is another one than that which
//! made it, and says that it and those made from it are to be counted again; every other table keeps its rows.
//!
//! The numbers of a month that a prune removed are the one thing that no count gives again. They stand in the record as
//! rows of the table (docs/spec/data.md#prune-stats), which fit no other columns, so `migrate` refuses such a file.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use super::{Target, fingerprint, statements};
use crate::client::Client;
use crate::disk::OF_A_STEP;
use crate::ops::prune::statistics::{Copied, TABLES as KEPT, copies};
use crate::ops::rebuild::{self, Left};
use crate::pg::lock::{JobLock, Key};
use crate::pg::rows::{derived, job};
use crate::problem::OLD_RELEASE;
use crate::{Error, Store, ch_error, pg_error};

pub const STATISTICS: &str = include_str!("../../../../migrations/clickhouse/statistics.sql");

/// The runs of the file on this database, each with a row for every table that it left there. The newest run counts.
const LEDGER: &str = "CREATE TABLE IF NOT EXISTS schema_statistics (
  applied DateTime64(6) CODEC(LZ4),
  name    String CODEC(LZ4),
  sha256  String CODEC(LZ4),
  columns String CODEC(LZ4)
) ENGINE = MergeTree ORDER BY (applied, name)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1";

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

/// A table as a statement makes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Form {
    /// The fingerprint of the statement (docs/spec/data.md#fingerprint). Empty: a run makes the table new, or takes it
    /// away, and has not ended.
    sha256: String,
    /// The columns that a row has, each with its type, in their order.
    columns: String,
}

/// What a run changes.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Change<'a> {
    /// The statement of each table to make, by its name: every one on a new database.
    made: Vec<(&'a str, &'a str)>,
    /// The tables that the file has no more.
    gone: Vec<String>,
    /// Those of `made` that were there: they lose their rows.
    emptied: Vec<String>,
    /// The other tables that are made from one of `emptied` or `gone`: their rows stay until they are counted again.
    readers: Vec<String>,
    /// Those of `emptied` and `readers` that hold numbers now. A working table holds none, for each pass fills it.
    pub(super) counted_again: Vec<String>,
}

/// The tables of `file`, with the statement of each.
fn wanted(file: &str) -> BTreeMap<&str, (&str, Form)> {
    let mut tables = BTreeMap::new();
    for statement in statements(file) {
        let tokens: Vec<&str> = (fingerprint::tokens(statement.as_bytes()).into_iter())
            .filter_map(|token| std::str::from_utf8(token).ok())
            .collect();
        let form = Form {
            sha256: fingerprint::of(statement),
            columns: columns(&tokens),
        };
        if let Some(name) = tokens.iter().skip_while(|t| **t != "EXISTS").nth(1) {
            tables.insert(*name, (statement, form));
        }
    }
    tables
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
    let columns = |(name, (_, form)): (_, (_, Form))| (name, form.columns);
    wanted(STATISTICS).into_iter().map(columns).collect()
}

/// The columns, on this database, of each table of which the record holds the numbers of a removed month.
pub(crate) async fn kept_columns(ch: &Client) -> Result<BTreeMap<String, String>, Error> {
    let rows: Vec<(String, String)> = ch
        .query(
            "SELECT name, columns FROM schema_statistics WHERE applied = (SELECT max(applied) FROM schema_statistics) \
               AND name IN (SELECT tbl FROM prune_stats WHERE row = '')",
        )
        .fetch_all()
        .await
        .map_err(ch_error("read the columns of the removed months"))?;
    Ok(rows.into_iter().collect())
}

/// The tables as the newest run left them, none after a first run that stopped; `None`: no run has begun here.
async fn last(ch: &Client) -> Result<Option<BTreeMap<String, Form>>, Error> {
    let at = "read the ledger of the statistics";
    let exists: u64 = ch
        .query(
            "SELECT count() FROM system.tables WHERE database = currentDatabase() AND name = 'schema_statistics'",
        )
        .fetch_one()
        .await
        .map_err(ch_error(at))?;
    if exists == 0 {
        return Ok(None);
    }
    let tables: Vec<(String, String, String)> = ch
        .query(
            "SELECT name, sha256, columns FROM schema_statistics \
             WHERE applied = (SELECT max(applied) FROM schema_statistics)",
        )
        .fetch_all()
        .await
        .map_err(ch_error(at))?;
    let form = |(name, sha256, columns)| (name, Form { sha256, columns });
    Ok(Some(tables.into_iter().map(form).collect()))
}

/// What a run of `file` changes on this database, without `counted_again`; `None`: nothing.
pub(super) async fn change<'a>(ch: &Client, file: &'a str) -> Result<Option<Change<'a>>, Error> {
    let wanted = wanted(file);
    let last = last(ch).await?.unwrap_or_default();
    let made: Vec<_> = (wanted.iter())
        .filter(|(name, (_, form))| last.get(**name).is_none_or(|l| l.sha256 != form.sha256))
        .map(|(name, (statement, _))| (*name, *statement))
        .collect();
    let gone: Vec<String> = (last.keys())
        .filter(|name| !wanted.contains_key(name.as_str()))
        .cloned()
        .collect();
    if made.is_empty() && gone.is_empty() {
        return Ok(None);
    }
    let there = made.iter().filter(|(name, _)| last.contains_key(*name));
    let emptied: Vec<String> = there.map(|(name, _)| (*name).to_owned()).collect();
    let mut readers = with_readers(emptied.iter().chain(&gone).cloned().collect());
    readers.retain(|name| !emptied.contains(name) && !gone.contains(name));
    Ok(Some(Change {
        made,
        gone,
        emptied,
        readers: readers.into_iter().collect(),
        counted_again: Vec::new(),
    }))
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

/// Gives `change` the tables that it counts again, and refuses one that would lose the numbers of removed months: those of
/// a table that gets other columns, or that the file has no more. The columns are compared and not the statements, because
/// a row fits a table with another key or codec.
pub(super) async fn check(store: &Store, file: &str, change: &mut Change<'_>) -> Result<(), Error> {
    if change.emptied.is_empty() && change.gone.is_empty() {
        return Ok(());
    }
    let held = derived::names(store.postgres()).await?;
    let mut names: Vec<String> = (change.emptied.iter().chain(&change.readers))
        .filter(|name| held.contains(name))
        .cloned()
        .collect();
    names.sort();
    change.counted_again = names;

    let wanted = wanted(file);
    let last = last(store.clickhouse()).await?.unwrap_or_default();
    let mut lost = Vec::new();
    for table in KEPT.iter().map(|kept| kept.table) {
        let to = wanted.get(table).map(|(_, form)| &form.columns);
        if last.get(table).is_none_or(|form| Some(&form.columns) == to) {
            continue;
        }
        let months = copies(store, table).await?;
        let shown = |copy: &Copied| rebuild::shown(&copy.month.to_string());
        lost.extend(match months.as_slice() {
            [] => None,
            [one] => Some((table, shown(one))),
            [first, .., last] => {
                let (first, last) = (shown(first), shown(last));
                Some((table, format!("{} months, {first} to {last}", months.len())))
            }
        });
    }
    if lost.is_empty() {
        return Ok(());
    }
    let tables: Vec<String> = (lost.iter())
        .map(|(table, months)| format!("{table} ({months})"))
        .collect();
    let gives_up = (lost.iter())
        .map(|(table, _)| format!("\nbigbrotr rebuild {table} --drop-removed --confirm={table}"));
    Err(Error::MigrateRefused {
        reason: format!(
            "this release has other columns in tables of the statistics, and the numbers of months that a prune removed \
             stand only in rows of the old ones: {}",
            tables.join("; ")
        ),
        fix: format!(
            "{OLD_RELEASE}\nthat release goes on with every number; or give up those of these months there, then upgrade \
             again:{}",
            gives_up.collect::<String>()
        ),
    })
}

/// Makes what `change` says. A run that stops leaves an open row, so the next one makes the same tables again, also that
/// of the build before; and the tables that lose their rows wait for their count from before the first change, so none of
/// them is ever empty and `ok`.
pub(super) async fn apply(
    store: &Store,
    file: &str,
    change: &Change<'_>,
    target: &Target,
) -> Result<(), Error> {
    let ch = store.clickhouse();
    let there = last(ch).await?;
    // Before the first table: with no ledger the tables that are there are those of this file.
    ch.query_raw(LEDGER)
        .execute()
        .await
        .map_err(ch_error("create the ledger of the statistics"))?;
    let is_new = there.is_none();
    // To the end of the run; on a new database nobody counts.
    let mut locks = Vec::new();
    if let Some(mut open) = there {
        // The one of a prune first: it can wait for the others.
        for key in [Key::PRUNE, Key::DAY_JOB, Key::DAY_PASS] {
            locks.push(no_count_beside(store, key).await?);
        }
        let made = change.made.iter().map(|(name, _)| *name);
        for name in made.chain(change.gone.iter().map(String::as_str)) {
            open.entry(name.to_owned()).or_default().sha256.clear();
        }
        write(ch, open.iter().map(|(name, form)| (name.as_str(), form))).await?;
        wait_for_count(store, change).await?;
    }
    for (name, statement) in &change.made {
        let mut statement = target.statement(statement);
        if !is_new {
            let (from, to) = ("CREATE TABLE IF NOT EXISTS", "CREATE OR REPLACE TABLE");
            statement = statement.replacen(from, to, 1);
        }
        of_any_size(ch, &statement, format!("make the table {name}")).await?;
    }
    for name in &change.gone {
        for end in OF_A_STEP.iter().chain(&[""]) {
            let table = format!("{name}{end}");
            let sql = format!("DROP TABLE IF EXISTS `{table}` SYNC");
            of_any_size(ch, &sql, format!("drop the table {table}")).await?;
        }
    }
    let wanted = wanted(file);
    write(ch, wanted.iter().map(|(name, (_, form))| (*name, form))).await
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

async fn write<'a>(
    ch: &Client,
    tables: impl Iterator<Item = (&'a str, &'a Form)>,
) -> Result<(), Error> {
    let tables: Vec<(&str, &str, &str)> = tables
        .map(|(name, form)| (name, form.sha256.as_str(), form.columns.as_str()))
        .collect();
    ch.query("INSERT INTO schema_statistics \
         SELECT (SELECT greatest(now64(6), max(applied) + INTERVAL 1 MICROSECOND) FROM schema_statistics), t.1, t.2, t.3 \
         FROM (SELECT arrayJoin(?) AS t)")
        .bind(tables)
        .execute()
        .await
        .map_err(ch_error("write the ledger of the statistics"))
}

/// The state that a restore leaves, whose tables are empty too: no day done, and a queued rebuild. A table that keeps its
/// rows keeps its day with them, and of one that goes there is no state.
async fn wait_for_count(store: &Store, change: &Change<'_>) -> Result<(), Error> {
    let at = "write the state of the statistics";
    let mut connection = crate::pg::Connection::new(store.pg_config.clone(), None);
    let tx = connection.client().await?.transaction().await;
    let tx = tx.map_err(pg_error(at))?;
    let mut rows = rebuild::statistics_lost(&tx, &change.emptied, Left::Nothing).await?;
    rows.extend(rebuild::statistics_lost(&tx, &change.readers, Left::Rows).await?);
    let jobs: Vec<String> = rows
        .iter()
        .map(|row| format!("rebuild:{}", row.tbl))
        .collect();
    job::queue(&tx, &jobs, &serde_json::json!({ "cause": "schema" })).await?;
    let gone: Vec<String> = change
        .gone
        .iter()
        .map(|name| format!("rebuild:{name}"))
        .collect();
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

    // Property: the columns that decide whether the rows of a removed month fit are those that the engine has, by name, type
    // and order, without what it computes and without an index. Source of truth: `system.columns`.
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
        db.clickhouse().query_raw(ODD).execute().await.unwrap();
        let has: Vec<(String, String)> = db
            .clickhouse()
            .query(
                "SELECT table, arrayStringConcat(groupArray(concat(name, ' ', type)), ', ') FROM (\
                   SELECT table, name, type FROM system.columns WHERE database = currentDatabase() \
                   AND default_kind NOT IN ('ALIAS', 'MATERIALIZED') ORDER BY table, position) GROUP BY table",
            )
            .fetch_all()
            .await
            .unwrap();
        let has: BTreeMap<String, String> = has.into_iter().collect();
        let file = format!("{STATISTICS}\n{ODD}");
        let wanted = wanted(&file);
        assert_eq!(wanted.len(), statements(STATISTICS).len() + 1);
        let tokens = |text: &str| -> Vec<String> {
            let tokens = fingerprint::tokens(text.as_bytes()).into_iter();
            tokens
                .map(|t| String::from_utf8(t.to_vec()).unwrap())
                .collect()
        };
        for (name, (_, form)) in wanted {
            assert_eq!(tokens(&form.columns), tokens(&has[name]), "{name}");
        }
    }
}
