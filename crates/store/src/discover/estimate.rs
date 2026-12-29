//! How large the reads of whole insert days are. These counts are an estimate of cost: they count the rows that a read
//! takes, unmerged ones too, and no answer gives them as a number of events. So this file, as
//! `crates/query/src/walk/estimate.rs` of the query core, may count with a plain `count()`
//! (docs/spec/data.md#exact-counts).

use serde::Deserialize;

use crate::{Error, Store, ch_error};

/// The rows of `events` of one kind.
#[derive(clickhouse::Row, Deserialize)]
pub(super) struct OfKind {
    pub kind: u16,
    pub rows: u64,
}

/// The rows of `events` of one kind and of the authors with one first byte.
#[derive(clickhouse::Row, Deserialize)]
pub(super) struct OfAuthors {
    pub kind: u16,
    pub author: u8,
    pub rows: u64,
}

const AT: &str = "count the events of whole days";

impl Store {
    /// The rows of each kind that meet `condition`, in the order of the kinds.
    pub(super) async fn rows_by_kind(&self, condition: &str) -> Result<Vec<OfKind>, Error> {
        self.pass_query(&format!(
            "SELECT kind, count() AS rows FROM events WHERE {condition} GROUP BY kind ORDER BY kind"
        ))
        .await?
        .fetch_all()
        .await
        .map_err(ch_error(AT))
    }

    /// The rows of `kinds` that meet `condition` by the first byte of the author, in the order of the key.
    pub(super) async fn rows_by_author(
        &self,
        condition: &str,
        kinds: &[u16],
    ) -> Result<Vec<OfAuthors>, Error> {
        if kinds.is_empty() {
            return Ok(Vec::new());
        }
        self.pass_query(&format!(
            "SELECT kind, reinterpretAsUInt8(substring(pubkey, 1, 1)) AS author, count() AS rows FROM events \
             WHERE {condition} AND kind IN ? GROUP BY kind, author ORDER BY kind, author"
        ))
        .await?
        .bind(kinds)
        .fetch_all()
        .await
        .map_err(ch_error(AT))
    }
}
