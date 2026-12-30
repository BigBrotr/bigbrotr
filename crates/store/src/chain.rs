//! The chains of collect, one for each lane (docs/spec/flow.md#lanes). A chain fills an epoch from the rows of its
//! lane, seals it after the epoch length or when it is full (`Lane`), takes its number, commits it with retries, and
//! passes each acknowledgement back. One epoch is in flight; the next fills meanwhile, past its length too, and is
//! sealed when the chain is done (docs/spec/flow.md#epoch). The rows of cold months wait in `Cold` and join the epochs
//! that it fills. The census has a chain of its own (`census`).

pub mod census;
pub(crate) mod queue;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::Provenance;
use bigbrotr_core::permit::Permit;
use bigbrotr_core::verify::Admitted;
use bigbrotr_core::{Access, RelayId, unix_ms};
use futures_util::StreamExt;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

pub use self::queue::{Ended, Items, Rows, queues};
use crate::Error;
use crate::dedupe::{KnownId, Seen};
use crate::writer::{
    Ack, Acked, Change, CheckRow, Cold, Epoch, Hot, Lanes, Most, Retention, SampleRow, SessionRow,
    Stream, Transition, Writer,
};

/// The cold quota of a writer without a configuration.
pub const COLD_QUOTA_MAX: u64 = 512_000_000;
/// The first wait after a failed commit; each next failure doubles it, up to `RETRY_MAX`.
pub(crate) const RETRY_FIRST: Duration = Duration::from_millis(100);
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
    /// whose relay has `pinned` (docs/spec/collect.md#start-stop-crash). Each lane has a W of its own rows; that of the
    /// live lane is W, the one of the bulk lane says what history has stored. The epoch sealed next takes the highest W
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

/// The cold quota of a writer in bytes: one half of the total cold quota, which is 1/8 of the rest of the collector share
/// (docs/spec/flow.md#permits). Clones share it: the rest changes with the relays that collect finds.
#[derive(Clone, Debug)]
pub struct Quota(Arc<AtomicU64>);

impl Quota {
    pub fn new(bytes: u64) -> Quota {
        Quota(Arc::new(AtomicU64::new(bytes)))
    }

    /// From the next cold row on. The rows that wait stay: past a smaller quota the total holds until they went out.
    pub fn set(&self, bytes: u64) {
        self.0.store(bytes, Ordering::Relaxed);
    }

    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// What the chain reads besides the rows (`Writer::with_inputs`).
#[derive(Clone)]
pub struct Inputs {
    pub hot: Hot,
    pub cold_quota: Quota,
    pub clock: Arc<dyn Clock>,
    pub most: Most,
}

impl Default for Inputs {
    /// Every month hot, the largest quota, the wall clock.
    fn default() -> Inputs {
        Inputs {
            hot: Hot::Every,
            cold_quota: Quota::new(COLD_QUOTA_MAX),
            clock: Arc::new(Wall),
            most: Most::default(),
        }
    }
}

type InFlight = Pin<Box<dyn Future<Output = (Writer, Result<Ack, Error>)> + Send>>;

/// Runs the chains of both lanes, each in a task of its own, until their queues close and every row is acknowledged. At
/// its normal end the writer of collect sets the clean-stop mark, after the last acknowledged epoch of both; an error
/// of that write is the error of the run (docs/spec/statistics.md#clean-stop). An error of one chain (`lane`) ends the
/// other as a kill would. The writers end with the run: a resume after a pause needs a new `Store::collect_lock`,
/// whose first take clears the mark again.
///
/// ```compile_fail,E0382
/// # async fn f(store: bigbrotr_store::Store) -> Result<(), bigbrotr_store::Error> {
/// use bigbrotr_store::chain;
/// use bigbrotr_store::writer::Lanes;
/// let writers = store.collect_writers(store.collect_lock().await?).await?;
/// let acks = || Lanes::each(|_| tokio::sync::watch::channel(None).0);
/// let (told, _) = tokio::sync::mpsc::unbounded_channel();
/// let (_rows, items) = chain::queues(&writers);
/// chain::run(items, writers, acks(), told.clone()).await?;
/// let (_rows, items) = chain::queues(&writers);
/// chain::run(items, writers, acks(), told).await
/// # }
/// ```
pub async fn run(
    items: Lanes<Items>,
    writers: Lanes<Writer>,
    acks: Lanes<watch::Sender<Option<Ack>>>,
    told: mpsc::UnboundedSender<Acked>,
) -> Result<(), Error> {
    let mut chains = JoinSet::new();
    chains.spawn(lane(items.live, writers.live, acks.live, told.clone()));
    chains.spawn(lane(items.bulk, writers.bulk, acks.bulk, told));
    // Until the mark is set both keep their session: a lane that ends first leaves the collect lock to no other writer.
    let mut ended = Vec::with_capacity(2);
    while let Some(writer) = chains.join_next().await {
        match writer {
            Ok(writer) => ended.push(writer?),
            Err(e) => match e.try_into_panic() {
                Ok(panic) => std::panic::resume_unwind(panic),
                // Nothing aborts a chain but the end of this run.
                Err(_) => return Ok(()),
            },
        }
    }
    match ended.first() {
        Some(writer) => writer.mark_clean().await,
        None => Ok(()),
    }
}

/// The chain of the lane of `writer`: runs until `items` ends, then writes every cold, waiting and held row in the
/// epochs that follow, commits the last one and returns the writer. A failed commit is sent again with growing waits,
/// and the open epoch takes rows meanwhile until it is full: a slow chain costs delay in its lane alone, and its
/// producer waits only at the bound of one epoch. The writer publishes the seal time of the epoch in flight from its take
/// to its acknowledgement (`Writer::chain_running`). `told` gets what each epoch tells once it is acknowledged, before
/// its `Ack`: with no reader of it history would not see its own sessions, so every chain says where it goes. `Err(CollectLocked)` at once when another process holds the collect lock, and `Err(CollectFenced)`
/// when a take of the lock again finds another fence token: collect exits 1 (docs/spec/collect.md#role,
/// #collect-fence). So does `Err(NotSynced)`, when `migrate` turned the synced inserts off beside a collect with no
/// call: its next start proves the disk again (docs/spec/flow.md#one-sync). So does `Err(ProvenanceOffRow)`: an `Item::Announced`, `Item::Sample`, `Item::Transition` or
/// `Item::Retention` to a writer with provenance `off`, a bug of the producer, ends the run at once, as a kill would:
/// the rows of the open epoch are not written, and an epoch in flight is cut off and recovered after the restart. A
/// transition or a horizon of another relay than its session's ends the run at the commit of its epoch, with
/// `Err(NoOkFinalRow)`.
pub async fn lane(
    mut items: impl futures_util::Stream<Item = Item> + Unpin,
    writer: Writer,
    acks: watch::Sender<Option<Ack>>,
    told: mpsc::UnboundedSender<Acked>,
) -> Result<Writer, Error> {
    let Inputs { clock, .. } = writer.inputs.clone();
    let mut cold = Cold::of(&writer);
    let (lane, bodies) = (writer.lane, writer.bodies.clone());
    let mut beside = bodies.acks_beside(lane);
    let provenance = writer.provenance;
    let mut open = Epoch::new(0, provenance);
    let mut idle = Some(writer);
    let mut chain: Option<InFlight> = None;
    let deadline = |from: i64| from + i64::try_from(lane.epoch().as_millis()).unwrap_or(i64::MAX);
    let mut due_at = deadline(clock.now_ms());
    let (mut due, mut closed, mut done) = (false, false, false);
    let mut w_ms = 0;
    loop {
        // Read before the bodies that the other lane has not acknowledged: an acknowledgement after them wakes the
        // loop.
        beside.borrow_and_update();
        // The epoch is due and no chain is in flight: seal it and start its chain. A full one, and after the close every
        // one until no cold or held row is left, goes before its time, but one that no row could join: it waits for the
        // other lane.
        let early = closed || cold.is_full(&open);
        if !done
            && (due || (early && !(open.is_empty() && cold.only_waits())))
            && let Some(mut w) = idle.take()
        {
            let now = clock.now_ms();
            cold.fill(&mut open, now, closed);
            open.seal(now, w_ms);
            let mut sealed = std::mem::replace(&mut open, Epoch::new(0, provenance));
            bodies.sealed(lane, sealed.body_ids());
            // The take: the governor reads the age of the chain from it, which only grows while the chain stalls.
            w.taken.send_replace(Some(sealed.sealed_at()));
            // The epoch ends with its commit: the permits of its rows return with the acknowledgement.
            let told = told.clone();
            chain = Some(Box::pin(async move {
                let ack = commit_until_acked(&mut w, &mut sealed).await;
                if ack.is_ok() {
                    // A scheduler that has ended reads nothing.
                    let _ = told.send(std::mem::take(&mut w.last));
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
            && let Some(mut w) = idle
        {
            // Every epoch is acknowledged and no row is left: nothing of this lane can still come
            // (docs/spec/statistics.md#clean-stop). A reader of the acks sees it by their end: a stop that waits for the
            // disk from here on leaves no row behind.
            drop(acks);
            let mut wait = RETRY_FIRST;
            while let Err(e) = w.settle_all().await {
                again(e, 0, &mut wait).await?;
            }
            return Ok(w);
        }
        tokio::select! {
            item = items.next(), if !closed && !cold.is_full(&open) => {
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
            () = clock.until(due_at), if !due && !closed => due = true,
            // The sender is in `bodies`: no end.
            _ = beside.changed(), if closed || cold.is_full(&open) => {}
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
                bodies.acknowledged(lane);
                // The `pinned` times that the epoch wrote are now in the cursor rows.
                cold.acknowledged();
                acks.send_replace(Some(ack));
            }
        }
    }
}

/// The ack of `epoch`, or `CollectLocked`, `CollectFenced`, `NotSynced`, `ProvenanceOffRow` or `NoOkFinalRow`: the
/// errors that a retry cannot clear.
/// Its number is taken once, from its seal time: each retry of the commit sends the epoch under the same number.
async fn commit_until_acked(w: &mut Writer, epoch: &mut Epoch) -> Result<Ack, Error> {
    let mut wait = RETRY_FIRST;
    loop {
        match numbered_commit(w, epoch).await {
            Ok(ack) => return Ok(ack),
            Err(e) => again(e, epoch.number(), &mut wait).await?,
        }
    }
}

/// The wait before the next try of what failed with `e`; an error that a retry cannot clear comes back at once.
pub(crate) async fn again(e: Error, epoch: u64, wait: &mut Duration) -> Result<(), Error> {
    match e {
        Error::CollectLocked
        | Error::CollectFenced
        | Error::NotSynced { .. }
        | Error::ProvenanceOffRow { .. }
        | Error::NoOkFinalRow { .. } => Err(e),
        e => {
            tracing::warn!(epoch, error = %e, wait_ms = wait.as_millis(), "epoch not acknowledged; sent again after the wait");
            tokio::time::sleep(*wait).await;
            *wait = (*wait * 2).min(RETRY_MAX);
            Ok(())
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
