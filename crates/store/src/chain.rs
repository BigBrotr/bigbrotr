//! The chain: fills an epoch from the rows of collect, seals it after the epoch length, 128 MB of `events` rows or
//! 1,000,000 rows, takes its number, commits it with retries, and passes each acknowledgement back. One epoch is in
//! flight; the next fills meanwhile, past its length too, and is sealed when the chain is done
//! (docs/spec/flow.md#epoch). The rows of cold months wait in `Cold` and join the epochs that it fills. The census has
//! a chain of its own (`census`).

pub mod census;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::Provenance;
use bigbrotr_core::permit::Permit;
use bigbrotr_core::verify::Admitted;
use bigbrotr_core::{Access, EventId, RelayId, unix_ms};
use tokio::sync::{mpsc, watch};

use crate::Error;
use crate::coverage::Closed;
use crate::dedupe::{KnownId, Seen};
use crate::writer::{
    Ack, Change, CheckRow, Cold, Epoch, Hot, Retention, SampleRow, SessionRow, Stream, Transition,
    Writer,
};

/// The shortest epoch; only the governor makes it longer (docs/spec/flow.md#epoch, "The epoch length").
pub const EPOCH_MIN: Duration = Duration::from_secs(2);
/// The total cold quota without a configuration: its upper bound (docs/spec/flow.md#permits).
pub const COLD_QUOTA_MAX: u64 = 512_000_000;
/// The first wait after a failed commit; each next failure doubles it, up to `RETRY_MAX`.
const RETRY_FIRST: Duration = Duration::from_millis(100);
const RETRY_MAX: Duration = Duration::from_secs(5);

/// One row for the open epoch, or the watermark of the producer.
#[derive(Debug)]
pub enum Item {
    /// A copy and the permit of its bytes, whose pool is that of its stream: the live part of an actor, recoveries too,
    /// takes from `Live`, every history session from `History`. The chain keeps the permit, shrunk to the bytes of the
    /// rows, until the epoch that writes them is acknowledged; a cold row moves those bytes to the total quota instead,
    /// unless the total holds (docs/spec/flow.md#permits, item 2; docs/spec/flow.md#cold-quota).
    Copy(Admitted, Seen, Permit),
    /// A body that is richer than the stored row of its id, which has this insert day, with the permit of its bytes: it
    /// goes as a copy (`Epoch::push_stored`).
    Raised(Admitted, u16, Permit),
    /// A `neg` sighting: the relay announced the id, whose body is stored or in an open epoch (`Epoch::push_announced`).
    Announced {
        id: KnownId,
        relay: RelayId,
        access: Access,
        recv_ms: i64,
    },
    /// An open row, or a final row, with the stream of its session, which a `req` row does not say (a walk or the
    /// recovery of a live gap), and the change of its relay's live `pos` that rides with it (`Change::Keep` for every
    /// other row): the final row and that change wait together for the cold rows of the relay received before
    /// the row ended, and go into one epoch (docs/spec/flow.md#cold-wait).
    Session(SessionRow, Stream, Change),
    /// The bodies of the `wanted` rows `(id, relay)` of these ids arrived: the rows go.
    Arrived(RelayId, Vec<EventId>),
    /// A `checks` row of one of collect's own connections (`Epoch::push_check`): into the open epoch.
    /// Boxed: a row is about ten times the size of the other items.
    Check(Box<CheckRow>),
    /// A sample of a session, sent before the final row of that session: it goes out with that row, never before it
    /// (docs/spec/data.md#samples). The samples of a session with no final row are never written.
    Sample(SampleRow),
    /// A `gone` or a `back` of a session, sent before the final row of that session: it goes out with that row when the
    /// row is `ok`, and never when it is not or does not come (docs/spec/data.md#transitions).
    Transition(Transition),
    /// The horizon that an audit session found, under the rule of `Transition`.
    Retention(Retention),
    /// W: the receive time in milliseconds up to which the producer has sent every live row of every relay. The
    /// rows it covers came before it on the channel, so they are in the open epoch, an earlier one or a cold buffer,
    /// whose relay has `pinned` (docs/spec/collect.md#start-stop-crash). The epoch sealed next takes the highest W
    /// received, 0 before any: only the producer knows which rows are still on their way, so the seal time is never
    /// W (docs/spec/collect.md, W).
    Watermark(i64),
}

/// The time of the chain: the seal time, which gives `ins`, the age of a cold buffer, and the deadline of an epoch.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
    /// Resolves once `now_ms` reaches `at_ms`.
    fn until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// The clock of a running collect: the wall clock, with tokio timers.
pub struct Wall;

impl Clock for Wall {
    fn now_ms(&self) -> i64 {
        unix_ms(SystemTime::now())
    }

    fn until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let wait = u64::try_from(at_ms - self.now_ms()).unwrap_or(0);
        Box::pin(tokio::time::sleep(Duration::from_millis(wait)))
    }
}

/// What the chain reads besides the rows (`Writer::with_inputs`).
#[derive(Clone)]
pub struct Inputs {
    /// The epoch length that the governor sends (`Governor::new`); a value under `EPOCH_MIN` gives `EPOCH_MIN`.
    pub epoch: watch::Receiver<Duration>,
    /// The hot months that the scheduler sends.
    pub hot: watch::Receiver<Hot>,
    /// The total cold quota in bytes: 1/8 of the rest of the collector share, at most `COLD_QUOTA_MAX`
    /// (docs/spec/flow.md#permits).
    pub cold_quota: u64,
    pub clock: Arc<dyn Clock>,
}

impl Default for Inputs {
    /// 2 s epochs, every month hot, the largest quota, the wall clock: the chain of a producer without a
    /// governor or a scheduler.
    fn default() -> Inputs {
        Inputs {
            epoch: watch::channel(EPOCH_MIN).1,
            hot: watch::channel(Hot::Every).1,
            cold_quota: COLD_QUOTA_MAX,
            clock: Arc::new(Wall),
        }
    }
}

type InFlight = Pin<Box<dyn Future<Output = (Writer, Result<Ack, Error>)> + Send>>;

/// Runs until `items` closes, then writes every cold and held row in the epochs that follow, commits the last one and
/// returns. A failed commit is sent again with growing waits, and the open epoch takes rows meanwhile until it is full:
/// a slow chain costs delay, and collect waits only at the bound of one epoch. The end does not wait for the `wanted`
/// keys that the writer holds for later epochs: their rows stay (docs/spec/flow.md#wanted-delete). Each epoch opens
/// with the length on the governor's channel at that moment. The writer publishes the seal time of the epoch in flight
/// from its take to its acknowledgement (`Writer::chain_running`). `closed_sessions` gets the closed sessions of each
/// epoch once it is acknowledged, before its `Ack`: with no reader of them history would not see its own sessions, so
/// every chain says where they go. `Err(CollectLocked)` at once when another process
/// holds the collect lock, and `Err(CollectFenced)` when a take of the lock again finds another fence token: collect
/// exits 1 (docs/spec/collect.md#role, #collect-fence). So does `Err(ProvenanceOffRow)`: an `Item::Announced`,
/// `Item::Sample`, `Item::Transition` or `Item::Retention` to a writer with provenance `off`, a bug of the producer,
/// ends the run at once, as a kill would: the rows of the open epoch are not written, and an epoch in flight is cut off
/// and recovered after the restart. A transition or a horizon of another relay than its session's ends the run at the
/// commit of its epoch, with `Err(NoOkFinalRow)`.
///
/// At its normal end the chain of collect sets the clean-stop mark, after its last acknowledged epoch; an error of
/// that write is the error of the run (docs/spec/statistics.md#clean-stop). The writer ends with the run: a resume
/// after a pause needs a new `Store::collect_lock`, whose first take clears the mark again.
///
/// ```compile_fail,E0382
/// # async fn f(store: bigbrotr_store::Store) -> Result<(), bigbrotr_store::Error> {
/// let writer = store.collect_writer(store.collect_lock().await?).await?;
/// let (_items, rx) = tokio::sync::mpsc::channel(1);
/// let (acks, _) = tokio::sync::watch::channel(None);
/// let (closed, _) = tokio::sync::mpsc::unbounded_channel();
/// bigbrotr_store::chain::run(rx, writer, acks.clone(), closed.clone()).await?;
/// let (_items, rx) = tokio::sync::mpsc::channel(1);
/// bigbrotr_store::chain::run(rx, writer, acks, closed).await
/// # }
/// ```
pub async fn run(
    mut items: mpsc::Receiver<Item>,
    writer: Writer,
    acks: watch::Sender<Option<Ack>>,
    closed_sessions: mpsc::UnboundedSender<Vec<Closed>>,
) -> Result<(), Error> {
    let Inputs {
        epoch: length,
        mut hot,
        clock,
        ..
    } = writer.inputs.clone();
    let mut cold = Cold::of(&writer);
    let provenance = writer.provenance;
    let mut open = Epoch::new(0, provenance);
    let mut idle = Some(writer);
    let mut chain: Option<InFlight> = None;
    let deadline = |from: i64| from + epoch_ms(*length.borrow());
    let mut due_at = deadline(clock.now_ms());
    let (mut due, mut closed, mut done) = (false, false, false);
    // The default inputs have no sender: `changed` would answer at once, every time.
    let mut hot_open = hot.has_changed().is_ok();
    let mut w_ms = 0;
    loop {
        // The epoch is due and no chain is in flight: seal it and start its chain. After the close, every epoch is
        // due until no cold or held row is left.
        if !done
            && (due || closed || open.full())
            && let Some(mut w) = idle.take()
        {
            let now = clock.now_ms();
            cold.fill(&mut open, now, closed);
            open.seal(now, w_ms);
            let mut sealed = std::mem::replace(&mut open, Epoch::new(0, provenance));
            // The take: the governor reads the age of the chain from it, which only grows while the chain stalls.
            w.taken.send_replace(Some(sealed.sealed_at()));
            // The epoch ends with its commit: the permits of its rows return with the acknowledgement.
            let closed_sessions = closed_sessions.clone();
            chain = Some(Box::pin(async move {
                let ack = commit_until_acked(&mut w, &mut sealed).await;
                if ack.is_ok() {
                    // A scheduler that has ended reads nothing.
                    let _ = closed_sessions.send(sealed.closed());
                }
                drop(sealed);
                (w, ack)
            }));
            due_at = deadline(now);
            due = false;
            done = closed && cold.is_empty();
        }
        if done
            && chain.is_none()
            && let Some(w) = idle
        {
            // Every epoch is acknowledged and no row is left: nothing of this writer can still come
            // (docs/spec/statistics.md#clean-stop). An error of the mark leaves it false.
            return w.mark_clean().await;
        }
        tokio::select! {
            item = items.recv(), if !closed && !open.full() => {
                let now = clock.now_ms();
                match item {
                    Some(Item::Copy(a, seen, permit)) => cold.copy(&mut open, a, seen, permit, now),
                    Some(Item::Raised(a, ins, permit)) => {
                        cold.raised(&mut open, a, ins, permit, now);
                    }
                    // No `neg` sighting, no sample and no gone record with provenance `off`
                    // (docs/spec/collect.md#nip77): a producer that sends one has a bug, and the chain ends before the
                    // row reaches an epoch, as a kill would.
                    Some(Item::Announced { .. }) if provenance == Provenance::Off => {
                        return Err(Error::ProvenanceOffRow { table: "sightings", rows: 1 });
                    }
                    Some(Item::Sample(_)) if provenance == Provenance::Off => {
                        return Err(Error::ProvenanceOffRow { table: "samples", rows: 1 });
                    }
                    Some(Item::Transition(_)) if provenance == Provenance::Off => {
                        return Err(Error::ProvenanceOffRow { table: "transitions", rows: 1 });
                    }
                    Some(Item::Retention(_)) if provenance == Provenance::Off => {
                        return Err(Error::ProvenanceOffRow { table: "retention", rows: 1 });
                    }
                    Some(Item::Announced { id, relay, access, recv_ms }) => {
                        cold.announced(&mut open, id, relay, access, recv_ms, now);
                    }
                    Some(Item::Session(s, _, pos)) => cold.session(&mut open, s, pos),
                    Some(Item::Arrived(relay, ids)) => cold.arrived(&mut open, relay, ids),
                    // A refused row is a fault of collect: the chain logs it and goes on.
                    Some(Item::Check(c)) => if let Err(e) = open.push_check(*c) {
                        tracing::error!(error = %e, "a checks row of collect refused");
                    },
                    Some(Item::Sample(s)) => cold.sample(s),
                    Some(Item::Transition(t)) => cold.transition(t),
                    Some(Item::Retention(r)) => cold.retention(r),
                    Some(Item::Watermark(ms)) => w_ms = w_ms.max(ms),
                    None => closed = true,
                }
            },
            changed = hot.changed(), if hot_open => match changed {
                Ok(()) => cold.set_hot(hot.borrow_and_update().clone()),
                Err(_) => hot_open = false,
            },
            () = clock.until(due_at), if !due && !closed => due = true,
            (w, ack) = async { match chain.as_mut() { Some(c) => c.await, None => std::future::pending().await } },
                if chain.is_some() => {
                chain = None;
                // Before the end of the flight: the governor sees this chain in flight or its time, never neither.
                if let Ok(a) = &ack {
                    let time = Duration::from_millis(u64::from(a.chain_ms));
                    w.times.send_modify(|t| t.push(time));
                }
                // Before the ack: a reader that sees the ack sees no epoch in flight.
                w.taken.send_replace(None);
                idle = Some(w);
                let ack = ack?;
                // The `pinned` times that the epoch wrote are now in the cursor rows.
                cold.acknowledged();
                acks.send_replace(Some(ack));
            }
        }
    }
}

/// The length of an epoch that opens now, in milliseconds: the governor's value, never under `EPOCH_MIN`.
fn epoch_ms(length: Duration) -> i64 {
    i64::try_from(length.max(EPOCH_MIN).as_millis()).unwrap_or(i64::MAX)
}

/// The ack of `epoch`, or `CollectLocked`, `CollectFenced`, `ProvenanceOffRow` or `NoOkFinalRow`: the errors that a
/// retry cannot clear.
/// Its number is taken once, from its seal time: each retry of the commit sends the epoch under the same number.
async fn commit_until_acked(w: &mut Writer, epoch: &mut Epoch) -> Result<Ack, Error> {
    let mut wait = RETRY_FIRST;
    loop {
        match numbered_commit(w, epoch).await {
            Ok(ack) => return Ok(ack),
            Err(
                e @ (Error::CollectLocked
                | Error::CollectFenced
                | Error::ProvenanceOffRow { .. }
                | Error::NoOkFinalRow { .. }),
            ) => {
                return Err(e);
            }
            Err(e) => {
                tracing::warn!(epoch = epoch.number(), error = %e, wait_ms = wait.as_millis(), "epoch not acknowledged; sent again after the wait");
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(RETRY_MAX);
            }
        }
    }
}

/// One commit of `epoch`, after the take of its number when it has none.
async fn numbered_commit(w: &mut Writer, epoch: &mut Epoch) -> Result<Ack, Error> {
    if epoch.number() == 0 {
        w.take_number(epoch).await?;
    }
    w.commit(epoch).await
}
