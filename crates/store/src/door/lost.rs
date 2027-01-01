//! Writes where the record lost what it had (`not_read`): what a reading said of it before counts no more, so history reads
//! there again. The view `lost`, and `presence` in Rust, say which readings these are.

use std::time::SystemTime;

use bigbrotr_core::clock;
use bigbrotr_core::{KindRuns, Window, unix_ms};

use crate::{Error, Store, ch_error};

/// The readings that were under way between the two moments of `ended_ms` say nothing of the events of `kinds` that
/// were created in `created`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotRead {
    pub created: Window,
    pub kinds: KindRuns,
    pub ended_ms: (i64, i64),
    /// `rule`, `part lost` or `copy damaged`.
    pub why: &'static str,
}

impl NotRead {
    /// What is not kept any more, of all that was read up to `now`.
    pub(crate) fn by_rule(created: Window, kinds: KindRuns, now: SystemTime) -> NotRead {
        NotRead {
            created,
            kinds,
            ended_ms: (0, unix_ms(now).max(0)),
            why: "rule",
        }
    }
}

/// Writes that the record lost something. Twice the same is one.
pub async fn not_read(store: &Store, lost: &[NotRead]) -> Result<(), Error> {
    if lost.is_empty() {
        return Ok(());
    }
    let now = clock::now_ms();
    let row = |lost: &NotRead| {
        let kinds: Vec<String> = (lost.kinds.runs().iter())
            .map(|[a, b]| format!("({a}, {b})"))
            .collect();
        format!(
            "({}, {}, [{}], fromUnixTimestamp64Milli({}), fromUnixTimestamp64Milli({}), '{}', fromUnixTimestamp64Milli({now}))",
            lost.created.t_from,
            lost.created.t_to,
            kinds.join(", "),
            lost.ended_ms.0,
            lost.ended_ms.1,
            lost.why
        )
    };
    let rows: Vec<String> = lost.iter().map(row).collect();
    let sql = format!(
        "INSERT INTO not_read (created_from, created_to, kinds, ended_from, ended_to, why, at) VALUES {}",
        rows.join(", ")
    );
    (store.clickhouse().query(&sql).execute().await).map_err(ch_error("write what was lost"))
}
