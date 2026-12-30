//! The messages of the live socket (docs/spec/collect.md#live, docs/spec/collect.md#verification): each frame to
//! its session, the marks of the message limit, `EOSE` and `CLOSED`, and the end of the sessions of the socket.

use std::sync::atomic::Ordering;
use std::time::Duration;

use bigbrotr_core::permit::{Permit, PoolKind};
use bigbrotr_core::refusal::{Closed, Refusal};
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::session::Status;
use bigbrotr_core::verify::Reject;
use bigbrotr_core::{Method, Received};
use bytes::Bytes;
use tokio::sync::mpsc::error::TrySendError;

use super::{
    Actor, After, Cause, Conn, GAP, LATE_REFUSALS, LATE_REFUSALS_SPAN, LIVE_DROPS, LIVE_DROPS_SPAN,
    RENEW, close_live_sub, pooled, req_close, running, stop_reading, unwant_live,
};
use crate::actor::status::{NoLive, ReqFilter};
use crate::actor::{
    Cost, FirstAnswer, GOODBYE_WAIT, OwnFault, Report, Running, Stop, created_at, delivery, unix_s,
};
use crate::dial::Resolve;
use crate::limit::Mark;
use crate::msg::{Filter, RelayMsg};
use crate::refused::{self, Answer};

impl<R: Resolve + Send + Sync + 'static> Actor<R> {
    /// A report of the live part to collect. A full channel stops the reads like a brake: the time the report waits
    /// is unread time, and the pause limit counts it.
    pub(super) async fn emit(&mut self, c: &mut Conn, report: Report) {
        match self.ctx.sink.try_send(report) {
            // A closed sink means collect stops: the read loop sees it and ends.
            Ok(()) | Err(TrySendError::Closed(_)) => {}
            Err(TrySendError::Full(report)) => {
                let now = self.ctx.shared.clock.now();
                stop_reading(c, now, self.ctx.shared.clock.unix_ms());
                self.ctx.report(report).await;
            }
        }
    }

    /// `Ctx::end` through `emit`, for a session of the live socket. The row of the live session and of a recovery
    /// carries the gap start that this end leaves; the `req` row of the early events (its window is empty, a
    /// recovery's is after its `until`) changes no gap.
    pub(super) async fn end(&mut self, c: &mut Conn, s: Running, status: Status, at: i64) {
        let gap = (s.method == Method::Live || s.window.t_to > 0).then_some(self.gap_from_ms);
        let report = self.ctx.ended(s, status, at, gap);
        self.emit(c, report).await;
        self.note_reads(c);
    }

    /// A new session with the next id of the process, of the kinds of the live subscription; its open row goes to
    /// collect through `emit`.
    pub(super) async fn open(
        &mut self,
        c: &mut Conn,
        method: Method,
        filter: Filter,
        at: i64,
    ) -> Running {
        let id = self.ctx.shared.ids.next().await;
        let mut s = self.ctx.running(id, c.access, method, filter, at);
        s.listed = c.live.listed.clone();
        self.announce(c, s).await
    }

    /// The open row of `s` to collect through `emit`.
    pub(super) async fn announce(&mut self, c: &mut Conn, s: Running) -> Running {
        let report = self.ctx.open_row(&s);
        self.emit(c, report).await;
        s
    }

    /// With `Shared::evidence`: a message of the relay at `at` (`text`, or a pong for `None`) that counts in
    /// `Report::Delivered`.
    pub(super) async fn deliver(&mut self, c: &mut Conn, text: Option<&[u8]>, at: i64) {
        if !self.ctx.shared.evidence {
            return;
        }
        let event = match text.map(delivery) {
            None => false,
            Some(Some(event)) => event,
            Some(None) => return,
        };
        if let Some(done) = self.delivered.add(self.ctx.relay, at, event) {
            self.emit(c, Report::Delivered(done)).await;
        }
    }

    /// Whether `text`, read at the clock time `read_at`, is the first answer of the live `REQ` that waits for one
    /// (`answered`). Decided when the frame is read, before it waits for its live permit: a wait of ours is no delay
    /// of the relay.
    pub(super) async fn first_answer(&mut self, c: &mut Conn, text: &[u8], read_at: Duration) {
        if !c.live.awaits {
            return;
        }
        let answer = match RelayMsg::parse(text) {
            Ok(RelayMsg::Event { sub, .. }) if sub == c.live.sub => FirstAnswer::Event,
            Ok(RelayMsg::Eose { sub }) if sub == c.live.sub => FirstAnswer::Eose,
            Ok(RelayMsg::Closed { sub, message, .. }) if sub == c.live.sub => {
                // The next filter goes out (`list_refused`): this is no answer of the relay to a read.
                let next = match Closed::parse(&message).status() {
                    Status::Refused => false,
                    Status::RefusedAuth => self.ctx.shared.auth.is_none(),
                    _ => true,
                };
                if next && c.live.listed.is_some() {
                    return;
                }
                // `blocked:` to an open filter alone is no refusal of this reader, which the census would read in it.
                let closed = Closed::parse(&message);
                if closed == Closed::Blocked && !self.refuses_reader(c, closed) {
                    return;
                }
                FirstAnswer::Closed(message)
            }
            Ok(RelayMsg::Other) if RelayMsg::kind(text).as_deref() == Some("AUTH") => {
                FirstAnswer::Auth
            }
            _ => return,
        };
        self.answered(c, answer, read_at).await;
    }

    /// `answer` at the clock time `at`, when the live `REQ` waits for its first one (`Report::Answered`). Its delay
    /// is known only when the socket was read all the time since the `REQ`. It is taken on the monotonic clock, as
    /// the phases of the dial: the system clock can step between the `REQ` and the answer.
    pub(super) async fn answered(&mut self, c: &mut Conn, answer: FirstAnswer, at: Duration) {
        if !std::mem::take(&mut c.live.awaits) {
            return;
        }
        let delay = at.saturating_sub(c.live.asked_at);
        let report = Report::Answered {
            relay: self.ctx.relay,
            asked_ms: c.live.asked_ms,
            ms: c
                .live
                .unread
                .is_zero()
                .then(|| i64::try_from(delay.as_millis()).unwrap_or(i64::MAX)),
            answer,
        };
        self.emit(c, report).await;
    }

    /// `Ctx::refused` through `emit`.
    pub(super) async fn refused(&mut self, c: &mut Conn, answer: &Answer<'_>) -> bool {
        let Some(report) = self.ctx.refusal(answer) else {
            return false;
        };
        self.emit(c, report).await;
        true
    }

    /// `cost` counts in one session: the one of `sub` that runs; for a message of no subscription (`None`), or of one
    /// with no session, the live session, else the next one (docs/spec/data.md#session-bytes).
    fn count(&mut self, c: &mut Conn, sub: Option<&str>, cost: Cost) {
        if let Some(sub) = sub
            && let Some(s) = running(c, sub)
        {
            s.cost += cost;
        } else if let Some(live) = c.live.session.as_mut() {
            live.cost += cost;
        } else {
            self.held += cost;
        }
    }

    /// The socket ends: what it read and no session counted yet counts now. A message that waits for its permit, and
    /// the bytes of dropped messages that no mark counted (a message whose end never came).
    pub(super) fn settle(&mut self, c: &mut Conn) {
        if let Some((text, _)) = c.pending.take() {
            let sub = RelayMsg::event_sub(&text);
            self.count(c, sub.as_deref(), Cost::message(text.len()));
        }
        let left = Cost::dropped(0, c.socket.ws.get_ref().unmarked());
        let sub = c.dropping.take().unwrap_or_else(|| c.live.sub.clone());
        self.count(c, Some(&sub), left);
    }

    /// A text frame and the permit of its bytes. `Some` when it ends the socket.
    pub(super) async fn message(
        &mut self,
        c: &mut Conn,
        text: &Bytes,
        permit: Permit,
        at: i64,
    ) -> Option<After> {
        // The bytes read up to this frame count for its session: `req` for a frame of a recovery subscription, else
        // `live` (`bb_net_received_bytes_total{method}`).
        let parsed = RelayMsg::parse(text);
        let sub = match &parsed {
            Ok(
                RelayMsg::Event { sub, .. } | RelayMsg::Eose { sub } | RelayMsg::Closed { sub, .. },
            ) => Some(&**sub),
            _ => None,
        };
        let method = if sub.is_some_and(|sub| sub.starts_with(GAP)) {
            Method::Req
        } else {
            Method::Live
        };
        let received = self.ctx.shared.table.metrics().received(method);
        c.socket.ws.get_mut().count_read(&received);
        let cost = Cost::message(text.len());
        // An event can open the session that counts it (`event`).
        if !matches!(parsed, Ok(RelayMsg::Event { .. })) {
            self.count(c, sub, cost);
        }
        // Not NIP-01: counted and dropped.
        let msg = parsed.ok()?;
        match msg {
            RelayMsg::Event { sub, event } => {
                let now = self.ctx.shared.clock.now();
                self.bucket.take(now);
                self.rate.event();
                let bucket = self.bucket.level(now);
                self.ctx.note(|s| {
                    s.live_event_at_ms = Some(at);
                    s.bucket = bucket;
                });
                let raw = text.slice_ref(event);
                self.event(c, &sub, raw, cost, permit, at).await
            }
            RelayMsg::Eose { sub } => self.eose(c, &sub, at).await,
            RelayMsg::Closed {
                sub,
                message,
                params,
            } => self.closed(c, &sub, &message, params.as_deref(), at).await,
            RelayMsg::Notice { message } => {
                // A `NOTICE` of the refused class pauses the host; the live subscription stays open and is read
                // (docs/spec/collect.md#live). It is a refusal only while a request of the socket has no other answer.
                let answer = Answer::Notice {
                    text: &message,
                    answered: !c.waits(),
                };
                if self.refused(c, &answer).await {
                    // It answers every request that waits on the socket: each gives one refused `NOTICE` at most; its
                    // `CLOSED rate-limited:` still counts (docs/spec/collect.md#backoff, rule 4).
                    c.live.refused = true;
                    c.gap_refused = true;
                } else if c.live.list_waits() {
                    let now = self.ctx.shared.clock.now();
                    c.live.noticed.get_or_insert(now);
                }
                None
            }
            // `parse` reads no `COUNT` and no `NEG-*`: each is `Other`. A challenge is kept for the socket; the `OK`
            // of its `AUTH` decides the requests that wait for it.
            RelayMsg::Other
            | RelayMsg::Count { .. }
            | RelayMsg::NegMsg { .. }
            | RelayMsg::NegErr { .. } => match c.nip42.read(text) {
                Some(true) => self.auth_ok(c, at).await,
                Some(false) => self.auth_failed(c, at).await,
                None => None,
            },
        }
    }

    pub(super) async fn event(
        &mut self,
        c: &mut Conn,
        sub: &str,
        raw: Bytes,
        cost: Cost,
        permit: Permit,
        at: i64,
    ) -> Option<After> {
        let early = sub == c.live.sub && c.live.waits_at(self.ctx.shared.clock.now());
        let Some(s) = self.session(c, sub, at).await else {
            self.count(c, None, cost);
            return None;
        };
        // The receive time is read after the last wait of the frame, its permit and the id of a session that it
        // opens: collect moves W to 1 s before the time of a mark on its channel, so only the checks, with their
        // turn on the verify pool (bounded: `crate::verify`), may lie between this instant and the channel
        // (docs/spec/flow.md#live-first).
        let recv_ms = self.ctx.shared.clock.unix_ms();
        s.cost += cost;
        let r = Received {
            relay: self.ctx.relay,
            session: s.id,
            method: s.method,
            access: s.access,
            raw,
            recv_ms,
            permit,
        };
        let admitted = s.admit(r, &self.ctx.shared).await;
        self.ctx.skip(s.skip.take()).await;
        match admitted {
            Ok(Ok(_)) => s.found += 1,
            Ok(Err(Reject::Skipped { .. })) => s.skipped(),
            Ok(Err(_)) | Err(()) => {}
        }
        // A session that the keepalive ends, ends at its last frame: never before a copy of it.
        c.last_frame_ms = recv_ms;
        if early && let Ok(verdict) = &admitted {
            let copy = verdict.as_ref().map(|(copy, _)| copy);
            let created = created_at(copy.map_err(|r| *r));
            c.live.stored.event(created, unix_s(recv_ms));
            // At once: no `EOSE` may follow.
            if c.live.stored.is_page() {
                self.ctx.limit_zero_ignored.store(true, Ordering::Relaxed);
            }
        }
        match admitted {
            Ok(Ok((copy, permit))) => {
                self.emit(c, Report::Copy { copy, permit }).await;
                None
            }
            Ok(Err(_)) => None,
            Err(()) => Some(self.violation(c, sub, at).await),
        }
    }

    /// The session of an `EVENT` of `sub` that arrived at `at`; `None` for a subscription that is closed, or not ours.
    pub(super) async fn session<'c>(
        &mut self,
        c: &'c mut Conn,
        sub: &str,
        at: i64,
    ) -> Option<&'c mut Running> {
        if sub == c.live.sub {
            if !c.live.taken {
                self.took(c);
            }
            // Its filter names no id: the relay answers a broad one.
            self.ctx.proven.store(true, Ordering::Relaxed);
        }
        match sub {
            _ if sub == c.live.sub && c.live.session.is_some() => c.live.session.as_mut(),
            _ if sub == c.live.sub && c.live.unanswered > 0 => {
                if !c.live.waits_at(self.ctx.shared.clock.now()) {
                    // No `EOSE` within 30 s: the live session starts at this event, and the relay answered, as with
                    // an `EOSE` (docs/spec/collect.md#backoff). Events before the limit reset nothing: they can be
                    // the stored answer of a relay that ignores `limit:0` and then drops.
                    self.success();
                    self.start_live(c, "first_event", at).await;
                    c.live.session.as_mut()
                } else if c.live.next.is_some() {
                    // A renewal: events of the subscription before the new `EOSE` (docs/spec/collect.md#live).
                    c.live.next.as_mut()
                } else {
                    // The store of the relay can send these: they are `req` copies of their own session.
                    if c.live.early.is_none() {
                        let filter = c.live.filter.clone();
                        let early = self.open(c, Method::Req, filter, at).await;
                        c.live.early = Some(early);
                    }
                    c.live.early.as_mut()
                }
            }
            // The 60 s restart after a pause; or the subscription that the renewal closed, before the answer of
            // the new one.
            _ if c.live.owns(sub) => c.live.next.as_mut(),
            _ if sub == c.gap_sub => c.gap.as_mut(),
            _ => None,
        }
    }

    /// A mark of `limit::Limit`: a `Large` one asks for the message pool (`large`); the others mark a text message
    /// above the message limit, which `Limit` reads and drops unheld (docs/spec/config.md#event-size). At its `Head`
    /// the session of its subscription counts the message and its bytes so far and holds the message-limit gap, and
    /// the socket stays. A live session ends at the message, and the next one starts at once on the same
    /// subscription: the live coverage misses this message only, which the gap names, so no recovery asks for it
    /// again; past `LIVE_DROPS` in `LIVE_DROPS_SPAN` the running live session holds the gap and reads on, as the
    /// recovery `req` does, so the socket stays and the session rows stay bounded. A message that is no `EVENT` (a
    /// `CLOSED`, an `EOSE`) cannot be read, so the socket ends, every session with the gap. At its `Tail` the rest of
    /// its bytes count in the session of its subscription that runs then (`count`). `at` and `read_at`: the Unix and
    /// the clock time of its read.
    pub(super) async fn dropped(
        &mut self,
        c: &mut Conn,
        mark: Mark,
        at: i64,
        read_at: Duration,
    ) -> Option<After> {
        let (head, bytes) = match mark {
            Mark::Head { head, bytes } => {
                self.deliver(c, Some(&head), at).await;
                (head, bytes)
            }
            Mark::Tail { bytes } => {
                let sub = c.dropping.take();
                self.count(c, sub.as_deref(), Cost::dropped(0, bytes));
                return None;
            }
            Mark::Large { bytes } => return self.large(c, bytes, at).await,
        };
        // A message in fragments that passed the limit after it took bytes of the message pool: dropped unheld.
        c.pooled.clear();
        let cost = Cost::dropped(1, bytes);
        let Some(sub) = RelayMsg::event_sub(&head) else {
            self.count(c, None, cost);
            return Some(self.close(c, at, Cause::MessageLimit).await);
        };
        if sub == c.live.sub {
            self.answered(c, FirstAnswer::Event, read_at).await;
        }
        let Some(s) = self.session(c, &sub, at).await else {
            self.count(c, None, cost);
            return None;
        };
        s.cost += cost;
        s.message_limit = true;
        let live = sub == c.live.sub && c.live.session.is_some();
        c.dropping = Some(sub);
        if !live {
            return None;
        }
        let now = self.ctx.shared.clock.now();
        while self
            .live_drops
            .front()
            .is_some_and(|&t| now.saturating_sub(t) >= LIVE_DROPS_SPAN)
        {
            self.live_drops.pop_front();
        }
        if self.live_drops.len() >= LIVE_DROPS {
            return None;
        }
        self.live_drops.push_back(now);
        let mut live = c.live.session.take()?;
        self.interrupted(&mut live, Cause::MessageLimit);
        self.end(c, live, Status::Interrupted, at).await;
        self.open_live(c, "resume", at).await;
        None
    }

    /// A text message under the limit passes the socket reserve with its next frame: the `bytes` above the reserve
    /// come from the message pool before its payload is read (docs/spec/flow.md#permits, item 5). Without room the
    /// socket waits (`Next::Pooled`), and the pause rule counts the wait as any brake (`braked`). Bytes that the whole
    /// pool can never hold beside those that the earlier frames of the message hold end the socket as a message above
    /// the limit, as the live pool does: such a message would wait on itself.
    pub(super) async fn large(&mut self, c: &mut Conn, bytes: u64, at: i64) -> Option<After> {
        let held: u64 = c.pooled.iter().map(Permit::bytes).sum();
        if held.saturating_add(bytes) > self.ctx.pool.size(PoolKind::Message) {
            return Some(self.close(c, at, Cause::MessageLimit).await);
        }
        match self.ctx.pool.try_take(PoolKind::Message, bytes) {
            Some(permit) => pooled(c, permit),
            None => c.wants_pool = Some((bytes, at)),
        }
        None
    }

    /// An `EOSE`. `Some` when the request it makes fails, which ends the socket.
    pub(super) async fn eose(&mut self, c: &mut Conn, sub: &str, at: i64) -> Option<After> {
        match sub {
            // Only an answer of the live subscription that runs: the `EOSE` of one that the renewal closed is no
            // answer to the new `REQ`.
            _ if sub == c.live.sub && c.live.unanswered > 0 => {
                self.success();
                self.took(c);
                c.live.unanswered -= 1;
                if c.live.session.is_none()
                    && let Some(early) = c.live.early.as_mut()
                {
                    // The stored answer to the live `REQ` ended: one page of the early `req` session.
                    early.cost.pages += 1;
                }
                if c.live.session.is_some() || c.live.unanswered > 0 {
                    self.note_reads(c);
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
            // Only the `EOSE` of the recovery that runs is a successful request: a repeated one, or one of an earlier
            // recovery, resets nothing.
            _ if sub == c.gap_sub => {
                if let Some(mut s) = c.gap.take() {
                    self.success();
                    s.cost.pages += 1;
                    // The recovery asked up to its request time: the gap that stays starts at the earliest time
                    // after it that no live session read. A subscription that still waits for its answer reads from
                    // the request on once its session starts (`start_live`).
                    self.gap_from_ms = c.gap_unread.take();
                    c.live.reads_gap = c.gap_waits.take();
                    self.end(c, s, Status::Interrupted, at).await;
                    if req_close(c, sub).await.is_err() {
                        return Some(self.lost(c).await);
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// The live session starts at `at`, with the id that its copies before it carry when there were such; the `req`
    /// session of the early events ends there.
    pub(super) async fn start_live(&mut self, c: &mut Conn, how: &'static str, at: i64) {
        if let Some(early) = c.live.early.take() {
            self.end(c, early, Status::Interrupted, at).await;
        }
        self.open_live(c, how, at).await;
        c.renew_at = Some(self.ctx.shared.clock.now() + RENEW);
        // This subscription was open at the relay from before the recovery request, so its session reads the time
        // from that request on: the gap that an answered recovery left at its request time ends, and a recovery that
        // still runs leaves none (only its `EOSE` reads `gap_unread`, so one that ended with no answer changes
        // nothing). A number of an earlier subscription matches nothing.
        // One that waits for the proof of its relay reads nothing yet (docs/spec/collect.md#live-proof).
        let reads = c.live.session.is_some();
        if c.live.reads_gap.take() == Some(self.live_sub) && reads {
            self.gap_from_ms = None;
            self.note_reads(c);
        }
        if c.gap_waits.take() == Some(self.live_sub) && reads {
            c.gap_unread = None;
        }
    }

    pub(super) async fn closed(
        &mut self,
        c: &mut Conn,
        sub: &str,
        message: &str,
        params: Option<&str>,
        at: i64,
    ) -> Option<After> {
        let closed = Closed::parse(message);
        let status = closed.status();
        match sub {
            // Only the `CLOSED` of the live subscription that runs ends it: one of an earlier subscription (the
            // answer to the `CLOSE` of the renewal) ends nothing.
            _ if sub == c.live.sub && c.live.subscribed => {
                // A refusal for AUTH keeps the socket while its one `AUTH` waits for its `OK` (`answer_auth`).
                let auth = status == Status::RefusedAuth && self.answer_auth(c, Some(closed)).await;
                c.live.unanswered = 0;
                c.live.subscribed = false;
                unwant_live(c);
                // A list of kinds that the relay does not take is no refusal of a read: the next filter goes out.
                let next = status != Status::Refused && !auth && self.list_refused(c);
                let answer = if self.refuses_reader(c, closed) {
                    Answer::Read { message, params }
                } else {
                    Answer::Closed { message, params }
                };
                let blocked = !next && refused::classify(&answer) == Some(Refusal::ClosedBlocked);
                let status = if blocked { Status::Refused } else { status };
                let ends_socket = blocked || status != Status::Refused && !auth && !next;
                if ends_socket {
                    self.settle(c);
                }
                let live = c.live.session.take();
                if let Some(early) = c.live.early.take() {
                    self.end(c, early, status, at).await;
                }
                if live.is_some() || !next {
                    let cause = Cause::Closed(closed);
                    self.end_live(c, live, status, at, cause).await;
                }
                if auth || next {
                    return None;
                }
                if blocked {
                    self.refused(c, &answer).await;
                }
                if ends_socket {
                    return Some(self.closed_socket(c, closed, at).await);
                }
                // The host pause; after it the subscription and the recovery of the gap
                // (docs/spec/collect.md#backoff, rule 3).
                self.refused(c, &answer).await;
                self.hold_for_pause(c);
                None
            }
            // Only the `CLOSED` of the recovery that runs answers a request: a repeated one, or one of an earlier
            // recovery (the answer to its `CLOSE`), refuses nothing.
            _ if sub == c.gap_sub => {
                if let Some(s) = c.gap.take() {
                    self.end(c, s, status, at).await;
                    if status == Status::Refused {
                        let answer = Answer::Closed { message, params };
                        self.refused(c, &answer).await;
                    }
                    if status == Status::RefusedAuth {
                        self.answer_auth(c, None).await;
                        if c.broken {
                            return Some(self.lost(c).await);
                        }
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// A `CLOSED` of the live subscription with `closed` ends the socket at `at`, with no AUTH or after one that the
    /// relay did not accept: a refusal for AUTH and every `CLOSED` but `rate-limited:`. The recovery on it ends
    /// `interrupted`, and its gap stays for the next connection. A fixed refusal does not go on the failure ladder
    /// (docs/spec/collect.md#backoff, rule 8): `blocked:` waits for the end of the host pause, one for AUTH for a
    /// probe, or for the clock of the host when only that kept an `AUTH` from going out. One of a filter that the relay
    /// had taken refuses nothing yet (`refused_late`).
    pub(super) async fn closed_socket(&mut self, c: &mut Conn, closed: Closed, at: i64) -> After {
        let reason = closed.reason();
        self.ctx.note(|s| s.last_error = Some(reason.into()));
        if let Some(gap) = c.gap.take() {
            self.end(c, gap, Status::Interrupted, at).await;
        }
        self.close_socket(c).await;
        let login = closed.status() == Status::RefusedAuth;
        if self.refuses_reader(c, closed) {
            return After::Refused;
        }
        // Also of a filter that the relay had taken: the clock is no refusal of it.
        if login && c.unsigned {
            self.ctx.own.unsigned();
            return After::Own(OwnFault::Clock);
        }
        // A `blocked:` here refuses the open filter, the only one that the policy has.
        if !login && closed != Closed::Blocked || c.live.taken && !self.refused_late(c) {
            return After::Failure;
        }
        if login {
            self.ctx.note(|s| s.auth_required = Some(true));
        }
        let why = if login {
            NoLive::AuthRequired
        } else {
            NoLive::Blocked
        };
        self.ctx.refuses(Some(why));
        After::Shut
    }

    /// Whether the relay refuses every live `REQ` although it took the one that it closes now for good. The next
    /// connection asks it again, and after `LATE_REFUSALS` of them the next filter.
    fn refused_late(&mut self, c: &Conn) -> bool {
        let now = self.ctx.shared.clock.now();
        let late = &mut self.late_refusals;
        late.retain(|&t| now.saturating_sub(t) < LATE_REFUSALS_SPAN);
        if late.len() < LATE_REFUSALS {
            late.push_back(now);
            return false;
        }
        !self.next_filter(c)
    }

    /// Whether `closed`, of the last filter of the live `REQ`, refuses this reader and not the filter: `blocked:` to a
    /// filter that lists kinds, or to the open one after the relay took no list (docs/spec/collect.md#live-filter).
    fn refuses_reader(&self, c: &Conn, closed: Closed) -> bool {
        let lists = c.live.asks == ReqFilter::Kept || self.ctx.shared.live_lists.is_some();
        closed == Closed::Blocked && lists
    }

    /// The 1% rule ended the session of `sub`: it ends `violation`, the others on the socket `interrupted`.
    pub(super) async fn violation(&mut self, c: &mut Conn, sub: &str, at: i64) -> After {
        self.settle(c);
        self.ctx
            .note(|s| s.last_error = Some(CheckReason::Invalid.into()));
        let (live, early, gap) = (c.live.session.take(), c.live.early.take(), c.gap.take());
        let status_of = |violating: bool| {
            if violating {
                Status::Violation
            } else {
                Status::Interrupted
            }
        };
        let live_violates = sub == c.live.sub && live.is_some();
        if let Some(s) = early {
            self.end(c, s, status_of(sub == c.live.sub && !live_violates), at)
                .await;
        }
        if let Some(s) = gap {
            self.end(c, s, status_of(sub == c.gap_sub), at).await;
        }
        if let Some(s) = live {
            let status = status_of(live_violates);
            self.end_live(c, Some(s), status, at, Cause::Violation)
                .await;
        }
        self.end_waiting(c, status_of(c.live.owns(sub)), at, Cause::Violation)
            .await;
        self.close_socket(c).await;
        After::Violation
    }

    /// The socket ends by `cause`: every session on it ends `interrupted` at `at`; at a message limit, each holds the
    /// gap, and the live request gets a row even when its session had not started. A session that held the gap of a
    /// dropped message keeps it at any cause.
    pub(super) async fn close(&mut self, c: &mut Conn, at: i64, cause: Cause) -> After {
        self.settle(c);
        // A relay can end the socket at a message above its limit, and a list of kinds is the longest one it gets.
        if c.live.waits() && matches!(cause, Cause::CloseFrame | Cause::ReadError) {
            self.next_filter(c);
        }
        if let Some(reason) = cause.reason() {
            self.ctx.note(|s| s.last_error = Some(reason.into()));
        }
        let message_limit = cause == Cause::MessageLimit;
        for mut s in [c.live.early.take(), c.gap.take()].into_iter().flatten() {
            s.message_limit |= message_limit;
            self.end(c, s, Status::Interrupted, at).await;
        }
        let live = c.live.session.take();
        if live.is_some() || message_limit {
            self.end_live(c, live, Status::Interrupted, at, cause).await;
        }
        self.end_waiting(c, Status::Interrupted, at, cause).await;
        self.close_socket(c).await;
        After::Failure
    }

    /// The probe flagged the relay `broad filters refused`: a live subscription there receives nothing, so it would
    /// claim coverage it does not have (docs/spec/collect.md#class). Every session on the socket ends `interrupted`
    /// now, and the socket closes.
    pub(super) async fn broad_refused(&mut self, c: &mut Conn) -> After {
        let at = self.ctx.shared.clock.unix_ms();
        self.close(c, at, Cause::BroadFiltersRefused).await;
        After::Flagged
    }

    /// Two missed pongs, or a send that failed (which marks the socket broken): the relay was last there at its last
    /// frame.
    pub(super) async fn lost(&mut self, c: &mut Conn) -> After {
        let at = c.last_frame_ms;
        let cause = if c.broken {
            Cause::SendFailed
        } else {
            Cause::MissedPongs
        };
        self.close(c, at, cause).await
    }

    /// `stop`: every session on the socket ends at the last instant read (now, or where reading stopped), then a short
    /// goodbye to the relay. The live session ends `ok` at `Stop::Clean` and `interrupted` at `Stop::Removed` or when
    /// the handle dropped; the others end `interrupted`.
    pub(super) async fn goodbye(&mut self, c: &mut Conn) -> After {
        self.settle(c);
        let at = self.read_until(c);
        for s in [c.live.early.take(), c.gap.take()].into_iter().flatten() {
            self.end(c, s, Status::Interrupted, at).await;
        }
        let stop = *self.stopped.borrow();
        let status = match stop {
            Some(Stop::Clean) => Status::Ok,
            Some(Stop::Removed) | None => Status::Interrupted,
        };
        if let Some(mut live) = c.live.session.take() {
            // With no stop the handle dropped: collect ends with no clean stop (a lost schema lock, a lost engine)
            // and writes no row of this end, and the repair of the next start closes the session
            // (docs/spec/collect.md#start-stop-crash). A line would make it look closed.
            if stop == Some(Stop::Removed) {
                self.interrupted(&mut live, Cause::Stop);
            }
            self.end(c, live, status, at).await;
        }
        if stop.is_some() {
            self.end_waiting(c, status, at, Cause::Stop).await;
        }
        let goodbye = async {
            let _ = close_live_sub(c).await;
            let _ = c.socket.ws.close(None).await;
        };
        let _ = tokio::time::timeout(GOODBYE_WAIT, goodbye).await;
        After::Stopped
    }

    /// The live session ends by `cause`; a live request that ended before its session started gets a row that covers
    /// nothing.
    pub(super) async fn end_live(
        &mut self,
        c: &mut Conn,
        live: Option<Running>,
        status: Status,
        at: i64,
        cause: Cause,
    ) {
        let mut s = match live {
            Some(s) => {
                // The coverage that a recovery asks for later: from the older start while no recovery got it.
                self.gap_from_ms = self.gap_from_ms.or(Some(at));
                // A recovery that runs asked up to its request: the first end after it starts the gap it leaves.
                if let Some(gap) = &c.gap {
                    c.gap_unread = c.gap_unread.or(Some(at.max(gap.started_ms)));
                }
                s
            }
            None => {
                let s = self.next_live(c, at).await;
                self.announce(c, s).await
            }
        };
        s.message_limit |= cause == Cause::MessageLimit;
        // A live session that another session's violation ended (the recovery, the early `req`) ends no run of
        // violations: the relay gets the next, longer wait.
        if status != Status::Violation && cause != Cause::Violation {
            self.violations = 0;
        }
        if status == Status::Interrupted {
            self.interrupted(&mut s, cause);
        }
        self.end(c, s, status, at).await;
    }

    /// The cause and the one line of a live session that ends `interrupted`. The relay is its id: its URL is relay
    /// bytes, which never enter a log (docs/spec/code.md#logs).
    pub(super) fn interrupted(&self, live: &mut Running, cause: Cause) {
        live.cause = Some(cause.to_string());
        tracing::debug!(
            relay_id = self.ctx.relay.0,
            session = live.id.0,
            cause = %cause,
            "live session interrupted"
        );
    }

    /// The socket closes; its place in the per-address table returns when it drops. A broken socket gets no close
    /// frame: it drops at once.
    pub(super) async fn close_socket(&self, c: &mut Conn) {
        if !c.broken {
            let _ = tokio::time::timeout(GOODBYE_WAIT, c.socket.ws.close(None)).await;
        }
        tracing::debug!(relay_id = self.ctx.relay.0, "socket closed");
    }
}
