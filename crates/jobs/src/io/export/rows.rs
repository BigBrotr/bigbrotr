//! The reads of a table of the folder: the statement that cuts its rows into files, and the one that gives the rows of
//! a file (docs/spec/data.md#export).

use std::sync::Arc;

use bigbrotr_store::coverage::ASKED;
use clickhouse::{Row, RowOwned, RowRead};
use serde::Deserialize;
use serde_json::Value;

use super::requests::{self, Session};
use crate::Error;
use crate::io::folder::{Form, TABLES, Table};
use crate::stats::run::{self, Job};

/// A column of a store key: a number of a ClickHouse type, or an id or public key of 32 bytes.
#[derive(Clone, Copy)]
pub(super) enum Key {
    Number(&'static str),
    Bytes,
}

/// Where the rows of a table of the folder come from.
pub(super) struct Source {
    pub table: &'static Table,
    /// The rows that a filter selects up to a cut: the columns of the folder, the store key as `k1`, `k2`, …, the
    /// bytes of a row before compression as `weight` (`WEIGHT_MIN` or more), its import run as `src`, and its
    /// `created_at` (0 for a table that has none).
    pub rows: &'static str,
    pub key: &'static [Key],
    /// The keys, the weight and the level of the rows as the cut into files reads them, where `rows` reads more for them.
    pub cut: Option<&'static str>,
    /// True when `rows` can give one row twice, with one key: the reads take the first of each key.
    pub twice: bool,
}

/// The sources, in the order of `TABLES`.
pub(super) const SOURCES: [Source; 9] = {
    use Key::{Bytes, Number};
    let [
        relays,
        sessions,
        transitions,
        retention,
        samples,
        checks,
        events,
        asked,
        sightings,
    ] = &TABLES;
    [
        Source {
            table: relays,
            rows: include_str!("sql/relays.sql"),
            key: &[Number("UInt32")],
            cut: None,
            twice: false,
        },
        Source {
            table: sessions,
            rows: include_str!("sql/sessions.sql"),
            key: &[Number("UInt32"), Number("Int8"), Number("UInt64")],
            cut: None,
            twice: false,
        },
        Source {
            table: transitions,
            rows: include_str!("sql/transitions.sql"),
            key: &[Number("UInt64"), Bytes, Number("UInt32"), Number("Int64")],
            cut: None,
            twice: false,
        },
        Source {
            table: retention,
            rows: include_str!("sql/retention.sql"),
            key: &[Number("UInt32"), Number("Int64"), Number("UInt64")],
            cut: None,
            twice: false,
        },
        Source {
            table: samples,
            rows: include_str!("sql/samples.sql"),
            key: &[Number("UInt32"), Number("UInt64"), Bytes],
            cut: None,
            twice: false,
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
            cut: None,
            twice: true,
        },
        Source {
            table: events,
            rows: include_str!("sql/events.sql"),
            key: &[Number("UInt16"), Bytes, Number("UInt64"), Bytes],
            cut: None,
            twice: false,
        },
        Source {
            table: asked,
            rows: include_str!("sql/events.sql"),
            key: &[Number("UInt16"), Bytes, Number("UInt64"), Bytes],
            cut: Some(requests::CUT),
            twice: false,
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
            cut: None,
            twice: false,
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
    /// The secret paths of the relay URLs are replaced.
    pub public: bool,
    /// The parameters that only one source names.
    pub own: Vec<(&'static str, Value)>,
    /// Of the requests: the session of the engine whose tables hold them.
    pub session: Option<Arc<Session>>,
}

#[cfg(test)]
impl Select {
    /// Every row of the record.
    pub(super) fn everything() -> Select {
        Select {
            kinds: Vec::new(),
            from: 0,
            to: u64::MAX,
            relay: 0,
            first_ins: 0,
            as_of: u16::MAX,
            public: false,
            own: Vec::new(),
            session: None,
        }
    }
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

/// A file ends where the bytes of the rows before compression pass a multiple of this. It is one row group, which the
/// engine holds in memory (docs/spec/data.md#export).
const FILE_BYTES: u64 = 134_217_728;
/// The rows of one step of the cut into files.
const STEP_ROWS: u64 = 1_000_000;
/// No row weighs less, so a whole step is longer than a file: each step ends one file at least.
const WEIGHT_MIN: u64 = 135;
const _: () = assert!(STEP_ROWS * WEIGHT_MIN > FILE_BYTES + WEIGHT_MIN);
/// The ids of a relay in one span of `created_at`: a set of `IN`, which never spills to disk and takes four times the
/// memory above 524,288 ids.
const SPAN_IDS: u64 = 500_000;
/// The table of the requests outside the filter.
pub(super) const REQUESTS: &str = "requests";

impl Source {
    /// The table that the rows come from.
    pub(super) fn stored(&self) -> &'static str {
        match self.table.name {
            REQUESTS => "events",
            "follows" | "follow_span" => "list_span",
            _ => self.label(),
        }
    }

    /// The name of its files, with no folder: in the statements that read the rows, their log and their errors.
    pub(super) fn label(&self) -> &'static str {
        let name = self.table.name;
        name.rsplit_once('/').map_or(name, |(_, last)| last)
    }

    /// `select` in parts that a statement can read in the memory of a job: the events of one relay in spans of
    /// `created_at`, any other rows in one part. None for the requests of a folder that can lack none.
    pub(super) async fn spans(&self, job: Job<'_>, select: &Select) -> Result<Vec<Select>, Error> {
        if self.table.name == REQUESTS && select.session.is_none() {
            return Ok(Vec::new());
        }
        if select.relay == 0 || self.table.name != "events" {
            return Ok(vec![select.clone()]);
        }
        let mut params = self.params(select, None);
        params.push(("span_ids", SPAN_IDS.into()));
        let spans: Vec<(u64, u64)> = run::rows(
            job,
            include_str!("sql/spans.sql"),
            &params,
            "export.events.spans",
        )
        .await?;
        Ok(spans
            .into_iter()
            .map(|(from, to)| Select {
                from,
                to,
                ..select.clone()
            })
            .collect())
    }

    /// The files of the rows of `select`, in steps: the last file of a whole step may go on after it, so the next step
    /// starts where the file before that one ended.
    pub(super) async fn files(
        &self,
        job: Job<'_>,
        select: &Select,
        form: Form,
    ) -> Result<Vec<Rows>, Error> {
        let sql = include_str!("sql/files.sql").replace("{{rows}}", self.cut.unwrap_or(self.rows));
        let sql = self
            .fill(&sql, select, form, "1")
            .replace("{{first}}", &self.texts("min"))
            .replace("{{last}}", &self.texts("max"));
        let kind = format!("export.{}.files", self.label());
        let (mut files, mut before) = (Vec::<Rows>::new(), 0_u64);
        loop {
            let after = files
                .last()
                .map_or_else(|| "1".to_owned(), |f| self.after(&f.last));
            let mut params = self.params(select, None);
            params.extend([
                ("before", Value::from(before)),
                ("step", STEP_ROWS.into()),
                ("file_bytes", FILE_BYTES.into()),
            ]);
            let sql = sql.replace("{{after}}", &after);
            let mut step: Vec<Rows> = read(job, select, &sql, &params, &kind).await?;
            let end = step.iter().map(|f| f.rows).sum::<u64>() < STEP_ROWS;
            if !end {
                step.pop();
            }
            before += step.iter().map(|f| f.bytes).sum::<u64>();
            files.extend(step);
            if end {
                return Ok(files);
            }
        }
    }

    /// Whether a folder of `form` has only the rows at `full`: JSONL holds signed events, and only a full row is one.
    pub(super) fn is_full_only(&self, form: Form) -> bool {
        form == Form::Jsonl && self.table.jsonl.is_some() && self.stored() == "events"
    }

    /// The statement that gives the rows of `file` in the order of the key, `None`: no row, only the columns; and its
    /// parameters. An event that came to `full` after the cut into files can be outside its `created_at`: it is left out,
    /// as it was then.
    pub(super) fn file(
        &self,
        select: &Select,
        form: Form,
        file: Option<&Rows>,
    ) -> (String, Vec<(&'static str, Value)>) {
        let columns: Vec<&str> = self.table.columns(form).1.iter().map(|c| c.name).collect();
        let mut range = file.map_or_else(|| "0".to_owned(), |f| self.range(&f.first, &f.last));
        if let Some(f) = file.filter(|_| self.is_full_only(form)) {
            // By the name of the key: the table of the requests has no other.
            range.push_str(&format!(
                " AND k3 BETWEEN {} AND {}",
                f.created_from, f.created_to
            ));
        }
        let sql = self
            .fill(include_str!("sql/file.sql"), select, form, &range)
            .replace("{{columns}}", &columns.join(", "));
        (sql, self.params(select, file))
    }

    /// Of `events`: the statement that gives the requests that name a row of `file` to the table `named`.
    pub(super) fn naming(
        &self,
        select: &Select,
        form: Form,
        file: &Rows,
    ) -> (String, Vec<(&'static str, Value)>) {
        let range = format!("{} AND {{{{only}}}}", self.range(&file.first, &file.last));
        let sql = include_str!("sql/requests_named.sql");
        (
            self.fill(sql, select, form, &range),
            self.params(select, Some(file)),
        )
    }

    /// Of `sightings`: the events that a sighting of this installation names (`true`) and the others, each with their
    /// count and with the own and the imported sightings of them.
    pub(super) async fn seen(
        &self,
        job: Job<'_>,
        select: &Select,
    ) -> Result<Vec<(bool, u64, u64, u64)>, Error> {
        let sql = self.fill(include_str!("sql/seen.sql"), select, Form::Parquet, "1");
        let params = self.params(select, None);
        run::rows(job, &sql, &params, "export.sightings.seen").await
    }

    /// The rows of `select` by the count of the engine.
    pub(super) async fn count(
        &self,
        job: Job<'_>,
        select: &Select,
        form: Form,
    ) -> Result<u64, Error> {
        let sql = if self.twice {
            "SELECT count() FROM (SELECT {{key}} FROM (\n{{rows}}\n) WHERE {{only}} ORDER BY {{key}} {{once}})"
        } else {
            "SELECT count() FROM (\n{{rows}}\n) WHERE {{only}}"
        };
        let sql = self.fill(sql, select, form, "1");
        let kind = format!("export.{}.count", self.label());
        let mut rows = 0;
        for span in self.spans(job, select).await? {
            let n: Vec<u64> = run::rows(job, &sql, &self.params(&span, None), &kind).await?;
            rows += n.iter().sum::<u64>();
        }
        Ok(rows)
    }

    /// The events of `select` below the level `full`, by level; a level can come more than once.
    pub(super) async fn levels(
        &self,
        job: Job<'_>,
        select: &Select,
    ) -> Result<Vec<(String, u64)>, Error> {
        let sql = include_str!("sql/levels.sql").replace("{{rows}}", self.cut.unwrap_or(self.rows));
        let sql = self.fill(&sql, select, Form::Parquet, "1");
        let kind = format!("export.{}.levels", self.label());
        let mut levels = Vec::new();
        for span in self.spans(job, select).await? {
            let params = self.params(&span, None);
            levels.extend(read::<(String, u64)>(job, select, &sql, &params, &kind).await?);
        }
        Ok(levels)
    }

    /// Of the sessions of `select`: the ok ones, the others, and the first and the last second that an ok one covers.
    pub(super) async fn covered(
        &self,
        job: Job<'_>,
        select: &Select,
    ) -> Result<(u64, u64, Option<u64>, Option<u64>), Error> {
        let sql = self.fill(include_str!("sql/covered.sql"), select, Form::Parquet, "1");
        let found = run::rows(
            job,
            &sql,
            &self.params(select, None),
            "export.sessions.covered",
        )
        .await?;
        Ok(found.into_iter().next().unwrap_or_default())
    }

    /// The most rows of `select` that a read meets, from the indexes: no row is read.
    pub(super) async fn at_most(
        &self,
        job: Job<'_>,
        select: &Select,
        form: Form,
    ) -> Result<u64, Error> {
        let sql = self.fill(
            // A count of a whole partition reads no row, and its estimate has none.
            "EXPLAIN ESTIMATE SELECT count() FROM (\n{{rows}}\n) WHERE {{only}} SETTINGS optimize_use_implicit_projections = 0",
            select,
            form,
            "1",
        );
        let reads: Vec<(String, String, u64, u64, u64)> = run::rows(
            job,
            &sql,
            &self.params(select, None),
            &format!("export.{}.estimate", self.label()),
        )
        .await?;
        Ok(reads
            .iter()
            .filter(|(_, table, ..)| table == self.stored())
            .map(|(_, _, _, rows, _)| *rows)
            .max()
            .unwrap_or(0))
    }

    /// The values of the parameters of `rows`. The authors of `file` bound the requests of deletion that a file of events
    /// reads: with one kind in the file, its authors are a range.
    fn params(&self, select: &Select, file: Option<&Rows>) -> Vec<(&'static str, Value)> {
        let mut authors = ("00", "ff".repeat(32));
        if let Some((first, last)) = file.map(|f| (&f.first[..], &f.last[..]))
            && let ([kind, author, _, _], [last_kind, last_author, _, _]) = (first, last)
            && kind == last_kind
        {
            authors = (author, last_author.clone());
        }
        let mut params = vec![
            ("kinds", select.kinds.clone().into()),
            ("from", select.from.into()),
            ("to", select.to.into()),
            ("relay", select.relay.into()),
            ("first_ins", select.first_ins.into()),
            ("as_of", select.as_of.into()),
            ("public", u8::from(select.public).into()),
            ("author_from", authors.0.into()),
            ("author_to", authors.1.into()),
        ];
        params.extend(select.own.iter().cloned());
        params
    }

    /// `range`: the rows of one file, which `rows` can name too.
    fn fill(&self, sql: &str, select: &Select, form: Form, range: &str) -> String {
        let own = match self.table.name {
            // With no session no table holds a request, and the only file has no row.
            REQUESTS if select.session.is_some() => include_str!("sql/requests_own.sql"),
            _ => include_str!("sql/events_own.sql"),
        };
        let only = if self.is_full_only(form) {
            "level = 'full'"
        } else {
            "1"
        };
        let entered = if select.relay == 0 {
            include_str!("sql/events_entered.sql")
        } else {
            include_str!("sql/events_entered_on_relay.sql")
        };
        let once = if self.twice { "LIMIT 1 BY {{key}}" } else { "" };
        sql.replace("{{rows}}", self.rows)
            .replace("{{own}}", own.trim_end())
            .replace("{{asked}}", ASKED)
            .replace("{{urls}}", include_str!("sql/urls.sql").trim_end())
            .replace("{{texts}}", include_str!("sql/texts.sql").trim_end())
            .replace("{{entered}}", entered)
            .replace("{{once}}", once)
            .replace("{{key}}", &self.names())
            .replace("{{range}}", range)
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

    /// The rows from the key `first` to the key `last`.
    fn range(&self, first: &[String], last: &[String]) -> String {
        format!(
            "{} AND {}",
            self.beside(">=", ">", first),
            self.beside("<=", "<", last)
        )
    }

    /// The rows after the key `last`.
    fn after(&self, last: &[String]) -> String {
        self.beside(">", ">", last)
    }

    /// The rows whose key is on the side `op` of `at`; `strict` is `op` without the equality. The engine reads no
    /// index for a comparison of tuples, so the first two columns are compared alone too.
    fn beside(&self, op: &str, strict: &str, at: &[String]) -> String {
        let at: Vec<String> = self
            .key
            .iter()
            .zip(at)
            .map(|(key, text)| literal(*key, text))
            .collect();
        let mut side = format!("({},) {op} ({},)", self.names(), at.join(", "));
        if let [a, rest @ ..] = &at[..] {
            side.push_str(&format!(" AND k1 {strict}= {a}"));
            if let [b, ..] = rest {
                side.push_str(&format!(" AND (k1 {strict} {a} OR k2 {strict}= {b})"));
            }
        }
        side
    }
}

/// A value of a key as SQL, from the text that `Source::texts` made of it: digits, or hex.
fn literal(key: Key, text: &str) -> String {
    match key {
        Key::Number(kind) => format!("to{kind}({text})"),
        Key::Bytes => format!("toFixedString(unhex('{text}'), 32)"),
    }
}

/// The rows of a statement on `select`, in its session when it has one.
async fn read<T: RowOwned + RowRead>(
    job: Job<'_>,
    select: &Select,
    sql: &str,
    params: run::Params<'_>,
    kind: &str,
) -> Result<Vec<T>, Error> {
    match &select.session {
        Some(session) => session.rows(job, sql, params, kind).await,
        None => run::rows(job, sql, params, kind).await,
    }
}
