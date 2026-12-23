//! `bigbrotr sql` (docs/spec/cli.md#sql, docs/spec/api.md#sql): one statement as the read-only user `reader`, under its
//! profile `bb_reader`, sent to ClickHouse as written; its rows as ClickHouse answered them, read as they come
//! (`Rows`), which the CLI prints as a table, as JSONL or as `bigbrotr.sql/1`, or written to a CSV file; or ClickHouse's
//! own Parquet, written to a file; or, with `--dry-run`, what it would read (`Estimate`). Without a statement, the
//! ClickHouse client as `reader`. The password is the secret file `ch_reader`, read under the file rules
//! (`migrations::secret::read_secret`).

mod cell;
mod estimate;

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::future::Future;
use std::io::{self, BufWriter, Read, Write};
use std::ops::Range;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use bigbrotr_core::doc::Document;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

pub use self::cell::Cell;
use self::cell::{Shape, csv_text, json_string};
pub use self::estimate::{Estimate, Limits, TableEstimate};
use crate::migrations::secret::read_secret;
use crate::{Error, Store};

/// The read-only user of the operator and its settings profile (docs/spec/api.md#sql-limits).
pub const USER: &str = "reader";
pub const PROFILE: &str = "bb_reader";

/// What `sql` adds to a timeout (docs/spec/api.md#sql-limits).
pub const TIMEOUT_HINT: &str = "add kind and a created_at range, or raise max_execution_time for this statement (SETTINGS max_execution_time = 3600 at its end)";

/// The way on from any other refusal of a statement: reader reads two databases under fixed limits.
const STATEMENT_FIX: &str = "change the statement: reader reads the databases bigbrotr and bb, under the limits of \
                             bb_reader (docs/spec/api.md#sql-limits)";

/// The form of the rows of `Format::Rows` and `Format::Csv`: a line of names, a line of types, then one JSON array per
/// row. The columns keep the order of the statement, and the types say where the FixedString bytes and the numbers are.
const ROWS_FORMAT: &str = "JSONCompactEachRowWithNamesAndTypes";

/// The first bytes of a Parquet file.
const PARQUET_MAGIC: &[u8] = b"PAR1";

/// The size of the parts in which `Rows::json_lines` and `Rows::document` hand their text on: the memory holds one
/// part and one row, whatever the number of rows.
pub const PART_BYTES: usize = 64 * 1024;

/// The document of `sql`, for `bigbrotr schema json sql`.
pub const DOCUMENT: Document = Document {
    name: "sql",
    major: 1,
    schema: || schemars::schema_for!(SqlDoc),
};

/// The text of `bigbrotr.sql/1` before its first item and after its last: the document of the rows is printed as they
/// come, so it is never one value in memory. `items_head_and_tail_are_the_document` holds them to `SqlDoc`.
pub const ITEMS_HEAD: &str = "{\"format\":\"bigbrotr.sql/1\",\"ok\":true,\"items\":[";
pub const ITEMS_TAIL: &str = "],\"next\":null}";

/// Where the rows of a statement go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Format {
    /// To the CLI, as they come: a table on a terminal, JSONL off one, `bigbrotr.sql/1` with `--json`.
    Rows,
    /// ClickHouse's own Parquet output, into the file.
    Parquet(PathBuf),
    /// CSV written from the rows, each cell safe for a spreadsheet (docs/spec/security.md#output), into the file.
    Csv(PathBuf),
}

impl Format {
    /// The form of `--out FILE`, by the extension of FILE (docs/spec/cli.md#sql).
    fn of_file(text: &str) -> Result<Format, String> {
        let path = PathBuf::from(text);
        let extension = path
            .extension()
            .and_then(OsStr::to_str)
            .map(str::to_ascii_lowercase);
        match extension.as_deref() {
            Some("parquet") => Ok(Format::Parquet(path)),
            Some("csv") => Ok(Format::Csv(path)),
            _ => Err(format!(
                "\"{text}\" ends in neither .parquet nor .csv: the extension chooses the form"
            )),
        }
    }
}

/// The arguments of `sql`: a statement and the file of its rows, or nothing for the client.
#[derive(clap::Args, Debug)]
pub struct SqlCmd {
    /// The statement, sent to ClickHouse as written; without one, the ClickHouse client opens as reader
    pub statement: Option<String>,
    /// Write the rows to FILE: Parquet when it ends in .parquet, CSV when it ends in .csv
    #[arg(long, value_name = "FILE", value_parser = Format::of_file)]
    pub out: Option<Format>,
    /// Print what the statement would read and the limits of reader, and do not run it
    #[arg(long, requires = "statement", conflicts_with = "out")]
    pub dry_run: bool,
    /// The folder of the secret file `ch_reader`: the one of `restore` (`BIGBROTR_SECRETS_DIR`).
    #[arg(skip = crate::ops::Facts::default().secrets)]
    pub secrets: PathBuf,
}

impl SqlCmd {
    pub async fn run(self, store: &Store) -> Result<SqlAnswer, Error> {
        let password = reader_password(&self.secrets)?;
        match self.statement {
            Some(statement) if self.dry_run => dry_run(store, &password, &statement).await,
            Some(statement) => {
                run(
                    store,
                    &password,
                    &statement,
                    self.out.unwrap_or(Format::Rows),
                )
                .await
            }
            None => Err(open_client(
                store,
                &password,
                std::env::var_os("PATH").as_deref(),
            )),
        }
    }
}

/// The password of `reader`: the one line of `<secrets>/ch_reader`, read under the file rules. A refusal (exit 2)
/// names the file and the rule, never a byte of it.
fn reader_password(secrets: &Path) -> Result<String, Error> {
    let file = secrets.join(format!("ch_{USER}"));
    let refused = |reason: String| Error::SqlRefused {
        reason: format!("secret file {}: {reason}", file.display()),
        fix: format!(
            "write the password of {USER} into {} as one line, mode 0600, owned by the user that runs bigbrotr",
            file.display()
        ),
    };
    let secret = read_secret(&file).map_err(|r| refused(r.to_string()))?;
    let line = secret.line().map_err(|rule| refused(rule.to_owned()))?;
    Ok(line.to_owned())
}

/// Runs `statement` as `reader` with `password`: its rows to read as they come, or the file of `format` written.
pub async fn run(
    store: &Store,
    password: &str,
    statement: &str,
    format: Format,
) -> Result<SqlAnswer, Error> {
    let reader = reader(store, password);
    // A statement that ClickHouse does not parse goes on: the run gives the syntax error in the words of the engine.
    refuse_own_form(
        &canonical(&reader, "formatQueryOrNull", statement)
            .await
            .map_err(statement_error)?,
    )?;
    let connection = connection(store).await?;
    let query = whole_answers(&reader).query_raw(statement);
    let body = match format {
        Format::Rows => Body::Rows(Box::new(Rows::open(query).await?)),
        Format::Csv(path) => Body::Written(
            until_interrupted(&path, async {
                write_csv(Rows::open(query).await?, &path).await
            })
            .await?,
        ),
        Format::Parquet(path) => {
            Body::Written(until_interrupted(&path, write_parquet(query, &path)).await?)
        }
    };
    Ok(SqlAnswer { connection, body })
}

/// What `statement` would read as `reader` with `password`; it is not run (docs/spec/api.md#sql-limits).
pub async fn dry_run(store: &Store, password: &str, statement: &str) -> Result<SqlAnswer, Error> {
    let estimate = estimate::estimate(&reader(store, password), statement).await?;
    Ok(SqlAnswer {
        connection: connection(store).await?,
        body: Body::Estimate(estimate),
    })
}

fn reader(store: &Store, password: &str) -> clickhouse::Client {
    store
        .clickhouse()
        .clone()
        .with_user(USER)
        .with_password(password)
}

/// The two settings of docs/spec/api.md#budget, neither a limit. The server answers once the query has ended (its
/// answer waits in a temporary file of the server), so a query that fails gives its error and no row, never rows and
/// then an error (docs/spec/api.md#overflow), and the summary header holds the whole read. A client that goes away
/// (Ctrl-C, a closed pipe) ends its query, which frees one of the slots of reader.
fn whole_answers(reader: &clickhouse::Client) -> clickhouse::Client {
    reader
        .clone()
        .with_setting("wait_end_of_query", "1")
        .with_setting("cancel_http_readonly_queries_on_client_close", "1")
}

async fn connection(store: &Store) -> Result<Connection, Error> {
    Ok(Connection {
        user: USER,
        address: store.clickhouse_address().to_owned(),
        profile: PROFILE,
        data_as_of_ms: store.w_ms().await?,
    })
}

/// The file of `--out` that `write` gives, or `Error::Interrupted` at Ctrl-C (docs/spec/cli.md#exit-codes, 130): the
/// write is dropped, so its new file goes, the file that was at `path` stays, and the closed connection ends the query
/// (`cancel_http_readonly_queries_on_client_close`). A handler that does not start leaves the write to its end. The
/// handler is ready before the statement goes out: Ctrl-C at any time of the run stops it.
async fn until_interrupted(
    path: &Path,
    write: impl Future<Output = Result<Written, Error>>,
) -> Result<Written, Error> {
    let interrupt = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        biased;
        () = interrupt => Err(Error::Interrupted {
            done: format!(
                "Ctrl-C stopped sql before its rows were written: nothing was written to {}, and a file that was there \
                 is as it was",
                path.display()
            ),
        }),
        written = write => written,
    }
}

/// ClickHouse's own Parquet of the statement, written to `path` as it comes.
async fn write_parquet(query: clickhouse::query::Query, path: &Path) -> Result<Written, Error> {
    let mut cursor = query.fetch_bytes("Parquet").map_err(statement_error)?;
    let mut part = Part::create(path)?;
    while let Some(chunk) = cursor.next().await.map_err(statement_error)? {
        part.file()
            .write_all(&chunk)
            .map_err(|e| out_error(path, &e))?;
    }
    // A statement with no result set (SET) gives no byte.
    if !part.starts_with(PARQUET_MAGIC)? {
        return Err(no_result_set());
    }
    Ok(Written {
        path: path.display().to_string(),
        rows: cursor.summary().and_then(|s| s.result_rows()).unwrap_or(0),
        bytes: part.finish()?,
    })
}

/// The canonical text of `statement` from the parser of ClickHouse, by its function `function`: a statement that does
/// not parse has no byte of it from `formatQueryOrNull`, and is an error of `formatQuery`.
async fn canonical(
    client: &clickhouse::Client,
    function: &str,
    statement: &str,
) -> Result<Vec<u8>, clickhouse::error::Error> {
    // The statement goes as a literal, which is at most two bytes for each of its bytes: this query fits whatever
    // the statement holds, and the run alone meets `max_query_size` of the profile.
    let room = statement.len().saturating_mul(2).saturating_add(1024);
    // As bytes, never as text: the canonical text holds the bytes of a literal raw, and `'\xff'` is not UTF-8.
    let text = client
        .query(&format!("SELECT {function}(?)"))
        .bind(statement)
        .with_setting("max_query_size", room.to_string())
        .fetch_bytes("RawBLOB")?
        .collect()
        .await?;
    Ok(text.into())
}

/// Refuses a statement that chooses the form of its own answer (docs/spec/cli.md#sql), before it runs: ClickHouse
/// would answer in that form, and no byte of an answer says which form it has (the rows of `JSONCompactEachRow` read
/// as a line of names and a line of types). The parser of ClickHouse finds the choice, not a search of the statement:
/// `own_form` reads its canonical text. An `INSERT` keeps the format of its data on its one line and goes on: it has no
/// answer to read, and ClickHouse refuses the write of `reader`.
fn refuse_own_form(canonical: &[u8]) -> Result<(), Error> {
    match own_form(canonical) {
        Some(word) => Err(Error::SqlRefused {
            reason: format!("the statement chooses the form of its own answer ({word})"),
            fix: format!(
                "leave {word} out: --json, --out x.csv and --out x.parquet choose the form"
            ),
        }),
        None => Ok(()),
    }
}

/// The settings by which a statement of ClickHouse 26.8 chooses the form of its answer in a `SETTINGS` clause: the
/// format (`output_format` and `format` win over a `FORMAT` clause, `default_format` over the one that `sql` asks
/// for), and the packets that wrap the answer. `form_setting_is_refused` holds the list to the settings of the engine.
const FORM_SETTINGS: [&str; 4] = [
    "default_format",
    "format",
    "output_format",
    "framing_output_format",
];

/// The word by which the canonical text of a statement chooses the form of its answer: `FORMAT`, or one of
/// `FORM_SETTINGS`. In the canonical text (`formatQuery` of ClickHouse 26.8) a comment is gone, every keyword is upper
/// case, a line end inside a literal or a quoted name is the escape `\n`, and each clause starts a line of its own:
/// `FORMAT` at the margin, `SETTINGS` at the margin or, in a subquery, after its indent (measured: `SELECT`, `WITH`,
/// the set operations, `EXPLAIN`, `SHOW`, `DESCRIBE`, `EXISTS`, `CHECK`, `KILL`, with `SETTINGS` before or after
/// `FORMAT`). A `SETTINGS` clause of a subquery or of the first part of a `UNION` does not change the form, and is
/// refused too: no statement needs one of `FORM_SETTINGS` there.
fn own_form(canonical: &[u8]) -> Option<&'static str> {
    canonical.split(|b| *b == b'\n').find_map(|line| {
        if line.starts_with(b"FORMAT ") {
            return Some("FORMAT");
        }
        form_setting(line.trim_ascii_start().strip_prefix(b"SETTINGS ")?)
    })
}

/// The first of `FORM_SETTINGS` that the list of a `SETTINGS` clause sets: `name = value`, separated by commas. A
/// name is the run of name bytes just before ` = `, outside a literal (`'`) and a quoted name (`` ` ``), in each of
/// which a backslash keeps the next byte: the same words inside a value (`log_comment = 'a, format = b'`) set nothing.
/// The bytes of a literal are raw, not always UTF-8, so this reads bytes.
fn form_setting(clause: &[u8]) -> Option<&'static str> {
    let mut quote = None;
    // The last run of name bytes outside a quote.
    let mut name = 0..0;
    let mut bytes = clause.iter().enumerate();
    while let Some((i, b)) = bytes.next() {
        match quote {
            Some(_) if *b == b'\\' => {
                bytes.next();
            }
            Some(q) if *b == q => quote = None,
            Some(_) => {}
            None if matches!(b, b'\'' | b'`') => quote = Some(*b),
            None if b.is_ascii_alphanumeric() || *b == b'_' => {
                if name.end != i {
                    name.start = i;
                }
                name.end = i + 1;
            }
            None if name.end == i && clause[i..].starts_with(b" = ") => {
                let set = &clause[name.clone()];
                if let Some(setting) = FORM_SETTINGS.into_iter().find(|s| s.as_bytes() == set) {
                    return Some(setting);
                }
            }
            None => {}
        }
    }
    None
}

/// The rows to `path` as CSV, as they come: a line of the column names, then a line per row; cells by `Cell::csv`,
/// lines ended by CRLF (RFC 4180).
async fn write_csv(mut rows: Rows, path: &Path) -> Result<Written, Error> {
    // A statement with no result set (SET) has nothing to write.
    if rows.columns.is_empty() {
        return Err(no_result_set());
    }
    let mut part = Part::create(path)?;
    let mut line = String::new();
    let names: Vec<String> = rows.columns.iter().map(|c| csv_text(&c.name)).collect();
    line.push_str(&names.join(","));
    line.push_str("\r\n");
    let mut n = 0;
    loop {
        if line.len() >= PART_BYTES {
            part.file()
                .write_all(line.as_bytes())
                .map_err(|e| out_error(path, &e))?;
            line.clear();
        }
        let Some(cells) = rows.next().await? else {
            break;
        };
        for (i, c) in cells.iter().enumerate() {
            if i > 0 {
                line.push(',');
            }
            line.push_str(&c.csv());
        }
        line.push_str("\r\n");
        n += 1;
    }
    part.file()
        .write_all(line.as_bytes())
        .map_err(|e| out_error(path, &e))?;
    Ok(Written {
        path: path.display().to_string(),
        rows: n,
        bytes: part.finish()?,
    })
}

/// The error of a statement. An answer of ClickHouse is the engine's text as it gave it: a refused login of `reader`
/// exits 2 (its password and the secret file differ), any other refusal exits 1 (docs/spec/cli.md#sql). An engine that
/// does not answer stays `Error::ClickHouse`.
fn statement_error(e: clickhouse::error::Error) -> Error {
    match e {
        clickhouse::error::Error::BadResponse(text)
            if text.contains("(AUTHENTICATION_FAILED)") || text.contains("(REQUIRED_PASSWORD)") =>
        {
            Error::SqlRefused {
                reason: format!("ClickHouse refused the login of {USER}: {text}"),
                fix: format!(
                    "bigbrotr migrate: it sets the password of {USER} from the secret file ch_{USER}"
                ),
            }
        }
        clickhouse::error::Error::BadResponse(text) => {
            let fix = if text.contains("(TIMEOUT_EXCEEDED)") {
                TIMEOUT_HINT
            } else {
                STATEMENT_FIX
            };
            Error::SqlFailed {
                detail: text,
                fix: fix.to_owned(),
            }
        }
        source => Error::ClickHouse {
            at: format!("run the statement as {USER}"),
            source,
        },
    }
}

/// `--out` of a statement that answers with no result set (`SET`): nothing to write.
fn no_result_set() -> Error {
    Error::SqlRefused {
        reason: "the statement has no result set to write to the file of --out".to_owned(),
        fix: "give --out a statement that returns rows, such as a SELECT".to_owned(),
    }
}

/// An answer that is not the form `sql` asked for, from a statement that chooses no form: `what` of it is wrong.
fn broken_answer(what: String) -> Error {
    Error::SqlFailed {
        detail: what,
        fix: format!(
            "report it with the statement: ClickHouse writes {ROWS_FORMAT} as a line of names, a line of types, then \
             one JSON array per row"
        ),
    }
}

/// A write of the file of `--out` that failed: a folder that is not there or not writable fails again without a change
/// (`SqlRefused`, exit 2); any other cause, a full disk first, can pass later (`SqlOutFailed`, exit 1). Neither is a
/// failed statement: the statement ran.
fn out_error(path: &Path, e: &io::Error) -> Error {
    let reason = format!("{}: {e}", path.display());
    match e.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied | io::ErrorKind::IsADirectory => {
            Error::SqlRefused {
                reason,
                fix: "write to a file in a folder that exists and that this user may write"
                    .to_owned(),
            }
        }
        _ => Error::SqlOutFailed {
            reason,
            fix: "free space where the file goes, then run it again".to_owned(),
        },
    }
}

/// The file of `--out`, written whole or not at all: into a new file beside it, renamed to `path` by `finish`. A failed
/// statement or write drops it unfinished, and the new file goes: no file that looks complete, never a part of an
/// earlier file at `path`. The new file has the mode of a new file of this user (umask), as `>` of a shell gives it.
struct Part {
    path: PathBuf,
    temp: PathBuf,
    file: BufWriter<File>,
}

impl Part {
    fn create(path: &Path) -> Result<Part, Error> {
        // One name per file of this process: two `--out` of one test process never meet.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let mut name = OsString::from(".");
        name.push(path.file_name().unwrap_or_default());
        name.push(format!(
            ".{}-{}.part",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let temp = path.with_file_name(name);
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|e| out_error(path, &e))?;
        Ok(Part {
            path: path.to_owned(),
            temp,
            file: BufWriter::new(file),
        })
    }

    fn file(&mut self) -> &mut BufWriter<File> {
        &mut self.file
    }

    /// The new file, as written so far, starts with `magic`.
    fn starts_with(&mut self, magic: &[u8]) -> Result<bool, Error> {
        self.file.flush().map_err(|e| out_error(&self.path, &e))?;
        let mut head = Vec::with_capacity(magic.len());
        File::open(&self.temp)
            .and_then(|f| {
                f.take(u64::try_from(magic.len()).unwrap_or(0))
                    .read_to_end(&mut head)
            })
            .map_err(|e| out_error(&self.path, &e))?;
        Ok(head == magic)
    }

    /// Renames the new file to `path`; returns its bytes.
    fn finish(mut self) -> Result<u64, Error> {
        self.file.flush().map_err(|e| out_error(&self.path, &e))?;
        let bytes = self
            .file
            .get_ref()
            .metadata()
            .map_err(|e| out_error(&self.path, &e))?
            .len();
        std::fs::rename(&self.temp, &self.path).map_err(|e| out_error(&self.path, &e))?;
        Ok(bytes)
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        // After `finish` the temporary name is gone; before it, or after a rename that failed, the new file goes.
        let _ = std::fs::remove_file(&self.temp);
    }
}

/// Opens the ClickHouse client as `reader` in place of this process, and returns only the error of a client that does
/// not start.
fn open_client(store: &Store, password: &str, path: Option<&OsStr>) -> Error {
    let url = store.clickhouse_url();
    let database = url.database.as_deref();
    match client(&url.host, database, password, path) {
        Ok(mut command) => {
            let e = command.exec();
            Error::SqlRefused {
                reason: format!(
                    "{} does not start: {e}",
                    command.get_program().to_string_lossy()
                ),
                fix: container_command(database),
            }
        }
        Err(e) => e,
    }
}

/// `clickhouse client` as `reader` on `host`, in `database`: the first `clickhouse` program of the folders of `path`
/// (`PATH`) that is a regular file and may be executed. With none, the refusal names the command to run in the
/// ClickHouse container (exit 2). The client speaks the native protocol on its default port 9000, the port of the
/// `clickhouse` service of Compose, never the HTTP port of the URL. The password goes in the environment
/// (`CLICKHOUSE_PASSWORD`), never in an argument, which `ps` shows to every user of the host.
pub fn client(
    host: &str,
    database: Option<&str>,
    password: &str,
    path: Option<&OsStr>,
) -> Result<Command, Error> {
    let program = path
        .into_iter()
        .flat_map(std::env::split_paths)
        .map(|dir| dir.join("clickhouse"))
        .find(|p| {
            std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
        .ok_or_else(|| Error::SqlRefused {
            reason: "no clickhouse program on PATH to open the client with".to_owned(),
            fix: container_command(database),
        })?;
    let mut command = Command::new(program);
    command
        .args(["client", "--host", host, "--user", USER])
        .env("CLICKHOUSE_PASSWORD", password);
    if let Some(database) = database {
        command.args(["--database", database]);
    }
    Ok(command)
}

/// The command that opens the client in the ClickHouse container, which asks for the password.
fn container_command(database: Option<&str>) -> String {
    let database = database.map_or_else(String::new, |d| format!(" --database {d}"));
    format!(
        "docker compose exec clickhouse clickhouse client --user {USER}{database} --ask-password"
    )
}

/// What `sql` gives the CLI: who read, and the rows to print as they come or the file written.
#[derive(Debug)]
pub struct SqlAnswer {
    pub connection: Connection,
    pub body: Body,
}

#[derive(Debug)]
pub enum Body {
    /// On the heap: the stream holds the cursor and its buffer.
    Rows(Box<Rows>),
    Written(Written),
    /// `--dry-run`
    Estimate(Estimate),
}

/// `bigbrotr.sql/1`: the rows of one statement, one item per row, its keys the columns in the order of the statement
/// (docs/spec/cli.md#sql). The list form of a command document, whose `next` is always `null`. The items are printed as
/// the rows come (`ITEMS_HEAD`, `Rows::document`, `ITEMS_TAIL`); this type is the schema, and the document of `--out`
/// and of `--dry-run`, which have no items. Settled at v0.3: its committed schema is `crates/store/schemas/sql-1.json`.
#[derive(Debug, Serialize, JsonSchema)]
#[schemars(transform = next_is_required)]
pub struct SqlDoc {
    // The first two keys of a command document (docs/spec/cli.md#json-contract): serde writes the fields in order.
    pub format: SqlFormat,
    pub ok: bool,
    /// One object per row; empty with `--out` and `--dry-run`.
    pub items: Vec<serde_json::Map<String, Value>>,
    /// Always `null`: one statement is one page.
    pub next: Option<String>,
    /// With `--out`: the file written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub out: Option<Written>,
    /// With `--dry-run`: what the statement would read; it did not run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimate: Option<Estimate>,
}

impl SqlDoc {
    /// The document of `--out`: the file, no items.
    pub fn written(out: Written) -> SqlDoc {
        SqlDoc {
            out: Some(out),
            ..SqlDoc::empty()
        }
    }

    /// The document of `--dry-run`: the estimate, no items.
    pub fn estimated(estimate: Estimate) -> SqlDoc {
        SqlDoc {
            estimate: Some(estimate),
            ..SqlDoc::empty()
        }
    }

    fn empty() -> SqlDoc {
        SqlDoc {
            format: SqlFormat::V1,
            ok: true,
            items: Vec::new(),
            next: None,
            out: None,
            estimate: None,
        }
    }
}

/// `next` is in every document, as `null` (docs/spec/cli.md#sql), so the schema requires it: schemars leaves a field
/// of type `Option` out of `required`, and `#[schemars(required)]` drops its `null`.
fn next_is_required(schema: &mut schemars::Schema) {
    if let Some(Value::Array(required)) = schema.get_mut("required") {
        required.push("next".into());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub enum SqlFormat {
    #[serde(rename = "bigbrotr.sql/1")]
    V1,
}

/// The file of `--out`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Written {
    /// As given to `--out`.
    pub path: String,
    pub rows: u64,
    pub bytes: u64,
}

/// Who read and from where (docs/spec/cli.md#sql: the line above the table).
#[derive(Debug, PartialEq, Eq)]
pub struct Connection {
    pub user: &'static str,
    /// `host:port` of the ClickHouse URL.
    pub address: String,
    pub profile: &'static str,
    /// W of collect in Unix ms, the newest receive time of which every row is written; `None` before its first epoch.
    pub data_as_of_ms: Option<i64>,
}

/// What ClickHouse says it did (`X-ClickHouse-Summary`): complete, since the answer comes after the end of the query.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub elapsed_ms: Option<u64>,
    pub read_rows: Option<u64>,
    pub read_bytes: Option<u64>,
    pub result_rows: Option<u64>,
}

impl Summary {
    fn of(summary: Option<&clickhouse::QuerySummary>) -> Summary {
        summary.map_or_else(Summary::default, |s| Summary {
            elapsed_ms: s.elapsed_ns().map(|ns| ns / 1_000_000),
            read_rows: s.read_rows(),
            read_bytes: s.read_bytes(),
            result_rows: s.result_rows(),
        })
    }
}

/// One column: its name and its ClickHouse type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub kind: String,
}

impl Column {
    /// A number type, `Nullable` or not: its cells align right in a table.
    pub fn is_number(&self) -> bool {
        Shape::of(&self.kind) == Shape::Number
    }
}

/// The rows of a statement, read from the answer as they come: the memory holds the line being read and the rest of
/// the last chunk, whatever the number of rows.
pub struct Rows {
    cursor: clickhouse::query::BytesCursor,
    /// Bytes of the answer not yet given as lines: the end of the last chunk.
    buf: Vec<u8>,
    /// The start of the next line in `buf`, and how far it was searched for its line end.
    start: usize,
    searched: usize,
    columns: Vec<Column>,
    shapes: Vec<Shape>,
    summary: Summary,
    /// The rows given so far: the number of a row that does not parse.
    given: u64,
}

impl std::fmt::Debug for Rows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rows")
            .field("columns", &self.columns)
            .field("summary", &self.summary)
            .finish_non_exhaustive()
    }
}

impl Rows {
    /// The answer of `query`: its names and types lines read. No byte is a statement with no result set (`SET`): no
    /// column and no row.
    async fn open(query: clickhouse::query::Query) -> Result<Rows, Error> {
        let mut rows = Rows {
            cursor: query.fetch_bytes(ROWS_FORMAT).map_err(statement_error)?,
            buf: Vec::new(),
            start: 0,
            searched: 0,
            columns: Vec::new(),
            shapes: Vec::new(),
            summary: Summary::default(),
            given: 0,
        };
        if let Some(line) = rows.line().await? {
            let names = cell::texts(&rows.buf[line]);
            let kinds = match rows.line().await? {
                Some(line) => cell::texts(&rows.buf[line]),
                None => None,
            };
            let (Some(names), Some(kinds)) = (names, kinds) else {
                return Err(broken_answer(
                    "the answer does not start with the line of its column names and the line of their types"
                        .to_owned(),
                ));
            };
            if names.len() != kinds.len() {
                return Err(broken_answer(format!(
                    "the answer names {} columns and {} types",
                    names.len(),
                    kinds.len()
                )));
            }
            rows.shapes = kinds.iter().map(|k| Shape::of(k)).collect();
            rows.columns = names
                .into_iter()
                .zip(kinds)
                .map(|(name, kind)| Column { name, kind })
                .collect();
        }
        rows.summary = Summary::of(rows.cursor.summary());
        Ok(rows)
    }

    pub fn columns(&self) -> &[Column] {
        &self.columns
    }

    pub fn summary(&self) -> &Summary {
        &self.summary
    }

    /// The bytes of the answer taken from the connection so far: a test reads that rows come before the whole answer.
    #[cfg(feature = "testkit")]
    pub fn received_bytes(&self) -> u64 {
        self.cursor.received_bytes()
    }

    /// The next row, one cell per column; `None` after the last.
    pub async fn next(&mut self) -> Result<Option<Vec<Cell>>, Error> {
        let Some(line) = self.line().await? else {
            return Ok(None);
        };
        self.given += 1;
        match cell::row(&self.buf[line], &self.shapes) {
            Some(cells) => Ok(Some(cells)),
            None => Err(broken_answer(format!(
                "row {} of the answer is not one JSON value for each of its {} columns",
                self.given,
                self.columns.len()
            ))),
        }
    }

    /// Every row as one JSON object a line (JSONL), its keys the columns in their order, every byte ASCII; handed to
    /// `part` in parts of about `PART_BYTES`, each of whole lines. `Ok(Err)`: `part` took no more, and no row was read
    /// after it.
    pub async fn json_lines(
        &mut self,
        part: impl FnMut(&str) -> io::Result<()>,
    ) -> Result<io::Result<()>, Error> {
        self.stream(part, "", true, "").await
    }

    /// The document `bigbrotr.sql/1` of every row, then a line end, in parts as `json_lines`.
    pub async fn document(
        &mut self,
        part: impl FnMut(&str) -> io::Result<()>,
    ) -> Result<io::Result<()>, Error> {
        self.stream(part, ITEMS_HEAD, false, &format!("{ITEMS_TAIL}\n"))
            .await
    }

    /// `head`, the object of each row (each on its own line, or separated by commas), then `tail`, in parts.
    async fn stream(
        &mut self,
        mut part: impl FnMut(&str) -> io::Result<()>,
        head: &str,
        lines: bool,
        tail: &str,
    ) -> Result<io::Result<()>, Error> {
        let mut text = head.to_owned();
        let mut first = true;
        while let Some(cells) = self.next().await? {
            if text.len() >= PART_BYTES {
                if let Err(e) = part(&text) {
                    return Ok(Err(e));
                }
                text.clear();
            }
            if !first && !lines {
                text.push(',');
            }
            first = false;
            object(&self.columns, &cells, &mut text);
            if lines {
                text.push('\n');
            }
        }
        text.push_str(tail);
        Ok(if text.is_empty() { Ok(()) } else { part(&text) })
    }

    /// Where the next line of the answer is in `buf`, without its line end; `None` at the end of the answer. The
    /// place holds until the next call, which may move the bytes: a line is parsed where it is, never copied.
    async fn line(&mut self) -> Result<Option<Range<usize>>, Error> {
        loop {
            if let Some(n) = self.buf[self.searched..].iter().position(|b| *b == b'\n') {
                let line = self.start..self.searched + n;
                self.start = line.end + 1;
                self.searched = self.start;
                return Ok(Some(line));
            }
            self.buf.drain(..self.start);
            self.start = 0;
            self.searched = self.buf.len();
            match self.cursor.next().await.map_err(statement_error)? {
                Some(chunk) => self.buf.extend_from_slice(&chunk),
                None if self.buf.is_empty() => return Ok(None),
                // A last line without its line end: the next call drops it and finds the end.
                None => {
                    self.start = self.buf.len();
                    self.searched = self.start;
                    return Ok(Some(0..self.start));
                }
            }
        }
    }
}

/// One row as a JSON object: the columns as keys in their order.
fn object(columns: &[Column], cells: &[Cell], out: &mut String) {
    out.push('{');
    for (i, (column, cell)) in columns.iter().zip(cells).enumerate() {
        if i > 0 {
            out.push(',');
        }
        json_string(&column.name, out);
        out.push(':');
        cell.json(out);
    }
    out.push('}');
}

#[cfg(test)]
mod tests {
    use std::io::{self, ErrorKind};
    use std::path::Path;

    use super::{ITEMS_HEAD, ITEMS_TAIL, SqlDoc, out_error, own_form};
    use crate::Error;

    // Property: a write of the file of `--out` that failed is never a failed statement (`SqlFailed`, the problem
    // `sql-failed` of a statement): a folder that is not there or not writable refuses, exit 2; a full disk or any
    // other I/O error fails with exit 1, names the file and the cause, and says that nothing was written. Source of
    // truth: docs/spec/cli.md#exit-codes (1: "a retry later can succeed", "not enough disk"; 2: "a retry without a
    // change fails again") and #sql ("the folder of --out does not exist" is `sql-refused`).
    #[test]
    fn out_errors_by_cause() {
        let path = Path::new("out/x.csv");
        for kind in [
            ErrorKind::NotFound,
            ErrorKind::PermissionDenied,
            ErrorKind::IsADirectory,
        ] {
            let e = out_error(path, &io::Error::from(kind));
            assert!(matches!(e, Error::SqlRefused { .. }), "{kind:?}: {e:?}");
            assert_eq!(e.exit_code(), 2);
        }
        for kind in [
            ErrorKind::StorageFull,
            ErrorKind::QuotaExceeded,
            ErrorKind::FileTooLarge,
            ErrorKind::Other,
        ] {
            let e = out_error(path, &io::Error::from(kind));
            assert!(matches!(e, Error::SqlOutFailed { .. }), "{kind:?}: {e:?}");
            assert_eq!(e.exit_code(), 1);
            assert_eq!(
                e.to_string(),
                format!(
                    "out/x.csv: {}; nothing was written to it",
                    io::Error::from(kind)
                )
            );
        }
    }

    // Property: the head and the tail that frame the streamed items are the document of no rows, as serde writes
    // `SqlDoc`, so the streamed document has the keys and the order of its schema. Source of truth: `SqlDoc`.
    #[test]
    fn items_head_and_tail_are_the_document() {
        assert_eq!(
            serde_json::to_string(&SqlDoc::empty()).unwrap(),
            format!("{ITEMS_HEAD}{ITEMS_TAIL}")
        );
    }

    // Property: `own_form` finds the word by which a statement chooses the form of its answer, a `FORMAT` clause or
    // one of the four settings in a `SETTINGS` clause at any depth, and nothing else: not the same words in a
    // literal, in a quoted name, in a longer setting name or as a column. Hostile: bytes that are not UTF-8, an
    // escaped quote and an escaped backslash in front of the setting, a quote inside a quoted name. Source of truth:
    // each text is the canonical text that ClickHouse 26.8.59 gave for a statement (`formatQueryOrNull`), with the
    // `X-ClickHouse-Format` of its answer measured: another form for each `Some` but the two marked ones.
    #[test]
    fn own_form_reads_the_canonical_text() {
        let cases: [(&[u8], Option<&str>); 21] = [
            (b"", None),
            (b"SELECT 1 AS x", None),
            (b"SELECT 1 AS x\nFORMAT CSV", Some("FORMAT")),
            (b"SELECT '\xff' AS b\nFORMAT CSV", Some("FORMAT")),
            (b"SELECT '\xff' AS b", None),
            (b"SELECT 'a\\nFORMAT CSV' AS s", None),
            (
                b"SELECT 1 AS x\nSETTINGS max_block_size = 5, default_format = 'CSV'",
                Some("default_format"),
            ),
            (b"SELECT 1 AS x\nSETTINGS format = 'CSV'", Some("format")),
            (
                b"SELECT 1 AS x\nSETTINGS output_format = 'CSV', format = 'TSV'",
                Some("output_format"),
            ),
            (
                b"SELECT 1 AS x\nSETTINGS framing_output_format = 'EventStream'",
                Some("framing_output_format"),
            ),
            (
                b"SELECT 1 AS x\nSETTINGS log_comment = '\xfe\\n', format = 'CSV'",
                Some("format"),
            ),
            (
                b"SELECT 1 AS x\nSETTINGS log_comment = 'it\\'s', default_format = 'CSV'",
                Some("default_format"),
            ),
            (
                b"SELECT 1 AS x\nSETTINGS SQL_a = 'it\\\\', format = 'CSV'",
                Some("format"),
            ),
            (
                b"SELECT 1 AS x\nSETTINGS `SQL_a'b` = 1, format = 'CSV'",
                Some("format"),
            ),
            // The form of the answer stays: a subquery, and the value DEFAULT.
            (
                b"SELECT *\nFROM\n(\n    SELECT 1 AS x\n    SETTINGS output_format = 'CSV'\n)",
                Some("output_format"),
            ),
            (b"SELECT 1 AS x\nSETTINGS format = DEFAULT", Some("format")),
            (
                b"SELECT 1 AS x\nSETTINGS log_comment = 'it\\'s, default_format = \\'CSV\\''",
                None,
            ),
            (
                b"SELECT 1 AS x\nSETTINGS `SQL_a, format = b` = 1, date_time_output_format = 'iso', input_format = 'CSV'",
                None,
            ),
            (b"SELECT 'SETTINGS format = 1' AS s", None),
            (
                b"SELECT format = 1\nFROM\n(\n    SELECT 1 AS format\n)",
                None,
            ),
            (b"SET format = 'CSV'", None),
        ];
        for (canonical, word) in cases {
            assert_eq!(
                own_form(canonical),
                word,
                "{}",
                String::from_utf8_lossy(canonical)
            );
        }
    }
}
