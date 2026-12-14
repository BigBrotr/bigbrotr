//! `bigbrotr scrub [--sample N]`: computes the id and checks the signature of each stored event again, and writes
//! nothing (docs/spec/cli.md#short-commands).

use std::fmt::Write as _;
use std::hash::{BuildHasher, RandomState};
use std::io::Write;
use std::sync::OnceLock;

use bigbrotr_core::verify::{Reject, admit};
use bigbrotr_core::{
    Event, EventId, Kind, KindPolicy, Level, Method, PubKey, Received, RelayId, SessionId,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::progress::{self, Bar};
use super::{Marks, PER_PARTITION, thousands};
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

const BAD_IDS: usize = 100;

/// The settings of a partition read. The merge of `FINAL` cuts its blocks by rows, not bytes, and the key puts the
/// events of one kind side by side: 65,409 rows of a kind of 12 KB events made a block of 780 MB, and the read ran
/// out of the ClickHouse share of `memory = "7GB"` (#1226). 16 rows of at most `max_event_size` are 8 MiB per block
/// of each part. One thread: each thread holds blocks and read buffers of its own.
const BOUNDED: &str = "max_threads = 1, max_block_size = 16";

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

/// The command: on a terminal with one progress bar on stderr (docs/spec/cli.md#short-commands).
pub(crate) async fn run(store: &Store, sample: Option<u64>) -> Result<ScrubDoc, Error> {
    if progress::shown() {
        let total = total(store, sample).await?;
        check(store, sample, Some(bar(std::io::stderr(), total))).await
    } else {
        check(store, sample, None::<Bar<std::io::Stderr>>).await
    }
}

/// The bar of scrub: the rows checked of `total`.
pub fn bar<W: Write>(out: W, total: u64) -> Bar<W> {
    Bar::new(out, "events", "events", total)
}

/// The rows a scrub checks: those of `events FINAL` at level `full`, or `sample` of them. Read only for the bar.
pub async fn total(store: &Store, sample: Option<u64>) -> Result<u64, Error> {
    let rows = store
        .clickhouse()
        .query(&format!(
            "SELECT count() FROM events FINAL WHERE level = 'full' {PER_PARTITION}"
        ))
        .fetch_one::<u64>()
        .await
        .map_err(ch_error("count the events"))?;
    Ok(sample.map_or(rows, |n| n.min(rows)))
}

/// Only `full` rows: a `meta` row has no signature, and a `lean` row has no content, so its signature can be
/// checked only on the stored id, which core does not offer yet (#1141). At v0.1 every kind is `full`: the level
/// keys start at v0.3 (docs/spec/config.md#collect).
pub async fn check<W: Write>(
    store: &Store,
    sample: Option<u64>,
    mut bar: Option<Bar<W>>,
) -> Result<ScrubDoc, Error> {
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
    // A sample is the `n` rows with the smallest hash of their id under a seed of this run, so each partition read
    // below takes its share of one fixed set.
    let cut = match sample {
        Some(n) => {
            let seed = RandomState::new().hash_one(n);
            let max = ch
                .query(&format!(
                    "SELECT max(h) FROM (SELECT cityHash64(id, ?) AS h FROM events FINAL WHERE level = 'full' \
                     ORDER BY h LIMIT ?) {PER_PARTITION}"
                ))
                .bind(seed)
                .bind(n)
                .fetch_one::<u64>()
                .await
                .map_err(ch_error("sample the events"))?;
            Some((seed, max))
        }
        None => None,
    };
    let filter = if cut.is_some() {
        "AND cityHash64(id, ?) <= ?"
    } else {
        ""
    };
    // One read per partition, in key order, taken row by row as the engine sends its blocks. A read of the whole
    // record in key order merges every partition at once, and holds a block and the read buffers of each. The order
    // is the same on each run over the same record, so are the first 100 bad ids.
    let partitions = ch
        .query("SELECT DISTINCT _partition_id FROM events ORDER BY _partition_id")
        .fetch_all::<String>()
        .await
        .map_err(ch_error("list the partitions"))?;
    'read: for partition in partitions {
        let mut query = ch
            .query(&format!(
                "SELECT {COLUMNS} AND _partition_id = ? {filter} ORDER BY kind, pubkey, created_at, id \
                 {PER_PARTITION}, {BOUNDED}"
            ))
            .bind(partition);
        if let Some((seed, max)) = cut {
            query = query.bind(seed).bind(max);
        }
        let mut rows = query
            .fetch::<StoredRow>()
            .map_err(ch_error("read the events"))?;
        while let Some(row) = rows.next().await.map_err(ch_error("read the events"))? {
            // Two ids of one hash at the cut would add a row to the sample.
            if sample.is_some_and(|n| doc.checked >= n) {
                break 'read;
            }
            doc.add(&row);
            if let Some(bar) = bar.as_mut() {
                bar.add(1);
            }
        }
    }
    if let Some(bar) = bar {
        bar.finish();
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
        let verdict = verify(row);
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

    /// The text for people, from this document and the marks alone (docs/spec/cli.md#short-commands).
    pub fn render(&self, marks: Marks) -> String {
        let mut s = format!(
            "{} checked {} · bad id {} · bad signature {}\n",
            marks.of(self.ok),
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
fn verify(row: &StoredRow) -> Verdict {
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
