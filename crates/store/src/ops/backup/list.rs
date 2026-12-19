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
use super::manifests;
use super::target::Target;
use crate::ops::{Marks, gigabytes};
use crate::{Error, Store, pg_error};

/// `bigbrotr.backup.list/1`: a page of the list form (docs/spec/cli.md#json-contract), with every backup on one page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListDoc {
    pub format: ListFormat,
    pub ok: bool,
    /// The target without credentials or query.
    pub target: String,
    /// No next page: the list is whole.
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

pub async fn run(store: &Store, target: &Target) -> Result<ListDoc, Error> {
    let (all, _) = manifests(target).await?;
    let pg = store.postgres();
    // `restore --list` on a new host runs on empty engines: no `backup_proof` table, so no proof
    // (docs/spec/deploy.md#restore, step 6).
    let proofs: bool = pg
        .query_one("SELECT to_regclass('backup_proof') IS NOT NULL", &[])
        .await
        .map_err(pg_error("look for backup_proof"))?
        .get(0);
    let ok_pieces: BTreeMap<(String, String), String> = if proofs {
        pg.query(
            "SELECT tbl, partition, piece FROM backup_proof WHERE result = 'ok' AND tbl NOT LIKE 'pg:%'",
            &[],
        )
        .await
        .map_err(pg_error("read backup_proof"))?
        .iter()
        .map(|r| ((r.get(0), r.get(1)), r.get(2)))
        .collect()
    } else {
        BTreeMap::new()
    };
    Ok(ListDoc {
        format: ListFormat::V1,
        ok: true,
        target: target.shown().to_owned(),
        next: None,
        items: all.iter().rev().map(|m| item(m, &ok_pieces)).collect(),
    })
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

impl ListDoc {
    /// One line per backup, newest first.
    pub fn render(&self, marks: Marks) -> String {
        let mut s = format!(
            "backups at {} · {} complete\n",
            self.target,
            self.items.len()
        );
        for i in &self.items {
            s.push_str(&format!(
                "{} {}{} · {} written · {} pieces, {} from earlier backups · verified {} of {} partitions\n",
                marks.ok,
                i.id,
                i.tag.as_deref().map_or_else(String::new, |t| format!(" ({t})")),
                gigabytes(i.bytes_written),
                i.pieces,
                i.pieces_shared,
                i.verified_partitions,
                i.partitions
            ));
        }
        s
    }
}
