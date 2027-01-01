//! `bigbrotr import` (docs/spec/cli.md#import): files of signed events enter the record as those of a relay do, by the
//! same admission and the writer of an import beside a running collect. A file is a source beside a relay,
//! `import:<name>`, and every copy that it brings says so.
//!
//! A thread reads and checks the next block while this one is written, so at most three blocks are in memory, whatever
//! the size of a file. The place in each file is written in the transaction that makes a block count
//! (`store::writer::ImportWriter`): the same command goes on behind the last whole block.

mod lines;

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use bigbrotr_core::doc::ProblemType;
use bigbrotr_core::permit::Pool;
use bigbrotr_core::verify::Reject;
use bigbrotr_core::{Access, Method, RelayId, clock, num, shell_word};
use bigbrotr_pages::say;
use bigbrotr_store::disk::{self, DiskFreeMin};
use bigbrotr_store::governor::{self, Bulk};
use bigbrotr_store::writer::{Block, BlockAck, Brought, Checkpoint, ImportWriter, PresenceChange};
use bigbrotr_store::{Error, Store, interrupt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};

use self::lines::{Admission, Batch, Input, Mark};
use crate::cli::{Class, Failure, Global, Out};
use crate::login::User;

/// A line of progress comes so often.
const PROGRESS: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_secs(1);
/// The file of the refused lines ends here: a small packed file can hold a billion wrong lines, and the disk is that of
/// the engines.
const REJECTS_FULL: u64 = 1_000_000_000;

#[derive(clap::Args, Clone, Debug)]
pub(crate) struct ImportArgs {
    /// A file of signed events, one on a line (plain or .zst), a folder of such files, or - for standard input
    pub(crate) path: PathBuf,
    /// The name of the import; default: that of the file. One name is one import: its next files join the first
    #[arg(long)]
    pub(crate) name: Option<String>,
    /// Read again what this import has read: only what is missing is written
    #[arg(long)]
    pub(crate) again: bool,
}

/// `bigbrotr.import/1`: what an import has brought, from its first file on.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct ImportDoc {
    pub(crate) format: ImportFormat,
    /// No line was wrong. One that is larger than this installation takes is no fault of the file.
    pub(crate) ok: bool,
    /// Its number: `import_id` of its copies.
    pub(crate) import_id: u16,
    pub(crate) name: String,
    /// The files that this command read now; the others it had read before.
    pub(crate) files_read: u64,
    pub(crate) files: u64,
    #[serde(flatten)]
    pub(crate) counts: Counts,
    /// The file with the refused lines, each with its reason; `null` when none was refused.
    pub(crate) rejects: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) enum ImportFormat {
    #[serde(rename = "bigbrotr.import/1")]
    V1,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub(crate) struct Counts {
    /// The lines that were read; an empty one is none.
    pub(crate) lines: u64,
    /// The events that the record did not have.
    pub(crate) new: u64,
    /// Those that it had.
    pub(crate) known: u64,
    /// Those that this installation does not keep: of a kind that `[collect.kinds]` leaves out, or removed by a person.
    pub(crate) not_kept: u64,
    /// The lines that are no right event, by reason.
    pub(crate) refused: BTreeMap<String, u64>,
    /// The copies on relays that the lines name. They stand in the record as the word of this import.
    pub(crate) on_relays: u64,
    /// The relays that lines name and that are left out: no URL of a relay, or a time that cannot be.
    pub(crate) no_relay: u64,
    /// The rows of `copy_changes` that were written.
    pub(crate) copies: u64,
}

impl Counts {
    fn refused(&self) -> u64 {
        self.refused.values().sum()
    }

    fn ok(&self) -> bool {
        self.refused.keys().all(|why| why == "too_large")
    }
}

pub(crate) fn command(args: &ImportArgs, global: &Global, out: &Out) -> u8 {
    let inputs = match lines::inputs(&args.path) {
        Ok(inputs) => inputs,
        Err(failure) => return failure.print(out),
    };
    let name = match args.name.clone().or_else(|| name_of(&args.path)) {
        Some(name) if is_name(&name) => name,
        given => return no_name(args, given).print(out),
    };
    let without = "import does not start: it needs [collect] and disk_free_min of [resources]";
    let (config, _) = match crate::checked_file(global, out, without) {
        Ok(file) => file,
        Err(code) => return code,
    };
    let admission = Admission {
        policy: Arc::new(config.kinds.policy().clone()),
        max_event_size: u32::try_from(config.max_event_size).unwrap_or(u32::MAX),
        pool: Pool::new(u64::MAX, 0, 0),
        now_ms: clock::now_ms(),
    };
    let disk_free_min = config.disk_free_min.of_store();
    let keep = config.rule(crate::date::today());
    let done = crate::with_store(User::Admin, out, async |store| {
        let folder = crate::machine::disk_folder();
        let store = store.with_disk(folder.as_deref()).await;
        let store = store.map_err(|e| Failure::store(&e))?;
        let taken = crate::keep::take(&store, &keep).await;
        taken.map_err(|e| Failure::store(&e))?;
        let (stop, stops) = watch::channel(false);
        let work = Box::pin(Work::run(
            &store,
            disk_free_min,
            (args, &name),
            inputs,
            admission,
            stops,
            out,
        ));
        let asked = async {
            interrupt::ctrl_c().await;
            stop.send_replace(true);
            out.step(|_| {
                "stops after the block that it writes; Ctrl-C again: at once\n".to_owned()
            });
            interrupt::ctrl_c().await;
        };
        match interrupt::until(asked, work).await {
            Some(done) => done,
            None => Err(stopped(args)),
        }
    });
    match done {
        Ok(doc) => match out.document(&doc, |_| doc.text()) {
            0 if !doc.ok => 3,
            code => code,
        },
        Err(code) => code,
    }
}

/// An import that reads.
struct Work<'a> {
    store: &'a Store,
    disk_free_min: DiskFreeMin,
    admission: Admission,
    writer: ImportWriter,
    counts: Counts,
    rejects: Rejects,
    stop: watch::Receiver<bool>,
    args: &'a ImportArgs,
    screen: Screen<'a>,
}

impl<'a> Work<'a> {
    async fn run(
        store: &'a Store,
        disk_free_min: DiskFreeMin,
        (args, name): (&'a ImportArgs, &str),
        inputs: Vec<Input>,
        admission: Admission,
        stop: watch::Receiver<bool>,
        out: &'a Out,
    ) -> Result<ImportDoc, Failure> {
        let store_failed = |e| Failure::store(&e);
        let files = count(inputs.len());
        let earlier = store.import_of(name).await.map_err(store_failed)?;
        let before = (earlier.as_ref())
            .filter(|earlier| !(args.again && earlier.is_done))
            .map(|earlier| earlier.checkpoint.clone())
            .unwrap_or_default();
        let left: Vec<(Input, Mark)> = inputs
            .into_iter()
            .map(|input| (mark_of(&before, &input), input))
            .filter(|(mark, _)| !mark.whole)
            .map(|(mark, input)| (input, mark))
            .collect();
        let doc = |run: u16, files_read, counts: Counts, rejects: &Rejects| ImportDoc {
            format: ImportFormat::V1,
            ok: counts.ok(),
            import_id: run,
            name: name.to_owned(),
            files_read,
            files,
            rejects: (rejects.length > 0).then(|| rejects.path.display().to_string()),
            counts,
        };
        if let Some(earlier) =
            (earlier.as_ref()).filter(|earlier| earlier.is_done && left.is_empty())
        {
            let run = earlier.run.get();
            let rejects = Rejects::new(run, of(&before, "rejects"));
            return Ok(doc(run, 0, of(&before, "counts"), &rejects));
        }
        let need = left.iter().map(|(input, mark)| input.needs(mark)).sum();
        let missing = disk::missing(store, disk_free_min, need).await;
        if let Some(missing) = missing.map_err(store_failed)? {
            return Err(no_room(need, missing));
        }
        if governor::go_ahead(store, disk_free_min).await != Bulk::MayStart {
            out.step(|_| "waits: collecting needs the machine now\n".to_owned());
        }
        if earlier.is_some_and(|earlier| !earlier.is_done) {
            out.step(|_| "goes on: first it makes whole the block that the stop cut\n".to_owned());
        }
        let writer = store.import_named(name, args.again).await;
        let writer = writer.map_err(store_failed)?;
        let run = writer.run().get();
        let mut rejects = Rejects::new(run, of(&before, "rejects"));
        rejects.cut().map_err(|e| rejects.broken(&e))?;
        let bytes: u64 = left.iter().map(|(input, _)| input.bytes).sum();
        out.step(|_| {
            format!(
                "import {run}: {name}, {}, {}\n\
                 each event is checked, its id and its signature; Ctrl-C stops, the same command goes on\n",
                say::many(count(left.len()), "file", "files"),
                say::size(bytes),
            )
        });
        let mut work = Work {
            store,
            disk_free_min,
            admission,
            writer,
            counts: of(&before, "counts"),
            rejects,
            stop,
            args,
            screen: Screen::new(out, bytes),
        };
        let files_read = count(left.len());
        for (input, mark) in left {
            work.file(input, mark).await?;
        }
        let Work {
            mut writer,
            counts,
            rejects,
            ..
        } = work;
        let brought = Brought {
            events: counts.new + counts.known,
            copies: counts.copies,
            rejected: counts.refused(),
        };
        writer.brought(brought).await.map_err(store_failed)?;
        writer.finish().await.map_err(store_failed)?;
        Ok(doc(run, files_read, counts, &rejects))
    }

    /// Reads one file from `mark` to its end.
    async fn file(&mut self, input: Input, mark: Mark) -> Result<(), Failure> {
        let (sender, mut batches) = mpsc::channel(1);
        let raw = self.screen.raw.clone();
        let base = raw.load(Ordering::Relaxed);
        let (admission, name, bytes) = (self.admission.clone(), input.name.clone(), input.bytes);
        // It ends with the channel: when the file ends, or when this future is dropped.
        let reader =
            std::thread::spawn(move || lines::read(&input, mark, &admission, (raw, base), &sender));
        while let Some(batch) = batches.recv().await {
            self.block(&name, batch).await?;
        }
        match reader.join() {
            Ok(read) => read.map_err(|e| broken(format!("cannot read on in {name}"), &e))?,
            Err(_) => {
                let why = "the thread that checks the events ended early".to_owned();
                return Err(Failure::internal(
                    "the import is not complete".to_owned(),
                    why,
                ));
            }
        }
        self.screen.raw.store(base + bytes, Ordering::Relaxed);
        Ok(())
    }

    /// Writes one block, and with it the place behind it. The wait for the governor has no bound under a disk guard: each
    /// try is a turn of its own, so the import gives way to each removal, which is the way out of a full disk.
    async fn block(&mut self, file: &str, batch: Batch) -> Result<(), Failure> {
        let store_failed = |e: Error| Failure::store(&e);
        let (store, disk_free_min, screen) = (self.store, self.disk_free_min, &self.screen);
        let writer = &mut self.writer;
        let turn = async {
            let mut turn = writer.turn().await?;
            loop {
                let bulk = governor::go_ahead(store, disk_free_min).await;
                if bulk == Bulk::MayStart {
                    return Ok(turn);
                }
                screen.waits_for_its_turn(bulk);
                turn = turn.later(POLL).await?;
            }
        };
        // Until its turn nothing of the block is written, so a stop waits for no removal and for no room.
        let mut turn = tokio::select! {
            biased;
            _ = self.stop.wait_for(|stop| *stop) => return Err(stopped(self.args)),
            turn = turn => turn.map_err(store_failed)?,
        };
        let (mut block, mut counts) = (Block::default(), self.counts.clone());
        let mut admitted = 0;
        let own = turn.own();
        let named = (batch.rows.iter())
            .filter_map(|row| row.of.as_ref().ok())
            .flat_map(|right| right.seen.iter().map(|seen| &*seen.relay));
        let relays = turn.relays(named).await.map_err(store_failed)?;
        for row in &batch.rows {
            counts.lines += 1;
            let right = match &row.of {
                Ok(right) => right,
                Err((Reject::Skipped { .. }, _)) => {
                    counts.not_kept += 1;
                    continue;
                }
                Err((why, raw)) => {
                    *counts.refused.entry(why.reason().to_owned()).or_default() += 1;
                    let written = self.rejects.line(file, row.line, why.reason(), raw);
                    written.map_err(|e| self.rejects.broken(&e))?;
                    continue;
                }
            };
            let e = right.event.event();
            admitted += 1;
            counts.no_relay += right.no_relay;
            block.push_body(&right.event);
            let mut copy = |relay: RelayId, seq, noticed_ms| {
                let change = PresenceChange {
                    created_at: e.created_at,
                    id: e.id,
                    kind: e.kind,
                    pubkey: Some(e.pubkey),
                    seq,
                    method: Method::Import,
                    noticed_ms,
                };
                block.push_change(change, relay, Access::Anon);
            };
            copy(own, 0, self.admission.now_ms);
            for seen in &right.seen {
                let Some(relay) = relays.get(&*seen.relay) else {
                    continue;
                };
                copy(*relay, 0, seen.first_ms);
                // The last time is a change of its own: its maker found the event there again.
                if seen.last_ms > seen.first_ms {
                    copy(*relay, 2, seen.last_ms);
                }
            }
        }
        let length = self.rejects.sync();
        let length = length.map_err(|e| self.rejects.broken(&e))?;
        let mut next = counts.clone();
        let checkpoint = |ack: &BlockAck| {
            next.new += ack.new;
            next.known += admitted - ack.new - ack.removed;
            next.not_kept += ack.removed;
            next.on_relays += ack.on_relays;
            next.copies += ack.copies;
            Checkpoint::from_iter([
                ("counts".to_owned(), json(&next)),
                ("ok".to_owned(), next.ok().into()),
                ("rejects".to_owned(), length.into()),
                (file_key(file), json(&batch.mark)),
            ])
        };
        let screen = &self.screen;
        let waits = |since| screen.waits_for_disk(since);
        let ack = Box::pin(turn.block(block, checkpoint, waits)).await;
        ack.map_err(store_failed)?;
        self.counts = next;
        self.screen.progress(&self.counts);
        Ok(())
    }
}

/// The name of an import from that of its file or folder: `Nostr 2024.jsonl.zst` is `nostr-2024`.
fn name_of(path: &Path) -> Option<String> {
    let path = path.canonicalize().ok()?;
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    let name = lines::stem(&name).unwrap_or(&name);
    let word = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "._".contains(c);
    let name: String = name
        .chars()
        .map(|c| if word(c) { c } else { '-' })
        .collect();
    let name: String = name
        .trim_start_matches(['-', '.', '_'])
        .chars()
        .take(64)
        .collect();
    Some(name)
}

/// Whether `name` can name an import: it is in a URL of the registry and in each text that says where a copy came from.
fn is_name(name: &str) -> bool {
    let word = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    (1..=64).contains(&name.len())
        && name.bytes().next().is_some_and(word)
        && name.bytes().all(|b| word(b) || b"._-".contains(&b))
}

/// The part `key` of a checkpoint; what it cannot read starts anew.
fn of<T: Default + serde::de::DeserializeOwned>(checkpoint: &Checkpoint, key: &str) -> T {
    let value = checkpoint.get(key).cloned().unwrap_or_default();
    serde_json::from_value(value).unwrap_or_default()
}

fn file_key(name: &str) -> String {
    format!("file:{name}")
}

/// How far `input` was read: nothing of another file with its name.
fn mark_of(checkpoint: &Checkpoint, input: &Input) -> Mark {
    let mark: Mark = of(checkpoint, &file_key(&input.name));
    if input.path.is_some() && mark.key == input.key {
        return mark;
    }
    Mark {
        key: input.key.clone(),
        ..Mark::default()
    }
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

fn json(value: &impl Serialize) -> serde_json::Value {
    // Texts and numbers always serialize.
    serde_json::to_value(value).unwrap_or_default()
}

/// The refused lines, in `rejects/<N>.jsonl` below the folder of the installation: the one place outside the record that
/// holds bytes of an event.
struct Rejects {
    path: PathBuf,
    length: u64,
    file: Option<io::BufWriter<File>>,
}

impl Rejects {
    /// `length`: the bytes of it that the acknowledged blocks wrote.
    fn new(run: u16, length: u64) -> Rejects {
        Rejects {
            path: PathBuf::from(format!("rejects/{run}.jsonl")),
            length,
            file: None,
        }
    }

    fn broken(&self, e: &io::Error) -> Failure {
        let path = self.path.display();
        broken(format!("cannot write the refused lines to {path}"), e)
    }

    /// Takes off what a block wrote that is read again.
    fn cut(&mut self) -> io::Result<()> {
        match OpenOptions::new().write(true).open(&self.path) {
            Ok(file) => {
                self.length = self.length.min(file.metadata()?.len());
                file.set_len(self.length)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.length = 0;
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    fn line(&mut self, file: &str, line: u64, reason: &str, raw: &[u8]) -> io::Result<()> {
        if self.length >= REJECTS_FULL {
            return Ok(());
        }
        let raw = Some(raw).filter(|raw| !raw.is_empty());
        let row = serde_json::json!({
            "file": file, "line": line, "reason": reason, "raw": raw.and_then(|raw| std::str::from_utf8(raw).ok()),
        });
        let text = format!("{row}\n");
        if self.file.is_none() {
            fs::create_dir_all("rejects")?;
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            self.file = Some(io::BufWriter::new(file));
        }
        if let Some(file) = &mut self.file {
            file.write_all(text.as_bytes())?;
        }
        self.length += count(text.len());
        Ok(())
    }

    /// Puts it on the disk before the block that it belongs to; gives its length.
    fn sync(&mut self) -> io::Result<u64> {
        if let Some(file) = &mut self.file {
            file.flush()?;
            file.get_ref().sync_data()?;
        }
        Ok(self.length)
    }
}

/// What a person sees while the import runs.
struct Screen<'a> {
    out: &'a Out,
    bytes: u64,
    /// The bytes of the files that were read, those of the files before this one with them.
    raw: Arc<AtomicU64>,
    /// The events of this process so far, and the bytes at its first block.
    told: std::cell::Cell<Instant>,
    from: std::cell::Cell<Option<(Instant, u64, u64)>>,
}

impl<'a> Screen<'a> {
    fn new(out: &'a Out, bytes: u64) -> Screen<'a> {
        Screen {
            out,
            bytes,
            raw: Arc::default(),
            told: Instant::now().into(),
            from: None.into(),
        }
    }

    fn is_time(&self) -> bool {
        let is_time = self.told.get().elapsed() >= PROGRESS;
        if is_time {
            self.told.set(Instant::now());
        }
        is_time
    }

    fn progress(&self, counts: &Counts) {
        let raw = self.raw.load(Ordering::Relaxed).min(self.bytes);
        // The first block had the whole wait before it, and maybe the way back to its place in a packed file.
        let Some((from, lines, bytes)) = self.from.get() else {
            return self.from.set(Some((Instant::now(), counts.lines, raw)));
        };
        if !self.is_time() {
            return;
        }
        let seconds = from.elapsed().as_secs_f64().max(0.001);
        let speed = num::whole(num::float(counts.lines - lines) / seconds);
        let pace = num::float(raw.saturating_sub(bytes)) / seconds;
        let left = num::float(self.bytes.saturating_sub(raw)) / pace.max(1.0);
        let mut line = match self.bytes {
            0 => String::new(),
            all => format!("{:>7}  ", say::share(num::float(raw) / num::float(all))),
        };
        line += &format!(
            "{} events, {} new, {} a second",
            say::count(counts.lines),
            say::count(counts.new),
            say::count(speed)
        );
        if self.bytes > 0 && pace > 0.0 {
            line += &format!(", {} left", say::span(num::whole(left * 1000.0)));
        }
        self.out.step(|_| line + "\n");
    }

    /// The governor gives no go-ahead: what collects comes first.
    fn waits_for_its_turn(&self, bulk: Bulk) {
        if self.is_time() {
            let why = match bulk {
                Bulk::Stop | Bulk::Days => "the disk has less free than disk_free_min keeps",
                Bulk::Pause | Bulk::MayStart => "collecting or the merges of ClickHouse are late, and come first",
            };
            self.out.step(|_| format!("waits: {why}\n"));
        }
    }

    /// The disk of ClickHouse has not taken a block since then: it hangs, or it refuses, and the block goes out again.
    fn waits_for_disk(&self, since: SystemTime) {
        let waited = clock::now().duration_since(since).unwrap_or_default();
        if waited >= PROGRESS && self.is_time() {
            let waited = num::whole(waited.as_secs_f64() * 1000.0);
            let line = format!(
                "waits for the disk of ClickHouse since {}\n",
                say::span(waited)
            );
            self.out.step(|_| line);
        }
    }
}

impl ImportDoc {
    fn text(&self) -> String {
        let c = &self.counts;
        let mut lines = Vec::new();
        let files = say::many(self.files, "file", "files");
        lines.push(match self.files_read {
            0 => format!(
                "import {} has read all of it: {files}. --again reads it once more",
                self.import_id
            ),
            n if n == self.files => format!(
                "import {} is complete: {}, {files}",
                self.import_id, self.name
            ),
            n => format!(
                "import {} is complete: {}, {files}, {} of them new",
                self.import_id,
                self.name,
                say::count(n)
            ),
        });
        let mut line = |name: &str, text: String| lines.push(format!("{name:<11}{text}"));
        line("new", say::many(c.new, "event", "events"));
        line(
            "there",
            format!("{} before", say::many(c.known, "event", "events")),
        );
        if c.on_relays > 0 {
            let copies = say::many(c.on_relays, "copy", "copies");
            line(
                "relays",
                format!("{copies} that the lines name, kept as the word of this import"),
            );
        }
        if c.no_relay > 0 {
            line(
                "",
                format!(
                    "{} left out: no relay, or a time that cannot be",
                    say::count(c.no_relay)
                ),
            );
        }
        if c.not_kept > 0 {
            line(
                "not kept",
                format!(
                    "{}: [collect.kinds] leaves them out, or a person removed them",
                    say::count(c.not_kept)
                ),
            );
        }
        let mut name = "refused";
        for (reason, n) in &c.refused {
            line(name, format!("{}: {}", say::count(*n), words(reason)));
            name = "";
        }
        if let Some(path) = &self.rejects {
            line("", format!("the lines are in {path}"));
        }
        line(
            "undo",
            format!("bigbrotr prune --import {}", self.import_id),
        );
        lines.join("\n") + "\n"
    }
}

fn words(reason: &str) -> &str {
    match reason {
        "bad_json" => "no JSON object",
        "duplicate_key" => "a key twice",
        "missing_field" => "a field is missing",
        "bad_field" => "a field of a wrong form",
        "too_large" => "larger than max_event_size",
        "bad_id" => {
            "the id is not that of the event: something was changed, or its text is missing"
        }
        "bad_sig" => "the signature is wrong",
        reason => reason,
    }
}

fn refused(title: String, detail: String, fix: Vec<String>) -> Failure {
    Failure::new(Class::Usage, ProblemType::ImportRefused, title, detail, fix)
}

fn no_name(args: &ImportArgs, given: Option<String>) -> Failure {
    let path = args.path.display().to_string();
    refused(
        match given.filter(|name| !name.is_empty()) {
            Some(name) => format!("{} cannot name an import", shell_word(&name)),
            None => "this import has no name".to_owned(),
        },
        "a name has 1 to 64 lower-case letters, digits, '.', '_' or '-', and starts with a letter or a digit".to_owned(),
        vec![format!("bigbrotr import {} --name NAME", shell_word(&path))],
    )
}

fn no_room(need: u64, missing: u64) -> Failure {
    Failure::unavailable(
        ProblemType::ImportStopped,
        "the disk has no room for this import".to_owned(),
        format!(
            "it needs about {}, and {} are missing above what disk_free_min of [resources] keeps free; nothing was written",
            say::size(need),
            say::size(missing)
        ),
        vec!["bigbrotr prune --before YYYY-MM frees space".to_owned()],
    )
}

/// A file that cannot be read on or written.
fn broken(title: String, e: &io::Error) -> Failure {
    let fix = vec!["the same command goes on behind the last whole block".to_owned()];
    Failure::unavailable(ProblemType::ImportStopped, title, e.to_string(), fix)
}

fn stopped(args: &ImportArgs) -> Failure {
    let mut again = format!(
        "bigbrotr import {}",
        shell_word(&args.path.display().to_string())
    );
    if let Some(name) = &args.name {
        again += &format!(" --name {}", shell_word(name));
    }
    if args.again {
        again += " --again";
    }
    Failure::store(&Error::Interrupted {
        done: "import stopped: what it wrote stays".to_owned(),
        fix: format!("{again}   goes on behind it"),
    })
}
