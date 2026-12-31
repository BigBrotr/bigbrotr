//! `sql --dry-run` (docs/spec/api.md#sql-limits, "The cost before the run"): what a statement would read, from
//! `EXPLAIN` of ClickHouse as `reader`. The statement is never run. The engine evaluates its subqueries to plan it,
//! under the rights and the limits of `reader`.

use std::borrow::Cow;

use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

use super::{Cell, Rows, Summary, canonical, refuse_own_form, statement_error, whole_answers};
use crate::Error;
use crate::client::Client;

/// The tables of the record behind the scan views (docs/spec/data.md#views): too large to read whole.
const SCANNED: [&str; 2] = ["events", "presence_changes"];

/// The columns that let the engine skip parts of them: by the key, the partition or the least and the largest value.
const SKIPPING: [&str; 2] = ["kind", "created_at"];

/// What the statement would read, and the limits that its run would have. Nothing of the record is in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Estimate {
    /// One item per table that it would read, by name. ClickHouse estimates no read of `numbers()` or of a `system`
    /// table, and a `count()` that it answers from the metadata of a table reads no row: neither gives an item.
    pub tables: Vec<TableEstimate>,
    /// The data parts that the statement reads.
    pub parts: u64,
    /// At most: a `LIMIT` can stop the read before.
    pub rows: u64,
    /// The index marks of these parts that the statement reads.
    pub marks: u64,
    /// The rows that the subqueries of the statement read to make this estimate.
    pub subquery_rows: u64,
    /// The statement reads the events or the copies with no kind and no `created_at` range: add both.
    pub slow: bool,
    pub limits: Limits,
}

/// What the statement would read of one table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct TableEstimate {
    /// With its database, as a statement names it.
    pub table: String,
    /// The data parts of the table that the statement reads.
    pub parts: u64,
    /// The rows of the table that the statement reads.
    pub rows: u64,
    /// The index marks of these parts that the statement reads.
    pub marks: u64,
}

// docs/spec/api.md#sql-limits.
/// The limits of the profile `bb_reader` for one statement.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Limits {
    /// `max_execution_time`: a statement may raise it to 3,600 s.
    pub max_time_ms: u64,
    /// `max_memory_usage`
    pub max_memory_bytes: u64,
    /// `max_result_bytes`
    pub max_result_bytes: u64,
}

/// The estimate of `statement` for `reader`.
pub(super) async fn estimate(reader: &Client, statement: &str) -> Result<Estimate, Error> {
    let canonical = canonical(reader, "formatQuery", statement)
        .await
        .map_err(|e| syntax_error(statement_error(e)))?;
    refuse_own_form(&canonical)?;
    // The canonical text of a query starts with one of the two, whatever its first word was.
    let is_query = canonical.starts_with(b"SELECT") || canonical.starts_with(b"WITH");
    let client = whole_answers(reader);
    let mut rows = Rows::open(client.query_raw(&format!("EXPLAIN ESTIMATE {statement}")))
        .await
        .map_err(|e| if is_query { e } else { no_query(e) })?;
    let mut subquery_rows = 0;
    let mut read = |summary: &Summary| {
        // The engine counts the rows of its answer too.
        let own = summary.result_rows.unwrap_or(0);
        subquery_rows += summary.read_rows.unwrap_or(0).saturating_sub(own);
    };
    read(rows.summary());
    let mut tables = Vec::new();
    let mut scanned = Vec::new();
    while let Some(cells) = rows.next().await? {
        let cells: Vec<Cow<str>> = cells.iter().filter_map(Cell::text).collect();
        let [database, table, parts, rows, marks] = &cells[..] else {
            return Err(broken_estimate());
        };
        let number = |text: &str| text.parse().map_err(|_| broken_estimate());
        let name = format!("{database}.{table}");
        if SCANNED.contains(&table.as_ref()) {
            scanned.push(name.clone());
        }
        tables.push(TableEstimate {
            table: name,
            parts: number(parts)?,
            rows: number(rows)?,
            marks: number(marks)?,
        });
    }
    tables.sort_by(|a, b| a.table.cmp(&b.table));
    let mut slow = false;
    if !scanned.is_empty() {
        let explain = format!("EXPLAIN json = 1, indexes = 1 {statement}");
        let mut plan = Vec::new();
        let mut cursor = client
            .query_raw(&explain)
            .fetch_bytes("RawBLOB")
            .await
            .map_err(statement_error)?;
        while let Some(chunk) = cursor.next().await.map_err(statement_error)? {
            plan.extend_from_slice(&chunk);
        }
        read(&Summary::of(cursor.summary()));
        slow = is_scan(&plan, &scanned);
    }
    let sum = |of: fn(&TableEstimate) -> u64| tables.iter().map(of).sum();
    Ok(Estimate {
        parts: sum(|t| t.parts),
        rows: sum(|t| t.rows),
        marks: sum(|t| t.marks),
        tables,
        subquery_rows,
        slow,
        limits: limits(reader).await?,
    })
}

/// The limits as the engine has them for `reader`.
async fn limits(reader: &Client) -> Result<Limits, Error> {
    let (seconds, max_memory_bytes, max_result_bytes): (u64, u64, u64) = reader
        .query(
            "SELECT toUInt64(getSetting('max_execution_time')), toUInt64(getSetting('max_memory_usage')), \
             toUInt64(getSetting('max_result_bytes'))",
        )
        .fetch_one()
        .await
        .map_err(statement_error)?;
    Ok(Limits {
        max_time_ms: seconds.saturating_mul(1_000),
        max_memory_bytes,
        max_result_bytes,
    })
}

/// A read of one of `tables` in `plan`, the answer of `EXPLAIN json = 1, indexes = 1`, which no index narrows by a
/// column of `SKIPPING`. A whole read has its indexes there, with the condition `true`; a read of nothing (a subquery
/// that found no key) has none. The plan quotes the bytes of the literals raw, so it is not always UTF-8. A plan nested
/// deeper than `serde_json` reads (some 60 steps) gives `false`.
fn is_scan(plan: &[u8], tables: &[String]) -> bool {
    fn list(value: &Value) -> &[Value] {
        value.as_array().map_or(&[], Vec::as_slice)
    }
    fn scans(step: &Value, tables: &[String]) -> bool {
        let reads = step["Node Type"] == "ReadFromMergeTree"
            && tables.iter().any(|t| step["Description"] == t.as_str());
        let indexes = list(&step["Indexes"]);
        let narrowed = indexes
            .iter()
            .flat_map(|index| list(&index["Keys"]))
            .any(|key| SKIPPING.iter().any(|k| key == k));
        reads && !indexes.is_empty() && !narrowed
            || list(&step["Plans"]).iter().any(|s| scans(s, tables))
    }
    serde_json::from_str::<Value>(&String::from_utf8_lossy(plan))
        .is_ok_and(|plans| list(&plans).iter().any(|p| scans(&p["Plan"], tables)))
}

/// The syntax error of the engine without the query of `sql` that asked for it: `...: In scope SELECT
/// formatQuery('<the statement>'). (SYNTAX_ERROR) (version ...)`.
fn syntax_error(e: Error) -> Error {
    match e {
        Error::SqlFailed { detail, fix } => {
            let ends = detail
                .find(": In scope SELECT formatQuery(")
                .zip(detail.rfind(" (SYNTAX_ERROR)"));
            let detail = match ends {
                Some((from, to)) if from < to => {
                    format!("{}{}", &detail[..from], &detail[to..])
                }
                _ => detail,
            };
            Error::SqlFailed { detail, fix }
        }
        e => e,
    }
}

/// The error of a statement that is no query. For some (`SHOW`, `SET`, `DROP`) the engine names a syntax error in a
/// statement that has none; for the others (`INSERT`) its words are right.
fn no_query(e: Error) -> Error {
    match e {
        Error::SqlFailed { detail, .. } if detail.contains("(SYNTAX_ERROR)") => Error::SqlFailed {
            detail: "ClickHouse estimates only a SELECT, and the statement is none".to_owned(),
            fix: "give --dry-run a SELECT".to_owned(),
        },
        e => e,
    }
}

fn broken_estimate() -> Error {
    Error::SqlFailed {
        detail:
            "EXPLAIN ESTIMATE did not answer with a database, a table, its parts, rows and marks"
                .to_owned(),
        fix: "report it with the statement".to_owned(),
    }
}
