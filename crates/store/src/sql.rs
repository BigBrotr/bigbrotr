//! `bigbrotr sql` (docs/spec/cli.md#sql, docs/spec/api.md#sql): one statement as the read-only user `reader`, under its
//! profile `bb_reader`, sent to ClickHouse as written; its rows as ClickHouse answered them, in a document that the CLI
//! prints as a table, as JSONL or as `bigbrotr.sql/1`, in a CSV file, or in ClickHouse's own Parquet. Without a
//! statement, the ClickHouse client as `reader`. The password is the secret file `ch_reader`, read under the file rules
//! (`migrations::secret::read_secret`).

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use bigbrotr_core::doc::Document;
use schemars::JsonSchema;
use serde::Serialize;
use serde::ser::{SerializeMap, SerializeSeq, Serializer};
use serde_json::Value;

use crate::migrations::secret::read_secret;
use crate::{Error, Store, count};

/// The read-only user of the operator and its settings profile (docs/spec/api.md#sql-limits).
pub const USER: &str = "reader";
pub const PROFILE: &str = "bb_reader";

/// What `sql` adds to a timeout (docs/spec/api.md#sql-limits).
pub const TIMEOUT_HINT: &str = "add kind and a created_at range, or raise max_execution_time for this session (SET max_execution_time = 3600)";

/// The way on from any other refusal of a statement: reader reads two databases under fixed limits.
const STATEMENT_FIX: &str = "change the statement: reader reads the databases bigbrotr and bb, under the limits of \
                             bb_reader (docs/spec/api.md#sql-limits)";

/// The form of the rows of `Format::Rows` and `Format::Csv`: a line of names, a line of types, then one JSON array per
/// row. The columns keep the order of the statement, which an object of `serde_json` would sort.
const ROWS_FORMAT: &str = "JSONCompactEachRowWithNamesAndTypes";

/// The first bytes of a Parquet file.
const PARQUET_MAGIC: &[u8] = b"PAR1";

/// The document of `sql`, for `bigbrotr schema json sql`.
pub const DOCUMENT: Document = Document {
    name: "sql",
    major: 1,
    schema: || schemars::schema_for!(SqlDoc),
};

/// Where the rows of a statement go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Format {
    /// Into the document: a table on a terminal, JSONL off one, `bigbrotr.sql/1` with `--json`.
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
    /// The folder of the secret file `ch_reader`: the one of `restore` (`BIGBROTR_SECRETS_DIR`).
    #[arg(skip = crate::ops::Facts::default().secrets)]
    pub secrets: PathBuf,
}

impl SqlCmd {
    pub async fn run(self, store: &Store) -> Result<SqlDoc, Error> {
        let password = reader_password(&self.secrets)?;
        match self.statement {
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
    let text = std::str::from_utf8(secret.bytes()).map_err(|_| refused("not UTF-8 text".into()))?;
    let line = text.strip_suffix('\n').unwrap_or(text);
    if line.is_empty() {
        return Err(refused("empty".into()));
    }
    if line.contains('\n') {
        return Err(refused("more than one line".into()));
    }
    Ok(line.to_owned())
}

/// Runs `statement` as `reader` with `password`, and puts its rows where `format` says.
pub async fn run(
    store: &Store,
    password: &str,
    statement: &str,
    format: Format,
) -> Result<SqlDoc, Error> {
    let client = store
        .clickhouse()
        .clone()
        .with_user(USER)
        .with_password(password)
        // The server answers once the query has ended: a query that fails gives its error and no row, never rows and
        // then an error (docs/spec/api.md#overflow), and the summary header holds the whole read.
        .with_setting("wait_end_of_query", "1")
        // Integers of 64 bits and more and decimals as JSON strings: no value passes through an f64 of `serde_json`,
        // so a UInt128, an Int256 or a Decimal(38, 9) keeps every digit (`Items::parse` gives UInt64 and Int64 their
        // numbers back).
        .with_setting("output_format_json_quote_64bit_integers", "1")
        .with_setting("output_format_json_quote_decimals", "1");
    let connection = Connection {
        user: USER,
        address: store.clickhouse_address().to_owned(),
        profile: PROFILE,
        data_as_of_ms: store.w_ms().await?,
    };
    let query = client.query_raw(statement);
    let (items, out, summary) = match format {
        Format::Rows => {
            let (bytes, summary) = fetch(query, ROWS_FORMAT).await?;
            (Items::parse(&bytes)?, None, summary)
        }
        Format::Csv(path) => {
            let (bytes, summary) = fetch(query, ROWS_FORMAT).await?;
            let items = Items::parse(&bytes)?;
            let mut part = Part::create(&path)?;
            items
                .write_csv(part.file())
                .map_err(|e| out_error(&path, &e))?;
            let out = Written {
                path: path.display().to_string(),
                rows: count(items.rows.len()),
                bytes: part.finish()?,
            };
            (Items::default(), Some(out), summary)
        }
        Format::Parquet(path) => {
            let mut cursor = query.fetch_bytes("Parquet").map_err(statement_error)?;
            let mut part = Part::create(&path)?;
            while let Some(chunk) = cursor.next().await.map_err(statement_error)? {
                part.file()
                    .write_all(&chunk)
                    .map_err(|e| out_error(&path, &e))?;
            }
            // A FORMAT clause gives another form; a statement with no result set (SET) gives no byte.
            if !part.starts_with(PARQUET_MAGIC)? {
                return Err(other_form());
            }
            let summary = Summary::of(cursor.summary());
            let out = Written {
                path: path.display().to_string(),
                rows: summary.result_rows.unwrap_or(0),
                bytes: part.finish()?,
            };
            (Items::default(), Some(out), summary)
        }
    };
    Ok(SqlDoc {
        format: SqlFormat::V1,
        ok: true,
        items,
        next: None,
        out,
        connection,
        summary,
    })
}

/// The whole answer of `query` in `format`, and its summary.
async fn fetch(
    query: clickhouse::query::Query,
    format: &str,
) -> Result<(bytes::Bytes, Summary), Error> {
    let mut cursor = query.fetch_bytes(format).map_err(statement_error)?;
    let bytes = cursor.collect().await.map_err(statement_error)?;
    Ok((bytes, Summary::of(cursor.summary())))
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

/// ClickHouse answered in a form that `sql` did not ask for: the statement names its own `FORMAT`, or it has no
/// result set to write.
fn other_form() -> Error {
    Error::SqlRefused {
        reason: "ClickHouse answered in another form than the one sql asked for: the statement has a FORMAT clause, \
                 or no result set to write"
            .to_owned(),
        fix: "leave FORMAT out: --json, --out x.csv and --out x.parquet choose the form".to_owned(),
    }
}

fn out_error(path: &Path, e: &io::Error) -> Error {
    let reason = format!("{}: {e}", path.display());
    match e.kind() {
        // A retry without a change fails again.
        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied | io::ErrorKind::IsADirectory => {
            Error::SqlRefused {
                reason,
                fix: "write to a file in a folder that exists and that this user may write"
                    .to_owned(),
            }
        }
        _ => Error::SqlFailed {
            detail: reason,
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

/// `bigbrotr.sql/1`: the rows of one statement, one item per row, its keys the columns in the order of the statement,
/// its values as ClickHouse wrote them in JSON (docs/spec/cli.md#sql). The list form of a command document, whose
/// `next` is always `null`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SqlDoc {
    // The first two keys of a command document (docs/spec/cli.md#json-contract): serde writes the fields in order.
    pub format: SqlFormat,
    pub ok: bool,
    /// One object per row; empty with `--out`.
    #[schemars(with = "Vec<serde_json::Map<String, Value>>")]
    pub items: Items,
    /// Always `null`: one statement is one page.
    pub next: Option<String>,
    /// With `--out`: the file written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub out: Option<Written>,
    /// For the line above the table; not in the document.
    #[serde(skip)]
    pub connection: Connection,
    /// For the line below the table; not in the document.
    #[serde(skip)]
    pub summary: Summary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub enum SqlFormat {
    #[serde(rename = "bigbrotr.sql/1")]
    V1,
}

/// The file of `--out`.
#[derive(Debug, PartialEq, Eq, Serialize, JsonSchema)]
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
        ["UInt", "Int", "Float", "Decimal"]
            .iter()
            .any(|p| self.inner().starts_with(p))
    }

    /// The type without `Nullable(…)` and `LowCardinality(…)` around it.
    fn inner(&self) -> &str {
        let mut kind = self.kind.as_str();
        while let Some(inner) = ["Nullable(", "LowCardinality("]
            .iter()
            .find_map(|w| kind.strip_prefix(w).and_then(|k| k.strip_suffix(')')))
        {
            kind = inner;
        }
        kind
    }
}

/// The rows of a statement: the columns, then one value per column in each row.
#[derive(Debug, Default, PartialEq)]
pub struct Items {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Value>>,
}

impl Items {
    /// The answer in `ROWS_FORMAT`. No byte is a statement with no result set (`SET`): no column and no row. An answer
    /// in another form (a `FORMAT` clause of the statement) is refused, never read as rows.
    fn parse(bytes: &[u8]) -> Result<Items, Error> {
        let mut lines = bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty());
        let Some(names) = lines.next() else {
            return Ok(Items::default());
        };
        let names: Vec<String> = serde_json::from_slice(names).map_err(|_| other_form())?;
        let kinds: Vec<String> = lines
            .next()
            .and_then(|l| serde_json::from_slice(l).ok())
            .ok_or_else(other_form)?;
        if kinds.len() != names.len() {
            return Err(other_form());
        }
        let mut rows = lines
            .map(|l| match serde_json::from_slice::<Vec<Value>>(l) {
                Ok(row) if row.len() == names.len() => Ok(row),
                _ => Err(other_form()),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let columns: Vec<Column> = names
            .into_iter()
            .zip(kinds)
            .map(|(name, kind)| Column { name, kind })
            .collect();
        // A UInt64 or an Int64 fits a JSON number of `serde_json` exactly: it comes back as one, as ClickHouse 26.8
        // writes it by default.
        for (i, column) in columns.iter().enumerate() {
            if matches!(column.inner(), "UInt64" | "Int64") {
                for row in &mut rows {
                    if let Some(Value::String(text)) = row.get(i) {
                        let number = text
                            .parse::<u64>()
                            .map(Value::from)
                            .or_else(|_| text.parse::<i64>().map(Value::from));
                        if let (Ok(number), Some(cell)) = (number, row.get_mut(i)) {
                            *cell = number;
                        }
                    }
                }
            }
        }
        Ok(Items { columns, rows })
    }

    /// Each row as an object with the columns as keys, in their order: an item of the document, a line of JSONL.
    pub fn objects(&self) -> impl Iterator<Item = Object<'_>> {
        self.rows.iter().map(|values| Object {
            columns: &self.columns,
            values,
        })
    }

    /// A header line of the names, then one line per row; cells by `csv_cell`, `NULL` as ClickHouse writes it in CSV
    /// (`\\N`), lines ended by CRLF (RFC 4180).
    fn write_csv(&self, out: &mut impl Write) -> io::Result<()> {
        write_csv_line(out, self.columns.iter().map(|c| csv_cell(&c.name)))?;
        for row in &self.rows {
            let cells = row
                .iter()
                .map(|v| text(v).map_or_else(|| "\\N".to_owned(), |t| csv_cell(&t)));
            write_csv_line(out, cells)?;
        }
        Ok(())
    }
}

fn write_csv_line(out: &mut impl Write, cells: impl Iterator<Item = String>) -> io::Result<()> {
    let line: Vec<String> = cells.collect();
    out.write_all(line.join(",").as_bytes())?;
    out.write_all(b"\r\n")
}

/// The text of a value: a string as it is, a number, `true` or `false`, an array or object as its JSON; `None` is
/// `NULL`.
pub fn text(value: &Value) -> Option<std::borrow::Cow<'_, str>> {
    match value {
        Value::Null => None,
        Value::String(s) => Some(s.as_str().into()),
        other => Some(other.to_string().into()),
    }
}

/// A CSV cell (docs/spec/security.md#output): a text that starts with `=`, `+`, `-`, `@`, a tab or a carriage return
/// gets a leading `'`, so a spreadsheet never reads it as a formula; then a cell with a comma, a quote or a line end is
/// quoted, its quotes doubled (RFC 4180).
pub fn csv_cell(text: &str) -> String {
    let safe = if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{text}")
    } else {
        text.to_owned()
    };
    if safe.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", safe.replace('"', "\"\""))
    } else {
        safe
    }
}

/// One row as an object: the columns as keys in their order.
pub struct Object<'a> {
    columns: &'a [Column],
    values: &'a [Value],
}

impl Serialize for Object<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.columns.len()))?;
        for (column, value) in self.columns.iter().zip(self.values) {
            map.serialize_entry(&column.name, value)?;
        }
        map.end()
    }
}

impl Serialize for Items {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.rows.len()))?;
        for object in self.objects() {
            seq.serialize_element(&object)?;
        }
        seq.end()
    }
}
