//! The reads of a table of the folder: the statement that cuts its rows into files, and the one that gives the rows of
//! a file (docs/spec/data.md#export).

use clickhouse::Row;
use serde::Deserialize;
use serde_json::Value;

use crate::Error;
use crate::io::folder::{Form, TABLES, Table};
use crate::stats::run::{self, Job};

/// A column of a store key: a number of a ClickHouse type, or an id or public key of 32 bytes.
#[derive(Clone, Copy)]
enum Key {
    Number(&'static str),
    Bytes,
}

/// Where the rows of a table of the folder come from.
pub(super) struct Source {
    pub table: &'static Table,
    /// The rows that a filter selects up to a cut: the columns of the folder, the store key as `k1`, `k2`, …, the
    /// bytes of a row as `weight`, its import run as `src`, and its `created_at` (0 for a table that has none).
    rows: &'static str,
    key: &'static [Key],
}

/// The sources, in the order of `TABLES`.
pub(super) const SOURCES: [Source; 6] = {
    use Key::{Bytes, Number};
    let [relays, sessions, samples, checks, events, sightings] = &TABLES;
    [
        Source {
            table: relays,
            rows: include_str!("sql/relays.sql"),
            key: &[Number("UInt32")],
        },
        Source {
            table: sessions,
            rows: include_str!("sql/sessions.sql"),
            key: &[Number("UInt32"), Number("Int8"), Number("UInt64")],
        },
        Source {
            table: samples,
            rows: include_str!("sql/samples.sql"),
            key: &[Number("UInt32"), Number("UInt64"), Bytes],
        },
        Source {
            table: checks,
            rows: include_str!("sql/checks.sql"),
            key: &[
                Number("Int8"),
                Number("UInt32"),
                Number("UInt32"),
                Number("Int64"),
                Number("UInt64"),
            ],
        },
        Source {
            table: events,
            rows: include_str!("sql/events.sql"),
            key: &[Number("UInt16"), Bytes, Number("UInt64"), Bytes],
        },
        Source {
            table: sightings,
            rows: include_str!("sql/sightings.sql"),
            key: &[
                Number("UInt64"),
                Bytes,
                Number("UInt32"),
                Number("Int8"),
                Number("UInt16"),
            ],
        },
    ]
};

/// The rows that a read selects: the filter, the insert days, and for a table of months the seconds of one month.
#[derive(Clone, Debug)]
pub(super) struct Select {
    pub kinds: Vec<u16>,
    pub from: u64,
    pub to: u64,
    /// The canonical relay; 0: every relay.
    pub relay: u32,
    pub first_ins: u16,
    pub as_of: u16,
}

/// One file of a table: the keys of its first and its last row, as the engine wrote them, and what is in it.
#[derive(Clone, Debug, Row, Deserialize)]
pub(super) struct Rows {
    first: Vec<String>,
    last: Vec<String>,
    pub rows: u64,
    /// Before compression.
    bytes: u64,
    pub created_from: u64,
    pub created_to: u64,
    pub srcs: Vec<u16>,
}

/// A row group of a Parquet file holds about this many bytes before compression, and at most `GROUP_ROWS` rows.
const GROUP_BYTES: u64 = 134_217_728;
const GROUP_ROWS: u64 = 1_000_000;

impl Rows {
    /// The rows of each row group but the last.
    fn group(&self) -> u64 {
        self.rows
            .div_ceil(self.bytes.div_ceil(GROUP_BYTES).max(1))
            .clamp(1, GROUP_ROWS)
    }
}

impl Source {
    /// The files of the rows of `select`, each of at most `file_bytes` before compression but for a row above it.
    pub(super) async fn files(
        &self,
        job: Job<'_>,
        select: &Select,
        form: Form,
        file_bytes: u64,
    ) -> Result<Vec<Rows>, Error> {
        let sql = self
            .fill(include_str!("sql/files.sql"), select, form)
            .replace("{{first}}", &self.texts("min"))
            .replace("{{last}}", &self.texts("max"));
        let mut params = params(select, None);
        params.push(("file_bytes", file_bytes.into()));
        run::rows(
            job,
            &sql,
            &params,
            &format!("export.{}.files", self.table.name),
        )
        .await
    }

    /// The statement that gives the rows of `file` in the order of the key, `None`: no row, only the columns; and its
    /// parameters.
    pub(super) fn file(
        &self,
        select: &Select,
        form: Form,
        file: Option<&Rows>,
    ) -> (String, Vec<(&'static str, Value)>) {
        let columns: Vec<&str> = self.table.columns(form).1.iter().map(|c| c.name).collect();
        let sql = self
            .fill(include_str!("sql/file.sql"), select, form)
            .replace("{{columns}}", &columns.join(", "))
            .replace(
                "{{group}}",
                &file.map_or(GROUP_ROWS, Rows::group).to_string(),
            )
            .replace(
                "{{range}}",
                &file.map_or_else(|| "0".to_owned(), |f| self.range(&f.first, &f.last)),
            );
        (sql, params(select, file))
    }

    /// The rows of `select` by the count of the engine.
    pub(super) async fn count(
        &self,
        job: Job<'_>,
        select: &Select,
        form: Form,
    ) -> Result<u64, Error> {
        let sql = self.fill(
            "SELECT count() FROM (\n{{rows}}\n) WHERE {{only}}",
            select,
            form,
        );
        let n: Vec<u64> = run::rows(
            job,
            &sql,
            &params(select, None),
            &format!("export.{}.count", self.table.name),
        )
        .await?;
        Ok(n.first().copied().unwrap_or(0))
    }

    /// The events of `select` below the level `full`, by level.
    pub(super) async fn levels(
        &self,
        job: Job<'_>,
        select: &Select,
    ) -> Result<Vec<(String, u64)>, Error> {
        let sql = self.fill(include_str!("sql/levels.sql"), select, Form::Parquet);
        run::rows(job, &sql, &params(select, None), "export.events.levels").await
    }

    /// The most rows of `select` that a read meets, from the indexes: no row is read.
    pub(super) async fn at_most(
        &self,
        job: Job<'_>,
        select: &Select,
        form: Form,
    ) -> Result<u64, Error> {
        let sql = self.fill(
            "EXPLAIN ESTIMATE SELECT count() FROM (\n{{rows}}\n) WHERE {{only}}",
            select,
            form,
        );
        let reads: Vec<(String, String, u64, u64, u64)> = run::rows(
            job,
            &sql,
            &params(select, None),
            &format!("export.{}.estimate", self.table.name),
        )
        .await?;
        Ok(reads
            .iter()
            .filter(|(_, table, ..)| table == self.table.name)
            .map(|(_, _, _, rows, _)| *rows)
            .max()
            .unwrap_or(0))
    }

    fn fill(&self, sql: &str, select: &Select, form: Form) -> String {
        // JSONL holds signed events, and only a full row is one.
        let only = if form == Form::Jsonl && self.table.name == "events" {
            "level = 'full'"
        } else {
            "1"
        };
        let entered = if select.relay == 0 {
            include_str!("sql/events_entered.sql")
        } else {
            include_str!("sql/events_entered_on_relay.sql")
        };
        sql.replace("{{rows}}", self.rows)
            .replace("{{entered}}", entered)
            .replace("{{key}}", &self.names())
            .replace("{{only}}", only)
    }

    /// `k1, k2, …`
    fn names(&self) -> String {
        let names: Vec<String> = (1..=self.key.len()).map(|n| format!("k{n}")).collect();
        names.join(", ")
    }

    /// The least or the greatest key as an array of texts, which `literal` reads.
    fn texts(&self, of: &str) -> String {
        let names = self.names();
        let texts: Vec<String> = (1..)
            .zip(self.key)
            .map(|(n, key)| match key {
                Key::Number(_) => format!("toString(tupleElement({of}(({names},)), {n}))"),
                Key::Bytes => format!("hex(tupleElement({of}(({names},)), {n}))"),
            })
            .collect();
        format!("[{}]", texts.join(", "))
    }

    /// The rows from the key `first` to the key `last`. The engine reads no index for a comparison of tuples, so the
    /// first two columns are compared alone too.
    fn range(&self, first: &[String], last: &[String]) -> String {
        let literals = |texts: &[String]| -> Vec<String> {
            self.key
                .iter()
                .zip(texts)
                .map(|(key, text)| literal(*key, text))
                .collect()
        };
        let (first, last) = (literals(first), literals(last));
        let mut range = format!(
            "({names},) >= ({},) AND ({names},) <= ({},)",
            first.join(", "),
            last.join(", "),
            names = self.names(),
        );
        if let ([a1, rest_a @ ..], [b1, rest_b @ ..]) = (&first[..], &last[..]) {
            range.push_str(&format!(" AND k1 >= {a1} AND k1 <= {b1}"));
            if let (Some(a2), Some(b2)) = (rest_a.first(), rest_b.first()) {
                range.push_str(&format!(
                    " AND (k1 > {a1} OR k2 >= {a2}) AND (k1 < {b1} OR k2 <= {b2})"
                ));
            }
        }
        range
    }
}

/// A value of a key as SQL, from the text that `Source::texts` made of it: digits, or hex.
fn literal(key: Key, text: &str) -> String {
    match key {
        Key::Number(kind) => format!("to{kind}({text})"),
        Key::Bytes => format!("toFixedString(unhex('{text}'), 32)"),
    }
}

/// The values of the parameters of `rows`. The kinds and the authors of `file` bound the requests of deletion that a
/// file of `events` reads: with one kind in the file, its authors are a range.
fn params(select: &Select, file: Option<&Rows>) -> Vec<(&'static str, Value)> {
    let mut kinds = ("0", "65535");
    let mut authors = ("00", "ff".repeat(32));
    if let Some((first, last)) = file.map(|f| (&f.first[..], &f.last[..]))
        && let ([kind, author, _, _], [last_kind, last_author, _, _]) = (first, last)
    {
        kinds = (kind, last_kind);
        if kind == last_kind {
            authors = (author, last_author.clone());
        }
    }
    vec![
        ("kinds", select.kinds.clone().into()),
        ("from", select.from.into()),
        ("to", select.to.into()),
        ("relay", select.relay.into()),
        ("first_ins", select.first_ins.into()),
        ("as_of", select.as_of.into()),
        ("kind_from", kinds.0.into()),
        ("kind_to", kinds.1.into()),
        ("author_from", authors.0.into()),
        ("author_to", authors.1.into()),
    ]
}
