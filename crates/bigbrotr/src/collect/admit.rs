//! The admission stage (docs/spec/code.md#interfaces, `admit::stage`): the reports of the actors become the rows of
//! the chain, and the stage sets W, the receive time up to which it has sent every row that the actors read.
//!
//! Each admitted copy is checked against the filter of its session (`out_of_filter`, docs/spec/code.md#admitted),
//! then the dedupe map decides whether it brings its body (docs/spec/collect.md#dedupe-map): a known id is only a
//! sighting; an id that the map does not know waits for one batched read of the `events` key, which calls it known
//! when the body store holds it and new when not. Every verdict is counted once in `bb_bigbrotr_admitted_total`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::permit::Permit;
use bigbrotr_core::session::Status;
use bigbrotr_core::verify::Admitted;
use bigbrotr_core::{Access, Event, Method, RelayId, SessionId};
use bigbrotr_net::actor::{Report, SessionEnd, SessionOpen};
use bigbrotr_store::Store;
use bigbrotr_store::chain::Item;
use bigbrotr_store::dedupe::fallback::{self, Found, Key};
use bigbrotr_store::dedupe::{Map, Seen, WindowId};
use bigbrotr_store::writer::{Ack, SessionMethod, SessionRow};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::MissedTickBehavior;

use super::metrics::AdmitMetrics;

/// How often the stage tries to move W.
const WATERMARK_EVERY: Duration = Duration::from_millis(500);
/// W stays this far behind the instant at which no report waits: an actor stamps a frame, admits it (one parse, one
/// id, one signature check, well under this) and sends the copy. So a copy that is not on the channel yet has a
/// receive time after W.
const GRACE_MS: i64 = 1_000;
/// The map drops the ids that no fill rule holds any more this often (docs/spec/collect.md#dedupe-map).
const EXPIRE_EVERY_MS: i64 = 60_000;
/// A failed fallback read is sent again after this wait, doubled at each failure up to `READ_RETRY_MAX`: the
/// copies wait, as the epochs do while ClickHouse does not answer.
const READ_RETRY_FIRST: Duration = Duration::from_millis(100);
const READ_RETRY_MAX: Duration = Duration::from_secs(5);

/// One batched fallback read: the keys of `events` among `keys` that the body store holds. It answers once the
/// engine answered; the role's read tries again until then.
pub(super) type Read =
    Arc<dyn Fn(Vec<Key>) -> Pin<Box<dyn Future<Output = Vec<Found>> + Send>> + Send + Sync>;

type InFlight = Pin<Box<dyn Future<Output = Vec<Found>> + Send>>;

/// What the stage needs beside its channels.
pub(super) struct Admission {
    pub(super) read: Read,
    pub(super) metrics: AdmitMetrics,
    /// The ids that wait for a fallback answer, the read in flight included: `fallback::BATCH` in the role.
    pub(super) queue_max: usize,
    /// The dedupe map as the start loaded it (docs/spec/collect.md#start-stop-crash, step 4).
    pub(super) map: Map,
    /// The window of that load and the Unix millisecond at which the stage closes it.
    pub(super) loaded: Option<(WindowId, i64)>,
}

/// The fallback read of the role, as the user of the store: sent again until ClickHouse answers.
pub(super) fn read_of(store: Arc<Store>) -> Read {
    Arc::new(move |keys: Vec<Key>| {
        let store = Arc::clone(&store);
        Box::pin(async move {
            let mut wait = READ_RETRY_FIRST;
            loop {
                match fallback::resolve(&store, &keys).await {
                    Ok(found) => return found,
                    Err(e) => {
                        tracing::warn!(error = %e, ids = keys.len(), wait_ms = wait.as_millis(),
                            "fallback read failed; read again after the wait");
                        tokio::time::sleep(wait).await;
                        wait = (wait * 2).min(READ_RETRY_MAX);
                    }
                }
            }
        })
    })
}

/// The chain has ended: only a panic ends it before the rows do.
struct Closed;

/// Runs until every actor has ended. `own` keeps the report channel open until `stopping` fires: the stage reads the
/// channel's room through it. Then the stage drains the channel and the fallback queue, sets W to the end of the last
/// session, and closes the rows of the chain, which commits the last epoch.
pub(super) async fn stage(
    mut reports: mpsc::Receiver<Report>,
    own: mpsc::Sender<Report>,
    tls: HashMap<RelayId, bool>,
    items: mpsc::Sender<Item>,
    mut acks: watch::Receiver<Option<Ack>>,
    admission: Admission,
    mut stopping: oneshot::Receiver<()>,
) {
    let mut s = Stage {
        items,
        tls,
        w_ms: 0,
        held: Vec::new(),
        last_end_ms: 0,
        map: admission.map,
        loaded: admission.loaded,
        acked: 0,
        read: admission.read,
        metrics: admission.metrics,
        queue_max: admission.queue_max,
        queue: Vec::new(),
        asked: Vec::new(),
        waiting: VecDeque::new(),
        sessions: HashMap::new(),
        lookups: 0.0,
        hits: 0.0,
        expired_ms: now_ms(),
    };
    let mut own = Some(own);
    let mut open = true;
    let mut acks_open = true;
    let mut read: Option<InFlight> = None;
    let mut tick = tokio::time::interval(WATERMARK_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        if read.is_none() {
            read = s.next_read();
        }
        if !open && read.is_none() {
            break;
        }
        let done = tokio::select! {
            // A fallback answer first: it frees the queue, and live copies never wait for it.
            biased;
            found = async { match read.as_mut() { Some(r) => r.await, None => std::future::pending().await } },
                if read.is_some() => {
                read = None;
                s.answered(found).await
            }
            report = reports.recv(), if open => match report {
                Some(r) => s.report(r).await,
                None => {
                    open = false;
                    Ok(())
                }
            },
            changed = acks.changed(), if acks_open => {
                match changed {
                    Ok(()) => {
                        let epoch = acks.borrow_and_update().map(|a| a.epoch);
                        s.confirm(epoch.unwrap_or(0));
                    }
                    Err(_) => acks_open = false,
                }
                Ok(())
            }
            _ = &mut stopping, if own.is_some() => {
                own = None;
                Ok(())
            }
            _ = tick.tick(), if own.is_some() => match &own {
                // No report waits and no actor holds a place on the channel: every copy read before the grace is sent.
                Some(tx) if tx.capacity() == tx.max_capacity() => s.tick(now_ms()).await,
                _ => Ok(()),
            },
        };
        if done.is_err() {
            return;
        }
    }
    // Every actor has ended, and with it every session: each row it read is above, so W is the end of the last
    // session, and every session closes at W or before (docs/spec/collect.md#live, "Clean stop of collect").
    let last = s.last_end_ms;
    let _ = s.advance(last).await;
}

/// A copy that waits for its fallback answer, with the permit of its bytes.
struct Pending {
    copy: Admitted,
    permit: Permit,
}

/// What the stage keeps of a session from its open row to its final row.
#[derive(Default)]
struct Open {
    asked: Asked,
    /// Copies of the session that wait for a fallback answer: its final row waits for them.
    pending: u32,
    /// Copies that the actor admitted and the filter did not ask for.
    out_of_filter: u32,
}

struct Stage {
    items: mpsc::Sender<Item>,
    /// `wss` relays: a session on one ran over a verified chain (the dial refuses any other).
    tls: HashMap<RelayId, bool>,
    w_ms: i64,
    /// Final rows that wait: they end after W, or a copy of their session waits for its fallback answer.
    held: Vec<SessionRow>,
    last_end_ms: i64,
    map: Map,
    loaded: Option<(WindowId, i64)>,
    /// The highest epoch acknowledged in this run, 0 before the first. A copy enters the map with the tag
    /// `acked + 1`: no epoch acknowledged before it carries the copy.
    acked: u64,
    read: Read,
    metrics: AdmitMetrics,
    queue_max: usize,
    /// Copies for the next fallback read.
    queue: Vec<Pending>,
    /// Copies of the read in flight.
    asked: Vec<Pending>,
    /// History copies that found the queue full (docs/spec/collect.md#dedupe-map: history waits).
    waiting: VecDeque<Pending>,
    sessions: HashMap<SessionId, Open>,
    /// Copies that the map was asked about, and those whose id it knew: `bb_bigbrotr_dedupe_hit_ratio`. Floats count
    /// exactly up to 2^53 copies.
    lookups: f64,
    hits: f64,
    expired_ms: i64,
}

impl Stage {
    async fn report(&mut self, r: Report) -> Result<(), Closed> {
        match r {
            Report::Copy { copy, permit } => self.copy(Pending { copy, permit }).await,
            // No actor sends these before history exists.
            Report::Need { .. }
            | Report::Have { .. }
            | Report::Piece { .. }
            | Report::Fetched { .. }
            | Report::Refused { .. }
            | Report::Checkpoint { .. } => Ok(()),
            Report::SessionOpen(o) => {
                self.sessions.entry(o.session).or_default().asked = Asked::parse(&o.filter);
                match self.open_row(o) {
                    Some(row) => self.send(Item::Session(row)).await,
                    None => Ok(()),
                }
            }
            Report::SessionEnd(e) => {
                self.last_end_ms = self.last_end_ms.max(e.ended_ms);
                // The verdicts of the actor: every copy that it did not admit, by reason, one count each.
                for (reason, &n) in &e.rejected {
                    let result = reason.split_once(':').map_or(reason.as_str(), |(r, _)| r);
                    self.metrics.count(result, u64::from(n));
                }
                let Some(row) = self.final_row(e) else {
                    return Ok(());
                };
                self.held.push(row);
                self.release().await
            }
        }
    }

    /// One admitted copy: outside its session's filter it is counted and dropped; a known id goes to the chain at
    /// once; an id that the map does not know waits for the fallback read. With the queue full a live copy is
    /// taken as new and a history copy waits.
    async fn copy(&mut self, p: Pending) -> Result<(), Closed> {
        let open = self.sessions.entry(p.copy.session()).or_default();
        if !open.asked.matches(p.copy.event()) {
            open.out_of_filter += 1;
            self.metrics.count("out_of_filter", 1);
            return Ok(());
        }
        self.metrics
            .count("extra_key", u64::from(p.copy.extra_keys()));
        self.lookups += 1.0;
        if let Seen::Known { .. } = self.map.lookup(&p.copy.event().id) {
            self.hits += 1.0;
            return self.write(p).await;
        }
        open.pending += 1;
        self.queue_or_wait(p).await
    }

    /// A copy that the map did not know, counted in `pending` of its session.
    async fn queue_or_wait(&mut self, p: Pending) -> Result<(), Closed> {
        if self.queue.len() + self.asked.len() < self.queue_max {
            self.queue.push(p);
            self.gauge();
            Ok(())
        } else if p.copy.method() == Method::Live {
            // A live copy never waits: verified and written; the engine merges a repeated body.
            self.done(p.copy.session());
            self.write(p).await
        } else {
            self.waiting.push_back(p);
            Ok(())
        }
    }

    /// The next fallback read: the whole queue, when no read is in flight.
    fn next_read(&mut self) -> Option<InFlight> {
        if self.queue.is_empty() || !self.asked.is_empty() {
            return None;
        }
        self.asked = std::mem::take(&mut self.queue);
        let keys = self.asked.iter().map(|p| Key::of(p.copy.event())).collect();
        Some((self.read)(keys))
    }

    /// The answer of the read in flight: a key that `events` holds is a known copy; any other enters the map as new,
    /// so of two copies of one id in the batch only the first brings the body. Then waiting copies take the room.
    async fn answered(&mut self, found: Vec<Found>) -> Result<(), Closed> {
        let found: HashSet<Key> = found.into_iter().map(|f| f.key).collect();
        let now = now_ms();
        for p in std::mem::take(&mut self.asked) {
            self.done(p.copy.session());
            let seen = if found.contains(&Key::of(p.copy.event())) {
                self.map.stray(&p.copy, now)
            } else {
                self.map.enter(&p.copy, self.acked + 1)
            };
            self.send_copy(p, seen).await?;
        }
        while self.queue.len() < self.queue_max
            && let Some(p) = self.waiting.pop_front()
        {
            // The map may know the id now: then the copy needs no read.
            if let Seen::Known { .. } = self.map.lookup(&p.copy.event().id) {
                self.done(p.copy.session());
                self.write(p).await?;
            } else {
                self.queue.push(p);
            }
        }
        self.gauge();
        self.release().await
    }

    /// A copy whose verdict is known or new by the map: it enters the map (a known id holds 48 h more and takes
    /// the fingerprint of this verified signature when it had none) and goes to the chain.
    async fn write(&mut self, p: Pending) -> Result<(), Closed> {
        let seen = self.map.enter(&p.copy, self.acked + 1);
        self.send_copy(p, seen).await
    }

    /// The permit returns its bytes once the chain has the copy.
    async fn send_copy(&mut self, p: Pending, seen: Seen) -> Result<(), Closed> {
        let result = match seen {
            Seen::Known { .. } => "known",
            Seen::New | Seen::Unsure => "new",
        };
        self.metrics.count(result, 1);
        let sent = self.send(Item::Copy(p.copy, seen)).await;
        drop(p.permit);
        sent
    }

    fn done(&mut self, session: SessionId) {
        if let Some(open) = self.sessions.get_mut(&session) {
            open.pending = open.pending.saturating_sub(1);
        }
    }

    fn gauge(&self) {
        let ids = self.queue.len() + self.asked.len();
        self.metrics
            .fallback_queue
            .set(i64::try_from(ids).unwrap_or(i64::MAX));
    }

    /// An acknowledgement: the ids that entered since the one before carry one tag, which this confirms, so they stay
    /// by the fill rules only. Some of them can be in the next epoch still. That is safe because the chain sends an
    /// epoch again until it is acknowledged and never gives one up: no id leaves the map by a failed epoch, and the
    /// confirmation only keeps the map's list of open epochs short.
    fn confirm(&mut self, epoch: u64) {
        if epoch > self.acked {
            self.map.confirm(self.acked + 1);
            self.acked = epoch;
        }
    }

    async fn tick(&mut self, now: i64) -> Result<(), Closed> {
        if self.lookups > 0.0 {
            self.metrics.dedupe_hit_ratio.set(self.hits / self.lookups);
        }
        // From now on the ids of the start load leave by the fill rules: one that arrived again holds 48 h from that copy.
        if let Some((window, close_ms)) = self.loaded
            && now >= close_ms
        {
            self.map.close_window(window);
            self.loaded = None;
        }
        if now - self.expired_ms >= EXPIRE_EVERY_MS {
            self.map.expire(now);
            self.expired_ms = now;
        }
        self.advance(now - GRACE_MS).await
    }

    /// Moves W forward to `w_ms`, but never to a live copy that waits for its fallback answer, then sends the final
    /// rows that it now covers. The chain puts W in the epoch it seals next, so a final row never goes out in an
    /// epoch whose W is before its end.
    async fn advance(&mut self, w_ms: i64) -> Result<(), Closed> {
        let waiting_live = self
            .queue
            .iter()
            .chain(&self.asked)
            .filter(|p| p.copy.method() == Method::Live)
            .map(|p| p.copy.recv_ms() - 1)
            .min();
        let w_ms = waiting_live.map_or(w_ms, |first| w_ms.min(first));
        if w_ms <= self.w_ms {
            return Ok(());
        }
        self.w_ms = w_ms;
        self.send(Item::Watermark(w_ms)).await?;
        self.release().await
    }

    /// Sends each held final row that W covers and whose session has no copy waiting.
    async fn release(&mut self) -> Result<(), Closed> {
        let (ready, held): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.held).into_iter().partition(|row| {
                row.ended_ms <= self.w_ms
                    && self.sessions.get(&row.id).is_none_or(|o| o.pending == 0)
            });
        self.held = held;
        for row in ready {
            self.sessions.remove(&row.id);
            self.send(Item::Session(row)).await?;
        }
        Ok(())
    }

    async fn send(&self, item: Item) -> Result<(), Closed> {
        self.items.send(item).await.map_err(|_| Closed)
    }

    /// The row at open: `status = open`, `ended = 0`, no window yet (docs/spec/collect.md#sessions).
    fn open_row(&self, o: SessionOpen) -> Option<SessionRow> {
        Some(SessionRow {
            id: o.session,
            relay: o.relay,
            access: Access::Anon,
            method: session_method(o.method)?,
            filter: o.filter,
            t_from: 0,
            t_to: 0,
            started_ms: o.started_ms,
            ended_ms: 0,
            found: 0,
            missing: 0,
            remote_ids: 0,
            bytes: 0,
            messages: 0,
            pages: 0,
            rejected: Vec::new(),
            unserved: Vec::new(),
            tls: self.tls(o.relay),
            status: Status::Open,
        })
    }

    /// The final row: the actor's counts, less the copies that the stage found outside the filter, which count as
    /// `out_of_filter` beside the actor's own.
    fn final_row(&self, e: SessionEnd) -> Option<SessionRow> {
        let dropped = self.sessions.get(&e.session).map_or(0, |o| o.out_of_filter);
        let mut rejected: BTreeMap<String, u32> = e.rejected;
        if dropped > 0 {
            *rejected.entry("out_of_filter".to_owned()).or_default() += dropped;
        }
        Some(SessionRow {
            id: e.session,
            relay: e.relay,
            access: Access::Anon,
            method: session_method(e.method)?,
            filter: e.filter,
            t_from: e.window.t_from,
            t_to: e.window.t_to,
            started_ms: e.started_ms,
            ended_ms: e.ended_ms,
            found: e.found.saturating_sub(u64::from(dropped)),
            // The unserved ids of a `neg` row, as `scheduler::unserved` ended it. The size of the relay's set and the
            // pages come with history (v0.2).
            missing: e.missing,
            remote_ids: 0,
            bytes: e.bytes,
            messages: e.messages,
            pages: 0,
            rejected: rejected.into_iter().collect(),
            unserved: e.unserved,
            tls: self.tls(e.relay),
            status: e.status,
        })
    }

    fn tls(&self, relay: RelayId) -> bool {
        self.tls.get(&relay).copied().unwrap_or(false)
    }
}

/// The parts of a session's filter that an event matches or not (NIP-01): `since` and `until` both included, and
/// `kinds`. The filter is the actor's own text; a member that is absent, or that this stage cannot read, asks for
/// every event.
#[derive(Debug, Default, PartialEq, Eq)]
struct Asked {
    since: Option<u64>,
    until: Option<u64>,
    kinds: Option<Vec<u16>>,
}

impl Asked {
    fn parse(filter: &str) -> Asked {
        let Ok(serde_json::Value::Object(f)) = serde_json::from_str(filter) else {
            return Asked::default();
        };
        let kinds = f.get("kinds").and_then(|k| k.as_array()).map(|ks| {
            ks.iter()
                .filter_map(|k| u16::try_from(k.as_u64()?).ok())
                .collect()
        });
        Asked {
            since: f.get("since").and_then(serde_json::Value::as_u64),
            until: f.get("until").and_then(serde_json::Value::as_u64),
            kinds,
        }
    }

    fn matches(&self, e: &Event) -> bool {
        self.since.is_none_or(|s| e.created_at >= s)
            && self.until.is_none_or(|u| e.created_at <= u)
            && self.kinds.as_ref().is_none_or(|k| k.contains(&e.kind.0))
    }
}

/// An actor reports `live`, `req` and `neg` sessions; an import writes none.
fn session_method(m: Method) -> Option<SessionMethod> {
    match m {
        Method::Live => Some(SessionMethod::Live),
        Method::Req => Some(SessionMethod::Req),
        Method::Neg => Some(SessionMethod::Neg),
        Method::Import => None,
    }
}

/// The clock of collect, in Unix milliseconds: W is a time of it.
pub(super) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use std::collections::BTreeMap;

    use bigbrotr_core::permit::{Pool, PoolKind};
    use bigbrotr_core::url::canonical;
    use bigbrotr_core::verify::admit;
    use bigbrotr_core::{KindPolicy, Level, Received, Window};
    use bigbrotr_replay::fixtures::{SYNTHETIC_BASE, synthetic, synthetic_at};
    use bigbrotr_store::chain;
    use bigbrotr_store::testkit::TempDb;
    use tokio::sync::Semaphore;
    use tokio::task::JoinHandle;

    use super::super::metrics::Verdict;
    use super::*;

    /// The event size limit of the start values (docs/spec/config.md#event-size).
    const MAX_EVENT_SIZE: u32 = 512 << 10;
    /// A wait on the engines that passes this is a failure, never a pass.
    const DEADLINE: Duration = Duration::from_secs(60);

    fn open(id: u64, relay: RelayId, method: Method, filter: &str, at: i64) -> Report {
        Report::SessionOpen(SessionOpen {
            session: SessionId(id),
            relay,
            access: Access::Anon,
            method,
            filter: filter.into(),
            started_ms: at,
        })
    }

    fn end_with(
        id: u64,
        relay: RelayId,
        method: Method,
        (started, ended): (i64, i64),
        found: u64,
        rejected: BTreeMap<String, u32>,
    ) -> Report {
        Report::SessionEnd(SessionEnd {
            session: SessionId(id),
            relay,
            access: Access::Anon,
            method,
            filter: "{}".into(),
            window: Window { t_from: 0, t_to: 0 },
            started_ms: started,
            ended_ms: ended,
            found,
            missing: 0,
            remote_ids: 0,
            bytes: 0,
            messages: 0,
            pages: 0,
            rejected,
            unserved: Vec::new(),
            status: Status::Ok,
        })
    }

    fn end(id: u64, started: i64, ended: i64) -> Report {
        end_with(
            id,
            RelayId(1),
            Method::Live,
            (started, ended),
            0,
            BTreeMap::new(),
        )
    }

    /// A copy of `e` as the actor admits it (every kind `full`, the full check), with a permit of its bytes.
    fn copy(e: &Event, relay: RelayId, session: u64, method: Method, recv_ms: i64) -> Report {
        let pool = Pool::new(1 << 20, 1 << 20, 1 << 20);
        let permit = pool.try_take(PoolKind::Live, 1).unwrap();
        let r = Received {
            relay,
            session: SessionId(session),
            method,
            raw: e.to_json().into(),
            recv_ms,
            permit,
        };
        let copy = admit(&r, &KindPolicy::all(Level::Full), MAX_EVENT_SIZE, |_| None).unwrap();
        Report::Copy {
            copy,
            permit: r.permit,
        }
    }

    fn verdicts(m: &AdmitMetrics, result: &str) -> u64 {
        m.admitted
            .get_or_create(&Verdict {
                result: result.into(),
            })
            .get()
    }

    /// The stage with the real chain and writer of `db`; the reads of the role, as the user `collect`, pass through
    /// `gate` when one is given. The reports of `first` are on the channel before the stage starts, so the stage
    /// takes them before its first tick can move W: an order by the channel, not by the clock.
    struct Run {
        actor: mpsc::Sender<Report>,
        stopping: oneshot::Sender<()>,
        stage: JoinHandle<()>,
        chain: JoinHandle<Result<(), bigbrotr_store::Error>>,
        acks: watch::Receiver<Option<Ack>>,
        metrics: AdmitMetrics,
    }

    impl Run {
        async fn start(
            db: &TempDb,
            queue_max: usize,
            gate: Option<Arc<Semaphore>>,
            first: Vec<Report>,
        ) -> Run {
            let role = read_of(Arc::new(db.store_as("collect").await));
            let read: Read = Arc::new(move |keys| {
                let (role, gate) = (Arc::clone(&role), gate.clone());
                Box::pin(async move {
                    if let Some(g) = gate {
                        drop(g.acquire().await.unwrap());
                    }
                    role(keys).await
                })
            });
            let (actor, reports) = mpsc::channel(64);
            for r in first {
                actor.send(r).await.unwrap();
            }
            let (items, items_rx) = mpsc::channel(64);
            let (acks_tx, acks) = watch::channel(None);
            let chain = tokio::spawn(chain::run(items_rx, db.writer().await, acks_tx));
            let metrics = AdmitMetrics::default();
            let (stopping, stopping_rx) = oneshot::channel();
            let stage = tokio::spawn(stage(
                reports,
                actor.clone(),
                HashMap::new(),
                items,
                acks.clone(),
                Admission {
                    read,
                    metrics: metrics.clone(),
                    queue_max,
                    map: Map::new(),
                    loaded: None,
                },
                stopping_rx,
            ));
            Run {
                actor,
                stopping,
                stage,
                chain,
                acks,
                metrics,
            }
        }

        async fn send(&self, r: Report) {
            self.actor.send(r).await.unwrap();
        }

        /// Waits over acknowledged epochs until `probe` holds.
        async fn until<F, Fut>(&mut self, what: &str, mut probe: F)
        where
            F: FnMut() -> Fut,
            Fut: Future<Output = bool>,
        {
            let waited = tokio::time::timeout(DEADLINE, async {
                while !probe().await {
                    self.acks.changed().await.unwrap();
                }
            })
            .await;
            assert!(waited.is_ok(), "not reached: {what}");
        }

        /// The clean stop: the actors end, the stage drains, the chain commits the last epoch.
        fn stop(
            self,
        ) -> (
            JoinHandle<()>,
            JoinHandle<Result<(), bigbrotr_store::Error>>,
            AdmitMetrics,
        ) {
            self.stopping.send(()).unwrap();
            (self.stage, self.chain, self.metrics)
        }
    }

    /// W of the last acknowledged epoch, in Unix milliseconds; 0 before any.
    async fn w_ms(db: &TempDb) -> i64 {
        db.postgres()
            .query_one(
                "SELECT coalesce((SELECT (extract(epoch FROM w) * 1000)::bigint FROM batch \
                 WHERE writer = 'collect' ORDER BY epoch DESC LIMIT 1), 0)",
                &[],
            )
            .await
            .unwrap()
            .get(0)
    }

    async fn count(db: &TempDb, sql: &str) -> u64 {
        db.clickhouse().query(sql).fetch_one().await.unwrap()
    }

    async fn relay(db: &TempDb, url: &str) -> RelayId {
        db.store()
            .relay_id(&canonical(url).unwrap(), "operator")
            .await
            .unwrap()
    }

    /// The sightings of one id, in hex.
    async fn sightings_of(db: &TempDb, e: &Event) -> u64 {
        db.clickhouse()
            .query("SELECT count() FROM sightings WHERE id = unhex(?)")
            .bind(hex::encode(e.id.0))
            .fetch_one()
            .await
            .unwrap()
    }

    // Property: a final row goes to the chain only after a W at or past its end, so no acknowledged epoch holds a
    // session that ends after its W; after the last actor ends, W is the end of the last session.
    // Source of truth: the invariant `sessions_beyond_data` of docs/spec/cli.md#doctor (no closed session ends after
    // W) and the clean stop of docs/spec/collect.md#live ("each session closes at the last confirmed instant W").
    #[tokio::test]
    async fn final_rows_wait_for_w() {
        let (actor, reports) = mpsc::channel(8);
        let (items, mut chain) = mpsc::channel(64);
        let (_acks, acks_rx) = watch::channel(None);
        let (stopping, stopping_rx) = oneshot::channel();
        let read: Read = Arc::new(|_| Box::pin(async { Vec::new() }));
        let stage = tokio::spawn(stage(
            reports,
            actor.clone(),
            HashMap::new(),
            items,
            acks_rx,
            Admission {
                read,
                metrics: AdmitMetrics::default(),
                queue_max: 8,
                map: Map::new(),
                loaded: None,
            },
            stopping_rx,
        ));
        let now = now_ms();
        actor
            .send(open(1, RelayId(1), Method::Live, "{}", now - 5_000))
            .await
            .unwrap();
        // Ended now: W, a grace behind the clock, passes it only at a later tick.
        actor.send(end(1, now - 5_000, now)).await.unwrap();
        let mut seen = Vec::new();
        while finals(&seen).is_empty() {
            seen.push(chain.recv().await.unwrap());
        }
        // A session that ends after every W of the run: only the end of the run covers it.
        let later = now + 60_000;
        actor
            .send(open(2, RelayId(1), Method::Live, "{}", now))
            .await
            .unwrap();
        actor.send(end(2, now, later)).await.unwrap();
        stopping.send(()).unwrap();
        drop(actor);
        while let Some(item) = chain.recv().await {
            seen.push(item);
        }
        stage.await.unwrap();

        let f = finals(&seen);
        assert_eq!(f.len(), 2, "{seen:?}");
        assert!(f.iter().all(|(w, ended)| w >= ended), "{f:?}");
        assert!(matches!(seen.last(), Some(Item::Session(row)) if row.ended_ms == later));
        assert!(matches!(seen[seen.len() - 2], Item::Watermark(w) if w == later));
    }

    /// The highest W sent before each final row, with the end of that row.
    fn finals(items: &[Item]) -> Vec<(i64, i64)> {
        let mut w = 0;
        let mut out = Vec::new();
        for item in items {
            match item {
                Item::Watermark(ms) => w = w.max(*ms),
                Item::Session(row) if row.status != Status::Open => out.push((w, row.ended_ms)),
                _ => {}
            }
        }
        out
    }

    // Property: with the fallback queue held full, a live copy whose id the map does not know is written at once, a
    // history copy waits, and a stop that comes while copies wait for their answer still writes and counts each one.
    // A live copy of an id that waits in the queue, from the same relay, brings the one body: the history copy then
    // becomes a sighting only. Every copy has one verdict, and W never passes a live copy that waits.
    // Source of truth: docs/spec/collect.md#dedupe-map ("When the queue is full, history waits. A live copy never
    // waits"; one body per id), the copies this test sends, and the record read as the admin user.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fallback_full_live_never_waits() {
        let db = TempDb::new().await;
        let a = relay(&db, "wss://a.example").await;
        let gate = Arc::new(Semaphore::new(0));
        let mut run = Run::start(&db, 2, Some(Arc::clone(&gate)), Vec::new()).await;
        let events = synthetic(4);
        let (h1, h2, h3, l1) = (&events[0], &events[1], &events[2], &events[3]);
        let now = now_ms();
        run.send(open(1, a, Method::Live, r#"{"limit":0}"#, now))
            .await;
        run.send(open(2, a, Method::Req, "{}", now - 20_000)).await;
        // h1 goes to the read that the gate holds, h2 fills the queue, h3 waits.
        for e in [h1, h2, h3] {
            run.send(copy(e, a, 2, Method::Req, now)).await;
        }
        run.send(copy(l1, a, 1, Method::Live, now)).await;
        run.send(copy(h1, a, 1, Method::Live, now)).await;
        // The history session ended long before W: only its waiting copies hold its final row.
        let ended = now - 10_000;
        run.send(end_with(
            2,
            a,
            Method::Req,
            (ended - 1, ended),
            3,
            BTreeMap::new(),
        ))
        .await;
        run.until(
            "the live copies are written while the read is held",
            || async {
                sightings_of(&db, l1).await == 1
                    && sightings_of(&db, h1).await == 1
                    && w_ms(&db).await >= ended
            },
        )
        .await;
        assert_eq!(sightings_of(&db, h2).await, 0);
        assert_eq!(sightings_of(&db, h3).await, 0);
        assert_eq!(run.metrics.fallback_queue.get(), 2);
        // The final row of the history session waits for its copies.
        assert_eq!(
            count(
                &db,
                "SELECT count() FROM sessions FINAL WHERE id = 2 AND status != 'open'"
            )
            .await,
            0
        );
        assert_eq!(verdicts(&run.metrics, "new"), 2);

        // The stop comes while h1, h2 and h3 wait for their answers.
        run.send(end(1, now, now + 1)).await;
        let (stage, chain, metrics) = run.stop();
        gate.add_permits(16);
        stage.await.unwrap();
        chain.await.unwrap().unwrap();

        // One body per id, also for h1 that two sessions had at once; one sighting per (id, relay, method).
        assert_eq!(count(&db, "SELECT count() FROM events").await, 4);
        assert_eq!(count(&db, "SELECT count() FROM sightings").await, 5);
        assert_eq!(
            count(
                &db,
                "SELECT count() FROM sessions FINAL WHERE id = 2 AND status = 'ok'"
            )
            .await,
            1
        );
        assert_eq!(verdicts(&metrics, "new"), 4);
        assert_eq!(verdicts(&metrics, "known"), 1);
        assert_eq!(metrics.fallback_queue.get(), 0);
    }

    // Property: W never passes the receive time of a live copy that waits for its fallback answer, so no epoch
    // claims a live window over a copy that is not in it; once the answer comes, the copy is written and W moves on.
    // Source of truth: the definition of W in docs/spec/collect.md ("the receive time up to which every live row of
    // every relay is in a confirmed epoch"), and the receive time this test gives the copy.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn w_waits_for_a_live_copy_in_the_queue() {
        let db = TempDb::new().await;
        let a = relay(&db, "wss://a.example").await;
        let gate = Arc::new(Semaphore::new(0));
        let e = &synthetic(1)[0];
        let now = now_ms();
        let recv = now - 5_000;
        // On the channel before the stage starts, the copy is in the queue before the first tick. Sent later, it
        // finds W already past `recv`: a copy older than W is what the grace of the actors rules out.
        let first = vec![
            open(1, a, Method::Live, "{}", now - 20_000),
            copy(e, a, 1, Method::Live, recv),
        ];
        let mut run = Run::start(&db, 8, Some(Arc::clone(&gate)), first).await;
        run.until("W reaches the live copy that waits", || async {
            w_ms(&db).await >= recv - 1
        })
        .await;
        // Two more epochs: W stays where it is.
        for _ in 0..2 {
            run.acks.changed().await.unwrap();
        }
        assert_eq!(w_ms(&db).await, recv - 1);
        assert_eq!(sightings_of(&db, e).await, 0);

        gate.add_permits(16);
        run.until("the copy is written and W moves past it", || async {
            sightings_of(&db, e).await == 1 && w_ms(&db).await > recv
        })
        .await;
        run.send(end(1, now - 20_000, now)).await;
        let (stage, chain, metrics) = run.stop();
        stage.await.unwrap();
        chain.await.unwrap().unwrap();
        assert_eq!(verdicts(&metrics, "new"), 1);
    }

    // Property: a copy that the actor admitted outside the window or the kinds of its session's filter leaves no
    // row; it counts `out_of_filter` in the final row, which counts it no more in `found`, and in the metric, beside
    // the actor's own reject counts. The verdicts sum to the copies the relay sent.
    // Source of truth: NIP-01 (`since` and `until` both included, `kinds`), docs/spec/collect.md#verification
    // ("an event that does not match the request (`out_of_filter`)"), docs/spec/code.md#admitted (the admission stage
    // decides it), and the copies this test sends.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn out_of_filter_counted() {
        let db = TempDb::new().await;
        let a = relay(&db, "wss://a.example").await;
        let run = Run::start(&db, 8, None, Vec::new()).await;
        let (since, until) = (SYNTHETIC_BASE + 10, SYNTHETIC_BASE + 19);
        // One event at each second: `synthetic_at(1, t)` is the same author and kind at `t`.
        let at = |t: u64| synthetic_at(1, t).remove(0);
        let (inside, edge, before, after) = (at(since), at(until), at(since - 1), at(until + 1));
        let asked = inside.kind.0;
        let kind = synthetic_at(8, since)
            .into_iter()
            .find(|e| e.kind.0 != asked)
            .unwrap();
        assert!((since..=until).contains(&kind.created_at));
        let filter = format!(r#"{{"since":{since},"until":{until},"kinds":[{asked}]}}"#);
        let now = now_ms();
        run.send(open(3, a, Method::Req, &filter, now)).await;
        let sent = [&inside, &edge, &before, &after, &kind];
        for e in sent {
            run.send(copy(e, a, 3, Method::Req, now)).await;
        }
        // The actor admitted the five copies and rejected one more message.
        let actor_rejects = BTreeMap::from([("bad_sig".to_owned(), 1)]);
        run.send(end_with(3, a, Method::Req, (now, now), 5, actor_rejects))
            .await;
        let (stage, chain, metrics) = run.stop();
        stage.await.unwrap();
        chain.await.unwrap().unwrap();

        let kept = 2;
        assert_eq!(count(&db, "SELECT count() FROM events").await, kept);
        for e in [&before, &after, &kind] {
            assert_eq!(sightings_of(&db, e).await, 0);
        }
        let (found, out, bad_sig): (u64, u32, u32) = db
            .clickhouse()
            .query(
                "SELECT found, rejected['out_of_filter'], rejected['bad_sig'] FROM sessions FINAL \
                 WHERE id = 3 AND status = 'ok'",
            )
            .fetch_one()
            .await
            .unwrap();
        assert_eq!((found, out, bad_sig), (kept, 3, 1));
        assert_eq!(verdicts(&metrics, "out_of_filter"), 3);
        assert_eq!(verdicts(&metrics, "bad_sig"), 1);
        let all: u64 = ["new", "known", "out_of_filter", "bad_sig"]
            .iter()
            .map(|r| verdicts(&metrics, r))
            .sum();
        assert_eq!(all, u64::try_from(sent.len()).unwrap() + 1);
    }

    // Property: the end of a body fetch (`Fetched`) and the report of a NIP-77 piece (`Piece`) write nothing and
    // count no verdict: through the stage and the chain as the user `collect`, with its grants, the record holds the
    // copy of the fetch and the two session rows only, and no sighting of the ids the fetch did not get.
    // Source of truth: the reports this test sends; the record read as the admin user.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fetch_and_piece_write_nothing() {
        let db = TempDb::new().await;
        let a = relay(&db, "wss://a.example").await;
        let run = Run::start(&db, 8, None, Vec::new()).await;
        let events = synthetic(3);
        let now = now_ms();
        run.send(open(5, a, Method::Neg, "{}", now)).await;
        run.send(Report::Piece {
            session: SessionId(5),
            window: Window {
                t_from: SYNTHETIC_BASE,
                t_to: SYNTHETIC_BASE + 3_600,
            },
            count: Some(3),
            need: 3,
            have: 0,
        })
        .await;
        run.send(end_with(5, a, Method::Neg, (now, now), 0, BTreeMap::new()))
            .await;
        run.send(open(4, a, Method::Req, "{}", now)).await;
        run.send(copy(&events[0], a, 4, Method::Req, now)).await;
        run.send(Report::Fetched {
            session: SessionId(4),
            relay: a,
            missed: vec![events[1].id],
            unsent: vec![events[2].id],
            refused: true,
        })
        .await;
        run.send(end_with(4, a, Method::Req, (now, now), 1, BTreeMap::new()))
            .await;
        let (stage, chain, metrics) = run.stop();
        stage.await.unwrap();
        chain.await.unwrap().unwrap();

        assert_eq!(count(&db, "SELECT count() FROM events").await, 1);
        assert_eq!(count(&db, "SELECT count() FROM sightings").await, 1);
        assert_eq!(sightings_of(&db, &events[0]).await, 1);
        assert_eq!(
            count(
                &db,
                "SELECT count() FROM sessions FINAL WHERE status = 'ok'"
            )
            .await,
            2
        );
        assert_eq!(verdicts(&metrics, "new"), 1);
    }

    // Property: an id whose body is stored but which the map of this run does not know (a restart) is known by the
    // fallback read on the `events` key, run as the user `collect`: the copy writes a sighting and no second body.
    // Source of truth: docs/spec/collect.md#dedupe-map ("A found id is a known copy"), the grants of the user
    // `collect` (docs/spec/code.md#roles), and `count()` of `events` without FINAL, which shows a repeated body row
    // before any merge.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stored_id_is_known_after_restart() {
        let db = TempDb::new().await;
        let (a, b) = (
            relay(&db, "wss://a.example").await,
            relay(&db, "wss://b.example").await,
        );
        let e = &synthetic(1)[0];
        for (relay, session) in [(a, 4), (b, 5)] {
            let run = Run::start(&db, 8, None, Vec::new()).await;
            let now = now_ms();
            run.send(open(session, relay, Method::Live, "{}", now))
                .await;
            run.send(copy(e, relay, session, Method::Live, now)).await;
            run.send(end(session, now, now + 1)).await;
            let (stage, chain, metrics) = run.stop();
            stage.await.unwrap();
            chain.await.unwrap().unwrap();
            let result = if relay == a { "new" } else { "known" };
            assert_eq!(verdicts(&metrics, result), 1, "{result}");
        }
        assert_eq!(count(&db, "SELECT count() FROM events").await, 1);
        assert_eq!(sightings_of(&db, e).await, 2);
    }
}
