//! One actor per relay (docs/spec/collect.md#live, docs/spec/collect.md#backoff, docs/spec/collect.md#verification):
//! it keeps one socket to the relay with the live subscription, admits each event, and reports each session with
//! its true start, end and status, so that no session claims coverage that it did not have.
//!
//! v0.1: live, keepalive, recovery, the failure ladder and the 1% rule. The token bucket, renewal, permits, history,
//! the shared host pause and AUTH come with later stages.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use bigbrotr_core::refusal::{Pause, Refusal};
use bigbrotr_core::session::Status;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::verify::{Admitted, Reject, admit};
use bigbrotr_core::{KindPolicy, Level, Method, Received, RelayId, SessionId, Window, retry};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::{self, Message, error::CapacityError};
use tracing::Span;

use crate::addr::{Clock, Kind, Table};
use crate::dial::{self, Guard, Limits, Resolve, Socket};
use crate::msg::{ClientMsg, Filter, RelayMsg};

/// A WebSocket ping goes out this long after the socket opened, and again after each ping.
const PING_EVERY: Duration = Duration::from_secs(60);
/// Pings in a row that got no pong before the next ping time: the socket closes.
const MISSED_PONGS: u32 = 2;
/// With no `EOSE` this long after the live `REQ`, the live session starts at the next event.
const EOSE_WAIT: Duration = Duration::from_secs(30);
/// The recovery `REQ` starts this long before the end of the live coverage: the usual clock error of relays and
/// authors (start value).
const RECOVERY_MARGIN_S: u64 = 120;
/// The 1% rule: a session ends `violation` when its bad ids and signatures are more than 1% of the copies it
/// received and at least this many.
const INVALID_MIN: u64 = 10;
/// A clean stop waits this long at most for its goodbye to the relay.
const GOODBYE_WAIT: Duration = Duration::from_secs(1);
/// A send that the relay has not taken after this long ends the socket: a relay that stops reading fills the
/// socket buffers, and a send without a limit would then hold the actor, its timers and its stop forever. The actor
/// reads nothing while a send waits, so the start value is the live pause limit (docs/spec/collect.md#live).
const SEND_WAIT: Duration = Duration::from_secs(10);

/// The subscription ids of the actor: digits, letters and `-` only (`ClientMsg`).
const LIVE: &str = "live";
const GAP: &str = "gap";

/// v0.1 keeps every kind at `full`: the kind levels come with v0.2 (docs/spec/config.md#kinds), so no session skips a
/// kind and no filter names skipped kinds.
static POLICY: LazyLock<KindPolicy> = LazyLock::new(|| KindPolicy::all(Level::Full));

/// Where an actor takes the id of each new session: collect takes them from the PostgreSQL sequence `session_id`
/// in blocks (docs/spec/collect.md#sessions).
pub trait Ids: Send + Sync {
    fn next(&self) -> Pin<Box<dyn Future<Output = SessionId> + Send + '_>>;
}

/// The row a session writes when it opens (`status = open`, `ended = 0`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionOpen {
    pub session: SessionId,
    pub relay: RelayId,
    pub method: Method,
    /// The `filter` column: the filter asked, with the notes of docs/spec/collect.md#sessions.
    pub filter: String,
    /// Unix milliseconds: for `live` the start of the covered arrival time.
    pub started_ms: i64,
}

/// The final row of a session (docs/spec/collect.md#sessions).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionEnd {
    pub session: SessionId,
    pub relay: RelayId,
    pub method: Method,
    pub filter: String,
    /// `[t_from, t_to)` covered on `created_at`: empty for `live`, and empty for a `req` session at v0.1, which runs
    /// no spot check (docs/spec/collect.md#sessions, "Partial coverage, one rule").
    pub window: Window,
    /// `live`: `[started_ms, ended_ms)` is exactly the time the actor read the socket.
    pub started_ms: i64,
    pub ended_ms: i64,
    /// Copies admitted.
    pub found: u64,
    pub bytes: u64,
    pub messages: u64,
    /// Copies not admitted, by reject reason; `too_large` per kind as `too_large:<kind>`.
    pub rejected: BTreeMap<String, u32>,
    pub status: Status,
}

/// What an actor sends to collect.
#[derive(Debug)]
pub enum Report {
    /// A copy that passed `admit`: a copy that failed never leaves the actor, only its count.
    Copy(Admitted),
    SessionOpen(SessionOpen),
    SessionEnd(SessionEnd),
}

/// Bounded: a full channel stops the reads of the actor.
pub type Sink = mpsc::Sender<Report>;

/// What the actors of one process share.
pub struct Shared<R> {
    pub guard: Guard,
    pub resolver: Arc<R>,
    pub table: Table,
    pub clock: Arc<dyn Clock>,
    pub ids: Arc<dyn Ids>,
    pub limits: Limits,
}

impl<R> Clone for Shared<R> {
    fn clone(&self) -> Self {
        Self {
            guard: self.guard.clone(),
            resolver: Arc::clone(&self.resolver),
            table: self.table.clone(),
            clock: Arc::clone(&self.clock),
            ids: Arc::clone(&self.ids),
            limits: self.limits,
        }
    }
}

/// The running actor. Dropping it stops the actor like `stop`.
pub struct Handle {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl Handle {
    /// Clean stop: the live session ends `ok` at this instant, the other sessions `interrupted`.
    pub fn stop(&self) {
        self.stop.send_replace(true);
    }

    /// Ends when the actor ends: after `stop`, or when the sink is closed.
    pub async fn join(self) {
        // An actor never panics on relay bytes, and a release build aborts on panic.
        let _ = self.task.await;
    }
}

/// Starts the actor of `relay`. `gap_from_ms`: the end of the live coverage of the relay before this actor (W after a
/// restart); its first live subscription asks the gap from there (docs/spec/collect.md#live, "Recovery after a gap").
pub fn spawn<R: Resolve + Send + Sync + 'static>(
    relay: RelayId,
    url: RelayUrl,
    gap_from_ms: Option<i64>,
    shared: Shared<R>,
    sink: Sink,
) -> Handle {
    let (stop, stopped) = watch::channel(false);
    let actor = Actor {
        relay,
        url,
        shared,
        sink,
        stopped,
        gap_from_ms,
        live_ended_ms: None,
        failures: 0,
        first_failure: None,
        violations: 0,
    };
    Handle {
        stop,
        task: tokio::spawn(actor.run()),
    }
}

struct Actor<R> {
    relay: RelayId,
    url: RelayUrl,
    shared: Shared<R>,
    sink: Sink,
    stopped: watch::Receiver<bool>,
    /// The start of the live coverage gap that no recovery `REQ` got an `EOSE` for.
    gap_from_ms: Option<i64>,
    /// The end of the last live session: a live session that ends after a recovery `REQ` went out is a new gap,
    /// which that recovery does not ask.
    live_ended_ms: Option<i64>,
    /// The failures of the current run, and the clock time of its first (docs/spec/collect.md#backoff).
    failures: u32,
    first_failure: Option<Duration>,
    /// Violations in a row.
    violations: u32,
}

/// How a socket ended.
enum After {
    Stopped,
    Failure,
    Violation,
}

/// One session while it runs.
struct Running {
    id: SessionId,
    method: Method,
    filter: Filter,
    /// How a live session started; `None` for `req`.
    start: Option<&'static str>,
    /// The socket ended at a message above the message limit (docs/spec/config.md#event-size).
    message_limit: bool,
    started_ms: i64,
    window: Window,
    found: u64,
    bytes: u64,
    messages: u64,
    received: u64,
    invalid: u64,
    rejected: BTreeMap<String, u32>,
    span: Span,
}

impl Running {
    /// The `filter` column: the members of the filter asked, then the notes.
    fn filter_json(&self) -> String {
        let mut members = vec![self.filter.members()];
        if let Some(start) = self.start {
            members.push(format!(r#""start":"{start}""#));
        }
        if self.message_limit {
            members.push(r#""gap":"message_limit""#.to_owned());
        }
        members.retain(|m| !m.is_empty());
        format!("{{{}}}", members.join(","))
    }

    /// One frame of this session.
    fn frame(&mut self, len: usize) {
        self.messages += 1;
        self.bytes = self
            .bytes
            .saturating_add(u64::try_from(len).unwrap_or(u64::MAX));
    }

    /// One `EVENT` of this session through `admit`. `Err(())` when the 1% rule ends the session.
    fn admit(&mut self, r: &Received, max_event_size: u32) -> Result<Option<Admitted>, ()> {
        self.received += 1;
        // v0.1 has no dedupe map: every copy gets the full check (docs/spec/collect.md#verification).
        match admit(r, &POLICY, max_event_size, |_| None) {
            Ok(a) => {
                self.found += 1;
                Ok(Some(a))
            }
            Err(reject) => {
                let key = match reject {
                    Reject::TooLarge(kind) => format!("too_large:{}", kind.0),
                    other => other.reason().to_owned(),
                };
                *self.rejected.entry(key).or_default() += 1;
                if matches!(reject, Reject::BadId | Reject::BadSig) {
                    self.invalid += 1;
                    if self.invalid >= INVALID_MIN && self.invalid * 100 > self.received {
                        return Err(());
                    }
                }
                Ok(None)
            }
        }
    }
}

/// The live subscription of one socket.
struct Live {
    /// `REQ`s of the subscription that got no `EOSE` yet.
    unanswered: u32,
    /// The clock time of the last `REQ` (`EOSE_WAIT`).
    asked_at: Duration,
    filter: Filter,
    session: Option<Running>,
    /// The `req` session of the events that came before `EOSE`.
    early: Option<Running>,
}

/// The keepalive of one socket.
struct Keepalive {
    next: Duration,
    waiting: bool,
    missed: u32,
}

/// One open socket and its subscriptions.
struct Conn {
    socket: Socket,
    live: Live,
    /// The recovery `REQ` and its session.
    gap: Option<Running>,
    ping: Keepalive,
    /// After `CLOSED rate-limited:`: the clock time of the next live subscription.
    resubscribe_at: Option<Duration>,
    /// Unix milliseconds of the last frame: proof that the relay was there.
    last_frame_ms: i64,
    /// A send failed or ran out of time: what the socket holds of it is unknown, so nothing more is written on it
    /// and it only drops.
    broken: bool,
}

impl<R: Resolve + Send + Sync + 'static> Actor<R> {
    async fn run(mut self) {
        loop {
            if self.sink.is_closed() {
                return;
            }
            let after = self.connect().await;
            let wait = match after {
                After::Stopped => return,
                After::Failure => self.failure(),
                After::Violation => {
                    self.violations = self.violations.saturating_add(1);
                    retry::violation(self.violations, spread())
                }
            };
            tokio::select! {
                () = self.shared.clock.sleep(wait) => {}
                () = stop_signal(&mut self.stopped) => return,
            }
        }
    }

    /// The next wait on the failure ladder.
    fn failure(&mut self) -> Duration {
        let now = self.shared.clock.now();
        let first = *self.first_failure.get_or_insert(now);
        self.failures = self.failures.saturating_add(1);
        retry::failure(self.failures, now.saturating_sub(first), spread())
    }

    /// A successful request ends the run of failures.
    fn success(&mut self) {
        self.failures = 0;
        self.first_failure = None;
    }

    async fn connect(&mut self) -> After {
        let s = &self.shared;
        let dialled = tokio::select! {
            d = dial::dial(&self.url, &s.guard, s.resolver.as_ref(), &s.table, Kind::Live, s.limits) => d,
            () = stop_signal(&mut self.stopped) => return After::Stopped,
        };
        match dialled {
            // The family, the phases and the outcomes of the dial are for the `open` row of `checks`, which collect
            // writes from v0.3 (docs/spec/census.md#checks).
            Ok(open) => self.read(open.socket).await,
            Err(e) => {
                // A `revisit` (no live place on the address) is no failure for health, which v0.1 does not write; the
                // ladder only paces the next attempt.
                tracing::debug!(relay = self.relay.0, reason = %e, "dial failed");
                After::Failure
            }
        }
    }

    async fn read(&mut self, socket: Socket) -> After {
        let now = self.shared.clock.now();
        let mut c = Conn {
            socket,
            live: Live {
                unanswered: 0,
                asked_at: now,
                filter: Filter::default(),
                session: None,
                early: None,
            },
            gap: None,
            ping: Keepalive {
                next: now + PING_EVERY,
                waiting: false,
                missed: 0,
            },
            resubscribe_at: None,
            last_frame_ms: self.shared.clock.unix_ms(),
            broken: false,
        };
        if self.subscribe(&mut c).await.is_err() {
            return self.lost(&mut c).await;
        }
        loop {
            if self.sink.is_closed() {
                return After::Stopped;
            }
            let now = self.shared.clock.now();
            let wake = c.resubscribe_at.map_or(c.ping.next, |r| r.min(c.ping.next));
            let frame = tokio::select! {
                f = c.socket.ws.next() => f,
                () = self.shared.clock.sleep(wake.saturating_sub(now)) => {
                    match self.timers(&mut c).await {
                        Ok(()) => continue,
                        Err(()) => return self.lost(&mut c).await,
                    }
                }
                () = stop_signal(&mut self.stopped) => return self.goodbye(c).await,
            };
            let at = self.shared.clock.unix_ms();
            let msg = match frame {
                Some(Ok(msg)) => msg,
                Some(Err(tungstenite::Error::Capacity(CapacityError::MessageTooLong {
                    ..
                }))) => {
                    return self.close(&mut c, at, true).await;
                }
                Some(Err(_)) | None => return self.close(&mut c, at, false).await,
            };
            c.last_frame_ms = at;
            let text = match msg {
                Message::Text(text) => Bytes::from(text),
                Message::Pong(_) => {
                    c.ping.waiting = false;
                    c.ping.missed = 0;
                    continue;
                }
                Message::Close(_) => return self.close(&mut c, at, false).await,
                // A ping gets its pong from the WebSocket layer; a binary frame is no NIP-01 message.
                Message::Ping(_) | Message::Binary(_) | Message::Frame(_) => continue,
            };
            if let Some(after) = self.message(&mut c, &text, at).await {
                return after;
            }
        }
    }

    /// The keepalive and the subscription after a refusal pause. `Err` when the second pong in a row is missing or a
    /// send fails.
    async fn timers(&mut self, c: &mut Conn) -> Result<(), ()> {
        let now = self.shared.clock.now();
        if c.resubscribe_at.is_some_and(|r| r <= now) {
            c.resubscribe_at = None;
            self.subscribe(c).await?;
        }
        if c.ping.next <= now {
            if c.ping.waiting {
                c.ping.missed += 1;
                if c.ping.missed >= MISSED_PONGS {
                    return Err(());
                }
            }
            c.ping.waiting = true;
            c.ping.next = now + PING_EVERY;
            send(c, Message::Ping(Bytes::new())).await?;
        }
        Ok(())
    }

    /// The live `REQ`, and the recovery `REQ` of a gap not yet asked (docs/spec/collect.md#live).
    async fn subscribe(&mut self, c: &mut Conn) -> Result<(), ()> {
        let filter = Filter {
            limit: Some(0),
            ..Filter::default()
        };
        req(c, LIVE, filter).await?;
        c.live.unanswered = 1;
        c.live.asked_at = self.shared.clock.now();
        c.live.filter = filter;
        let Some(from_ms) = self.gap_from_ms else {
            return Ok(());
        };
        let now_ms = self.shared.clock.unix_ms();
        let until = unix_s(now_ms);
        let filter = Filter {
            since: Some(unix_s(from_ms).saturating_sub(RECOVERY_MARGIN_S)),
            until: Some(until),
            limit: None,
        };
        if let Some(old) = c.gap.take() {
            self.end(old, Status::Interrupted, now_ms).await;
        }
        req(c, GAP, filter).await?;
        // `until` is in the filter: the window asked ends after it.
        let to = until.saturating_add(1);
        let window = Window {
            t_from: to,
            t_to: to,
        };
        c.gap = Some(self.open(Method::Req, filter, None, now_ms, window).await);
        Ok(())
    }

    /// A text frame. `Some` when it ends the socket.
    async fn message(&mut self, c: &mut Conn, text: &Bytes, at: i64) -> Option<After> {
        let Ok(msg) = RelayMsg::parse(text) else {
            // Not NIP-01: counted on the live session and dropped.
            if let Some(s) = c.live.session.as_mut() {
                s.frame(text.len());
            }
            return None;
        };
        match msg {
            RelayMsg::Event { sub, event } => {
                let raw = text.slice_ref(event);
                self.event(c, &sub, raw, text.len(), at).await
            }
            RelayMsg::Eose { sub } => self.eose(c, &sub, text.len(), at).await,
            RelayMsg::Closed { sub, message } => {
                self.closed(c, &sub, &message, text.len(), at).await
            }
            // v0.1 has no host pause: a `NOTICE` of the refused class only counts (docs/spec/collect.md#live).
            RelayMsg::Notice { .. } | RelayMsg::Other => {
                if let Some(s) = c.live.session.as_mut() {
                    s.frame(text.len());
                }
                None
            }
        }
    }

    async fn event(
        &mut self,
        c: &mut Conn,
        sub: &str,
        raw: Bytes,
        len: usize,
        at: i64,
    ) -> Option<After> {
        let session = match sub {
            LIVE if c.live.session.is_some() => c.live.session.as_mut(),
            LIVE if c.live.unanswered > 0 => {
                let late = self.shared.clock.now().saturating_sub(c.live.asked_at) >= EOSE_WAIT;
                if late {
                    // No `EOSE` within 30 s: the live session starts at this event.
                    self.start_live(c, "first_event", at).await;
                    c.live.session.as_mut()
                } else {
                    // Before `EOSE` the relay ignores `limit:0`: these are `req` copies of their own session.
                    if c.live.early.is_none() {
                        let window = Window { t_from: 0, t_to: 0 };
                        let early = self
                            .open(Method::Req, c.live.filter, None, at, window)
                            .await;
                        c.live.early = Some(early);
                    }
                    c.live.early.as_mut()
                }
            }
            GAP => c.gap.as_mut(),
            // A subscription that is closed, or not ours.
            _ => None,
        };
        let s = session?;
        s.frame(len);
        let r = Received {
            relay: self.relay,
            session: s.id,
            method: s.method,
            raw,
            recv_ms: at,
        };
        match s.admit(&r, self.shared.limits.max_event_size) {
            Ok(Some(a)) => {
                self.report(Report::Copy(a)).await;
                None
            }
            Ok(None) => None,
            Err(()) => Some(self.violation(c, sub, at).await),
        }
    }

    /// An `EOSE`. `Some` when the request it makes fails, which ends the socket.
    async fn eose(&mut self, c: &mut Conn, sub: &str, len: usize, at: i64) -> Option<After> {
        match sub {
            LIVE if c.live.unanswered > 0 => {
                self.success();
                c.live.unanswered -= 1;
                if let Some(s) = c.live.session.as_mut().or(c.live.early.as_mut()) {
                    s.frame(len);
                }
                if c.live.session.is_some() || c.live.unanswered > 0 {
                    return None;
                }
                if c.live.early.is_some() && c.live.filter.since.is_none() {
                    // The relay ignored `limit:0`: the subscription is replaced with one from now.
                    let filter = Filter {
                        since: Some(unix_s(at)),
                        ..c.live.filter
                    };
                    if req(c, LIVE, filter).await.is_err() {
                        return Some(self.lost(c).await);
                    }
                    c.live.unanswered = 1;
                    c.live.asked_at = self.shared.clock.now();
                    c.live.filter = filter;
                    return None;
                }
                let how = if c.live.filter.since.is_some() {
                    "since"
                } else {
                    "eose"
                };
                self.start_live(c, how, at).await;
                None
            }
            GAP => {
                self.success();
                if let Some(mut s) = c.gap.take() {
                    s.frame(len);
                    // The recovery asked up to its request time: a live session that ended at or after it left a
                    // gap of its own, from its end.
                    self.gap_from_ms = self.live_ended_ms.filter(|&end| end >= s.started_ms);
                    self.end(s, Status::Interrupted, at).await;
                    if req_close(c, GAP).await.is_err() {
                        return Some(self.lost(c).await);
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// The live session starts at `at`; the `req` session of the early events ends there.
    async fn start_live(&mut self, c: &mut Conn, how: &'static str, at: i64) {
        if let Some(early) = c.live.early.take() {
            self.end(early, Status::Interrupted, at).await;
        }
        let window = Window { t_from: 0, t_to: 0 };
        let live = self
            .open(Method::Live, c.live.filter, Some(how), at, window)
            .await;
        c.live.session = Some(live);
    }

    async fn closed(
        &mut self,
        c: &mut Conn,
        sub: &str,
        message: &str,
        len: usize,
        at: i64,
    ) -> Option<After> {
        let status = closed_status(message);
        match sub {
            LIVE if c.live.unanswered > 0 || c.live.session.is_some() => {
                c.live.unanswered = 0;
                let mut live = c.live.session.take();
                if let Some(s) = live.as_mut().or(c.live.early.as_mut()) {
                    s.frame(len);
                }
                if let Some(early) = c.live.early.take() {
                    self.end(early, status, at).await;
                }
                self.end_live(live, c.live.filter, status, at, false).await;
                if status != Status::Refused {
                    // `refused_auth` (no AUTH before v0.5) and every other `CLOSED` end the socket.
                    self.close_socket(c).await;
                    return Some(After::Failure);
                }
                // v0.1: the larger of 60 s and the relay's value, in the actor; the subscription and the recovery
                // follow. NIP-01 gives the relay's value no form, so none is read from the text.
                let pause = Pause::next(Refusal::ClosedRateLimited, None, 0, at, spread());
                let wait = u64::try_from(pause.until_ms.saturating_sub(at)).unwrap_or(0);
                c.resubscribe_at = Some(self.shared.clock.now() + Duration::from_millis(wait));
                None
            }
            GAP => {
                if let Some(mut s) = c.gap.take() {
                    s.frame(len);
                    self.end(s, status, at).await;
                }
                None
            }
            _ => None,
        }
    }

    /// The 1% rule ended the session of `sub`: it ends `violation`, the others on the socket `interrupted`.
    async fn violation(&mut self, c: &mut Conn, sub: &str, at: i64) -> After {
        let (live, early, gap) = (c.live.session.take(), c.live.early.take(), c.gap.take());
        let status_of = |violating: bool| {
            if violating {
                Status::Violation
            } else {
                Status::Interrupted
            }
        };
        let live_violates = sub == LIVE && live.is_some();
        if let Some(s) = early {
            self.end(s, status_of(sub == LIVE && !live_violates), at)
                .await;
        }
        if let Some(s) = gap {
            self.end(s, status_of(sub == GAP), at).await;
        }
        if let Some(s) = live {
            self.end_live(Some(s), c.live.filter, status_of(live_violates), at, false)
                .await;
        }
        self.close_socket(c).await;
        After::Violation
    }

    /// The socket ends: every session on it ends `interrupted` at `at`; with `message_limit`, each holds the gap, and
    /// the live request gets a row even when its session had not started.
    async fn close(&mut self, c: &mut Conn, at: i64, message_limit: bool) -> After {
        for mut s in [c.live.early.take(), c.gap.take()].into_iter().flatten() {
            s.message_limit = message_limit;
            self.end(s, Status::Interrupted, at).await;
        }
        let live = c.live.session.take();
        if live.is_some() || message_limit {
            self.end_live(live, c.live.filter, Status::Interrupted, at, message_limit)
                .await;
        }
        self.close_socket(c).await;
        After::Failure
    }

    /// Two missed pongs, or a send that failed: the relay was last there at its last frame.
    async fn lost(&mut self, c: &mut Conn) -> After {
        let at = c.last_frame_ms;
        self.close(c, at, false).await
    }

    /// Clean stop: the live session ends `ok` now, the others `interrupted`, then a short goodbye to the relay.
    async fn goodbye(&mut self, mut c: Conn) -> After {
        let at = self.shared.clock.unix_ms();
        for s in [c.live.early.take(), c.gap.take()].into_iter().flatten() {
            self.end(s, Status::Interrupted, at).await;
        }
        if let Some(live) = c.live.session.take() {
            self.end(live, Status::Ok, at).await;
        }
        let goodbye = async {
            let _ = req_close(&mut c, LIVE).await;
            let _ = c.socket.ws.close(None).await;
        };
        let _ = tokio::time::timeout(GOODBYE_WAIT, goodbye).await;
        After::Stopped
    }

    /// The live session ends; a live request that ended before its session started gets a row that covers nothing.
    async fn end_live(
        &mut self,
        live: Option<Running>,
        filter: Filter,
        status: Status,
        at: i64,
        message_limit: bool,
    ) {
        let mut s = match live {
            Some(s) => {
                // The coverage that a recovery asks for later: from the older start while no recovery got it.
                self.gap_from_ms = self.gap_from_ms.or(Some(at));
                self.live_ended_ms = Some(at);
                s
            }
            None => {
                let window = Window { t_from: 0, t_to: 0 };
                self.open(Method::Live, filter, None, at, window).await
            }
        };
        s.message_limit |= message_limit;
        if status != Status::Violation {
            self.violations = 0;
        }
        self.end(s, status, at).await;
    }

    /// The socket closes; its place in the per-address table returns when it drops. A broken socket gets no close
    /// frame: it drops at once.
    async fn close_socket(&self, c: &mut Conn) {
        if !c.broken {
            let _ = tokio::time::timeout(GOODBYE_WAIT, c.socket.ws.close(None)).await;
        }
        tracing::debug!(relay = self.relay.0, "socket closed");
    }

    async fn open(
        &self,
        method: Method,
        filter: Filter,
        start: Option<&'static str>,
        at: i64,
        window: Window,
    ) -> Running {
        let id = self.shared.ids.next().await;
        let span = tracing::info_span!(
            "session",
            id = id.0,
            relay = self.relay.0,
            method = method_name(method)
        );
        let s = Running {
            id,
            method,
            filter,
            start,
            message_limit: false,
            started_ms: at,
            window,
            found: 0,
            bytes: 0,
            messages: 0,
            received: 0,
            invalid: 0,
            rejected: BTreeMap::new(),
            span,
        };
        s.span.in_scope(|| tracing::debug!("session open"));
        self.report(Report::SessionOpen(SessionOpen {
            session: s.id,
            relay: self.relay,
            method,
            filter: s.filter_json(),
            started_ms: at,
        }))
        .await;
        s
    }

    async fn end(&self, s: Running, status: Status, at: i64) {
        s.span.in_scope(|| {
            tracing::debug!(
                status = status.as_str(),
                found = s.found,
                messages = s.messages,
                "session end"
            );
        });
        let filter = s.filter_json();
        self.report(Report::SessionEnd(SessionEnd {
            session: s.id,
            relay: self.relay,
            method: s.method,
            filter,
            window: s.window,
            started_ms: s.started_ms,
            // A session that got no frame ends at its start when the socket ends at an earlier last frame: it ran
            // for no time, never backwards.
            ended_ms: at.max(s.started_ms),
            found: s.found,
            bytes: s.bytes,
            messages: s.messages,
            rejected: s.rejected,
            status,
        }))
        .await;
    }

    async fn report(&self, r: Report) {
        // A closed sink means collect stops: the read loop sees it and ends.
        let _ = self.sink.send(r).await;
    }
}

/// The status of a session that the relay ended with `CLOSED`, by the machine-readable prefix of NIP-01.
fn closed_status(message: &str) -> Status {
    if Refusal::from_closed(message).is_some() {
        Status::Refused
    } else if message.starts_with("auth-required:") || message.starts_with("restricted:") {
        Status::RefusedAuth
    } else {
        Status::Interrupted
    }
}

fn method_name(m: Method) -> &'static str {
    match m {
        Method::Live => "live",
        Method::Req => "req",
        Method::Neg => "neg",
        Method::Import => "import",
    }
}

/// Awaits the send to its end, under `SEND_WAIT`, and never inside a `select!` branch that another branch can win:
/// `tokio-tungstenite` documents cancel safety for `next` only. A send that fails or runs out of time marks the
/// socket broken; the caller ends the socket.
async fn send(c: &mut Conn, msg: Message) -> Result<(), ()> {
    match tokio::time::timeout(SEND_WAIT, c.socket.ws.send(msg)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) | Err(_) => {
            c.broken = true;
            Err(())
        }
    }
}

async fn req(c: &mut Conn, sub: &str, filter: Filter) -> Result<(), ()> {
    let text = ClientMsg::Req {
        sub: sub.to_owned(),
        filter,
    }
    .encode();
    send(c, Message::text(text)).await
}

async fn req_close(c: &mut Conn, sub: &str) -> Result<(), ()> {
    let text = ClientMsg::Close {
        sub: sub.to_owned(),
    }
    .encode();
    send(c, Message::text(text)).await
}

/// Ends when `stop` was called or the `Handle` dropped.
async fn stop_signal(stopped: &mut watch::Receiver<bool>) {
    let _ = stopped.wait_for(|s| *s).await;
}

/// A random spread in ±20% for the next wait (docs/spec/collect.md#backoff).
fn spread() -> i32 {
    let s = bigbrotr_core::refusal::SPREAD_PERMILLE;
    rand::random_range(-s..=s)
}

/// Unix seconds of Unix milliseconds, rounded down.
fn unix_s(ms: i64) -> u64 {
    u64::try_from(ms.div_euclid(1000)).unwrap_or(0)
}
