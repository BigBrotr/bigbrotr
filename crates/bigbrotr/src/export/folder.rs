//! The folder of an export. Each file is written beside its name and gets it when it is whole. `.export.json` has for each
//! the state of the rows that it was read from, so the same command goes on after a stop, and writes later only what
//! changed. A folder with `checksums.txt` is whole.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use bigbrotr_core::sign::Template;
use bigbrotr_core::time::Date;

use bigbrotr_core::{Kind, clock, shell_word, url};
use bigbrotr_query::export::{BY_MONTH, Part, Statement, is_table};
use bigbrotr_store::migrations::schema::{self, View};
use bigbrotr_store::partition;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{ExportDoc, ExportFormat, Maker, Run, broken, folder_word, moment, refused, whole};
use crate::cli::Failure;
use crate::key::npub_text;

const BOOK: &str = ".export.json";
const README: &str = "README.md";
/// The tables of the folder in DuckDB, with their names of `bb`: a query of the installation runs on the folder too.
const VIEWS: &str = "views.sql";
const SUMS: &str = "checksums.txt";
const SIGNED: &str = "checksums.signed.json";
/// The end of the name of a file that is being written.
const PART: &str = ".part";
/// The compression of lines: the default of zstd.
const LEVEL: i32 = 3;
/// The kind of the event that signs the checksums: data of an application, which no reader of Nostr shows (NIP-78).
const SIGNATURE: Kind = Kind(30_078);

/// What the files hold.
#[derive(Debug)]
pub(super) enum Form {
    /// These tables of `bb`; none: all of them, or with a question the two that it chooses rows of.
    Tables(Vec<String>),
    Lines {
        with_relays: bool,
    },
}

/// What a folder holds, in `.export.json`.
#[derive(Default, Serialize, Deserialize)]
struct Book {
    /// The SHA-256 of the question and of the form: a folder is of one.
    of: String,
    files: BTreeMap<String, Entry>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    /// The SHA-256 of `Statement::key`.
    of: String,
    /// When its rows were read, Unix milliseconds.
    read_ms: i64,
    bytes: u64,
    sha256: String,
    /// Its lines, and the events that are in none.
    events: u64,
    left_out: u64,
}

/// One file that the folder must hold.
struct Wanted {
    name: String,
    of: Statement,
    /// `None`: a table that is not of the record, which is read anew each time.
    part: Option<Part>,
    /// What the screen counts of it.
    rows: u64,
    are_lines: bool,
}

pub(super) async fn write(
    run: &Run<'_>,
    to: &Path,
    form: Form,
    question: &[(String, String)],
    maker: &Maker<'_>,
) -> Result<ExportDoc, Failure> {
    let of = format!("{question:?} {form:?}");
    let mut folder = Folder::open(to, hex::encode(Sha256::digest(of)))?;
    let failed = |e: bigbrotr_store::Error| run.failed(&e);
    let views = match &form {
        Form::Tables(names) => {
            let views = schema::views(run.export.store()).await.map_err(failed)?;
            tables(
                views,
                names,
                (!question.is_empty()).then(|| run.export.tables()),
            )?
        }
        Form::Lines { .. } => Vec::new(),
    };
    let wanted = wanted(run, &form, &views);
    let files_removed = folder.begin(&wanted)?;
    run.screen.begins(wanted.iter().map(|file| file.rows).sum());
    let (mut files_written, mut bytes_written) = (0, 0);
    for file in &wanted {
        if !folder.stands(file) {
            let entry = folder.file(run, file).await?;
            (files_written, bytes_written) = (files_written + 1, bytes_written + entry.bytes);
        }
        run.screen.ends(file.rows);
    }
    let tables = tables_of(&wanted);
    let mut papers = vec![(README, readme(run, maker, question, &form, &views, &tables))];
    if matches!(form, Form::Tables(_)) {
        papers.push((VIEWS, in_duckdb(&tables)));
    }
    folder.end(&papers, maker)?;
    let entries = || folder.book.files.values();
    Ok(ExportDoc {
        format: ExportFormat::V1,
        to: to.display().to_string(),
        files: whole(wanted.len()),
        bytes: entries().map(|file| file.bytes).sum(),
        files_written,
        bytes_written,
        files_removed,
        whole_to_ms: run.export.whole_to_ms(),
        events: matches!(form, Form::Lines { .. }).then(|| entries().map(|file| file.events).sum()),
        left_out: entries().map(|file| file.left_out).sum(),
        signed_by: maker.signer.map(|signer| npub_text(signer.public_key())),
    })
}

/// The tables of `bb` with these names; with none the usual ones. `of_question`: those that the question chooses rows of.
fn tables(
    views: Vec<View>,
    names: &[String],
    of_question: Option<&[&str]>,
) -> Result<Vec<View>, Failure> {
    let mut tables: Vec<View> = views.into_iter().filter(is_table).collect();
    let all: Vec<String> = tables.iter().map(|view| view.name.clone()).collect();
    if let Some(name) = names.iter().find(|name| !all.contains(name)) {
        return Err(refused(
            &format!("bb has no table {name}"),
            format!("it has {}", all.join(", ")),
            vec!["bigbrotr schema docs".to_owned()],
        ));
    }
    let is_asked = |name: &str| of_question.is_none_or(|tables| tables.contains(&name));
    if let Some(name) = names.iter().find(|name| !is_asked(name)) {
        return Err(refused(
            &format!("this question chooses no rows of {name}"),
            format!(
                "it chooses rows of {}",
                of_question.unwrap_or_default().join(", ")
            ),
            vec![format!("leave the question out, or {name}")],
        ));
    }
    tables.retain(|view| match names.is_empty() {
        true => is_asked(&view.name),
        false => names.contains(&view.name),
    });
    Ok(tables)
}

fn wanted(run: &Run<'_>, form: &Form, views: &[View]) -> Vec<Wanted> {
    let file = |name: String, of: Statement, part: Option<&Part>, are_lines: bool| Wanted {
        name,
        of,
        part: part.cloned(),
        rows: part.map_or(0, |part| part.rows),
        are_lines,
    };
    let mut all = Vec::new();
    if let Form::Lines { with_relays } = form {
        all.extend(run.export.parts("events").map(|part| {
            let name = format!("events/{}.jsonl.zst", file_name(part.partition));
            file(name, run.export.lines(part, *with_relays), Some(part), true)
        }));
    }
    for view in views {
        if !BY_MONTH.contains(&view.name.as_str()) {
            let name = format!("{}.parquet", view.name);
            all.push(file(name, run.export.table(view, None), None, false));
            continue;
        }
        all.extend(run.export.parts(&view.name).map(|part| {
            let name = format!("{}/{}.parquet", view.name, file_name(part.partition));
            file(name, run.export.table(view, Some(part)), Some(part), false)
        }));
    }
    all
}

/// `2026-11`, `before-2020`, `kinds-0-3-5-62-and-10002`.
fn file_name(part: u32) -> String {
    partition::name(part).replace(", ", "-").replace(' ', "-")
}

struct Folder {
    path: PathBuf,
    book: Book,
    /// Its lock, for as long as the export runs.
    _lock: File,
}

impl Folder {
    fn open(path: &Path, of: String) -> Result<Folder, Failure> {
        let title = format!("the folder {} cannot be written", folder_word(path));
        let cannot = |e: io::Error| broken(&title, &e);
        fs::create_dir_all(path).map_err(cannot)?;
        let lock = File::open(path).map_err(cannot)?;
        if lock.try_lock().is_err() {
            return Err(refused(
                "another export writes this folder now",
                folder_word(path),
                vec!["wait for its end, or give another folder".to_owned()],
            ));
        }
        let book = match fs::read(path.join(BOOK)) {
            Ok(text) => serde_json::from_slice(&text)
                .ok()
                .filter(|book: &Book| book.of == of),
            Err(_) if fs::read_dir(path).map_err(cannot)?.next().is_none() => Some(Book {
                of,
                files: BTreeMap::new(),
            }),
            Err(_) => None,
        };
        let Some(book) = book else {
            return Err(refused(
                "this folder holds something else",
                format!(
                    "{}: not an export of this question and this form",
                    folder_word(path)
                ),
                vec!["give --to another folder".to_owned()],
            ));
        };
        Ok(Folder {
            path: path.to_owned(),
            book,
            _lock: lock,
        })
    }

    /// From here on the folder is not whole. Deletes what the record has no rows for any more, before anything is written:
    /// what was removed from the record goes from here too. Gives the number of these files.
    fn begin(&mut self, wanted: &[Wanted]) -> Result<u64, Failure> {
        for name in [SUMS, SIGNED] {
            self.delete(Path::new(name))?;
        }
        let names: BTreeSet<&str> = wanted.iter().map(|file| file.name.as_str()).collect();
        let folders = names.iter().filter_map(|name| Path::new(name).parent());
        for folder in folders.collect::<BTreeSet<&Path>>() {
            let folder = self.path.join(folder);
            let cannot = |e: io::Error| broken("the folder of the export cannot be written", &e);
            fs::create_dir_all(&folder).map_err(cannot)?;
        }
        let gone: Vec<String> = (self.book.files.keys())
            .filter(|name| !names.contains(name.as_str()))
            .cloned()
            .collect();
        for name in &gone {
            self.delete(Path::new(name))?;
            self.delete(Path::new(&format!("{name}{PART}")))?;
            self.book.files.remove(name);
        }
        self.save()?;
        Ok(whole(gone.len()))
    }

    fn delete(&self, name: &Path) -> Result<(), Failure> {
        match fs::remove_file(self.path.join(name)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                Err(broken(&format!("{} cannot be deleted", name.display()), &e))
            }
            _ => Ok(()),
        }
    }

    /// The file is there, and no row came to what it was read from or went from it.
    fn stands(&self, file: &Wanted) -> bool {
        let length = fs::metadata(self.path.join(&file.name)).map(|meta| meta.len());
        let entry = self.book.files.get(&file.name);
        file.part.is_some()
            && entry.is_some_and(|entry| {
                entry.of == key(&file.of) && length.is_ok_and(|n| n == entry.bytes)
            })
    }

    /// Writes `file`.
    async fn file(&mut self, run: &Run<'_>, file: &Wanted) -> Result<Entry, Failure> {
        let cannot = |e: io::Error| broken(&format!("{} cannot be written", file.name), &e);
        // An entry of an older file under this name is of no use any more.
        self.book.files.remove(&file.name);
        let path = self.path.join(&file.name);
        let part = self.path.join(format!("{}{PART}", file.name));
        let read_ms = clock::now_ms();
        let mut to = Written::create(&part, file.are_lines).map_err(cannot)?;
        let mut events = 0;
        let wrote = run.bytes(&file.of, |bytes| {
            run.screen.took(bytes, file.are_lines);
            if file.are_lines {
                events += whole(bytes.iter().filter(|b| **b == b'\n').count());
            }
            to.write_all(bytes).map_err(cannot)
        });
        if let Err(failure) = wrote.await {
            let _ = fs::remove_file(&part);
            return Err(failure);
        }
        let (bytes, sha256) = to.finish().map_err(cannot)?;
        let left_out = match &file.part {
            Some(part) if file.are_lines => {
                let left_out = run.export.without_text(part).await;
                left_out.map_err(|e| run.failed(&e))?
            }
            _ => 0,
        };
        fs::rename(&part, &path).map_err(cannot)?;
        let entry = Entry {
            of: key(&file.of),
            read_ms,
            bytes,
            sha256,
            events,
            left_out,
        };
        self.book.files.insert(file.name.clone(), entry.clone());
        self.save()?;
        Ok(entry)
    }

    /// What was written so far, for the next run.
    fn save(&self) -> Result<(), Failure> {
        let text = serde_json::to_string_pretty(&self.book);
        let text =
            text.map_err(|e| Failure::internal(format!("{BOOK} is no JSON"), e.to_string()))?;
        self.file_of(BOOK, text.as_bytes())
    }

    fn file_of(&self, name: &str, text: &[u8]) -> Result<(), Failure> {
        let part = self.path.join(format!("{name}{PART}"));
        fs::write(&part, text)
            .and_then(|()| fs::rename(&part, self.path.join(name)))
            .map_err(|e| broken(&format!("{name} cannot be written"), &e))
    }

    /// Ends the folder: its `papers`, and the sums of its files, signed.
    fn end(&self, papers: &[(&str, String)], maker: &Maker<'_>) -> Result<(), Failure> {
        let files = self.book.files.iter();
        let mut sums: String = files
            .map(|(name, file)| format!("{}  {name}\n", file.sha256))
            .collect();
        for (name, text) in papers {
            self.file_of(name, text.as_bytes())?;
            sums += &format!("{}  {name}\n", hex::encode(Sha256::digest(text)));
        }
        if let Some(signer) = maker.signer {
            let event = Template {
                created_at: u64::try_from(clock::now_ms() / 1_000).unwrap_or(0),
                kind: SIGNATURE,
                tags: vec![
                    vec!["d".to_owned(), "bigbrotr-export".to_owned()],
                    vec!["x".to_owned(), hex::encode(Sha256::digest(&sums))],
                ],
                content: "The tag x is the SHA-256 of the checksums.txt of an export.".to_owned(),
            };
            let event = signer.sign(event, [0; 32]);
            self.file_of(SIGNED, &event.to_json())?;
        }
        self.file_of(SUMS, sums.as_bytes())
    }
}

fn key(of: &Statement) -> String {
    hex::encode(Sha256::digest(&of.key))
}

/// A file that is being written: its bytes on the disk are counted and summed.
enum Written {
    Plain(Sum),
    Packed(zstd::Encoder<'static, Sum>),
}

struct Sum {
    file: BufWriter<File>,
    sha256: Sha256,
    bytes: u64,
}

impl Write for Sum {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.file.write_all(bytes)?;
        self.sha256.update(bytes);
        self.bytes += whole(bytes.len());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Written {
    fn create(path: &Path, packed: bool) -> io::Result<Written> {
        let sum = Sum {
            file: BufWriter::new(File::create(path)?),
            sha256: Sha256::new(),
            bytes: 0,
        };
        Ok(match packed {
            true => Written::Packed(zstd::Encoder::new(sum, LEVEL)?),
            false => Written::Plain(sum),
        })
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        match self {
            Written::Plain(to) => to.write_all(bytes),
            Written::Packed(to) => to.write_all(bytes),
        }
    }

    /// On the disk, whole: its length and its SHA-256.
    fn finish(self) -> io::Result<(u64, String)> {
        let sum = match self {
            Written::Plain(sum) => sum,
            Written::Packed(packed) => packed.finish()?,
        };
        let file = sum
            .file
            .into_inner()
            .map_err(io::IntoInnerError::into_error)?;
        file.sync_data()?;
        Ok((sum.bytes, hex::encode(sum.sha256.finalize())))
    }
}

/// The tables that have a row, and their files: a month of no row has no file.
fn tables_of(wanted: &[Wanted]) -> BTreeMap<&str, String> {
    let names = wanted.iter().map(|file| file.name.as_str());
    names
        .map(|name| match name.split_once('/') {
            Some((table, _)) => (table, format!("{table}/*.parquet")),
            None => (name.trim_end_matches(".parquet"), name.to_owned()),
        })
        .collect()
}

fn in_duckdb(tables: &BTreeMap<&str, String>) -> String {
    let mut text = "CREATE SCHEMA bb;\n".to_owned();
    for (table, files) in tables {
        text += &format!("CREATE VIEW bb.{table} AS FROM '{files}';\n");
    }
    text
}

/// What the folder is, for the one who gets it.
fn readme(
    run: &Run<'_>,
    maker: &Maker<'_>,
    question: &[(String, String)],
    form: &Form,
    views: &[View],
    tables: &BTreeMap<&str, String>,
) -> String {
    let now = clock::now_ms();
    let day = Date::from_days(now / 86_400_000);
    // The words of the flags, and never the folder or the secret path of a relay: these files go to others.
    let words = question.iter().map(|(name, value)| {
        let value = match name.as_str() {
            "relay" => url::reference(value).map_or_else(|_| "…".to_owned(), |url| url.shown()),
            _ => value.clone(),
        };
        (name.as_str(), shell_word(&value).into_owned())
    });
    let words: Vec<(&str, String)> = words.collect();
    let asked = words.iter().map(|(name, value)| format!("{name}={value}"));
    let asked = match asked.clone().count() {
        0 => "every event".to_owned(),
        _ => asked.collect::<Vec<_>>().join(" "),
    };
    let mut typed = "bigbrotr export".to_owned();
    for (name, value) in &words {
        typed += &match *name {
            "filter" => format!(" {value}"),
            name => format!(" --{name} {value}"),
        };
    }
    typed += match form {
        Form::Tables(_) => "",
        Form::Lines { with_relays: false } => " --jsonl",
        Form::Lines { with_relays: true } => " --jsonl --with-relays",
    };
    if let Form::Tables(names) = form
        && !names.is_empty()
    {
        typed += &format!(" --table {}", names.join(","));
    }
    let source = maker.source;
    let version = bigbrotr_net::VERSION;
    let mut text = format!(
        "# Nostr events and the relays that had them\n\n\
         An export of an installation of [bigbrotr]({}) {version}: {source}. Made on {day} by:\n\n\
         ```sh\n{typed} --to DIR\n```\n\n\
         To cite it:\n\n\
         ```text\n{source} · bigbrotr {version} · export of {asked} · {day}\n```\n\n\
         It has all that the record of the installation held at {}, and can have a part of what came later.\n\n\
         The events are of their authors: each is signed, and proves itself.",
        crate::site::HOME,
        moment(run.export.whole_to_ms())
    );
    if let Some(licence) = maker.licence {
        text += &format!(
            " When and where they were seen is the word of this installation, under {licence}."
        );
    }
    text += "\n\n## Read it\n\n";
    text += match form {
        Form::Lines { .. } => LINES,
        Form::Tables(_) => TABLES,
    };
    text += &format!(
        "\n## Check it\n\n```sh\nsha256sum -c {SUMS}\n```\n\n\
         `{BOOK}` says when the rows of each file were read.",
    );
    if let Some(signer) = maker.signer {
        text += &format!(
            " `{SIGNED}` is a Nostr event of {} whose tag `x` is the SHA-256 of `{SUMS}`: `nak verify < {SIGNED}` checks \
             its signature.",
            npub_text(signer.public_key())
        );
    }
    text.push('\n');
    for view in views
        .iter()
        .filter(|view| tables.contains_key(view.name.as_str()))
    {
        let answers = view.help.as_ref().map_or("", |help| help.answers.as_str());
        text += &format!(
            "\n## {}\n\n{answers}\n\n{}",
            view.name,
            schema::columns(view)
        );
    }
    text
}

const TABLES: &str = "With [DuckDB](https://duckdb.org): `duckdb -init views.sql` in this folder. Each table below has the \
name that it has in `bigbrotr sql`:\n\n\
```sql\n\
-- the events of each kind\n\
SELECT kind, count(*) AS events FROM bb.events GROUP BY kind ORDER BY events DESC;\n\
-- the relays that had the most of them\n\
SELECT relay, count(DISTINCT id) AS events FROM bb.copy_changes WHERE change_number = 0 GROUP BY relay ORDER BY events DESC;\n\
```\n";

const LINES: &str = "One signed event on a line, as NIP-01 writes it, packed with zstd:\n\n\
```sh\n\
bigbrotr import .                              # into another installation\n\
zstdcat events/*.jsonl.zst | nak event RELAY   # to a relay\n\
duckdb -c \"SELECT kind, count(*) FROM 'events/*.jsonl.zst' GROUP BY kind\"\n\
```\n\n\
With `relays`, a line says on which relays this installation found the event: `first_seen_ms` and `last_seen_ms` are Unix\n\
milliseconds. No relay takes that field: leave it out before you send such a line.\n";
