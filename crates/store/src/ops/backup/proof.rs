//! `PROOF.json` (`bigbrotr.backup.proof/1`), the proofs of a backup beside its manifest, and what is known of a backup
//! from the target alone (docs/spec/deploy.md#proofs). `backup_proof` in PostgreSQL gives the turns of `backup verify`
//! and what `status` says; it dies with the machine. This file does not, so `backup list` says the same words on the old
//! machine and on an empty one.
//!
//! A proof is of a piece, and several backups name one piece. So what is known of a piece is its newest proof in any
//! `PROOF.json` at the target, and each file is written with every known proof of the pieces of its own backup: the
//! expiry of an older backup takes no knowledge away. The file is data: its names are compared with those of a manifest
//! and are never a path or a part of a statement.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::manifest::{self, Manifest, TableEntry};
use super::manifest_of;
use super::piece::Pieces;
use super::target::{Target, failed};
use crate::Error;
use crate::ops::restore::lost;

/// `bigbrotr.backup.proof/1`, `PROOF.json`: what is known of the pieces and files that one backup names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProofDoc {
    pub format: ProofFormat,
    /// The id of the backup.
    pub id: String,
    /// The newest proof of each piece and PostgreSQL file of the backup that has one.
    pub proofs: Vec<PieceProof>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ProofFormat {
    #[serde(rename = "bigbrotr.backup.proof/1")]
    V1,
}

/// One proof: the piece was restored with its chain and read, or the PostgreSQL file was loaded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PieceProof {
    /// The piece, or the path of the PostgreSQL file, from the target.
    pub piece: String,
    /// When it was proven, in Unix milliseconds.
    pub at_ms: i64,
    /// It came back as it was written.
    pub ok: bool,
    /// The step that failed, with what the engine said; null when it passed.
    pub detail: Option<String>,
}

fn path(id: &str) -> String {
    format!("backups/{id}/PROOF.json")
}

/// What is known of the pieces, by the path of the piece.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Proofs {
    /// The newest proof of each.
    newest: BTreeMap<String, PieceProof>,
    /// The chain of each piece whose proof failed, by the manifest beside that proof: the damage can be in any of it.
    under: BTreeMap<String, Vec<String>>,
}

impl Proofs {
    /// The proofs beside the backups `ids`. A file that does not read says nothing: what it proved is not proven.
    pub(crate) async fn read(target: &Target, ids: &[&str], now_ms: i64) -> Result<Proofs, Error> {
        let mut all = Proofs::default();
        for id in ids {
            let Some(bytes) = target.get(&path(id)).await? else {
                continue;
            };
            match serde_json::from_slice::<ProofDoc>(&bytes) {
                Ok(doc) if doc.id == *id => {
                    all.stand_on(target, id, &doc.proofs).await;
                    doc.proofs.into_iter().for_each(|p| all.add(p, now_ms));
                }
                _ => tracing::warn!(
                    backup = id,
                    "PROOF.json does not read: its proofs do not count"
                ),
            }
        }
        Ok(all)
    }

    /// Notes the chains of the failed ones of `proofs`, which are beside the backup `id`. Its manifest is read for them
    /// alone, and one that does not read is the matter of who needs it.
    async fn stand_on(&mut self, target: &Target, id: &str, proofs: &[PieceProof]) {
        let failed: Vec<&str> = proofs
            .iter()
            .filter(|p| !p.ok)
            .map(|p| p.piece.as_str())
            .collect();
        if failed.is_empty() {
            return;
        }
        if let Ok(Some(m)) = manifest_of(target, id).await {
            let of = m
                .tables
                .into_iter()
                .filter(|e| failed.contains(&e.piece.as_str()));
            self.under.extend(of.map(|e| (e.piece, e.chain)));
        }
    }

    /// The piece of `e` passed its last proof, and nothing that shares a piece with it failed since: a proof reads the
    /// whole chain, so the damage can be in the shared one.
    fn proven(&self, piece: &str, e: Option<&TableEntry>) -> bool {
        self.passed(piece)
            .is_some_and(|at| !self.failed_since(at, piece, e))
    }

    /// The damage of a failed proof can be in a piece of `e`: a new copy of the partition stands on none of them.
    pub(crate) fn doubted(&self, e: &TableEntry) -> bool {
        self.failed_since(self.passed(&e.piece).unwrap_or(i64::MIN), &e.piece, Some(e))
    }

    /// When the piece passed its last proof; `None` when that one failed, or with none.
    fn passed(&self, piece: &str) -> Option<i64> {
        self.newest.get(piece).filter(|p| p.ok).map(|p| p.at_ms)
    }

    /// A proof of the time `at_ms` or later failed that read the piece of `e` or one of its chain.
    fn failed_since(&self, at_ms: i64, piece: &str, e: Option<&TableEntry>) -> bool {
        let mine = |other: &str| {
            other == piece || e.is_some_and(|e| e.chain.iter().any(|under| under == other))
        };
        self.newest
            .values()
            .filter(|p| !p.ok && p.at_ms >= at_ms)
            .any(|p| {
                let under = self.under.get(&p.piece).into_iter().flatten();
                mine(&p.piece) || under.into_iter().any(|under| mine(under))
            })
    }

    /// Adds `p` when it is the newest of its piece. A time later than now is of a clock that was ahead, or of a hand: it
    /// counts as the oldest, or no later proof would ever take its place.
    pub(crate) fn add(&mut self, p: PieceProof, now_ms: i64) {
        let at = |p: &PieceProof| if p.at_ms > now_ms { 0 } else { p.at_ms };
        match self.newest.get(&p.piece) {
            Some(last) if at(last) > at(&p) => {}
            _ => drop(self.newest.insert(p.piece.clone(), p)),
        }
    }

    /// Writes what is known of the pieces of `m` beside it, whole or not at all (`Target::put`): a run that is killed
    /// leaves the file before it or this one. A passed proof that no longer counts (`proven`) is not known: the failed one
    /// that says so can be of a piece that only a backup before its expiry names. With nothing known there is no file.
    pub(crate) async fn write(&self, target: &Target, m: &Manifest) -> Result<(), Error> {
        let entries = manifest::entries(Some(m));
        let known = m.pieces().filter_map(|(name, piece)| {
            let last = self.newest.get(&piece)?;
            (!last.ok || self.proven(&piece, entries.get(&name))).then(|| last.clone())
        });
        let doc = ProofDoc {
            format: ProofFormat::V1,
            id: m.id.clone(),
            proofs: known.collect(),
        };
        let json = serde_json::to_vec_pretty(&doc)
            .map_err(|e| failed(format!("the proofs cannot be written: {e}")))?;
        let path = path(&m.id);
        match target.get(&path).await? {
            None if doc.proofs.is_empty() => Ok(()),
            Some(there) if there == json => Ok(()),
            _ => target.put(&path, json).await,
        }
    }
}

/// What is known of a backup. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Trust {
    /// Each part came back as it was written.
    Proven,
    /// Some parts did; the others were not read yet.
    InPart,
    /// A part did not come back, or a file of it is not at the target.
    Damaged,
    /// No part was read yet.
    NotProven,
}

/// A part of a backup that a restore does not get as it was written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BadPart {
    /// A ClickHouse table, or `pg:<table>`.
    pub table: String,
    /// The name of the partition, as the manifest has it; empty for a PostgreSQL table.
    pub partition: String,
    /// The part in words: `events March 2026`.
    pub name: String,
    /// The step that failed in its last proof, or the file that is not at the target.
    pub detail: String,
}

/// What is known of one backup: of its parts, the partitions of the record tables and the PostgreSQL files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Known {
    pub(crate) trust: Trust,
    pub(crate) proven: u64,
    pub(crate) parts: u64,
    pub(crate) damaged: Vec<BadPart>,
    /// Every damaged part is a month: a restore costs that month and brings the others.
    pub(crate) months_only: bool,
}

/// What the proofs, and the files that are `there`, say of `m`. `files`: the files under `backups/`.
pub(crate) fn known(
    m: &Manifest,
    proofs: &Proofs,
    there: &Pieces,
    files: &BTreeMap<String, u64>,
) -> Known {
    let (mut proven, mut parts) = (0, 0);
    let mut damaged = Vec::new();
    let mut months_only = true;
    let entries = manifest::entries(Some(m));
    for ((table, partition), piece) in m.pieces() {
        parts += 1;
        let entry = entries.get(&(table.clone(), partition.clone()));
        let missing = match entry {
            Some(e) => there.missing(m, e),
            None => m
                .postgres
                .iter()
                .find(|f| m.path_of(f) == piece)
                .and_then(|f| f.missing(&piece, files)),
        };
        let failed = || {
            let last = proofs.newest.get(&piece);
            last.filter(|p| !p.ok)
                .map(|p| p.detail.clone().unwrap_or_default())
        };
        match missing.or_else(failed) {
            Some(detail) => {
                months_only &= entry.is_some_and(|e| e.partition != lost::WHOLE);
                damaged.push(BadPart {
                    name: name(&table, &partition),
                    table,
                    partition,
                    detail,
                });
            }
            None => proven += u64::from(proofs.proven(&piece, entry)),
        }
    }
    let trust = match (damaged.is_empty(), proven) {
        (false, _) => Trust::Damaged,
        (true, 0) => Trust::NotProven,
        (true, n) if n == parts => Trust::Proven,
        (true, _) => Trust::InPart,
    };
    Known {
        trust,
        proven,
        parts,
        damaged,
        months_only,
    }
}

/// A part in words: `events March 2026`, `relays`, `the PostgreSQL table relay`.
pub fn name(table: &str, partition: &str) -> String {
    match (table.strip_prefix("pg:"), partition) {
        (Some(table), _) => format!("the PostgreSQL table {table}"),
        (None, "" | lost::WHOLE) => table.to_owned(),
        (None, partition) => format!("{table} {}", lost::words(table, partition)),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::super::manifest::tests::manifest;
    use super::super::manifest::{PostgresFile, TableEntry, piece_path};
    use super::{PieceProof, Pieces, Proofs, Target, Trust, known, name, path};

    const NOW: i64 = 1_800_000_000_000;

    fn proof(piece: &str, at_ms: i64, ok: bool) -> PieceProof {
        PieceProof {
            piece: piece.to_owned(),
            at_ms,
            ok,
            detail: (!ok).then(|| "checksum: part 202603_1_9_2: Checksum doesn't match".to_owned()),
        }
    }

    // Property (docs/spec/deploy.md#proofs): the newest proof of a piece counts, in whatever order the files are read,
    // and one of a time to come counts as the oldest. Source of truth: the times written here.
    #[test]
    fn the_newest_proof_counts() {
        let (old, new, ahead) = (
            proof("p", NOW - 9, false),
            proof("p", NOW - 1, true),
            proof("p", NOW + 1, false),
        );
        for order in [
            [&old, &new, &ahead],
            [&ahead, &new, &old],
            [&new, &ahead, &old],
        ] {
            let mut all = Proofs::default();
            for p in order {
                all.add(p.clone(), NOW);
            }
            assert_eq!(all.newest["p"], new);
        }
    }

    // Property (docs/spec/deploy.md#proofs): a write that the target does not take, a full one or one that refuses the file,
    // leaves the file before it whole, and the next one that it takes replaces it. A file that a hand changed proves
    // nothing and stops nothing: no JSON, the proofs of another backup. Source of truth: the bytes of the file; the
    // device `/dev/full` stands where the write puts its new file, then a folder.
    #[tokio::test]
    async fn a_write_that_fails_leaves_the_file_before_it() {
        let id = "2027-05-16T0911Z";
        let root = std::env::temp_dir().join(format!("bigbrotr-proof-{}", std::process::id()));
        let target = Target::File {
            root: root.clone(),
            url: "file:///x".to_owned(),
        };
        let mut m = manifest(id, None, Vec::new());
        for month in ["202603", "202604"] {
            m.tables.push(TableEntry {
                table: "events".to_owned(),
                partition: month.to_owned(),
                rows: 1,
                bytes: 1,
                content: String::new(),
                compacted_ms: None,
                piece: piece_path("events", month, id),
                chain: Vec::new(),
            });
        }
        let file = path(id);
        let mut all = Proofs::default();
        all.write(&target, &m).await.unwrap();
        assert_eq!(target.get(&file).await.unwrap(), None);
        all.add(proof(&m.tables[0].piece, NOW - 1, true), NOW);
        all.write(&target, &m).await.unwrap();
        let first = target.get(&file).await.unwrap().unwrap();

        all.add(proof(&m.tables[1].piece, NOW, false), NOW);
        let tmp = root.join(format!("{file}.tmp"));
        std::os::unix::fs::symlink("/dev/full", &tmp).unwrap();
        let full = all.write(&target, &m).await.unwrap_err();
        assert!(full.to_string().contains("No space left"), "{full}");
        assert_eq!(target.get(&file).await.unwrap().as_ref(), Some(&first));
        std::fs::remove_file(&tmp).unwrap();
        std::fs::create_dir(&tmp).unwrap();
        all.write(&target, &m).await.unwrap_err();
        assert_eq!(target.get(&file).await.unwrap(), Some(first));
        std::fs::remove_dir(&tmp).unwrap();
        all.write(&target, &m).await.unwrap();
        assert_eq!(Proofs::read(&target, &[id], NOW).await.unwrap(), all);

        let of_another = String::from_utf8(target.get(&file).await.unwrap().unwrap()).unwrap();
        for hand in ["{", &of_another.replace("0911Z\",", "0912Z\",")] {
            target.put(&file, hand.into()).await.unwrap();
            let read = Proofs::read(&target, &[id], NOW).await.unwrap();
            assert_eq!(read, Proofs::default(), "{hand}");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    // Property (docs/spec/deploy.md#proofs): a proof reads the whole chain, so once the piece of the 17th fails, neither
    // its base of the 16th nor the piece of the 18th on that base is proven by what was read before; none of them is
    // called damaged for it, and a proof made after the failure counts. Source of truth: the chains and times written here.
    #[tokio::test]
    async fn a_shared_piece_is_not_proven_after_a_failure() {
        let root = std::env::temp_dir().join(format!("bigbrotr-shared-{}", std::process::id()));
        let target = Target::File {
            root: root.clone(),
            url: "file:///x".to_owned(),
        };
        let ids = ["2027-05-16T0911Z", "2027-05-17T0911Z", "2027-05-18T0911Z"];
        let of = ids.map(|id| piece_path("events", "202603", id));
        let chains = [vec![], vec![of[0].clone()], vec![of[0].clone()]];
        for piece in &of {
            let file = format!("{piece}/.backup");
            target.put(&file, b"x".to_vec()).await.unwrap();
        }
        let there = Pieces::read(&target).await.unwrap();
        let mut backups = Vec::new();
        for ((id, piece), chain) in ids.iter().zip(&of).zip(chains) {
            let entry = TableEntry {
                table: "events".to_owned(),
                partition: "202603".to_owned(),
                rows: 1,
                bytes: 1,
                content: String::new(),
                compacted_ms: None,
                piece: piece.clone(),
                chain,
            };
            let mut m = manifest(id, None, vec![entry]);
            m.files = there.clone().written();
            let json = serde_json::to_vec(&m).unwrap();
            let file = format!("backups/{id}/BACKUP.json");
            target.put(&file, json).await.unwrap();
            backups.push(m);
        }
        let says = async |at: [(i64, bool); 3]| {
            for ((m, piece), (at_ms, ok)) in backups.iter().zip(&of).zip(at) {
                let mut own = Proofs::default();
                own.add(proof(piece, at_ms, ok), NOW);
                own.write(&target, m).await.unwrap();
            }
            let all = Proofs::read(&target, &ids, NOW).await.unwrap();
            let trust = |m| known(m, &all, &there, &BTreeMap::new()).trust;
            backups.iter().map(trust).collect::<Vec<_>>()
        };
        let (all, none) = (Trust::Proven, Trust::NotProven);
        let day = |ok: bool, last: i64| [(NOW - 9, true), (NOW - 5, ok), (last, true)];
        assert_eq!(says(day(true, NOW - 7)).await, [all, all, all]);
        assert_eq!(
            says(day(false, NOW - 7)).await,
            [none, Trust::Damaged, none]
        );
        assert_eq!(says(day(false, NOW - 1)).await, [none, Trust::Damaged, all]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    // Property (docs/spec/deploy.md#proofs): a backup is proven when each partition and each PostgreSQL file has a passed
    // proof, in part with some, not proven with none, and damaged with one failed proof or one file that is gone, whatever
    // the others say; the damage is a matter of a month or of the whole backup. A proof of a piece that the backup does
    // not name counts for nothing. Source of truth: the parts, the proofs and the files written here.
    #[test]
    fn what_is_known_of_a_backup() {
        let id = "2027-05-16T0911Z";
        let entry = |table: &str, partition: &str| TableEntry {
            table: table.to_owned(),
            partition: partition.to_owned(),
            rows: 1,
            bytes: 1,
            content: String::new(),
            compacted_ms: None,
            piece: piece_path(table, partition, id),
            chain: Vec::new(),
        };
        let mut m = manifest(
            id,
            None,
            vec![entry("events", "202603"), entry("relays", "all")],
        );
        m.postgres.push(PostgresFile {
            table: "relay".to_owned(),
            rows: 1,
            file: "postgres/relay.copy.zst".to_owned(),
            parts: 1,
            bytes: 9,
            blake3: String::new(),
        });
        let (events, relays, relay) = (
            m.tables[0].piece.clone(),
            m.tables[1].piece.clone(),
            m.path_of(&m.postgres[0]),
        );
        let files = BTreeMap::from([(relay.clone(), 9)]);
        let pieces = |of: &[&String]| {
            let files: BTreeMap<String, u64> =
                of.iter().map(|p| (format!("{p}/.backup"), 7)).collect();
            Pieces::of(&files)
        };
        let whole = pieces(&[&events, &relays]);
        m.files = whole.clone().written();
        let says = |proofs: &[PieceProof], there: &Pieces, files: &BTreeMap<String, u64>| {
            let mut all = Proofs::default();
            proofs.iter().for_each(|p| all.add(p.clone(), NOW));
            let now = known(&m, &all, there, files);
            let bad: Vec<String> = now.damaged.iter().map(|d| d.name.clone()).collect();
            assert_eq!(now.parts, 3);
            (now.trust, now.proven, bad, now.months_only)
        };
        let ok = |piece: &str| proof(piece, NOW, true);
        let none: Vec<String> = Vec::new();
        assert_eq!(
            says(&[], &whole, &files),
            (Trust::NotProven, 0, none.clone(), true)
        );
        assert_eq!(
            says(&[ok("pieces/events/202602/x")], &whole, &files),
            (Trust::NotProven, 0, none.clone(), true)
        );
        assert_eq!(
            says(&[ok(&events)], &whole, &files),
            (Trust::InPart, 1, none.clone(), true)
        );
        let all = [ok(&events), ok(&relays), ok(&relay)];
        assert_eq!(says(&all, &whole, &files), (Trust::Proven, 3, none, true));
        let bad = [proof(&events, NOW, false), ok(&relays), ok(&relay)];
        let march = vec!["events March 2026".to_owned()];
        assert_eq!(
            says(&bad, &whole, &files),
            (Trust::Damaged, 2, march.clone(), true)
        );
        assert_eq!(
            says(&all, &pieces(&[&relays]), &files),
            (Trust::Damaged, 2, march, true)
        );
        assert_eq!(
            says(&all, &pieces(&[&events]), &files),
            (Trust::Damaged, 2, vec!["relays".to_owned()], false)
        );
        let short = BTreeMap::from([(relay, 8)]);
        let table = vec!["the PostgreSQL table relay".to_owned()];
        assert_eq!(
            says(&all, &whole, &short),
            (Trust::Damaged, 2, table, false)
        );
        assert_eq!(name("rank", "7"), "rank run 7");
    }
}
