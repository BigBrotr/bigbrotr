//! The class probe on the history socket (docs/spec/collect.md#class): steps 1 to 4, each one request under the host
//! ceiling, so at most four, then `crate::probe::classify`. Like every history request, each step goes out only with
//! the permit for the worst case of its answer (docs/spec/flow.md#permits, item 3). A refusal of any step goes the
//! refusal path of every request (`Ctx::refused`: the host pause, `Report::Refused`) and ends the probe with no
//! result, so a refusal is never read as a class; so does anything that keeps a step from going out or from being
//! read: a pause of the host, no history credit, a dial that fails, `stop`. A step that went out and got silence, a
//! closed socket (a send that failed too), a message above the limit or a wrong answer did not pass. The answers are
//! a measurement: no copy goes to collect and no session row is written.

use bigbrotr_core::session::Status;
use bigbrotr_core::verify::Admitted;
use bigbrotr_core::{EventId, Method, SessionId, Window};
use tokio::sync::oneshot;

use super::sync::{Piece, Reconciled};
use super::{Answer, EVENT_BYTES_START, History, IDS_PER_FILTER, prefix};
use crate::actor::Running;
use crate::dial::Resolve;
use crate::msg::{ClientMsg, Filter};
use crate::probe::{self, Answers, Live, Probe};
use crate::walk::Fate;

/// Step 2 reconciles the last hour, and step 3 asks below `now` − 1 h.
const HOUR: u64 = 3_600;

/// The probe measured nothing: it gives no result.
struct NoResult;

impl<R: Resolve + Send + Sync + 'static> History<R> {
    /// Steps 1 to 5. With a result, the actor takes its frame limit and its flag before it answers; without one,
    /// `reply` drops and the actor keeps what it had.
    pub(super) async fn probe(&mut self, ids: &[EventId], reply: oneshot::Sender<Probe>) {
        let Ok(answers) = self.steps(ids).await else {
            return;
        };
        let page = u32::try_from(self.page).unwrap_or(u32::MAX);
        let probe = probe::classify(&answers, page);
        self.frame_limit = usize::try_from(probe.frame_limit).unwrap_or(usize::MAX);
        self.ctx.broad.send_replace(probe.broad_filters_refused);
        let _ = reply.send(probe);
    }

    async fn steps(&mut self, ids: &[EventId]) -> Result<Answers, NoResult> {
        let now = crate::actor::unix_s(self.ctx.shared.clock.unix_ms());

        let filter = Filter {
            limit: Some(0),
            ..Filter::default()
        };
        let live = match self
            .step(|sub| ClientMsg::Req { sub, filter }, 0, |_| {})
            .await?
        {
            Answer::Eose => Live::Eose,
            Answer::Closed(text) if matches!(prefix(&text), "auth-required" | "restricted") => {
                Live::AuthRequired
            }
            _ => Live::Failed,
        };

        let nip77 = self.nip77(now).await?;

        let until = now.saturating_sub(HOUR);
        let filter = Filter {
            since: None,
            until: Some(until),
            limit: Some(1),
        };
        // An event above `until` shows a relay that ignores `until`: the step does not pass, whatever else came. An
        // event that failed admission is no pass, and no empty answer either.
        let (mut events, mut below, mut above) = (false, false, false);
        let answer = self
            .step(
                |sub| ClientMsg::Req { sub, filter },
                1,
                |copy| {
                    events = true;
                    match copy {
                        Some(copy) if copy.event().created_at <= until => below = true,
                        Some(_) => above = true,
                        None => {}
                    }
                },
            )
            .await?;
        let empty = matches!(answer, Answer::Eose) && !events;

        let ids = &ids[..ids.len().min(IDS_PER_FILTER)];
        let history = if below && !above {
            probe::History::Passed
        } else if !empty {
            probe::History::Failed
        } else if ids.is_empty() {
            probe::History::Empty(None)
        } else {
            let mut served = false;
            self.step(
                |sub| ClientMsg::ReqIds {
                    sub,
                    ids: ids.to_vec(),
                },
                ids.len(),
                |copy| served |= copy.is_some_and(|copy| ids.contains(&copy.event().id)),
            )
            .await?;
            probe::History::Empty(Some(served))
        };

        Ok(Answers {
            live,
            nip77,
            history,
        })
    }

    /// One `REQ` step on a new subscription, read to its end; `seen` gets each `EVENT` of it: the copy that passed
    /// admission, or `None`. The step reserves the worst case of `events` events before it goes out and holds it to
    /// its end (docs/spec/flow.md#permits, item 3). Its subscription is closed after it when the relay left it open.
    async fn step(
        &mut self,
        msg: impl FnOnce(String) -> ClientMsg,
        events: usize,
        mut seen: impl FnMut(Option<&Admitted>),
    ) -> Result<Answer, NoResult> {
        // The credit is checked before the wait for room: with none the wait never ends (the walk ends `budget`).
        self.may_go()?;
        let Some(permit) = self.reserve(events.saturating_mul(EVENT_BYTES_START)).await else {
            return Err(NoResult);
        };
        let mut reserve = Some(permit);
        // The wait for room can outlast the credit, a pause, or `stop`.
        self.ready().await?;
        let sub = self.sub();
        let mut s = self.measure(Method::Req);
        let answer = self
            .ask(msg(sub.clone()), &sub, &mut s, &mut reserve, |copy| {
                seen(copy);
                // Nothing goes to collect, and nothing is counted as out of the filter.
                Fate::Seen
            })
            .await;
        drop(reserve);
        // After `stop` the socket closes with no `CLOSE`.
        if self.stopping() {
            return Err(NoResult);
        }
        if answer.open() == Some(true) {
            self.unsubscribe(&sub).await;
        }
        match answer {
            Answer::Refused { .. } | Answer::Paused => Err(NoResult),
            // A pause that began while the step waited: another socket of the host was refused, so this answer, or
            // its silence, is no measurement of the relay (as `Status::Refused` of step 2).
            _ if self.paused() => Err(NoResult),
            answer => Ok(answer),
        }
    }

    /// Step 2: the reconciliation of the last hour against an empty local set. `Some` with the largest frame of the
    /// relay when it completed.
    async fn nip77(&mut self, now: u64) -> Result<Option<u64>, NoResult> {
        self.ready().await?;
        let piece = Piece {
            from: now.saturating_sub(HOUR),
            to: now,
            count: None,
        };
        let mut s = self.measure(Method::Neg);
        match self.reconcile(&piece, &[], &mut s).await {
            Reconciled::Done { largest, .. } => Ok(Some(largest)),
            // `refused`: the relay refused, or the host pause began; `budget`: no credit, so it did not go out.
            Reconciled::End(Status::Refused | Status::Budget) => Err(NoResult),
            _ if self.stopping() => Err(NoResult),
            Reconciled::Blocked(_) | Reconciled::End(_) => Ok(None),
        }
    }

    /// A step may go out: no `stop`, no pause of the host, and history credit.
    fn may_go(&self) -> Result<(), NoResult> {
        if self.stopping() || self.paused() || self.ctx.pool.credit().get() == 0 {
            return Err(NoResult);
        }
        Ok(())
    }

    /// A step may go out, and the history socket is open, dialled when there is none. A refused dial has gone the
    /// refusal path.
    async fn ready(&mut self) -> Result<(), NoResult> {
        self.may_go()?;
        if self.socket.is_none() {
            self.socket = Some(self.dial().await.map_err(|_| NoResult)?);
        }
        Ok(())
    }

    /// `stop`, the end of the `Handle`, or the end of collect.
    fn stopping(&self) -> bool {
        self.stopped.borrow().is_some() || self.ctx.sink.is_closed()
    }

    /// The counts of a step: `ask` and `reconcile` count into a session, which the probe never reports.
    fn measure(&self, method: Method) -> Running {
        let at = self.ctx.shared.clock.unix_ms();
        let none = Window { t_from: 0, t_to: 0 };
        self.ctx
            .running(SessionId(0), method, Filter::default(), None, at, none)
    }
}
