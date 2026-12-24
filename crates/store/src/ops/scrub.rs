//! `bigbrotr scrub [--sample N]`: computes the id and checks the signature of each stored event again, and writes
//! nothing (docs/spec/cli.md#short-commands).

use std::collections::{HashMap, HashSet};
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ScrubFormat {
    #[serde(rename = "bigbrotr.scrub/1")]
    V1,
}

const BAD_IDS: usize = 100;

/// The rows of one key read: a page of 7 MiB in the binary.
const PAGE: usize = 65_536;

/// The places of a sample: it reads runs of neighbour rows, so its cost is that of at most this many granules, whatever
/// the size of the record.
const PLACES: u64 = 1_000;

/// The bad rows of a sample that one read looks up by their keys: 100 KB of query.
const LOOKUP: usize = 500;

/// The places of one read of a sample. The engine takes 262,144 bytes of query text (`max_query_size`); a place is at
/// most 20 digits and a comma.
const AT: usize = 10_000;

/// The settings of each `FINAL` read: the keys of a page, the count of the bar. `FINAL` merges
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

/// An active part of `events`.
#[derive(Debug, PartialEq, Eq, Hash, clickhouse::Row, Deserialize)]
struct Part {
    partition: String,
    name: String,
    rows: u64,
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

/// The `full` and `lean` rows of one partition that a page holds: the condition of both of its reads.
#[derive(Clone, Copy)]
struct Rows<'a> {
    partition: &'a str,
    of: Of<'a>,
}

/// The key bounds compare column by column, so the primary index skips the granules outside them; a tuple does not.
#[derive(Clone, Copy)]
enum Of<'a> {
    Between {
        /// Rows after this key.
        after: Option<&'a Kept>,
        /// Rows up to this key.
        last: Option<&'a Kept>,
    },
    /// The rows of these keys.
    Keys(&'a [Kept]),
}

impl Rows<'_> {
    fn filter(&self) -> String {
        let mut sql = format!("_partition_id = ? AND {SIGNED}");
        match self.of {
            Of::Between { after, last } => {
                if after.is_some() {
                    sql.push_str(
                        " AND (kind > ? OR kind = ? AND (pubkey > unhex(?) OR pubkey = unhex(?) \
                         AND (created_at > ? OR created_at = ? AND id > unhex(?))))",
                    );
                }
                if last.is_some() {
                    sql.push_str(
                        " AND (kind < ? OR kind = ? AND (pubkey < unhex(?) OR pubkey = unhex(?) \
                         AND (created_at < ? OR created_at = ? AND id <= unhex(?))))",
                    );
                }
            }
            Of::Keys(keys) => {
                let keys: Vec<String> = keys
                    .iter()
                    .map(|k| {
                        format!(
                            "({}, unhex('{}'), {}, unhex('{}'))",
                            k.kind,
                            hex::encode(k.pubkey),
                            k.created_at,
                            hex::encode(k.id)
                        )
                    })
                    .collect();
                sql.push_str(&format!(
                    " AND (kind, pubkey, created_at, id) IN ({})",
                    keys.join(", ")
                ));
            }
        }
        sql
    }

    fn bind(&self, mut query: clickhouse::query::Query) -> clickhouse::query::Query {
        query = query.bind(self.partition);
        let Of::Between { after, last } = self.of else {
            return query;
        };
        for k in [after, last].into_iter().flatten() {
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

/// maintain's weekly scrub sample, `scrub --sample n` with no bar (docs/spec/code.md#roles): `bad` of the document is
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
    let ch = bulk::limited(store.clickhouse());
    if let Some(n) = sample
        && is_sample(n, &parts(&ch).await?)
    {
        return Ok(n);
    }
    ch.query(&format!(
        "SELECT count() FROM events FINAL WHERE {SIGNED} {PER_PARTITION}, {KEYS}"
    ))
    .fetch_one::<u64>()
    .await
    .map_err(ch_error("count the events"))
}

/// The `full` and `lean` rows: a `meta` row has no signature, and a `lean` row has no content, so only its signature
/// on the stored id is checked (docs/spec/cli.md#short-commands). With `sample`, that many of them (`some`); a sample
/// of more than half of the stored rows is a check of every row.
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
    bar: Option<Bar<W>>,
) -> Result<ScrubDoc, Error> {
    let mut run = Run {
        doc: ScrubDoc {
            format: ScrubFormat::V1,
            ok: true,
            stop: None,
            checked: 0,
            bad: 0,
            bad_id: 0,
            bad_sig: 0,
            bad_ids: Vec::new(),
        },
        bar,
    };
    match sample {
        Some(n) if is_sample(n, &parts(ch).await?) => some(ch, ids, n, &mut run).await?,
        _ => every(ch, ids, &mut run).await?,
    }
    if let Some(bar) = run.bar {
        bar.finish();
    }
    run.doc.ok = run.doc.bad == 0;
    Ok(run.doc)
}

/// Whether `n` rows are a sample of `parts`, not nearly all of their rows.
fn is_sample(n: u64, parts: &[Part]) -> bool {
    n <= parts.iter().map(|p| p.rows).sum::<u64>() / 2
}

/// Every row. Each partition is read in pages of keys, in key order: `FINAL` on the key columns alone chooses the rows,
/// and a second read takes their bodies part by part. So the order is the same on each run over the same record, and so
/// are the first 100 bad ids.
async fn every<W: Write>(
    ch: &clickhouse::Client,
    ids: &Ids,
    run: &mut Run<W>,
) -> Result<(), Error> {
    // From `events` itself, so a missing table is an error and never a scrub of no row. ClickHouse answers it from the
    // metadata of the parts (`_minmax_count_projection`): measured, 39 rows read for 39 parts of 274,511 rows.
    let partitions = ch
        .query("SELECT _partition_id FROM events GROUP BY _partition_id ORDER BY _partition_id")
        .fetch_all::<String>()
        .await
        .map_err(ch_error("list the partitions"))?;
    for partition in &partitions {
        let mut after: Option<Kept> = None;
        loop {
            let of = Of::Between {
                after: after.as_ref(),
                last: None,
            };
            let mut checked = page(ch, ids, Rows { partition, of }).await?;
            for (kept, verdict) in &checked {
                run.checked();
                run.found(&kept.id, *verdict);
            }
            if checked.len() < PAGE {
                break;
            }
            after = checked.pop().map(|(kept, _)| kept);
        }
    }
    Ok(())
}

/// `n` of the stored rows, in runs of neighbours at up to `PLACES` places, spread evenly over the parts from a random
/// start. It reads the granules of these places alone, by their position in the part, so its cost does not grow with
/// the record. A row is read as it is stored; one that is bad counts only when it is the copy that `FINAL` keeps: a
/// repair writes a good copy beside a bad one, which a merge then takes away.
///
/// A place can give fewer rows than its run (`meta` rows, the end of a part, a part that a merge took away since the
/// list): more places follow, twice as many each time, until `n` rows are checked or every place of the record is read.
async fn some<W: Write>(
    ch: &clickhouse::Client,
    ids: &Ids,
    n: u64,
    run: &mut Run<W>,
) -> Result<(), Error> {
    let len = n.div_ceil(PLACES);
    let mut seen: HashSet<[u8; 32]> = HashSet::new();
    let mut read = 0;
    while run.doc.checked < n {
        let parts = parts(ch).await?;
        let places: u64 = parts.iter().map(|p| p.rows.div_ceil(len)).sum();
        let take = (n - run.doc.checked).div_ceil(len).max(read).min(places);
        for (part, mut of_part) in spread(&parts, len, places, take) {
            // In their order, so that no two reads of a part read the same granules.
            of_part.sort_unstable();
            for at in of_part.chunks(AT) {
                let bad = in_part(ch, ids, part, (len, at), (n, &mut seen), run).await?;
                for keys in bad.chunks(LOOKUP) {
                    let rows = Rows {
                        partition: &part.partition,
                        of: Of::Keys(keys),
                    };
                    for (kept, verdict) in page(ch, ids, rows).await? {
                        run.found(&kept.id, verdict);
                    }
                }
                if run.doc.checked == n {
                    return Ok(());
                }
            }
        }
        if take == places {
            return Ok(());
        }
        read += take;
    }
    Ok(())
}

/// `take` of the `places` runs of `len` rows of `parts`, each once, by part, in no order. The step is the golden
/// section of the places: whatever their number, the places taken lie evenly over all of them.
fn spread(parts: &[Part], len: u64, places: u64, take: u64) -> HashMap<&Part, Vec<u64>> {
    let start = u128::from(RandomState::new().hash_one(take));
    let (all, step) = (u128::from(places.max(1)), u128::from(coprime(places)));
    // The first place of each part, and its part.
    let mut from = 0;
    let firsts: Vec<(u64, &Part)> = parts
        .iter()
        .map(|p| {
            let first = from;
            from += p.rows.div_ceil(len);
            (first, p)
        })
        .collect();
    let mut out: HashMap<&Part, Vec<u64>> = HashMap::new();
    for i in 0..take {
        let place = u64::try_from((start + u128::from(i) * step) % all).unwrap_or_default();
        let of = firsts.partition_point(|(first, _)| *first <= place);
        if let Some((first, part)) = of.checked_sub(1).and_then(|i| firsts.get(i)) {
            out.entry(part).or_default().push(place - first);
        }
    }
    out
}

/// The number nearest above the golden section of `n` that shares no divisor with it: its multiples modulo `n` give
/// each number below `n` once.
fn coprime(n: u64) -> u64 {
    let gcd = |mut a: u64, mut b: u64| {
        while b > 0 {
            (a, b) = (b, a % b);
        }
        a
    };
    let golden = u64::try_from(u128::from(n) * 618_034 / 1_000_000).unwrap_or(n);
    (golden.max(1)..).find(|s| gcd(*s, n) == 1).unwrap_or(1)
}

/// The rows of the places `at`, runs of `len` rows, of `part`: each is checked, until `n` are, but for those `seen`
/// before. Gives the keys of the bad ones.
async fn in_part<W: Write>(
    ch: &clickhouse::Client,
    ids: &Ids,
    part: &Part,
    (len, at): (u64, &[u64]),
    (n, seen): (u64, &mut HashSet<[u8; 32]>),
    run: &mut Run<W>,
) -> Result<Vec<Kept>, Error> {
    let query = ids.tag(
        ch.query(&format!(
            "SELECT {COLUMNS} FROM events WHERE _part = ? AND intDiv(_part_offset, ?) IN ? AND {SIGNED} \
             SETTINGS {BODIES}"
        )),
        "scrub",
    );
    let mut rows = query
        .bind(&part.name)
        .bind(len)
        .bind(at)
        .fetch::<StoredRow>()
        .map_err(ch_error("read a sample of the events"))?;
    let mut bad = Vec::new();
    while run.doc.checked < n {
        let row = rows.next().await;
        let Some(row) = row.map_err(ch_error("read a sample of the events"))? else {
            break;
        };
        if !seen.insert(row.id) {
            continue;
        }
        run.checked();
        let kept = Kept {
            kind: row.kind,
            pubkey: row.pubkey,
            created_at: row.created_at,
            id: row.id,
            part: row.part.clone(),
            offset: row.offset,
        };
        if verify(row) != Verdict::Good {
            bad.push(kept);
        }
    }
    Ok(bad)
}

/// The active parts of `events`.
async fn parts(ch: &clickhouse::Client) -> Result<Vec<Part>, Error> {
    ch.query(
        "SELECT partition_id AS partition, name, rows FROM system.parts \
         WHERE active AND database = currentDatabase() AND table = 'events' ORDER BY name",
    )
    .fetch_all()
    .await
    .map_err(ch_error("list the parts of the events"))
}

/// The next `PAGE` of `rows` that `FINAL` keeps, in key order, each with its verdict.
async fn page(
    ch: &clickhouse::Client,
    ids: &Ids,
    rows: Rows<'_>,
) -> Result<Vec<(Kept, Verdict)>, Error> {
    // A merge or a mutation that ends between the two reads replaces a part of the page: read it again.
    loop {
        let page = keys(ch, ids, rows).await?;
        if let Some(verdicts) = bodies(ch, ids, rows, &page).await? {
            return Ok(page.into_iter().zip(verdicts).collect());
        }
    }
}

async fn keys(ch: &clickhouse::Client, ids: &Ids, rows: Rows<'_>) -> Result<Vec<Kept>, Error> {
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

/// The verdict of each row of `page`, the keys that `rows` gave, in its order. `None`: a row of the page is no longer
/// in an active part.
async fn bodies(
    ch: &clickhouse::Client,
    ids: &Ids,
    mut rows: Rows<'_>,
    page: &[Kept],
) -> Result<Option<Vec<Verdict>>, Error> {
    if page.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let at: HashMap<(&str, u64), usize> = page
        .iter()
        .enumerate()
        .map(|(i, kept)| ((kept.part.as_str(), kept.offset), i))
        .collect();
    if let Of::Between { after, .. } = rows.of {
        rows.of = Of::Between {
            after,
            last: page.last(),
        };
    }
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

/// The document of a run while it reads, and its bar.
struct Run<W: Write> {
    doc: ScrubDoc,
    bar: Option<Bar<W>>,
}

impl<W: Write> Run<W> {
    /// One more row is checked.
    fn checked(&mut self) {
        self.doc.checked += 1;
        if let Some(bar) = self.bar.as_mut() {
            bar.add(1);
        }
    }

    /// The verdict of the checked row `id`.
    fn found(&mut self, id: &[u8; 32], verdict: Verdict) {
        let doc = &mut self.doc;
        match verdict {
            Verdict::Good => return,
            Verdict::BadId => doc.bad_id += 1,
            Verdict::BadSig => doc.bad_sig += 1,
        }
        doc.bad += 1;
        if doc.bad_ids.len() < BAD_IDS {
            doc.bad_ids.push(hex::encode(id));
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn parts(rows: &[u64]) -> Vec<Part> {
        rows.iter()
            .enumerate()
            .map(|(i, &rows)| Part {
                partition: "202612".to_owned(),
                name: i.to_string(),
                rows,
            })
            .collect()
    }

    // Property: a sample takes each place at most once, and all of them when it takes as many as there are; each place
    // is one of its part; a sample of 1,000 places gives each part its share of the rows, but for 5 places. Source of
    // truth: the places of the parts, numbered here by hand. Cases: one row, a part of a few rows beside a large one,
    // numbers of places with a divisor in common with the step, a run longer than a part.
    #[test]
    fn each_place_once() {
        for (rows, len) in [
            (vec![1], 1),
            (vec![2, 1, 1], 1),
            (vec![3, 7, 100, 1], 10),
            (vec![618, 382], 1),
            (vec![5_000, 5_000, 10_000], 7),
        ] {
            let parts = parts(&rows);
            let all: BTreeSet<(String, u64)> = parts
                .iter()
                .flat_map(|p| (0..p.rows.div_ceil(len)).map(|i| (p.name.clone(), i)))
                .collect();
            let places = u64::try_from(all.len()).unwrap();
            for take in [1, places.div_ceil(3), places] {
                let mut taken = BTreeSet::new();
                for (part, of) in spread(&parts, len, places, take) {
                    for place in of {
                        assert!(taken.insert((part.name.clone(), place)), "{rows:?}");
                    }
                }
                assert_eq!(u64::try_from(taken.len()).unwrap(), take, "{rows:?}");
                assert!(taken.is_subset(&all), "{rows:?}");
            }
        }
        let parts = parts(&[1_000_000, 9_000_000, 90_000_000]);
        let taken = spread(&parts, 100, 1_000_000, 1_000);
        for (part, share) in parts.iter().zip([10, 90, 900]) {
            assert!(taken[part].len().abs_diff(share) <= 5, "{part:?}");
        }
    }
}
