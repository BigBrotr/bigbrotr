//! The history store of load test row 3 (docs/spec/code.md#history-store): the events of a history export in five
//! files of fixed-width records, read with `read_at`, so a relay answers `REQ`, `COUNT` and NIP-77 from disk with
//! nothing in RAM per event. `Server::spawn_history_on` gives its relays one; such a relay answers by the rules of a
//! relay that holds the same events in RAM, and takes no write.
//!
//! The files, every number little-endian:
//! - `events.jsonl`: the JSON of each event (`Event::to_json`, the bytes a frame carries), one line each, in the
//!   order of `(created_at, id)`;
//! - `events.bin`: per event its offset in `events.jsonl`, `created_at` and `id` (48 B); the number of an event is
//!   its place here;
//! - `pairs.bin`: per relay its pairs, each `created_at`, `id` and event number (44 B), in the order of
//!   `(created_at, id)`;
//! - `relays.bin`: the number of events and the length of `events.jsonl`, then the first pair of each relay and the
//!   number of pairs (8 B each);
//! - `ids.bin`: per event its `id` and number (36 B), in the order of the ids.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::ops::Range;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bigbrotr_core::{Event, EventId};
use negentropy::{Bound, Error, Id, Item, NegentropyStorageBase};

use crate::loadtest::feed::{self, Copy, Skip, Skipped};
use crate::wire::Filter;
use crate::{Nip77, lock, neg};

const JSONL: &str = "events.jsonl";
const EVENTS: &str = "events.bin";
const PAIRS: &str = "pairs.bin";
const RELAYS: &str = "relays.bin";
const IDS: &str = "ids.bin";
/// A temporary file of a build: the relays of each event, in the order of the events.
const LISTS: &str = "lists.tmp";

/// The widths of the records and of the head of `relays.bin`.
const EVENT: u8 = 48;
const PAIR: u8 = 44;
const ID: u8 = 36;
const HEAD: u8 = 16;
/// The bytes of one id in a NIP-77 `IdList` (hex), the least that a client takes per pair of a NIP-77 relay.
pub(crate) const ID_BYTES: u64 = 64;

/// Lines that one worker of `Store::build` parses and checks at a time.
const BLOCK: usize = 1_000;
/// Pairs read at once by a walk of a window and by a NEG set: 44 KiB.
const CHUNK: u16 = 1_024;
/// The bytes of pairs that a build holds per relay before it writes them.
const SCATTER: usize = 32 << 10;

/// The events of a history export on disk, opened. In RAM: the first pair of each relay, 8 B per relay.
#[derive(Debug)]
pub struct Store {
    jsonl: File,
    events: File,
    pairs: File,
    ids: File,
    /// The first pair of each relay, then the number of pairs.
    starts: Vec<u64>,
    count: u64,
    jsonl_len: u64,
}

/// What `Store::build` held and skipped.
#[derive(Debug)]
pub struct Built {
    pub events: u64,
    pub pairs: u64,
    /// The least bytes that a client takes from the store to hold every pair (docs/spec/code.md#history-store): an
    /// id in an `IdList` (`ID_BYTES`) per pair of a NIP-77 relay, the JSON per pair of a `paged` relay, and the JSON
    /// once (its body) per event that no `paged` relay holds.
    pub least_bytes: u64,
    /// The lines that `feed::read_line` skips, by reason: none of them is held.
    pub skipped: Skipped,
}

/// The history of the relays of one server: relay `i` answers as relay `first + i` of the store.
#[derive(Clone, Debug)]
pub struct History {
    pub store: Arc<Store>,
    pub first: usize,
}

/// The store and the relay of it that one relay of a server answers as.
#[derive(Clone, Debug)]
pub(crate) struct Held {
    pub(crate) store: Arc<Store>,
    pub(crate) rank: usize,
}

/// One pair of `pairs.bin`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pair {
    created_at: u64,
    id: [u8; 32],
    event: u32,
}

impl Pair {
    fn key(&self) -> (u64, [u8; 32]) {
        (self.created_at, self.id)
    }

    fn of(record: &[u8]) -> Pair {
        Pair {
            created_at: u64_at(record, 0),
            id: id_at(record, 8),
            event: u32_at(record, 40),
        }
    }
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    b.get(at..at + 8)
        .and_then(|s| s.try_into().ok())
        .map_or(0, u64::from_le_bytes)
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4)
        .and_then(|s| s.try_into().ok())
        .map_or(0, u32::from_le_bytes)
}

fn id_at(b: &[u8], at: usize) -> [u8; 32] {
    b.get(at..at + 32)
        .and_then(|s| s.try_into().ok())
        .unwrap_or([0; 32])
}

fn wide(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// The byte offset of record `i` of `width` bytes.
fn offset(i: u64, width: u8) -> u64 {
    i.saturating_mul(u64::from(width))
}

fn broken(file: &str, what: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{file}: {what}"))
}

/// `len` bytes of `file` at `at`; a short file is an error that names it.
fn read(file: &File, name: &str, at: u64, len: u64) -> io::Result<Vec<u8>> {
    let len = usize::try_from(len).map_err(|_| broken(name, format!("a read of {len} B")))?;
    let mut buf = vec![0; len];
    file.read_exact_at(&mut buf, at)
        .map_err(|e| io::Error::new(e.kind(), format!("{name}: {e}")))?;
    Ok(buf)
}

impl Store {
    /// Builds the store in `dir` from the files `lines`, read in their order, of `relays TAB event JSON` lines sorted
    /// by `created_at`, then `id` (the history export, in parts), with the skip rules of `feed::read_line`, checked on
    /// `workers` threads. The lines of one id are one event on the union of their relays; a line before the one above
    /// it in that order, also across files, is an error. Each
    /// file is on disk (`sync_all`) when it returns. In RAM: 32 KiB per relay, and the ids of 1/256 of the events
    /// while `ids.bin` is sorted. `paged` names the relays that serve history by `REQ` pages only: `Built::least_bytes`
    /// counts by it.
    pub fn build<P: AsRef<Path>>(
        lines: &[P],
        dir: &Path,
        relays: usize,
        max_event_size: usize,
        workers: usize,
        paged: &dyn Fn(usize) -> bool,
    ) -> io::Result<(Store, Built)> {
        fs::create_dir_all(dir)?;
        let mut out = Writer::create(dir, (0..relays).map(paged).collect())?;
        let skipped = Skipped::default();
        // Each file splits on its own, so a part without a last newline never joins two lines.
        let mut input = lines
            .iter()
            .map(|p| File::open(p).map(|f| BufReader::new(f).split(b'\n')))
            .collect::<io::Result<Vec<_>>>()?
            .into_iter()
            .flatten();
        loop {
            let block = input
                .by_ref()
                .take(BLOCK.saturating_mul(workers.max(1)))
                .collect::<io::Result<Vec<_>>>()?;
            if block.is_empty() {
                break;
            }
            for read in parse(&block, relays, max_event_size, workers) {
                match read {
                    Ok(copy) => out.add(copy)?,
                    Err(skip) => skipped.add(skip),
                }
            }
        }
        let (events, pairs, least_bytes) = out.finish()?;
        let built = Built {
            events,
            pairs,
            least_bytes,
            skipped,
        };
        Ok((Store::open(dir)?, built))
    }

    /// Opens the store of `dir`. `relays.bin` gives the length of every other file: a file of another length, or a
    /// start of a relay past the start after it, is an error that names the file.
    pub fn open(dir: &Path) -> io::Result<Store> {
        let open = |name: &str| {
            File::open(dir.join(name)).map_err(|e| io::Error::new(e.kind(), format!("{name}: {e}")))
        };
        let mut head = Vec::new();
        open(RELAYS)?.read_to_end(&mut head)?;
        let fixed = usize::from(HEAD);
        if head.len() < fixed + 8 || !(head.len() - fixed).is_multiple_of(8) {
            let what = format!("{} B is no head and list of starts", head.len());
            return Err(broken(RELAYS, what));
        }
        let (count, jsonl_len) = (u64_at(&head, 0), u64_at(&head, 8));
        let starts: Vec<u64> = head[fixed..]
            .as_chunks::<8>()
            .0
            .iter()
            .map(|s| u64::from_le_bytes(*s))
            .collect();
        if starts.first() != Some(&0) {
            return Err(broken(
                RELAYS,
                "the first relay does not start at pair 0".into(),
            ));
        }
        if let Some((r, w)) = starts.windows(2).enumerate().find(|(_, w)| w[0] > w[1]) {
            let what = format!("relay {r} starts at pair {}, past the end {}", w[0], w[1]);
            return Err(broken(RELAYS, what));
        }
        if count > u64::from(u32::MAX) + 1 {
            return Err(broken(RELAYS, format!("{count} events")));
        }
        let pairs = starts.last().copied().unwrap_or(0);
        let store = Store {
            jsonl: open(JSONL)?,
            events: open(EVENTS)?,
            pairs: open(PAIRS)?,
            ids: open(IDS)?,
            starts,
            count,
            jsonl_len,
        };
        for (name, file, want) in [
            (JSONL, &store.jsonl, jsonl_len),
            (EVENTS, &store.events, offset(count, EVENT)),
            (PAIRS, &store.pairs, offset(pairs, PAIR)),
            (IDS, &store.ids, offset(count, ID)),
        ] {
            let got = file.metadata()?.len();
            if got != want {
                return Err(broken(name, format!("{got} B, {RELAYS} gives {want} B")));
            }
        }
        Ok(store)
    }

    /// The relays of the store.
    pub fn relays(&self) -> usize {
        self.starts.len().saturating_sub(1)
    }

    pub fn events(&self) -> u64 {
        self.count
    }

    pub fn pairs(&self) -> u64 {
        self.starts.last().copied().unwrap_or(0)
    }

    /// The pairs of relay `rank`; 0 for a relay that the store does not have.
    pub fn pairs_of(&self, rank: usize) -> u64 {
        self.span(rank).map_or(0, |r| r.end - r.start)
    }

    /// The bytes of the JSON of every event, the line ends left out.
    pub fn json_bytes(&self) -> u64 {
        self.jsonl_len.saturating_sub(self.count)
    }

    /// Calls `each` with the `created_at` and id of each event that relay `rank` holds in `[from, to)`, in the order
    /// of `(created_at, id)`, until it fails: load test row 0 judges each `ok` history session against them.
    pub fn held(
        &self,
        rank: usize,
        from: u64,
        to: u64,
        mut each: impl FnMut(u64, EventId) -> io::Result<()>,
    ) -> io::Result<()> {
        let Some(until) = to.checked_sub(1) else {
            return Ok(());
        };
        let range = self.window(rank, from, until)?;
        let mut at = range.start;
        while at < range.end {
            let next = range.end.min(at + u64::from(CHUNK));
            for p in self.pairs_in(at..next)? {
                each(p.created_at, EventId(p.id))?;
            }
            at = next;
        }
        Ok(())
    }

    /// The pairs of relay `rank`; an error for a relay that the store does not have.
    fn span(&self, rank: usize) -> io::Result<Range<u64>> {
        match (self.starts.get(rank), self.starts.get(rank + 1)) {
            (Some(start), Some(end)) => Ok(*start..*end),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("the store has no relay {rank} of {}", self.relays()),
            )),
        }
    }

    fn pairs_in(&self, range: Range<u64>) -> io::Result<Vec<Pair>> {
        let len = offset(range.end.saturating_sub(range.start), PAIR);
        let bytes = read(&self.pairs, PAIRS, offset(range.start, PAIR), len)?;
        Ok(bytes
            .chunks_exact(usize::from(PAIR))
            .map(Pair::of)
            .collect())
    }

    fn pair(&self, i: u64) -> io::Result<Pair> {
        Ok(Pair::of(&read(
            &self.pairs,
            PAIRS,
            offset(i, PAIR),
            u64::from(PAIR),
        )?))
    }

    /// The first pair of `range` whose key is at or above `key`.
    fn lower_bound(&self, range: Range<u64>, key: (u64, [u8; 32])) -> io::Result<u64> {
        let (mut lo, mut hi) = (range.start, range.end);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.pair(mid)?.key() < key {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        Ok(lo)
    }

    /// The pairs of relay `rank` with `created_at` in `[since, until]`.
    fn window(&self, rank: usize, since: u64, until: u64) -> io::Result<Range<u64>> {
        let span = self.span(rank)?;
        if since > until {
            return Ok(span.start..span.start);
        }
        let lo = self.lower_bound(span.clone(), (since, [0; 32]))?;
        let hi = match until.checked_add(1) {
            Some(next) => self.lower_bound(lo..span.end, (next, [0; 32]))?,
            None => span.end,
        };
        Ok(lo..hi)
    }

    /// Calls `each` with the pairs of `range` newest first, and in one second the lowest id first (the order of
    /// `crate::newest_first`), until it returns false. It reads `CHUNK` pairs at a time from the end and holds the
    /// pairs of one second.
    fn newest_first(
        &self,
        range: Range<u64>,
        mut each: impl FnMut(Pair) -> io::Result<bool>,
    ) -> io::Result<()> {
        // The pairs of one second, the highest id first.
        let mut second: Vec<Pair> = Vec::new();
        let mut end = range.end;
        while end > range.start {
            let from = end.saturating_sub(u64::from(CHUNK)).max(range.start);
            for p in self.pairs_in(from..end)?.into_iter().rev() {
                if second.first().is_some_and(|s| s.created_at != p.created_at) {
                    for q in second.drain(..).rev() {
                        if !each(q)? {
                            return Ok(());
                        }
                    }
                }
                second.push(p);
            }
            end = from;
        }
        for q in second.into_iter().rev() {
            if !each(q)? {
                break;
            }
        }
        Ok(())
    }

    /// The JSON of event `n`, without its newline.
    fn line(&self, n: u32) -> io::Result<Vec<u8>> {
        let n = u64::from(n);
        let last = n + 1 == self.count;
        let records = if last { 1 } else { 2 };
        let bytes = read(
            &self.events,
            EVENTS,
            offset(n, EVENT),
            offset(records, EVENT),
        )?;
        let from = u64_at(&bytes, 0);
        let to = if last {
            self.jsonl_len
        } else {
            u64_at(&bytes, usize::from(EVENT))
        };
        if from >= to || to > self.jsonl_len {
            return Err(broken(EVENTS, format!("event {n} spans {from} to {to}")));
        }
        let mut line = read(&self.jsonl, JSONL, from, to - from)?;
        if line.pop() != Some(b'\n') {
            return Err(broken(JSONL, format!("event {n} ends with no newline")));
        }
        Ok(line)
    }

    fn event(&self, n: u32) -> io::Result<Event> {
        bigbrotr_core::parse(&self.line(n)?)
            .map(|p| p.event)
            .map_err(|e| broken(JSONL, format!("event {n}: {e:?}")))
    }

    /// The number of the event `id`.
    fn find(&self, id: &[u8; 32]) -> io::Result<Option<u32>> {
        let (mut lo, mut hi) = (0, self.count);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let record = read(&self.ids, IDS, offset(mid, ID), u64::from(ID))?;
            match id_at(&record, 0).cmp(id) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Ok(Some(u32_at(&record, 32))),
            }
        }
        Ok(None)
    }

    /// The pair of event `n` on relay `rank`, if the relay holds it.
    fn holds(&self, rank: usize, n: u32) -> io::Result<Option<Pair>> {
        let record = read(
            &self.events,
            EVENTS,
            offset(u64::from(n), EVENT),
            u64::from(EVENT),
        )?;
        let key = (u64_at(&record, 8), id_at(&record, 16));
        let span = self.span(rank)?;
        let at = self.lower_bound(span.clone(), key)?;
        if at < span.end {
            let p = self.pair(at)?;
            if p.key() == key {
                return Ok(Some(p));
            }
        }
        Ok(None)
    }

    /// The events of relay `rank` that `f` matches, newest first and in one second the lowest id first, at most
    /// `take`.
    fn hits(&self, rank: usize, f: &Filter, take: usize) -> io::Result<Vec<Pair>> {
        let mut found = Vec::new();
        if take == 0 {
            return Ok(found);
        }
        let (since, until) = (f.since.unwrap_or(0), f.until.unwrap_or(u64::MAX));
        let fits =
            |p: &Pair| -> io::Result<bool> { Ok(!narrow(f) || f.matches(&self.event(p.event)?)) };
        match &f.ids {
            Some(ids) => {
                for id in ids.iter().collect::<BTreeSet<_>>() {
                    if let Some(n) = self.find(&id.0)?
                        && let Some(p) = self.holds(rank, n)?
                        && (since..=until).contains(&p.created_at)
                        && fits(&p)?
                    {
                        found.push(p);
                    }
                }
                found.sort_by_key(|p| (Reverse(p.created_at), p.id));
                found.truncate(take);
            }
            None => self.newest_first(self.window(rank, since, until)?, |p| {
                if fits(&p)? {
                    found.push(p);
                }
                Ok(found.len() < take)
            })?,
        }
        Ok(found)
    }

    /// The stored answer of relay `rank` to the filters of a `REQ`, as the RAM relay gives it: each filter takes its
    /// own `limit` of matching events, and the answer is their union, each once, newest first. The ids and their JSON.
    pub(crate) fn req(
        &self,
        rank: usize,
        filters: &[Filter],
    ) -> io::Result<Vec<(EventId, Vec<u8>)>> {
        let mut union = BTreeMap::new();
        for f in filters {
            for p in self.hits(rank, f, f.limit.unwrap_or(usize::MAX))? {
                union.insert((Reverse(p.created_at), p.id), p.event);
            }
        }
        union
            .into_iter()
            .map(|((_, id), n)| Ok((EventId(id), self.line(n)?)))
            .collect()
    }

    /// The events of relay `rank` that a filter matches, each once; `limit` does not cut a count. A window alone is
    /// counted from its ends.
    pub(crate) fn count(&self, rank: usize, filters: &[Filter]) -> io::Result<usize> {
        if let [f] = filters
            && f.ids.is_none()
            && !narrow(f)
        {
            let w = self.window(rank, f.since.unwrap_or(0), f.until.unwrap_or(u64::MAX))?;
            return usize::try_from(w.end - w.start).map_err(io::Error::other);
        }
        let mut union = BTreeSet::new();
        for f in filters {
            union.extend(self.hits(rank, f, usize::MAX)?.into_iter().map(|p| p.event));
        }
        Ok(union.len())
    }

    /// The NIP-77 session of relay `rank` for `filter`: its members are the events of the relay that the filter
    /// matches (`neg::Session`). A filter of a window alone, the one collect sends, is the run of `pairs.bin` of that
    /// window, read at each use; another filter is matched here and held as a vector.
    pub(crate) fn neg_open(
        self: &Arc<Self>,
        rank: usize,
        filter: &Filter,
        limits: Nip77,
    ) -> Result<neg::Session, String> {
        let failed = |e: io::Error| format!("error: store: {e}");
        if filter.ids.is_some() || narrow(filter) {
            let hits = self.hits(rank, filter, usize::MAX).map_err(failed)?;
            let members: Vec<(u64, EventId)> =
                hits.iter().map(|p| (p.created_at, EventId(p.id))).collect();
            return neg::Session::open(&members, limits);
        }
        // An event at `created_at` 2^64 - 1 is no member (`neg::Session::open`): the run ends below it.
        let until = filter.until.unwrap_or(u64::MAX).min(u64::MAX - 1);
        let run = self
            .window(rank, filter.since.unwrap_or(0), until)
            .map_err(failed)?;
        neg::Session::run(Run::new(Arc::clone(self), run), limits)
    }
}

/// Whether a filter asks more than a window and ids: then each candidate event is read and matched.
fn narrow(f: &Filter) -> bool {
    f.authors.is_some() || f.kinds.is_some() || !f.tags.is_empty()
}

/// The lines of `block` through `feed::read_line`, in their order, on `workers` threads; blank lines are no line.
fn parse(
    block: &[Vec<u8>],
    relays: usize,
    max_event_size: usize,
    workers: usize,
) -> Vec<Result<Copy, Skip>> {
    let part = block.len().div_ceil(workers.max(1)).max(1);
    std::thread::scope(|s| {
        let parts: Vec<_> = block
            .chunks(part)
            .map(|lines| {
                s.spawn(move || {
                    lines
                        .iter()
                        .filter(|l| !l.trim_ascii().is_empty())
                        .map(|l| feed::read_line(l, relays, max_event_size))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        parts
            .into_iter()
            .flat_map(|p| p.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
            .collect()
    })
}

/// The temporary file of the ids whose first byte is `b`.
fn bucket(b: u8) -> String {
    format!("ids-{b:02x}.tmp")
}

/// The files of a build while its events come in.
struct Writer {
    dir: PathBuf,
    jsonl: BufWriter<File>,
    events: BufWriter<File>,
    lists: BufWriter<File>,
    buckets: Vec<BufWriter<File>>,
    /// The pairs of each relay.
    counts: Vec<u64>,
    /// The bytes of `events.jsonl` so far, and the events.
    bytes: u64,
    n: u64,
    /// The last event read: a line of its id adds its relays to it.
    last: Option<Copy>,
    /// Per relay whether it is `paged`, and the least bytes so far (`Built::least_bytes`).
    paged: Vec<bool>,
    least_bytes: u64,
}

/// Writes out what the buffer holds; the temporary files of a build need no sync.
fn flush(file: BufWriter<File>) -> io::Result<File> {
    file.into_inner().map_err(io::IntoInnerError::into_error)
}

impl Writer {
    fn create(dir: &Path, paged: Vec<bool>) -> io::Result<Writer> {
        let relays = paged.len();
        let file = |name: &str| File::create(dir.join(name)).map(BufWriter::new);
        Ok(Writer {
            dir: dir.to_owned(),
            jsonl: file(JSONL)?,
            events: file(EVENTS)?,
            lists: file(LISTS)?,
            buckets: (0..=u8::MAX)
                .map(|b| file(&bucket(b)))
                .collect::<io::Result<_>>()?,
            counts: vec![0; relays],
            bytes: 0,
            n: 0,
            last: None,
            paged,
            least_bytes: 0,
        })
    }

    fn add(&mut self, copy: Copy) -> io::Result<()> {
        let key = (copy.event.created_at, copy.event.id);
        if let Some(last) = &mut self.last {
            let at = (last.event.created_at, last.event.id);
            if at == key {
                let relays: BTreeSet<u16> =
                    last.relays.iter().chain(&copy.relays).copied().collect();
                last.relays = relays.into_iter().collect();
                return Ok(());
            }
            if at > key {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "event {} at {} comes after event {} at {}: the lines are not sorted by created_at, then id",
                        crate::wire::hex(&key.1.0),
                        key.0,
                        crate::wire::hex(&at.1.0),
                        at.0
                    ),
                ));
            }
        }
        if let Some(last) = self.last.replace(copy) {
            self.write(&last)?;
        }
        Ok(())
    }

    fn write(&mut self, copy: &Copy) -> io::Result<()> {
        let n = u32::try_from(self.n).map_err(|_| io::Error::other("more than 2^32 events"))?;
        let e = &copy.event;
        let mut line = e.to_json();
        line.push(b'\n');
        self.jsonl.write_all(&line)?;
        self.events.write_all(&self.bytes.to_le_bytes())?;
        self.events.write_all(&e.created_at.to_le_bytes())?;
        self.events.write_all(&e.id.0)?;
        self.bytes += wide(line.len());
        let relays = u32::try_from(copy.relays.len()).map_err(io::Error::other)?;
        self.lists.write_all(&relays.to_le_bytes())?;
        let json = wide(line.len() - 1);
        let mut body = json;
        for r in &copy.relays {
            self.lists.write_all(&r.to_le_bytes())?;
            let r = usize::from(*r);
            self.counts[r] += 1;
            self.least_bytes += if self.paged[r] {
                body = 0;
                json
            } else {
                ID_BYTES
            };
        }
        self.least_bytes += body;
        let bucket = &mut self.buckets[usize::from(e.id.0[0])];
        bucket.write_all(&e.id.0)?;
        bucket.write_all(&n.to_le_bytes())?;
        self.n += 1;
        Ok(())
    }

    /// Writes the last event, then `pairs.bin` from the lists, `ids.bin` from the buckets and `relays.bin`, each
    /// synced; removes the temporary files. Returns the events, the pairs and the least bytes.
    fn finish(mut self) -> io::Result<(u64, u64, u64)> {
        if let Some(last) = self.last.take() {
            self.write(&last)?;
        }
        let Writer {
            dir,
            jsonl,
            events,
            lists,
            buckets,
            counts,
            bytes,
            n,
            least_bytes,
            ..
        } = self;
        flush(jsonl)?.sync_all()?;
        flush(events)?.sync_all()?;
        flush(lists)?;
        let mut starts = vec![0];
        let mut total = 0u64;
        for c in &counts {
            total += c;
            starts.push(total);
        }
        scatter(&dir, n, &starts)?;
        fs::remove_file(dir.join(LISTS))?;
        let mut ids = BufWriter::new(File::create(dir.join(IDS))?);
        for (b, file) in (0..=u8::MAX).zip(buckets) {
            flush(file)?;
            let path = dir.join(bucket(b));
            let bytes = fs::read(&path)?;
            let mut records: Vec<[u8; 36]> = bytes.as_chunks::<36>().0.to_vec();
            records.sort_unstable();
            if let Some(w) = records.windows(2).find(|w| w[0][..32] == w[1][..32]) {
                let what = format!("two events of id {}", crate::wire::hex(&w[0][..32]));
                return Err(broken(IDS, what));
            }
            for r in &records {
                ids.write_all(r)?;
            }
            fs::remove_file(&path)?;
        }
        flush(ids)?.sync_all()?;
        let mut head = Vec::with_capacity(8 * (starts.len() + 2));
        for word in [n, bytes].iter().chain(&starts) {
            head.extend_from_slice(&word.to_le_bytes());
        }
        let mut relays = File::create(dir.join(RELAYS))?;
        relays.write_all(&head)?;
        relays.sync_all()?;
        Ok((n, total, least_bytes))
    }
}

/// Writes `pairs.bin`: reads `events.bin` and the lists of relays in the order of the events, and puts each pair at
/// the place of its relay, `SCATTER` bytes per relay at a time. A relay gets its pairs in the order of the events.
fn scatter(dir: &Path, n: u64, starts: &[u64]) -> io::Result<()> {
    let pairs = File::create(dir.join(PAIRS))?;
    let mut events = BufReader::new(File::open(dir.join(EVENTS))?);
    let mut lists = BufReader::new(File::open(dir.join(LISTS))?);
    let relays = starts.len() - 1;
    let mut at: Vec<u64> = starts[..relays].iter().map(|s| offset(*s, PAIR)).collect();
    let mut held: Vec<Vec<u8>> = vec![Vec::new(); relays];
    let mut record = [0u8; 48];
    for e in 0..n {
        let number = u32::try_from(e).map_err(io::Error::other)?;
        events.read_exact(&mut record)?;
        let mut count = [0u8; 4];
        lists.read_exact(&mut count)?;
        for _ in 0..u32::from_le_bytes(count) {
            let mut r = [0u8; 2];
            lists.read_exact(&mut r)?;
            let r = usize::from(u16::from_le_bytes(r));
            let buf = &mut held[r];
            buf.extend_from_slice(&record[8..48]);
            buf.extend_from_slice(&number.to_le_bytes());
            if buf.len() >= SCATTER {
                pairs.write_all_at(buf, at[r])?;
                at[r] += wide(buf.len());
                buf.clear();
            }
        }
    }
    for (buf, at) in held.iter().zip(at) {
        pairs.write_all_at(buf, at)?;
    }
    pairs.sync_all()
}

/// A NEG set read from `pairs.bin` at each use: the pairs of one window of one relay, in the order of
/// `(created_at, id)`, the order of negentropy. 0 B per item in RAM.
pub(crate) struct Run {
    store: Arc<Store>,
    from: u64,
    len: usize,
    /// The first read that failed. `find_lower_bound` returns no `Result`, so a failed read there would give an
    /// answer over a smaller set: `neg::Session::answer` reads this and answers `NEG-ERR`.
    pub(crate) failed: Arc<Mutex<Option<String>>>,
}

impl Run {
    fn new(store: Arc<Store>, range: Range<u64>) -> Run {
        let len = usize::try_from(range.end - range.start).unwrap_or(usize::MAX);
        Run {
            store,
            from: range.start,
            len,
            failed: Arc::new(Mutex::new(None)),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// The items `begin .. end` of the set.
    fn items(&self, begin: usize, end: usize) -> Result<Vec<Item>, Error> {
        let range = self.from + wide(begin)..self.from + wide(end);
        match self.store.pairs_in(range) {
            Ok(pairs) => Ok(pairs
                .iter()
                .map(|p| Item::with_timestamp_and_id(p.created_at, Id::from_byte_array(p.id)))
                .collect()),
            Err(e) => {
                lock(&self.failed).get_or_insert(e.to_string());
                // The crate has no error of a read; `failed` holds it.
                Err(Error::BadRange)
            }
        }
    }
}

impl NegentropyStorageBase for Run {
    fn size(&self) -> Result<usize, Error> {
        Ok(self.len)
    }

    fn get_item(&self, i: usize) -> Result<Option<Item>, Error> {
        if i >= self.len {
            return Ok(None);
        }
        Ok(self.items(i, i + 1)?.first().copied())
    }

    fn iterate(
        &self,
        begin: usize,
        end: usize,
        cb: &mut dyn FnMut(Item, usize) -> Result<bool, Error>,
    ) -> Result<(), Error> {
        if begin > end || end > self.len {
            return Err(Error::BadRange);
        }
        let mut at = begin;
        while at < end {
            let next = end.min(at + usize::from(CHUNK));
            for (k, item) in self.items(at, next)?.into_iter().enumerate() {
                if !cb(item, at + k)? {
                    return Ok(());
                }
            }
            at = next;
        }
        Ok(())
    }

    fn find_lower_bound(&self, mut first: usize, last: usize, value: &Bound) -> usize {
        let mut count = last.saturating_sub(first);
        while count > 0 {
            let step = count / 2;
            let it = first + step;
            match self.items(it, it + 1) {
                Ok(items) if items.first().is_some_and(|i| *i < value.item) => {
                    first = it + 1;
                    count -= step + 1;
                }
                Ok(_) => count = step,
                // Kept in `failed`: the session answers NEG-ERR, whatever this returns.
                Err(_) => return first,
            }
        }
        first
    }
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::Kind;

    use super::*;
    use crate::fixtures::{keys, signed};

    fn dir(name: &str) -> PathBuf {
        let at = std::env::temp_dir().join(format!(
            "store-{name}-{}-{}",
            std::process::id(),
            crate::loadtest::now_ms()
        ));
        fs::create_dir_all(&at).unwrap();
        at
    }

    fn line(relays: &str, e: &Event) -> Vec<u8> {
        [relays.as_bytes(), b"\t", &e.to_json(), b"\n"].concat()
    }

    // Property: a build refuses lines out of the order of `(created_at, id)`, since a relay's pairs would then be out
    // of the order its binary searches need, also across the files of an export in parts; two lines of one id hold
    // one event on the union of their relays, also when a file ends between them with no newline; a store built from
    // no event opens with every relay empty. Source of truth: the order and the relays of the lines
    // written here by hand.
    #[test]
    fn build_refuses_unsorted_lines_and_merges_one_id() {
        let k = &keys()[0];
        let early = signed(k, 1_700_000_000, Kind(1), Vec::new(), "early".into());
        let late = signed(k, 1_700_000_001, Kind(1), Vec::new(), "late".into());
        let at = dir("unsorted");
        let lines = at.join("lines.tsv");
        fs::write(&lines, [line("0", &late), line("1", &early)].concat()).unwrap();
        let err =
            Store::build(&[&lines], &at.join("store"), 2, 1 << 20, 2, &|_| false).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("not sorted"), "{err}");

        fs::write(
            &lines,
            [line("0", &early), line("1", &early), line("1", &late)].concat(),
        )
        .unwrap();
        let (store, built) =
            Store::build(&[&lines], &at.join("store"), 2, 1 << 20, 2, &|r| r == 1).unwrap();
        assert_eq!((built.events, built.pairs), (2, 3));
        // Relay 1 is paged: `early` costs an id on relay 0 and its JSON on relay 1, which also gives its body;
        // `late` its JSON on relay 1.
        let json = |e: &Event| u64::try_from(e.to_json().len()).unwrap();
        assert_eq!(built.least_bytes, ID_BYTES + json(&early) + json(&late));
        let mut held = Vec::new();
        for rank in 0..2 {
            store
                .held(rank, 0, u64::MAX, |t, id| {
                    held.push((rank, t, id));
                    Ok(())
                })
                .unwrap();
        }
        assert_eq!(
            held,
            [
                (0, early.created_at, early.id),
                (1, early.created_at, early.id),
                (1, late.created_at, late.id)
            ]
        );
        assert!(fs::read_dir(at.join("store")).unwrap().all(|f| {
            let name = f.unwrap().file_name();
            !name.to_string_lossy().ends_with(".tmp")
        }));

        // In parts: the same lines over two files, the first with no last newline, build the same store; a part
        // whose line is before the last line of the part above is refused.
        let (head, tail) = (at.join("head.tsv"), at.join("tail.tsv"));
        let first = [line("0", &early), line("1", &early)].concat();
        fs::write(&head, first.strip_suffix(b"\n").unwrap()).unwrap();
        fs::write(&tail, line("1", &late)).unwrap();
        let (_, parted) = Store::build(&[&head, &tail], &at.join("parts"), 2, 1 << 20, 2, &|r| {
            r == 1
        })
        .unwrap();
        assert_eq!(
            (parted.events, parted.pairs, parted.least_bytes),
            (2, 3, built.least_bytes)
        );
        let err = Store::build(&[&tail, &head], &at.join("parts"), 2, 1 << 20, 2, &|_| {
            false
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("not sorted"), "{err}");

        fs::write(&lines, b"").unwrap();
        let (empty, built) =
            Store::build(&[&lines], &at.join("empty"), 3, 1 << 20, 2, &|_| false).unwrap();
        assert_eq!((built.events, built.pairs, empty.relays()), (0, 0, 3));
        assert!(empty.req(2, &[Filter::default()]).unwrap().is_empty());
        fs::remove_dir_all(&at).unwrap();
    }

    // Property: a read inside `find_lower_bound`, which returns no `Result`, that fails is kept, so the session can
    // answer NEG-ERR, and a read that does not fail keeps nothing. Source of truth: the length of the file, cut here
    // by one byte, and the binary search over a bound above every item, which reads the last item last.
    #[test]
    fn a_failed_read_in_find_lower_bound_is_kept() {
        let k = &keys()[0];
        let at = dir("lower-bound");
        let lines = at.join("lines.tsv");
        let events: Vec<Vec<u8>> = (0..10)
            .map(|i| {
                line(
                    "0",
                    &signed(k, 1_700_000_000 + i, Kind(1), Vec::new(), format!("{i}")),
                )
            })
            .collect();
        fs::write(&lines, events.concat()).unwrap();
        let (store, _) =
            Store::build(&[&lines], &at.join("store"), 1, 1 << 20, 1, &|_| false).unwrap();
        let store = Arc::new(store);
        let above = Bound::with_timestamp(u64::MAX);
        let whole = Run::new(Arc::clone(&store), 0..10);
        assert_eq!(whole.find_lower_bound(0, 10, &above), 10);
        assert!(lock(&whole.failed).is_none());

        let pairs = fs::OpenOptions::new()
            .write(true)
            .open(at.join("store").join(PAIRS))
            .unwrap();
        pairs.set_len(10 * u64::from(PAIR) - 1).unwrap();
        let cut = Run::new(Arc::clone(&store), 0..10);
        assert_eq!(cut.find_lower_bound(0, 10, &above), 9);
        let failed = lock(&cut.failed).clone().unwrap();
        assert!(failed.contains(PAIRS), "{failed}");
        fs::remove_dir_all(&at).unwrap();
    }
}
