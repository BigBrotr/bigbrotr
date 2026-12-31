//! The live subscription as collect and the clock want it (docs/spec/collect.md#live): `CLOSE` and a new
//! subscription, the 60 s restart after a pause, the 24 h renewal, the recovery `REQ`, and the requests that wait for
//! their slot or for the end of a pause of the host.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bigbrotr_core::policy::KindList;
use bigbrotr_core::refusal::Pause;
use bigbrotr_core::session::Status;
use bigbrotr_core::{Access, Kind, Method, Window};

use super::{
    Actor, Cause, Conn, GAP, LIVE, RECOVERY_AHEAD_S, RECOVERY_MARGIN_S, RENEW, THRASH_CLOSE,
    THRASH_PASSES, THRASH_SPAN, close_live_sub, millis, req, req_close, sub_id, unwant_live,
};
use crate::actor::status::{ReqFilter, Socket as SocketState};
use crate::actor::{Running, unix_s};
use crate::addr::RequestSlot;
use crate::dial::Resolve;
use crate::live::{Pass, Stored};
use crate::msg::Filter;
use crate::walk::PAGE_START;

impl<R: Resolve + Send + Sync + 'static> Actor<R> {
    /// The live subscription as collect and the no-thrash hour want it: `CLOSE` when one of them closes it, a new
    /// subscription when neither does; the 60 s restart after a pause; the 24 h renewal. Every `REQ` waits for its
    /// slot (`asked`); a pause of the host holds them all until `resubscribe_at` (`wait_pause`).
    pub(super) async fn live_state(&mut self, c: &mut Conn, now: Duration) -> Result<(), ()> {
        let quiet = self.quiet_until.is_some_and(|q| now < q);
        if quiet || self.control.borrow().closed {
            if c.live.subscribed || c.want_live || c.want_gap {
                return self.close_live(c).await;
            }
            return Ok(());
        }
        // The pause of the host that `wait_pause` met: no request is wanted before its end. The restart opens its
        // session in it; its recovery waits. While the `AUTH` of the socket waits for its `OK`, a refused request
        // waits with it, and no other goes out in its place (`auth_ok`).
        let paused = c.resubscribe_at.is_some_and(|r| r > now);
        if !paused && c.auth_wait.is_none() {
            let resumed = c.resubscribe_at.take().is_some();
            if resumed {
                self.socket(SocketState::Connected, None);
            }
            if resumed || (!c.live.subscribed && !c.want_live) {
                self.subscribe(c);
            }
        }
        if c.live.unproven && self.ctx.answers() {
            c.live.unproven = false;
            // A brake of ours that stops the socket leaves the start to the 60 s restart.
            if c.pauses.stopped_ms().is_none() {
                self.restart(c).await;
            }
        }
        if self.restart_at(c).is_some_and(|r| r <= now) {
            self.restart(c).await;
        }
        let renew = c.renew_at.is_some_and(|r| r <= now);
        if renew && !paused && c.live.session.is_some() {
            // The session reads on until the new `REQ` has its slot (`renewal`).
            c.want_live = true;
        }
        Ok(())
    }

    /// The instant of the 60 s restart: 60 s of reading without a pause after the pause limit ended a session
    /// (docs/spec/collect.md#live, rule 2). `None` while reading is stopped or no restart waits.
    pub(super) fn restart_at(&self, c: &Conn) -> Option<Duration> {
        let waits = c.live.next.is_some() && c.live.session.is_none() && c.live.unanswered == 0;
        if !waits || c.live.unproven {
            return None;
        }
        c.pauses.may_start()
    }

    /// The pause limit passed at `now`: the live session ends `interrupted` at `pass.first_ms`, the instant reading
    /// first stopped in the window, and the next waits for the 60 s restart. The no-thrash rule counts the pass only
    /// when the token bucket held some of its unread time, whether it ended a session or came in the wait of the
    /// restart: a relay above the bucket never reads 60 s without a pause, so it ends one session only. A wait on this
    /// side alone (a permit, the message pool, the cold quota, the channel) is no fault of the relay: it ends the
    /// session and counts nothing. The third count within the hour closes the subscription for the no-thrash hour
    /// (docs/spec/collect.md#live, rules 1 to 3).
    pub(super) async fn pause_passed(&mut self, c: &mut Conn, now: Duration, pass: Pass) {
        if !c.live.subscribed {
            return;
        }
        if let Some(live) = c.live.session.take() {
            self.ctx.shared.table.metrics().live_pause_ends.inc();
            // A renewal that waits for its slot has no session to end: the restart opens the next one.
            unwant_live(c);
            let at = pass.first_ms.max(live.started_ms);
            self.stage_next_live(c, at).await;
            // The subscription was answered: only the 60 s restart starts the next session, also on a relay that
            // never sends `EOSE` (no first event after 30 s starts one).
            c.live.unanswered = 0;
            c.renew_at = None;
            self.end_live(c, Some(live), Status::Interrupted, at, Cause::PauseLimit)
                .await;
        }
        if !pass.bucket {
            return;
        }
        while self
            .passes
            .front()
            .is_some_and(|&t| now.saturating_sub(t) >= THRASH_SPAN)
        {
            self.passes.pop_front();
        }
        self.passes.push_back(now);
        if self.passes.len() >= THRASH_PASSES {
            self.quiet_until = Some(now + THRASH_CLOSE);
        }
    }

    /// The 60 s restart, or the end of the wait for a relay that is not known to answer: the next live session opens now on
    /// the same subscription, and the recovery asks the gap.
    pub(super) async fn restart(&mut self, c: &mut Conn) {
        if c.live.next.is_none() {
            return;
        }
        let at = self.ctx.shared.clock.unix_ms();
        self.open_live(c, "resume", at).await;
        c.renew_at = Some(self.ctx.shared.clock.now() + RENEW);
        c.want_gap = self.gap_from_ms.is_some();
    }

    /// The live session after the one that ends at `at` takes its id now, and waits in `next` for the restart or
    /// for the answer of its subscription.
    pub(super) async fn stage_next_live(&mut self, c: &mut Conn, at: i64) {
        let id = self.ctx.shared.ids.next().await;
        let next = self
            .ctx
            .running(id, c.access, Method::Live, c.live.filter.clone(), at);
        c.live.next = Some(next);
    }

    /// The live session that waits in `next`, if any, ends by `cause` before its start. It gets a row that covers nothing
    /// when a message counts in it, as copies carry its id, and when it waited for a relay that is not known to answer, as
    /// no other row says the start of its gap.
    pub(super) async fn end_waiting(
        &mut self,
        c: &mut Conn,
        status: Status,
        at: i64,
        cause: Cause,
    ) {
        let counts = c.live.next.as_ref().map(|next| next.cost.bytes > 0);
        if counts.is_some_and(|counts| counts || c.live.unproven) {
            self.end_live(c, None, status, at, cause).await;
        }
        c.live.next = None;
    }

    /// The live session starts at `at` by `how`; its open row goes to collect through `emit`. On a relay that is not known
    /// to answer it waits in `next`, and its gap is open from `at` on: no session reads that time
    /// (docs/spec/collect.md#live-proof).
    pub(super) async fn open_live(&mut self, c: &mut Conn, how: &'static str, at: i64) {
        if !self.ctx.answers() {
            c.live.unproven = true;
            self.gap_from_ms = self.gap_from_ms.or(Some(at));
            if c.live.next.is_none() {
                self.stage_next_live(c, at).await;
            }
            return;
        }
        let mut live = self.next_live(c, at).await;
        live.start = Some(how);
        c.live.session = Some(self.announce(c, live).await);
        self.note_reads(c);
    }

    /// Notes `Status::live_since_ms`, after a change of the live session, of the answer to its `REQ` or of the gap.
    pub(super) fn note_reads(&self, c: &Conn) {
        let answered = c.live.session.is_some() && c.live.unanswered == 0;
        // With `since` the relay sends no event of an older date, also once a probe cleared the mark of `limit:0`.
        let every_date = c.live.filter.since.is_none();
        // What comes behind a login is no read for the hourly NIP-77 revisits, which answer no challenge.
        let anyone = c.access == Access::Anon;
        let reads = answered && every_date && anyone && self.gap_from_ms.is_none();
        let now_ms = self.ctx.shared.clock.unix_ms();
        self.ctx.note(|s| {
            s.live_since_ms = reads.then(|| s.live_since_ms.unwrap_or(now_ms));
        });
    }

    /// The live session of a row that opens at `at`: the one that waits in `next`, with the counts of the copies that
    /// carry its id, else a new one; and the messages that waited for it (`held`).
    pub(super) async fn next_live(&mut self, c: &mut Conn, at: i64) -> Running {
        let filter = c.live.filter.clone();
        let mut live = match c.live.next.take() {
            Some(next) => Running {
                filter,
                started_ms: at,
                ..next
            },
            None => {
                let id = self.ctx.shared.ids.next().await;
                self.ctx.running(id, c.access, Method::Live, filter, at)
            }
        };
        live.listed = c.live.listed.clone();
        live.cost += std::mem::take(&mut self.held);
        live
    }

    /// The 24 h renewal, now that its `REQ` has a slot: the live session ends `ok` at the last instant read, and
    /// `CLOSE`; the new `REQ` and a recovery of the switch follow it. `Err` when the `CLOSE` fails.
    pub(super) async fn renewal(&mut self, c: &mut Conn) -> Result<(), ()> {
        let at = self.read_until(c);
        let live = c.live.session.take();
        self.stage_next_live(c, at).await;
        c.renew_at = None;
        self.end_live(c, live, Status::Ok, at, Cause::Stop).await;
        close_live_sub(c).await?;
        c.want_gap = self.gap_from_ms.is_some();
        Ok(())
    }

    /// `CLOSE` for the live subscription: its session ends `interrupted` at the last instant read; the socket stays.
    /// A live or recovery `REQ` that waits for its slot is dropped with the slot, so no `REQ` goes out after the
    /// `CLOSE`; the subscription that opens again asks the gap.
    pub(super) async fn close_live(&mut self, c: &mut Conn) -> Result<(), ()> {
        c.want_live = false;
        c.want_gap = false;
        c.slot = None;
        let at = self.read_until(c);
        if let Some(early) = c.live.early.take() {
            self.end(c, early, Status::Interrupted, at).await;
        }
        let live = c.live.session.take();
        if live.is_some() {
            self.end_live(c, live, Status::Interrupted, at, Cause::LiveClosed)
                .await;
        }
        self.end_waiting(c, Status::Interrupted, at, Cause::LiveClosed)
            .await;
        c.live.unanswered = 0;
        c.renew_at = None;
        if !std::mem::take(&mut c.live.subscribed) {
            return Ok(());
        }
        close_live_sub(c).await
    }

    /// The last instant at which the socket was read: now, or the start of the stop that runs.
    pub(super) fn read_until(&self, c: &Conn) -> i64 {
        c.pauses
            .stopped_ms()
            .unwrap_or_else(|| self.ctx.shared.clock.unix_ms())
    }

    pub(super) fn count_pause(&self, span: Duration) {
        self.ctx
            .shared
            .table
            .metrics()
            .read_pause_seconds
            .inc_by(span.as_secs_f64());
        self.ctx
            .note(|s| s.read_pause = s.read_pause.saturating_add(span));
    }

    /// The live `REQ`, unless the live subscription is asked already, and the recovery `REQ` of a gap not yet asked
    /// (docs/spec/collect.md#live): both wait for their slot (`asked`). None while the relay is flagged `broad
    /// filters refused`: the read loop then ends the socket.
    pub(super) fn subscribe(&self, c: &mut Conn) {
        if self.ctx.no_live.borrow().is_some() {
            return;
        }
        c.want_live |= !c.live.subscribed;
        c.want_gap = self.gap_from_ms.is_some();
    }

    /// The filter of the next live `REQ`, with its list of kinds as it is now (docs/spec/collect.md#live-filter): the
    /// last one that the relay took, else the next one to try; the known kinds again after a probe and once the key
    /// can sign again.
    fn filter(&mut self) -> (ReqFilter, Option<KindList>) {
        let Some(lists) = self.ctx.shared.live_lists.as_ref() else {
            let asks = match self.ctx.kinds.asked() {
                Some(_) => ReqFilter::Kept,
                None => ReqFilter::All,
            };
            return (asks, None);
        };
        // The relay can take now what it refused while the clock kept the `AUTH` from going out.
        let signs_again = self.unsigned && self.ctx.own.may_sign();
        if self.ctx.probed.swap(false, Ordering::Relaxed) || signs_again {
            self.unsigned = false;
            self.step = ReqFilter::Known;
        }
        let lists = Arc::clone(&lists.borrow());
        let list = match self.step {
            ReqFilter::Known => Some(lists.known.clone()),
            ReqFilter::Public => Some(lists.public.clone()),
            ReqFilter::Kept | ReqFilter::All => None,
        };
        (self.step, list)
    }

    /// The relay took the filter of the last live `REQ`: an `EOSE` or an event of it came.
    pub(super) fn took(&mut self, c: &mut Conn) {
        let asks = c.live.asks;
        c.live.taken = true;
        self.taken = Some(asks);
        let list = c.live.listed.clone();
        self.ctx
            .note(|s| (s.live_filter, s.live_list) = (Some(asks), list));
    }

    /// The relay did not take the filter of the last live `REQ`: the next one has the next filter. Whether there is
    /// one. After the last one the relay refuses every live `REQ`, whatever kinds it asks: the next connection starts
    /// at the known kinds again.
    pub(super) fn next_filter(&mut self, c: &Conn) -> bool {
        self.step = match c.live.asks {
            ReqFilter::Known => ReqFilter::Public,
            ReqFilter::Public => ReqFilter::All,
            ReqFilter::Kept | ReqFilter::All => ReqFilter::Known,
        };
        c.live.listed.is_some()
    }

    /// The relay ended the live `REQ`, or left it with no answer. When it lists kinds and the relay did not take it, the
    /// next filter goes out on the same socket, with a recovery from the time of that `REQ`: no event between the two
    /// is lost. Whether it does.
    pub(super) fn list_refused(&mut self, c: &mut Conn) -> bool {
        if c.live.taken || !self.next_filter(c) {
            return false;
        }
        tracing::debug!(
            relay_id = self.ctx.relay.0,
            filter = c.live.asks.as_str(),
            next = self.step.as_str(),
            "live filter refused"
        );
        // The answer to the next filter says how the relay is (`Report::Answered`), not this one.
        c.live.awaits = false;
        self.gap_from_ms = self.gap_from_ms.or(Some(c.live.asked_ms));
        self.subscribe(c);
        true
    }

    /// The relay answered the live `REQ`, which lists kinds, with nothing in time (`list_over`): `CLOSE`, and the next
    /// filter. `Err` when the `CLOSE` fails.
    pub(super) async fn list_unanswered(&mut self, c: &mut Conn) -> Result<(), ()> {
        c.live.unanswered = 0;
        c.live.subscribed = false;
        close_live_sub(c).await?;
        self.list_refused(c);
        Ok(())
    }

    /// The kinds of the live subscription, which its recovery asks too.
    fn kinds(&self, listed: Option<&KindList>) -> Option<Arc<[Kind]>> {
        listed.map_or_else(
            || self.ctx.kinds.asked(),
            |list| Some(Arc::clone(list.kinds())),
        )
    }

    /// The slot of the next waiting request came, and the request goes out; or the pause of the host runs, and the
    /// waiting requests go out after it (docs/spec/collect.md#backoff, rules 2 and 3). `Err` when the send fails.
    pub(super) async fn asked(
        &mut self,
        c: &mut Conn,
        slot: Result<RequestSlot, Pause>,
    ) -> Result<(), ()> {
        let Ok(slot) = slot else {
            self.wait_pause(c);
            return Ok(());
        };
        // The flag came while the slot waited: the read loop ends the socket at its next turn.
        if self.ctx.no_live.borrow().is_some() {
            return Ok(());
        }
        if std::mem::take(&mut c.want_live) {
            // Only the 24 h renewal asks a live `REQ` while a live session runs.
            if c.live.session.is_some() {
                self.renewal(c).await?;
            }
            // A relay that ignores `limit:0` would answer with its page again.
            let ignored = self.ctx.limit_zero_ignored.load(Ordering::Relaxed);
            let (asks, listed) = self.filter();
            let filter = Filter {
                kinds: self.kinds(listed.as_ref()),
                since: ignored.then(|| unix_s(self.ctx.shared.clock.unix_ms())),
                until: None,
                limit: Some(0),
            };
            // After a `CLOSE` of the actor, an id of its own.
            if std::mem::take(&mut c.live.closed) {
                let sub = sub_id(LIVE, c.live.subs);
                c.live.subs = c.live.subs.saturating_add(1);
                c.live.old_sub = Some(std::mem::replace(&mut c.live.sub, sub));
            }
            // A new request, which waits for its answer.
            let sub = c.live.sub.clone();
            req(&self.ctx, c, slot, &sub, filter.clone()).await?;
            c.live.unanswered = 1;
            c.live.asked_at = self.ctx.shared.clock.now();
            c.live.asked_ms = self.ctx.shared.clock.unix_ms();
            c.live.unread = Duration::ZERO;
            c.live.stored = Stored::default();
            c.live.awaits = self.ctx.shared.evidence;
            c.live.filter = filter;
            c.live.asks = asks;
            c.live.listed = listed;
            c.live.taken = false;
            c.live.noticed = None;
            c.live.refused = false;
            self.live_sub += 1;
            c.live.subscribed = true;
            return Ok(());
        }
        if !std::mem::take(&mut c.want_gap) {
            return Ok(());
        }
        let Some(from_ms) = self.gap_from_ms else {
            return Ok(());
        };
        let now_ms = self.ctx.shared.clock.unix_ms();
        let asked = unix_s(now_ms);
        // At most the first page of a walk: the answer comes on the socket of live, and history asks the window again.
        let page = self.ctx.page.load(Ordering::Relaxed).min(PAGE_START);
        let page = self.ctx.at_most(page);
        let filter = Filter {
            kinds: self.kinds(c.live.listed.as_ref()),
            since: Some(unix_s(from_ms).saturating_sub(RECOVERY_MARGIN_S)),
            until: Some(asked.saturating_add(RECOVERY_AHEAD_S)),
            limit: u32::try_from(page).ok(),
        };
        if let Some(old) = c.gap.take() {
            self.end(c, old, Status::Interrupted, now_ms).await;
            let old_sub = std::mem::take(&mut c.gap_sub);
            req_close(c, &old_sub).await?;
        }
        c.gap_sub = sub_id(GAP, c.gap_reqs);
        c.gap_reqs = c.gap_reqs.saturating_add(1);
        let sub = c.gap_sub.clone();
        req(&self.ctx, c, slot, &sub, filter.clone()).await?;
        c.gap_refused = false;
        // The live `REQ` goes out first (`want_live` above), so a subscription with no answer yet is older than this
        // request. One that the pause limit ended has its answer: its 60 s restart reads from its own start only.
        c.gap_unread = c.live.session.is_none().then_some(now_ms);
        c.gap_waits = (c.live.subscribed && c.live.session.is_none() && c.live.unanswered > 0)
            .then_some(self.live_sub);
        // History asks the gap again up to the request alone: a relay answers newest first, so what is dated ahead
        // comes before any cut.
        let to = asked.saturating_add(1);
        let window = Window {
            t_from: to,
            t_to: to,
        };
        let mut gap = self.open(c, Method::Req, filter, now_ms).await;
        gap.window = window;
        c.gap = Some(gap);
        Ok(())
    }

    /// The pause of the host keeps the waiting requests from going out: they are asked again at its end. A renewal waits
    /// with them: its session reads on.
    pub(super) fn wait_pause(&mut self, c: &mut Conn) {
        c.want_gap = false;
        c.want_live = false;
        self.hold_for_pause(c);
    }

    /// The pause of the host holds the live requests: they go out at its end (`resubscribe_at`), and until then the
    /// socket state is `refused`.
    pub(super) fn hold_for_pause(&mut self, c: &mut Conn) {
        let left = self.ctx.pause_left();
        c.resubscribe_at = Some(self.ctx.shared.clock.now() + left);
        let next_ms = self.ctx.shared.clock.unix_ms().saturating_add(millis(left));
        self.socket(SocketState::Refused, Some(next_ms));
    }
}
