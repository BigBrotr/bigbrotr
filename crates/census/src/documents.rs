//! The stored versions of the NIP-11 documents (docs/spec/census.md#check-result, "Content-addressed documents"): the
//! `docs` row that a document gets, and the one that its `nip11` row names.
//!
//! A document that differs from the version before it, of the same relay, in no more than its volatile fields
//! (`doc_norm`) is that version: its row names the stored body, and nothing is written. Another one is a new version,
//! under the sha256 of its body; a body that another relay gave before keeps its first time. When older rules made the
//! facts of the version, its stored body is written again with those of `nip11::RULE_VERSION`, in a round that has room
//! for it: these bodies have the bound of those that the round got (`hold`).
//!
//! `settle` reads what is stored, so it comes once every row of the rounds before is (`Epochs::open`). Two relays with
//! one new body in a round give one row, with the time of the first.

use std::collections::{HashMap, HashSet};

use bigbrotr_core::{Digest, RelayId, Sha256};
use bigbrotr_store::Store;
use bigbrotr_store::census_reads::{DocVersion, Periodic, StoredDoc};
use bigbrotr_store::writer::{CheckRow, DocRow};

use crate::Error;
use crate::hold::{self, Waited};
use crate::nip11::{self, RULE_VERSION};

/// The `nip11` row of a document, before it names a version.
#[derive(Debug)]
pub struct Found {
    row: CheckRow,
    sha256: [u8; 32],
    doc_norm: [u8; 32],
    /// `None`: the version that the relay had before, with the facts of today's rules.
    body: Option<String>,
}

impl Found {
    /// The `nip11` row of the document.
    pub fn row(&self) -> &CheckRow {
        &self.row
    }

    /// The bytes that it holds.
    pub(crate) fn bytes(&self) -> usize {
        self.body.as_ref().map_or(0, String::len)
    }

    /// The row of a check by hand and the document that it names, as the relay gave it: no version before it is read.
    pub(crate) fn by_hand(self) -> (CheckRow, Option<DocRow>) {
        let at_ms = self.row.at_ms;
        let doc = self.body.and_then(|b| version(self.sha256, b, at_ms));
        let row = CheckRow {
            doc: Some(self.sha256),
            ..self.row
        };
        (row, doc)
    }
}

/// The rows that the documents of a round give.
#[derive(Debug, Default)]
pub struct Settled {
    /// The `nip11` rows, each with the version that it names in `doc`.
    pub rows: Vec<CheckRow>,
    /// The `docs` rows that a round stores before them.
    pub docs: Vec<DocRow>,
    /// The version of each relay, for `Documents::stored`.
    pub versions: Vec<(RelayId, DocVersion)>,
    /// The host of each relay that had another version before.
    pub changed: Vec<u32>,
    /// The checks whose version is a stored body that found no room to be written again, each with the row that says so.
    pub(crate) out: Vec<(Option<Periodic>, CheckRow)>,
}

/// The version that each relay had at its last document in a stored round of this run.
#[derive(Debug, Default)]
pub struct Documents {
    last: HashMap<RelayId, DocVersion>,
}

impl Documents {
    /// The document `body` that the check `row` got, with its `doc_norm`. The body of a version that is stored already
    /// is not kept: a round holds only what it can write.
    pub(crate) fn found(&self, row: CheckRow, doc_norm: [u8; 32], mut body: String) -> Found {
        // It grew by doubling.
        body.shrink_to_fit();
        let known = self
            .last
            .get(&RelayId(row.relay))
            .is_some_and(|v| v.doc_norm == doc_norm && v.rule_version == RULE_VERSION);
        Found {
            row,
            sha256: Sha256::digest(&body).into(),
            doc_norm,
            body: (!known).then_some(body),
        }
    }

    /// Gives each document of `found` its version, in the order of their checks. The stored bodies that it writes again
    /// take `most` bytes at most, and how often each check `waited` decides among them (`hold`).
    pub(crate) async fn settle(
        &self,
        store: &Store,
        mut found: Vec<Found>,
        (most, waited): (usize, &Waited),
    ) -> Result<Settled, Error> {
        found.sort_by_key(|f| f.row.at_ms);
        let unread: Vec<(RelayId, u32)> = found
            .iter()
            .map(|f| (RelayId(f.row.relay), f.row.host))
            .filter(|(relay, _)| !self.last.contains_key(relay))
            .collect();
        let read: HashMap<RelayId, DocVersion> = store
            .doc_versions(&unread)
            .await
            .map_err(Error::Store)?
            .into_iter()
            .collect();
        let before = |f: &Found| {
            let relay = RelayId(f.row.relay);
            self.last.get(&relay).or_else(|| read.get(&relay)).copied()
        };
        // The version that the relay of `f` had before, when the document is still that version.
        let same = |f: &Found| before(f).filter(|v| v.doc_norm == f.doc_norm);
        let mut wanted: Vec<[u8; 32]> = found
            .iter()
            .filter(|f| f.body.is_some())
            .flat_map(|f| [Some(f.sha256), same(f).map(|v| v.doc)])
            .flatten()
            .collect();
        wanted.sort_unstable();
        wanted.dedup();
        let stored: HashMap<[u8; 32], StoredDoc> = store
            .stored_docs(&wanted, RULE_VERSION)
            .await
            .map_err(Error::Store)?
            .into_iter()
            .map(|d| (d.sha256, d))
            .collect();
        // The document that the row of `f` names. The body of a known version is not at hand, and the version is stored.
        let named = |f: &Found| match same(f) {
            Some(v) if f.body.is_none() || stored.contains_key(&v.doc) => v.doc,
            _ => f.sha256,
        };
        let mut old: HashMap<[u8; 32], (u64, usize)> = HashMap::new();
        for f in &found {
            let doc = named(f);
            if let Some(bytes) = stored.get(&doc).and_then(|d| d.old_bytes) {
                let bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
                let waited = waited.get(&Periodic::Nip11(f.row.relay)).copied();
                let weight = hold::weight(bytes, waited.unwrap_or(0));
                let least = old.entry(doc).or_insert((weight, bytes));
                least.0 = least.0.min(weight);
            }
        }
        let mut old: Vec<_> = old.into_iter().map(|(doc, (w, b))| (w, doc, b)).collect();
        old.sort_unstable();
        let mut room = most;
        old.retain(|(_, _, bytes)| match room.checked_sub(*bytes) {
            Some(left) => {
                room = left;
                true
            }
            None => false,
        });
        let again: Vec<[u8; 32]> = old.into_iter().map(|(_, doc, _)| doc).collect();
        let mut again: HashMap<[u8; 32], String> = store
            .doc_bodies(&again)
            .await
            .map_err(Error::Store)?
            .into_iter()
            .collect();
        let mut out = Settled::default();
        let mut written: HashSet<[u8; 32]> = HashSet::new();
        for f in found {
            let doc = named(&f);
            let is_other = before(&f).is_some_and(|v| v.doc_norm != f.doc_norm);
            let mut row = f.row;
            match stored.get(&doc) {
                Some(old) if old.old_bytes.is_some() && !written.contains(&doc) => {
                    let Some(body) = again.remove(&doc) else {
                        let what = Periodic::Nip11(row.relay);
                        out.out.push((Some(what), hold::no_room(&row)));
                        continue;
                    };
                    written.insert(doc);
                    out.docs.extend(version(doc, body, old.first_at_ms));
                }
                None if doc == f.sha256 && written.insert(doc) => {
                    out.docs
                        .extend(f.body.and_then(|b| version(doc, b, row.at_ms)));
                }
                _ => {}
            }
            if is_other {
                out.changed.push(row.host);
            }
            out.versions.push((
                RelayId(row.relay),
                DocVersion {
                    doc,
                    doc_norm: f.doc_norm,
                    rule_version: RULE_VERSION,
                },
            ));
            row.doc = Some(doc);
            out.rows.push(row);
        }
        Ok(out)
    }

    /// Keeps the versions of a stored round (`Settled::versions`).
    pub fn stored(&mut self, versions: Vec<(RelayId, DocVersion)>) {
        self.last.extend(versions);
    }
}

/// The `docs` row of `body` with the facts of today's rules. `None`: the body is no document, which none is that a
/// check gave or that is stored.
fn version(sha256: [u8; 32], body: String, first_at_ms: i64) -> Option<DocRow> {
    let facts = nip11::extract(nip11::parse(&body).ok()?).json();
    Some(DocRow {
        sha256,
        body,
        first_at_ms,
        facts,
        rule_version: RULE_VERSION,
    })
}
