//! The tables of PostgreSQL as files, and back: the text of `COPY`, packed with zstd, in pieces that fit in the memory of
//! maintain. A piece can end inside a row, so the files of a table are read one after the other.

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use tokio_postgres::Client;

use super::list::{Draft, Rows, good};
use super::place::Target;
use super::rows::file_name;
use crate::tables::{Saved, saved};
use crate::{Engine, Error, count, pg_error};

/// The text of one file before it is packed (start value).
const PIECE: usize = 8 << 20;

/// The tables that are saved, each after the ones that it names: so they are in `tables`, and so they come back.
pub(super) fn tables() -> impl Iterator<Item = &'static str> {
    let ours = saved(Saved::Whole).filter(|t| t.engine == Engine::Postgres);
    ours.map(|t| t.name)
}

/// Writes every table into the files of `draft`, all as they were at one moment.
pub(super) async fn save(pg: &Client, draft: &Draft<'_>) -> Result<Vec<Rows>, Error> {
    pg.batch_execute("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
        .map_err(pg_error("begin the copy of PostgreSQL"))?;
    let mut all = Vec::new();
    for table in tables() {
        all.push(save_one(pg, draft, table).await?);
    }
    pg.batch_execute("COMMIT")
        .await
        .map_err(pg_error("end the copy of PostgreSQL"))?;
    Ok(all)
}

async fn save_one(pg: &Client, draft: &Draft<'_>, table: &str) -> Result<Rows, Error> {
    let at = || pg_error(format!("copy the table {table}"));
    let mut all = Rows {
        table: table.to_owned(),
        columns: columns(pg, table).await?,
        rows: 0,
        files: Vec::new(),
    };
    let copy = format!("COPY {} TO STDOUT", named(&all));
    let mut answer = std::pin::pin!(pg.copy_out(&copy).await.map_err(at())?);
    let mut text = Vec::new();
    loop {
        let block = answer.next().await.transpose().map_err(at())?;
        text.extend_from_slice(block.as_deref().unwrap_or_default());
        if block.is_some() && text.len() < PIECE {
            continue;
        }
        if !text.is_empty() {
            // A row ends with the one line end that the text has: those inside a value are written `\n`.
            all.rows += count(text.iter().filter(|b| **b == b'\n').count());
            let packed = zstd::encode_all(text.as_slice(), 0).map_err(|e| Error::BackupFailed {
                detail: format!("pack the table {table}: {e}"),
                fix: "the next night saves it again".to_owned(),
            })?;
            text.clear();
            let name = file_name(table, all.files.len(), "copy.zst");
            all.files.push(draft.put(name, packed.into()).await?);
        }
        if block.is_none() {
            return Ok(all);
        }
    }
}

/// Fills the table of `all` with its files from `folder`, in place of the rows that it has, on the transaction of `pg`.
pub(super) async fn load(
    pg: &Client,
    target: &Target,
    folder: &str,
    all: &Rows,
) -> Result<(), Error> {
    let table = all.table.as_str();
    let at = || pg_error(format!("load the table {table}"));
    let copy = format!("COPY {} FROM STDIN", named(all));
    let mut into = std::pin::pin!(pg.copy_in::<_, Bytes>(&copy).await.map_err(at())?);
    for file in &all.files {
        let Some(packed) = good(target, folder, file).await? else {
            return Err(broken(table, &format!("{folder}/{} is damaged", file.name)));
        };
        let text = zstd::decode_all(&packed[..]).map_err(|e| broken(table, &e))?;
        into.send(text.into()).await.map_err(at())?;
    }
    let rows = into.finish().await.map_err(at())?;
    if rows != all.rows {
        let why = format!("{rows} rows came, and the list says {}", all.rows);
        return Err(broken(table, &why));
    }
    Ok(())
}

/// The columns that have a value of their own; none when there is no such table.
pub(super) async fn columns(pg: &Client, table: &str) -> Result<Vec<String>, Error> {
    let rows = pg
        .query(
            "SELECT attname::text FROM pg_attribute WHERE attrelid = to_regclass($1) \
             AND attnum > 0 AND NOT attisdropped AND attgenerated = '' ORDER BY attnum",
            &[&table],
        )
        .await
        .map_err(pg_error(format!("read the columns of {table}")))?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

fn named(all: &Rows) -> String {
    format!("\"{}\" (\"{}\")", all.table, all.columns.join("\", \""))
}

fn broken(table: &str, why: &dyn std::fmt::Display) -> Error {
    Error::RestoreFailed {
        detail: format!("the table {table} of PostgreSQL: {why}"),
        fix: "take an earlier night: bigbrotr restore lists them".to_owned(),
    }
}
