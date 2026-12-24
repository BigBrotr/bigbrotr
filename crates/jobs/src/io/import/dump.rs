//! A file of signed NIP-01 events, one per line, plain or `.zst`, as the source of an import (docs/spec/cli.md#import).

use std::borrow::Cow;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read as _, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use bigbrotr_core::verify::Reject;
use bigbrotr_core::{KindPolicy, RelayId};
use bigbrotr_store::writer::Block;
use serde::Deserialize;
use serde::de::IgnoredAny;

use super::admit::{self, Admission, Read, placeholder_sighting};
use super::rejects::Rejects;
use super::report::{Levels, Tally};
use crate::io::Stop;
use crate::io::folder::sha256;

/// The most lines of a block, and the bytes at which a block ends: both far below the 1,000,000 rows of an epoch, so a
/// block of a dump is bound in memory as a file of a folder is.
const BLOCK_LINES: usize = 250_000;
const BLOCK_BYTES: usize = 64 << 20;
/// The first bytes of a Zstandard frame (RFC 8878).
const ZSTD: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
/// What a relay message holds beside its event (docs/spec/config.md#event-size): a line is at most `max_event_size` and
/// this.
const AROUND_EVENT: usize = 1024;

/// A file, read from its start.
pub(super) struct Dump {
    path: PathBuf,
    /// The bytes of the file.
    pub(super) bytes: u64,
    pub(super) packed: bool,
}

/// A line without its end. Over the limit it holds the first bytes alone; the others were dropped as they came.
struct Line {
    bytes: Vec<u8>,
    over: bool,
}

/// The lines of a dump from one byte of its text on.
pub(super) struct Lines {
    text: Box<dyn BufRead + Send>,
    limit: usize,
    /// The bytes of the text that the lines so far took, their ends included.
    pub(super) at: u64,
}

impl Dump {
    pub(super) fn open(path: &Path) -> io::Result<Dump> {
        let mut file = File::open(path)?;
        let mut head = Vec::new();
        file.by_ref().take(4).read_to_end(&mut head)?;
        Ok(Dump {
            path: path.to_owned(),
            bytes: file.metadata()?.len(),
            packed: head == ZSTD,
        })
    }

    /// SHA-256 of the file.
    pub(super) async fn sha256(&self) -> io::Result<String> {
        sha256(&self.path).await.map(|(sum, _)| sum)
    }

    /// The text of the file, unpacked, after its first `at` bytes.
    pub(super) async fn text(&self, at: u64) -> io::Result<Box<dyn BufRead + Send>> {
        let mut file = File::open(&self.path)?;
        Ok(if self.packed {
            let mut text = BufReader::with_capacity(1 << 20, zstd::Decoder::new(file)?);
            let mut left = at;
            while left > 0 {
                let n = text.fill_buf()?.len();
                if n == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                let n = n.min(usize::try_from(left).unwrap_or(usize::MAX));
                text.consume(n);
                left -= u64::try_from(n).unwrap_or(left);
                tokio::task::yield_now().await;
            }
            Box::new(text)
        } else {
            file.seek(SeekFrom::Start(at))?;
            Box::new(BufReader::with_capacity(1 << 20, file))
        })
    }

    /// The lines after the first `at` bytes of the text.
    pub(super) async fn lines(&self, at: u64, max_event_size: u32) -> io::Result<Lines> {
        let text = self.text(at).await?;
        let limit = usize::try_from(max_event_size).unwrap_or(usize::MAX);
        Ok(Lines {
            text,
            limit: limit.saturating_add(AROUND_EVENT),
            at,
        })
    }

    /// What the levels of `policy` do to the events of the file. A line that is no event is in no count.
    pub(super) async fn levels(
        &self,
        policy: &KindPolicy,
        max_event_size: u32,
    ) -> Result<Levels, Stop> {
        #[derive(Deserialize)]
        struct Head<'a> {
            kind: u16,
            #[serde(borrow)]
            content: Cow<'a, str>,
        }
        let mut levels = Levels::default();
        let mut lines = self.lines(0, max_event_size).await.map_err(Stop::Disk)?;
        let mut read = 0_u32;
        while let Some(line) = lines.next().map_err(Stop::Disk)? {
            if !line.over
                && let Ok(head) = serde_json::from_slice::<Head<'_>>(&line.bytes)
            {
                levels.add(policy, head.kind, head.content.len(), 1);
            }
            read = read.wrapping_add(1);
            if read.is_multiple_of(4096) {
                tokio::task::yield_now().await;
            }
        }
        Ok(levels)
    }

    /// Whether the file is a dump: its first line is a JSON object, or it has no line.
    pub(super) async fn is_dump(&self, max_event_size: u32) -> io::Result<bool> {
        let Some(line) = self.lines(0, max_event_size).await?.next()? else {
            return Ok(true);
        };
        let object = line.bytes.trim_ascii_start().starts_with(b"{");
        Ok(object && (line.over || serde_json::from_slice::<IgnoredAny>(&line.bytes).is_ok()))
    }
}

impl Lines {
    /// The next line; `None` at the end of the text.
    fn next(&mut self) -> io::Result<Option<Line>> {
        let mut line = Line {
            bytes: Vec::new(),
            over: false,
        };
        let mut any = false;
        loop {
            let buffer = self.text.fill_buf()?;
            if buffer.is_empty() {
                return Ok(any.then_some(line));
            }
            any = true;
            let end = buffer.iter().position(|b| *b == b'\n');
            let part = buffer
                .get(..end.unwrap_or(buffer.len()))
                .unwrap_or_default();
            let room = self.limit - line.bytes.len();
            line.over |= part.len() > room;
            line.bytes
                .extend_from_slice(part.get(..room.min(part.len())).unwrap_or_default());
            let taken = part.len() + usize::from(end.is_some());
            self.text.consume(taken);
            self.at += u64::try_from(taken).unwrap_or(u64::MAX);
            if end.is_some() {
                return Ok(Some(line));
            }
        }
    }

    /// The next lines through the admission, as many as a block takes. `None` at the end of the text.
    pub(super) async fn read(&mut self, admission: &Admission) -> Result<Option<Vec<Read>>, Stop> {
        let mut lines = Vec::new();
        let mut bytes = 0;
        while lines.len() < BLOCK_LINES
            && bytes < BLOCK_BYTES
            && let Some(line) = self.next().map_err(Stop::Disk)?
        {
            bytes += line.bytes.len();
            lines.push(line);
        }
        if lines.is_empty() {
            return Ok(None);
        }
        let admission = admission.clone();
        admit::each(lines, move |line: Line| {
            if line.over {
                return Err((Reject::TooLarge(bigbrotr_core::Kind(0)), None));
            }
            admission
                .signed(&line.bytes)
                .map_err(|why| (why, Some(line.bytes)))
        })
        .await
        .map(Some)
    }

    /// The next block: each admitted line with its sighting on `relay` at `first_seen_ms`. `before` lines were read
    /// before it. `None` at the end of the text.
    pub(super) async fn block(
        &mut self,
        admission: &Admission,
        relay: RelayId,
        first_seen_ms: i64,
        before: u64,
        rejects: &mut Rejects,
    ) -> Result<Option<(Block, Tally)>, Stop> {
        let Some(rows) = self.read(admission).await? else {
            return Ok(None);
        };
        let (mut block, mut tally) = (Block::default(), Tally::default());
        for (row, n) in rows.into_iter().zip(before + 1..) {
            match row {
                Ok(row) => {
                    let e = row.push(&mut block, &mut tally);
                    block.push_sighting(placeholder_sighting(
                        e.id.0,
                        e.created_at,
                        e.kind.0,
                        relay,
                        first_seen_ms,
                    ));
                }
                Err((why, raw)) => {
                    tally.out(&why);
                    if !matches!(why, Reject::Skipped { .. }) {
                        rejects.line(n, why.reason(), raw.as_deref())?;
                    }
                }
            }
        }
        Ok(Some((block, tally)))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::io::Cursor;

    use super::Lines;

    fn lines(text: &str, limit: usize) -> Vec<(String, bool, u64)> {
        let mut lines = Lines {
            text: Box::new(std::io::BufReader::with_capacity(
                3,
                Cursor::new(text.as_bytes().to_vec()),
            )),
            limit,
            at: 0,
        };
        let mut out = Vec::new();
        while let Some(line) = lines.next().unwrap() {
            out.push((String::from_utf8(line.bytes).unwrap(), line.over, lines.at));
        }
        out
    }

    // Property: a line of the limit is whole and one byte more is over; the line after it is read as it stands; the last
    // line needs no end; the position counts every byte. Source of truth: the text written here.
    #[test]
    fn a_line_at_its_limit() {
        let line = |text: &str, over, at| (text.to_owned(), over, at);
        assert_eq!(lines("", 4), []);
        assert_eq!(
            lines("abcd\nabcde\n\nabcdefghij\nab", 4),
            [
                line("abcd", false, 5),
                line("abcd", true, 11),
                line("", false, 12),
                line("abcd", true, 23),
                line("ab", false, 25),
            ]
        );
    }
}
