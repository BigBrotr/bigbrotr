//! The live tail (docs/spec/api.md#archive-relay): one walker of a serve reads each acknowledged epoch of the two lanes
//! once, while a connection has an open subscription, and every such connection gets the events that arrived.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use bigbrotr_core::clock;
use bigbrotr_query::live::{Arrived, Lane, Lanes, Position};
use tokio::sync::{broadcast, watch};
use tokio::time::{Interval, MissedTickBehavior, interval, timeout};

use super::frame::Reason;
use super::session::now_s;
use crate::http::{App, Problem};
use crate::metrics::ServeMetrics;

/// collect acknowledges an epoch of live about as often.
const EVERY: Duration = Duration::from_secs(2);
/// The most bytes of events, as JSON, that serve holds for all the connections together (start value): only the tail
/// holds one, so a client that still waits for the oldest is the first that loses it.
const KEPT: usize = 16 << 20;
/// A batch has at most so many bytes, or one event.
const BYTES: usize = 256 * 1024;
/// The batches that a connection may be behind.
const BEHIND: usize = KEPT / BYTES;
/// What a batch counts beside its events, so that empty ones leave too.
const BATCH: usize = 1_024;
/// The most bytes of a page, which becomes several batches at once.
const PAGE_BYTES: u64 = 1 << 20;
/// How much older than its subscription an event of history can be that the subscription still gets: the revisits of a
/// relay ask for its last 48 h (docs/spec/collect.md#relays), so they bring new events up to this age.
pub(super) const LATE_S: u64 = 48 * 3_600;
/// A walk that is this far behind says so (start value): it reads an epoch about 2 s after its number.
const LONG_LAG: Duration = Duration::from_secs(30);
/// The longest wait of a subscription for the first look of the walker.
const START_TIME: Duration = Duration::from_secs(10);

/// What arrived at once.
pub(super) struct Batch {
    pub(super) events: Vec<Arc<Arrived>>,
    pub(super) lane: Lane,
}

impl Batch {
    fn bytes(&self) -> usize {
        BATCH + self.events.iter().map(|e| e.json.len()).sum::<usize>()
    }
}

/// The batches as they come. One that the tail holds no more is gone for a client that comes late.
pub(super) type Batches = broadcast::Receiver<Weak<Batch>>;

/// Of each lane, the time up to which the batches have every event that was stored (`Arrivals::whole_ms`); `None` until the
/// walker knows the epoch that it starts at.
pub(super) type Walked = Lanes<Option<u64>>;

/// The last batches, and their bytes.
#[derive(Default)]
struct Kept {
    batches: VecDeque<Arc<Batch>>,
    bytes: usize,
}

pub(super) struct Tail {
    batches: broadcast::Sender<Weak<Batch>>,
    kept: Mutex<Kept>,
    is_running: Mutex<bool>,
    /// From when on each open subscription, which holds its value, takes the events of history.
    bounds: Mutex<Vec<Weak<u64>>>,
    walked: watch::Sender<Walked>,
}

impl Default for Tail {
    fn default() -> Tail {
        Tail {
            batches: broadcast::Sender::new(BEHIND),
            kept: Mutex::default(),
            is_running: Mutex::new(false),
            bounds: Mutex::default(),
            walked: watch::Sender::default(),
        }
    }
}

impl Tail {
    /// The batches from now on. Once `started` has returned, each event that a read does not find comes in one of them,
    /// but one of history that no value of `take_from` asks for.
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

    /// The batches have the events of history created at `since` or later as long as the caller holds what this gives.
    /// Those of the epochs that the walker has passed before this call are in every read that starts after it.
    pub(super) fn take_from(&self, since: u64) -> Arc<u64> {
        let since = Arc::new(since);
        self.bounds().push(Arc::downgrade(&since));
        since
    }

    /// The lowest one; with none, no event of history is asked for.
    fn since(&self) -> u64 {
        let mut bounds = self.bounds();
        bounds.retain(|bound| bound.strong_count() > 0);
        let open = bounds.iter().filter_map(Weak::upgrade).map(|bound| *bound);
        open.min().unwrap_or_else(now_s)
    }

    fn bounds(&self) -> MutexGuard<'_, Vec<Weak<u64>>> {
        self.bounds.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Each batch is sent before the time that it reaches.
    pub(super) fn walked(&self) -> watch::Receiver<Walked> {
        self.walked.subscribe()
    }

    pub(super) async fn started(&self) -> Result<(), Reason> {
        let mut walked = self.walked();
        let has_started = |walked: &Walked| walked.both().iter().all(|at| at.is_some());
        let started = timeout(START_TIME, walked.wait_for(has_started)).await;
        let why = "error: the store does not say what arrives; try again";
        started.map(drop).map_err(|_| Reason::new(why))
    }

    /// Hands `batch` to every connection; `false`: there is none.
    fn send(&self, batch: Batch) -> bool {
        let batch = Arc::new(batch);
        let next = Arc::downgrade(&batch);
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        kept.bytes += batch.bytes();
        kept.batches.push_back(batch);
        while kept.bytes > KEPT
            && let Some(oldest) = kept.batches.pop_front()
        {
            kept.bytes -= oldest.bytes();
        }
        drop(kept);
        self.batches.send(next).is_ok()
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
        *self.kept.lock().unwrap_or_else(PoisonError::into_inner) = Kept::default();
        self.walked.send_replace(Walked::default());
        true
    }
}

fn ticks() -> Interval {
    let mut every = interval(EVERY);
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    every
}

/// The walker, until nobody listens. Each lane is read on its own, so a long read of history holds back no event of
/// live.
async fn walk(app: Arc<App>) {
    let lanes = async { tokio::join!(follow(&app, Lane::Live), follow(&app, Lane::Bulk)) };
    let ended = async {
        let mut every = ticks();
        loop {
            every.tick().await;
            if app.relay().tail.has_ended() {
                for lane in Lane::ALL {
                    app.metrics().tail_lag(lane, 0.0);
                }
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
async fn follow(app: &App, lane: Lane) {
    let mut every = ticks();
    let (mut at, mut is_failing, mut lag) = (None, false, Lag::new(clock_ms()));
    loop {
        every.tick().await;
        let read = read(app, lane, &mut at, &mut lag).await;
        if read.is_err() {
            lag.waits(app.metrics(), lane, clock_ms());
        }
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

fn clock_ms() -> u64 {
    u64::try_from(clock::now_ms()).unwrap_or(0)
}

/// How far the walk of a lane is behind it.
struct Lag {
    is_long: bool,
    /// Every epoch up to this millisecond is read.
    read_ms: u64,
}

impl Lag {
    fn new(now_ms: u64) -> Lag {
        Lag {
            is_long: false,
            read_ms: now_ms,
        }
    }

    /// A read failed, so nobody knows whether an epoch waits.
    fn waits(&mut self, metrics: &ServeMetrics, lane: Lane, now_ms: u64) {
        self.says(metrics, lane, Some(self.read_ms), now_ms);
    }

    /// `read`: the number of the last epoch that was read, the millisecond of its seal, while a later one can wait;
    /// `None`: none waits.
    fn says(&mut self, metrics: &ServeMetrics, lane: Lane, read: Option<u64>, now_ms: u64) {
        self.read_ms = read.unwrap_or(now_ms);
        let lag = Duration::from_millis(read.map_or(0, |read| now_ms.saturating_sub(read)));
        metrics.tail_lag(lane, lag.as_secs_f64());
        let (lane, seconds) = (lane.as_str(), lag.as_secs());
        if lag > LONG_LAG && !self.is_long {
            self.is_long = true;
            tracing::warn!(
                lane,
                seconds,
                "the live tail of the relay is behind collect: its clients get new events late"
            );
        } else if read.is_none() && self.is_long {
            self.is_long = false;
            tracing::info!(lane, "the live tail of the relay is no longer behind");
        }
    }
}

/// Sends what arrived after `at` and moves it to the end of the walk. Of history it reads only what a subscription takes.
async fn read(
    app: &App,
    lane: Lane,
    at: &mut Option<Position>,
    lag: &mut Lag,
) -> Result<(), Problem> {
    let tail = &app.relay().tail;
    let walked_to = |ms| {
        tail.walked
            .send_modify(|walked| *walked.of_mut(lane) = Some(ms))
    };
    let Some(mut from) = *at else {
        *at = Some(app.arrivals_end(lane).await?);
        walked_to(0);
        return Ok(());
    };
    loop {
        let since = || (lane == Lane::Bulk).then(|| tail.since());
        let page = app.arrived(lane, since, from, PAGE_BYTES).await?;
        if page.at == from {
            walked_to(page.whole_ms);
            lag.says(app.metrics(), lane, None, clock_ms());
            return Ok(());
        }
        let mut events = page.events.into_iter().map(Arc::new).peekable();
        loop {
            let (mut batch, mut bytes) = (Vec::new(), 0);
            while let Some(event) =
                events.next_if(|e| batch.is_empty() || bytes + e.json.len() <= BYTES)
            {
                bytes += event.json.len();
                batch.push(event);
            }
            let batch = Batch {
                events: batch,
                lane,
            };
            if !tail.send(batch) || events.peek().is_none() {
                break;
            }
        }
        walked_to(page.whole_ms);
        from = page.at;
        *at = Some(from);
        lag.says(app.metrics(), lane, Some(from.epoch()), clock_ms());
    }
}

#[cfg(test)]
mod tests {
    use prometheus_client::encoding::text::encode;
    use prometheus_client::registry::Registry;

    use super::*;

    // Property: the metric of a lane is the age of the last epoch that was read while a later one waits, and 0 when none
    // waits, from the start on; more than 30 s is a long lag, until none waits. While the reads fail it is the time since
    // the last one that worked. Source of truth: docs/spec/flow.md#metrics (the row of serve), and the times written here.
    #[test]
    fn lag_of_the_tail() {
        let mut registry = Registry::default();
        let metrics = crate::metrics::register(&mut registry);
        let says = |lane: &str| {
            let mut text = String::new();
            encode(&mut text, &registry).unwrap();
            let series = format!("bb_serve_tail_lag_seconds{{lane=\"{lane}\"}} ");
            let value = text.lines().find_map(|l| l.strip_prefix(&series));
            value.unwrap().parse::<f64>().unwrap()
        };
        assert_eq!([says("live"), says("bulk")], [0.0, 0.0]);
        let now = 1_800_000_000_000;
        let mut lag = Lag::new(now);
        for (read, seconds, is_long) in [
            (Some(now - 30_000), 30.0, false),
            (Some(now - 45_500), 45.5, true),
            (Some(now - 3_000), 3.0, true),
            (None, 0.0, false),
            (Some(now + 9), 0.0, false),
        ] {
            lag.says(&metrics, Lane::Live, read, now);
            assert_eq!(says("live"), seconds);
            assert_eq!(lag.is_long, is_long);
        }
        lag.says(&metrics, Lane::Live, None, now);
        for (after, is_long) in [(2_000, false), (45_500, true)] {
            lag.waits(&metrics, Lane::Live, now + after);
            assert_eq!(says("live"), Duration::from_millis(after).as_secs_f64());
            assert_eq!(lag.is_long, is_long);
        }
        assert_eq!(says("bulk"), 0.0);
    }
}
