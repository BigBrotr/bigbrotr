//! What ClickHouse merges comes onto the disk before it removes the sources (docs/spec/flow.md#one-sync). It syncs no
//! merged part, and removes the parts that a merge replaced after 480 s, whatever is on the disk by then.

use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, sleep_until};

use super::repair::{Blocks, synced};
use crate::client::Client;
use crate::disk_sync::DiskSync;
use crate::{Error, Store, ch_error};

/// The time without a call that ended well after which ClickHouse has to keep the sources of its merges (start value): a
/// quarter of the 480 s after which it removes them, so a call can take minutes.
pub const HOLD: Duration = Duration::from_secs(120);

/// The calls of maintain, one after the other until this is dropped. They wait for no tick: a tick writes to PostgreSQL,
/// which can be on the disk that hangs.
pub struct Synced {
    on_disk: watch::Receiver<Option<Blocks>>,
    task: JoinHandle<()>,
}

impl Synced {
    /// A call each `every` or when the one before it ends. While none has ended well for `hold`, from the begin of the
    /// last one that did, ClickHouse removes no part that a merge replaced.
    pub fn start(store: &Store, every: Duration, hold: Duration) -> Synced {
        let (seen, on_disk) = watch::channel(None);
        let (ch, disk) = (store.clickhouse().clone(), store.disk().clone());
        let task = tokio::spawn(calls(ch, disk, every, hold, seen));
        Synced { on_disk, task }
    }

    /// What the last call put on the disk; `None` when none has ended since the last question.
    pub fn next(&mut self) -> Option<Blocks> {
        match self.on_disk.has_changed() {
            Ok(true) => self.on_disk.borrow_and_update().clone(),
            _ => None,
        }
    }
}

impl Drop for Synced {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn calls(
    ch: Client,
    disk: DiskSync,
    every: Duration,
    hold: Duration,
    seen: watch::Sender<Option<Blocks>>,
) {
    // The begin of the last call that ended well. With none the sources are kept from now on: those of a merge before
    // this process can be near their end.
    let mut good: Option<Instant> = None;
    let mut is_told = false;
    // Also by a process before this one.
    let mut are_kept = true;
    loop {
        let begun = Instant::now();
        let mut keep_at = good.map_or(begun, |good| good + hold);
        let call = synced(&ch, &disk);
        tokio::pin!(call);
        let done = loop {
            tokio::select! {
                biased;
                done = &mut call => break done,
                () = sleep_until(keep_at) => {
                    are_kept = true;
                    if good.is_some() && !is_told {
                        tracing::warn!(for_s = hold.as_secs(), "no sync of the disk ended: ClickHouse keeps the parts that its merges replaced until one does");
                        is_told = true;
                    }
                    if let Err(e) = cleanup(&ch, "STOP").await {
                        tracing::warn!(error = %e, "ClickHouse did not take that it keeps the replaced parts; asked again");
                    }
                    // Again and again: a ClickHouse that started has forgotten it.
                    keep_at = Instant::now() + every;
                }
            }
        };
        match done {
            Ok(blocks) => {
                good = Some(begun);
                if are_kept {
                    match cleanup(&ch, "START").await {
                        Ok(()) => (are_kept, is_told) = (false, false),
                        Err(e) => {
                            tracing::warn!(error = %e, "ClickHouse still keeps the replaced parts; asked again after the next sync");
                        }
                    }
                }
                seen.send_replace(Some(blocks));
            }
            Err(e) => {
                tracing::warn!(error = %e, "the disk did not take what ClickHouse merged; the next sync runs now");
            }
        }
        sleep(every.saturating_sub(begun.elapsed())).await;
    }
}

/// Stops or starts the removal of replaced parts in each table of the database.
async fn cleanup(ch: &Client, word: &str) -> Result<(), Error> {
    let at = "hold the replaced parts";
    let tables: Vec<String> = ch
        .query("SELECT name FROM system.tables WHERE database = currentDatabase() AND endsWith(engine, 'MergeTree')")
        .fetch_all()
        .await
        .map_err(ch_error(at))?;
    for table in tables {
        let sql = format!("SYSTEM {word} CLEANUP `{table}`");
        ch.query(&sql).execute().await.map_err(ch_error(at))?;
    }
    Ok(())
}
