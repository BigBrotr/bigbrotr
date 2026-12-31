//! One reading of the past of a relay: the events of a time, the newest first, by the lists of the relay where it has some
//! and by pages where not. The questions come from `listing` and `reading`; this file sends them, gives collect what comes,
//! and says how far down all is read. A time counts as read only once it is judged too: collect names the known copies of it
//! that did not come, and each is asked once by id. That goes stretch by stretch, however the reading ends, so a relay that
//! breaks off after every few answers is read on from where it was.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::reading::{End, Reason};
use bigbrotr_core::verify::{Admitted, Reject};
use bigbrotr_core::{Access, EventId, Kind, Method, Window};
use tokio::sync::oneshot;

use super::lists::Listed;
use super::{Answer, Given, History, Login, Sub};
use crate::actor::{Began, Ended, Order, Report, Running, Verdict, begins, stop_signal};
use crate::dial::Resolve;
use crate::listing::{self, Compared, Listing};
use crate::msg::{ClientMsg, Filter};
use crate::neg::{ListPermit, Local};
use crate::reading::{self, Fate, Question, Reading, Settled};

/// What one reading holds while it runs.
struct Past {
    s: Running,
    sub: Sub,
    kinds: Option<Arc<[Kind]>>,
    /// The events of one question.
    events: usize,
    proof: u64,
    /// The clock time at which the turn of the relay is over.
    until: Duration,
    /// All from this second up is settled.
    settled: u64,
    /// All from this second up is judged too, so it counts as read.
    judged: u64,
    /// The events that collect holds from the lists alone: announced, and not given as a body.
    announced: u64,
    /// The events that came, or were announced, before the stretch that runs, and those at which it is judged. The first
    /// one is a single answer, and each is twice as long as the one before, up to `Limits::stretch`: a relay that gives one
    /// answer a time still gets on.
    before: u64,
    stretch: u64,
    /// Why the last answer was broken: the reason of a reading that ends in trouble.
    broken: Option<Reason>,
}

/// A valid event of an answer, also one that this installation does not keep.
struct Seen {
    id: EventId,
    created_at: u64,
    /// `None`: its kind is not kept.
    kind: Option<Kind>,
}

impl Seen {
    fn of(copy: Result<&Admitted, Reject>) -> Option<Seen> {
        match copy {
            Ok(copy) => Some(Seen {
                id: copy.event().id,
                created_at: copy.event().created_at,
                kind: Some(copy.event().kind),
            }),
            Err(Reject::Skipped { id, created_at }) => Some(Seen {
                id,
                created_at,
                kind: None,
            }),
            Err(_) => None,
        }
    }
}

impl<R: Resolve + Send + Sync + 'static> History<R> {
    /// Reads what `order` asks and reports its end. A relay that asks for a login gets it once, and another reading goes on
    /// with it below the time that the first one read: no copy is compared in both.
    pub(super) async fn past(&mut self, mut order: Order) {
        let mut ended = self.reads(&order, Access::Anon).await;
        if let End::Short { reached, reason } = ended.end
            && reason.wants_login()
        {
            ended.is_last = self.login().await != Login::Yes;
            order.window.t_to = reached;
        }
        let goes_on = !ended.is_last;
        self.ctx.report(Report::Ended(ended)).await;
        if goes_on {
            let ended = self.reads(&order, Access::Auth).await;
            self.ctx.report(Report::Ended(ended)).await;
        }
    }

    async fn reads(&mut self, order: &Order, access: Access) -> Ended {
        // A login is for a socket and its subscriptions; the lists are read without one.
        let known = order.known.clone().filter(|_| access == Access::Anon);
        let method = match known {
            Some(_) => Method::Neg,
            None => Method::Req,
        };
        let mut p = Past {
            s: self.ctx.running(access, method),
            sub: self.sub(),
            kinds: self.ctx.history.part(order.part),
            events: self.ctx.at_most(order.events),
            proof: order.proof,
            until: self.ctx.shared.clock.now() + order.turn,
            settled: order.window.t_to,
            judged: order.window.t_to,
            announced: 0,
            before: 0,
            stretch: 1,
            broken: None,
        };
        p.s.started_ms = begins(&mut self.begun_ms, p.s.started_ms);
        let began = Began {
            relay: self.ctx.relay,
            started_ms: p.s.started_ms,
            access,
            method,
            window: order.window,
            kinds: p.kinds.clone(),
        };
        self.ctx.report(Report::Began(began)).await;
        let read = match known {
            Some(known) => self.by_lists(order.window, known, &mut p).await,
            None => self.by_pages(order.window, &mut p).await,
        };
        // Its last stretch has as much time as the reading had. A relay that takes no question then leaves it unread.
        p.until = self.ctx.shared.clock.now() + order.turn;
        let judged = self.judge(&mut p).await;
        self.unsubscribe(&p.sub).await;
        let end = match read.and(judged) {
            Ok(()) => End::Complete,
            Err(reason) => End::Short {
                reached: p.judged,
                reason,
            },
        };
        let now_ms = self.ctx.shared.clock.unix_ms();
        self.ctx.so_far(&p.s, end, now_ms)
    }

    /// `window` by pages, down to its first second or as far as the relay lets us.
    async fn by_pages(&mut self, window: Window, p: &mut Past) -> Result<(), Reason> {
        let mut reading = Reading::new(window, p.kinds.clone(), p.events, p.proof);
        loop {
            let question = match reading.next() {
                reading::Next::Ask(question) => question.clone(),
                reading::Next::Done => return Ok(()),
                reading::Next::Trouble if reading.is_wrong() => return Err(Reason::BadEvents),
                reading::Next::Trouble => return Err(p.broken.unwrap_or(Reason::NoAnswer)),
            };
            let answer = self
                .question(question, p, |seen| match seen {
                    Some(e) => reading.event(e.id, e.created_at, e.kind),
                    None => {
                        reading.wrong();
                        Fate::Wrong
                    }
                })
                .await?;
            match answer {
                Ok(()) => {
                    p.broken = None;
                    if let Some(settled) = reading.answered() {
                        self.settled(settled, p).await?;
                    }
                }
                Err(reason) => {
                    p.broken = Some(reason);
                    reading.broken();
                }
            }
        }
    }

    /// `window` by the lists of the relay against `known`, and by pages where a list proves nothing.
    async fn by_lists(&mut self, window: Window, known: Local, p: &mut Past) -> Result<(), Reason> {
        let mut listing = Listing::new(window, p.kinds.clone(), p.events, self.length);
        // The ids that the relay listed for the piece, beside those that are known there.
        let mut listed = HashSet::new();
        // Those of the piece that came already, asked by id.
        let mut served = HashSet::new();
        loop {
            self.length = listing.length();
            match listing.next() {
                listing::Next::Done => return Ok(()),
                listing::Next::Compare(piece) => {
                    self.may_go_on(p)?;
                    let compared = self.compare(piece, p.kinds.clone(), &known, &mut p.s);
                    let (need, gone, room) = match compared.await? {
                        Listed::Is {
                            need, have, room, ..
                        } => (need, have, room),
                        Listed::Not(how) => {
                            listing.compared(how);
                            continue;
                        }
                    };
                    listed = need.iter().chain(&gone).copied().collect();
                    let is_there = |(_, id): &&(u64, EventId)| !listed.contains(id);
                    let there: Vec<(u64, EventId)> = known
                        .ids_of(piece)
                        .iter()
                        .filter(is_there)
                        .copied()
                        .collect();
                    let held = there.len() + need.len();
                    gone.iter().for_each(|id| _ = listed.remove(id));
                    listed.extend(there.iter().map(|(_, id)| *id));
                    let came = match self.announced(piece, need, gone, room, p).await {
                        // The pages ask for the login, and get as far as the relay lets anyone read.
                        Err(reason) if reason.wants_login() => {
                            listing.broken();
                            continue;
                        }
                        came => came?,
                    };
                    served = came.ids;
                    // Those that came count with the answers.
                    let lists = held.saturating_sub(served.len());
                    p.announced += u64::try_from(lists).unwrap_or(u64::MAX);
                    listing.compared(Compared::Whole {
                        oldest: there
                            .first()
                            .map(|(at, _)| *at)
                            .into_iter()
                            .chain(came.oldest)
                            .min(),
                    });
                }
                listing::Next::Ask(question) => {
                    let answer = self
                        .question(question, p, |seen| match seen {
                            Some(e) => {
                                listing.event(e.created_at, listed.contains(&e.id));
                                match served.contains(&e.id) {
                                    true => Fate::Again,
                                    false => Fate::New,
                                }
                            }
                            None => Fate::Wrong,
                        })
                        .await;
                    match answer {
                        Err(reason) if !reason.wants_login() => return Err(reason),
                        Ok(Ok(())) => {
                            if let Some(settled) = listing.answered() {
                                self.settled(settled, p).await?;
                            }
                        }
                        Err(_) | Ok(Err(_)) => listing.broken(),
                    }
                }
                listing::Next::Pages(piece) => {
                    self.by_pages(piece, p).await?;
                    listing.paged();
                }
            }
        }
    }

    /// What the relay announces goes to collect, which names the ids whose body it lacks; they are asked here. What
    /// came of them. An id that the relay does not serve stays announced, which collect counts.
    async fn announced(
        &mut self,
        window: Window,
        ids: Vec<EventId>,
        gone: Vec<EventId>,
        room: ListPermit,
        p: &mut Past,
    ) -> Result<Given, Reason> {
        let (reply, lacks) = oneshot::channel();
        let announced = Report::Announced {
            relay: self.ctx.relay,
            window,
            ids,
            gone,
            room,
            reply,
        };
        self.ctx.report(announced).await;
        let lacks = self.reply(lacks).await?;
        let mut all = Given::default();
        for ids in lacks.chunks(self.ctx.ids_per_request()) {
            self.may_go_on(p)?;
            let given = self.by_ids(ids, &mut p.sub, &mut p.s).await;
            given.broken.map_or(Ok(()), Err)?;
            all.ids.extend(given.ids);
            all.oldest = all.oldest.into_iter().chain(given.oldest).min();
        }
        Ok(all)
    }

    /// The settled time that is not judged yet: what collect names is asked by id, a question at a time, until it names none.
    async fn judge(&mut self, p: &mut Past) -> Result<(), Reason> {
        let mut given = None;
        while p.settled < p.judged {
            let (reply, verdict) = oneshot::channel();
            let end = End::Short {
                reached: p.judged,
                reason: Reason::Stopped,
            };
            let now_ms = self.ctx.shared.clock.unix_ms();
            let judge = Report::Judge {
                relay: self.ctx.relay,
                from: p.settled,
                given: given.take(),
                so_far: self.ctx.so_far(&p.s, end, now_ms),
                reply,
            };
            self.ctx.report(judge).await;
            let Verdict { ask, judged } = self.reply(verdict).await?;
            if ask.is_empty() {
                p.judged = p.settled;
                break;
            }
            p.judged = judged.clamp(p.settled, p.judged);
            self.may_go_on(p)?;
            let answer = self.by_ids(&ask, &mut p.sub, &mut p.s).await;
            // An answer that broke does not say that the relay lacks the others.
            answer.broken.map_or(Ok(()), Err)?;
            given = Some(answer.ids);
        }
        Ok(())
    }

    /// One question of a rule. `Ok(Err)`: its answer broke, and the rule says what comes next; `Err`: no question goes out
    /// now.
    async fn question(
        &mut self,
        q: Question,
        p: &mut Past,
        mut event: impl FnMut(Option<Seen>) -> Fate,
    ) -> Result<Result<(), Reason>, Reason> {
        self.may_go_on(p)?;
        let limit = q.limit;
        let filter = Filter {
            kinds: q.kinds,
            since: q.since,
            until: Some(q.until),
            limit: u32::try_from(limit).ok(),
        };
        let answer = self
            .ask(
                |sub| ClientMsg::Req { sub, filter },
                limit,
                &mut p.sub,
                &mut p.s,
                |copy| event(Seen::of(copy)),
            )
            .await;
        match answer {
            Answer::Whole => Ok(Ok(())),
            Answer::Broken(reason) => Ok(Err(reason)),
            Answer::Halt(reason) => Err(reason),
        }
    }

    async fn settled(&mut self, settled: Settled, p: &mut Past) -> Result<(), Reason> {
        p.settled = settled.window.t_from;
        let relay = self.ctx.relay;
        self.ctx.report(Report::Settled { relay, settled }).await;
        let came = p.s.received + p.announced - p.before;
        if came >= p.stretch {
            self.judge(p).await?;
            p.stretch = (2 * came).min(self.ctx.shared.limits.stretch);
            p.before += came;
        }
        Ok(())
    }

    /// Other relays wait for the place of this one when its turn is over.
    fn may_go_on(&self, p: &Past) -> Result<(), Reason> {
        match self.ctx.shared.clock.now() >= p.until {
            true => Err(Reason::TurnOver),
            false => Ok(()),
        }
    }

    /// The answer of collect; none comes when the program stops.
    async fn reply<T>(&mut self, reply: oneshot::Receiver<T>) -> Result<T, Reason> {
        tokio::select! {
            biased;
            () = stop_signal(&mut self.stopped) => Err(Reason::Stopped),
            reply = reply => reply.map_err(|_| Reason::Stopped),
        }
    }
}
