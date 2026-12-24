//! An export folder as the source of an import (docs/spec/data.md#import): its files against its manifest before
//! anything is written, then the rows of each file through a table of one ClickHouse session. The events of a JSONL
//! folder are read as the lines of a dump.

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File};
use std::hash::{BuildHasher, RandomState};
use std::io::{ErrorKind, Read};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};

use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::url::HIDDEN_PATH;
use bigbrotr_core::verify::{self, Reject};
use bigbrotr_core::{Access, EventId, Kind, Method, PubKey, RelayId};
use bigbrotr_store::ops::prune::Poorer;
use bigbrotr_store::writer::{Block, ImportSighting};
use clickhouse::query::{Query, RowCursor};
use clickhouse::{RowOwned, RowRead};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::admit::{self, Admission};
use super::dump::Dump;
use super::registry::{Address, is_name, placeholder_of};
use super::rejects::Rejects;
use super::report::Tally;
use crate::io::folder::{
    FORMAT, FileEntry, MANIFEST, Manifest, SIGNATURE, Source as Made, seconds_of, sha256,
};
use crate::io::{Error, Stop, time};
use crate::stats::run::{self, Job};

/// The most bytes of a manifest: 150 bytes a file, so more files than a record of any size gives.
const MANIFEST_MAX: u64 = 64 << 20;
/// The most rows of one file, so of one block (docs/spec/flow.md#epoch). `export` ends a file far below it.
const FILE_ROWS_MAX: u64 = 1_000_000;
/// The longest path of a file in a folder.
const PATH_MAX: usize = 255;
/// The memory of the engine for the rows of one file: a file of an export needs a third of it. Also the most text of a
/// file of JSON lines.
const FILE_MEMORY: u64 = 1_000_000_000;
const PARQUET: &str = ".parquet";
const LINES: &str = ".jsonl.zst";
/// The tables whose rows an import reads.
const READ: [&str; 4] = ["relays", "checks", "events", "sightings"];

/// A folder that is as its manifest says.
pub(super) struct Source {
    root: PathBuf,
    pub(super) manifest: Manifest,
    /// SHA-256 of `MANIFEST.json`.
    pub(super) sha256: String,
    /// `MANIFEST.sig` is there and is the signature of `MANIFEST.json` by `source.npub`.
    pub(super) signed: bool,
}

impl Source {
    /// Reads the manifest. Nothing of it is printed but what a rule here took.
    pub(super) fn open(root: &Path) -> Result<Source, Error> {
        let path = root.join(MANIFEST);
        let refused = |why: &str| refused(root, &format!("its {MANIFEST} {why}"));
        let unreadable = |e: std::io::Error| refused(&format!("cannot be read: {e}"));
        let meta = fs::symlink_metadata(&path).map_err(unreadable)?;
        if !meta.is_file() {
            return Err(refused("is no file"));
        }
        if meta.len() > MANIFEST_MAX {
            return Err(refused("is larger than any export writes"));
        }
        let mut bytes = Vec::new();
        File::open(&path)
            .and_then(|f| f.take(MANIFEST_MAX).read_to_end(&mut bytes))
            .map_err(unreadable)?;
        let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|e| {
            refused(&format!(
                "is no {FORMAT} manifest (line {}, column {})",
                e.line(),
                e.column()
            ))
        })?;
        if manifest.format != FORMAT {
            return Err(refused(&format!("is no {FORMAT} manifest")));
        }
        if time::day(&manifest.cut.as_of).is_none() {
            return Err(refused("has a cut that is no day"));
        }
        let software = &manifest.software;
        if !is_word(&software.version) || !(software.commit.is_empty() || is_word(&software.commit))
        {
            return Err(refused("names no version of its software"));
        }
        let maker = manifest.source.as_ref();
        if !maker.is_none_or(is_source) {
            return Err(refused(
                "has a source that no export writes: a name of 1 to 64 characters on one line, an npub, a vantage and the \
                 networks",
            ));
        }
        let signed = signature(root, &bytes, maker.and_then(|of| of.named.npub.as_deref()))
            .map_err(|why| self::refused(root, &why))?;
        Ok(Source {
            root: root.to_owned(),
            manifest,
            sha256: hex::encode(Sha256::digest(&bytes)),
            signed,
        })
    }

    /// The installation that made the folder, as `imports` names it: its name, else its npub, else `unnamed`
    /// (docs/spec/data.md#import, "The source").
    pub(super) fn name(&self) -> &str {
        let named = self.manifest.source.as_ref().map(|source| &source.named);
        named
            .and_then(|of| of.name.as_deref().or(of.npub.as_deref()))
            .unwrap_or(UNNAMED)
    }

    /// The npub of the key that signed the folder.
    pub(super) fn signed_by(&self) -> Option<String> {
        let source = self.manifest.source.as_ref().filter(|_| self.signed);
        source.and_then(|source| source.named.npub.clone())
    }

    /// The URL of the placeholder relay of that installation: of its name when a URL can hold it, else of its npub.
    pub(super) fn placeholder(&self) -> String {
        let named = self.manifest.source.as_ref().map(|source| &source.named);
        let name = named.and_then(|of| {
            let name = of.name.as_deref().filter(|name| is_name(name));
            name.or(of.npub.as_deref())
        });
        placeholder_of(name.unwrap_or(UNNAMED))
    }

    /// Proves the folder before anything is written: each file of the manifest is in it once, is no link, has the bytes
    /// and the SHA-256 of its entry, and the rows of a table are those of its files.
    pub(super) async fn check(&self) -> Result<(), Error> {
        let refused = |why: String| refused(&self.root, &why);
        if !["private", "public"].contains(&self.manifest.access_mode.as_str()) {
            return Err(refused(format!(
                "its {MANIFEST} has an access_mode that is neither private nor public"
            )));
        }
        let root = fs::canonicalize(&self.root).map_err(|e| refused(e.to_string()))?;
        let mut paths = BTreeSet::new();
        for (n, entry) in self.manifest.files.iter().enumerate() {
            if !is_path(&entry.path) {
                return Err(refused(format!(
                    "the path of file {n} of its {MANIFEST} is none that export writes"
                )));
            }
            if !paths.insert(entry.path.as_str()) {
                return Err(refused(format!(
                    "its {MANIFEST} names {} twice",
                    entry.path
                )));
            }
        }
        for name in READ {
            let files: Vec<&FileEntry> = self.files(name).collect();
            let stated = match self.manifest.tables.get(name) {
                Some(table) => table.rows,
                // The signed events alone are a folder too: each gets the sighting of an event with none.
                None if name == "sightings" && self.has_lines("events") => 0,
                None => return Err(refused(format!("its {MANIFEST} has no table {name}"))),
            };
            let lines = self.has_lines(name);
            let end = if lines { LINES } else { PARQUET };
            if lines && !["events", "sightings"].contains(&name)
                || files.iter().any(|f| !f.path.ends_with(end))
            {
                return Err(refused(format!(
                    "a file of its {name} has another form than export gives it"
                )));
            }
            if files
                .iter()
                .any(|f| f.rows.is_none_or(|rows| rows > FILE_ROWS_MAX))
            {
                return Err(refused(format!(
                    "a file of {name} has no row count, or more than {FILE_ROWS_MAX} rows"
                )));
            }
            let rows = files
                .iter()
                .try_fold(0_u64, |sum, f| sum.checked_add(f.rows.unwrap_or(0)));
            if rows != Some(stated) {
                return Err(refused(format!(
                    "the files of {name} do not add up to the rows of the table in its {MANIFEST}"
                )));
            }
        }
        for entry in &self.manifest.files {
            let path = root.join(&entry.path);
            let why = |why: &str| refused(format!("{} {why}", entry.path));
            let real = fs::canonicalize(&path).map_err(|e| why(&format!("cannot be read: {e}")))?;
            // A link on the way gives another path, also one that stays in the folder.
            if real != path || !path.is_file() {
                return Err(why("is no file of the folder: a link, or a folder"));
            }
            let (sum, bytes) = sha256(&path)
                .await
                .map_err(|e| why(&format!("cannot be read: {e}")))?;
            if bytes != entry.bytes || sum != entry.sha256 {
                return Err(why(&format!(
                    "is not the file that the {MANIFEST} names: its bytes or its SHA-256 differ"
                )));
            }
        }
        Ok(())
    }

    /// Whether the files of the table `name` are JSON lines.
    fn has_lines(&self, name: &str) -> bool {
        self.files(name).any(|f| f.path.ends_with(LINES))
    }

    /// The files of the table `name`, in the order of the manifest.
    pub(super) fn files<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a FileEntry> {
        self.manifest.files.iter().filter(move |f| {
            f.path
                .strip_prefix(name)
                .is_some_and(|rest| rest.starts_with('/'))
        })
    }

    /// The version and the commit that wrote the folder: `0.4.0 (3f9c2ab)`.
    pub(super) fn written_by(&self) -> String {
        let software = &self.manifest.software;
        if software.commit.is_empty() {
            return software.version.clone();
        }
        format!("{} ({})", software.version, software.commit)
    }

    pub(super) fn rows(&self, name: &str) -> u64 {
        self.manifest.tables.get(name).map_or(0, |t| t.rows)
    }

    /// The addresses of the folder, one per registry URL.
    pub(super) async fn addresses(&self, job: Job<'_>) -> Result<Vec<Address>, Stop> {
        let mut addresses = Vec::new();
        for file in self.files("relays") {
            let columns = "url String, network Nullable(String), state Nullable(String), alias_of Nullable(String)";
            let rows: Vec<Address> = self
                .load(job, file, columns, "import.relays")
                .await?
                .rows(
                    "SELECT toValidUTF8(r.url) AS url, toValidUTF8(ifNull(r.network, '')) AS network, \
                            if(r.state IN ('active', 'dormant', 'alias', 'blocked'), assumeNotNull(r.state), '') AS state, \
                            toValidUTF8(ifNull(r.alias_of, '')) AS alias_of FROM rows AS r",
                )
                .await?;
            addresses.extend(rows);
        }
        Ok(addresses)
    }

    /// The URLs with a successful `open` in the last 30 days of the folder (docs/spec/data.md#import, "Addresses").
    pub(super) async fn open_urls(&self, job: Job<'_>) -> Result<Vec<String>, Stop> {
        let day = time::day(&self.manifest.cut.as_of).unwrap_or(0);
        let mut urls = Vec::new();
        for file in self.files("checks") {
            let columns =
                "type String, url Nullable(String), status String, checked_at DateTime64(3, 'UTC')";
            let sql = format!(
                "SELECT DISTINCT toValidUTF8(assumeNotNull(url)) AS url FROM rows \
                 WHERE type = 'open' AND status = 'ok' AND url IS NOT NULL \
                   AND checked_at >= toDateTime64({}, 3, 'UTC')",
                (day + 1).saturating_sub(30) * time::DAY_S
            );
            let rows: Vec<String> = self
                .load(job, file, columns, "import.checks")
                .await?
                .rows(&sql)
                .await?;
            urls.extend(rows);
        }
        Ok(urls)
    }

    /// Loads the rows of `file` into the table `rows` of a new session of the engine. The columns of a file of JSON lines
    /// come each from `line`, one line of it, so a line that is no JSON is a row with empty values.
    pub(super) async fn load<'s>(
        &self,
        job: Job<'s>,
        file: &FileEntry,
        columns: &str,
        kind: &'static str,
    ) -> Result<Loaded<'s>, Stop> {
        let loaded = Loaded {
            job,
            path: file.path.clone(),
            session: format!("{kind}.{:016x}", RandomState::new().hash_one(&file.path)),
            kind,
        };
        let create = format!("CREATE TEMPORARY TABLE rows ({columns}) ENGINE = Memory");
        loaded
            .query(&create)?
            .execute()
            .await
            .map_err(|e| loaded.failed(e))?;
        let path = self.root.join(&file.path);
        let (sql, mut text): (_, Box<dyn Read + Send>) = if file.path.ends_with(LINES) {
            let dump = Dump::open(&path).map_err(Stop::Disk)?;
            let text = dump.text(0).await.map_err(Stop::Disk)?;
            (
                "INSERT INTO rows (line) FORMAT LineAsString",
                Box::new(text),
            )
        } else {
            let file = File::open(&path).map_err(Stop::Disk)?;
            ("INSERT INTO rows FORMAT Parquet", Box::new(file))
        };
        let mut insert = job
            .store
            .job_insert(sql, kind)
            .map_err(crate::Error::from)?
            .with_setting("session_id", &loaded.session)
            .with_setting("async_insert", "0")
            .with_setting("max_insert_threads", "1")
            .with_setting("max_memory_usage", FILE_MEMORY.to_string())
            // With one thread that reads the table, the rows come in the order of the file: `rejects/` numbers them.
            .with_setting("input_format_parquet_preserve_order", "1")
            // A column that is not there is an error, never a default value.
            .with_setting("input_format_parquet_allow_missing_columns", "0");
        loop {
            let mut part = vec![0; 1 << 20];
            let n = text.read(&mut part).map_err(Stop::Disk)?;
            if n == 0 {
                break;
            }
            part.truncate(n);
            insert
                .send(part.into())
                .await
                .map_err(|e| loaded.failed(e))?;
        }
        insert.end().await.map_err(|e| loaded.failed(e))?;
        Ok(loaded)
    }
}

/// The rows of a file in the table `rows` of a session of the engine, which goes with the session.
pub(super) struct Loaded<'s> {
    job: Job<'s>,
    path: String,
    session: String,
    kind: &'static str,
}

impl Loaded<'_> {
    fn query(&self, sql: &str) -> Result<Query, Stop> {
        Ok(self
            .job
            .store
            .job_query(sql, self.kind)
            .map_err(crate::Error::from)?
            .with_setting("session_id", &self.session)
            .with_setting("session_timeout", "120")
            .with_setting("max_memory_usage", FILE_MEMORY.to_string()))
    }

    /// The rows of the last statement of the session, as they come.
    fn cursor<T: RowOwned + RowRead>(&self, sql: &str) -> Result<RowCursor<T>, Stop> {
        self.query(sql)?
            .with_setting("close_session", "1")
            .fetch::<T>()
            .map_err(|e| self.failed(e))
    }

    /// Every row of the last statement of the session.
    async fn rows<T: RowOwned + RowRead>(self, sql: &str) -> Result<Vec<T>, Stop> {
        self.query(sql)?
            .with_setting("close_session", "1")
            .fetch_all()
            .await
            .map_err(|e| self.failed(e))
    }

    /// An answer of the engine by its code alone: its text can repeat the values of a row.
    fn failed(&self, e: clickhouse::error::Error) -> Stop {
        let clickhouse::error::Error::BadResponse(text) = &e else {
            return Stop::Job(run::failed(self.kind)(e));
        };
        let code: String = text
            .strip_prefix("Code: ")
            .unwrap_or_default()
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        Stop::Text(format!(
            "ClickHouse did not read {} (code {code})",
            self.path
        ))
    }
}

/// An event as a file of a folder has it. A row with bytes that are no UTF-8 has empty texts.
#[derive(clickhouse::Row, Deserialize)]
struct EventRow {
    utf8: bool,
    id: String,
    pubkey: String,
    created_at: u64,
    kind: u16,
    tags: Vec<Vec<String>>,
    /// Empty where the level has none, which `level` tells.
    content: String,
    has_content: bool,
    sig: String,
    level: String,
    content_bytes: u32,
}

const EVENT_COLUMNS: &str = "id String, pubkey String, kind UInt16, created_at UInt64, tags Array(Array(String)), \
     content Nullable(String), sig Nullable(String), level String, content_bytes UInt32";
const EVENT_SQL: &str = "WITH isValidUTF8(r.id) AND isValidUTF8(r.pubkey) AND isValidUTF8(ifNull(r.content, '')) \
       AND isValidUTF8(ifNull(r.sig, '')) AND isValidUTF8(r.level) \
       AND arrayAll(t -> arrayAll(x -> isValidUTF8(x), t), r.tags) AS ok \
     SELECT ok AS utf8, if(ok, r.id, '') AS id, if(ok, r.pubkey, '') AS pubkey, r.created_at AS created_at, \
       r.kind AS kind, if(ok, r.tags, []) AS tags, if(ok, ifNull(r.content, ''), '') AS content, \
       r.content IS NOT NULL AS has_content, if(ok, ifNull(r.sig, ''), '') AS sig, if(ok, r.level, '') AS level, \
       r.content_bytes AS content_bytes FROM rows AS r SETTINGS max_threads = 1";

/// The signed event as one JSON line, so a row of a file passes the admission of a line of a dump.
#[derive(Serialize)]
struct Signed<'a> {
    id: &'a str,
    pubkey: &'a str,
    created_at: u64,
    kind: u16,
    tags: &'a [Vec<String>],
    content: &'a str,
    sig: &'a str,
}

impl EventRow {
    fn json(&self) -> Vec<u8> {
        let signed = Signed {
            id: &self.id,
            pubkey: &self.pubkey,
            created_at: self.created_at,
            kind: self.kind,
            tags: &self.tags,
            content: &self.content,
            sig: &self.sig,
        };
        // Texts and numbers always serialize.
        serde_json::to_vec(&signed).unwrap_or_default()
    }

    /// The row through the admission; a rejected one with its line for the file of rejects.
    fn admit(&self, admission: &Admission) -> admit::Read {
        if !self.utf8 {
            return Err((Reject::BadJson, None));
        }
        let json = self.json();
        let row = match self.level.as_str() {
            "full" if self.has_content => admission.signed(&json),
            "full" => Err(Reject::MissingField),
            "lean" => admission.stated(&json, Poorer::Lean, self.content_bytes),
            "meta" => admission.stated(&json, Poorer::Meta, self.content_bytes),
            _ => Err(Reject::BadField),
        };
        row.map_err(|why| (why, Some(json)))
    }
}

/// An event of the record with no sighting of the run or of collect.
#[derive(clickhouse::Row, Deserialize)]
pub(super) struct Unseen {
    pub(super) key: [u8; 32],
    pub(super) created_at: u64,
    pub(super) kind: u16,
}

/// The rows of a file of sightings by what its block cannot say.
#[derive(Default)]
pub(super) struct Rows {
    /// Those of no event that the record holds, as of a rejected one or of a skip kind, those of an address that the
    /// registry does not hold, and those of a time that no row of the folder can have.
    pub(super) left_out: u64,
    /// Those of a URL whose secret path a public folder replaced.
    pub(super) replaced: u64,
    /// Those given to the block on the relay `placeholder`.
    pub(super) on_placeholder: u64,
}

/// The rows that the threads take at a time: the texts of a file are never all in memory twice.
const CHUNK: usize = 20_000;

impl Source {
    /// The bodies of a file of events.
    pub(super) async fn events(
        &self,
        job: Job<'_>,
        file: &FileEntry,
        admission: &Admission,
        rejects: &mut Rejects,
    ) -> Result<(Block, Tally), Stop> {
        let (mut block, mut tally) = (Block::default(), Tally::default());
        let mut read = 0_u64;
        let mut take = |rows: Vec<admit::Read>| -> Result<u64, Stop> {
            // Before a row of them goes to the rejects: a small packed file can hold a billion lines.
            if read + super::count(rows.len()) > file.rows.unwrap_or_default() {
                return Err(Stop::Text(format!(
                    "{} has more rows than the {MANIFEST} names",
                    file.path
                )));
            }
            for row in rows {
                read += 1;
                match row {
                    Ok(row) => _ = row.push(&mut block, &mut tally),
                    Err((why, raw)) => {
                        tally.out(&why);
                        if !matches!(why, Reject::Skipped { .. }) {
                            rejects.row(&file.path, read, &why, raw.as_deref())?;
                        }
                    }
                }
            }
            Ok(read)
        };
        if file.path.ends_with(LINES) {
            let dump = Dump::open(&self.root.join(&file.path)).map_err(Stop::Disk)?;
            let size = admission.max_event_size();
            let mut lines = dump.lines(0, size).await.map_err(Stop::Disk)?;
            let mut rows = 0;
            while let Some(part) = lines.read(admission).await? {
                rows = take(part)?;
                if lines.at > FILE_MEMORY {
                    return Err(Stop::Text(format!(
                        "{} holds more text than a file that export writes",
                        file.path
                    )));
                }
            }
            whole(file, rows)?;
            return Ok((block, tally));
        }
        let loaded = self.load(job, file, EVENT_COLUMNS, "import.events").await?;
        let mut rows = loaded.cursor::<EventRow>(EVENT_SQL)?;
        let mut done = 0;
        loop {
            let mut chunk = Vec::with_capacity(CHUNK);
            while chunk.len() < CHUNK
                && let Some(row) = rows.next().await.map_err(|e| loaded.failed(e))?
            {
                chunk.push(row);
            }
            if chunk.is_empty() {
                break;
            }
            let admission = admission.clone();
            done = take(admit::each(chunk, move |row: EventRow| row.admit(&admission)).await?)?;
        }
        whole(file, done)?;
        Ok((block, tally))
    }

    /// The sightings of a file, each on the relay that `relays` gives for its address.
    pub(super) async fn sightings(
        &self,
        job: Job<'_>,
        file: &FileEntry,
        relays: &HashMap<String, RelayId>,
        placeholder: &str,
    ) -> Result<(Block, Rows), Stop> {
        #[derive(clickhouse::Row, Deserialize)]
        struct Seen {
            key: [u8; 32],
            created_at: u64,
            kind: u16,
            url: String,
            method: String,
            access: String,
            first_seen_ms: i64,
            stored: bool,
        }
        let (columns, sql) = if file.path.ends_with(LINES) {
            // A line does not say the second and the kind of its event, so the record does: the month of the file is
            // the part of it to read.
            let month = file
                .path
                .split('/')
                .find_map(|name| name.strip_prefix("month="));
            let (from, to) = month.and_then(seconds_of).unwrap_or((0, u64::MAX));
            let sql = format!(
                "SELECT {KEY} AS key, e.created_at AS created_at, e.kind AS kind, toValidUTF8(r.url) AS url, \
                        toValidUTF8(r.method) AS method, toValidUTF8(r.access) AS access, \
                        r.first_seen_ms AS first_seen_ms, e.found = 1 AS stored \
                 FROM rows AS r ANY LEFT JOIN (SELECT id, created_at, kind, 1 AS found FROM events \
                   WHERE created_at BETWEEN {from} AND {to} AND id IN (SELECT {KEY} FROM rows AS r)) AS e ON e.id = key \
                 SETTINGS join_use_nulls = 0"
            );
            (SIGHTING_LINE, sql)
        } else {
            let columns = "id String, created_at UInt64, kind UInt16, url String, method String, access String, \
                           first_seen DateTime64(3, 'UTC')";
            let sql = format!(
                "SELECT {KEY} AS key, r.created_at AS created_at, r.kind AS kind, toValidUTF8(r.url) AS url, \
                        toValidUTF8(r.method) AS method, toValidUTF8(r.access) AS access, \
                        toUnixTimestamp64Milli(r.first_seen) AS first_seen_ms, {} AS stored \
                 FROM rows AS r",
                stored()
            );
            (columns, sql)
        };
        // No row of a folder is of a time after its cut.
        let day = time::day(&self.manifest.cut.as_of).unwrap_or(0);
        let end = i64::try_from((day + 1) * time::DAY_S * 1000).unwrap_or(i64::MAX);
        let loaded = self.load(job, file, columns, "import.sightings").await?;
        let mut rows = loaded.cursor::<Seen>(&sql)?;
        let (mut block, mut read, mut counts) = (Block::default(), 0, Rows::default());
        while let Some(s) = rows.next().await.map_err(|e| loaded.failed(e))? {
            read += 1;
            let method = match s.method.as_str() {
                "live" => Some(Method::Live),
                "req" => Some(Method::Req),
                "neg" => Some(Method::Neg),
                "import" => Some(Method::Import),
                _ => None,
            };
            let access = match s.access.as_str() {
                "anon" => Some(Access::Anon),
                "auth" => Some(Access::Auth),
                _ => None,
            };
            match (relays.get(&s.url), method, access) {
                _ if s.url.ends_with(HIDDEN_PATH) => counts.replaced += 1,
                (Some(relay), Some(method), Some(access))
                    if s.stored && (0..end).contains(&s.first_seen_ms) =>
                {
                    counts.on_placeholder += u64::from(s.url == placeholder);
                    block.push_sighting(ImportSighting {
                        id: EventId(s.key),
                        created_at: s.created_at,
                        kind: Kind(s.kind),
                        relay: *relay,
                        method,
                        access,
                        first_seen_ms: s.first_seen_ms,
                    });
                }
                _ => counts.left_out += 1,
            }
        }
        whole(file, read)?;
        Ok((block, counts))
    }

    /// The events of a file that the record holds with no sighting of the run `run` or of collect. One of another import
    /// says nothing of this run, and goes with that import.
    pub(super) async fn unseen(
        &self,
        job: Job<'_>,
        file: &FileEntry,
        run: NonZeroU16,
    ) -> Result<Vec<Unseen>, Stop> {
        let columns = if file.path.ends_with(LINES) {
            EVENT_LINE
        } else {
            "id String, created_at UInt64, kind UInt16"
        };
        let sql = format!(
            "SELECT {KEY} AS key, r.created_at AS created_at, r.kind AS kind FROM rows AS r WHERE {} \
               AND (r.created_at, {KEY}) NOT IN (SELECT created_at, id FROM sightings \
                 WHERE created_at BETWEEN (SELECT min(created_at) FROM rows) AND (SELECT max(created_at) FROM rows) \
                   AND src IN (0, {run}) AND id IN (SELECT {KEY} FROM rows AS r))",
            stored()
        );
        let loaded = self.load(job, file, columns, "import.unseen").await?;
        loaded.rows(&sql).await
    }
}

/// The columns of a line of an event that say which row of the record it is.
const EVENT_LINE: &str = "line String EPHEMERAL, id String DEFAULT JSONExtractString(line, 'id'), \
     created_at UInt64 DEFAULT JSONExtract(line, 'created_at', 'UInt64'), \
     kind UInt16 DEFAULT JSONExtract(line, 'kind', 'UInt16')";
/// The columns of a line of a sighting. A time that is no number is before every time.
const SIGHTING_LINE: &str = "line String EPHEMERAL, id String DEFAULT JSONExtractString(line, 'id'), \
     url String DEFAULT JSONExtractString(line, 'url'), method String DEFAULT JSONExtractString(line, 'method'), \
     access String DEFAULT JSONExtractString(line, 'access'), \
     first_seen_ms Int64 DEFAULT ifNull(JSONExtract(line, 'first_seen_ms', 'Nullable(Int64)'), -1)";

/// The id of a row `r` as the record has it; a text that is no id gives 32 zero bytes, which no event has.
const KEY: &str =
    "toFixedString(unhex(if(match(r.id, '^[0-9a-f]{64}$'), r.id, repeat('0', 64))), 32)";

/// Whether the record holds the event of a row `r`: its id with the same `created_at` and kind. The span of the file and
/// its kinds are the part of the key that `events` is read by.
fn stored() -> String {
    format!(
        "(r.kind, r.created_at, {KEY}) IN (SELECT kind, created_at, id FROM events \
           WHERE created_at BETWEEN (SELECT min(created_at) FROM rows) AND (SELECT max(created_at) FROM rows) \
             AND kind IN (SELECT kind FROM rows) AND id IN (SELECT {KEY} FROM rows AS r))"
    )
}

/// The file has the rows that its manifest names.
fn whole(file: &FileEntry, read: u64) -> Result<(), Stop> {
    if file.rows == Some(read) {
        return Ok(());
    }
    Err(Stop::Text(format!(
        "{} has {read} rows, not those that the {MANIFEST} names",
        file.path
    )))
}

fn refused(root: &Path, why: &str) -> Error {
    Error::Refused {
        reason: format!("{} is no whole export folder: {why}", root.display()),
        fix: "copy the folder again, or write it again: bigbrotr export".to_owned(),
    }
}

/// The word for an installation that states neither its name nor its key.
const UNNAMED: &str = "unnamed";

/// Whether an installation can state `source`: its texts go into the report, the `imports` row and the screen.
fn is_source(source: &Made) -> bool {
    let name = source.named.name.as_ref();
    name.is_none_or(|n| (1..=64).contains(&n.chars().count()) && !n.chars().any(char::is_control))
        && source
            .named
            .npub
            .as_ref()
            .is_none_or(|n| key_of(n).is_some())
        && source.vantage.as_ref().is_none_or(|cell| is_word(cell))
        && source.networks.len() <= 16
        && source.networks.iter().all(|network| is_word(network))
}

/// The public key of an `npub1…`.
fn key_of(npub: &str) -> Option<PubKey> {
    match nip19::decode(npub) {
        Ok(Input::Author(key)) if npub.starts_with("npub1") => Some(key),
        _ => None,
    }
}

/// Whether the folder is signed: `false` with no `MANIFEST.sig`. `Err`: the file is there and is not the signature of
/// `manifest`, the bytes of `MANIFEST.json`, by the key `npub` that this one names.
fn signature(root: &Path, manifest: &[u8], npub: Option<&str>) -> Result<bool, String> {
    let path = root.join(SIGNATURE);
    let unreadable = |e: std::io::Error| format!("its {SIGNATURE} cannot be read: {e}");
    let meta = match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        meta => meta.map_err(unreadable)?,
    };
    let mut text = String::new();
    if meta.is_file() {
        // A signature is 128 digits and the end of its line.
        let file = File::open(&path).map_err(unreadable)?;
        file.take(200)
            .read_to_string(&mut text)
            .map_err(unreadable)?;
    }
    let mut sig = [0; 64];
    let line = text.strip_suffix('\n').unwrap_or(&text);
    hex::decode_to_slice(line, &mut sig).map_err(|_| {
        format!("its {SIGNATURE} is no signature: one line of 128 hexadecimal digits")
    })?;
    let npub = npub.ok_or_else(|| {
        format!("it has a {SIGNATURE}, and its {MANIFEST} names no npub to check it with")
    })?;
    if !key_of(npub).is_some_and(|key| verify::manifest(manifest, &key, &sig)) {
        return Err(format!(
            "its {SIGNATURE} is not the signature of its {MANIFEST} by {npub}: one of the two was changed"
        ));
    }
    Ok(true)
}

/// A version or a commit: a text of the manifest that the plan prints.
fn is_word(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
}

/// A path that `export` can write: names of ASCII letters, digits, `.`, `_`, `=` and `-` below the folder, so a message
/// can name it and it leaves the folder by no `..` and no root.
fn is_path(path: &str) -> bool {
    path.len() <= PATH_MAX
        && path.split('/').all(|name| {
            !name.is_empty()
                && !name.bytes().all(|b| b == b'.')
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._=-".contains(&b))
        })
}

#[cfg(test)]
mod tests {
    use super::is_path;

    // Property: a path of a manifest is taken when it is below the folder and made of the letters that `export` uses.
    // Source of truth: docs/spec/data.md#export (`events/month=YYYY-MM/part-NNNN.parquet`, the text files).
    #[test]
    fn a_path_of_a_folder() {
        for path in [
            "relays/part-0000.parquet",
            "events/month=1970-01/part-0001.parquet",
            "SCHEMA.md",
            "views.sql",
        ] {
            assert!(is_path(path), "{path}");
        }
        let long = "a/".repeat(200);
        for path in [
            "",
            "/etc/passwd",
            "../a",
            "a/../../b",
            "a//b",
            "a/",
            ".",
            "a/./b",
            "a b",
            "a\\b",
            "a\nb",
            "é",
            "a\0b",
            long.as_str(),
        ] {
            assert!(!is_path(path), "{path:?}");
        }
    }
}
