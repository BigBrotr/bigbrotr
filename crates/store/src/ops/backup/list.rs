//! `bigbrotr backup list` (docs/spec/cli.md#backup): the complete backups at the target, newest first, from their
//! manifests alone. A folder with no `BACKUP.json` (a backup that did not end, or a folder that is no backup) is not
//! listed; a `BACKUP.json` that is not the manifest of its folder ends the command with exit 1. It writes nothing at
//! the target and takes no lock: a manifest is written last and whole, so a backup that runs now is not listed yet.
//! It reads the target through this process alone and does not write the named collection either
//! (`Target::write_collection`).

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::manifest::Manifest;
use super::manifest_of;
use super::target::Target;
use crate::lookup::cursor;
use crate::{Error, Store, pg_error};

/// `bigbrotr.backup.list/1`: a page of the list form (docs/spec/cli.md#json-contract).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListDoc {
    pub format: ListFormat,
    pub ok: bool,
    /// The target without credentials or query.
    pub target: String,
    /// The `--cursor` of the next page; `null` on the last one.
    pub next: Option<String>,
    pub items: Vec<Item>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ListFormat {
    #[serde(rename = "bigbrotr.backup.list/1")]
    V1,
}

/// One complete backup.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Item {
    pub id: String,
    pub tag: Option<String>,
    /// `bytes_written` of its manifest: its own pieces, PostgreSQL files and config files.
    pub bytes_written: u64,
    /// The pieces that its manifest names, and how many of them earlier backups wrote.
    pub pieces: u64,
    pub pieces_shared: u64,
    /// The partitions whose last proof in `backup_proof` passed on the piece that this manifest names.
    pub verified_partitions: u64,
    /// The partitions that its manifest names.
    pub partitions: u64,
}

/// The refusal of a `--cursor` that no page of this list printed: the binary gives it the problem type
/// `cursor-filter-mismatch` (docs/spec/api.md#errors), as every list.
pub const NOT_ITS_CURSOR: &str = "the cursor is not one of the backups at this target";

/// Every complete backup on one page (`restore --list`).
pub async fn run(store: &Store, target: &Target) -> Result<ListDoc, Error> {
    let ids = target.children("backups").await?;
    Ok(read(store, target, &ids, usize::MAX).await?.0)
}

/// The page of `limit` backups older than the one of the cursor `after`, the `next` of an earlier page. It reads the
/// manifests of the page and one more, so `next` is `null` on the last page. A backup that ends between two pages is
/// newer than each backup of the first page, so no later page has it.
pub async fn page(
    store: &Store,
    target: &Target,
    limit: usize,
    after: Option<&str>,
) -> Result<ListDoc, Error> {
    let filter = cursor::Fields::from([("backups", target.shown().into())]);
    let hash = cursor::hash(&filter);
    let after: Option<String> = after
        .map(|c| {
            cursor::key(c, &hash).ok_or_else(|| Error::BackupRefused {
                reason: NOT_ITS_CURSOR.to_owned(),
                fix: "run the command again without --cursor".to_owned(),
            })
        })
        .transpose()?;
    let mut ids = target.children("backups").await?;
    ids.retain(|id| after.as_ref().is_none_or(|a| id < a));
    let (mut doc, more) = read(store, target, &ids, limit).await?;
    doc.next = doc
        .items
        .last()
        .filter(|_| more)
        .map(|last| cursor::next(&last.id, &hash));
    Ok(doc)
}

/// The newest `limit` complete backups of the folders `ids` (in their order, newest last), and whether an older one
/// follows.
async fn read(
    store: &Store,
    target: &Target,
    ids: &[String],
    limit: usize,
) -> Result<(ListDoc, bool), Error> {
    let ok_pieces = ok_pieces(store).await?;
    let mut doc = ListDoc {
        format: ListFormat::V1,
        ok: true,
        target: target.shown().to_owned(),
        next: None,
        items: Vec::new(),
    };
    for id in ids.iter().rev() {
        let Some(m) = manifest_of(target, id).await? else {
            continue;
        };
        if doc.items.len() == limit {
            return Ok((doc, true));
        }
        doc.items.push(item(&m, &ok_pieces));
    }
    Ok((doc, false))
}

/// The piece of the last proof of each partition, where it passed.
async fn ok_pieces(store: &Store) -> Result<BTreeMap<(String, String), String>, Error> {
    let pg = store.postgres();
    // `restore --list` on a new host runs on empty engines: no `backup_proof` table, so no proof
    // (docs/spec/deploy.md#restore, step 6).
    let proofs: bool = pg
        .query_one("SELECT to_regclass('backup_proof') IS NOT NULL", &[])
        .await
        .map_err(pg_error("look for backup_proof"))?
        .get(0);
    if !proofs {
        return Ok(BTreeMap::new());
    }
    let rows = pg
        .query(
            "SELECT tbl, partition, piece FROM backup_proof WHERE result = 'ok' AND tbl NOT LIKE 'pg:%'",
            &[],
        )
        .await
        .map_err(pg_error("read backup_proof"))?;
    Ok(rows
        .iter()
        .map(|r| ((r.get(0), r.get(1)), r.get(2)))
        .collect())
}

fn item(m: &Manifest, ok_pieces: &BTreeMap<(String, String), String>) -> Item {
    let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    let named: BTreeSet<&str> = m.tables.iter().map(|e| e.piece.as_str()).collect();
    let own = format!("/{}", m.id);
    let verified = m
        .tables
        .iter()
        .filter(|e| ok_pieces.get(&(e.table.clone(), e.partition.clone())) == Some(&e.piece))
        .count();
    Item {
        id: m.id.clone(),
        tag: m.tag.clone(),
        bytes_written: m.bytes_written,
        pieces: count(named.len()),
        pieces_shared: count(named.iter().filter(|p| !p.ends_with(&own)).count()),
        verified_partitions: count(verified),
        partitions: count(m.tables.len()),
    }
}
