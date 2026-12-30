//! The census chain: takes the rows of the census into an open epoch, seals it every 10 s, commits it with retries
//! and passes each acknowledgement back. One census chain is in flight; the next epoch fills meanwhile. When it is
//! due before the chain is done, no row is taken: the census round waits, and no measurement is re-dated
//! (docs/spec/flow.md#path, step 11).

use std::future::Future;
use std::pin::Pin;

use tokio::sync::{mpsc, watch};

use super::{RETRY_FIRST, RETRY_MAX};
use crate::Error;
use crate::writer::{CensusAck, CensusEpoch, Writer};

/// The length of a census epoch in milliseconds, on the clock of the writer's inputs (docs/spec/code.md#roles).
pub const EPOCH_MS: i64 = 10_000;

type InFlight = Pin<Box<dyn Future<Output = (Writer, Option<CensusAck>)> + Send>>;

/// Runs until `rows` closes, then commits the open epoch and returns. Each message is a `CensusEpoch` that the census
/// filled; its rows join the open epoch, in the order they came. An epoch with no row is not sent. A failed commit is
/// sent again with growing waits; the clock of the writer's inputs (`Writer::with_inputs`) sets the seal times. It
/// returns with the epoch not acknowledged when `migrate` turned the synced inserts off beside a census with no call: the
/// role ends, and its next start proves the disk again (docs/spec/flow.md#one-sync).
pub async fn run(
    mut rows: mpsc::Receiver<CensusEpoch>,
    writer: Writer,
    acks: watch::Sender<Option<CensusAck>>,
) {
    let clock = writer.inputs.clock.clone();
    let mut number = 0;
    let mut open = CensusEpoch::new();
    let mut idle = Some(writer);
    let mut chain: Option<InFlight> = None;
    let mut due_at = clock.now_ms() + EPOCH_MS;
    let (mut due, mut closed) = (false, false);
    loop {
        if due && open.is_empty() {
            due_at = clock.now_ms() + EPOCH_MS;
            due = false;
        }
        if (due || closed)
            && !open.is_empty()
            && let Some(mut w) = idle.take()
        {
            number += 1;
            let mut sealed = std::mem::take(&mut open);
            sealed.set_number(number);
            chain = Some(Box::pin(async move {
                let ack = commit_until_acked(&mut w, &mut sealed).await;
                (w, ack)
            }));
            due_at = clock.now_ms() + EPOCH_MS;
            due = false;
        }
        if closed && chain.is_none() && open.is_empty() {
            return;
        }
        tokio::select! {
            epoch = rows.recv(), if !closed && !due => match epoch {
                Some(e) => open.absorb(e),
                None => closed = true,
            },
            () = clock.until(due_at), if !due && !closed => due = true,
            (w, ack) = async { match chain.as_mut() { Some(c) => c.await, None => std::future::pending().await } },
                if chain.is_some() => {
                chain = None;
                idle = Some(w);
                if ack.is_none() {
                    return;
                }
                acks.send_replace(ack);
            }
        }
    }
}

/// `None`: no retry can acknowledge it.
async fn commit_until_acked(w: &mut Writer, epoch: &mut CensusEpoch) -> Option<CensusAck> {
    let mut wait = RETRY_FIRST;
    loop {
        match w.commit_census(epoch).await {
            Ok(ack) => return Some(ack),
            Err(e @ Error::NotSynced { .. }) => {
                tracing::error!(epoch = epoch.number(), error = %e, "census epoch not acknowledged; the census ends");
                return None;
            }
            Err(e) => {
                tracing::warn!(epoch = epoch.number(), error = %e, wait_ms = wait.as_millis(), "census epoch not acknowledged; sent again after the wait");
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(RETRY_MAX);
            }
        }
    }
}
