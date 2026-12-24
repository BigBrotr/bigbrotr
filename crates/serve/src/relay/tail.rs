//! The live tail (docs/spec/api.md#archive-relay): one walker of a serve reads each acknowledged epoch once, while a
//! connection has an open subscription, and every such connection gets the events that arrived.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bigbrotr_query::live::{Arrived, Position};
use tokio::sync::{broadcast, watch};
use tokio::time::{MissedTickBehavior, interval, timeout};

use super::frame::Reason;
use crate::http::{App, Problem};

/// collect acknowledges an epoch about as often.
const EVERY: Duration = Duration::from_secs(2);
/// The batches that a connection may be behind (start value). Each has at most `BYTES`, or one event.
const BEHIND: usize = 16;
const BYTES: u64 = 256 * 1024;
/// The longest wait of a subscription for the first look of the walker.
const START_TIME: Duration = Duration::from_secs(10);

/// What arrived at once.
pub(super) struct Batch {
    pub(super) events: Vec<Arc<Arrived>>,
    /// The walk has read every epoch up to here.
    pub(super) at: Position,
}

pub(super) type Batches = broadcast::Receiver<Arc<Batch>>;

pub(super) struct Tail {
    batches: broadcast::Sender<Arc<Batch>>,
    is_running: Mutex<bool>,
    /// The walker knows the epoch that it starts at.
    has_started: watch::Sender<bool>,
}

impl Default for Tail {
    fn default() -> Tail {
        Tail {
            batches: broadcast::Sender::new(BEHIND),
            is_running: Mutex::new(false),
            has_started: watch::Sender::new(false),
        }
    }
}

impl Tail {
    /// The batches from now on. Once `started` has returned, each event that a read does not find comes in one of them.
    pub(super) fn join(&self, app: &Arc<App>) -> Batches {
        let mut is_running = self
            .is_running
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let batches = self.batches.subscribe();
        if !*is_running {
            *is_running = true;
            tokio::spawn(walk(Arc::clone(app)));
        }
        batches
    }

    pub(super) async fn started(&self) -> Result<(), Reason> {
        let mut has_started = self.has_started.subscribe();
        let started = timeout(START_TIME, has_started.wait_for(|started| *started)).await;
        let why = "error: the store does not say what arrives; try again";
        started.map(drop).map_err(|_| Reason::new(why))
    }

    /// Whether nobody listens any more: then the walker has ended.
    fn has_ended(&self) -> bool {
        let mut is_running = self
            .is_running
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.batches.receiver_count() > 0 {
            return false;
        }
        *is_running = false;
        self.has_started.send_replace(false);
        true
    }
}

/// The walker. A read that fails comes again from the same place, so no arrival is left out.
async fn walk(app: Arc<App>) {
    let tail = &app.relay().tail;
    let mut every = interval(EVERY);
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let (mut at, mut is_failing) = (None, false);
    loop {
        every.tick().await;
        if tail.has_ended() {
            return;
        }
        let read = read(&app, tail, &mut at).await;
        if let (Err(problem), false) = (&read, is_failing) {
            tracing::warn!(why = problem.title(), "the live tail of the relay waits");
        }
        is_failing = read.is_err();
    }
}

/// Sends what arrived after `at` and moves it to the end of the walk.
async fn read(app: &App, tail: &Tail, at: &mut Option<Position>) -> Result<(), Problem> {
    let Some(mut from) = *at else {
        *at = Some(app.arrivals_end().await?);
        tail.has_started.send_replace(true);
        return Ok(());
    };
    loop {
        let page = app.arrived(from, BYTES).await?;
        if page.at == from {
            return Ok(());
        }
        from = page.at;
        *at = Some(from);
        let batch = Batch {
            events: page.events.into_iter().map(Arc::new).collect(),
            at: from,
        };
        if tail.batches.send(Arc::new(batch)).is_err() {
            return Ok(());
        }
    }
}
