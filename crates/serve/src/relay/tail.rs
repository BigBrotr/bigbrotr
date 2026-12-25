//! The live tail (docs/spec/api.md#archive-relay): one walker of a serve reads each acknowledged epoch of the two lanes
//! once, while a connection has an open subscription, and every such connection gets the events that arrived.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bigbrotr_query::live::{Arrived, Lane, Lanes, Position};
use tokio::sync::{broadcast, watch};
use tokio::time::{Interval, MissedTickBehavior, interval, timeout};

use super::frame::Reason;
use super::session::now_s;
use crate::http::{App, Problem};

/// collect acknowledges an epoch of live about as often.
const EVERY: Duration = Duration::from_secs(2);
/// The batches that a connection may be behind (start value). Each has at most `BYTES`, or one event.
const BEHIND: usize = 16;
const BYTES: u64 = 256 * 1024;
/// How much older than its subscription an event of history can be that a filter with a `since` still gets: the revisits
/// of a relay ask for its last 48 h (docs/spec/collect.md#relays), so they bring new events up to this age.
pub(super) const LATE_S: u64 = 48 * 3_600;
/// The longest wait of a subscription for the first look of the walker.
const START_TIME: Duration = Duration::from_secs(10);

/// What arrived at once.
pub(super) struct Batch {
    pub(super) events: Vec<Arc<Arrived>>,
    pub(super) lane: Lane,
    /// The walk has read every epoch of the lane up to here.
    pub(super) at: Position,
}

pub(super) type Batches = broadcast::Receiver<Arc<Batch>>;

pub(super) struct Tail {
    batches: broadcast::Sender<Arc<Batch>>,
    is_running: Mutex<bool>,
    /// The walker knows the epoch of the lane that it starts at.
    has_started: watch::Sender<Lanes<bool>>,
}

impl Default for Tail {
    fn default() -> Tail {
        Tail {
            batches: broadcast::Sender::new(BEHIND),
            is_running: Mutex::new(false),
            has_started: watch::Sender::default(),
        }
    }
}

impl Tail {
    /// The batches from now on. Once `started` has returned, each event that a read does not find comes in one of them,
    /// but one of history that was created more than `LATE_S` before this call.
    pub(super) fn join(&self, app: &Arc<App>) -> Batches {
        let mut is_running = self
            .is_running
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let batches = self.batches.subscribe();
        if !*is_running {
            *is_running = true;
            tokio::spawn(walk(Arc::clone(app), now_s().saturating_sub(LATE_S)));
        }
        batches
    }

    pub(super) async fn started(&self) -> Result<(), Reason> {
        let mut has_started = self.has_started.subscribe();
        let started = timeout(START_TIME, has_started.wait_for(|has| has.live && has.bulk)).await;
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
        self.has_started.send_replace(Lanes::default());
        true
    }
}

fn ticks() -> Interval {
    let mut every = interval(EVERY);
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    every
}

/// The walker, until nobody listens. Each lane is read on its own, so a long read of history holds back no event of
/// live. Of history only what was created at `since` or later goes out: one page of the tail takes several statements, so
/// a tail with all of history falls behind it.
async fn walk(app: Arc<App>, since: u64) {
    let lanes = async {
        let history = follow(&app, Lane::Bulk, Some(since));
        tokio::join!(follow(&app, Lane::Live, None), history)
    };
    let ended = async {
        let mut every = ticks();
        loop {
            every.tick().await;
            if app.relay().tail.has_ended() {
                return;
            }
        }
    };
    tokio::select! {
        () = ended => {}
        _ = lanes => {}
    }
}

/// Reads the epochs of `lane` as they are acknowledged. A read that fails comes again from the same place, so no arrival
/// is left out.
async fn follow(app: &App, lane: Lane, since: Option<u64>) {
    let mut every = ticks();
    let (mut at, mut is_failing) = (None, false);
    loop {
        every.tick().await;
        let read = read(app, lane, since, &mut at).await;
        if let (Err(problem), false) = (&read, is_failing) {
            let lane = lane.as_str();
            tracing::warn!(
                lane,
                why = problem.title(),
                "the live tail of the relay waits"
            );
        }
        is_failing = read.is_err();
    }
}

/// Sends what arrived after `at` and moves it to the end of the walk.
async fn read(
    app: &App,
    lane: Lane,
    since: Option<u64>,
    at: &mut Option<Position>,
) -> Result<(), Problem> {
    let tail = &app.relay().tail;
    let Some(mut from) = *at else {
        *at = Some(app.arrivals_end(lane).await?);
        tail.has_started.send_modify(|has| *has.of_mut(lane) = true);
        return Ok(());
    };
    loop {
        let page = app.arrived(lane, since, from, BYTES).await?;
        if page.at == from {
            return Ok(());
        }
        from = page.at;
        *at = Some(from);
        let batch = Batch {
            events: page.events.into_iter().map(Arc::new).collect(),
            lane,
            at: from,
        };
        if tail.batches.send(Arc::new(batch)).is_err() {
            return Ok(());
        }
    }
}
