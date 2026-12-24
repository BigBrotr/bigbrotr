//! The files of a piece, read before ClickHouse reads them (docs/spec/deploy.md#backup-verify, "The files first"): one
//! changed byte in a file of a part can end a ClickHouse server that runs (`skp_idx.packed`, measured on 26.8.73.10),
//! so no `RESTORE` starts on a piece that has another byte than ClickHouse wrote. ClickHouse writes the checksum of each
//! file into the list `.backup` of the piece, and `BACKUP.json` holds the hash of that list.

use std::collections::BTreeMap;
use std::io::{self, Write};

use futures_util::{StreamExt, stream};
use instant_xml::FromXml;

use super::manifest::{Manifest, TableEntry};
use super::target::{Found, Target};
use crate::Error;
use crate::ops::thousands;

/// The bytes that ClickHouse hashes at once (`DBMS_DEFAULT_HASHING_BLOCK_SIZE`).
const BLOCK: usize = 2_048;
/// The constant `k3` of CityHash 1.0.2.
const K3: u64 = 0xc949_d7c7_509e_6557;

/// The checksum of a file in `.backup`: CityHash128 1.0.2 of each 2,048 bytes, with the hash of the bytes before them
/// as its seed. `cityhash_rs` takes the seed as the first 16 bytes of its input, as CityHash128 itself does.
struct Sum {
    seed: (u64, u64),
    block: Vec<u8>,
}

impl Sum {
    fn new() -> Sum {
        Sum {
            seed: (0, 0),
            block: vec![0; 16],
        }
    }

    fn close(&mut self) {
        self.block[..8].copy_from_slice(&(self.seed.0 ^ K3).to_le_bytes());
        self.block[8..16].copy_from_slice(&self.seed.1.to_le_bytes());
        let hash = cityhash_rs::cityhash_102_128(&self.block).to_be_bytes();
        let half = |at: usize| u64::from_be_bytes(hash[at..at + 8].try_into().unwrap_or_default());
        self.seed = (half(0), half(8));
        self.block.truncate(16);
    }

    fn hex(mut self) -> String {
        if self.block.len() > 16 {
            self.close();
        }
        format!("{:016x}{:016x}", self.seed.1, self.seed.0)
    }
}

impl Write for Sum {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        for part in bytes.chunks(BLOCK) {
            let (now, next) = part.split_at(part.len().min(16 + BLOCK - self.block.len()));
            self.block.extend_from_slice(now);
            if self.block.len() == 16 + BLOCK {
                self.close();
            }
            self.block.extend_from_slice(next);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// `.backup`: what ClickHouse says of each file of a piece.
#[derive(FromXml)]
#[xml(rename = "config")]
struct Doc {
    contents: Contents,
}

#[derive(FromXml)]
#[xml(rename = "contents")]
struct Contents {
    files: Vec<Entry>,
}

#[derive(FromXml)]
#[xml(rename = "file")]
struct Entry {
    /// `data/<database>/<table>/<part>/<file>`, or `metadata/<database>/<table>.sql`.
    name: String,
    size: u64,
    /// `None` for an empty file, which no piece holds.
    checksum: Option<String>,
    /// The file of the piece with the same bytes, which stands there once.
    data_file: Option<String>,
    /// Its bytes are in the base, all of them without a `base_size`, else the first ones.
    use_base: Option<bool>,
    base_size: Option<u64>,
    base_checksum: Option<String>,
}

/// The list `.backup` of one piece, as ClickHouse wrote it.
pub(super) struct List {
    piece: String,
    entries: Vec<Entry>,
    /// The place in `entries` of each size and checksum: a piece asks its base for a file by them, never by a name.
    known: BTreeMap<(u64, String), usize>,
}

impl List {
    /// Reads the list `text` of `piece`; `None` when it is no such list.
    fn parse(piece: &str, text: &[u8]) -> Option<List> {
        let doc: Doc = instant_xml::from_str(std::str::from_utf8(text).ok()?).ok()?;
        let entries = doc.contents.files;
        let known = entries
            .iter()
            .enumerate()
            .filter_map(|(at, e)| Some(((e.size, e.checksum.clone()?), at)))
            .collect();
        Some(List {
            piece: piece.to_owned(),
            entries,
            known,
        })
    }

    /// The list of the piece that `BACKUP` just wrote, and its hash for the manifest.
    pub(super) async fn new(target: &Target, piece: &str) -> Result<(List, String), Error> {
        let bytes = target.get(&path(piece)).await?;
        let list = bytes.and_then(|b| Some((List::parse(piece, &b)?, hash(&b))));
        list.ok_or_else(|| super::failed(format!("the piece {piece} has no .backup at the target")))
    }

    /// The list of a piece of the backup `m`, or what is wrong with it.
    async fn of(target: &Target, m: &Manifest, piece: &str) -> Result<Result<List, String>, Error> {
        let at = path(piece);
        let Some(bytes) = target.get(&at).await? else {
            return Ok(Err(format!("{at} is not at the target")));
        };
        let written = m.files.get(piece).is_some_and(|f| f.list == hash(&bytes));
        let list = written.then(|| List::parse(piece, &bytes)).flatten();
        Ok(list.ok_or_else(|| changed(&at)))
    }

    /// The names of the parts of its table. A mutation that waits is there too, in the place of a part.
    pub(super) fn parts(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().filter_map(|e| {
            let part = e.name.strip_prefix("data/")?.split('/').nth(2)?;
            (part != "mutations").then_some(part)
        })
    }
}

/// The path of the list of `piece`.
fn path(piece: &str) -> String {
    format!("{piece}/.backup")
}

fn hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn changed(path: &str) -> String {
    format!("{path} has other bytes than ClickHouse wrote")
}

/// The list of the piece at `piece` is as the backup `m` left it: ClickHouse reads it to write an increment on the piece.
pub(super) async fn list_is_whole(
    target: &Target,
    m: &Manifest,
    piece: &str,
) -> Result<bool, Error> {
    Ok(List::of(target, m, piece).await?.is_ok())
}

/// One file as a `RESTORE` reads it: its bytes stand in one file of the target, or in more, one after the other, when
/// it grew between two backups.
#[derive(Debug, PartialEq, Eq)]
struct Content {
    /// The files at the target with their bytes, in their order.
    files: Vec<(String, u64)>,
    checksum: String,
}

/// Where the bytes of `entry` of the last of `pieces` are; `None` when a base lacks what the piece takes from it.
fn at(pieces: &[List], entry: &Entry) -> Option<Vec<(String, u64)>> {
    let (last, under) = pieces.split_last()?;
    let base = match (entry.base_size, entry.use_base) {
        (Some(size), _) => size,
        (None, Some(true)) => entry.size,
        (None, _) => 0,
    };
    let mut files = Vec::new();
    if base > 0 {
        let sum = entry.base_checksum.as_ref().or(entry.checksum.as_ref())?;
        let below = under.last()?;
        let found = *below.known.get(&(base, sum.clone()))?;
        files = at(under, below.entries.get(found)?)?;
    }
    if base < entry.size {
        let name = entry.data_file.as_ref().unwrap_or(&entry.name);
        files.push((format!("{}/{name}", last.piece), entry.size - base));
    }
    Some(files)
}

/// Every file that a `RESTORE` of the last of `pieces` reads, each once; the others are its chain, the oldest first.
fn contents(pieces: &[List]) -> Result<Vec<Content>, String> {
    let mut all = BTreeMap::new();
    for entry in pieces.last().map_or(&[][..], |last| &last.entries) {
        let Some(checksum) = &entry.checksum else {
            continue;
        };
        let files = at(pieces, entry)
            .ok_or_else(|| format!("no piece of the chain has the bytes of {}", entry.name))?;
        all.insert(files, checksum.clone());
    }
    let all = all.into_iter();
    Ok(all
        .map(|(files, checksum)| Content { files, checksum })
        .collect())
}

/// The first file that a `RESTORE` of `e` reads and that is not as ClickHouse wrote it: its path, and what is wrong with
/// it. `None`: every byte is as it was written. One listing of each piece comes first, so a file that is gone or cut
/// costs no read. A target that does not answer is an error: it says nothing about a file.
pub(super) async fn damage(
    target: &Target,
    m: &Manifest,
    e: &TableEntry,
) -> Result<Option<String>, Error> {
    let mut pieces = Vec::new();
    let mut there = BTreeMap::new();
    for piece in e.chain.iter().chain([&e.piece]) {
        match List::of(target, m, piece).await? {
            Ok(list) => pieces.push(list),
            Err(bad) => return Ok(Some(bad)),
        }
        there.append(&mut target.files(piece).await?);
    }
    let contents = match contents(&pieces) {
        Ok(contents) => contents,
        Err(bad) => return Ok(Some(bad)),
    };
    for (path, size) in contents.iter().flat_map(|c| &c.files) {
        match there.get(path) {
            Some(bytes) if bytes == size => {}
            Some(bytes) => {
                let (bytes, size) = (thousands(*bytes), thousands(*size));
                let bad = format!("{path} has {bytes} bytes, and ClickHouse wrote {size}");
                return Ok(Some(bad));
            }
            None => return Ok(Some(format!("{path} is not at the target"))),
        }
    }
    let mut read = stream::iter(contents)
        .map(|content| wrong(target, content))
        .buffered(target.reads());
    while let Some(bad) = read.next().await {
        if let Some(bad) = bad? {
            return Ok(Some(bad));
        }
    }
    Ok(None)
}

/// Reads the files of `content`: what is wrong with them, if anything is.
async fn wrong(target: &Target, content: Content) -> Result<Option<String>, Error> {
    let mut sum = Sum::new();
    for (path, _) in &content.files {
        sum = match target.read_into(path, sum).await? {
            Found::Read(sum) => sum,
            Found::Gone => return Ok(Some(format!("{path} is not at the target"))),
            Found::Unreadable(why) => return Ok(Some(format!("{path} cannot be read: {why}"))),
        };
    }
    let paths: Vec<&str> = content
        .files
        .iter()
        .map(|(path, _)| path.as_str())
        .collect();
    Ok((sum.hex() != content.checksum).then(|| changed(&paths.join(" with "))))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the sum of a file is the checksum that ClickHouse writes for it, for a file shorter than one block, one of
    // exactly two blocks and one with a rest, however the bytes come. Source of truth: the `.backup` of BACKUPs by
    // ClickHouse 26.8.73.10: a `count.txt`, and the text of two tables with a long comment.
    #[test]
    fn a_sum_is_the_checksum_of_clickhouse() {
        let table = |name: &str, uuid: &str, comment: String| {
            format!(
                "CREATE TABLE v.{name} UUID '{uuid}' (`k` UInt64) ENGINE = MergeTree ORDER BY k \
                 SETTINGS index_granularity = 8192 COMMENT '{comment}'"
            )
        };
        let (a, b) = (
            "7fd40f25-29c3-407e-8d27-e9bf708cf815",
            "00640f12-10c0-4333-8028-56e31bc5451a",
        );
        for (text, bytes, checksum) in [
            ("3".to_owned(), 1, "db7b13ffcb46ab2bbdf9b8450495b777"),
            (
                table("b", b, "c".repeat(3_948)),
                4_096,
                "1d8f57fec9961e5ff847963ab7b71067",
            ),
            (
                table("a", a, "a".repeat(5_000)),
                5_148,
                "cb401b5de2e4fb426d4b9ad96394ed04",
            ),
        ] {
            assert_eq!(text.len(), bytes);
            for piece in [1, 7, 2_047, 2_048, 2_049, 10_000] {
                let mut sum = Sum::new();
                for part in text.as_bytes().chunks(piece) {
                    sum.write_all(part).unwrap();
                }
                assert_eq!(sum.hex(), checksum, "{bytes} bytes, {piece} at a time");
            }
        }
    }

    /// The list of `piece` with `files`, in the form of ClickHouse 26.8.73.10.
    fn list(piece: &str, files: &str) -> List {
        let text = format!(
            "<config><version>1</version><deduplicate_files>1</deduplicate_files>\
             <timestamp>2026-12-24 11:20:25</timestamp><uuid>291630ec-ef63-466a-be64-ace5fbc205be</uuid>\
             <contents>{files}</contents></config>"
        );
        List::parse(piece, text.as_bytes()).unwrap()
    }

    // Property (docs/spec/deploy.md#backup-verify, "The files first"): the files of a chain are those that ClickHouse
    // reads: a file of the piece, one that stands there once for two names, one that a base of the base holds under
    // another name, and one whose first bytes are in the base and whose others are here; each once, and none of the base
    // that the piece does not take. An empty file is in no piece. A base that lacks what the piece takes is named.
    // Source of truth: the forms of `.backup` that ClickHouse 26.8.73.10 wrote for such pieces, by hand.
    #[test]
    fn the_files_of_a_chain() {
        let old = list(
            "o",
            "<file><name>data/d/t/all_1_1_0/a.bin</name><size>9</size><checksum>aa</checksum></file>\
             <file><name>data/d/t/all_1_1_0/x.bin</name><size>8</size><checksum>ee</checksum></file>",
        );
        let base = list(
            "b",
            "<file><name>data/d/t/all_1_2_1/a.bin</name><size>9</size><checksum>aa</checksum><use_base>true</use_base></file>\
             <file><name>metadata/d/t.sql</name><size>300</size><checksum>bb</checksum></file>",
        );
        let files = "<file><name>data/d/t/all_1_3_2/z.bin</name><size>9</size><checksum>aa</checksum>\
             <use_base>true</use_base></file>\
             <file><name>data/d/t/all_3_3_0/k.mrk</name><size>50</size><checksum>cc</checksum></file>\
             <file><name>data/d/t/all_3_3_0/l.mrk</name><size>50</size><checksum>cc</checksum>\
             <data_file>data/d/t/all_3_3_0/k.mrk</data_file></file>\
             <file><name>data/d/t/all_3_3_0/e.idx</name><size>0</size></file>\
             <file><name>data/d/t/mutations/7.txt</name><size>4</size><checksum>ff</checksum></file>\
             <file><name>metadata/d/t.sql</name><size>329</size><checksum>dd</checksum><use_base>true</use_base>\
             <base_size>300</base_size><base_checksum>bb</base_checksum></file>";
        let chain = [old, base, list("p", files)];
        let parts: Vec<&str> = chain[2].parts().collect();
        assert_eq!(parts, ["all_1_3_2", "all_3_3_0", "all_3_3_0", "all_3_3_0"]);
        let of = |files: &[(&str, u64)], checksum: &str| Content {
            files: files.iter().map(|(p, n)| ((*p).to_owned(), *n)).collect(),
            checksum: checksum.to_owned(),
        };
        assert_eq!(
            contents(&chain).unwrap(),
            [
                of(
                    &[("b/metadata/d/t.sql", 300), ("p/metadata/d/t.sql", 29)],
                    "dd"
                ),
                of(&[("o/data/d/t/all_1_1_0/a.bin", 9)], "aa"),
                of(&[("p/data/d/t/all_3_3_0/k.mrk", 50)], "cc"),
                of(&[("p/data/d/t/mutations/7.txt", 4)], "ff"),
            ]
        );
        assert_eq!(
            contents(&chain[1..]),
            Err("no piece of the chain has the bytes of data/d/t/all_1_3_2/z.bin".to_owned())
        );
        assert!(List::parse("p", b"<config><contents><file><name>x</name></file>").is_none());
        assert!(List::parse("p", &[0xFF, 0xFE]).is_none());
    }
}
