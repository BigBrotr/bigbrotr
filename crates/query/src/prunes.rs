//! The action of `bigbrotr prune` or `keep` that has not ended (docs/spec/data.md#prune-restart), as `status` and
//! `/v1/status` say it: until its end an answer can still hold a part of what it removes. Never what it removes: a person
//! can have asked to be taken out, and the status is for every reader.

use std::time::Duration;

use bigbrotr_core::doc::OpenPrune;
use bigbrotr_store::client::Client;
use tokio::time::timeout;

use crate::Query;

/// How long a screen waits for it (start value): one line of many. The table has a row for each action.
const WITHIN: Duration = Duration::from_secs(1);

/// The first action that has not ended; `None` with none, and when the engine does not say it in time.
pub async fn open_prune(ch: &Client) -> Option<OpenPrune> {
    let first = ch
        .query(
            "SELECT toString(what), toUnixTimestamp64Milli(at) FROM prune_log FINAL WHERE state = 'running' \
             ORDER BY id LIMIT 1",
        )
        .fetch_optional::<(String, i64)>();
    let (what, started_ms) = timeout(WITHIN, first).await.ok()?.ok()??;
    Some(OpenPrune { what, started_ms })
}

impl Query {
    /// `open_prune` of this record.
    pub async fn open_prune(&self) -> Option<OpenPrune> {
        open_prune(self.store.clickhouse()).await
    }
}
