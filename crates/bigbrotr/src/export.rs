//! `bigbrotr export` (docs/spec/cli.md#export): the events of a question as lines on standard output, or a folder with the
//! tables of `bb` as Parquet, one file for each partition of the record. The engine writes the bytes; here stand the
//! files, which of them still hold what the record holds, and what a person sees.

mod folder;

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bigbrotr_core::doc::{ProblemField, ProblemType, Source};
use bigbrotr_core::filter::Filter;
use bigbrotr_core::num::disk_size;
use bigbrotr_core::sign::Signer;
use bigbrotr_core::{clock, num, shell_word};
use bigbrotr_pages::say;
use bigbrotr_query::export::{Export, Statement, cut};
use bigbrotr_query::invalid;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::governor::{self, Bulk};
use bigbrotr_store::ops::Facts;
use bigbrotr_store::{Error, Store, interrupt};
use schemars::JsonSchema;
use serde::Serialize;

use crate::cli::{Class, Failure, Global, LIVE_COMES_FIRST, Out};
use crate::install::owner::Owner;
use crate::places::Question;
use crate::{caller, host, key, login::User};

/// How often a person sees how far it is.
const PROGRESS: Duration = Duration::from_secs(10);
/// How often an export asks whether it may go on beside a late live.
const POLL: Duration = Duration::from_secs(1);

#[derive(clap::Args, Debug)]
pub(crate) struct ExportArgs {
    #[command(flatten)]
    question: Question,
    /// Write files into this folder: the tables of `bb` as Parquet, by month. The same command again brings it up to date
    #[arg(long, value_name = "DIR")]
    to: Option<PathBuf>,
    /// With --to: these tables alone, comma-separated, as follows,rank
    #[arg(long, value_name = "NAMES", value_delimiter = ',', requires = "to")]
    table: Vec<String>,
    /// With --to: the signed events as lines (.jsonl.zst), in place of the tables
    #[arg(long, requires = "to", conflicts_with = "table")]
    jsonl: bool,
    /// In each line the relays on which it was found here, when first and when last
    #[arg(long)]
    with_relays: bool,
}

/// `bigbrotr.export/1`: what a folder holds after an export.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct ExportDoc {
    pub(crate) format: ExportFormat,
    /// The folder.
    pub(crate) to: String,
    pub(crate) files: u64,
    pub(crate) bytes: u64,
    /// The files that this command wrote; the others stood already and hold what the record holds.
    pub(crate) files_written: u64,
    pub(crate) bytes_written: u64,
    /// The files that it deleted, because the record has nothing more for them.
    pub(crate) files_removed: u64,
    /// The files have all that the record held at this moment, and can have a part of what came later.
    pub(crate) whole_to_ms: i64,
    /// The events of the lines; `null` for tables.
    pub(crate) events: Option<u64>,
    /// The events that are in no line, because their text was not kept: nobody could check them.
    pub(crate) left_out: u64,
    /// The npub that signed `checksums.txt`; `null` with no identity key.
    pub(crate) signed_by: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) enum ExportFormat {
    #[serde(rename = "bigbrotr.export/1")]
    V1,
}

pub(crate) fn command(args: &ExportArgs, global: &Global, out: &Out) -> u8 {
    let (typed, filter) = match check(args, out) {
        Ok(checked) => checked,
        Err(failure) => return failure.print(out),
    };
    let without = "export does not start: it needs disk_free of [machine]";
    let (config, _) = match crate::read_settings(global, out, without) {
        Ok(file) => file,
        Err(code) => return code,
    };
    let signer = match args.to.as_ref().map(|_| signer()).transpose() {
        Ok(signer) => signer.flatten(),
        Err(failure) => return failure.print(out),
    };
    let ((ch, pg), runtime) = match crate::engines_and_runtime(User::Admin, out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let done = runtime.block_on(async {
        let work = async {
            let store = Store::connect(&ch, &pg).await;
            let store = store.map_err(|e| Failure::store(&e))?;
            let core = crate::read::on(store.ending_dropped_reads(), &pg, &config).await;
            let core = core.map_err(|e| Failure::read(&e))?;
            let export = core.export(&filter).await;
            let export = export.map_err(|e| Failure::read(&e))?;
            let run = Run {
                export: &export,
                disk_free_min: config.machine.disk_free,
                with_relays: args.with_relays,
                screen: Screen::new(out, args.to.is_some()),
            };
            let Some(to) = &args.to else {
                return lines(&run).await;
            };
            let source = config.source();
            let maker = Maker {
                source: &source,
                signer: signer.as_ref(),
                licence: config.identity.licence.0.as_deref(),
            };
            let form = match args.jsonl {
                true => folder::Form::Lines {
                    with_relays: args.with_relays,
                },
                false => folder::Form::Tables(args.table.clone()),
            };
            let doc = folder::write(&run, to, form, &args.question.given, &maker).await?;
            Ok(out.document(&doc, |_| doc.text()))
        };
        match interrupt::until(interrupt::ctrl_c(), Box::pin(work)).await {
            Some(done) => done,
            None => Err(stopped(args, &typed)),
        }
    });
    done.unwrap_or_else(|failure| failure.print(out))
}

/// The command as it was typed, and its question.
fn check(args: &ExportArgs, out: &Out) -> Result<(String, Filter), Failure> {
    let typed = caller::typed()?;
    let filter = args.question.filter(clock::now_ms()).map_err(|e| {
        let given = args.question.given.iter();
        Failure::read(&e).finds(given.map(|(name, value)| (name.as_str(), value.as_str())))
    })?;
    if filter.limit.is_some() {
        let reason = "an export has every event of its question; `bigbrotr events` takes a limit";
        let field = ProblemField::new("limit", reason.to_owned());
        return Err(Failure::read(&invalid(vec![field])));
    }
    if args.with_relays && args.to.is_some() && !args.jsonl {
        return Err(refused(
            "the tables have the relays of each event already",
            "copy_changes has a row for each time that an event was found on a relay".to_owned(),
            vec!["leave --with-relays out, or add --jsonl for lines".to_owned()],
        ));
    }
    match &args.to {
        Some(to) => host::outlives(to, &typed)?,
        None if out.json() => {
            return Err(refused(
                "--json has no place beside the lines of an export",
                "standard output holds the events".to_owned(),
                vec!["leave --json out, or write a folder with --to DIR".to_owned()],
            ));
        }
        None if caller::stdout_is_terminal() => {
            return Err(refused(
                "an export is for a file, not for a screen",
                "it has every event of the question, one on a line".to_owned(),
                vec![
                    format!("{typed} > events.jsonl"),
                    format!("{typed} --to DIR   the tables as Parquet, by month"),
                ],
            ));
        }
        None => {}
    }
    Ok((typed, filter))
}

/// The identity key of the installation; `None`: there is no key file. Never the npub that the last `apply` read, which can be older.
fn signer() -> Result<Option<Signer>, Failure> {
    let file = Facts::default().secrets.join("identity_key");
    key::signer_of(&file, Owner::default()).map_err(|why| {
        refused(
            "the identity key cannot sign the export",
            format!("{}: {why}", key::shown(&file)),
            vec!["bigbrotr key".to_owned()],
        )
    })
}

/// Who made a folder.
struct Maker<'a> {
    source: &'a Source,
    signer: Option<&'a Signer>,
    licence: Option<&'a str>,
}

/// An export that writes.
struct Run<'a> {
    export: &'a Export<'a>,
    disk_free_min: DiskFreeMin,
    with_relays: bool,
    screen: Screen<'a>,
}

impl Run<'_> {
    /// Gives the bytes of `of` to `to`, as they come; each row of a line form is a line.
    async fn bytes(
        &self,
        of: &Statement,
        mut to: impl FnMut(&[u8]) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        self.turn().await;
        let failed = |e: Error| self.failed(&e);
        let mut bytes = self.export.read(of).await.map_err(failed)?;
        while let Some(part) = bytes.next().await.map_err(|e| failed(cut(e)))? {
            to(&part)?;
        }
        Ok(())
    }

    /// Waits while live is late: collecting comes first (docs/spec/flow.md#jobs-wait). A disk that is full holds no export,
    /// which takes nothing of it in the engine.
    async fn turn(&self) {
        while governor::go_ahead(self.export.store(), self.disk_free_min).await == Bulk::Pause {
            self.screen.says(|| LIVE_COMES_FIRST.to_owned());
            tokio::time::sleep(POLL).await;
        }
    }

    fn failed(&self, e: &Error) -> Failure {
        match e {
            Error::ClickHouse { source, .. } if source.to_string().contains("Code: 241.") => {
                Failure::unavailable(
                    ProblemType::ExportFailed,
                    "one month of this export needs more memory than a statement may take"
                        .to_owned(),
                    "the files that are written stay".to_owned(),
                    vec![
                        "ask for less: fewer kinds or authors, or no relays".to_owned(),
                        "or give more memory in [machine], then: bigbrotr apply".to_owned(),
                    ],
                )
            }
            e => Failure::store(e),
        }
    }
}

/// The events of the question on standard output.
async fn lines(run: &Run<'_>) -> Result<u8, Failure> {
    let rows = run.export.parts("events").map(|part| part.rows);
    run.screen.begins(rows.sum());
    let mut left_out = 0;
    let mut is_closed = false;
    for part in run.export.parts("events") {
        let of = run.export.lines(part, run.with_relays);
        let wrote = run.bytes(&of, |bytes| {
            run.screen.took(bytes, true);
            let mut stdout = io::stdout().lock();
            stdout.write_all(bytes).map_err(|e| {
                is_closed = e.kind() == io::ErrorKind::BrokenPipe;
                broken("standard output takes no more", &e)
            })
        });
        match wrote.await {
            // The reader has what it wanted, as `head`.
            Err(_) if is_closed => return Ok(0),
            wrote => wrote?,
        }
        run.screen.ends(part.rows);
        left_out += run
            .export
            .without_text(part)
            .await
            .map_err(|e| run.failed(&e))?;
    }
    io::stdout()
        .flush()
        .map_err(|e| broken("standard output takes no more", &e))?;
    run.screen.last(left_out, run.export.whole_to_ms());
    Ok(0)
}

/// What a person sees while an export runs: on standard error beside lines.
struct Screen<'a> {
    out: &'a Out,
    to_folder: bool,
    began: Instant,
    told: std::cell::Cell<Instant>,
    /// The rows of the record that this export looks at, those of the parts that are done, and the ones of this part.
    rows: std::cell::Cell<(u64, u64, u64)>,
    bytes: std::cell::Cell<u64>,
    lines: std::cell::Cell<u64>,
}

impl<'a> Screen<'a> {
    fn new(out: &'a Out, to_folder: bool) -> Screen<'a> {
        let now = Instant::now();
        Screen {
            out,
            to_folder,
            began: now,
            told: now.into(),
            rows: (0, 0, 0).into(),
            bytes: 0.into(),
            lines: 0.into(),
        }
    }

    fn begins(&self, rows: u64) {
        self.rows.set((rows, 0, 0));
    }

    /// Some bytes went out. `are_lines`: each row has its line end.
    fn took(&self, bytes: &[u8], are_lines: bool) {
        self.bytes.set(self.bytes.get() + whole(bytes.len()));
        if are_lines {
            let lines = whole(bytes.iter().filter(|b| **b == b'\n').count());
            self.lines.set(self.lines.get() + lines);
            let (all, done, here) = self.rows.get();
            self.rows.set((all, done, here + lines));
        }
        self.says(|| {
            let (all, done, here) = self.rows.get();
            let share = num::float(done + here) / num::float(all.max(1));
            let seconds = self.began.elapsed().as_secs_f64().max(0.001);
            let speed = num::whole(num::float(self.bytes.get()) / seconds);
            let mut line = format!(
                "{:>7}  {}",
                say::share(share.min(1.0)),
                disk_size(self.bytes.get())
            );
            if self.lines.get() > 0 {
                line += &format!(", {}", say::many(self.lines.get(), "event", "events"));
            }
            line + &format!(", {} a second", disk_size(speed))
        });
    }

    /// A part of `rows` rows is done, or stood already.
    fn ends(&self, rows: u64) {
        let (all, done, _) = self.rows.get();
        self.rows.set((all, done + rows, 0));
    }

    fn says(&self, line: impl FnOnce() -> String) {
        if self.told.get().elapsed() < PROGRESS || self.out.style().quiet || self.out.json() {
            return;
        }
        self.told.set(Instant::now());
        match self.to_folder {
            true => self.out.step(|_| line() + "\n"),
            false => self.out.line(&line()),
        }
    }

    /// The last line beside lines.
    fn last(&self, left_out: u64, whole_to_ms: i64) {
        if self.out.style().quiet {
            return;
        }
        let events = say::many(self.lines.get(), "event", "events");
        self.out
            .line(&format!("{events}, {}", disk_size(self.bytes.get())));
        if left_out > 0 {
            self.out.line(&left_out_words(left_out));
        }
        let whole_to = moment(whole_to_ms);
        self.out.line(&format!(
            "it has all that the record held at {whole_to}, and can have a part of what came later"
        ));
    }
}

fn left_out_words(n: u64) -> String {
    let events = say::many(n, "event is", "events are");
    format!("{events} not in it: their text was not kept, so nobody could check them")
}

impl ExportDoc {
    fn text(&self) -> String {
        let files = say::many(self.files, "file", "files");
        let mut text = format!(
            "the export is complete: {}, {files}, {}\n",
            self.to,
            disk_size(self.bytes)
        );
        let mut line = |name: &str, words: String| text += &format!("{name:<10}{words}\n");
        let stood = self.files - self.files_written;
        let stood = match stood {
            0 => String::new(),
            n => format!(
                "; {} stand, as nothing changed there",
                say::many(n, "other", "others")
            ),
        };
        let written = say::many(self.files_written, "file", "files");
        line(
            "written",
            format!("{written}, {}{stood}", disk_size(self.bytes_written)),
        );
        if self.files_removed > 0 {
            let removed = say::many(self.files_removed, "file", "files");
            line(
                "deleted",
                format!("{removed}: the record has nothing more for them"),
            );
        }
        if let Some(events) = self.events {
            line("lines", say::many(events, "event", "events"));
        }
        if self.left_out > 0 {
            line("left out", left_out_words(self.left_out));
        }
        if let Some(npub) = &self.signed_by {
            line("signed", format!("checksums.txt, by {npub}"));
        }
        line(
            "up to",
            format!(
                "{}: what came later can be in it in part",
                moment(self.whole_to_ms)
            ),
        );
        line(
            "again",
            "the same command brings what came since".to_owned(),
        );
        text
    }
}

/// `1 Jan 2027, 07:45:03 UTC`.
fn moment(ms: i64) -> String {
    say::moment(u64::try_from(ms / 1_000).unwrap_or_default())
}

fn whole(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

fn refused(title: &str, detail: String, fix: Vec<String>) -> Failure {
    Failure::new(
        Class::Usage,
        ProblemType::ExportRefused,
        title.to_owned(),
        detail,
        fix,
    )
}

/// A file that cannot be written on.
fn broken(title: &str, e: &io::Error) -> Failure {
    let fix = match e.kind() {
        io::ErrorKind::StorageFull => "make room, then give the same command again",
        _ => "give the same command again",
    };
    Failure::unavailable(
        ProblemType::ExportFailed,
        title.to_owned(),
        e.to_string(),
        vec![fix.to_owned()],
    )
}

fn stopped(args: &ExportArgs, typed: &str) -> Failure {
    let (done, fix) = match &args.to {
        Some(to) => (
            format!(
                "export stopped: the files that are written stand in {}",
                folder_word(to)
            ),
            format!("{typed}   goes on behind them"),
        ),
        None => (
            "export stopped: the last line can be cut".to_owned(),
            typed.to_owned(),
        ),
    };
    Failure::store(&Error::Interrupted { done, fix })
}

fn folder_word(path: &Path) -> String {
    shell_word(&path.display().to_string()).into_owned()
}
