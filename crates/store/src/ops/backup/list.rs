//! `bigbrotr backup list` (docs/spec/cli.md#backup): the complete backups at the target, the latest first, and what is known
//! of each, from the target alone: the manifests, the proofs beside them and one listing of the files. So the words are
//! the same on the machine that made them and on one with empty engines. A folder with no `BACKUP.json` (a backup that did
//! not end, or a folder that is no backup) is not listed; one whose `BACKUP.json` does not read is named and holds back no
//! other: this is the first command of a person who lost the disk. It writes nothing at the target and takes no lock: a
//! manifest is written last and whole, so a backup that runs now is not listed yet.
//! The target is read through this process alone, and the named collection is not written either
//! (`Target::write_collection`).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use bigbrotr_core::unix_ms;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::manifest::Manifest;
use super::piece::Pieces;
use super::proof::{BadPart, Known, Proofs, Trust, known};
use super::target::Target;
use super::{Backups, manifest_path};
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
    /// The backups between those of `items` whose `BACKUP.json` does not read, the latest first. No command restores one.
    pub unreadable: Vec<Unreadable>,
    /// How many complete backups of the target are later than the clock of this host: it is behind, or the clock of the
    /// host that made them was ahead. `take` is right in both cases.
    pub ahead: u64,
}

/// One backup whose `BACKUP.json` this build does not read: damaged, changed by hand, or of another build.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Unreadable {
    /// The name of its folder.
    pub id: String,
    /// The version that wrote it, as the file says; null when it says none.
    pub bigbrotr: Option<String>,
}

impl Unreadable {
    /// What is wrong with it.
    pub(crate) fn what(&self) -> String {
        let path = manifest_path(&self.id);
        match &self.bigbrotr {
            Some(build) => format!(
                "{path} at the target is not a manifest that this build reads: another build, bigbrotr {build}, wrote it, \
                 or it was changed since"
            ),
            None => format!(
                "{path} at the target is not a bigbrotr.backup/1 manifest of backup {}",
                self.id
            ),
        }
    }

    /// The way on.
    pub(crate) fn fix(&self) -> String {
        format!(
            "check the target; move backups/{} out of it if that backup is damaged, or use an empty folder: only the build \
             that made a backup restores it",
            self.id
        )
    }
}

impl From<Unreadable> for Error {
    fn from(e: Unreadable) -> Error {
        Error::BackupFailed {
            detail: format!("{}; nothing was written or deleted", e.what()),
            fix: e.fix(),
        }
    }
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
    /// The number of its manifest: the backup made last has the highest, also when a clock was wrong.
    pub number: u64,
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
    /// The one to restore: the backup made last (its time says so only while every clock was right) with no known damage but
    /// in single months. A restore takes such a month from an older backup that has it whole, so an older backup gives no
    /// more.
    pub take: bool,
}

/// The refusal of a `--cursor` that no page of this list printed: the binary gives it the problem type
/// `cursor-filter-mismatch` (docs/spec/api.md#errors), as every list.
pub const NOT_ITS_CURSOR: &str = "the cursor is not one of the backups at this target";

/// The page of `limit` backups with an earlier time than the one of the cursor `after`, the `next` of an earlier page;
/// `next` is `null` on the last page. A backup that does not read counts as one of the page. A backup that ends between two
/// pages is later than each backup of the first page, so no later page has it.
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
    let now = unix_ms(SystemTime::now());
    let found = Backups::read(target).await?;
    let known = What {
        proofs: Proofs::read(target, &found.folders(), now).await?,
        pieces: Pieces::read(target).await?,
        files: target.files("backups").await?,
    };
    let whole = found.all.iter().rev().find(|m| known.of(m).months_only);
    let take = whole.map(|m| m.id.as_str());
    let ahead = found.all.iter().filter(|m| m.started_ms() > Some(now));
    let mut doc = ListDoc {
        format: ListFormat::V1,
        ok: true,
        target: target.shown().to_owned(),
        next: None,
        items: Vec::new(),
        unreadable: Vec::new(),
        ahead: u64::try_from(ahead.count()).unwrap_or(u64::MAX),
    };
    let read = found.all.iter().map(|m| (&m.id, Ok(m)));
    let mut rows: Vec<(&String, Result<&Manifest, &Unreadable>)> = read
        .chain(found.unreadable.iter().map(|(id, e)| (id, Err(e))))
        .filter(|(id, _)| after.as_ref().is_none_or(|a| *id < a))
        .collect();
    rows.sort_by_key(|(id, _)| Reverse(*id));
    if let Some(((last, _), _)) = rows.get(..limit).and_then(|page| page.split_last())
        && rows.len() > limit
    {
        doc.next = Some(cursor::next(last, &hash));
    }
    for (_, read) in rows.into_iter().take(limit) {
        match read {
            Ok(m) => doc.items.push(item(m, &known, take)),
            Err(e) => doc.unreadable.push(e.clone()),
        }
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

fn item(m: &Manifest, what: &What, take: Option<&str>) -> Item {
    let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    let named: BTreeSet<&str> = m.tables.iter().map(|e| e.piece.as_str()).collect();
    let own = format!("/{}", m.id);
    let known = what.of(m);
    Item {
        id: m.id.clone(),
        number: m.number,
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
