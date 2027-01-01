//! What the record lost (`not_read`): what a reading said of it before counts no more, so history reads there again. The view
//! `lost`, and `presence` in Rust, say which readings these are.
//!
//! What a rule took is gone with its copies. What the engine lost is not: the collect that runs knows it from its memory and
//! goes on to call it known, so such a loss has no end until the next start of collect. And a copy says that its event is
//! stored, so history would never ask for a lost event again, and live would go on to write such copies. So the copies of
//! lost events go then, as a removal of each month (`What::Lost`), before history reads there again.

use std::time::SystemTime;

use bigbrotr_core::clock;
use bigbrotr_core::{KindRuns, Window, unix_ms};

use crate::client::Client;
use crate::pg::Again;
use crate::pg::rows::removal;
use crate::{Error, Store, ch_error};

/// The readings that were under way between the two moments of `ended_ms` say nothing of the events of `kinds` that
/// were created in `created`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotRead {
    pub created: Window,
    pub kinds: KindRuns,
    pub ended_ms: (i64, i64),
    /// `rule`, `events lost`, `copies lost` or `copy damaged`.
    pub why: &'static str,
}

/// The end of a loss that the running collect still knows: 2299-12-31, the last day that the type holds.
pub(crate) const COLLECT_STARTS: i64 = 10_413_705_600_000;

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
    let row = |lost: &NotRead| {
        let kinds: Vec<String> = (lost.kinds.runs().iter())
            .map(|[a, b]| format!("({a}, {b})"))
            .collect();
        format!(
            "SELECT toUInt64({}) AS created_from, toUInt64({}) AS created_to, [{}] AS kinds, \
               fromUnixTimestamp64Milli({}) AS ended_from, fromUnixTimestamp64Milli({}) AS ended_to, '{}' AS why",
            lost.created.t_from,
            lost.created.t_to,
            kinds.join(", "),
            lost.ended_ms.0,
            lost.ended_ms.1,
            lost.why
        )
    };
    let rows: Vec<String> = lost.iter().map(row).collect();
    write(store.clickhouse(), &rows.join(" UNION ALL ")).await
}

/// Writes the losses that `rows` selects, later than every row that is there, whatever the clock says: the newest row of a loss
/// stands.
async fn write(ch: &Client, rows: &str) -> Result<(), Error> {
    let sql = format!(
        "INSERT INTO not_read (created_from, created_to, kinds, ended_from, ended_to, why, at) \
         SELECT created_from, created_to, kinds, ended_from, ended_to, why, \
           greatest(fromUnixTimestamp64Milli({}), (SELECT max(at) FROM not_read) + toIntervalMillisecond(1)) FROM ({rows})",
        clock::now_ms()
    );
    (ch.query(&sql).execute().await).map_err(ch_error("write what was lost"))
}

/// The engine lost `lost`, and with it events of the partitions `months` whose copies can be there still. In this order: a
/// collect that starts between the two finds the copies named, and its next start ends the loss.
pub(crate) async fn events_lost(
    store: &Store,
    months: &[u32],
    lost: &[NotRead],
) -> Result<(), Error> {
    if !months.is_empty() {
        let now = clock::now();
        let (mut slot, seen) = store.pg_tx.lock().await;
        slot.run(Again::Always, seen, |mut c| async move {
            let asked = removal::events_lost(&mut c, months, now).await;
            (c, asked)
        })
        .await?;
    }
    not_read(store, lost).await
}

/// A collect begins, and has judged no event yet: what it reads from now on says something of what was lost.
pub(crate) async fn collect_starts(ch: &Client) -> Result<(), Error> {
    let sql = format!(
        "SELECT created_from, created_to, kinds, ended_from, fromUnixTimestamp64Milli({}) AS ended_to, why \
         FROM not_read AS l FINAL WHERE toUnixTimestamp64Milli(l.ended_to) = {COLLECT_STARTS}",
        clock::now_ms()
    );
    write(ch, &sql).await
}

/// Whether maintain takes copies out now whose event is lost: history would take it for stored. Not those that wait for the
/// next start of collect, as their time is read then.
pub async fn lone_copies_go(store: &Store) -> Result<bool, Error> {
    store
        .postgres_run(Again::Always, removal::lone_copies_go)
        .await
}
