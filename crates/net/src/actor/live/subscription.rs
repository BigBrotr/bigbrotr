//! The live subscription as collect and the clock want it: `CLOSE` and a new subscription, the restart after a pause of
//! the reads, the renewal, and the `REQ` that waits for the end of a pause of the host.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bigbrotr_core::policy::KindList;
use bigbrotr_core::{Access, Kind};

use super::{
    Actor, Cause, Conn, THRASH_CLOSE, THRASH_PASSES, THRASH_SPAN, close_live_sub, millis, req,
    sub_id,
};
use crate::actor::status::{ReqFilter, Socket as SocketState};
use crate::actor::unix_s;
use crate::dial::Resolve;
use crate::live::{Pass, Stored};
use crate::msg::Filter;

impl<R: Resolve + Send + Sync + 'static> Actor<R> {
    /// The live subscription as collect and the no-thrash hour want it: `CLOSE` when one of them closes it, a new one
    /// when neither does; the restart after a pause of the reads; the renewal.
    pub(super) async fn live_state(&mut self, c: &mut Conn, now: Duration) -> Result<(), ()> {
        let quiet = self.quiet_until.is_some_and(|q| now < q);
        if quiet || self.control.borrow().closed {
            if c.live.subscribed || c.want_live {
                return self.close_live(c).await;
            }
            return Ok(());
        }
        // While the `AUTH` of the socket waits for its `OK`, the refused `REQ` waits with it, and no other goes out in its
        // place (`auth_ok`).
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
        if self.restart_at(c).is_some_and(|r| r <= now) {
            let at = self.ctx.shared.clock.unix_ms();
            self.start_live(c, at).await;
        }
        let renew = c.renew_at.is_some_and(|r| r <= now);
        if renew && !paused && c.live.is_heard {
            c.want_live = true;
        }
        Ok(())
    }

    /// The instant of the 60 s restart: 60 s of reading without a pause after the pause limit ended a session
    /// (docs/spec/collect.md#live, rule 2). `None` while reading is stopped or no restart waits.
    pub(super) fn restart_at(&self, c: &Conn) -> Option<Duration> {
        let waits = c.live.subscribed && !c.live.is_heard && c.live.unanswered == 0;
        if !waits {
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
        if c.live.is_heard {
            self.ctx.shared.table.metrics().live_pause_ends.inc();
            // The restart begins the next reading; a renewal has none to end.
            c.want_live = false;
            c.live.unanswered = 0;
            c.renew_at = None;
            self.ends(c, pass.first_ms, Cause::PauseLimit).await;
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

    /// Notes `Status::live_since_ms`, after a change of the reading or of the answer to its `REQ`.
    pub(super) fn note_reads(&self, c: &Conn) {
        let answered = c.live.is_heard && c.live.unanswered == 0;
        // With `since` the relay sends no event of an older date, also once a probe cleared the mark of `limit:0`.
        let every_date = c.live.filter.since.is_none();
        let anyone = c.access == Access::Anon;
        let reads = answered && every_date && anyone;
        let now_ms = self.ctx.shared.clock.unix_ms();
        self.ctx.note(|s| {
            s.live_since_ms = reads.then(|| s.live_since_ms.unwrap_or(now_ms));
        });
    }

    /// The new `REQ` of the renewal goes out: the reading ends at the last instant read, and `CLOSE` goes out. The
    /// moment without a subscription is read as any gap of live. `Err` when the `CLOSE` fails.
    async fn renewal(&mut self, c: &mut Conn) -> Result<(), ()> {
        c.renew_at = None;
        let at = self.read_until(c);
        self.ends(c, at, Cause::Renewal).await;
        close_live_sub(c).await
    }

    /// `CLOSE` for the live subscription: its reading ends at the last instant read; the socket stays.
    pub(super) async fn close_live(&mut self, c: &mut Conn) -> Result<(), ()> {
        c.want_live = false;
        let at = self.read_until(c);
        self.ends(c, at, Cause::LiveClosed).await;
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

    /// The live `REQ`, unless it is asked already. None while the relay is flagged `broad filters refused`: the read loop
    /// then ends the socket.
    pub(super) fn subscribe(&self, c: &mut Conn) {
        c.want_live |= self.ctx.no_live.borrow().is_none() && !c.live.subscribed;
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
        self.ctx.note(|s| s.live_filter = Some(asks));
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
    /// next filter goes out on the same socket. Whether it does.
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

    fn kinds(&self, listed: Option<&KindList>) -> Option<Arc<[Kind]>> {
        listed.map_or_else(
            || self.ctx.kinds.asked(),
            |list| Some(Arc::clone(list.kinds())),
        )
    }

    /// The live `REQ` that is wanted goes out, or waits for the end of the pause of the host. `Err` when the send fails.
    pub(super) async fn ask(&mut self, c: &mut Conn) -> Result<(), ()> {
        c.want_live = false;
        let Ok(slot) = self.ctx.shared.table.live_request(&self.ctx.url) else {
            self.hold_for_pause(c);
            return Ok(());
        };
        // Only the renewal asks while a reading runs.
        if c.live.is_heard {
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
            let sub = sub_id(c.live.subs);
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
        c.live.subscribed = true;
        Ok(())
    }

    /// The pause of the host holds the live `REQ`: it goes out at its end (`resubscribe_at`), and until then the
    /// socket state is `refused`.
    pub(super) fn hold_for_pause(&mut self, c: &mut Conn) {
        let left = self.ctx.pause_left();
        c.resubscribe_at = Some(self.ctx.shared.clock.now() + left);
        let next_ms = self.ctx.shared.clock.unix_ms().saturating_add(millis(left));
        self.socket(SocketState::Refused, Some(next_ms));
    }
}
