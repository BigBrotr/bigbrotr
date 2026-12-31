//! The rows of a step go in place whole (docs/spec/statistics.md#in-place): a step fills `<table>_next`, and one
//! statement puts it in place, so a reader sees the table before the step or after it, never between. A failure before
//! that statement leaves the table as it was, and the step runs again from `next`.
//!
//! The rows of `<table>_next` are no result before that statement, so no insert into it is synced: `settle` puts them on
//! the disk once, when all are there (docs/spec/statistics.md#settle).
//!
//! No statement here waits for the go-ahead, and all but the merge of `settle` move parts and read at most one row:
//! between the mark of a `sum` table and its checkpoint no pause may fall (docs/spec/statistics.md#sum-once), so `settle`
//! comes before the mark.
//!
//! A person can remove an author while a step has the rows of that author in `<table>_next`. So a step whose rows count
//! the insert days up to `day` takes such an author out before it puts them in place, and again after it: a removal can
//! begin between the two (docs/spec/data.md#stays-removed).

use bigbrotr_store::Store;
use bigbrotr_store::disk::WORKING;
use bigbrotr_store::disk_sync::after_exchange;
use bigbrotr_store::ops::doctor::Day;
use bigbrotr_store::ops::prune::author;

use super::{Session, failed, open};
use crate::Error;
use crate::stats::sql;

/// Every statement that can remove a partition or a table passes the engine's drop limits
/// (docs/spec/data.md#drop-limits).
const NO_DROP_LIMIT: &str = "SETTINGS max_partition_size_to_drop = 0, max_table_size_to_drop = 0";

/// The `<table>_next` that `next` made for one step. A step never begins on the rows of an earlier one. Its rows are not
/// synced: `settle` takes it before they go in place.
#[derive(Debug)]
#[must_use = "the rows of a step are in the table only once `<table>_next` is put in place"]
pub struct Next {
    table: &'static str,
}

/// A `<table>_next` whose rows are on the disk. Each way to put it in place takes it, so its rows go in place once.
#[derive(Debug)]
#[must_use = "the rows of a step are in the table only once `<table>_next` is put in place"]
pub struct Settled {
    table: &'static str,
}

/// The table that gets the rows of each slice of a fill (docs/spec/statistics.md#slice-cut).
#[derive(Clone, Copy, Debug)]
pub enum Target {
    /// A working table, which `renew` made new for this run.
    Working(&'static str),
    /// The `<table>_next` of a step, which `next` made new.
    Next(&'static str),
    /// The `<table>_part` of a step, which `part` made new.
    Part(&'static str),
}

impl Target {
    /// The table of the step.
    pub(super) fn table(self) -> &'static str {
        match self {
            Target::Working(table) | Target::Next(table) | Target::Part(table) => table,
        }
    }

    /// The table that gets the rows: `<table>_slice` is a copy of it with no row.
    fn name(self) -> String {
        match self {
            Target::Working(table) => table.to_owned(),
            Target::Next(table) => format!("{table}_next"),
            Target::Part(table) => format!("{table}_part"),
        }
    }
}

/// The settings of a `<table>_next`, and of the `<table>_slice` that is a copy of it: no insert is synced, each merge is,
/// and the merge of `settle` waits as long as an earlier one of the table takes: after the 120 s of the engine a step of
/// hours would fail at its end.
const LOOSE: &str = "SETTINGS fsync_after_insert = 0, fsync_part_directory = 0, \
                     min_rows_to_fsync_after_merge = 1, lock_acquire_timeout_for_background_operations = 86400";

/// Makes `<table>_next` new for a step of `table`: with the columns, the engine and the settings that `table` has now,
/// but for the syncs, and no row of an earlier step. The name is one of the program, never an input: the engine takes no
/// parameter as the source table of `CREATE TABLE … AS` or of `ALTER TABLE … FROM`.
pub async fn next(store: &Store, table: &'static str) -> Result<Next, Error> {
    // A run that stopped in `exchange` left it: the old table, or parts of the `<table>_next` that goes here.
    drop_aside(store, table, "whole").await?;
    empty_copy(store, table, table, "next", LOOSE).await?;
    Ok(Next { table })
}

/// Puts the rows of `next`, which are all there, on the disk: one merge of each partition, also of one with one part.
pub async fn settle(store: &Store, next: Next) -> Result<Settled, Error> {
    let Next { table } = next;
    merge(store, table).await?;
    Ok(Settled { table })
}

async fn merge(store: &Store, table: &str) -> Result<(), Error> {
    // An engine that can merge nothing says so, and the rows do not go in place.
    let merge = format!("OPTIMIZE TABLE {table}_next FINAL SETTINGS optimize_throw_if_noop = 1");
    run(store, &merge, table, "settle").await
}

/// Takes the removed authors out of `<table>_next`. The counts of others that this writes come after the merge of `settle`,
/// and no insert into `<table>_next` is synced, so they get a merge of their own. A delete there is synced as a merge is.
async fn without_removed(store: &Store, table: &str, day: Day) -> Result<(), Error> {
    if author::take_out(store, table, &format!("{table}_next"), day).await? {
        merge(store, table).await?;
    }
    Ok(())
}

/// Gives the next statement of a fill of `target` a `<table>_slice` with no row. The one of a statement of this session
/// that ended well is emptied, because the engine writes each new table to the disk. Any other is made new: a failed
/// statement can leave whole blocks in it, one whose client is gone can still write, and that of `<table>_part` can have
/// other columns than that of `<table>_next`.
pub(super) async fn slice(store: &Store, session: &Session, target: Target) -> Result<(), Error> {
    let (table, name) = (target.table(), target.name());
    if session.take_slice(table, &name) {
        let empty = format!("TRUNCATE TABLE {table}_slice {NO_DROP_LIMIT}");
        return run(store, &empty, table, "empty_slice").await;
    }
    empty_copy(store, &name, table, "slice", "").await
}

/// Adds the rows of `<table>_slice`, whose statement ended well, to `target`, all at once.
pub(super) async fn add_slice(
    store: &Store,
    session: &Session,
    target: Target,
) -> Result<(), Error> {
    let (table, name) = (target.table(), target.name());
    let add = format!("ALTER TABLE {name} ATTACH PARTITION ALL FROM {table}_slice");
    run(store, &add, table, "add_slice").await?;
    leave_slice(session, target);
    Ok(())
}

/// Leaves `<table>_slice`, whose statement ended well, to the next statement: nobody needs its rows any more.
pub(super) fn leave_slice(session: &Session, target: Target) {
    session.free_slice(target.table(), target.name());
}

/// The step of an insert day: adds the rows of `<table>_next` to the table, all at once. An empty `<table>_next` changes
/// nothing.
pub async fn attach(store: &Store, next: Settled, day: Day) -> Result<(), Error> {
    let table = next.table;
    without_removed(store, table, day).await?;
    let attach = format!("ALTER TABLE {table} ATTACH PARTITION ALL FROM {table}_next");
    run(store, &attach, table, "attach").await?;
    author::take_out(store, table, table, day).await?;
    Ok(())
}

/// The run of a month of a monthly table (`PARTITION BY month`): the rows of the month in `<table>_next` replace those of
/// the table. `partition` is the id of the month, the value of the column `month`: `YYYYMM`, or `YYYYMMDD` for a `Date`.
/// With no such row the month of the table is dropped: the engine refuses to replace a partition from an empty one
/// (docs/spec/statistics.md#month-replace).
pub async fn replace_partition(
    store: &Store,
    next: Settled,
    partition: u32,
    day: Day,
) -> Result<(), Error> {
    let table = next.table;
    without_removed(store, table, day).await?;
    let kind = format!("{table}.month");
    let sql = format!("SELECT 1 FROM {table}_next WHERE _partition_id = {{id:String}} LIMIT 1");
    let new = open(store, &sql, &[("id", partition.to_string().into())], &kind)?
        .fetch_optional::<u8>()
        .await
        .map_err(failed(&kind))?;
    let change = if new.is_some() {
        format!("REPLACE PARTITION ID '{partition}' FROM {table}_next")
    } else {
        format!("DROP PARTITION ID '{partition}'")
    };
    let sql = format!("ALTER TABLE {table} {change} {NO_DROP_LIMIT}");
    run(store, &sql, table, "replace").await?;
    author::take_out(store, table, table, day).await?;
    Ok(())
}

/// The step of a whole table: a new copy of the table takes the parts of `<table>_next` and becomes the table, and the old
/// one is dropped. Not `<table>_next` itself: its inserts are not synced, and beside the part that `settle` left it has
/// those that the merge replaced, which a power loss can break and a start would take for lost rows. The exchange is on the
/// disk when it returns, as the caller then writes the state of the table.
pub async fn exchange(store: &Store, next: Settled, day: Day) -> Result<(), Error> {
    let table = next.table;
    without_removed(store, table, day).await?;
    empty_copy(store, table, table, "whole", "").await?;
    let attach = format!("ALTER TABLE {table}_whole ATTACH PARTITION ALL FROM {table}_next");
    run(store, &attach, table, "whole").await?;
    swap(store, table, "whole").await?;
    run(store, &after_exchange(table), table, "exchanged").await?;
    let drop = format!("DROP TABLE {table}_next {NO_DROP_LIMIT}");
    run(store, &drop, table, "drop_next").await?;
    author::take_out(store, table, table, day).await?;
    Ok(())
}

/// Puts `<table>_<name>` in the place of the table, and drops the old one.
async fn swap(store: &Store, table: &str, name: &str) -> Result<(), Error> {
    let swap = format!("EXCHANGE TABLES {table}_{name} AND {table}");
    run(store, &swap, table, "exchange").await?;
    let drop = format!("DROP TABLE {table}_{name} {NO_DROP_LIMIT}");
    run(store, &drop, table, "drop_old").await
}

/// Makes `<table>_part` new: `form` gives its columns and an engine that loses no part of a key: the rows of one key stay
/// apart, or the engine adds them up, until the last statement of the step reads them (docs/spec/statistics.md#parts).
pub(crate) async fn part(store: &Store, table: &str, form: &str) -> Result<(), Error> {
    drop_part(store, table).await?;
    // The parts that a merge replaced go at once: nobody restores a working table after a power loss.
    let create = format!(
        "CREATE TABLE {table}_part {form} SETTINGS storage_policy = 'derived', old_parts_lifetime = 0"
    );
    run(store, &create, table, "create_part").await
}

/// Drops the `<table>_part` of a step that ended, or of a run that stopped. No migration and no person makes a table of
/// this name.
pub(crate) async fn drop_part(store: &Store, table: &str) -> Result<(), Error> {
    let drop = format!("DROP TABLE IF EXISTS {table}_part {NO_DROP_LIMIT}");
    run(store, &drop, table, "drop_part").await
}

/// Drops the `<table>_slice` that the last fill of `table` left.
pub(crate) async fn drop_slice(store: &Store, session: &Session, table: &str) -> Result<(), Error> {
    session.take_slice(table, table);
    let drop = format!("DROP TABLE IF EXISTS {table}_slice {NO_DROP_LIMIT}");
    run(store, &drop, table, "drop_slice").await
}

/// Drops the partitions `partitions`, values of a number, of `table`; with none it sends nothing.
pub(crate) async fn drop_partitions(
    store: &Store,
    table: &str,
    partitions: &[u32],
) -> Result<(), Error> {
    if partitions.is_empty() {
        return Ok(());
    }
    let drops: Vec<String> = partitions
        .iter()
        .map(|partition| format!("DROP PARTITION ID '{partition}'"))
        .collect();
    let sql = format!("ALTER TABLE {table} {} {NO_DROP_LIMIT}", drops.join(", "));
    run(store, &sql, table, "drop_partitions").await
}

/// The dictionary of `canon_was`, and the file that makes it.
pub(in crate::stats) const CANON_WAS: &str = "canon_was";

/// Makes the relay map of the version `version` a dictionary beside the loaded one.
pub(in crate::stats) async fn canon_was(store: &Store, version: i32) -> Result<(), Error> {
    let database: String = open(store, "SELECT currentDatabase()", &[], CANON_WAS)?
        .fetch_one()
        .await
        .map_err(failed(CANON_WAS))?;
    let create = sql::load(CANON_WAS)?
        .replace("{{database}}", &format!("`{database}`"))
        .replace("{{version}}", &version.to_string());
    run(store, &create, CANON_WAS, "create").await
}

/// Sets `<table>_next` aside as `<table>_<name>`.
pub(in crate::stats) async fn aside(store: &Store, next: Next, name: &str) -> Result<(), Error> {
    let table = next.table;
    drop_aside(store, table, name).await?;
    let rename = format!("RENAME TABLE {table}_next TO {table}_{name}");
    run(store, &rename, table, &format!("set_{name}")).await
}

/// Drops `name`, a table or the dictionary that a job made for itself.
pub(in crate::stats) async fn drop_left(
    store: &Store,
    session: &Session,
    name: &str,
) -> Result<(), Error> {
    let drop = match name.strip_suffix("_slice") {
        Some(table) => return drop_slice(store, session, table).await,
        None if name == CANON_WAS => format!("DROP DICTIONARY IF EXISTS {CANON_WAS}"),
        None => format!("DROP TABLE IF EXISTS {name} {NO_DROP_LIMIT}"),
    };
    run(store, &drop, name, "drop_left").await
}

async fn drop_aside(store: &Store, table: &str, name: &str) -> Result<(), Error> {
    let drop = format!("DROP TABLE IF EXISTS {table}_{name} {NO_DROP_LIMIT}");
    run(store, &drop, table, &format!("drop_{name}")).await
}

/// Makes the working table `table` new, with no row, before its first fill, and never truncates it: a statement whose
/// client is gone runs on in the engine, and its late blocks follow the old table, which is dropped
/// (docs/spec/statistics.md#working-new).
pub async fn renew(store: &Store, table: &'static str) -> Result<(), Error> {
    debug_assert!(WORKING.contains(&table), "{table} is no working table");
    empty_copy(store, table, table, "next", "").await?;
    swap(store, table, "next").await
}

/// Makes `<table>_<name>` new: the columns, the engine and the settings of `like`, but for those that `settings` names,
/// and no row.
async fn empty_copy(
    store: &Store,
    like: &str,
    table: &str,
    name: &str,
    settings: &str,
) -> Result<(), Error> {
    let drop = format!("DROP TABLE IF EXISTS {table}_{name} {NO_DROP_LIMIT}");
    run(store, &drop, table, &format!("drop_{name}")).await?;
    let create = format!("CREATE TABLE {table}_{name} AS {like} {settings}");
    run(store, &create, table, &format!("create_{name}")).await
}

async fn run(store: &Store, sql: &str, table: &str, what: &str) -> Result<(), Error> {
    let kind = format!("{table}.{what}");
    open(store, sql, &[], &kind)?
        .execute()
        .await
        .map_err(failed(&kind))
}
