//! The class probe on the history socket (docs/spec/collect.md#class): steps 1 to 4, each one request under the host
//! ceiling, then `crate::probe::classify`. A `CLOSED` of step 1 or 3 that no wait changes asks the step again with the
//! next filter, and with `Shared::auth` once more after an `AUTH`. Like every history request, each step goes out only
//! with the permit for the worst case of its answer (docs/spec/flow.md#permits, item 3). A refusal of any step goes the
//! refusal path of every request (`Ctx::refused`: the host pause, `Report::Refused`) and ends the probe with no result,
//! so a refusal is never read as a class; so does anything that keeps a step from going out or from being read: a pause
//! of the host, no history credit, a dial that fails, `stop`. A step that went out and got silence, a closed socket, a
//! message above the limit or a wrong answer did not pass; so did a step whose send failed, which did not go out. The
//! result gives each step that went out, with its answer and its time. The answers are a measurement: no copy goes to
//! collect and no session row is written.

use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use bigbrotr_core::permit::Permit;
use bigbrotr_core::refusal::Closed;
use bigbrotr_core::session::Status;
use bigbrotr_core::verify::{Admitted, Reject};
use bigbrotr_core::{Access, EventId, Kind, KindPolicy, Level, Method, SessionId, Window};
use tokio::sync::oneshot;

use super::sync::{Piece, Reconciled};
use super::{Answer, Authenticated, History};
use crate::actor::live::EOSE_WAIT;
use crate::actor::status::{NoLive, ReqFilter};
use crate::actor::{Running, created_at, unix_s};
use crate::dial::Resolve;
use crate::live::Stored;
use crate::msg::{ClientMsg, Filter};
use crate::neg::Local;
use crate::probe::{self, Answers, End, Form, Probed, Reconciliation, Step};
use crate::walk::{EVENT_BYTES_START, Fate};

/// Step 2 reconciles the last hour, and step 3 asks below `now` − 1 h.
const HOUR: u64 = 3_600;

/// The levels of step 4: no kind at `skip`, so admission verifies each copy in full, also one of a kind that this
/// installation skips (a policy change since the id was stored). A served id needs a body that passes the full
/// verification (docs/spec/collect.md#spot-checks); nothing of the step is kept.
static EVERY_KIND: LazyLock<Arc<KindPolicy>> =
    LazyLock::new(|| Arc::new(KindPolicy::all(Level::Full)));

/// The probe measured nothing: it gives no result.
struct NoResult;

fn form(tries: &[ReqFilter], access: Access) -> Form {
    Form {
        filter: tries.first().copied().unwrap_or(ReqFilter::All),
        access,
    }
}

/// `tries` goes on to the filter after the first one. `false`: there is none, and it stays.
fn next(tries: &mut &'static [ReqFilter]) -> bool {
    match *tries {
        [_, rest @ ..] if !rest.is_empty() => {
            *tries = rest;
            true
        }
        _ => false,
    }
}

impl<R: Resolve + Send + Sync + 'static> History<R> {
    /// Steps 1 to 5. With a result, the actor takes its frame limit and its flags before it answers, and forgets where the
    /// relay cuts its answers, so the next walk asks for more again; without one, `reply` drops and the actor keeps what it
    /// had. The live part comes back when a step 1 passed: the relay refuses it no more.
    pub(super) async fn probe(&mut self, ids: &[EventId], reply: oneshot::Sender<Probed>) {
        let Ok((steps, stored)) = self.steps(ids).await else {
            return;
        };
        if let Some(stored) = stored {
            self.ctx.limit_zero_ignored.store(stored, Ordering::Relaxed);
        }
        self.ctx.probed.store(true, Ordering::Relaxed);
        let mut probe = probe::classify(&Answers::of(&steps));
        let live = steps.iter().rfind(|s| matches!(s, Step::Live { .. }));
        let passed = matches!(live, Some(Step::Live { end: End::Eose, .. }));
        // A step 1 with no answer takes nothing back (docs/spec/collect.md#no-live).
        let refused = *self.ctx.no_live.borrow();
        let refused = refused.filter(|why| !passed && *why != NoLive::BroadFiltersRefused);
        probe.auth_required |= refused == Some(NoLive::AuthRequired);
        self.frame_limit = usize::try_from(probe.frame_limit).unwrap_or(usize::MAX);
        self.ctx.history.set(probe.filter);
        let broad = probe.broad_filters_refused;
        let probed = Probed { probe, steps };
        self.ctx.note(|s| {
            // One that could not tell leaves what is known: only a refusal is over, as live asks again.
            let known = s.broad_filters_refused.filter(|refused| !refused);
            s.broad_filters_refused = probed.broad_filters().or(known);
            s.auth_required = Some(probed.probe.auth_required);
            s.page = None;
        });
        self.largest = 0;
        for course in self.courses.iter_mut().flatten() {
            course.probed();
        }
        // It wakes the live part, which can wait for what the probe found.
        self.ctx
            .refuses(refused.or(broad.then_some(NoLive::BroadFiltersRefused)));
        let _ = reply.send(probed);
    }

    /// Each step that went out, in order, and whether the relay answered step 1 with a page of its store (`Stored`),
    /// when its answer tells. Step 4 goes out only after an empty step 3 and with an id to ask.
    async fn steps(&mut self, ids: &[EventId]) -> Result<(Vec<Step>, Option<bool>), NoResult> {
        let now = unix_s(self.ctx.shared.clock.unix_ms());
        let mut steps = Vec::with_capacity(4);
        let mut tries = self.ctx.history.tries();
        let stored = self.live(&mut tries, Access::Anon, &mut steps).await?;
        if let Some(stored) = self.behind_auth(now, &mut steps).await? {
            return Ok((steps, stored));
        }

        if let Some(step) = self.nip77(now, tries).await? {
            steps.push(step);
        }

        if !self
            .history(&mut tries, Access::Anon, now, &mut steps)
            .await?
        {
            return Ok((steps, stored));
        }
        if self.behind_auth(now, &mut steps).await?.is_some() {
            return Ok((steps, stored));
        }

        let ids = &ids[..ids.len().min(self.ctx.ids_per_request())];
        if Answers::of(&steps).history != probe::History::Empty(None) || ids.is_empty() {
            return Ok((steps, stored));
        }
        let mut served = 0u32;
        let answer = self
            .step(
                |sub| ClientMsg::ReqIds {
                    sub,
                    ids: ids.to_vec(),
                },
                ids.len(),
                true,
                None,
                |copy| {
                    if copy.is_ok_and(|copy| ids.contains(&copy.event().id)) {
                        served = served.saturating_add(1);
                    }
                },
            )
            .await?;
        if let Some((end, ms)) = answer {
            steps.push(Step::Ids {
                asked: u32::try_from(ids.len()).unwrap_or(u32::MAX),
                end,
                served,
                ms,
            });
        }
        Ok((steps, stored))
    }

    /// Steps 1 and 3 once more after the `AUTH` of the socket, when the relay refused the last step for it. Steps 2 and
    /// 4 are for the anonymous reader: a NIP-77 session answers no challenge (docs/spec/collect.md#auth). As `live`;
    /// `None`: the last step was not refused so, or the relay does not take the key.
    async fn behind_auth(
        &mut self,
        now: u64,
        steps: &mut Vec<Step>,
    ) -> Result<Option<Option<bool>>, NoResult> {
        let end = match steps.last() {
            Some(Step::Live { end, .. } | Step::History { end, .. }) => *end,
            _ => return Ok(None),
        };
        if !matches!(end, End::Closed { access: true, .. }) {
            return Ok(None);
        }
        let mut stored = None;
        match self.authenticate().await {
            Authenticated::Yes => {
                let mut tries = self.ctx.history.tries();
                stored = Some(self.live(&mut tries, Access::Auth, steps).await?);
                // A new socket reads anonymously, so step 3 goes out on this one or not at all.
                if self.socket.is_some() {
                    self.history(&mut tries, Access::Auth, now, steps).await?;
                }
            }
            // What the relay lets the key read is not known.
            Authenticated::Unsigned | Authenticated::Unread => return Err(NoResult),
            Authenticated::No => {}
        }
        // After `OK false` the socket reads as before: the steps that are left go out on it, with no second connection.
        if self.nip42.may_be_in() {
            self.leave_auth().await;
        }
        Ok(stored)
    }

    /// Step 1 by the first filter of `tries` that the relay does not refuse for good; `tries` starts there after it,
    /// and at the last one when the relay refuses each. Whether the relay answered with a page of its store, when its
    /// answer tells.
    async fn live(
        &mut self,
        tries: &mut &'static [ReqFilter],
        access: Access,
        steps: &mut Vec<Step>,
    ) -> Result<Option<bool>, NoResult> {
        loop {
            let filter = Filter {
                kinds: self.kinds(tries),
                limit: Some(0),
                ..Filter::default()
            };
            let mut stored = Stored::default();
            let clock = self.ctx.shared.clock.clone();
            let live = self
                .step(
                    |sub| ClientMsg::Req { sub, filter },
                    0,
                    false,
                    Some(EOSE_WAIT),
                    |copy| stored.event(created_at(copy), unix_s(clock.unix_ms())),
                )
                .await?;
            // Fewer old events than a page tell only when the relay said `EOSE` or had its 30 s.
            let whole = live.is_some_and(|(end, ms)| {
                end == End::Eose || Duration::from_millis(ms) >= EOSE_WAIT
            });
            if let Some((end, ms)) = live {
                let asks = form(tries, access);
                steps.push(Step::Live { asks, end, ms });
                if end.is_fixed() && next(tries) {
                    continue;
                }
            }
            return Ok((stored.is_page() || whole).then_some(stored.is_page()));
        }
    }

    /// Step 3, as `live`. `false`: it did not go out.
    async fn history(
        &mut self,
        tries: &mut &'static [ReqFilter],
        access: Access,
        now: u64,
        steps: &mut Vec<Step>,
    ) -> Result<bool, NoResult> {
        loop {
            let Some(step) = self
                .older(self.kinds(tries), form(tries, access), now)
                .await?
            else {
                return Ok(false);
            };
            steps.push(step);
            let refused = matches!(step, Step::History { end, .. } if end.is_fixed());
            if !refused || !next(tries) {
                return Ok(true);
            }
        }
    }

    /// The kinds of the first filter of `tries`. With no kinds the policy has no say: the relay answers for its store.
    fn kinds(&self, tries: &[ReqFilter]) -> Option<Arc<[Kind]>> {
        match tries.first() {
            None | Some(ReqFilter::All) => None,
            Some(&filter) => self.ctx.history.of(filter).kinds(),
        }
    }

    /// Step 3 with `kinds`. `None`: it did not go out.
    async fn older(
        &mut self,
        kinds: Option<Arc<[Kind]>>,
        asks: Form,
        now: u64,
    ) -> Result<Option<Step>, NoResult> {
        let until = now.saturating_sub(HOUR);
        let filter = Filter {
            kinds,
            since: None,
            until: Some(until),
            limit: Some(1),
        };
        let (mut events, mut below, mut above, mut first) = (0u32, 0u32, 0u32, None);
        let history = self
            .step(
                |sub| ClientMsg::Req { sub, filter },
                1,
                false,
                None,
                |copy| {
                    events = events.saturating_add(1);
                    // An event of a kind at `skip` is an answer of the relay as any other: its `created_at` shows
                    // whether the relay keeps history and obeys `until`, whatever this installation keeps.
                    let Some(at) = created_at(copy) else {
                        return;
                    };
                    first.get_or_insert(at);
                    if at <= until {
                        below = below.saturating_add(1);
                    } else {
                        above = above.saturating_add(1);
                    }
                },
            )
            .await?;
        Ok(history.map(|(end, ms)| Step::History {
            asks,
            end,
            events,
            below,
            above,
            created_at: first,
            ms,
        }))
    }

    /// One `REQ` step on a new subscription, read to its end; `seen` gets each `EVENT` of it: the copy that passed
    /// admission, or why none did. The step reserves the worst case of `events` events before it goes out and holds it
    /// to its end (docs/spec/flow.md#permits, item 3). Its subscription is closed after it when the relay left it open.
    /// `spot`: a spot check, whose copies of every kind pass the full verification (`EVERY_KIND`). `within`:
    /// `Running::within`. `None`: the request did not go out, as its send failed.
    async fn step(
        &mut self,
        msg: impl FnOnce(String) -> ClientMsg,
        events: usize,
        spot: bool,
        within: Option<Duration>,
        mut seen: impl FnMut(Result<&Admitted, Reject>),
    ) -> Result<Option<(End, u64)>, NoResult> {
        self.may_go()?;
        // At credit 0, also one that comes while the step waits for room, the permit does not come.
        let permit = self
            .reserve(events.saturating_mul(EVENT_BYTES_START))
            .await
            .map_err(|_| NoResult)?;
        let mut reserve = Some(permit);
        // The wait for room can outlast a pause, or `stop`.
        self.ready(&mut reserve).await?;
        let mut sub = self.sub();
        let mut s = self.measure(Method::Req);
        s.within = within;
        if spot {
            s.policy = Arc::clone(&EVERY_KIND);
        }
        let answer = self
            .ask(msg, &mut sub, &mut s, &mut reserve, |copy| {
                seen(copy);
                // Nothing goes to collect, and nothing is counted as out of the filter.
                Fate::Seen
            })
            .await;
        let ms = self.took(&s);
        drop(reserve);
        // After `stop` the socket closes with no `CLOSE`.
        if self.stopping() {
            return Err(NoResult);
        }
        self.unsubscribe(&sub).await;
        let end = match answer {
            // At credit 0 an answer past the reservation is not read (`Budget`), and a step with no reservation whose
            // slot came at credit 0 does not go out (`NoPermit`): no history credit keeps the step from going out or
            // from being read, as a refusal or a pause does.
            Answer::Refused { .. } | Answer::Paused | Answer::Budget | Answer::NoPermit => {
                return Err(NoResult);
            }
            // A pause that began while the step waited: another socket of the host was refused, so this answer, or
            // its silence, is no measurement of the relay (as `Status::Refused` of step 2).
            _ if self.paused() => return Err(NoResult),
            Answer::Unsent => return Ok(None),
            Answer::Eose => End::Eose,
            Answer::Closed(text) => {
                let closed = Closed::parse(&text);
                End::Closed {
                    access: closed.status() == Status::RefusedAuth,
                    blocked: closed == Closed::Blocked,
                }
            }
            Answer::Lost => End::Lost,
            Answer::Violation => End::Violation,
        };
        Ok(ms.map(|ms| (end, ms)))
    }

    /// Step 2: the reconciliation of the last hour against an empty local set, by the first filter of `tries`. `None`
    /// when the `NEG-OPEN` did not go out.
    async fn nip77(&mut self, now: u64, tries: &[ReqFilter]) -> Result<Option<Step>, NoResult> {
        self.ready(&mut None).await?;
        let piece = Piece {
            w: Window {
                t_from: now.saturating_sub(HOUR),
                t_to: now,
            },
            count: None,
        };
        let mut s = self.measure(Method::Neg);
        let asks = form(tries, Access::Anon);
        s.kinds = self.ctx.history.of(asks.filter).kinds;
        let reconciled = self.reconcile(&piece, &Local::default(), &mut s).await;
        let ms = self.took(&s);
        let done = match reconciled {
            Reconciled::Done {
                need,
                largest,
                rounds,
                ..
            } => Some(Reconciliation {
                rounds,
                ids: u64::try_from(need.len()).unwrap_or(u64::MAX),
                largest,
            }),
            // `refused`: the relay refused, or the host pause began; `no_credit`: no credit, so it did not go out.
            Reconciled::End(Status::Refused | Status::NoCredit) => return Err(NoResult),
            _ if self.stopping() => return Err(NoResult),
            Reconciled::Blocked(_)
            | Reconciled::Above
            | Reconciled::Broken
            | Reconciled::End(_) => None,
        };
        Ok(ms.map(|ms| Step::Nip77 { asks, done, ms }))
    }

    /// The time from the send of the request of `s` to now, in milliseconds; `None` when it did not go out.
    fn took(&self, s: &Running) -> Option<u64> {
        let now = self.ctx.shared.clock.now();
        s.sent
            .map(|sent| u64::try_from(now.saturating_sub(sent).as_millis()).unwrap_or(u64::MAX))
    }

    /// A step may go out: no `stop`, no pause of the host, and history credit.
    fn may_go(&self) -> Result<(), NoResult> {
        if self.stopping() || self.paused() || self.ctx.pool.credit().get() == 0 {
            return Err(NoResult);
        }
        Ok(())
    }

    /// A step may go out, and the history socket is open, dialled when there is none with the step's `reserve`
    /// given back while it dials (`History::open`). A refused dial has gone the refusal path. A step stops at credit
    /// 0 (`may_go`), so a `reserve` that does not come back at credit 0 after the dial gives no result either.
    async fn ready(&mut self, reserve: &mut Option<Permit>) -> Result<(), NoResult> {
        self.may_go()?;
        let socket = self.open(None, reserve).await;
        self.socket = Some(socket.map_err(|_| NoResult)?);
        Ok(())
    }

    /// The counts of a step: `ask` and `reconcile` count into a session, which the probe never reports.
    fn measure(&self, method: Method) -> Running {
        let at = self.ctx.shared.clock.unix_ms();
        self.ctx
            .running(SessionId(0), Access::Anon, method, Filter::default(), at)
    }
}
