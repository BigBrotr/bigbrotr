//! The page of the candidate queue (`relay list --candidates`, docs/spec/cli.md): the URLs found and not yet
//! validated, with their source and their validation state (docs/spec/census.md#validation). A candidate is not a
//! relay (docs/spec/api.md, Relay words), so it has a page of its own, in byte order of the URL.

use std::time::SystemTime;

use bigbrotr_core::doc::{Document, Network, schema_of};
use bigbrotr_core::unix_ms;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_postgres::Row as PgRow;

use super::{LookupError, cursor};
use crate::census_reads::{Word, get};
use crate::pg::Again;
use crate::pg::rows::candidate::Status;
use crate::{Error, Store, count, pg_error};

pub(crate) const DOCUMENT: Document = Document {
    name: "candidates",
    major: 1,
    schema: schema_of::<Candidates>,
};

/// One URL of the queue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Candidate {
    /// The canonical URL, as the URL rules gave it; text from a relay or an event, so a surface prints it inert.
    pub url: String,
    pub network: Network,
    /// Where the URL came from: `seed`, `operator`, `directory`, or the source of the event that named it.
    pub source: String,
    /// When the URL was found first, in Unix milliseconds.
    pub discovered_ms: i64,
    /// When a source named the URL last, in Unix milliseconds.
    pub last_mentioned_ms: i64,
    /// `waiting` for an attempt, or `expired`.
    pub status: Status,
    pub attempts: u16,
    /// The time of the next validation attempt; none when no attempt waits.
    pub next_attempt_ms: Option<i64>,
    /// The reason of the last attempt that failed.
    pub last_reason: Option<String>,
}

/// `bigbrotr.candidates/1`: a page of the queue, in byte order of the URL.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Candidates {
    pub format: CandidatesFormat,
    pub ok: bool,
    /// The candidates of the whole queue.
    pub matching: u64,
    /// The candidates of this page, in the order of the URL.
    pub items: Vec<Candidate>,
    /// The `--cursor` of the next page; `null` on the last one.
    pub next: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum CandidatesFormat {
    #[serde(rename = "bigbrotr.candidates/1")]
    V1,
}

/// The page after the cursor `after`, a `next` of an earlier page of this queue; a cursor of another list is
/// `Cursor`. One statement gives the count and the page, so `matching` is the queue that the page was cut from: the
/// count comes on every row, and on one row with no candidate when the page is empty.
pub(super) async fn candidates(
    store: &Store,
    limit: usize,
    after: Option<&str>,
) -> Result<Candidates, LookupError> {
    let limit = limit.max(1);
    let hash = cursor::hash(&cursor::Fields::from([("page", "candidates".into())]));
    let after: Option<String> = after.map(|c| cursor::key(c, &hash)).transpose()?;
    let take = i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX);
    let at = "read a page of the candidates";
    let rows = store
        .postgres_run(Again::Always, |c| {
            let after = after.as_deref();
            async move {
                c.query(
                    &format!(
                        "SELECT n.n, {COLUMNS} \
                     FROM (SELECT count(*) AS n FROM candidate) n \
                     LEFT JOIN LATERAL (SELECT * FROM candidate \
                                        WHERE $1::text IS NULL OR url COLLATE \"C\" > $1 \
                                        ORDER BY url COLLATE \"C\" LIMIT $2) p ON true"
                    ),
                    &[&after, &take],
                )
                .await
                .map_err(pg_error(at))
            }
        })
        .await?;
    let total: i64 = match rows.first() {
        Some(r) => get(r, 0, at)?,
        None => 0,
    };
    let mut items = Vec::new();
    for r in &rows {
        if get::<Option<String>>(r, 1, at)?.is_some() {
            items.push(of_row(r, at)?);
        }
    }
    let next = (items.len() > limit)
        .then(|| items.get(limit - 1).map(|i| cursor::next(&i.url, &hash)))
        .flatten();
    items.truncate(limit);
    Ok(Candidates {
        format: CandidatesFormat::V1,
        ok: true,
        matching: count(usize::try_from(total).unwrap_or(0)),
        items,
        next,
    })
}

/// The columns that `of_row` reads, from the second one on.
const COLUMNS: &str = "p.url, p.network, p.discovered_source, p.discovered_at, p.last_mentioned_at, \
     p.status, p.attempts, p.next_attempt_at, p.last_reason";

fn of_row(r: &PgRow, at: &str) -> Result<Candidate, Error> {
    let next: Option<SystemTime> = get(r, 8, at)?;
    Ok(Candidate {
        url: get(r, 1, at)?,
        network: get::<Word<Network>>(r, 2, at)?.0,
        source: get(r, 3, at)?,
        discovered_ms: unix_ms(get(r, 4, at)?),
        last_mentioned_ms: unix_ms(get(r, 5, at)?),
        status: get(r, 6, at)?,
        attempts: u16::try_from(get::<i16>(r, 7, at)?).unwrap_or(0),
        next_attempt_ms: next.map(unix_ms),
        last_reason: get(r, 9, at)?,
    })
}

/// The candidate `url`; `None` when it does not wait in the queue.
pub async fn one(store: &Store, url: &str) -> Result<Option<Candidate>, Error> {
    let at = "read a candidate";
    let sql = format!("SELECT 1::bigint, {COLUMNS} FROM candidate p WHERE p.url = $1");
    let sql = sql.as_str();
    let row = store
        .postgres_run(Again::Always, |c| async move {
            c.query_opt(sql, &[&url]).await.map_err(pg_error(at))
        })
        .await?;
    row.map(|r| of_row(&r, at)).transpose()
}

/// How many candidates each last reason has; `None`: the first try is to come.
pub async fn last_tries(store: &Store) -> Result<Vec<(Option<String>, u64)>, Error> {
    let at = "count the candidates by their last try";
    let sql = "SELECT last_reason, count(*) FROM candidate GROUP BY last_reason";
    let rows = store
        .postgres_run(Again::Always, |c| async move {
            c.query(sql, &[]).await.map_err(pg_error(at))
        })
        .await?;
    let of = |r: &PgRow| Ok((get(r, 0, at)?, get::<i64>(r, 1, at)?.unsigned_abs()));
    rows.iter().map(of).collect()
}
