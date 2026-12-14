//! The chain: fills an epoch from the rows of collect, seals it after 2 s, 128 MB of `events` rows or 1,000,000
//! rows, commits it with retries, and passes each acknowledgement back. One epoch is in flight; the next fills
//! meanwhile and waits when it is due before the chain is done (docs/spec/flow.md#epoch).

use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::verify::Admitted;
use bigbrotr_core::{Access, RelayId};
use tokio::sync::{mpsc, watch};
use tokio::time::MissedTickBehavior;

use crate::dedupe::{KnownId, Seen};
use crate::writer::{Ack, CursorMove, Epoch, SessionRow, Writer};

/// The epoch length; only the governor makes it longer (v0.2).
pub const EPOCH_MIN: Duration = Duration::from_secs(2);
/// The first wait after a failed commit; each next failure doubles it, up to `RETRY_MAX`.
const RETRY_FIRST: Duration = Duration::from_millis(100);
const RETRY_MAX: Duration = Duration::from_secs(5);

/// One row for the open epoch, or the watermark of the producer.
#[derive(Debug)]
pub enum Item {
    Copy(Admitted, Seen),
    /// A `neg` sighting: the relay announced the id, whose body is stored or in an open epoch (`Epoch::push_announced`).
    Announced {
        id: KnownId,
        relay: RelayId,
        access: Access,
        recv_ms: i64,
    },
    Session(SessionRow),
    Cursor(CursorMove),
    /// W: the receive time in milliseconds up to which the producer has sent every live row of every relay. The
    /// rows it covers came before it on the channel, so they are in the open epoch or an earlier one. The epoch
    /// sealed next takes the highest W received, 0 before any: only the producer knows which rows are still on
    /// their way, so the seal time is never W (docs/spec/collect.md, W).
    Watermark(i64),
}

type InFlight = Pin<Box<dyn Future<Output = (Writer, Ack)> + Send>>;

/// Runs until `items` closes, then seals and commits the last epoch and returns. A failed commit is sent again with
/// growing waits: collect waits, because no row of the next epoch is read while that one is due.
pub async fn run(
    mut items: mpsc::Receiver<Item>,
    writer: Writer,
    acks: watch::Sender<Option<Ack>>,
) {
    let mut number = writer.next_epoch();
    let mut open = Epoch::new(number);
    let mut idle = Some(writer);
    let mut chain: Option<InFlight> = None;
    let mut tick = tokio::time::interval(EPOCH_MIN);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    tick.tick().await;
    let (mut due, mut closed, mut last_sealed) = (false, false, false);
    let mut w_ms = 0;
    loop {
        // The epoch is due and no chain is in flight: seal it and start its chain.
        if !last_sealed
            && (due || closed || open.full())
            && let Some(mut w) = idle.take()
        {
            open.seal(now_ms(), w_ms);
            number += 1;
            let sealed = std::mem::replace(&mut open, Epoch::new(number));
            chain = Some(Box::pin(async move {
                let ack = commit_until_acked(&mut w, &sealed).await;
                (w, ack)
            }));
            tick.reset();
            due = false;
            last_sealed = closed;
        }
        if last_sealed && chain.is_none() {
            return;
        }
        tokio::select! {
            item = items.recv(), if !closed && !due && !open.full() => match item {
                Some(Item::Copy(a, seen)) => open.push(a, seen),
                Some(Item::Announced { id, relay, access, recv_ms }) => open.push_announced(id, relay, access, recv_ms),
                Some(Item::Session(s)) => open.push_session(s),
                Some(Item::Cursor(c)) => open.push_cursor(c),
                Some(Item::Watermark(ms)) => w_ms = w_ms.max(ms),
                None => closed = true,
            },
            _ = tick.tick(), if !due && !closed => due = true,
            (w, ack) = async { match chain.as_mut() { Some(c) => c.await, None => std::future::pending().await } },
                if chain.is_some() => {
                chain = None;
                idle = Some(w);
                acks.send_replace(Some(ack));
            }
        }
    }
}

async fn commit_until_acked(w: &mut Writer, epoch: &Epoch) -> Ack {
    let mut wait = RETRY_FIRST;
    loop {
        match w.commit(epoch).await {
            Ok(ack) => return ack,
            Err(e) => {
                tracing::warn!(epoch = epoch.number(), error = %e, wait_ms = wait.as_millis(), "epoch not acknowledged; sent again after the wait");
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(RETRY_MAX);
            }
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}
