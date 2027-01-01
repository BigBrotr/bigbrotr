//! The record, or the events of a question, as the bytes of files: each table of `bb` as Parquet, and the signed events as
//! lines of JSON. A statement reads one partition of the record, so no memory holds more than that, and each event is in
//! one of them. The statements run under the limits of a job (docs/spec/flow.md#jobs-limits).

use std::collections::BTreeSet;

use bigbrotr_core::Kind;
use bigbrotr_core::clock;
use bigbrotr_core::filter::Filter;
use bigbrotr_core::policy::STANDING;
use bigbrotr_core::time::Partition;
use bigbrotr_core::url::HIDDEN_PATH;
use bigbrotr_store::client::{self, Bytes};
use bigbrotr_store::migrations::schema::View;
use bigbrotr_store::partition::{only, place};
use bigbrotr_store::{Error, Store};
use serde::Deserialize;

use crate::search::Question;
use crate::stored::{WITH_TEXT, hexes};
use crate::{Budget, Conditions, Kept, Query, ReadError};

/// The tables that are read by partition: the events and their copies by `created_at`, and what this installation did by
/// its own time. A question chooses rows of these alone.
pub const BY_MONTH: [&str; 4] = ["events", "copy_changes", "readings", "relay_checks"];
/// The views that give every row for an empty text, and with what they are asked for it.
const EVERY: [(&str, &str); 1] = [("relay_health_day", "(relay = '')")];

/// The columns of the tables of `bb` that name a relay by its URL.
const URLS: [&str; 3] = ["relay", "url", "alias_of"];

/// Nothing was done at a later time, and the engine has none for it.
const YEAR_3000: u64 = 32_503_680_000;

/// The threads of one statement, each with row groups of its own in memory (start value).
const THREADS: u8 = 4;

/// The events of a question, for files.
pub struct Export<'q> {
    query: &'q Query,
    of: Filter,
    words: Option<Question>,
    /// The URLs of the relay that was asked for.
    relay: Option<String>,
    whole_to_ms: i64,
    parts: Vec<Part>,
}

/// A partition of one of `BY_MONTH`.
#[derive(Clone, Debug, clickhouse::Row, Deserialize)]
pub struct Part {
    pub table: String,
    pub partition: u32,
    pub rows: u64,
    /// Another one as soon as a row came to the partition or went from it, and the same after a merge.
    state: String,
}

/// What the engine writes as one file.
#[derive(Clone, Debug)]
pub struct Statement {
    /// Its text and the state of the rows that it reads: a file of the same key holds the same rows.
    pub key: String,
    sql: String,
    kind: &'static str,
    form: &'static str,
}

impl Query {
    /// The events of `f`, whose `limit` counts for nothing here.
    pub async fn export(&self, f: &Filter) -> Result<Export<'_>, ReadError> {
        let words = f.words.as_deref().map(Question::parse).transpose()?;
        if words.is_some() {
            self.can_search(f).await?;
        }
        let mut export = Export {
            query: self,
            of: f.clone(),
            words,
            relay: self.urls_of(f, Budget::OPERATOR).await?,
            whole_to_ms: clock::now_ms(),
            parts: Vec::new(),
        };
        // Before the first file is read: what comes while the files are written is for the next run.
        export.parts = export.read_parts().await?;
        Ok(export)
    }
}

/// Whether a view of `bb` is a table, which can be read from its first row to its last.
pub fn is_table(view: &View) -> bool {
    let help = view.help.as_ref().filter(|_| view.name != "help");
    help.is_some_and(|help| help.parameters.is_none() || every(&view.name).is_some())
}

fn every(view: &str) -> Option<&'static str> {
    let asked = EVERY.iter().find(|(name, _)| *name == view);
    asked.map(|(_, asked)| *asked)
}

impl Export<'_> {
    pub fn store(&self) -> &Store {
        &self.query.store
    }

    /// Each row that the record held at this moment is in the files of this export, if nothing took it away since.
    pub fn whole_to_ms(&self) -> i64 {
        self.whole_to_ms
    }

    /// The tables that the question chooses rows of: a time and a relay alone say also which readings and checks.
    pub fn tables(&self) -> &'static [&'static str] {
        let of_events = Filter {
            since: None,
            until: None,
            relay: None,
            ..self.of.clone()
        };
        match of_events.is_all() {
            true => &BY_MONTH,
            false => &BY_MONTH[..2],
        }
    }

    /// The partitions of `table` that can have a row of the question, by time; the one of the profiles and the lists is the
    /// last.
    pub fn parts(&self, table: &str) -> impl Iterator<Item = &Part> {
        self.parts.iter().filter(move |part| part.table == table)
    }

    async fn read_parts(&self) -> Result<Vec<Part>, Error> {
        let sql = format!(
            "SELECT p.table AS table, toUInt32(p.partition_id) AS partition, sum(p.rows) AS rows, \
                    concat(toString(any(t.uuid)), ' ', toString(max(p.max_block_number)), ' ', \
                           toString(max(p.data_version))) AS state \
             FROM system.parts AS p INNER JOIN system.tables AS t ON t.database = p.database AND t.name = p.table \
             WHERE p.database = currentDatabase() AND p.table IN ('{}') AND p.active AND p.rows > 0 \
             GROUP BY p.table, p.partition_id",
            BY_MONTH.join("', '")
        );
        let parts = self.statement(&sql, "export.parts")?;
        let mut parts: Vec<Part> = parts.fetch_all().await.map_err(failed("export.parts"))?;
        parts.retain(|part| self.can_have(part.partition));
        parts.sort_by_key(|part| place(part.partition));
        Ok(parts)
    }

    fn can_have(&self, partition: u32) -> bool {
        let kinds = &self.of.kinds;
        let of_standing = |kind: &u16| STANDING.contains(&Kind(*kind));
        let Some(month) = Partition::new(partition) else {
            return kinds.is_empty() || kinds.iter().any(of_standing);
        };
        let time = month.seconds();
        (kinds.is_empty() || !kinds.iter().all(of_standing))
            && self.of.since.is_none_or(|since| since <= *time.end())
            && self.of.until.is_none_or(|until| until >= *time.start())
    }

    /// The events of `partition`, as a condition on a row of `events`. It names a time only where the question cuts the
    /// partition, so the next day of a question that ends now leaves the other months as they are.
    fn events(&self, partition: u32) -> String {
        let mut of = self.of.clone();
        if let Some(time) = Partition::new(partition).map(Partition::seconds) {
            of.since = of.since.filter(|since| since > time.start());
            of.until = of.until.filter(|until| until < time.end());
        }
        let asked = Conditions::new(&of, Kept::Any, self.words.as_ref());
        let mut all = format!("{} AND {asked}", only(partition));
        if !of.authors.is_empty() {
            let starts: BTreeSet<[u8; 4]> = (of.authors.iter())
                .filter_map(|key| key.0.first_chunk().copied())
                .collect();
            all += &format!(" AND pk4 IN ({})", hexes(starts.iter()));
        }
        if let Some(relay) = &self.relay {
            all += &format!(
                " AND (created_at, id) IN (\
                   SELECT created_at, id FROM bigbrotr.copy_changes WHERE {} AND change_number = 0 AND {relay})",
                only(partition)
            );
        }
        all
    }

    /// The copies of these events, as a condition on a row of `copy_changes`.
    fn copies(&self, partition: u32) -> String {
        let all = only(partition);
        if self.of.is_all() {
            return all;
        }
        format!(
            "{all} AND (created_at, id) IN (SELECT created_at, id FROM bigbrotr.events FINAL WHERE {})",
            self.events(partition)
        )
    }

    /// What was done at the asked time on the asked relay, as a condition on a row whose time is in `column`.
    fn done(&self, partition: u32, column: &str) -> String {
        let time = |s: u64| format!("toDateTime64({}, 3, 'UTC')", s.min(YEAR_3000));
        let Filter { since, until, .. } = self.of;
        let since = since.map(|since| format!("{column} >= {}", time(since)));
        let until = until.map(|until| format!("{column} < {}", time(until.saturating_add(1))));
        let all = [Some(only(partition)), since, until, self.relay.clone()];
        all.into_iter().flatten().collect::<Vec<_>>().join(" AND ")
    }

    /// The table `view` of `bb` as Parquet: the rows of `part`, or the whole of a table that is not read by partition.
    pub fn table(&self, view: &View, part: Option<&Part>) -> Statement {
        let has = |name: &str| view.columns.iter().any(|column| column.name == name);
        let columns: Vec<String> = (view.columns.iter())
            .map(|column| {
                let name = &column.name;
                let of = format!("t.{name}");
                let of = match name.as_str() {
                    name if URLS.contains(&name) => shown(&of),
                    // What a relay wrote can name its own address.
                    "text" | "value" if has("url") => format!(
                        "if({}, replaceAll({of}, extract(t.url, '^[a-z]+://[^/]+(/.+)$'), '{HIDDEN_PATH}'), {of})",
                        is_secret("t.url")
                    ),
                    _ => of,
                };
                format!("{of} AS {name}")
            })
            .collect();
        let of = part.map(|part| {
            let of = match part.table.as_str() {
                "events" => self.events(part.partition),
                "copy_changes" => self.copies(part.partition),
                "readings" => self.done(part.partition, "started_at"),
                _ => self.done(part.partition, "at"),
            };
            let of = quoted(&of);
            format!(
                "additional_table_filters = {{'bigbrotr.{}': {of}}}, ",
                part.table
            )
        });
        let sql = format!(
            "SELECT {} FROM bb.{}{} AS t \
             SETTINGS {}optimize_aggregation_in_order = 1, max_threads = {THREADS}, \
                      output_format_parquet_row_group_size_bytes = 67108864",
            columns.join(", "),
            view.name,
            every(&view.name).unwrap_or_default(),
            of.unwrap_or_default()
        );
        // The copies are of the events of a question, and the events of a relay are those of its copies.
        let states = part.map(|part| match part.table.as_str() {
            "copy_changes" => self.state(part.partition, &["events", "copy_changes"]),
            "events" if self.relay.is_none() => self.state(part.partition, &["events"]),
            "events" => self.state(part.partition, &["events", "copy_changes"]),
            table => self.state(part.partition, &[table]),
        });
        Statement {
            key: format!("{}\n{sql}", states.unwrap_or_default()),
            sql,
            kind: "export.table",
            form: "Parquet",
        }
    }

    /// The signed events of `part`, one on a line, as NIP-01 writes an event. `with_relays`: each with the relays on which
    /// this installation found it, when first and when last; what an import said of it is not among them.
    pub fn lines(&self, part: &Part, with_relays: bool) -> Statement {
        let events = format!(
            "SELECT id, pubkey, created_at, kind, tags, content, sig FROM bigbrotr.events FINAL \
             WHERE {} AND {WITH_TEXT}",
            self.events(part.partition)
        );
        let tables: &[&str] = match with_relays || self.relay.is_some() {
            true => &["events", "copy_changes"],
            false => &["events"],
        };
        let (relays, join, algorithm) = match with_relays {
            false => ("", String::new(), ""),
            true => (
                ", r.relays AS relays",
                format!(
                    " LEFT JOIN (\
                       SELECT c.created_at AS created_at, c.id AS id, \
                              groupArray(CAST((n.url, c.first, c.last), \
                                'Tuple(url String, first_seen_ms Int64, last_seen_ms Int64)')) AS relays \
                       FROM (\
                         SELECT created_at, id, relay_url_id, toUnixTimestamp64Milli(min(noticed_at)) AS first, \
                                toUnixTimestamp64Milli(max(noticed_at)) AS last \
                         FROM bigbrotr.copy_changes \
                         WHERE {} AND import_id = 0 AND change_number % 2 = 0 \
                         GROUP BY created_at, id, relay_url_id) AS c \
                       INNER JOIN (SELECT relay_url_id, {} AS url FROM bigbrotr.relay_names AS u) AS n \
                               ON n.relay_url_id = c.relay_url_id \
                       GROUP BY c.created_at, c.id) AS r ON r.created_at = e.created_at AND r.id = e.id",
                    self.copies(part.partition),
                    shown("u.url")
                ),
                ", join_algorithm = 'grace_hash'",
            ),
        };
        let sql = format!(
            "SELECT lower(hex(e.id)) AS id, lower(hex(e.pubkey)) AS pubkey, e.created_at AS created_at, e.kind AS kind, \
                    e.tags AS tags, e.content AS content, lower(hex(e.sig)) AS sig{relays} \
             FROM ({events}) AS e{join} \
             SETTINGS optimize_aggregation_in_order = 1, max_threads = {THREADS}, \
                      output_format_json_quote_64bit_integers = 0, output_format_json_escape_forward_slashes = 0, \
                      output_format_json_named_tuples_as_objects = 1{algorithm}"
        );
        Statement {
            key: format!("{}\n{sql}", self.state(part.partition, tables)),
            sql,
            kind: "export.lines",
            form: "JSONEachRow",
        }
    }

    /// The events of `part` that are in no line, because their text was not kept.
    pub async fn without_text(&self, part: &Part) -> Result<u64, Error> {
        let kind = "export.without_text";
        let sql = format!(
            "SELECT count() FROM bigbrotr.events FINAL WHERE {} AND NOT {WITH_TEXT}",
            self.events(part.partition)
        );
        let count = self.statement(&sql, kind)?;
        count.fetch_one().await.map_err(failed(kind))
    }

    /// The state of the rows of `partition` in `tables`.
    fn state(&self, partition: u32, tables: &[&str]) -> String {
        let of =
            |part: &&Part| part.partition == partition && tables.contains(&part.table.as_str());
        let states = self.parts.iter().filter(of);
        states
            .map(|part| format!("{} {}\n", part.table, part.state))
            .collect()
    }

    /// The bytes of the file of `of`, as they come.
    pub async fn read(&self, of: &Statement) -> Result<Bytes, Error> {
        let query = self.statement(&of.sql, of.kind)?;
        query.fetch_bytes(of.form).await.map_err(failed(of.kind))
    }

    /// The values of a question stand in the text, and a question mark of theirs is no place for a value.
    fn statement(&self, sql: &str, kind: &str) -> Result<client::Query, Error> {
        let sql = self.query.target.statement(sql).replace('?', "??");
        self.query.store.job_query(&sql, kind)
    }
}

/// The error of an answer that ended before its last byte.
pub fn cut(source: clickhouse::error::Error) -> Error {
    failed("export")(source)
}

fn failed(kind: &str) -> impl FnOnce(clickhouse::error::Error) -> Error {
    let at = format!("run the statement {kind}");
    move |source| Error::of_clickhouse(at, source)
}

/// The URL in `column` as others may read it: the secret path of a relay never leaves (`RelayUrl::shown`).
fn shown(column: &str) -> String {
    format!(
        "if({}, concat(extract({column}, '^[a-z]+://[^/]+'), '{HIDDEN_PATH}'), {column})",
        is_secret(column)
    )
}

fn is_secret(column: &str) -> String {
    format!("{column} IN (SELECT url FROM bigbrotr.relay_urls WHERE secret_path = 1)")
}

fn quoted(sql: &str) -> String {
    format!("'{}'", sql.replace('\\', "\\\\").replace('\'', "\\'"))
}
