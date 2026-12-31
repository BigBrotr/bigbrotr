//! The messages of the live socket (docs/spec/collect.md#live, docs/spec/collect.md#verification): each frame to
//! its session, the marks of the message limit, `EOSE` and `CLOSED`, and the end of the sessions of the socket.

use std::sync::atomic::Ordering;
use std::time::Duration;

use bigbrotr_core::permit::{Permit, PoolKind};
use bigbrotr_core::reading::End;
use bigbrotr_core::refusal::{Closed, Refusal};
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::verify::Reject;
use bigbrotr_core::{Method, Received, Window};
use bytes::Bytes;
use tokio::sync::mpsc::error::TrySendError;

use super::{
    Actor, After, Cause, Conn, LATE_REFUSALS, LATE_REFUSALS_SPAN, RENEW, SO_FAR, close_live_sub,
    pooled, stop_reading,
};
use crate::actor::status::{NoLive, ReqFilter};
use crate::actor::{
    Began, Cost, FirstAnswer, GOODBYE_WAIT, OwnFault, Report, Stop, created_at, delivery, unix_s,
};
use crate::dial::Resolve;
use crate::limit::Mark;
use crate::msg::RelayMsg;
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

    /// A live reading begins at `at`: what comes from now on is heard.
    pub(super) async fn starts(&mut self, c: &mut Conn, at: i64) {
        c.s.started_ms = at;
        c.live.is_heard = true;
        c.so_far_at = Some(self.ctx.shared.clock.now() + SO_FAR);
        let began = Began {
            relay: self.ctx.relay,
            started_ms: at,
            access: c.s.access,
            method: Method::Live,
            window: Window::EMPTY,
            kinds: c.live.filter.kinds.clone(),
        };
        self.emit(c, Report::Began(began)).await;
        self.note_reads(c);
    }

    /// The reading that runs, if any, ends at `at` by `cause`. Without one, what came counts in the next.
    pub(super) async fn ends(&mut self, c: &mut Conn, at: i64, cause: Cause) {
        if !std::mem::take(&mut c.live.is_heard) {
            return;
        }
        c.so_far_at = None;
        // Only bad events in a row make a run of violations.
        if cause != Cause::Violation {
            self.violations = 0;
        }
        tracing::debug!(relay_id = self.ctx.relay.0, cause = %cause, "live reading ended");
        let next = self.ctx.running(c.access, Method::Live);
        let s = std::mem::replace(&mut c.s, next);
        let end = match cause.why() {
            None => End::Complete,
            Some(reason) => End::Short { reached: 0, reason },
        };
        let ended = self.ctx.so_far(&s, end, at);
        self.emit(c, Report::Ended(ended)).await;
        self.note_reads(c);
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
                let next = match Closed::parse(&message) {
                    Closed::RateLimited => false,
                    word if word.wants_login() => self.ctx.shared.auth.is_none(),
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

    /// The socket ends: what it read and nobody counted yet counts now, a message that waits for its permit and the bytes of
    /// a dropped one whose end never came.
    pub(super) fn settle(&mut self, c: &mut Conn) {
        if let Some((text, _)) = c.pending.take() {
            c.s.cost += Cost::message(text.len());
        }
        c.s.cost += Cost::dropped(0, c.socket.ws.get_ref().unmarked());
    }

    /// A text frame and the permit of its bytes. `Some` when it ends the socket.
    pub(super) async fn message(
        &mut self,
        c: &mut Conn,
        text: &Bytes,
        permit: Permit,
        at: i64,
    ) -> Option<After> {
        let parsed = RelayMsg::parse(text);
        let received = self.ctx.shared.table.metrics().received(Method::Live);
        c.socket.ws.get_mut().count_read(&received);
        c.s.cost += Cost::message(text.len());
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
                self.event(c, &sub, raw, permit, at).await
            }
            RelayMsg::Eose { sub } => {
                self.eose(c, &sub, at).await;
                None
            }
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
                    answered: c.live.refused || !c.live.waits(),
                };
                if self.refused(c, &answer).await {
                    // One pause for a flood of them; a `CLOSED rate-limited:` still counts.
                    c.live.refused = true;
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
                Some(true) => {
                    self.auth_ok(c, at).await;
                    None
                }
                Some(false) => self.auth_failed(c).await,
                None => None,
            },
        }
    }

    async fn event(
        &mut self,
        c: &mut Conn,
        sub: &str,
        raw: Bytes,
        permit: Permit,
        at: i64,
    ) -> Option<After> {
        // Of a subscription that is closed, or not ours.
        if !c.live.owns(sub) {
            return None;
        }
        if sub == c.live.sub && !c.live.taken {
            self.took(c);
        }
        // The store of the relay can send what comes before the end of the answer.
        let early = c.live.waits_at(self.ctx.shared.clock.now());
        if sub == c.live.sub && !early && !c.live.is_heard && c.live.unanswered > 0 {
            // No `EOSE` in time: the relay answered all the same. Events before that reset nothing: a relay can send its
            // store and drop the socket.
            self.success();
            self.start_live(c, at).await;
        }
        // The receive time is read after the last wait of the frame, its permit and the id of a session that it
        // opens: collect moves W to 1 s before the time of a mark on its channel, so only the checks, with their
        // turn on the verify pool (bounded: `crate::verify`), may lie between this instant and the channel
        // (docs/spec/flow.md#live-first).
        let recv_ms = self.ctx.shared.clock.unix_ms();
        let r = Received {
            relay: self.ctx.relay,
            method: match early {
                true => Method::Req,
                false => Method::Live,
            },
            access: c.s.access,
            raw,
            recv_ms,
            permit,
        };
        let admitted = c.s.admit(r, &self.ctx.shared).await;
        self.ctx.skip(c.s.skip.take()).await;
        if matches!(admitted, Ok(Err(Reject::Skipped { .. }))) {
            c.s.rejects(Reject::SKIPPED);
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
            Err(()) => Some(self.close(c, at, Cause::Violation).await),
        }
    }

    /// A mark of `limit::Limit`: a `Large` one asks for the message pool (`large`); the others are of a message above the
    /// message limit, which `Limit` reads and drops. It holds an event that the record would not keep, so it counts and
    /// ends nothing. One that is no `EVENT` cannot be read, so the socket ends.
    pub(super) async fn dropped(
        &mut self,
        c: &mut Conn,
        mark: Mark,
        at: i64,
        read_at: Duration,
    ) -> Option<After> {
        let (head, bytes) = match mark {
            Mark::Head { head, bytes } => (head, bytes),
            Mark::Tail { bytes } => {
                c.s.cost += Cost::dropped(0, bytes);
                return None;
            }
            Mark::Large { bytes } => return self.large(c, bytes, at).await,
        };
        self.deliver(c, Some(&head), at).await;
        // A message in fragments that passed the limit after it took bytes of the message pool.
        c.pooled.clear();
        c.s.cost += Cost::dropped(1, bytes);
        let Some(sub) = RelayMsg::event_sub(&head) else {
            return Some(self.close(c, at, Cause::MessageLimit).await);
        };
        if c.live.owns(&sub) {
            c.s.received += 1;
            c.s.rejects("too_large");
        }
        if sub == c.live.sub {
            self.answered(c, FirstAnswer::Event, read_at).await;
        }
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

    /// Only an answer of the live subscription that runs: the `EOSE` of one that the renewal closed answers nothing.
    async fn eose(&mut self, c: &mut Conn, sub: &str, at: i64) {
        if sub != c.live.sub || c.live.unanswered == 0 {
            return;
        }
        self.success();
        self.took(c);
        c.live.unanswered -= 1;
        if c.live.is_heard || c.live.unanswered > 0 {
            return self.note_reads(c);
        }
        self.start_live(c, at).await;
    }

    pub(super) async fn start_live(&mut self, c: &mut Conn, at: i64) {
        c.renew_at = Some(self.ctx.shared.clock.now() + RENEW);
        self.starts(c, at).await;
    }

    pub(super) async fn closed(
        &mut self,
        c: &mut Conn,
        sub: &str,
        message: &str,
        params: Option<&str>,
        at: i64,
    ) -> Option<After> {
        // The `CLOSED` of an earlier subscription, the answer to our `CLOSE`, ends nothing.
        if sub != c.live.sub || !c.live.subscribed {
            return None;
        }
        let closed = Closed::parse(message);
        let is_slow = closed == Closed::RateLimited;
        // The socket stays while its one login waits for its answer.
        let auth = closed.wants_login() && self.answer_auth(c, closed).await;
        c.live.unanswered = 0;
        c.live.subscribed = false;
        c.want_live = false;
        // A list of kinds that the relay does not take is no refusal of a read: the next filter goes out.
        let next = !is_slow && !auth && self.list_refused(c);
        let answer = if self.refuses_reader(c, closed) {
            Answer::Read { message, params }
        } else {
            Answer::Closed { message, params }
        };
        let blocked = !next && refused::classify(&answer) == Some(Refusal::ClosedBlocked);
        let ends_socket = blocked || !is_slow && !auth && !next;
        if ends_socket {
            self.settle(c);
        }
        self.ends(c, at, Cause::Closed(closed)).await;
        if auth || next {
            return None;
        }
        if blocked {
            self.refused(c, &answer).await;
        }
        if ends_socket {
            return Some(self.closed_socket(c, closed).await);
        }
        // The subscription goes out again after the pause of the host.
        self.refused(c, &answer).await;
        self.hold_for_pause(c);
        None
    }

    /// A `CLOSED` of the live subscription with `closed` ends the socket at `at`, with no AUTH or after one that the
    /// relay did not accept: a refusal for AUTH and every `CLOSED` but `rate-limited:`. A fixed refusal does not go on the failure ladder
    /// (docs/spec/collect.md#backoff, rule 8): `blocked:` waits for the end of the host pause, one for AUTH for a
    /// probe, or for the clock of the host when only that kept an `AUTH` from going out. One of a filter that the relay
    /// had taken refuses nothing yet (`refused_late`).
    pub(super) async fn closed_socket(&mut self, c: &mut Conn, closed: Closed) -> After {
        let reason = closed.reason();
        self.ctx.note(|s| s.last_error = Some(reason.into()));
        self.close_socket(c).await;
        let login = closed.wants_login();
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

    /// The socket ends by `cause`, and the reading on it at `at`.
    pub(super) async fn close(&mut self, c: &mut Conn, at: i64, cause: Cause) -> After {
        self.settle(c);
        // A relay can end the socket at a message above its limit, and a list of kinds is the longest one it gets.
        if c.live.waits() && matches!(cause, Cause::CloseFrame | Cause::ReadError) {
            self.next_filter(c);
        }
        let reason = match cause {
            Cause::Violation => Some(CheckReason::Invalid),
            cause => cause.reason(),
        };
        if let Some(reason) = reason {
            self.ctx.note(|s| s.last_error = Some(reason.into()));
        }
        self.ends(c, at, cause).await;
        self.close_socket(c).await;
        match cause {
            Cause::Violation => After::Violation,
            _ => After::Failure,
        }
    }

    /// The probe flagged the relay `broad filters refused`: a live subscription there receives nothing, so it would
    /// claim what it does not hear.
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

    /// `stop`: the reading ends at the last instant read, then a short goodbye to the relay. When the handle dropped with no
    /// stop, collect lost its lock or an engine and writes no more, so nothing is reported.
    pub(super) async fn goodbye(&mut self, c: &mut Conn) -> After {
        self.settle(c);
        let at = self.read_until(c);
        let stop = *self.stopped.borrow();
        match stop {
            Some(Stop::Clean) => self.ends(c, at, Cause::End).await,
            Some(Stop::Removed) => self.ends(c, at, Cause::Stop).await,
            None => {}
        }
        let goodbye = async {
            let _ = close_live_sub(c).await;
            let _ = c.socket.ws.close(None).await;
        };
        let _ = tokio::time::timeout(GOODBYE_WAIT, goodbye).await;
        After::Stopped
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
