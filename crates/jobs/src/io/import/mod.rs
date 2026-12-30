//! `bigbrotr import` (docs/spec/cli.md#import, docs/spec/data.md#import): an export folder or a file of signed events
//! as one numbered run, whose sightings all have `src` = the number.

mod admit;
mod dump;
mod folder;
mod manifest;
pub mod parquet;
mod registry;
mod rejects;
pub mod report;
mod table;

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use bigbrotr_core::doc::thousands;
use bigbrotr_core::policy::EPHEMERAL;
use bigbrotr_core::time::{at_second, unix_ms};
use bigbrotr_core::{Kind, KindPolicy, Level, RelayId, clock};
use bigbrotr_store::governor::{self, Bulk};
use bigbrotr_store::ops::stop::Stop as MayStop;
use bigbrotr_store::writer::{Block, BlockAck, Checkpoint, ImportWriter, Turn};
use bigbrotr_store::{disk, interrupt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;
use tokio_postgres::Client;

use self::admit::{Admission, placeholder_sighting};
use self::dump::Dump;
use self::folder::Source as Export;
use self::registry::Entered;
use self::rejects::Rejects;
use self::report::{
    Events, ManifestRows, NotRead, Relays, Report, ReportFormat, Sightings, judged,
};
use super::folder::{FileEntry, MANIFEST};
use super::text::{TEXT, counted, labelled, size, stop};
use super::{Error, Stop};
use crate::stats::run::{self, Job, Session, pg_failed};

/// The bytes on the disk of an event in the record, and in the indexes and the statistics beside it: "per event stored"
/// of docs/spec/data.md#projection.
const RECORD_BYTES: u64 = 364;
const BESIDE_BYTES: u64 = 117;
/// JSON lines pack to about this part of their size: the ids, the keys and the signature of an event do not.
const PACKED: u64 = 3;
/// A source of so many bytes is read in some seconds: a line says so before the plan.
const READS: u64 = 1_000_000_000;
/// The phase that looks for the events with no sighting: each gets one on the relay of the import.
const NO_RELAY: &str = "no relay";
/// The time between two lines of progress.
const PROGRESS: Duration = Duration::from_secs(10);

#[derive(clap::Args, Clone, Debug)]
pub struct ImportCmd {
    /// An export folder, or a file of signed events, one per line (plain or .zst)
    #[arg(value_name = "PATH")]
    pub path: PathBuf,
    /// The name of the source of a file: its sightings go to the placeholder relay import:<NAME>
    #[arg(long, value_name = "NAME")]
    pub source: Option<String>,
    /// Read a source again that is imported already; only missing rows are written
    #[arg(long)]
    pub again: bool,
    // A second path is no form of the command, and `run` says which forms there are.
    #[arg(hide = true)]
    pub more: Vec<PathBuf>,
}

/// What the caller of `ImportCmd::run` knows and the command does not.
#[derive(Clone, Copy)]
pub struct Run<'s> {
    pub job: Job<'s>,
    /// `[collect.kinds]` and `[collect] max_event_size`: an imported event passes the admission of collect.
    pub policy: &'s KindPolicy,
    pub max_event_size: u32,
    /// The folder that gets `imports/` and `rejects/`: the install folder.
    pub home: &'s Path,
    /// The command as it was typed: the way on after a stop.
    pub command: &'s str,
    pub now_ms: i64,
    pub writing: &'s Writing,
}

/// The block that a run writes now. A stop waits for its end: the bodies of a block that is cut off are in the record
/// and in no count, and the run that goes on would count them as known.
#[derive(Default)]
pub struct Writing(Mutex<()>);

impl Writing {
    /// Ends after `asked`: at once, or with a block in flight after `waits` and the end of the block, or at `again`.
    pub async fn stop(
        &self,
        asked: impl Future<Output = ()>,
        waits: impl FnOnce(),
        again: impl Future<Output = ()>,
    ) {
        asked.await;
        if self.0.try_lock().is_err() {
            waits();
            _ = interrupt::until(again, self.0.lock()).await;
        }
    }
}

/// What the command says while it runs, each as the lines of a terminal.
#[derive(Debug)]
pub enum Said<'a> {
    /// The governor gives no go-ahead now: the command starts when it does.
    Waits,
    /// It reads the whole source before the plan: a large one takes a while.
    Reads {
        bytes: u64,
    },
    Plan(&'a Plan),
    /// `done` rows of `of` of a phase; at the end of the phase the two are equal. `of` is `None` for the lines of a file,
    /// whose number is known at its end.
    Progress {
        phase: &'static str,
        done: u64,
        of: Option<u64>,
    },
    /// The disk of ClickHouse has not taken a block since then: it hangs, or it refuses, and the block goes out again.
    WaitsForDisk(SystemTime),
    /// The count of the sightings that the record holds of this import, the last phase: it has no progress to tell.
    Counts,
    /// A person stops the command while it writes a block.
    Stops,
    /// The source is imported: this run read nothing.
    NothingToDo(&'a Report),
    Done(&'a Report),
}

/// What an import will do: nothing is in the record yet.
#[derive(Clone, Debug)]
pub struct Plan {
    pub import_id: u16,
    pub what: What,
    /// The bytes that the record and the tables beside it need, and the free bytes.
    pub record: u64,
    pub beside: u64,
    pub free: u64,
    /// The rows that an earlier process of the run read already.
    pub read: u64,
    /// What `[collect.kinds]` and `content_max` here do not keep (`lowered`).
    pub lowered: Option<String>,
    pub stop: MayStop,
}

#[derive(Clone, Debug)]
pub enum What {
    Folder {
        bytes: u64,
        /// The installation that made it, by its name, else by its npub.
        made_by: String,
        /// The version of the software that wrote it.
        written_by: Option<String>,
        /// The npub of the key whose signature the folder has.
        signed_by: Option<String>,
        events: u64,
        sightings: u64,
        /// The sightings do not say the `created_at` of their events, so all are left out.
        undated: bool,
        relays: Relays,
        conflicts: u64,
        not_read: NotRead,
    },
    File {
        name: String,
        bytes: u64,
        packed: bool,
        source: String,
    },
}

/// What a person may do with an import that runs.
fn may_stop() -> MayStop {
    MayStop::safe("the same command goes on and writes only missing rows")
}

enum Source {
    Folder(Box<Export>),
    File(Dump, String),
}

impl Source {
    fn bytes(&self) -> u64 {
        match self {
            Source::Folder(export) => export.manifest.files.iter().map(|f| f.bytes).sum(),
            Source::File(dump, _) => dump.bytes,
        }
    }
}

/// The checkpoint of a run: what it reads, how far it is, and what the blocks so far counted.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Progress {
    source: Key,
    started_ms: i64,
    /// Which reading of the source by this run: 1, and one more for each `--again` after its end. Each has a report and
    /// a file of rejects of its own.
    nth: u32,
    /// The new events of its earlier readings: the counts of a reading start at 0.
    new_before: u64,
    /// The steps of a folder that are done (`Work::folder`), or the bytes of the text of a file that are read.
    done: u64,
    events: Events,
    /// `written` and `placeholder` are counted at the end, from the record.
    sightings: Sightings,
    /// The sightings of a folder on the relay `import:<name>` of the folder itself: its installation read such a folder
    /// too.
    stated_on_placeholder: u64,
    /// The bytes of the file of rejects.
    rejects: u64,
    /// The report of a run that is done.
    report: Option<Report>,
}

/// What a source is: a run that read the same bytes under the same name is the run of this source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Key {
    /// `imports.source`.
    name: String,
    sha256: String,
}

impl Progress {
    fn new(source: Key, now_ms: i64, nth: u32) -> Progress {
        Progress {
            source,
            started_ms: now_ms,
            nth,
            new_before: 0,
            done: 0,
            events: Events::default(),
            sightings: Sightings::default(),
            stated_on_placeholder: 0,
            rejects: 0,
            report: None,
        }
    }

    fn checkpoint(&self) -> Checkpoint {
        match serde_json::to_value(self) {
            Ok(Value::Object(keys)) => keys,
            // A struct with text keys always gives an object.
            _ => Checkpoint::new(),
        }
    }
}

/// The run of an earlier process for the same source.
struct Earlier {
    run: NonZeroU16,
    done: bool,
    /// It goes on after its last block; else it reads the source from the start: it is done, or a `prune --import` of
    /// another run took events that it counted on (docs/spec/data.md#prune-import).
    goes_on: bool,
    progress: Progress,
}

impl ImportCmd {
    /// Imports the source and gives the report of its run, which can be the one of an earlier process.
    pub async fn run(self, run: Run<'_>, said: &mut dyn FnMut(Said<'_>)) -> Result<Report, Error> {
        let mut source = self.source(run).await?;
        let key = match &source {
            Source::Folder(export) => Key {
                name: format!("export:{}", export.manifest.name()),
                sha256: export.manifest.sha256.clone(),
            },
            Source::File(dump, name) => Key {
                name: format!("jsonl:{name}"),
                sha256: dump
                    .sha256()
                    .await
                    .map_err(|e| unreadable(&self.path, &e))?,
            },
        };
        let job = run.job;
        if governor::go_ahead(job.store, job.disk_free_min).await != Bulk::MayStart {
            said(Said::Waits);
        }
        let mut session = Session::open(job).await?;
        // Two processes that start one new source at once would give it two numbers.
        if !session
            .try_lock(&format!("import-source:{}", key.sha256))
            .await?
        {
            return Err(Error::Failed {
                reason: "another process imports this source now".to_owned(),
                fix: "wait for its end: this source is one import".to_owned(),
            });
        }
        let earlier = earlier(&session.pg, &key).await?;
        if !self.again
            && let Some(Earlier {
                done: true,
                progress:
                    Progress {
                        report: Some(report),
                        ..
                    },
                ..
            }) = &earlier
        {
            said(Said::NothingToDo(report));
            return Ok(report.clone());
        }
        let goes_on = earlier.as_ref().filter(|e| e.goes_on);
        let read = goes_on.map_or(0, |e| e.progress.events.read);
        let number = earlier.as_ref().map(|e| e.run);

        let before = |stop: Stop| match stop {
            Stop::Job(e) => Error::Job(e),
            Stop::Command(e) => e,
            why => Error::Refused {
                reason: format!("{}: {why}", self.path.display()),
                fix: "nothing was written; run the command again with a source that can be read"
                    .to_owned(),
            },
        };
        let mut found = registry::Found::default();
        said(Said::Reads {
            bytes: source.bytes(),
        });
        if let Source::Folder(export) = &mut source {
            export.check(job).await?;
            let addresses = export.addresses(job).await.map_err(before)?;
            found = registry::find(&session.pg, addresses, number).await?;
        }
        let (record, beside) = need(&source, goes_on.map_or(0, |e| e.progress.done));
        let free = room(job, record.saturating_add(beside)).await?;
        let nth = earlier
            .as_ref()
            .map_or(1, |e| e.progress.nth + u32::from(e.done && !e.goes_on));
        let reports = run.home.join("imports");
        fs::create_dir_all(&reports).map_err(|e| Error::Failed {
            reason: format!("cannot make the folder {}: {e}", reports.display()),
            fix: "run it in a folder that this user can write: the report goes there".to_owned(),
        })?;

        let number = match number {
            Some(number) => number,
            None => next_number(&session.pg).await?,
        };
        let plan = Plan {
            import_id: number.get(),
            what: self.what(&source, &found),
            record,
            beside,
            free,
            read,
            lowered: lowered(run.policy),
            stop: may_stop(),
        };
        said(Said::Plan(&plan));
        let stopped = |stop: Stop| match stop {
            // Its problem says what another process does with the run.
            Stop::Job(crate::Error::Store(e @ bigbrotr_store::Error::Import { .. })) => {
                Error::Job(e.into())
            }
            why => Error::Failed {
                reason: format!("import {number} stopped: {why}"),
                fix: format!("{}\nit goes on after its last whole block", run.command),
            },
        };
        let mut first = Progress::new(key, run.now_ms, nth);
        if let Some(earlier) = earlier.as_ref().filter(|e| !e.goes_on) {
            first.new_before = earlier.progress.new_before + earlier.progress.events.new;
        }
        let mut writer = job
            .store
            .import(number, &first.checkpoint())
            .await
            .map_err(|e| stopped(e.into()))?;
        // `earlier` has read the checkpoint of a run that goes on.
        let progress = serde_json::from_value(Value::Object(writer.checkpoint().clone()));
        let progress: Progress = progress.unwrap_or(first);
        let mut work = Work {
            run,
            number,
            rejects: Rejects::new(
                run.home.join(rejects_of(number, progress.nth)),
                progress.rejects,
            )
            .map_err(|e| stopped(Stop::Disk(e)))?,
            job: writer.job(),
            progress,
            admission: Admission::new(run.policy, run.max_event_size),
            told: Instant::now(),
            placeholder: None,
            aliases: false,
        };
        let done = work
            .all(&source, &mut writer, &mut session.pg, &found, said)
            .await;
        let report = done.map_err(stopped)?;
        writer.finish().await.map_err(|e| stopped(e.into()))?;
        said(Said::Done(&report));
        Ok(report)
    }

    /// Which of the two forms the path is, before anything of the installation is read.
    async fn source(&self, run: Run<'_>) -> Result<Source, Error> {
        let path = self.path.display();
        if !self.more.is_empty() {
            return Err(forms("import takes one path"));
        }
        let meta = match fs::metadata(&self.path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Err(forms(&format!("{path}: not found")));
            }
            Err(e) => return Err(unreadable(&self.path, &e)),
        };
        if meta.is_dir() {
            if fs::symlink_metadata(self.path.join(MANIFEST)).is_err() {
                return Err(forms(&format!("{path} is a folder with no {MANIFEST}")));
            }
            if self.source.is_some() {
                return Err(forms(&format!(
                    "{path} is a folder: its {MANIFEST} names its source, so it takes no --source"
                )));
            }
            return Export::open(&self.path, run.now_ms).map(|e| Source::Folder(Box::new(e)));
        }
        if !meta.is_file() {
            return Err(forms(&format!("{path} is no file and no folder")));
        }
        let Some(name) = &self.source else {
            return Err(forms(&format!("{path} is a file, and has no --source")));
        };
        if !registry::is_name(name) {
            return Err(Error::Refused {
                reason: format!("--source {name:?} is no name"),
                fix: "write 1 to 64 lower-case letters, digits, '.', '_' or '-', a letter or a digit first"
                    .to_owned(),
            });
        }
        let dump = Dump::open(&self.path).map_err(|e| unreadable(&self.path, &e))?;
        // A packed file whose text cannot be read is no dump either.
        if !dump.is_dump(run.max_event_size).await.unwrap_or(false) {
            return Err(forms(&format!(
                "the first line of {path} is no JSON object"
            )));
        }
        Ok(Source::File(dump, name.clone()))
    }

    fn what(&self, source: &Source, found: &registry::Found) -> What {
        match source {
            Source::Folder(export) => What::Folder {
                bytes: export.manifest.files.iter().map(|f| f.bytes).sum(),
                made_by: export.manifest.name().to_owned(),
                written_by: export.manifest.written_by.clone(),
                signed_by: export.manifest.signed_by(),
                events: export.events_rows(),
                sightings: export.rows("sightings"),
                undated: export.manifest.undated,
                relays: found.counts.clone(),
                conflicts: count(found.conflicts.len()),
                not_read: export.not_read(),
            },
            Source::File(dump, name) => What::File {
                name: self
                    .path
                    .file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
                bytes: dump.bytes,
                packed: dump.packed,
                source: name.clone(),
            },
        }
    }
}

/// The file of the reading `nth` of the run `number` below `folder`, with the end `end`.
fn file_of(folder: &str, number: NonZeroU16, nth: u32, end: &str) -> String {
    match nth {
        1 => format!("{folder}/{number}.{end}"),
        nth => format!("{folder}/{number}.{nth}.{end}"),
    }
}

fn rejects_of(number: NonZeroU16, nth: u32) -> String {
    file_of("rejects", number, nth, "jsonl")
}

/// The one text that names both forms (docs/spec/cli.md#import).
fn forms(why: &str) -> Error {
    Error::Refused {
        reason: format!(
            "{why}; import reads an export folder, or a file of signed events with its name"
        ),
        fix: format!(
            "bigbrotr import <folder>: a folder of bigbrotr export, with its {MANIFEST}\n\
             bigbrotr import <file> --source <name>: one NIP-01 event per line, plain or .zst"
        ),
    }
}

fn unreadable(path: &Path, e: &std::io::Error) -> Error {
    Error::Refused {
        reason: format!("cannot read {}: {e}", path.display()),
        fix: "give a path that this user can read".to_owned(),
    }
}

/// The newest run that read the source `key`.
async fn earlier(pg: &Client, key: &Key) -> Result<Option<Earlier>, Error> {
    let at = "read the earlier runs of an import";
    let row = pg
        .query_opt(
            "SELECT substring(name FROM '^import:([0-9]+)$')::integer, state = 'done', state = 'running', checkpoint::text \
             FROM job \
             WHERE name LIKE 'import:%' AND checkpoint -> 'source' ->> 'sha256' = $1 \
               AND checkpoint -> 'source' ->> 'name' = $2 ORDER BY id DESC LIMIT 1",
            &[&key.sha256, &key.name],
        )
        .await
        .map_err(pg_failed(at))?;
    let Some(row) = row else {
        return Ok(None);
    };
    let (run, done): (Option<i32>, bool) = (row.get(0), row.get(1));
    let progress = serde_json::from_str(row.get(3)).ok();
    // The checkpoint of a version that counted other things. Its number has the sightings that it wrote, so the source
    // gets no second one.
    let (Some(run), Some(progress)) = (run.and_then(|run| number(run.into())), progress) else {
        let run = run.unwrap_or_default();
        let prune = format!("bigbrotr prune --import {run}");
        return Err(match done {
            true => Error::Refused {
                reason: format!(
                    "import {run} brought this source to its end with another version of bigbrotr; its report is \
                     imports/{run}.json"
                ),
                fix: format!(
                    "nothing to do: the record has its events. To read the source once more: {prune} takes out what it \
                     wrote, then the import starts from the beginning"
                ),
            },
            false => Error::Refused {
                reason: format!(
                    "import {run} read a part of this source, and another version of bigbrotr wrote how far it came: \
                     this one cannot read that"
                ),
                fix: format!(
                    "{prune} takes out what it wrote, then the import starts from the beginning"
                ),
            },
        });
    };
    Ok(Some(Earlier {
        run,
        done,
        goes_on: row.get(2),
        progress,
    }))
}

async fn next_number(pg: &Client) -> Result<NonZeroU16, Error> {
    let row = pg
        .query_one("SELECT nextval('import_id')", &[])
        .await
        .map_err(pg_failed("take the number of an import"))?;
    number(row.get(0)).ok_or_else(|| Error::Failed {
        reason: "the sequence import_id gave no number of an import".to_owned(),
        fix: "bigbrotr doctor".to_owned(),
    })
}

fn number(n: i64) -> Option<NonZeroU16> {
    u16::try_from(n).ok().and_then(NonZeroU16::new)
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// The bytes that the rest of the source needs in the record, and in the tables beside it: an estimate from the size of
/// its packed files, because the record packs the same bytes.
fn need(source: &Source, done: u64) -> (u64, u64) {
    match source {
        Source::Folder(export) => {
            let left = steps(export).skip(usize::try_from(done).unwrap_or(usize::MAX));
            left.fold((0, 0), |(record, beside), step| match step {
                Step::Events(f) => (
                    record + f.bytes,
                    beside + f.rows.unwrap_or(0).saturating_mul(BESIDE_BYTES),
                ),
                Step::Sightings(f) => (record + f.bytes, beside),
                Step::Unseen(_) => (record, beside),
            })
        }
        Source::File(dump, _) => {
            let record = if dump.packed {
                dump.bytes
            } else {
                dump.bytes.saturating_sub(done) / PACKED
            };
            (record, record / RECORD_BYTES * BESIDE_BYTES)
        }
    }
}

/// What `policy` does not keep, for the plan: the rule alone, as no event is read yet; the result counts the events that
/// it met. `None`: it keeps all but the ephemeral kinds, which no installation stores.
fn lowered(policy: &KindPolicy) -> Option<String> {
    /// The most runs of kinds that a line names.
    const NAMED: usize = 12;
    let kinds = |of: fn(Level) -> bool| {
        let mut names: Vec<String> = policy
            .runs()
            .filter(|(run, level)| of(*level) && !EPHEMERAL.contains(run.start()))
            .map(|(run, _)| match run.into_inner() {
                (from, to) if from == to => from.to_string(),
                (from, to) => format!("{from}-{to}"),
            })
            .collect();
        let more = names.len().saturating_sub(NAMED);
        names.truncate(NAMED);
        let more = (more > 0).then(|| format!(" and {more} more"));
        (!names.is_empty()).then(|| format!("{}{}", names.join(", "), more.unwrap_or_default()))
    };
    let most = (0..=u16::MAX).find_map(|kind| policy.content_max(Kind(kind)));
    let parts = [
        kinds(|level| matches!(level, Level::Lean | Level::Meta))
            .map(|kinds| format!("no content of kinds {kinds}")),
        most.map(|most| {
            format!(
                "no content over {} bytes of a kind that people do not read (content_max)",
                thousands(most.into())
            )
        }),
        kinds(|level| level == Level::Skip).map(|kinds| format!("no event of kinds {kinds}")),
    ];
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    (!parts.is_empty()).then(|| format!("[collect.kinds] here keeps {}", parts.join("; ")))
}

/// The free bytes of the disk of the record; an error when `need` bytes would take it below the guard that stops
/// history (docs/spec/flow.md#disk).
async fn room(job: Job<'_>, need: u64) -> Result<u64, Error> {
    let volume = disk::volume(job.store).await?;
    let parts = disk::partitions(job.store).await?;
    let guard = disk::thresholds(job.disk_free_min.value(volume, &parts)).history;
    if volume.free < guard.saturating_add(need) {
        return Err(Error::Failed {
            reason: format!(
                "the import needs about {} and the disk has {} free, of which {} stay free \
                 (disk_free_min of [resources]); nothing was written",
                size(need),
                size(volume.free),
                size(guard)
            ),
            fix: "bigbrotr prune --before YYYY-MM frees space".to_owned(),
        });
    }
    Ok(volume.free)
}

/// One step of a folder, a file each, in the order in which an import reads them: every body before every sighting.
enum Step<'a> {
    Events(&'a FileEntry),
    Sightings(&'a FileEntry),
    /// The events of the file that have no sighting of this run or of collect by now.
    Unseen(&'a FileEntry),
}

fn steps(export: &Export) -> impl Iterator<Item = Step<'_>> {
    // A table with no row has one file with no row.
    let any = |file: &&FileEntry| file.rows != Some(0);
    let bodies = || export.bodies().filter(any);
    bodies()
        .map(Step::Events)
        .chain(export.files("sightings").filter(any).map(Step::Sightings))
        .chain(bodies().map(Step::Unseen))
}

/// An import after its plan.
struct Work<'s> {
    run: Run<'s>,
    number: NonZeroU16,
    /// The id of the `job` row of the run.
    job: i64,
    progress: Progress,
    rejects: Rejects,
    admission: Admission,
    /// The time of the last line of progress.
    told: Instant,
    /// The registry id of the placeholder relay, once it is entered.
    placeholder: Option<RelayId>,
    /// Whether the run brought an alias, once every address is in the registry.
    aliases: bool,
}

impl<'s> Work<'s> {
    /// Everything of the run but the end of its job row.
    async fn all(
        &mut self,
        source: &Source,
        writer: &mut ImportWriter,
        pg: &mut Client,
        found: &registry::Found,
        said: &mut dyn FnMut(Said<'_>),
    ) -> Result<Report, Stop> {
        match source {
            Source::Folder(export) => {
                self.row(source, None).await?;
                self.folder(export, writer, pg, found, said).await?;
            }
            Source::File(dump, name) => {
                let url = registry::placeholder_of(name);
                let relay = self.placeholder(pg, &url).await?;
                self.row(source, None).await?;
                self.file(dump, writer, relay, said).await?;
                said(Said::Counts);
                self.progress.sightings.written = self.in_record(&url).await?.0;
            }
        }
        self.aliases =
            registry::reload(self.run.job.store, pg, self.number, self.run.now_ms).await?;

        let ended_ms = bigbrotr_core::unix_ms(clock::now());
        self.row(source, Some(ended_ms)).await?;
        let Progress {
            events, sightings, ..
        } = self.progress.clone();
        let report = Report {
            format: ReportFormat::V1,
            ok: judged(&events, &sightings),
            import_id: self.number.get(),
            name: self.progress.source.name.clone(),
            sha256: self.progress.source.sha256.clone(),
            source: match source {
                Source::Folder(export) => export.manifest.source.clone(),
                Source::File(..) => None,
            },
            signed: matches!(source, Source::Folder(export) if export.manifest.signed),
            report: file_of("imports", self.number, self.progress.nth, "json"),
            started_ms: self.progress.started_ms,
            ended_ms,
            stop: may_stop(),
            rejects: (self.progress.rejects > 0)
                .then(|| rejects_of(self.number, self.progress.nth)),
            rejects_full: self.rejects.is_full(),
            events,
            sightings,
            not_read: match source {
                Source::Folder(export) => Some(export.not_read()),
                Source::File(..) => None,
            },
            relays: found.counts.clone(),
            conflicts: found.conflicts.clone(),
            manifest: match source {
                Source::Folder(export) => Some(ManifestRows {
                    events: export.events_rows(),
                    sightings: export.rows("sightings"),
                }),
                Source::File(..) => None,
            },
        };
        self.write_report(&report)?;
        self.progress.report = Some(report.clone());
        writer.note(&self.progress.checkpoint()).await?;
        Ok(report)
    }

    /// The report, whole or not there.
    fn write_report(&self, report: &Report) -> Result<(), Stop> {
        let path = self.run.home.join(&report.report);
        // Numbers and texts always serialize.
        let mut text = serde_json::to_vec_pretty(report).unwrap_or_default();
        text.push(b'\n');
        let part = path.with_extension("json.part");
        fs::write(&part, text).map_err(Stop::Disk)?;
        fs::rename(&part, &path).map_err(Stop::Disk)
    }

    async fn folder(
        &mut self,
        export: &Export,
        writer: &mut ImportWriter,
        pg: &mut Client,
        found: &registry::Found,
        said: &mut dyn FnMut(Said<'_>),
    ) -> Result<(), Stop> {
        let job = self.run.job;
        let open: HashSet<String> = export.open_urls(job).await?.into_iter().collect();
        let (addresses, new) = found.addresses();
        let (number, now_ms) = (self.number, self.run.now_ms);
        let mut entered = |done| {
            let done = addresses - new + count(done);
            if done < addresses {
                self.tell("relays", done, addresses, said);
            }
        };
        let relays = registry::enter(pg, number, found, &open, now_ms, &mut entered).await?;
        writer.brings(relays.relays());
        let placeholder = export.manifest.placeholder();
        self.tell("relays", addresses, addresses, said);
        let (mut read, mut seen, mut looked) = (0, 0, 0);
        for (n, step) in (1..).zip(steps(export)) {
            let todo = n > self.progress.done;
            match step {
                Step::Events(file) => {
                    read += file.rows.unwrap_or(0);
                    if todo {
                        self.events(export, writer, file, n, said).await?;
                    }
                    self.tell("events", read, export.events_rows(), said);
                }
                Step::Sightings(file) => {
                    seen += file.rows.unwrap_or(0);
                    if todo {
                        self.sightings(export, writer, (file, n), &relays, &placeholder, said)
                            .await?;
                    }
                    self.tell("sightings", seen, export.rows("sightings"), said);
                }
                Step::Unseen(file) => {
                    looked += file.rows.unwrap_or(0);
                    if todo {
                        self.unseen(export, writer, (file, n), pg, &placeholder, said)
                            .await?;
                    }
                    self.tell(NO_RELAY, looked, export.events_rows(), said);
                }
            }
        }
        said(Said::Counts);
        let (all, on_placeholder) = self.in_record(&placeholder).await?;
        let sightings = &mut self.progress.sightings;
        sightings.placeholder = on_placeholder.saturating_sub(self.progress.stated_on_placeholder);
        sightings.written = all - sightings.placeholder;
        if sightings.placeholder > 0 {
            // For the `imports` row of a run whose earlier process wrote them.
            self.placeholder(pg, &placeholder).await?;
        }
        Ok(())
    }

    async fn events(
        &mut self,
        export: &Export,
        writer: &mut ImportWriter,
        file: &FileEntry,
        n: u64,
        said: &mut dyn FnMut(Said<'_>),
    ) -> Result<(), Stop> {
        let turn = self.turn(writer).await?;
        let (block, tally) = export
            .events(self.run.job, file, &self.admission, &mut self.rejects)
            .await?;
        self.block(turn, block, n, said, |next, ack| {
            next.events.add(&tally, ack)
        })
        .await
    }

    async fn sightings(
        &mut self,
        export: &Export,
        writer: &mut ImportWriter,
        (file, n): (&FileEntry, u64),
        relays: &Entered,
        placeholder: &str,
        said: &mut dyn FnMut(Said<'_>),
    ) -> Result<(), Stop> {
        let turn = self.turn(writer).await?;
        let (block, rows) = export
            .sightings(self.run.job, file, relays, placeholder, &mut self.rejects)
            .await?;
        self.block(turn, block, n, said, |next, _| {
            next.sightings.add(&rows);
            next.stated_on_placeholder += rows.on_placeholder;
        })
        .await
    }

    /// A sighting on the placeholder relay for each event of `file` that this run and collect have none of: an
    /// installation that keeps no provenance exports such events, each event of the record has a sighting, and
    /// `prune --import` of another run must see that this one brought the event too
    /// (docs/spec/data.md#import-pseudo-relay).
    async fn unseen(
        &mut self,
        export: &Export,
        writer: &mut ImportWriter,
        (file, n): (&FileEntry, u64),
        pg: &Client,
        placeholder: &str,
        said: &mut dyn FnMut(Said<'_>),
    ) -> Result<(), Stop> {
        let turn = self.turn(writer).await?;
        let events = export.unseen(self.run.job, file, self.number).await?;
        let mut block = Block::default();
        if !events.is_empty() {
            let relay = self.placeholder(pg, placeholder).await?;
            for e in events {
                let at = self.progress.started_ms;
                block.push_sighting(placeholder_sighting(e.key, e.created_at, e.kind, relay, at));
            }
        }
        self.block(turn, block, n, said, |_, _| {}).await
    }

    async fn file(
        &mut self,
        dump: &Dump,
        writer: &mut ImportWriter,
        relay: RelayId,
        said: &mut dyn FnMut(Said<'_>),
    ) -> Result<(), Stop> {
        let mut lines = dump
            .lines(self.progress.done, self.admission.max_event_size())
            .await
            .map_err(Stop::Disk)?;
        loop {
            let turn = self.turn(writer).await?;
            let block = lines
                .block(
                    &self.admission,
                    relay,
                    self.progress.started_ms,
                    self.progress.events.read,
                    &mut self.rejects,
                )
                .await?;
            let Some((block, tally)) = block else { break };
            self.block(turn, block, lines.at, said, |next, ack| {
                next.events.add(&tally, ack);
            })
            .await?;
            if self.told.elapsed() >= PROGRESS {
                self.told = Instant::now();
                said(Said::Progress {
                    phase: "events",
                    done: self.progress.events.read,
                    of: None,
                });
            }
        }
        said(Said::Progress {
            phase: "events",
            done: self.progress.events.read,
            of: None,
        });
        Ok(())
    }

    /// The sightings of the run that the record holds, and those of them on the placeholder relay `url`. The blocks cannot
    /// give the sums: a sighting that comes again in a later block, or in a run before, is there already.
    async fn in_record(&self, url: &str) -> Result<(u64, u64), Stop> {
        let params = [("src", self.number.get().into()), ("url", url.into())];
        let sql = include_str!("sql/in_record.sql");
        let rows = run::rows(self.run.job, sql, &params, "import.sightings").await?;
        Ok(rows.first().copied().unwrap_or_default())
    }

    /// The turn of the next block, with the go-ahead of the governor. The load of the block is inside it: a file of
    /// sightings is read beside the events of the record, and no prune may take one of them before the write. The wait for
    /// the go-ahead has no bound under a disk guard: each try is a turn of its own, so the run gives way to each prune,
    /// which is the way out of a full disk (docs/spec/flow.md#disk). What a prune removed by name is read inside the turn
    /// too, so the block brings none of it back (docs/spec/data.md#stays-removed).
    async fn turn<'w>(&mut self, writer: &'w mut ImportWriter) -> Result<Turn<'w>, Stop> {
        let job = self.run.job;
        let mut turn = writer.turn().await?;
        while governor::go_ahead(job.store, job.disk_free_min).await != Bulk::MayStart {
            turn = turn.later(run::GO_AHEAD_POLL).await?;
        }
        self.admission.leaves_out(job.store.removed().await?);
        Ok(turn)
    }

    /// Writes `block` in its `turn` with the checkpoint after it: `done`, and the counts that `add` takes from what was
    /// written.
    async fn block(
        &mut self,
        turn: Turn<'_>,
        block: Block,
        done: u64,
        said: &mut dyn FnMut(Said<'_>),
        add: impl FnOnce(&mut Progress, &BlockAck),
    ) -> Result<(), Stop> {
        let mut next = self.progress.clone();
        next.done = done;
        next.rejects = self.rejects.sync()?;
        let _whole = self.run.writing.0.lock().await;
        let checkpoint = |ack: &BlockAck| {
            add(&mut next, ack);
            next.checkpoint()
        };
        let told = &mut self.told;
        let waits = |since: SystemTime| {
            let waited = clock::now().duration_since(since);
            if waited.is_ok_and(|waited| waited >= PROGRESS) && told.elapsed() >= PROGRESS {
                *told = Instant::now();
                said(Said::WaitsForDisk(since));
            }
        };
        Box::pin(turn.block(block, checkpoint, waits)).await?;
        self.progress = next;
        Ok(())
    }

    async fn placeholder(&mut self, pg: &Client, url: &str) -> Result<RelayId, Stop> {
        let relay = match self.placeholder {
            Some(relay) => relay,
            None => registry::enter_placeholder(pg, self.number, url, self.run.now_ms).await?,
        };
        self.placeholder = Some(relay);
        Ok(relay)
    }

    fn tell(&mut self, phase: &'static str, done: u64, of: u64, said: &mut dyn FnMut(Said<'_>)) {
        if done == of || self.told.elapsed() >= PROGRESS {
            self.told = Instant::now();
            said(Said::Progress {
                phase,
                done,
                of: Some(of),
            });
        }
    }

    /// The `imports` row of the run: with `ended` 0 and no count while it runs, so a sighting that is there names its
    /// source, and at the end the row that takes its place. Each has the kinds at `meta` that the row before it names,
    /// of an earlier process too: a new run has none, and the writer adds them.
    async fn row(&self, source: &Source, ended_ms: Option<i64>) -> Result<(), Stop> {
        const KIND: &str = "import.row";
        let progress = &self.progress;
        let (format, alias_map) = match source {
            Source::Folder(export) if self.aliases => (
                "export",
                format!("{}:canon-{}", progress.source.name, export.manifest.canon),
            ),
            Source::Folder(_) => ("export", String::new()),
            Source::File(..) => ("jsonl", String::new()),
        };
        let count = |n: u64| if ended_ms.is_some() { n } else { 0 };
        let params: [(&str, Value); 12] = [
            ("id", self.number.get().into()),
            ("job", self.job.into()),
            ("source", progress.source.name.as_str().into()),
            ("format", format.into()),
            ("relay", self.placeholder.map_or(0, |r| r.0).into()),
            ("alias_map", alias_map.into()),
            ("started", progress.started_ms.into()),
            ("ended", ended_ms.unwrap_or(0).into()),
            (
                "events",
                count(progress.events.new + progress.events.known).into(),
            ),
            (
                "sightings",
                count(progress.sightings.written + progress.sightings.placeholder).into(),
            ),
            (
                "not_verifiable",
                count(progress.events.not_verifiable).into(),
            ),
            ("rejected", count(progress.events.rejected).into()),
        ];
        let sql = "INSERT INTO imports SELECT {id:UInt16}, {job:UInt64}, {source:String}, {format:String}, \
                   {relay:UInt32}, {alias_map:String}, fromUnixTimestamp64Milli({started:Int64}), \
                   fromUnixTimestamp64Milli({ended:Int64}), {events:UInt64}, {sightings:UInt64}, \
                   {not_verifiable:UInt64}, {rejected:UInt64}, \
                   arrayFlatten((SELECT groupArray(meta_kinds) FROM imports FINAL WHERE id = {id:UInt16}))";
        let query = self
            .run
            .job
            .store
            .job_query(sql, KIND)
            .map_err(crate::Error::from)?;
        let query = params
            .iter()
            .fold(query, |query, (name, value)| query.param(name, value));
        query
            .execute()
            .await
            .map_err(|e| Stop::Job(run::failed(KIND)(e)))
    }
}

/// The name of a file on its line: one line of at most `NAME` characters, cut at its end.
fn file_name(name: &str) -> String {
    const NAME: usize = 46;
    let shown = |c: char| if c.is_control() { '?' } else { c };
    if name.chars().count() <= NAME {
        return name.chars().map(shown).collect();
    }
    let cut = name.chars().take(NAME - 1).map(shown);
    cut.chain(['…']).collect()
}

impl fmt::Display for Said<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Said::Waits => writeln!(
                f,
                "waits     collect needs the machine: import starts when it can"
            ),
            Said::Reads { bytes } => match bytes {
                ..READS => Ok(()),
                _ => writeln!(f, "reads     {} once, against its sums", size(*bytes)),
            },
            Said::Plan(plan) => plan.fmt(f),
            Said::Progress {
                phase: NO_RELAY,
                done,
                of: Some(of),
            } if of == done => {
                writeln!(f, "{NO_RELAY:<9} {} looked at", counted(*done, "event"))
            }
            Said::Counts => writeln!(f, "counts    the sightings of this import"),
            Said::Progress { phase, done, of } => match of {
                Some(of) if of == done => {
                    writeln!(f, "{phase:<9} {}", counted(*done, "row"))
                }
                Some(of) => writeln!(
                    f,
                    "{phase:<9} {} / {} · {} %",
                    thousands(*done),
                    thousands(*of),
                    u128::from(*done) * 100 / u128::from(*of).max(1)
                ),
                None => writeln!(f, "{phase:<9} {}", counted(*done, "line")),
            },
            Said::WaitsForDisk(since) => writeln!(
                f,
                "waits     for the disk of ClickHouse since {}",
                at_second(unix_ms(*since))
            ),
            Said::Stops => writeln!(
                f,
                "stops     after the block that it writes now; Ctrl-C again: at once"
            ),
            Said::NothingToDo(report) => f.write_str(&report.nothing_to_do()),
            Said::Done(report) => report.fmt(f),
        }
    }
}

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let n = self.import_id;
        match &self.what {
            What::Folder {
                bytes,
                made_by,
                written_by,
                signed_by,
                events,
                sightings,
                undated,
                relays,
                conflicts,
                not_read,
            } => {
                let urls = relays.new + relays.known;
                writeln!(
                    f,
                    "source    export folder · {} · {MANIFEST} ✓",
                    size(*bytes)
                )?;
                writeln!(f, "          from {made_by}")?;
                if let Some(version) = written_by {
                    writeln!(f, "          written by bigbrotr {version}")?;
                }
                match signed_by {
                    Some(npub) => writeln!(f, "          signed ✓ by the key\n          {npub}")?,
                    None => writeln!(f, "          not signed: nothing proves who made it")?,
                }
                writeln!(
                    f,
                    "          events {} · sightings {} · relay URLs {}",
                    thousands(*events),
                    thousands(*sightings),
                    thousands(urls + relays.refused + relays.replaced)
                )?;
                if *undated {
                    writeln!(
                        f,
                        "          ! no sighting comes in: an older version wrote them without\n          \
                         the created_at of the event"
                    )?;
                }
                writeln!(
                    f,
                    "import    number {n} · every row gets src = {n} · shown as imported, never\n          as local"
                )?;
                writeln!(
                    f,
                    "relays    {} through the URL rules:\n          {} new here, {} known here",
                    counted(urls, "URL"),
                    thousands(relays.new),
                    thousands(relays.known)
                )?;
                if relays.refused > 0 {
                    writeln!(
                        f,
                        "          {} that the rules refuse: its sightings are left out",
                        counted(relays.refused, "URL")
                    )?;
                }
                if relays.replaced > 0 {
                    writeln!(
                        f,
                        "          {} with a hidden path (/…): no relay, so the sightings\n          there stay in the folder",
                        counted(relays.replaced, "URL")
                    )?;
                }
                if *conflicts > 0 {
                    writeln!(
                        f,
                        "          {}: the registry here wins, the report lists them",
                        counted(*conflicts, "conflict")
                    )?;
                }
                writeln!(
                    f,
                    "checks    every full event: id computed again, signature verified\n          \
                     failures go to rejects/\n          \
                     lean and meta rows: imported as the source states them,\n          \
                     counted as not verifiable"
                )?;
                if let Some(text) = not_read.words() {
                    f.write_str(&labelled("stays", TEXT, &text))?;
                }
            }
            What::File {
                name,
                bytes,
                packed,
                source,
            } => {
                writeln!(
                    f,
                    "source    {} · {}{}\n          one NIP-01 event per line",
                    file_name(name),
                    size(*bytes),
                    if *packed { " compressed" } else { "" }
                )?;
                writeln!(
                    f,
                    "import    number {n} · sightings go to {}\n          \
                     (network import), method import, src = {n}",
                    registry::placeholder_of(source)
                )?;
                writeln!(
                    f,
                    "checks    every event: id computed again, signature verified\n          \
                     failures go to rejects/"
                )?;
            }
        }
        if let Some(text) = &self.lowered {
            f.write_str(&labelled("levels", TEXT, text))?;
        }
        if self.read > 0 {
            writeln!(
                f,
                "          goes on: {} read before",
                counted(self.read, "event")
            )?;
        }
        writeln!(
            f,
            "pace      starts only when governor credit is high;\n          live collection is never slowed"
        )?;
        writeln!(
            f,
            "disk      needs about {} in ClickHouse · free {}\n          \
             (estimate: record {}, indexes and statistics {})",
            size(self.record + self.beside),
            size(self.free),
            size(self.record),
            size(self.beside)
        )?;
        f.write_str(&stop(&self.stop))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::future::{pending, ready};

    use bigbrotr_core::policy::Selector;

    use super::{Kind, KindPolicy, Level, Writing, interrupt, lowered};

    // Property: the plan names each rule here that keeps less than an event has, and only the kinds that it is of: the
    // articles of 30023 keep a content of any size beside `content_max`. Nothing to say, no line. Source of truth: the
    // rules written here, and docs/spec/config.md#content-max.
    #[test]
    fn the_plan_says_what_is_not_kept() {
        let of = |kind| Selector::Kind(Kind(kind));
        let rules = [(of(4), Level::Meta), (of(30078), Level::Skip)];
        let policy = KindPolicy::new(&rules, Level::Full).unwrap();
        let policy = policy.with_content_max(Some(16_384));
        assert_eq!(policy.content_max(Kind(30023)), None);
        assert_eq!(
            lowered(&policy).unwrap(),
            "[collect.kinds] here keeps no content of kinds 4; no content over 16,384 bytes of a kind that people do \
             not read (content_max); no event of kinds 30078"
        );
        assert_eq!(lowered(&KindPolicy::all(Level::Full)), None);
    }

    // Property: a stop with no block in flight ends at once; with one it says so and ends when the block does, or at the
    // second stop. Source of truth: the lock that the test holds as the block.
    #[tokio::test]
    async fn a_stop_waits_for_the_block() {
        let writing = Writing::default();
        let mut said = 0;
        writing.stop(ready(()), || said += 1, pending()).await;
        assert_eq!(said, 0);

        let block = writing.0.lock().await;
        let turns = async {
            for _ in 0..9 {
                tokio::task::yield_now().await;
            }
        };
        let stop = writing.stop(ready(()), || said += 1, pending());
        assert_eq!(interrupt::until(turns, stop).await, None);
        writing.stop(ready(()), || said += 1, ready(())).await;
        let end = async {
            tokio::task::yield_now().await;
            drop(block);
        };
        let stop = writing.stop(ready(()), || said += 1, pending());
        tokio::join!(stop, end);
        assert_eq!(said, 3);
    }
}
