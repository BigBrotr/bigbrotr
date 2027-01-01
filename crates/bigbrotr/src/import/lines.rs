//! The files of an import: their lines, read from a place on, and each line through the admission of collect.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::host::in_cli_service;
use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::policy::KindPolicy;
use bigbrotr_core::url::{self, HIDDEN_PATH, RelayUrl};
use bigbrotr_core::verify::{Admitted, Reject, admit};
use bigbrotr_core::{Access, Kind, Method, Received, RelayId};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

use super::{count, refused};
use crate::cli::{COPY_OR_GIVE, Failure, out_of_sight};

/// A block ends at so many lines or bytes: far below the 1,000,000 rows of an epoch (docs/spec/flow.md#epoch).
const BLOCK_LINES: usize = 250_000;
const BLOCK_BYTES: usize = 64 << 20;
/// What a line holds beside its event: the relays that it names.
const BESIDE_EVENT: usize = 1 << 20;
/// The most threads that check events; half of the cores at most, so collect keeps the others.
const THREADS: usize = 8;
/// The first bytes of a Zstandard frame (RFC 8878).
const ZSTD: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

/// One file to read.
#[derive(Clone, Debug)]
pub(super) struct Input {
    /// Its name below the folder; `-` for standard input.
    pub(super) name: String,
    /// `None`: standard input, which is read from where it stands.
    pub(super) path: Option<PathBuf>,
    pub(super) bytes: u64,
    pub(super) packed: bool,
    /// What tells the file from another one of its name: its length, and its first and last bytes.
    pub(super) key: String,
}

/// How far a file was read, in the checkpoint of the import.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Mark {
    pub(super) key: String,
    /// The bytes of its text, unpacked, and its lines.
    pub(super) at: u64,
    pub(super) lines: u64,
    pub(super) whole: bool,
}

/// A line that names the relays on which its maker saw the event (docs/spec/cli.md#import).
#[derive(Deserialize)]
struct Named {
    #[serde(default)]
    relays: Vec<Relay>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Relay {
    Url(String),
    Seen {
        url: String,
        first_seen_ms: i64,
        last_seen_ms: Option<i64>,
    },
    Other(IgnoredAny),
}

/// An event on a relay, as its line says it: first and last seen, in Unix milliseconds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Seen {
    pub(super) relay: Arc<RelayUrl>,
    pub(super) first_ms: i64,
    pub(super) last_ms: i64,
}

/// The relays of a part of a block by the text that names them: thousands of lines name the same few.
type Urls = HashMap<String, Option<Arc<RelayUrl>>>;

/// A line through the admission.
pub(super) struct Row {
    pub(super) line: u64,
    pub(super) of: Result<Right, (Reject, Vec<u8>)>,
}

/// A right event, and where its line says that it was.
pub(super) struct Right {
    pub(super) event: Box<Admitted>,
    pub(super) seen: Vec<Seen>,
    /// The relays that the line names and that are left out.
    pub(super) no_relay: u64,
}

/// The lines of one block, and the place behind them.
pub(super) struct Batch {
    pub(super) rows: Vec<Row>,
    pub(super) mark: Mark,
}

/// What a line must pass: the admission of collect.
#[derive(Clone)]
pub(super) struct Admission {
    pub(super) policy: Arc<KindPolicy>,
    pub(super) max_event_size: u32,
    /// `admit` takes an event with its permit; the memory of an import is bound by its blocks.
    pub(super) pool: Pool,
    pub(super) now_ms: i64,
}

/// Reads a file from `mark` on, block after block, into `batches`, until it ends or nobody takes a block any more. `raw`
/// counts the bytes of the file that were read, from `base` on.
pub(super) fn read(
    input: &Input,
    mut mark: Mark,
    admission: &Admission,
    (raw, base): (Arc<AtomicU64>, u64),
    batches: &mpsc::Sender<Batch>,
) -> io::Result<()> {
    let most = usize::try_from(admission.max_event_size).unwrap_or(usize::MAX);
    let mut lines = Lines {
        text: input.text(mark.at, raw, base)?,
        most: most.saturating_add(BESIDE_EVENT),
        at: mark.at,
    };
    while !mark.whole {
        let (mut taken, mut bytes) = (Vec::new(), 0);
        while taken.len() < BLOCK_LINES && bytes < BLOCK_BYTES {
            let Some(line) = lines.next()? else {
                mark.whole = true;
                break;
            };
            mark.lines += 1;
            bytes += line.bytes.len();
            if !line.bytes.trim_ascii().is_empty() {
                taken.push((mark.lines, line));
            }
        }
        mark.at = lines.at;
        let batch = Batch {
            rows: admission.each(taken),
            mark: mark.clone(),
        };
        if batches.blocking_send(batch).is_err() {
            break;
        }
    }
    Ok(())
}

impl Admission {
    /// Each line through the admission, in its order, on up to `THREADS` threads.
    fn each(&self, lines: Vec<(u64, Line)>) -> Vec<Row> {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let threads = (cores / 2).clamp(1, THREADS);
        let size = lines.len().div_ceil(threads).max(1);
        let mut lines = lines.into_iter();
        let mut parts: Vec<Vec<(u64, Line)>> = Vec::new();
        while lines.len() > 0 {
            parts.push(lines.by_ref().take(size).collect());
        }
        std::thread::scope(|scope| {
            let of_part = |part: Vec<(u64, Line)>| {
                let mut urls = Urls::new();
                let rows = part.into_iter().map(|(line, text)| Row {
                    line,
                    of: self.line(text, &mut urls),
                });
                rows.collect::<Vec<Row>>()
            };
            let threads: Vec<_> = parts
                .into_iter()
                .map(|part| scope.spawn(move || of_part(part)))
                .collect();
            let rows = threads.into_iter().filter_map(|thread| thread.join().ok());
            rows.flatten().collect()
        })
    }

    fn line(&self, line: Line, urls: &mut Urls) -> Result<Right, (Reject, Vec<u8>)> {
        let too_large = || Reject::TooLarge(Kind(0));
        let permit = self
            .pool
            .try_take(PoolKind::Live, 0)
            .filter(|_| !line.is_over);
        let Some(permit) = permit else {
            return Err((too_large(), Vec::new()));
        };
        let received = Received {
            relay: RelayId(0),
            method: Method::Import,
            access: Access::Anon,
            raw: line.bytes.into(),
            recv_ms: 0,
            permit,
        };
        match admit(&received, &self.policy, self.max_event_size, |_| None) {
            Ok(event) => {
                let (seen, no_relay) = seen(&received.raw, self.now_ms, urls);
                Ok(Right {
                    event: Box::new(event),
                    seen,
                    no_relay,
                })
            }
            Err(why) => Err((why, received.raw.to_vec())),
        }
    }
}

/// The relays that a line names, each once, and how many it names that are left out. One with no times was seen when the
/// import says it, `now_ms`. A hidden path (`/…`) is no address: another installation left it out of its export.
fn seen(line: &[u8], now_ms: i64, urls: &mut Urls) -> (Vec<Seen>, u64) {
    let Ok(named) = serde_json::from_slice::<Named>(line) else {
        return (Vec::new(), 1);
    };
    let all = named.relays.len();
    let mut seen: BTreeMap<Arc<RelayUrl>, (i64, i64)> = BTreeMap::new();
    let mut taken = 0;
    for relay in named.relays {
        let (text, first, last) = match relay {
            Relay::Url(url) => (url, now_ms, now_ms),
            Relay::Seen {
                url,
                first_seen_ms,
                last_seen_ms,
            } => (url, first_seen_ms, last_seen_ms.unwrap_or(first_seen_ms)),
            Relay::Other(_) => continue,
        };
        if first <= 0 || last < first || last > now_ms {
            continue;
        }
        let url = urls.entry(text).or_insert_with_key(|text| {
            let url = (!text.ends_with(HIDDEN_PATH)).then(|| url::canonical(text).ok());
            url.flatten().map(Arc::new)
        });
        let Some(url) = url else {
            continue;
        };
        taken += 1;
        let of = seen.entry(url.clone()).or_insert((first, last));
        *of = (of.0.min(first), of.1.max(last));
    }
    let seen = seen.into_iter().map(|(relay, (first_ms, last_ms))| Seen {
        relay,
        first_ms,
        last_ms,
    });
    (seen.collect(), count(all - taken))
}

/// A line without its end. One over the limit has its first bytes alone.
struct Line {
    bytes: Vec<u8>,
    is_over: bool,
}

struct Lines {
    text: Box<dyn BufRead>,
    /// The most bytes of a line.
    most: usize,
    /// The bytes of the text that the lines so far took, their ends included.
    at: u64,
}

impl Lines {
    /// The next line; `None` at the end of the text.
    fn next(&mut self) -> io::Result<Option<Line>> {
        let (mut line, mut is_over, mut any) = (Vec::new(), false, false);
        loop {
            let buffer = self.text.fill_buf()?;
            if buffer.is_empty() {
                return Ok(any.then_some(Line {
                    bytes: line,
                    is_over,
                }));
            }
            any = true;
            let end = buffer.iter().position(|b| *b == b'\n');
            let part = buffer
                .get(..end.unwrap_or(buffer.len()))
                .unwrap_or_default();
            let room = self.most - line.len();
            is_over |= part.len() > room;
            line.extend_from_slice(part.get(..room.min(part.len())).unwrap_or_default());
            let taken = part.len() + usize::from(end.is_some());
            self.text.consume(taken);
            self.at += count(taken);
            if end.is_some() {
                return Ok(Some(Line {
                    bytes: line,
                    is_over,
                }));
            }
        }
    }
}

/// A reader that says how far it is in its file.
struct Counted<R> {
    of: R,
    raw: Arc<AtomicU64>,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let n = self.of.read(buffer)?;
        self.raw.fetch_add(count(n), Ordering::Relaxed);
        Ok(n)
    }
}

impl Input {
    /// The text behind its first `at` bytes. A packed file is unpacked up to there. `raw` counts from `base`.
    fn text(&self, at: u64, raw: Arc<AtomicU64>, base: u64) -> io::Result<Box<dyn BufRead>> {
        /// Of the text that is read at once.
        const BUFFER: usize = 1 << 20;
        let of: Box<dyn Read> = match &self.path {
            None => Box::new(io::stdin()),
            Some(path) => {
                let mut file = File::open(path)?;
                if !self.packed {
                    file.seek(SeekFrom::Start(at))?;
                    raw.store(base + at, Ordering::Relaxed);
                }
                Box::new(file)
            }
        };
        let mut head = BufReader::with_capacity(BUFFER, Counted { of, raw });
        let packed = match self.path {
            Some(_) => self.packed,
            None => head.fill_buf()?.starts_with(&ZSTD),
        };
        if !packed {
            return Ok(Box::new(head));
        }
        let mut text = BufReader::with_capacity(BUFFER, zstd::Decoder::with_buffer(head)?);
        let skipped = io::copy(&mut text.by_ref().take(at), &mut io::sink())?;
        if skipped < at {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(Box::new(text))
    }

    /// The bytes that the rest of it takes in the record and beside it: an estimate. The record packs what a packed file
    /// does, a third of its lines; the indexes and the statistics take a third of that again.
    pub(super) fn needs(&self, mark: &Mark) -> u64 {
        let record = match self.packed {
            true => self.bytes,
            false => self.bytes.saturating_sub(mark.at) / 3,
        };
        record / 3 * 4
    }

    fn of_file(name: String, path: PathBuf) -> io::Result<Input> {
        /// Of each end of the file, for its key.
        const END: u64 = 1 << 16;
        let mut file = File::open(&path)?;
        let bytes = file.metadata()?.len();
        let mut ends = Vec::new();
        Read::by_ref(&mut file).take(END).read_to_end(&mut ends)?;
        let packed = ends.starts_with(&ZSTD);
        file.seek(SeekFrom::Start(bytes.saturating_sub(END)))?;
        file.take(END).read_to_end(&mut ends)?;
        let sum = hex::encode(Sha256::digest(&ends));
        Ok(Input {
            name,
            path: Some(path),
            bytes,
            packed,
            key: format!("{bytes}-{}", sum.get(..32).unwrap_or_default()),
        })
    }
}

/// The endings of a file of lines, with and without that of Zstandard.
const LINES: [&str; 2] = [".jsonl", ".ndjson"];

pub(super) fn stem(name: &str) -> Option<&str> {
    let name = name.strip_suffix(".zst").unwrap_or(name);
    LINES.iter().find_map(|end| name.strip_suffix(end))
}

/// The file `path`, or the files of lines in and below the folder `path`, in the order of their names; no hidden one.
pub(super) fn inputs(path: &Path) -> Result<Vec<Input>, Failure> {
    let shown = path.display();
    if path == Path::new("-") {
        return Ok(vec![Input {
            name: "-".to_owned(),
            path: None,
            bytes: 0,
            packed: false,
            key: String::new(),
        }]);
    }
    let of_path = || {
        if !fs::metadata(path)?.is_dir() {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            return Ok(vec![Input::of_file(name.into_owned(), path.to_owned())?]);
        }
        let mut files = Vec::new();
        let mut folders = vec![path.to_owned()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder)? {
                let entry = entry?;
                let file = entry.path();
                if entry.file_name().as_encoded_bytes().starts_with(b".") {
                    continue;
                }
                if entry.file_type()?.is_dir() {
                    folders.push(file);
                    continue;
                }
                let name = file.strip_prefix(path).unwrap_or(&file).to_string_lossy();
                if stem(&name).is_some() && file.is_file() {
                    files.push(Input::of_file(name.into_owned(), file.clone())?);
                }
            }
        }
        files.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(files)
    };
    let files: Vec<Input> = of_path().map_err(|e: io::Error| {
        let why = out_of_sight(in_cli_service(), path, COPY_OR_GIVE);
        refused(
            format!("cannot read {shown}"),
            why.unwrap_or_else(|| e.to_string()),
            vec!["bigbrotr import FILE".to_owned()],
        )
    })?;
    if files.is_empty() {
        let found = format!(
            "no file of it ends in {}, or in that and .zst",
            LINES.join(", ")
        );
        return Err(refused(
            format!("{shown} has no file of events"),
            found,
            Vec::new(),
        ));
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a text gives its lines, of each the first bytes up to the limit, and the place behind it, where a later
    // process goes on; its last line needs no end, and a line that is longer than the buffer is one line. Source of
    // truth: the lines written here.
    #[test]
    fn each_line_has_its_place() {
        let text = b"abc\nabcd\n\r\n\nab";
        let text = BufReader::with_capacity(2, &text[..]);
        let mut lines = Lines {
            text: Box::new(text),
            most: 3,
            at: 0,
        };
        let mut all = Vec::new();
        while let Some(line) = lines.next().unwrap() {
            all.push((line.bytes, line.is_over, lines.at));
        }
        let want = [
            ("abc", false, 4),
            ("abc", true, 9),
            ("\r", false, 11),
            ("", false, 12),
            ("ab", false, 14),
        ];
        let want = want.map(|(bytes, is_over, at)| (bytes.as_bytes().to_vec(), is_over, at));
        assert_eq!(all, want);
    }
}
