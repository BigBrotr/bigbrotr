//! `bigbrotr scrub [--sample N]`: computes the id and checks the signature of each stored event again, and writes
//! nothing (docs/spec/cli.md#short-commands).

use std::fmt::Write;
use std::sync::OnceLock;

use bigbrotr_core::verify::{Reject, admit};
use bigbrotr_core::{
    Event, EventId, Kind, KindPolicy, Level, Method, PubKey, Received, RelayId, SessionId,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{PER_PARTITION, thousands};
use crate::{Error, Store, ch_error};

/// `bigbrotr.scrub/1` (docs/spec/api.md#documents).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ScrubDoc {
    pub format: ScrubFormat,
    /// No bad row.
    pub ok: bool,
    /// The rows checked.
    pub checked: u64,
    /// The bad rows: `bad_id` + `bad_sig`.
    pub bad: u64,
    /// Rows whose id is not the SHA-256 of their NIP-01 serialization.
    pub bad_id: u64,
    /// Rows whose id is right and whose signature fails the Schnorr check.
    pub bad_sig: u64,
    /// The first 100 bad ids, lower-case hex, in the order read.
    pub bad_ids: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub enum ScrubFormat {
    #[serde(rename = "bigbrotr.scrub/1")]
    V1,
}

/// Rows per read: one block of the key order in memory at a time.
const BLOCK: u64 = 10_000;
const BAD_IDS: usize = 100;

/// The columns of a stored `full` row, named as the fields of `StoredRow`. Text that is not UTF-8 cannot be the text
/// of an event, so it is read as `''` with `utf8 = 0` and the row is a bad id, not a decode error.
const COLUMNS: &str = "kind, pubkey, created_at, id, lower(hex(sig)) AS sig_hex, \
     isValidUTF8(content) AND arrayAll(t -> arrayAll(s -> isValidUTF8(s), t), tags) AS utf8, \
     if(utf8, tags, []) AS tags_text, if(utf8, content, '') AS content_text \
     FROM events FINAL WHERE level = 'full'";

#[derive(Debug, clickhouse::Row, Deserialize)]
struct StoredRow {
    kind: u16,
    pubkey: [u8; 32],
    created_at: u64,
    id: [u8; 32],
    sig_hex: String,
    utf8: u8,
    tags_text: Vec<Vec<String>>,
    content_text: String,
}

/// Only `full` rows: a `meta` row has no signature, and a `lean` row has no content, so its signature can be
/// checked only on the stored id, which core does not offer yet (#1141). At v0.1 every kind is `full`: the level
/// keys start at v0.3 (docs/spec/config.md#collect).
pub(crate) async fn run(store: &Store, sample: Option<u64>) -> Result<ScrubDoc, Error> {
    let mut doc = ScrubDoc {
        format: ScrubFormat::V1,
        ok: true,
        checked: 0,
        bad: 0,
        bad_id: 0,
        bad_sig: 0,
        bad_ids: Vec::new(),
    };
    let ch = store.clickhouse();
    if let Some(n) = sample {
        let rows: Vec<StoredRow> = ch
            .query(&format!(
                "SELECT {COLUMNS} ORDER BY rand() LIMIT ? {PER_PARTITION}"
            ))
            .bind(n)
            .fetch_all()
            .await
            .map_err(ch_error("read a sample of the events"))?;
        rows.iter().for_each(|r| doc.add(r));
    } else {
        // Key order, each block after the last key read, never at an offset: no read skips rows again.
        let mut after: Option<(u16, String, u64, String)> = None;
        loop {
            let query = match &after {
                None => ch.query(&format!(
                    "SELECT {COLUMNS} ORDER BY kind, pubkey, created_at, id LIMIT ? {PER_PARTITION}"
                )),
                Some((kind, pubkey, created_at, id)) => ch
                    .query(&format!(
                        "SELECT {COLUMNS} AND (kind, pubkey, created_at, id) > \
                         (?, unhex(?), ?, unhex(?)) ORDER BY kind, pubkey, created_at, id LIMIT ? {PER_PARTITION}"
                    ))
                    .bind(kind)
                    .bind(pubkey)
                    .bind(created_at)
                    .bind(id),
            };
            let rows: Vec<StoredRow> = query
                .bind(BLOCK)
                .fetch_all()
                .await
                .map_err(ch_error("read the events"))?;
            rows.iter().for_each(|r| doc.add(r));
            match rows.last() {
                Some(r) if u64::try_from(rows.len()).unwrap_or(0) == BLOCK => {
                    after = Some((
                        r.kind,
                        hex::encode(r.pubkey),
                        r.created_at,
                        hex::encode(r.id),
                    ));
                }
                _ => break,
            }
        }
    }
    doc.ok = doc.bad == 0;
    Ok(doc)
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Good,
    BadId,
    BadSig,
}

impl ScrubDoc {
    fn add(&mut self, row: &StoredRow) {
        self.checked += 1;
        let verdict = check(row);
        match verdict {
            Verdict::Good => return,
            Verdict::BadId => self.bad_id += 1,
            Verdict::BadSig => self.bad_sig += 1,
        }
        self.bad += 1;
        if self.bad_ids.len() < BAD_IDS {
            self.bad_ids.push(hex::encode(row.id));
        }
    }

    /// The text for people: a rendering of this document and nothing more (docs/spec/cli.md#short-commands).
    pub fn text(&self) -> String {
        let mut s = format!(
            "{} checked {} · bad id {} · bad signature {}\n",
            if self.ok { "ok" } else { "error:" },
            thousands(self.checked),
            thousands(self.bad_id),
            thousands(self.bad_sig)
        );
        for id in &self.bad_ids {
            let _ = writeln!(s, "{id}");
        }
        s
    }
}

/// The verification of admission (docs/spec/collect.md#verification) on the stored fields: the id computed again,
/// then the full Schnorr check. `admit` is the one check that core offers; the copy it returns is dropped.
fn check(row: &StoredRow) -> Verdict {
    static POLICY: OnceLock<KindPolicy> = OnceLock::new();
    let mut sig = [0u8; 64];
    if row.utf8 == 0 || hex::decode_to_slice(&row.sig_hex, &mut sig).is_err() {
        return Verdict::BadId;
    }
    let event = Event {
        id: EventId(row.id),
        pubkey: PubKey(row.pubkey),
        created_at: row.created_at,
        kind: Kind(row.kind),
        tags: row.tags_text.clone(),
        content: row.content_text.clone(),
        sig,
    };
    let copy = Received {
        relay: RelayId(0),
        session: SessionId(0),
        method: Method::Req,
        raw: event.to_json().into(),
        recv_ms: 0,
    };
    let policy = POLICY.get_or_init(|| KindPolicy::all(Level::Full));
    match admit(&copy, policy, u32::MAX, |_| None) {
        Ok(_) => Verdict::Good,
        Err(Reject::BadSig) => Verdict::BadSig,
        // The serialization of stored fields always parses; any other reject is a row that is no event of its id.
        Err(_) => Verdict::BadId,
    }
}
