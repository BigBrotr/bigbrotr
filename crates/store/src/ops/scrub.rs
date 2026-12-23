//! `bigbrotr scrub [--sample N]`: computes the id and checks the signature of each stored event again, and writes
//! nothing (docs/spec/cli.md#short-commands).

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::io::Write;
use std::num::NonZeroU64;

use bigbrotr_core::verify::{self, Reject};
use bigbrotr_core::{Event, EventId, Kind, PubKey};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::PER_PARTITION;
use super::bulk::{self, Ids};
use super::progress::{self, Bar};
use super::stop::Stop;
use crate::{Error, Store, ch_error};

/// `bigbrotr.scrub/1` (docs/spec/api.md#documents).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ScrubDoc {
    pub format: ScrubFormat,
    /// No bad row.
    pub ok: bool,
    /// Whether a person may stop the run, and what a stop leaves; absent in the sample of a restore (v0.3).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<Stop>,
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

/// The rows of one key read: a page of 7 MiB in the binary.
const PAGE: usize = 65_536;

/// The settings of each `FINAL` read: the keys of a page, the count of the bar, the cut of a sample. `FINAL` merges
/// the parts of a partition side by side, so it holds the readers of the columns it reads in each active part; here
/// only small key columns, up to 1.1 MiB per part (ClickHouse 26.8: 110 MiB at most with the staging record in 99
/// parts of one partition, 52 MiB with 50 parts of 200,000 rows). With 600 parts, the last threshold of the governor
/// (docs/spec/flow.md#the-governor), about 700 MiB. One thread: each thread holds readers of its own.
const KEYS: &str = "max_threads = 1, max_block_size = 1024";

/// The settings of the body read. With no `FINAL` and one thread, the engine reads one part after the other, so its
/// memory does not grow with the parts: the readers of one part and a block of 16 rows of at most `max_event_size`
/// (8 MiB). Measured: 97 MiB at most with the staging record in 99 parts; 30 MiB with 150 parts and 42 MiB with 600
/// parts of 256 KiB rows. The merge of `FINAL` over the body columns held the readers of all parts at once, about
/// 22 MiB per part, and cut its blocks by rows: 65,409 rows of a kind of 12 KB events made a block of 780 MB (#1226).
const BODIES: &str = "max_threads = 1, max_block_size = 16";

/// The levels whose rows carry a signature: a `meta` row has none (docs/spec/config.md#levels).
const SIGNED: &str = "level IN ('full', 'lean')";

/// The columns of a stored `full` or `lean` row, named as the fields of `StoredRow`. The text of a `full` row that is
/// not UTF-8 cannot be the text of an event, so it is read as `''` with `utf8 = 0` and the row is a bad id, not a
/// decode error. A `lean` row is checked on its stored id alone, so its text is never sent.
const COLUMNS: &str = "kind, pubkey, created_at, id, lower(hex(sig)) AS sig_hex, level = 'full' AS full, \
     full AND isValidUTF8(content) AND arrayAll(t -> arrayAll(s -> isValidUTF8(s), t), tags) AS utf8, \
     if(utf8, tags, []) AS tags_text, if(utf8, content, '') AS content_text, _part AS part, _part_offset AS offset";

/// A row that `FINAL` keeps, and where it is stored.
#[derive(Debug, clickhouse::Row, Deserialize)]
struct Kept {
    kind: u16,
    pubkey: [u8; 32],
    created_at: u64,
    id: [u8; 32],
    part: String,
    offset: u64,
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct StoredRow {
    kind: u16,
    pubkey: [u8; 32],
    created_at: u64,
    id: [u8; 32],
    sig_hex: String,
    full: u8,
    utf8: u8,
    tags_text: Vec<Vec<String>>,
    content_text: String,
    part: String,
    offset: u64,
}

/// The rows of a sample: the hash of their id under `seed` is at most `max`.
#[derive(Clone, Copy)]
struct Cut {
    seed: u64,
    max: u64,
}

/// The `full` and `lean` rows of one partition between two keys, and in the sample: the condition of both reads of a
/// page. The key bounds compare column by column, so the primary index skips the granules outside them; a tuple does
/// not.
struct Rows<'a> {
    partition: &'a str,
    /// Rows after this key.
    after: Option<&'a Kept>,
    /// Rows up to this key.
    last: Option<&'a Kept>,
    cut: Option<Cut>,
}

impl Rows<'_> {
    fn filter(&self) -> String {
        let mut sql = format!("_partition_id = ? AND {SIGNED}");
        if self.cut.is_some() {
            sql.push_str(" AND cityHash64(id, ?) <= ?");
        }
        if self.after.is_some() {
            sql.push_str(
                " AND (kind > ? OR kind = ? AND (pubkey > unhex(?) OR pubkey = unhex(?) \
                 AND (created_at > ? OR created_at = ? AND id > unhex(?))))",
            );
        }
        if self.last.is_some() {
            sql.push_str(
                " AND (kind < ? OR kind = ? AND (pubkey < unhex(?) OR pubkey = unhex(?) \
                 AND (created_at < ? OR created_at = ? AND id <= unhex(?))))",
            );
        }
        sql
    }

    fn bind(&self, mut query: clickhouse::query::Query) -> clickhouse::query::Query {
        query = query.bind(self.partition);
        if let Some(c) = self.cut {
            query = query.bind(c.seed).bind(c.max);
        }
        for k in [self.after, self.last].into_iter().flatten() {
            let (pubkey, id) = (hex::encode(k.pubkey), hex::encode(k.id));
            query = query
                .bind(k.kind)
                .bind(k.kind)
                .bind(&pubkey)
                .bind(&pubkey)
                .bind(k.created_at)
                .bind(k.created_at)
                .bind(&id);
        }
        query
    }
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

/// maintain's daily scrub sample, `scrub --sample n` with no bar (docs/spec/code.md#roles): `bad` of the document is
/// the count of rows whose id or signature does not verify, which raises `ScrubFailed` (docs/spec/flow.md#alerts).
/// Its reads carry bulk ids, so `bulk::cancel` stops it.
pub async fn sample(store: &Store, n: NonZeroU64) -> Result<ScrubDoc, Error> {
    check(store, Some(n.get()), None::<Bar<std::io::Sink>>).await
}

/// The bar of scrub: the rows checked of `total`.
pub fn bar<W: Write>(out: W, total: u64) -> Bar<W> {
    Bar::new(out, "events", "events", total)
}

/// The rows a scrub checks: those of `events FINAL` at level `full` or `lean`, or `sample` of them. Read only for the
/// bar.
pub async fn total(store: &Store, sample: Option<u64>) -> Result<u64, Error> {
    let rows = bulk::limited(store.clickhouse())
        .query(&format!(
            "SELECT count() FROM events FINAL WHERE {SIGNED} {PER_PARTITION}, {KEYS}"
        ))
        .fetch_one::<u64>()
        .await
        .map_err(ch_error("count the events"))?;
    Ok(sample.map_or(rows, |n| n.min(rows)))
}

/// The `full` and `lean` rows: a `meta` row has no signature, and a `lean` row has no content, so only its signature
/// on the stored id is checked (docs/spec/cli.md#short-commands).
///
/// Each partition is read in pages of keys, in key order: `FINAL` on the key columns alone chooses the rows, and a
/// second read takes their bodies part by part. So the order is the same on each run over the same record, and so
/// are the first 100 bad ids.
pub async fn check<W: Write>(
    store: &Store,
    sample: Option<u64>,
    bar: Option<Bar<W>>,
) -> Result<ScrubDoc, Error> {
    let ch = bulk::limited(store.clickhouse());
    check_in(&ch, &Ids::of(&ch).await?, sample, bar).await
}

/// `check` on the `events` of the database of `ch`: the record, or the scratch database of `backup verify`. Its reads
/// of the rows carry the bulk ids `ids` of the record.
pub(crate) async fn check_in<W: Write>(
    ch: &clickhouse::Client,
    ids: &Ids,
    sample: Option<u64>,
    mut bar: Option<Bar<W>>,
) -> Result<ScrubDoc, Error> {
    let mut doc = ScrubDoc {
        format: ScrubFormat::V1,
        ok: true,
        stop: None,
        checked: 0,
        bad: 0,
        bad_id: 0,
        bad_sig: 0,
        bad_ids: Vec::new(),
    };
    // A sample is the `n` rows with the smallest hash of their id under a seed of this run, so each page below takes
    // its share of one fixed set.
    let cut = match sample {
        Some(n) => {
            let seed = RandomState::new().hash_one(n);
            let max = ids
                .tag(
                    ch.query(&format!(
                        "SELECT max(h) FROM (SELECT cityHash64(id, ?) AS h FROM events FINAL WHERE {SIGNED} \
                         ORDER BY h LIMIT ?) {PER_PARTITION}, {KEYS}"
                    )),
                    "scrub",
                )
                .bind(seed)
                .bind(n)
                .fetch_one::<u64>()
                .await
                .map_err(ch_error("sample the events"))?;
            Some(Cut { seed, max })
        }
        None => None,
    };
    // From `events` itself, so a missing table is an error and never a scrub of no row. ClickHouse answers it from the
    // metadata of the parts (`_minmax_count_projection`): measured, 39 rows read for 39 parts of 274,511 rows.
    let partitions = ch
        .query("SELECT _partition_id FROM events GROUP BY _partition_id ORDER BY _partition_id")
        .fetch_all::<String>()
        .await
        .map_err(ch_error("list the partitions"))?;
    'read: for partition in &partitions {
        let mut after: Option<Kept> = None;
        loop {
            // A merge or a mutation that ends between the two reads replaces a part of the page: read it again.
            let (mut page, verdicts) = loop {
                let page = keys(ch, ids, partition, after.as_ref(), cut).await?;
                if let Some(verdicts) =
                    bodies(ch, ids, partition, after.as_ref(), &page, cut).await?
                {
                    break (page, verdicts);
                }
            };
            for (kept, verdict) in page.iter().zip(verdicts) {
                // Two ids of one hash at the cut would add a row to the sample.
                if sample.is_some_and(|n| doc.checked >= n) {
                    break 'read;
                }
                doc.add(&kept.id, verdict);
                if let Some(bar) = bar.as_mut() {
                    bar.add(1);
                }
            }
            if page.len() < PAGE {
                break;
            }
            after = page.pop();
        }
    }
    if let Some(bar) = bar {
        bar.finish();
    }
    doc.ok = doc.bad == 0;
    Ok(doc)
}

/// The next `PAGE` rows of `partition` that `FINAL` keeps at level `full` or `lean`, in key order, after the key of
/// `after`.
async fn keys(
    ch: &clickhouse::Client,
    ids: &Ids,
    partition: &str,
    after: Option<&Kept>,
    cut: Option<Cut>,
) -> Result<Vec<Kept>, Error> {
    let rows = Rows {
        partition,
        after,
        last: None,
        cut,
    };
    let query = ids.tag(
        ch.query(&format!(
            "SELECT kind, pubkey, created_at, id, _part AS part, _part_offset AS offset FROM events FINAL \
             WHERE {} ORDER BY kind, pubkey, created_at, id LIMIT {PAGE} {PER_PARTITION}, {KEYS}",
            rows.filter()
        )),
        "scrub",
    );
    rows.bind(query)
        .fetch_all::<Kept>()
        .await
        .map_err(ch_error("read the keys"))
}

/// The verdict of each row of `page`, the page of `partition` after the key of `after`, in its order. `None`: a row
/// of the page is no longer in an active part.
async fn bodies(
    ch: &clickhouse::Client,
    ids: &Ids,
    partition: &str,
    after: Option<&Kept>,
    page: &[Kept],
    cut: Option<Cut>,
) -> Result<Option<Vec<Verdict>>, Error> {
    if page.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let at: HashMap<(&str, u64), usize> = page
        .iter()
        .enumerate()
        .map(|(i, kept)| ((kept.part.as_str(), kept.offset), i))
        .collect();
    let rows = Rows {
        partition,
        after,
        last: page.last(),
        cut,
    };
    let query = ids.tag(
        ch.query(&format!(
            "SELECT {COLUMNS} FROM events WHERE {} SETTINGS {BODIES}",
            rows.filter()
        )),
        "scrub",
    );
    let mut verdicts: Vec<Option<Verdict>> = vec![None; page.len()];
    let mut read = rows
        .bind(query)
        .fetch::<StoredRow>()
        .map_err(ch_error("read the events"))?;
    while let Some(row) = read.next().await.map_err(ch_error("read the events"))? {
        // A row that `FINAL` does not keep: another copy of a key of the page, or a row written after the key read.
        if let Some(&i) = at.get(&(row.part.as_str(), row.offset)) {
            verdicts[i] = Some(verify(row));
        }
    }
    Ok(verdicts.into_iter().collect())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Good,
    BadId,
    BadSig,
}

impl ScrubDoc {
    fn add(&mut self, id: &[u8; 32], verdict: Verdict) {
        self.checked += 1;
        match verdict {
            Verdict::Good => return,
            Verdict::BadId => self.bad_id += 1,
            Verdict::BadSig => self.bad_sig += 1,
        }
        self.bad += 1;
        if self.bad_ids.len() < BAD_IDS {
            self.bad_ids.push(hex::encode(id));
        }
    }
}

/// The checks of admission (docs/spec/collect.md#verification) on the stored fields. A `full` row: the id computed
/// again, then the full Schnorr check. A `lean` row: the Schnorr check on the stored id, so it can only be a bad
/// signature.
fn verify(row: StoredRow) -> Verdict {
    let mut sig = [0u8; 64];
    // The hex of a `FixedString(64)` always has 128 digits.
    if hex::decode_to_slice(&row.sig_hex, &mut sig).is_err() {
        return Verdict::BadSig;
    }
    let (id, pubkey) = (EventId(row.id), PubKey(row.pubkey));
    let checked = if row.full == 0 {
        verify::signature(&id, &pubkey, &sig)
    } else {
        if row.utf8 == 0 {
            return Verdict::BadId;
        }
        verify::stored(&Event {
            id,
            pubkey,
            created_at: row.created_at,
            kind: Kind(row.kind),
            tags: row.tags_text,
            content: row.content_text,
            sig,
        })
    };
    match checked {
        Ok(()) => Verdict::Good,
        Err(Reject::BadSig) => Verdict::BadSig,
        // `stored` gives no other reject: a row that is no event of its id.
        Err(_) => Verdict::BadId,
    }
}
