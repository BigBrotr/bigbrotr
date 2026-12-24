//! The tables of a folder as an import reads them (docs/spec/data.md#own-folder): the columns that each file must have,
//! the proof of a Parquet file by its footer, and the rows that the engine makes of a file. Another party wrote the
//! file, so a value that does not fit is no value, never another one.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::Error;
use crate::stats::run::{self, Job};

/// A table of a folder, with what one row of it becomes in the table `rows` of a session.
pub(super) struct Table {
    pub(super) name: &'static str,
    parquet: &'static [Column],
    /// The columns of `rows`.
    columns: &'static str,
    /// Their values from the columns of a Parquet file.
    of_parquet: &'static str,
    /// Their values from `line`, one line of a file of JSON lines; `None`: the table has no such form.
    of_lines: Option<&'static str>,
}

struct Column {
    name: &'static str,
    holds: Holds,
    /// The value of every row of a file that lacks the column; `None`: the file must have it.
    lacking: Option<&'static str>,
}

#[derive(Clone, Copy)]
enum Holds {
    Text,
    Whole,
    Time,
    /// The tags: lists of lists of texts.
    Tags,
}

const fn must(name: &'static str, holds: Holds) -> Column {
    Column {
        name,
        holds,
        lacking: None,
    }
}

const fn may(name: &'static str, holds: Holds, lacking: &'static str) -> Column {
    Column {
        name,
        holds,
        lacking: Some(lacking),
    }
}

const NO_TEXT: &str = "CAST(NULL AS Nullable(String))";

pub(super) const RELAYS: Table = Table {
    name: "relays",
    parquet: &[
        must("url", Holds::Text),
        may("network", Holds::Text, NO_TEXT),
        may("state", Holds::Text, NO_TEXT),
        may("alias_of", Holds::Text, NO_TEXT),
    ],
    columns: "url String, network String, state String, alias_of String",
    of_parquet: "toValidUTF8(ifNull(toString(url), '')), toValidUTF8(ifNull(toString(network), '')), \
                 if(ifNull(toString(state), '') IN ('active', 'dormant', 'alias', 'blocked'), assumeNotNull(toString(state)), ''), \
                 toValidUTF8(ifNull(toString(alias_of), ''))",
    of_lines: None,
};

pub(super) const CHECKS: Table = Table {
    name: "checks",
    parquet: &[
        must("type", Holds::Text),
        must("url", Holds::Text),
        must("status", Holds::Text),
        must("checked_at", Holds::Time),
    ],
    columns: "url String, open Bool, checked_ms Int64",
    of_parquet: "toValidUTF8(ifNull(toString(url), '')), \
                 ifNull(toString(type), '') = 'open' AND ifNull(toString(status), '') = 'ok', \
                 ifNull(toUnixTimestamp64Milli(toDateTime64(checked_at, 3, 'UTC')), -1)",
    of_lines: None,
};

/// `wrong`: the reason why the row is no event, before its signature is read.
pub(super) const EVENTS: Table = Table {
    name: "events",
    parquet: &[
        must("id", Holds::Text),
        must("pubkey", Holds::Text),
        must("kind", Holds::Whole),
        must("created_at", Holds::Whole),
        must("tags", Holds::Tags),
        must("content", Holds::Text),
        must("sig", Holds::Text),
        may("level", Holds::Text, "'full'"),
        may("content_bytes", Holds::Whole, "0"),
    ],
    columns: "wrong String, id String, pubkey String, created_at UInt64, kind UInt16, numbers String, \
              tags Array(Array(String)), content String, has_content Bool, sig String, level String, content_bytes UInt32",
    of_parquet: "multiIf(NOT (isValidUTF8(ifNull(toString(id), '')) AND isValidUTF8(ifNull(toString(pubkey), '')) \
                              AND isValidUTF8(ifNull(toString(content), '')) AND isValidUTF8(ifNull(toString(sig), '')) \
                              AND isValidUTF8(ifNull(toString(level), '')) \
                              AND arrayAll(t -> arrayAll(x -> isValidUTF8(ifNull(toString(x), '')), t), tags)), 'bad_json', \
                         id IS NULL OR pubkey IS NULL OR kind IS NULL OR created_at IS NULL OR level IS NULL, 'missing_field', \
                         accurateCastOrNull(kind, 'UInt16') IS NULL OR accurateCastOrNull(created_at, 'UInt64') IS NULL \
                           OR accurateCastOrNull(content_bytes, 'UInt32') IS NULL \
                           OR arrayExists(t -> arrayExists(x -> x IS NULL, t), tags), 'bad_field', \
                         '') AS bad, \
                 if(bad = 'bad_json', '', ifNull(toString(id), '')), if(bad = 'bad_json', '', ifNull(toString(pubkey), '')), \
                 ifNull(accurateCastOrNull(created_at, 'UInt64'), 0), ifNull(accurateCastOrNull(kind, 'UInt16'), 0), \
                 if(bad = 'bad_field', concat(toString(created_at), ' ', toString(kind)), ''), \
                 if(bad = 'bad_json', [], arrayMap(t -> arrayMap(x -> ifNull(toString(x), ''), t), tags)), \
                 if(bad = 'bad_json', '', ifNull(toString(content), '')), content IS NOT NULL, \
                 if(bad = 'bad_json', '', ifNull(toString(sig), '')), if(bad = 'bad_json', '', ifNull(toString(level), '')), \
                 ifNull(accurateCastOrNull(content_bytes, 'UInt32'), 0)",
    of_lines: None,
};

/// The place of an event in the record. A row that names none has `whole` 0.
pub(super) const PLACES: Table = Table {
    name: "events",
    parquet: &[
        must("id", Holds::Text),
        must("created_at", Holds::Whole),
        must("kind", Holds::Whole),
    ],
    columns: "whole Bool, key FixedString(32), created_at UInt64, kind UInt16",
    of_parquet: "match(ifNull(toString(id), ''), '^[0-9a-f]{64}$') \
                   AND accurateCastOrNull(created_at, 'UInt64') IS NOT NULL AND accurateCastOrNull(kind, 'UInt16') IS NOT NULL AS ok, \
                 toFixedString(unhex(if(ok, ifNull(toString(id), ''), repeat('0', 64))), 32), \
                 ifNull(accurateCastOrNull(created_at, 'UInt64'), 0), ifNull(accurateCastOrNull(kind, 'UInt16'), 0)",
    of_lines: Some(
        "match(JSONExtractString(line, 'id'), '^[0-9a-f]{64}$') AS ok, \
         toFixedString(unhex(if(ok, JSONExtractString(line, 'id'), repeat('0', 64))), 32), \
         JSONExtract(line, 'created_at', 'UInt64'), JSONExtract(line, 'kind', 'UInt16')",
    ),
};

/// The content of each event, for the levels of this installation.
pub(super) const CONTENTS: Table = Table {
    name: "events",
    parquet: &[
        must("kind", Holds::Whole),
        may("level", Holds::Text, "'full'"),
        must("content", Holds::Text),
    ],
    columns: "kind Int64, bytes UInt64",
    of_parquet: "ifNull(accurateCastOrNull(kind, 'UInt16'), -1), \
                 if(ifNull(toString(level), '') = 'full', length(ifNull(toString(content), '')), 0)",
    of_lines: None,
};

/// A line does not say the second and the kind of its event: the record does.
pub(super) const SIGHTINGS: Table = Table {
    name: "sightings",
    parquet: &[
        must("id", Holds::Text),
        must("created_at", Holds::Whole),
        must("kind", Holds::Whole),
        must("url", Holds::Text),
        must("method", Holds::Text),
        must("access", Holds::Text),
        must("first_seen", Holds::Time),
    ],
    columns: "whole Bool, key FixedString(32), created_at UInt64, kind UInt16, url String, method String, access String, \
              first_seen_ms Int64",
    of_parquet: "match(ifNull(toString(id), ''), '^[0-9a-f]{64}$') \
                   AND accurateCastOrNull(created_at, 'UInt64') IS NOT NULL AND accurateCastOrNull(kind, 'UInt16') IS NOT NULL AS ok, \
                 toFixedString(unhex(if(ok, ifNull(toString(id), ''), repeat('0', 64))), 32), \
                 ifNull(accurateCastOrNull(created_at, 'UInt64'), 0), ifNull(accurateCastOrNull(kind, 'UInt16'), 0), \
                 toValidUTF8(ifNull(toString(url), '')), toValidUTF8(ifNull(toString(method), '')), \
                 toValidUTF8(ifNull(toString(access), '')), \
                 ifNull(toUnixTimestamp64Milli(toDateTime64(first_seen, 3, 'UTC')), -1)",
    of_lines: Some(
        "match(JSONExtractString(line, 'id'), '^[0-9a-f]{64}$') AS ok, \
         toFixedString(unhex(if(ok, JSONExtractString(line, 'id'), repeat('0', 64))), 32), 0, 0, \
         toValidUTF8(JSONExtractString(line, 'url')), toValidUTF8(JSONExtractString(line, 'method')), \
         toValidUTF8(JSONExtractString(line, 'access')), \
         ifNull(JSONExtract(line, 'first_seen_ms', 'Nullable(Int64)'), -1)",
    ),
};

/// The relay URLs of a folder with no table of relays.
pub(super) const URLS: Table = Table {
    name: "sightings",
    parquet: &[must("url", Holds::Text)],
    columns: "url String",
    of_parquet: "toValidUTF8(ifNull(toString(url), ''))",
    of_lines: Some("toValidUTF8(JSONExtractString(line, 'url'))"),
};

impl Holds {
    /// Whether a column of the type `of` of the engine holds such values, with or without a null among them.
    fn takes(self, of: &str) -> bool {
        let bare = |of: &str| {
            let inner = |of: &str, name: &str| {
                let of = of
                    .strip_prefix(name)?
                    .strip_prefix('(')?
                    .strip_suffix(')')?;
                Some(of.to_owned())
            };
            inner(of, "Nullable").unwrap_or_else(|| of.to_owned())
        };
        let whole = |of: &str| {
            let bits = of.strip_prefix('U').unwrap_or(of).strip_prefix("Int");
            bits.is_some_and(|bits| ["8", "16", "32", "64"].contains(&bits))
        };
        let of = bare(of);
        match self {
            Holds::Text => of == "String" || of.starts_with("FixedString("),
            Holds::Whole => whole(&of),
            Holds::Time => of.starts_with("DateTime"),
            Holds::Tags => {
                let list = |of: &str| {
                    let of = of.strip_prefix("Array(")?.strip_suffix(')')?;
                    Some(bare(of))
                };
                list(&of).and_then(|of| list(&of)).as_deref() == Some("String")
            }
        }
    }

    fn words(self) -> &'static str {
        match self {
            Holds::Text => "text",
            Holds::Whole => "whole numbers",
            Holds::Time => "times",
            Holds::Tags => "lists of lists of text",
        }
    }
}

/// The columns of a Parquet file that an import of its table can read, each with its type in the engine.
pub(super) type Shape = Vec<(&'static str, String)>;

impl Table {
    /// The columns of `found`, those of a file, that the table takes; `Err` says which one is not there or holds other
    /// values.
    fn shape(&self, found: &[(String, String)]) -> Result<Shape, String> {
        let mut shape = Shape::new();
        for column in self.parquet {
            let of = found.iter().find(|(name, _)| name == column.name);
            match of {
                Some((_, of)) if column.holds.takes(of) => shape.push((column.name, of.clone())),
                Some(_) => {
                    return Err(format!(
                        "its column {} does not hold {}",
                        column.name,
                        column.holds.words()
                    ));
                }
                None if column.lacking.is_some() => {}
                None => return Err(format!("it has no column {}", column.name)),
            }
        }
        Ok(shape)
    }

    pub(super) fn create(&self) -> String {
        format!(
            "CREATE TEMPORARY TABLE rows (n UInt64, {}) ENGINE = Memory",
            self.columns
        )
    }

    /// The statement that fills `rows` from a Parquet file of the columns `shape`. `n` numbers the rows from 1, in the
    /// order of the file.
    pub(super) fn from_parquet(&self, shape: &Shape) -> String {
        let of = |name: &str| shape.iter().find(|(column, _)| *column == name);
        let input: Vec<String> = self
            .parquet
            .iter()
            .filter_map(|column| of(column.name))
            .map(|(name, of)| format!("`{name}` {of}"))
            .collect();
        let lacking: Vec<String> = self
            .parquet
            .iter()
            .filter(|column| of(column.name).is_none())
            .filter_map(|column| Some(format!("{} AS `{}`", column.lacking?, column.name)))
            .collect();
        let all = [vec!["*".to_owned()], lacking].concat().join(", ");
        // The text of a type holds no quote: `Holds::takes` knows every form of it.
        format!(
            "INSERT INTO rows SELECT rowNumberInAllBlocks() + 1, {} FROM (SELECT {all} FROM input('{}')) FORMAT Parquet",
            self.of_parquet,
            input.join(", ").replace('\'', "\\'")
        )
    }

    /// The statement that fills `rows` from a file of JSON lines.
    pub(super) fn from_lines(&self) -> Option<String> {
        self.of_lines.map(|values| {
            format!(
                "INSERT INTO rows SELECT rowNumberInAllBlocks() + 1, {values} FROM input('line String') \
                 FORMAT LineAsString"
            )
        })
    }
}

/// What the footer of a Parquet file says.
pub(super) struct Footer {
    pub(super) rows: u64,
    /// The bytes of its rows before compression.
    pub(super) unpacked: u64,
    /// The name of each column and its type in the engine.
    columns: Vec<(String, String)>,
}

/// The most bytes of a footer: one of a file of an export has about 2 KB, and one of 1,000 row groups about 3 MB.
const FOOTER_MAX: u64 = 4 << 20;
const MAGIC: &[u8] = b"PAR1";

impl Footer {
    /// Reads the footer of the file at `path`; `Err` says why the file is no Parquet file. The engine reads the footer
    /// alone, between the two marks that make a file of it: no row of the file is sent.
    pub(super) async fn read(job: Job<'_>, path: &Path) -> Result<Result<Footer, String>, Error> {
        const KIND: &str = "import.footer";
        let bytes = match footer(path) {
            Ok(Some(bytes)) => hex::encode(bytes),
            Ok(None) => return Ok(Err("it is no Parquet file".to_owned())),
            Err(e) => return Ok(Err(format!("cannot be read: {e}"))),
        };
        let ask = |sql: String| -> Result<_, Error> {
            let query = run::open(job.store, &sql, &[], KIND)?;
            Ok(query
                .with_setting("max_query_size", (FOOTER_MAX * 8).to_string())
                .with_setting("describe_compact_output", "1"))
        };
        let sizes = ask(format!(
            "SELECT toUInt64(num_rows), toUInt64(total_uncompressed_size) FROM format(ParquetMetadata, unhex('{bytes}'))"
        ))?;
        let columns = ask(format!("DESCRIBE TABLE format(Parquet, unhex('{bytes}'))"))?;
        let read = async {
            let sizes = sizes.fetch_all::<(u64, u64)>().await?;
            let columns = columns.fetch_all::<(String, String)>().await?;
            Ok(sizes.first().map(|(rows, unpacked)| Footer {
                rows: *rows,
                unpacked: *unpacked,
                columns,
            }))
        };
        match read.await {
            Ok(footer) => Ok(footer.ok_or_else(|| "it is no Parquet file".to_owned())),
            Err(e) => match code(&e) {
                // The engine read the bytes and answered that they are no footer. By their code the others are of the
                // statement or of the engine itself: a syntax, a limit of time, of statements, of memory, of a user.
                Some(code) if ![62, 159, 160, 202, 241, 394, 497].contains(&code) => {
                    Ok(Err("it is no Parquet file".to_owned()))
                }
                _ => Err(run::failed(KIND)(e)),
            },
        }
    }

    /// The columns that `table` reads.
    pub(super) fn shape(&self, table: &Table) -> Result<Shape, String> {
        table.shape(&self.columns)
    }
}

/// The code of an answer of the engine that a statement failed.
pub(super) fn code(e: &clickhouse::error::Error) -> Option<u32> {
    let clickhouse::error::Error::BadResponse(text) = e else {
        return None;
    };
    let digits = text.strip_prefix("Code: ")?;
    let end = digits.find(|c: char| !c.is_ascii_digit())?;
    digits.get(..end)?.parse().ok()
}

/// The footer of a Parquet file as a file with no row: the mark, the footer, its length and the mark.
fn footer(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    let mut end = [0; 8];
    if length < 12 {
        return Ok(None);
    }
    file.seek(SeekFrom::End(-8))?;
    file.read_exact(&mut end)?;
    let (size, mark) = end.split_at(4);
    let size = size.try_into().map_or(0, u32::from_le_bytes);
    let of = u64::from(size) + 8;
    if mark != MAGIC || of > FOOTER_MAX || of + 4 > length {
        return Ok(None);
    }
    file.seek(SeekFrom::End(-of.cast_signed()))?;
    let mut bytes = MAGIC.to_vec();
    file.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}
