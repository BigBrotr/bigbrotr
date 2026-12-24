//! `bigbrotr backup list` (docs/spec/cli.md#backup): the complete backups at the target, newest first, and what is known
//! of each, from the target alone: the manifests, the proofs beside them and one listing of the files. So the words are
//! the same on the machine that made them and on one with empty engines. A folder with no `BACKUP.json` (a backup that did not end, or a folder that is no backup) is not
//! listed; a `BACKUP.json` that is not the manifest of its folder ends the command with exit 1. It writes nothing at
//! the target and takes no lock: a manifest is written last and whole, so a backup that runs now is not listed yet.
//! The target is read through this process alone, and the named collection is not written either
//! (`Target::write_collection`).

use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use bigbrotr_core::unix_ms;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::manifest::Manifest;
use super::manifest_of;
use super::piece::Pieces;
use super::proof::{BadPart, Known, Proofs, Trust, known};
use super::target::Target;
use crate::Error;
use crate::lookup::cursor;

// docs/spec/cli.md#json-contract.
/// `bigbrotr.backups/1`: a page of the list form.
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
    #[serde(rename = "bigbrotr.backups/1")]
    V1,
}

/// One complete backup.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Item {
    /// The id of the backup: its start in UTC, to the minute.
    pub id: String,
    /// The tag of the backup; null with none.
    pub tag: Option<String>,
    /// `bytes_written` of its manifest: its own pieces, PostgreSQL files and config files.
    pub bytes_written: u64,
    /// The pieces that its manifest names, and how many of them earlier backups wrote.
    pub pieces: u64,
    /// Those of the pieces that earlier backups wrote.
    pub pieces_shared: u64,
    /// The partitions and the PostgreSQL files that its manifest names.
    pub parts: u64,
    /// Those of the parts that came back whole in their last proof, on this backup or on another one with the same piece.
    pub proven: u64,
    pub trust: Trust,
    /// The parts that a restore does not get as they were written, by their last proof or for want of a file.
    pub damaged: Vec<BadPart>,
    /// The one to restore: the newest backup with no known damage; when each one has some, the newest whose damage is a
    /// matter of single months, which a restore leaves out.
    pub take: bool,
}

/// The refusal of a `--cursor` that no page of this list printed: the binary gives it the problem type
/// `cursor-filter-mismatch` (docs/spec/api.md#errors), as every list.
pub const NOT_ITS_CURSOR: &str = "the cursor is not one of the backups at this target";

/// The page of `limit` backups older than the one of the cursor `after`, the `next` of an earlier page. It reads one
/// manifest more than the page has, so `next` is `null` on the last page. A backup that ends between two pages is
/// newer than each backup of the first page, so no later page has it.
pub async fn page(target: &Target, limit: usize, after: Option<&str>) -> Result<ListDoc, Error> {
    let filter = cursor::Fields::from([("backups", target.shown().into())]);
    let hash = cursor::hash(&filter);
    let after: Option<String> = after
        .map(|c| {
            cursor::key(c, &hash).map_err(|_| Error::BackupRefused {
                reason: NOT_ITS_CURSOR.to_owned(),
                fix: "run the command again without --cursor".to_owned(),
            })
        })
        .transpose()?;
    let ids = target.children("backups").await?;
    let folders: Vec<&str> = ids.iter().map(String::as_str).collect();
    let known = What {
        proofs: Proofs::read(target, &folders, unix_ms(SystemTime::now())).await?,
        pieces: Pieces::read(target).await?,
        files: target.files("backups").await?,
    };
    let take = take(target, &ids, &known).await?;
    let mut doc = ListDoc {
        format: ListFormat::V1,
        ok: true,
        target: target.shown().to_owned(),
        next: None,
        items: Vec::new(),
    };
    let older = ids
        .iter()
        .filter(|id| after.as_ref().is_none_or(|a| *id < a));
    for id in older.rev() {
        let Some(m) = manifest_of(target, id).await? else {
            continue;
        };
        if doc.items.len() == limit {
            doc.next = doc.items.last().map(|last| cursor::next(&last.id, &hash));
            break;
        }
        doc.items.push(item(&m, &known, take.as_deref()));
    }
    Ok(doc)
}

/// What the target says of its backups: the proofs, the pieces, and the files under `backups/`.
struct What {
    proofs: Proofs,
    pieces: Pieces,
    files: BTreeMap<String, u64>,
}

impl What {
    fn of(&self, m: &Manifest) -> Known {
        known(m, &self.proofs, &self.pieces, &self.files)
    }
}

/// The backup of the folders `ids` (newest last) to restore (`Item::take`).
async fn take(target: &Target, ids: &[String], what: &What) -> Result<Option<String>, Error> {
    let mut months_only = None;
    for id in ids.iter().rev() {
        let Some(m) = manifest_of(target, id).await? else {
            continue;
        };
        let known = what.of(&m);
        if known.damaged.is_empty() {
            return Ok(Some(m.id));
        }
        if known.months_only {
            months_only.get_or_insert(m.id);
        }
    }
    Ok(months_only)
}

fn item(m: &Manifest, what: &What, take: Option<&str>) -> Item {
    let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    let named: BTreeSet<&str> = m.tables.iter().map(|e| e.piece.as_str()).collect();
    let own = format!("/{}", m.id);
    let known = what.of(m);
    Item {
        id: m.id.clone(),
        tag: m.tag.clone(),
        bytes_written: m.bytes_written,
        pieces: count(named.len()),
        pieces_shared: count(named.iter().filter(|p| !p.ends_with(&own)).count()),
        parts: known.parts,
        proven: known.proven,
        trust: known.trust,
        damaged: known.damaged,
        take: take == Some(m.id.as_str()),
    }
}
