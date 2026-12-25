//! One piece of a backup: what the target holds of it (docs/spec/deploy.md#backup, "The files of a piece"), and the one
//! way that brings a partition back and proves it, for `backup verify` and for `restore`
//! (docs/spec/deploy.md#backup-verify, "One proof").

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::files;
use super::manifest::{Manifest, TableEntry};
use super::manifest_of;
use super::target::{Target, s3_tries, safe_segment};
use crate::client::Client;
use crate::ops::bulk::{self, Ids};
use crate::ops::thousands;
use crate::{Error, ch_error};

/// The codes of ClickHouse for a piece whose files are missing, cut or changed (each of the first group measured on
/// 26.8.73.10 with a file of a piece damaged by hand).
const DAMAGED: [u32; 24] = [
    26,  // CANNOT_PARSE_QUOTED_STRING: the list of columns
    27,  // CANNOT_PARSE_INPUT_ASSERTION_FAILED: a list of checksums
    32,  // ATTEMPT_TO_READ_AFTER_EOF: a short file in a bucket
    50,  // UNKNOWN_TYPE: the list of columns, the definition of the table
    62,  // SYNTAX_ERROR: the definition of the table
    69,  // ARGUMENT_OUT_OF_BOUND: the definition of the table
    107, // FILE_DOESNT_EXIST: in a folder
    115, // UNKNOWN_SETTING: the definition of the table
    228, // BAD_SIZE_OF_FILE_IN_DATA_PART: a short file in a folder
    376, // CANNOT_PARSE_UUID: the definition of the table, `.backup`
    599, // BACKUP_NOT_FOUND: the `.backup` of the piece or of its base
    601, // BACKUP_DAMAGED: what `.backup` says
    // Those that ClickHouse gives for other bytes of the same files.
    6,   // CANNOT_PARSE_TEXT
    33,  // CANNOT_READ_ALL_DATA
    40,  // CHECKSUM_DOESNT_MATCH
    72,  // CANNOT_PARSE_NUMBER
    117, // INCORRECT_DATA
    226, // NO_FILE_IN_DATA_PART
    246, // CORRUPTED_DATA
    271, // CANNOT_DECOMPRESS
    602, // NO_BASE_BACKUP
    603, // WRONG_BASE_BACKUP
    605, // BACKUP_ENTRY_NOT_FOUND
    606, // BACKUP_IS_EMPTY
];

/// ClickHouse says that the data of the piece is damaged (`DAMAGED`); any other error is of the way to it, or of
/// ClickHouse itself. A file that a bucket does not hold has the code of every error of S3, and the parsers of `.backup`
/// and of `serialization.json` have none of ClickHouse's.
fn damaged(err: &clickhouse::error::Error) -> bool {
    let clickhouse::error::Error::BadResponse(text) = err else {
        return false;
    };
    let code = text
        .strip_prefix("Code: ")
        .and_then(|t| t.split('.').next()?.parse::<u32>().ok());
    match code {
        Some(499) => {
            text.contains("The specified key does not exist") || text.contains("NO_SUCH_KEY")
        }
        Some(code) => DAMAGED.contains(&code),
        None => text.contains("SAXParseException") || text.contains("JSON Exception"),
    }
}

/// The files of one piece as the backup that wrote it left them: how many, their bytes, and one hash of their names and
/// sizes. The files that a piece takes from its base are in the base.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PieceFiles {
    /// How many files the piece has.
    pub files: u64,
    /// The bytes of them together.
    pub bytes: u64,
    /// BLAKE3, hex, of one line for each file in the order of the names: `<name> <bytes>`, the name from the folder of
    /// the piece.
    pub names: String,
}

/// The files of one piece in the manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PieceWritten {
    #[serde(flatten)]
    pub files: PieceFiles,
    /// BLAKE3, hex, of `.backup`, the list in which ClickHouse writes the checksum of each file of the piece.
    pub list: String,
}

/// What the target holds of each piece, from one listing of `pieces/`: names and sizes, no data.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pieces(BTreeMap<String, PieceFiles>);

impl Pieces {
    pub async fn read(target: &Target) -> Result<Pieces, Error> {
        Ok(Pieces::of(&target.files("pieces").await?))
    }

    /// The files of the piece at `piece` alone.
    pub(super) async fn one(target: &Target, piece: &str) -> Result<Option<PieceFiles>, Error> {
        Ok(Pieces::of(&target.files(piece).await?).0.remove(piece))
    }

    pub(super) fn of(files: &BTreeMap<String, u64>) -> Pieces {
        let mut lines: BTreeMap<String, (u64, u64, blake3::Hasher)> = BTreeMap::new();
        for (path, size) in files {
            // `pieces/<table>/<partition>/<id>/<name>`.
            let mut parts = path.splitn(5, '/');
            let folder: Vec<&str> = parts.by_ref().take(4).collect();
            let Some(name) = parts.next().filter(|name| of_clickhouse(name)) else {
                continue;
            };
            let (n, bytes, hash) = lines.entry(folder.join("/")).or_default();
            *n += 1;
            *bytes += size;
            hash.update(format!("{name} {size}\n").as_bytes());
        }
        Pieces(
            lines
                .into_iter()
                .map(|(piece, (files, bytes, hash))| {
                    let names = hash.finalize().to_hex().to_string();
                    let files = PieceFiles {
                        files,
                        bytes,
                        names,
                    };
                    (piece, files)
                })
                .collect(),
        )
    }

    /// The pieces as a manifest holds them, with no hash of a list.
    #[cfg(test)]
    pub(super) fn written(self) -> BTreeMap<String, PieceWritten> {
        let list = String::new;
        let pieces = self.0.into_iter();
        pieces
            .map(|(piece, files)| {
                (
                    piece,
                    PieceWritten {
                        files,
                        list: list(),
                    },
                )
            })
            .collect()
    }

    /// The bytes of the pieces together.
    pub fn bytes(&self) -> u64 {
        self.0.values().map(|p| p.bytes).sum()
    }

    /// The bytes of the pieces that `needed` names.
    pub(super) fn bytes_of(&self, needed: &BTreeSet<String>) -> u64 {
        let named = needed.iter().filter_map(|piece| self.0.get(piece));
        named.map(|p| p.bytes).sum()
    }

    /// What the target lacks of the pieces that `e` of `m` stands on, the oldest first; `None` when each has its files
    /// with their sizes. A changed byte is not seen here: only a read of the files finds it (`files::damage`).
    pub fn missing(&self, m: &Manifest, e: &TableEntry) -> Option<String> {
        e.chain
            .iter()
            .chain(std::iter::once(&e.piece))
            .find_map(|piece| {
                let there = self.0.get(piece);
                match (m.files.get(piece), there) {
                    (_, None) => Some(format!("{piece} is not at the target")),
                    (Some(written), Some(there)) => lacks(&written.files, there)
                        .map(|what| format!("{piece} at the target {what}")),
                    // `Manifest::checked` refuses a manifest that does not name the files of a piece.
                    (None, Some(_)) => {
                        Some(format!("the manifest does not name the files of {piece}"))
                    }
                }
            })
    }
}

/// How `there` differs from what was `written`.
fn lacks(written: &PieceFiles, there: &PieceFiles) -> Option<String> {
    if written == there {
        return None;
    }
    Some(if there.files < written.files {
        format!(
            "lacks {} of its {} files",
            thousands(written.files - there.files),
            thousands(written.files)
        )
    } else if there.bytes < written.bytes {
        format!("is {} bytes short", thousands(written.bytes - there.bytes))
    } else {
        "holds other files than were written: names or sizes differ".to_owned()
    })
}

/// A file of ClickHouse in the folder of a piece. It escapes `.` and `@` at the start of a name, so a file or a folder
/// that begins with one is of another program (`.DS_Store`, `@eaDir`): it says nothing of the backup.
fn of_clickhouse(name: &str) -> bool {
    name == ".backup" || !name.split('/').any(|part| part.starts_with(['.', '@']))
}

/// The way that brings partitions of the backup `m` back into the engine.
pub(crate) struct Bring<'a> {
    pub(crate) ch: &'a Client,
    pub(crate) ids: &'a Ids,
    /// The kind of the bulk ids: `verify` or `restore`.
    pub(crate) kind: &'static str,
    pub(crate) target: &'a Target,
    pub(crate) m: &'a Manifest,
    /// How often a `RESTORE` asks a target that does not answer.
    pub(crate) tries: u32,
    /// The end of the error of a target that does not answer, or no longer has the backup: what that leaves, and the way
    /// on.
    pub(crate) left: &'a str,
    pub(crate) fix: &'a str,
}

/// What `Bring::prove` found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Brought {
    /// The rows of the partition, counted before any merge; `None` when the `RESTORE` failed.
    pub(crate) rows: Option<u64>,
    /// The step that failed and what it found: `file`, `restore`, `count` or `checksum`. `None`: the partition is as it
    /// was written.
    pub(crate) bad: Option<String>,
}

impl Bring<'_> {
    /// Brings the partition of `e` back with its chain into the table `into` of `database`, and proves it. First every
    /// file that the `RESTORE` reads, at the target (`files::damage`): ClickHouse gets no byte of a damaged piece. Then
    /// the `RESTORE`, the count of its rows, and the checksum of every file of the parts (`CHECK TABLE`). The merges of the
    /// table are stopped first, so the count is the rows of the piece: a merge of repeat rows (`events`, `sightings`)
    /// would lower it; the caller starts them again, or drops the table. With `make` the table is made from the piece.
    /// Only an answer about the data of the piece is `bad`: a cancel, and a target that does not answer, are an error,
    /// since every other partition would fare the same.
    pub(crate) async fn prove(
        &self,
        e: &TableEntry,
        database: &str,
        into: &str,
        make: bool,
    ) -> Result<Brought, Error> {
        let bad = |rows, bad| Brought {
            rows,
            bad: Some(bad),
        };
        if ![&e.table, &e.partition, &self.m.database, database, into]
            .iter()
            .all(|name| safe_segment(name))
        {
            let name = format!("{:?} of {:?}", e.table, self.m.database);
            return Ok(bad(
                None,
                format!("restore: the table {name} has a name no restore can take"),
            ));
        }
        if let Some(what) = self.files(e).await? {
            return Ok(bad(None, what));
        }
        if let Err(err) = self.restore(e, database, into, make).await {
            let name = format!("{}/{}", e.table, e.partition);
            if bulk::cancelled(&err) {
                return Err(ch_error(format!("restore the partition {name}"))(err));
            }
            if !damaged(&err) {
                return Err(Error::BackupFailed {
                    detail: format!(
                        "the restore of {name} failed, and not for its data: {err}; {}",
                        self.left
                    ),
                    fix: self.fix.to_owned(),
                });
            }
            still_there(self.target, self.m, (self.left, self.fix)).await?;
            return Ok(bad(None, format!("restore: {err}")));
        }
        let at = || {
            ch_error(format!(
                "read the restored partition {}/{}",
                e.table, e.partition
            ))
        };
        let rows: u64 = self
            .ch
            .query(&format!(
                "SELECT count() FROM `{database}`.`{into}` WHERE _partition_id = ?"
            ))
            .bind(&e.partition)
            .fetch_one()
            .await
            .map_err(at())?;
        if rows != e.rows {
            let count = format!(
                "count: {} rows restored, the manifest names {}",
                thousands(rows),
                thousands(e.rows)
            );
            return Ok(bad(Some(rows), count));
        }
        Ok(Brought {
            rows: Some(rows),
            bad: self.checksums(e, database, into).await?,
        })
    }

    /// The first step of `prove`, which writes nothing: every file that a `RESTORE` of `e` reads, against its checksum.
    pub(crate) async fn files(&self, e: &TableEntry) -> Result<Option<String>, Error> {
        let target = self.target.patient(self.tries);
        let Some(what) = files::damage(&target, self.m, e).await? else {
            return Ok(None);
        };
        still_there(self.target, self.m, (self.left, self.fix)).await?;
        Ok(Some(format!("file: {what}")))
    }

    async fn restore(
        &self,
        e: &TableEntry,
        database: &str,
        into: &str,
        make: bool,
    ) -> Result<(), clickhouse::error::Error> {
        let of = format!(
            "`{}`.`{}` AS `{database}`.`{into}`",
            self.m.database, e.table
        );
        let from = self.target.clickhouse(&e.piece);
        let tries = s3_tries(self.tries);
        if make {
            let sql =
                format!("RESTORE TABLE {of} FROM {from} SETTINGS structure_only = 1, {tries}");
            self.ids
                .tag(self.ch.query(&sql), self.kind)
                .execute()
                .await?;
        }
        self.ch
            .query(&format!("SYSTEM STOP MERGES `{database}`.`{into}`"))
            .execute()
            .await?;
        // `allow_different_table_def`: the settings of a table differ, as maintain writes the engine refusal of
        // `disk_free_min` into it; the columns do not (`Manifest::same_schema_files`).
        let sql = format!(
            "RESTORE TABLE {of} FROM {from} SETTINGS allow_non_empty_tables = 1, allow_different_table_def = 1, {tries}"
        );
        self.ids.tag(self.ch.query(&sql), self.kind).execute().await
    }

    async fn checksums(
        &self,
        e: &TableEntry,
        database: &str,
        into: &str,
    ) -> Result<Option<String>, Error> {
        let table = format!("`{database}`.`{into}`");
        let bad = broken_part(self.ch, (self.ids, self.kind), &table, &e.partition).await;
        let bad = bad.map_err(ch_error(format!("CHECK TABLE of the restored {}", e.table)))?;
        Ok(bad.map(|what| format!("checksum: {what}")))
    }
}

/// `CHECK TABLE` of a partition of `table`, which can be one of the record: it reads the files and no more, and no changed
/// byte of one ended the server (measured on 26.8.73.10, three bytes in each file of a part). The first bad part and what
/// is wrong with it; `None` when every file of every part has its checksum.
pub(super) async fn broken_part(
    ch: &Client,
    (ids, kind): (&Ids, &str),
    table: &str,
    partition: &str,
) -> Result<Option<String>, clickhouse::error::Error> {
    let sql = format!(
        "CHECK TABLE {table} PARTITION ID '{partition}' SETTINGS check_query_single_value_result = 0"
    );
    let parts: Vec<(String, u8, String)> = ids
        .tag(bulk::limited(ch).query(&sql), kind)
        .fetch_all()
        .await?;
    let bad: Vec<&(String, u8, String)> = parts.iter().filter(|(_, ok, _)| *ok == 0).collect();
    Ok(bad.first().map(|(part, _, message)| {
        let fail = match bad.len() {
            1 => "part ".to_owned(),
            n => format!("{n} parts fail, first "),
        };
        format!("{fail}{part}: {message}")
    }))
}

/// The target still holds the backup `m`. A missing file is damage only then: at a disk that is no longer mounted, or
/// a bucket that was emptied, every file is missing.
pub(super) async fn still_there(
    target: &Target,
    m: &Manifest,
    (left, fix): (&str, &str),
) -> Result<(), Error> {
    if manifest_of(target, &m.id).await?.is_some() {
        return Ok(());
    }
    Err(Error::BackupFailed {
        detail: format!("backup {} is no longer at the target; {left}", m.id),
        fix: fix.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::super::manifest::tests::manifest;
    use super::{PieceFiles, Pieces, TableEntry, damaged};

    // Property (docs/spec/deploy.md#backup-verify, "A failed proof"): an error is of the data of the piece, or it is not.
    // Source of truth: what ClickHouse 26.8.73.10 answered to a `RESTORE` after a file of the piece was damaged by hand,
    // in a bucket and in a folder, and with the target away, its key refused, the file system closed to it, too little
    // memory, a cancel. The error of a connection to ClickHouse itself is no answer.
    #[test]
    fn damaged_by_the_answer() {
        use clickhouse::error::Error;
        let said = |text: &str| damaged(&Error::BadResponse(text.to_owned()));
        for text in [
            "Code: 499. DB::Exception: The specified key does not exist: while reading key: x/s.bin, from bucket: b. (S3_ERROR)",
            "Code: 32. DB::Exception: Attempt to read after EOF, left to copy 2008174 bytes. (ATTEMPT_TO_READ_AFTER_EOF)",
            "Code: 599. DB::Exception: Backup S3('http://h/b/x/p1', 'k', '[HIDDEN]') not found. (BACKUP_NOT_FOUND)",
            "Poco::Exception. Code: 1000, e.code() = 0, SAXParseException: Syntax error in line 1 column 0",
            "Code: 601. DB::Exception: Backup S3('http://h/b/x/p1'): Metadata has no <contents>. (BACKUP_DAMAGED)",
            "Code: 27. DB::Exception: Cannot parse input: expected 'checksums format version: ' before: 'garbage'.",
            "Code: 62. DB::Exception: Syntax error (CREATE TABLE or ATTACH TABLE query): failed at position 1. (SYNTAX_ERROR)",
            "Code: 107. DB::ErrnoException: Cannot open file /b/x/s.bin: , errno: 2, strerror: No such file or directory.",
            "Code: 228. DB::Exception: store/x/s.bin has unexpected size: 1000 instead of 4016348.",
            "Code: 26. DB::Exception: Cannot parse quoted string: expected opening quote '`', got 'u': Part contains files: x",
            "Code: 50. DB::Exception: Unknown data type family: Arrty. Maybe you meant: ['Array']: Part contains files: x",
            "Code: 69. DB::Exception: Value 530 for element 'full' exceeds range of Enum8: While creating table x.events.",
            "Code: 115. DB::Exception: Unknown setting 'storagp_policy': for storage ReplacingMergeTree: While creating table",
            "Code: 376. DB::Exception: Cannot parse UUID from String: invalid format. (CANNOT_PARSE_UUID)",
            "Poco::Exception. Code: 1000, e.code() = 0, JSON Exception: JSON parser error. (version 26.8.73.10)",
        ] {
            assert!(said(text), "{text}");
        }
        for text in [
            "Code: 499. DB::Exception: Failed to check existence of key p/.backup in bucket b: Poco::Exception. Code: 1000, \
             e.code() = 111, Connection refused. HTTP response code: 18446744073709551615, error type: NETWORK_CONNECTION.",
            "Code: 499. DB::Exception: Failed to check existence of key p/.backup in bucket b: No response body.. HTTP \
             response code: 403, error type: ACCESS_DENIED. Please check your AWS credentials and permissions. (S3_ERROR)",
            "Code: 499. DB::Exception: Failed to check existence of key p/.backup in bucket b: Code: 198. \
             DB::NetException: Not found address of host: h. (DNS_ERROR),. (S3_ERROR)",
            "Code: 76. DB::ErrnoException: Cannot open file /b/x/s.bin: , errno: 13, strerror: Permission denied.",
            "std::exception. Code: 1001, type: std::__1::filesystem::filesystem_error, e.what() = filesystem error",
            "Code: 241. DB::Exception: (total) memory limit exceeded: would use 3.10 GiB. (MEMORY_LIMIT_EXCEEDED)",
            "Code: 243. DB::Exception: Cannot reserve 85.00 GiB, not enough space. (NOT_ENOUGH_SPACE)",
            "Code: 394. DB::Exception: Query was cancelled. (QUERY_WAS_CANCELLED)",
            "",
        ] {
            assert!(!said(text), "{text}");
        }
        assert!(!damaged(&Error::TimedOut));
    }

    // Property (docs/spec/deploy.md#backup, "The files of a piece"): a piece whose files are all there with their sizes
    // lacks nothing, whatever another program left beside them; a file that is gone, one that is cut, one with another
    // name and a base that is gone are each named with their piece, the base first. Source of truth: the lists of files
    // written here.
    #[test]
    fn missing_files_are_named() {
        let (base, piece) = ("pieces/events/202604/a", "pieces/events/202604/b");
        let written: BTreeMap<String, u64> = [
            (format!("{base}/.backup"), 100),
            (
                format!("{base}/data/bigbrotr/events/202604_1_1_0/id.bin"),
                3_200,
            ),
            (format!("{piece}/.backup"), 120),
            (
                format!("{piece}/data/bigbrotr/events/202604_2_2_0/id.bin"),
                1_500,
            ),
        ]
        .into();
        let entry = TableEntry {
            table: "events".to_owned(),
            partition: "202604".to_owned(),
            rows: 1,
            bytes: 1,
            content: String::new(),
            compacted_ms: None,
            piece: piece.to_owned(),
            chain: vec![base.to_owned()],
        };
        let mut m = manifest("b", None, vec![entry.clone()]);
        m.files = Pieces::of(&written).written();
        let files = &m.files[base].files;
        assert_eq!((files.files, files.bytes), (2, 3_300));
        let says = |f: &dyn Fn(&mut BTreeMap<String, u64>)| {
            let mut there = written.clone();
            f(&mut there);
            Pieces::of(&there).missing(&m, &entry)
        };
        assert_eq!(says(&|_| {}), None);
        assert_eq!(
            says(&|f| {
                f.insert(format!("{piece}/data/bigbrotr/events/.DS_Store"), 6_148);
                f.insert(format!("{base}/@eaDir/id.bin/SYNO"), 40);
            }),
            None
        );
        let id = format!("{piece}/data/bigbrotr/events/202604_2_2_0/id.bin");
        assert_eq!(
            says(&|f| assert!(f.remove(&id).is_some())).unwrap(),
            format!("{piece} at the target lacks 1 of its 2 files")
        );
        assert_eq!(
            says(&|f| assert!(f.insert(id.clone(), 1_000).is_some())).unwrap(),
            format!("{piece} at the target is 500 bytes short")
        );
        let other = says(&|f| {
            f.remove(&id);
            f.insert(
                format!("{piece}/data/bigbrotr/events/202604_2_2_0/sig.bin"),
                1_500,
            );
        });
        assert!(other.unwrap().contains("names or sizes differ"));
        assert_eq!(
            says(&|f| f.retain(|path, _| !path.starts_with(base))).unwrap(),
            format!("{base} is not at the target")
        );
        let none = PieceFiles {
            files: 0,
            bytes: 0,
            names: String::new(),
        };
        assert_ne!(m.files[piece].files, none);
    }
}
