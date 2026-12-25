//! An export folder as the source of an import (docs/spec/data.md#import): its files against its manifest before
//! anything is written, then the rows of each file through a table of one ClickHouse session. The events of a JSONL
//! folder are read as the lines of a dump.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, BufReader, Read};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};

use bigbrotr_core::url::HIDDEN_PATH;
use bigbrotr_core::verify::Reject;
use bigbrotr_core::{Access, EventId, Kind, KindPolicy, Level, Method};
use bigbrotr_store::client::{Query, RowStream};
use bigbrotr_store::ops::prune::Poorer;
use bigbrotr_store::writer::{Block, ImportSighting};
use clickhouse::insert_formatted::InsertFormatted;
use clickhouse::{RowOwned, RowRead};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::admit::{self, Admission};
use super::dump::Dump;
use super::manifest::{Manifest, refused};
use super::parquet;
use super::registry::{Address, Entered};
use super::rejects::Rejects;
use super::report::{Levels, NotRead, Tally};
use super::table::{
    CHECKS, CONTENTS, EVENTS, Footer, PLACES, RELAYS, SIGHTINGS, Shape, Table, URLS,
};
use crate::io::folder::{FileEntry, MANIFEST, partition_of, sha256};
use crate::io::text::size;
use crate::io::{Error, Stop, time};
use crate::stats::run::{self, Job};

/// The most rows of one file, so of one block (docs/spec/flow.md#epoch). `export` ends a file far below it.
const FILE_ROWS_MAX: u64 = 1_000_000;
/// The longest path of a file in a folder.
const PATH_MAX: usize = 255;
/// The most bytes of the rows of a file before compression: a file of an export has an eighth of it.
const TEXT_MAX: u64 = 1_000_000_000;
/// The most relay URLs of a folder: they are in memory, and no registry has as many.
const URLS_MAX: usize = 1_000_000;
const PARQUET: &str = ".parquet";
const LINES: &str = ".jsonl.zst";
/// The tables whose rows are events: the requests that the filter of a folder leaves out stand beside the others.
const BODIES: [&str; 2] = ["events", "requests"];
/// The tables that an import opens. A folder can lack each but `events` (docs/spec/data.md#own-folder).
const READ: [(&str, &Table); 5] = [
    ("relays", &RELAYS),
    ("checks", &CHECKS),
    ("events", &EVENTS),
    ("requests", &EVENTS),
    ("sightings", &SIGHTINGS),
];
/// The start of the names of the statistics files.
const STATISTICS: &str = "stats/";

/// A folder that is as its manifest says.
pub(super) struct Source {
    root: PathBuf,
    pub(super) manifest: Manifest,
    /// The end of the last day of the folder, now at the latest: no row of it is of a later time.
    end_ms: i64,
    /// The columns of each Parquet file that an import opens, by its path.
    shapes: HashMap<String, Shape>,
}

impl Source {
    pub(super) fn open(root: &Path, now_ms: i64) -> Result<Source, Error> {
        let manifest = Manifest::read(root)?;
        let day = manifest.as_of.map(|day| (day + 1) * time::DAY_S * 1000);
        Ok(Source {
            root: root.to_owned(),
            end_ms: day
                .and_then(|ms| i64::try_from(ms).ok())
                .map_or(now_ms, |ms| ms.min(now_ms)),
            manifest,
            shapes: HashMap::new(),
        })
    }

    /// Proves the folder before anything is written: each file of the manifest is in it once, is no link, has the bytes
    /// and the SHA-256 of its entry; the files of a table add up to its rows; and each Parquet file that an import opens
    /// has the columns that it reads and the rows of its entry.
    pub(super) async fn check(&mut self, job: Job<'_>) -> Result<(), Error> {
        let refused = |why: String| refused(&self.root, &why);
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
        if self.files("events").next().is_none() {
            return Err(refused(format!("its {MANIFEST} names no file of events/")));
        }
        for (name, _) in READ {
            self.table(name).map_err(refused)?;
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
        let mut shapes = HashMap::new();
        for (name, table) in READ {
            for entry in self.files(name).filter(|f| f.path.ends_with(PARQUET)) {
                let why = |why: String| refused(format!("{}: {why}", entry.path));
                let footer = Footer::read(job, &root.join(&entry.path)).await?;
                let footer = footer.map_err(why)?;
                let shape = footer.shape(table).map_err(why)?;
                let rows = entry.rows.unwrap_or(0);
                if footer.rows != rows {
                    return Err(why(format!(
                        "it has {} rows, and the {MANIFEST} names {rows}",
                        footer.rows
                    )));
                }
                if footer.unpacked > TEXT_MAX {
                    return Err(why(format!(
                        "its rows are {} before compression, and an import reads files of at most {}: write more, \
                         smaller files",
                        size(footer.unpacked),
                        size(TEXT_MAX)
                    )));
                }
                let path = root.join(&entry.path);
                let pages = move || {
                    let mut file = BufReader::with_capacity(1 << 20, File::open(path)?);
                    Ok(parquet::check(&mut file, TEXT_MAX))
                };
                let pages = tokio::task::spawn_blocking(pages).await;
                pages
                    .unwrap_or_else(|e| Err(io::Error::other(e)))
                    .unwrap_or_else(|e| Err(format!("cannot be read: {e}")))
                    .map_err(why)?;
                shapes.insert(entry.path.clone(), shape);
            }
        }
        self.shapes = shapes;
        Ok(())
    }

    /// The files of a table that an import opens against the entries of the manifest.
    fn table(&self, name: &str) -> Result<(), String> {
        let files: Vec<&FileEntry> = self.files(name).collect();
        let lines = self.has_lines(name);
        let end = if lines { LINES } else { PARQUET };
        if lines && ["relays", "checks"].contains(&name)
            || files.iter().any(|f| !f.path.ends_with(end))
        {
            return Err(format!(
                "a file of its {name} has another form than export gives it"
            ));
        }
        if files
            .iter()
            .any(|f| f.rows.is_none_or(|rows| rows > FILE_ROWS_MAX))
        {
            return Err(format!(
                "a file of {name} has no row count, or more than {FILE_ROWS_MAX} rows"
            ));
        }
        let rows = files
            .iter()
            .try_fold(0_u64, |sum, f| sum.checked_add(f.rows.unwrap_or(0)));
        let stated = self.manifest.tables.get(name);
        if rows.is_none() || stated.is_some_and(|stated| Some(*stated) != rows) {
            return Err(format!(
                "the files of {name} do not add up to the rows of the table in its {MANIFEST}"
            ));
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

    /// The files of events, in the order of the manifest.
    pub(super) fn bodies(&self) -> impl Iterator<Item = &FileEntry> {
        BODIES.into_iter().flat_map(|name| self.files(name))
    }

    /// The events of the folder.
    pub(super) fn events_rows(&self) -> u64 {
        BODIES.into_iter().map(|name| self.rows(name)).sum()
    }

    pub(super) fn rows(&self, name: &str) -> u64 {
        self.files(name).map(|f| f.rows.unwrap_or(0)).sum()
    }

    /// The rows that no import takes.
    pub(super) fn not_read(&self) -> NotRead {
        let mut not_read = NotRead {
            views: self.manifest.files.iter().any(|f| f.path == "views.sql"),
            ..NotRead::default()
        };
        for file in &self.manifest.files {
            let (name, rows) = (table_of(&file.path), file.rows.unwrap_or(0));
            let taken = name != "checks" && READ.iter().any(|(read, _)| *read == name);
            if rows == 0 || taken || name.is_empty() {
                continue;
            }
            if name.starts_with(STATISTICS) {
                not_read.statistics = true;
            } else {
                *not_read.rows.entry(name).or_default() += rows;
            }
        }
        not_read
    }

    /// The addresses of the folder, one per registry URL: those of its table of relays, else those that its sightings
    /// name.
    pub(super) async fn addresses(&self, job: Job<'_>) -> Result<Vec<Address>, Stop> {
        let mut addresses = Vec::new();
        for file in self.files("relays") {
            let sql = "SELECT url, network, state, alias_of FROM rows ORDER BY n";
            let loaded = self.load(job, file, &RELAYS, "import.relays").await?;
            addresses.extend(loaded.rows::<Address>(sql).await?);
            bounded("relays/", addresses.len())?;
        }
        if self.files("relays").next().is_some() {
            return Ok(addresses);
        }
        let mut urls = BTreeSet::new();
        for file in self.files("sightings") {
            let sql = format!("SELECT DISTINCT url FROM rows LIMIT {}", URLS_MAX + 1);
            let loaded = self.load(job, file, &URLS, "import.urls").await?;
            urls.extend(loaded.rows::<String>(&sql).await?);
            bounded("sightings/", urls.len())?;
        }
        Ok(urls.into_iter().map(Address::of_url).collect())
    }

    /// The URLs with a successful `open` in the last 30 days of the folder (docs/spec/data.md#import, "Addresses").
    pub(super) async fn open_urls(&self, job: Job<'_>) -> Result<Vec<String>, Stop> {
        let mut urls = Vec::new();
        for file in self.files("checks") {
            let sql = format!(
                "SELECT DISTINCT url FROM rows WHERE open AND url != '' AND checked_ms >= {}",
                self.end_ms.saturating_sub(30 * 86_400_000)
            );
            let loaded = self.load(job, file, &CHECKS, "import.checks").await?;
            urls.extend(loaded.rows::<String>(&sql).await?);
            bounded("checks/", urls.len())?;
        }
        Ok(urls)
    }

    /// What the levels of `policy` do to the events of the folder.
    pub(super) async fn levels(
        &self,
        job: Job<'_>,
        policy: &KindPolicy,
        max_event_size: u32,
    ) -> Result<Levels, Stop> {
        let mut levels = Levels::default();
        let limit = (0..=u16::MAX).find_map(|kind| policy.content_max(Kind(kind)));
        for file in self.bodies().filter(|f| f.rows != Some(0)) {
            if file.path.ends_with(LINES) {
                let dump = Dump::open(&self.root.join(&file.path)).map_err(Stop::Disk)?;
                levels.join(dump.levels(policy, max_event_size).await?);
                continue;
            }
            let sql = include_str!("sql/levels.sql")
                .replace(
                    "{{limit}}",
                    &u64::from(limit.unwrap_or(u32::MAX - 1)).to_string(),
                )
                .replace("{{max}}", &max_event_size.to_string());
            let loaded = self.load(job, file, &CONTENTS, "import.levels").await?;
            for (kind, bytes, n) in loaded.rows::<(u16, u64, u64)>(&sql).await? {
                levels.add(
                    policy,
                    kind,
                    usize::try_from(bytes).unwrap_or(usize::MAX),
                    n,
                );
            }
        }
        Ok(levels)
    }

    /// Loads the rows of `file` into the table `rows` of a new session of the engine.
    async fn load<'s>(
        &self,
        job: Job<'s>,
        file: &FileEntry,
        table: &Table,
        kind: &'static str,
    ) -> Result<Loaded<'s>, Stop> {
        let loaded = Loaded {
            job,
            path: file.path.clone(),
            session: format!("{kind}.{:016x}", RandomState::new().hash_one(&file.path)),
            kind,
        };
        loaded
            .query(&table.create())?
            .execute()
            .await
            .map_err(|e| loaded.failed(e))?;
        let sql = if file.path.ends_with(LINES) {
            table.load_lines()
        } else {
            let shape = self.shapes.get(&file.path);
            shape.map(|shape| table.load_parquet(shape))
        };
        let sql = sql.ok_or_else(|| {
            Stop::Text(format!(
                "{} is no file that import reads as {}",
                file.path, table.name
            ))
        })?;
        let send = |insert| self.send(&loaded, file, insert);
        match job.store.job_insert(&sql, kind, send).await {
            Ok(sent) => sent?,
            Err(bigbrotr_store::Error::ClickHouse { source, .. }) => {
                return Err(loaded.failed(source));
            }
            Err(e) => return Err(crate::Error::from(e).into()),
        }
        Ok(loaded)
    }

    /// Sends the bytes of `file` to `insert`, that of the session of `loaded`. The outer error is an answer of the engine.
    async fn send(
        &self,
        loaded: &Loaded<'_>,
        file: &FileEntry,
        insert: InsertFormatted,
    ) -> Result<Result<(), Stop>, clickhouse::error::Error> {
        let path = self.root.join(&file.path);
        let text = async {
            let text: Box<dyn Read + Send> = if file.path.ends_with(LINES) {
                Box::new(Dump::open(&path)?.text(0).await?)
            } else {
                Box::new(File::open(&path)?)
            };
            Ok(text)
        };
        let mut text = match text.await {
            Ok(text) => text,
            Err(e) => return Ok(Err(Stop::Disk(e))),
        };
        let mut insert = insert
            .with_setting("session_id", &loaded.session)
            .with_setting("async_insert", "0")
            // With one thread the rows come in the order of the file: `rejects/` numbers them.
            .with_setting("max_threads", "1")
            .with_setting("max_insert_threads", "1")
            .with_setting("input_format_parquet_preserve_order", "1")
            // The places of the pages are those that `parquet::check` read, not those of an index.
            .with_setting("input_format_parquet_use_offset_index", "0")
            // A column that is not there is an error, never a default value.
            .with_setting("input_format_parquet_allow_missing_columns", "0");
        // The engine reads a Parquet file from its end, so the last part waits until the bytes are those that were proven.
        let mut sum = (!file.path.ends_with(LINES)).then(Sha256::new);
        let mut last = Vec::new();
        loop {
            let mut part = vec![0; 1 << 20];
            let n = match text.read(&mut part) {
                Ok(n) => n,
                Err(e) => return Ok(Err(Stop::Disk(e))),
            };
            part.truncate(n);
            if let Some(sum) = &mut sum {
                sum.update(&part);
            }
            let is_end = n == 0;
            if is_end
                && sum
                    .take()
                    .is_some_and(|sum| hex::encode(sum.finalize()) != file.sha256)
            {
                return Ok(Err(Stop::Text(format!(
                    "{} changed while the import ran: its SHA-256 is no longer that of the {MANIFEST}",
                    file.path
                ))));
            }
            let ready = std::mem::replace(&mut last, part);
            if !ready.is_empty() {
                insert.send(ready.into()).await?;
            }
            if is_end {
                break;
            }
        }
        insert.end().await.map(Ok)
    }
}

/// The rows of a file in the table `rows` of a session of the engine, which goes with the session.
struct Loaded<'s> {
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
            .with_setting("session_timeout", "120"))
    }

    /// The rows of the last statement of the session, as they come.
    fn cursor<T>(&self, sql: &str) -> Result<RowStream<T>, Stop> {
        let query = self.query(sql)?.with_setting("close_session", "1");
        Ok(query.fetch())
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
        match super::table::code(&e) {
            None => Stop::Job(run::failed(self.kind)(e)),
            Some(241) => Stop::Text(format!(
                "the rows of {} need more memory than ClickHouse gives a job here: write more, smaller files",
                self.path
            )),
            Some(code) => Stop::Text(format!(
                "ClickHouse did not read {} (code {code})",
                self.path
            )),
        }
    }
}

/// An event as a file of a folder has it.
#[derive(clickhouse::Row, Deserialize)]
struct EventRow {
    /// Why the row is no event; empty: its form is one.
    wrong: String,
    id: String,
    pubkey: String,
    created_at: u64,
    kind: u16,
    /// Of a row with a number that no event has: `created_at` and `kind` as the file has them.
    numbers: String,
    tags: Vec<Vec<String>>,
    /// Empty where the level has none, which `level` tells.
    content: String,
    has_content: bool,
    sig: String,
    level: String,
    received_bytes: u32,
}

const EVENT_SQL: &str = "SELECT wrong, id, pubkey, created_at, kind, numbers, tags, content, has_content, sig, level, \
     received_bytes FROM rows ORDER BY n";

/// The signed event as one JSON line, so a row of a file passes the admission of a line of a dump.
#[derive(Serialize)]
struct Signed<'a> {
    id: &'a str,
    pubkey: &'a str,
    created_at: Value,
    kind: Value,
    tags: &'a [Vec<String>],
    content: &'a str,
    sig: &'a str,
}

impl EventRow {
    fn json(&self) -> Vec<u8> {
        let of_file = |text: &str| serde_json::from_str(text).unwrap_or_default();
        let (created_at, kind) = match self.numbers.split_once(' ') {
            Some((created_at, kind)) => (of_file(created_at), of_file(kind)),
            None => (self.created_at.into(), self.kind.into()),
        };
        let signed = Signed {
            id: &self.id,
            pubkey: &self.pubkey,
            created_at,
            kind,
            tags: &self.tags,
            content: &self.content,
            sig: &self.sig,
        };
        // Texts and numbers always serialize.
        serde_json::to_vec(&signed).unwrap_or_default()
    }

    /// The row through the admission; a rejected one with its line for the file of rejects.
    fn admit(&self, admission: &Admission) -> admit::Read {
        let json = self.json();
        let row = match self.wrong.as_str() {
            "" => match Level::named(&self.level) {
                Some(Level::Full) if self.has_content => admission.signed(&json),
                Some(Level::Full) => Err(Reject::MissingField),
                Some(Level::Lean) => admission.stated(&json, Poorer::Lean, self.received_bytes),
                Some(Level::Meta) => admission.stated(&json, Poorer::Meta, self.received_bytes),
                Some(Level::Skip) | None => Err(Reject::BadField),
            },
            "missing_field" => Err(Reject::MissingField),
            "bad_field" => Err(Reject::BadField),
            // Bytes that are no text: nothing of the row can stand in the file of rejects.
            _ => return Err((Reject::BadJson, None)),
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
    pub(super) read: u64,
    /// Those that name no sighting that the record can hold, by the reason.
    pub(super) left_out: BTreeMap<&'static str, u64>,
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
                return Err(more(file));
            }
            for row in rows {
                read += 1;
                match row {
                    Ok(row) => _ = row.push(&mut block, &mut tally),
                    Err((why, raw)) => {
                        tally.out(&why);
                        if !matches!(why, Reject::Skipped { .. }) {
                            rejects.row(&file.path, read, why.reason(), raw.as_deref())?;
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
                if lines.at > TEXT_MAX {
                    return Err(Stop::Text(format!(
                        "{} holds more text than a file that export writes",
                        file.path
                    )));
                }
            }
            whole(file, rows)?;
            return Ok((block, tally));
        }
        let loaded = self.load(job, file, &EVENTS, "import.events").await?;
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
        relays: &Entered,
        placeholder: &str,
        rejects: &mut Rejects,
    ) -> Result<(Block, Rows), Stop> {
        #[derive(clickhouse::Row, Deserialize)]
        struct Seen {
            n: u64,
            whole: bool,
            key: [u8; 32],
            created_at: u64,
            kind: u16,
            url: String,
            method: String,
            access: String,
            first_seen_ms: i64,
            stored: bool,
        }
        let sql = if file.path.ends_with(LINES) {
            // A line does not say the second and the kind of its event, so the record does: the month of the file is
            // the part of it to read.
            let month = file
                .path
                .split('/')
                .find_map(|name| name.strip_prefix("month="));
            let seconds = month.and_then(partition_of).map(|of| of.seconds());
            let (from, to) = seconds.unwrap_or(0..=u64::MAX).into_inner();
            format!(
                "SELECT r.n AS n, r.whole AS whole, r.key AS key, e.created_at AS created_at, e.kind AS kind, r.url AS url, \
                        r.method AS method, r.access AS access, r.first_seen_ms AS first_seen_ms, e.found = 1 AS stored \
                 FROM rows AS r ANY LEFT JOIN (SELECT id, created_at, kind, 1 AS found FROM events \
                   WHERE created_at BETWEEN {from} AND {to} AND id IN (SELECT key FROM rows WHERE whole)) AS e ON e.id = r.key \
                 ORDER BY n SETTINGS join_use_nulls = 0"
            )
        } else {
            format!(
                "SELECT n, whole, key, created_at, kind, url, method, access, first_seen_ms, {STORED} AS stored \
                 FROM rows AS r ORDER BY n"
            )
        };
        let loaded = self.load(job, file, &SIGHTINGS, "import.sightings").await?;
        let mut rows = loaded.cursor::<Seen>(&sql)?;
        let (mut block, mut counts) = (Block::default(), Rows::default());
        while let Some(s) = rows.next().await.map_err(|e| loaded.failed(e))? {
            // Before the row goes to the rejects, as with the events.
            if counts.read >= file.rows.unwrap_or_default() {
                return Err(more(file));
            }
            counts.read += 1;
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
            // First what is wrong in the row itself, then what the folder and this installation do not have for it.
            let wrong = [
                (!s.whole, "bad_field"),
                (method.is_none(), "unknown_method"),
                (access.is_none(), "unknown_access"),
                (!(0..self.end_ms).contains(&s.first_seen_ms), "bad_time"),
            ];
            if let Some((_, why)) = wrong.into_iter().find(|(is, _)| *is) {
                *counts.left_out.entry(why).or_default() += 1;
                rejects.row(&file.path, s.n, why, None)?;
                continue;
            }
            if s.url.ends_with(HIDDEN_PATH) {
                counts.replaced += 1;
                continue;
            }
            match (relays.id(&s.url), method, access) {
                (Ok(relay), Some(method), Some(access)) if s.stored => {
                    counts.on_placeholder += u64::from(s.url == placeholder);
                    block.push_sighting(ImportSighting {
                        id: EventId(s.key),
                        created_at: s.created_at,
                        kind: Kind(s.kind),
                        relay,
                        method,
                        access,
                        first_seen_ms: s.first_seen_ms,
                    });
                }
                (Err(why), ..) => *counts.left_out.entry(why).or_default() += 1,
                _ => *counts.left_out.entry("no_event").or_default() += 1,
            }
        }
        whole(file, counts.read)?;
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
        let sql = format!(
            "SELECT key, created_at, kind FROM rows AS r WHERE whole AND {STORED} \
               AND (r.created_at, r.key) NOT IN (SELECT created_at, id FROM sightings \
                 WHERE created_at BETWEEN {SPAN} AND src IN (0, {run}) AND id IN (SELECT key FROM rows WHERE whole))"
        );
        let loaded = self.load(job, file, &PLACES, "import.unseen").await?;
        loaded.rows(&sql).await
    }
}

/// The span of `created_at` of the loaded rows: a row that names no event says nothing of it.
const SPAN: &str =
    "(SELECT minIf(created_at, whole) FROM rows) AND (SELECT maxIf(created_at, whole) FROM rows)";
/// Whether the record holds the event of a row `r`: its id with the same `created_at` and kind. The span of the file and
/// its kinds are the part of the key that `events` is read by.
const STORED: &str = "(r.kind, r.created_at, r.key) IN (SELECT kind, created_at, id FROM events \
       WHERE created_at BETWEEN (SELECT minIf(created_at, whole) FROM rows) AND (SELECT maxIf(created_at, whole) FROM rows) \
         AND kind IN (SELECT kind FROM rows WHERE whole) AND id IN (SELECT key FROM rows WHERE whole))";

/// `table` names no more relay URLs than `URLS_MAX`.
fn bounded(table: &str, urls: usize) -> Result<(), Stop> {
    if urls <= URLS_MAX {
        return Ok(());
    }
    Err(Stop::Text(format!(
        "its {table} names more than {URLS_MAX} relay URLs"
    )))
}

fn more(file: &FileEntry) -> Stop {
    Stop::Text(format!(
        "{} has more rows than the {MANIFEST} names",
        file.path
    ))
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

/// The table of a file: the folders of its path before a month and the name of the file.
fn table_of(path: &str) -> String {
    let folders = path.rsplit_once('/').map_or("", |(folders, _)| folders);
    let names = folders.split('/').take_while(|name| !name.contains('='));
    names.collect::<Vec<_>>().join("/")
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
    use super::{is_path, table_of};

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

    // Property: a file belongs to the table of its folder, whatever month is below it. Source of truth:
    // docs/spec/data.md#export, the layout.
    #[test]
    fn table_of_a_file() {
        for (path, table) in [
            ("events/month=2026-09/part-0000.parquet", "events"),
            ("sessions/part-0000.parquet", "sessions"),
            ("stats/kind_day/part-0000.parquet", "stats/kind_day"),
            ("README.md", ""),
        ] {
            assert_eq!(table_of(path), table);
        }
    }
}
