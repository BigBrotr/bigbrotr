//! The queue of each lane, between the producer of collect and the chain of that lane (docs/spec/flow.md#lanes). A
//! send never waits, so a full lane never holds a row of the other; the producer asks for room before it takes more
//! work of a lane (`Rows::room`), so the rows that wait stay few.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use bigbrotr_core::Level;
use futures_util::Stream;
use tokio::sync::{mpsc, watch};

use super::Item;
use crate::dedupe::Seen;
use crate::writer::{Bodies, Lane, Lanes, Writer};

/// The rows of a queue at which it has no room (start value). The rows of the work taken before go past it.
const QUEUE_ROWS: usize = 1_000;

/// The end of the producer: it closes with the last clone.
#[derive(Clone)]
pub struct Rows {
    queues: Lanes<Queue>,
    bodies: Bodies,
}

#[derive(Clone)]
struct Queue {
    items: mpsc::UnboundedSender<Item>,
    queued: Arc<watch::Sender<usize>>,
}

/// The end of the chain of a lane.
pub struct Items {
    items: mpsc::UnboundedReceiver<Item>,
    queued: Arc<watch::Sender<usize>>,
}

/// The queues of the chains of `writers`, which `chain::run` empties.
pub fn queues(writers: &Lanes<Writer>) -> (Rows, Lanes<Items>) {
    let ends = Lanes::each(|_| {
        let (tx, rx) = mpsc::unbounded_channel();
        let queued = Arc::new(watch::Sender::new(0));
        let queue = Queue {
            items: tx,
            queued: Arc::clone(&queued),
        };
        (queue, Items { items: rx, queued })
    });
    let (live, bulk) = (ends.live, ends.bulk);
    let rows = Rows {
        queues: Lanes {
            live: live.0,
            bulk: bulk.0,
        },
        bodies: writers.live.bodies.clone(),
    };
    let items = Lanes {
        live: live.1,
        bulk: bulk.1,
    };
    (rows, items)
}

/// The producer's end with no chain behind it, and what it sends to both lanes in one order (`testkit::rows`).
#[cfg(feature = "testkit")]
pub(crate) fn one_queue() -> (Rows, Items) {
    let (tx, rx) = mpsc::unbounded_channel();
    let queued = Arc::new(watch::Sender::new(0));
    let queues = Lanes::each(|_| Queue {
        items: tx.clone(),
        queued: Arc::clone(&queued),
    });
    let bodies = Bodies::new();
    (Rows { queues, bodies }, Items { items: rx, queued })
}

/// The chains have ended: no row goes in any more.
#[derive(Debug)]
pub struct Ended;

impl Rows {
    /// Sends `item` to the chain of its lane (`lane_of`), at once; a W to both. A body is known to both lanes from here
    /// on: a sighting of it that the producer sends later to the other lane waits for it.
    pub fn send(&self, item: Item) -> Result<(), Ended> {
        if let Item::Watermark(w_ms) = item {
            return Lane::ALL
                .into_iter()
                .try_for_each(|lane| self.put(lane, Item::Watermark(w_ms)));
        }
        let lane = lane_of(&item);
        if let Item::Copy(a, seen, _) = &item
            && !matches!(seen, Seen::Known { .. })
            && a.level() != Level::Skip
        {
            self.bodies.enter(lane, &a.event().id);
        }
        self.put(lane, item)
    }

    fn put(&self, lane: Lane, item: Item) -> Result<(), Ended> {
        let queue = self.queues.of(lane);
        queue.queued.send_modify(|n| *n += 1);
        queue.items.send(item).map_err(|_| Ended)
    }

    /// The rows sent to `lane` that its chain has not taken.
    pub fn queued(&self, lane: Lane) -> usize {
        *self.queues.of(lane).queued.borrow()
    }

    /// Resolves when the queue of `lane` has room, or its chain has ended.
    pub async fn room(&self, lane: Lane) {
        let queue = self.queues.of(lane);
        let mut queued = queue.queued.subscribe();
        tokio::select! {
            _ = queued.wait_for(|&n| n < QUEUE_ROWS) => {}
            () = queue.items.closed() => {}
        }
    }
}

/// The lane of the stream that the session of `item` belongs to (docs/spec/flow.md#lanes). A copy has it in the pool of
/// its permit. What no session of the live part sends is of history. So is a delete of `wanted` rows, which goes
/// behind the `neg` sighting that takes the place of such a row, and so are the `checks` rows of collect, which can
/// wait.
fn lane_of(item: &Item) -> Lane {
    match item {
        Item::Copy(.., permit) | Item::Raised(.., permit) => Lane::of_pool(permit.kind()),
        Item::Session(_, stream, _) => stream.lane(),
        Item::Announced { .. }
        | Item::Arrived(..)
        | Item::Check(_)
        | Item::Sample(_)
        | Item::Transition(_)
        | Item::Retention(_)
        | Item::Watermark(_) => Lane::Bulk,
    }
}

#[cfg(feature = "testkit")]
impl Items {
    /// The rows that wait in the queue.
    pub(crate) fn queued(&self) -> watch::Receiver<usize> {
        self.queued.subscribe()
    }
}

impl Stream for Items {
    type Item = Item;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Item>> {
        let item = ready!(self.items.poll_recv(cx));
        if item.is_some() {
            // A producer that waits for room wakes once, not at each row.
            self.queued.send_if_modified(|n| {
                *n -= 1;
                *n + 1 == QUEUE_ROWS
            });
        }
        Poll::Ready(item)
    }
}
