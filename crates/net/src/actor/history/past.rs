//! One reading of the past of a relay: the events of a time, the newest first, by the lists of the relay where it has some
//! and by pages where not. The questions come from `listing` and `reading`; this file sends them, gives collect what comes,
//! and says how far down all is read. A time counts as read only once it is judged too: collect names the known copies of it
//! that did not come, and each is asked by its id (`by_id`); of a relay that does not answer such questions the time counts as
//! read all the same, and nothing is said of those copies. So it is with one that lists events and gives none at all. That goes
//! stretch by stretch, however the reading ends, so a relay that breaks off after every few answers is read on from where it was.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::reading::{End, LooksAt, Reason};
use bigbrotr_core::{Access, EventId, Kind, Window};
use tokio::sync::oneshot;

use super::lists::Listed;
use super::{Answer, Auth, Given, History, Seen, Sub};
use crate::actor::{Began, By, Ended, Order, Report, Running, Verdict, begins, stop_signal};
use crate::dial::Resolve;
use crate::listing::{self, Compared, Listing};
use crate::msg::{ClientMsg, Filter};
use crate::neg::{ListPermit, Local};
use crate::reading::{self, Fate, Question, Reading, Settled};

/// What the relay gives, as far as the reading knows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Gives {
    /// Events, also by their ids.
    Ids,
    /// Events, and none by its id.
    Pages,
    /// Its lists, and no event however it is asked, or none is to be asked: what it lists is all that there is to see.
    Lists,
}

/// What one reading holds while it runs.
struct Past {
    s: Running,
    sub: Sub,
    kinds: Option<Arc<[Kind]>>,
    /// The events of one question.
    events: usize,
    /// The clock time at which the turn of the relay is over, if it ends.
    until: Option<Duration>,
    /// All from this second up is settled.
    settled: u64,
    /// All from this second up is judged too, so it counts as read.
    judged: u64,
    /// The events that collect holds from the lists alone: announced, and not given as a body.
    announced: u64,
    /// The ids that the list of this piece has, and that the relay did not give.
    unserved: HashSet<EventId>,
    /// An event that the relay gave just now.
    sign: Option<EventId>,
    gives: Gives,
    /// The events that came, or were announced, before the stretch that runs, and those at which it is judged. The first
    /// one is a single answer, and each is twice as long as the one before, up to `Limits::stretch`: a relay that gives one
    /// answer a time still gets on.
    before: u64,
    stretch: u64,
}

impl Past {
    /// It listed events in this reading, and gave none.
    fn only_lists(&self) -> bool {
        self.s.received == 0 && self.s.listed.is_some_and(|ids| ids > 0)
    }

    /// The piece of a list is over.
    fn counts(&mut self) {
        let unserved = u32::try_from(self.unserved.drain().count()).unwrap_or(u32::MAX);
        self.s.unserved = self.s.unserved.saturating_add(unserved);
    }
}

impl<R: Resolve + Send + Sync + 'static> History<R> {
    /// Reads what `order` asks and reports its end. A relay that asks for a login gets it once, and another reading goes on
    /// with it below the time that the first one read: no copy is compared in both.
    pub(super) async fn past(&mut self, mut order: Order) {
        let mut ended = self.reads(&order, Access::Anon).await;
        if let End::Short { reached, reason } = ended.end
            && reason.wants_auth()
        {
            ended.is_last = self.authenticate().await != Auth::Yes;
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
        let (known, gives) = match (&order.by, access) {
            (By::Pages, _) | (_, Access::Auth) => (None, Gives::Ids),
            (By::Lists(known), Access::Anon) => (Some(known.clone()), Gives::Ids),
            (By::ListsAlone(known), Access::Anon) => (Some(known.clone()), Gives::Lists),
        };
        let mut p = Past {
            s: self.ctx.running(access, LooksAt::Past),
            sub: self.sub(),
            kinds: self.ctx.history.part(order.part),
            events: self.ctx.at_most(order.events),
            until: self.until(order.turn),
            settled: order.window.t_to,
            judged: order.window.t_to,
            announced: 0,
            unserved: HashSet::new(),
            sign: None,
            gives,
            before: 0,
            stretch: 1,
        };
        p.s.started_ms = begins(&mut self.begun_ms, p.s.started_ms);
        let began = Began {
            relay: self.ctx.relay,
            started_ms: p.s.started_ms,
            access,
            looks_at: LooksAt::Past,
            window: order.window,
            kinds: p.kinds.clone(),
        };
        self.ctx.report(Report::Began(began)).await;
        let read = match known {
            Some(known) => self.by_lists(order.window, known, &mut p).await,
            None => self.by_pages(order.window, &mut p).await,
        };
        // Does it refuse this time, or all? Its newest event tells: it counts as received.
        if matches!(read, Err(Reason::Said(_))) && p.s.received == 0 {
            let newest = Question {
                since: None,
                until: self.now_s(),
                kinds: None,
                limit: 1,
            };
            // Whatever comes of it, the reading ended by the refusal.
            let _ = self.question(newest, &mut p, |_| Fate::Again).await;
        }
        // Its last stretch has as much time as the reading had. A relay that takes no question then leaves it unread.
        p.until = self.until(order.turn);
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
        let mut reading = Reading::new(window, p.kinds.clone(), p.events, self.now_s());
        // Why the last answer broke, and why the last one that did.
        let (mut now, mut last) = (None, None);
        loop {
            let question = match reading.next() {
                reading::Next::Ask(question) => question.clone(),
                reading::Next::Done => return Ok(()),
                reading::Next::Trouble if reading.is_wrong() => return Err(Reason::BadEvents),
                reading::Next::Trouble => return Err(now.unwrap_or(Reason::GaveNothing)),
                reading::Next::Stuck => return Err(last.unwrap_or(Reason::NoAnswer)),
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
                    now = None;
                    if let Some(settled) = reading.answered() {
                        self.settled(settled, p).await?;
                    }
                }
                Err(reason) => {
                    (now, last) = (Some(reason), Some(reason));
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
        // Why the last list was none.
        let mut no_list = None;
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
                            no_list = Some(how);
                            listing.compared(how);
                            continue;
                        }
                    };
                    no_list = None;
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
                    let came = self.announced(piece, need, gone, room, p).await?;
                    if p.gives == Gives::Pages {
                        // A list of ids that nobody can ask for.
                        listing.gives_up();
                        continue;
                    }
                    served = came.found.given;
                    // Those that came count with the answers.
                    let lists = held.saturating_sub(served.len());
                    p.announced += u64::try_from(lists).unwrap_or(u64::MAX);
                    if p.gives == Gives::Lists {
                        p.counts();
                        self.settled(listing.settle(), p).await?;
                        continue;
                    }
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
                        Err(reason) if !reason.wants_auth() => return Err(reason),
                        Ok(Ok(())) => {
                            if let Some(settled) = listing.answered() {
                                p.counts();
                                self.settled(settled, p).await?;
                            }
                        }
                        Err(_) | Ok(Err(_)) => listing.broken(),
                    }
                }
                listing::Next::Pages(piece) => {
                    let is_listed = no_list.is_none() && p.gives == Gives::Ids;
                    let read = match (p.gives, no_list) {
                        (Gives::Lists, Some(Compared::TooLarge)) => Err(Reason::TooLarge),
                        (Gives::Lists, _) => Err(Reason::NoAnswer),
                        _ => self.by_pages(piece, p).await,
                    };
                    match read {
                        Err(Reason::GaveNothing) if is_listed && p.only_lists() => {
                            p.gives = Gives::Lists;
                        }
                        read => read?,
                    }
                    p.counts();
                    self.settled(listing.settle(), p).await?;
                }
            }
        }
    }

    /// What the relay announces goes to collect, which names the ids whose body it lacks; they are asked here. What came of
    /// them.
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
        let given = self.gives(lacks, p).await?;
        // That the relay lists them was seen, and needs no other event beside it.
        p.unserved.extend(&given.found.not_given);
        p.unserved.extend(&given.found.in_vain);
        Ok(given)
    }

    /// Asks for `ids`, when the relay answers such questions.
    async fn gives(&mut self, mut ids: Vec<EventId>, p: &mut Past) -> Result<Given, Reason> {
        if p.gives != Gives::Ids {
            ids.clear();
        }
        let mut given = self
            .by_ids(ids, p.sign, p.until, &mut p.sub, &mut p.s)
            .await;
        let bad = std::mem::take(&mut given.bad);
        given.found.not_given.retain(|id| !bad.contains(id));
        p.sign = given.found.sign;
        if !given.found.is_answered() && p.gives == Gives::Ids {
            p.gives = Gives::Pages;
        }
        match given.stopped {
            Some(Reason::GaveNothing) if p.only_lists() => p.gives = Gives::Lists,
            Some(reason) => return Err(reason),
            None => {}
        }
        Ok(given)
    }

    /// The settled time that is not judged yet: what collect names is asked by id, a question at a time, until it names none.
    async fn judge(&mut self, p: &mut Past) -> Result<(), Reason> {
        let mut not_given = None;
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
                not_given: not_given.take(),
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
            not_given = Some(self.gives(ask, p).await?.found.not_given);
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
        let (sign, unserved) = (&mut p.sign, &mut p.unserved);
        let answer = self
            .ask(
                |sub| ClientMsg::Req { sub, filter },
                limit,
                &mut p.sub,
                &mut p.s,
                |copy| {
                    let seen = Seen::of(copy);
                    if let Some(seen) = &seen {
                        *sign = seen.sign().or(*sign);
                        unserved.remove(&seen.id);
                    }
                    event(seen)
                },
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
        match self.is_over(p.until) {
            true => Err(Reason::TurnOver),
            false => Ok(()),
        }
    }

    /// When a turn that begins now is over. One that ends after the end of the clock has none.
    fn until(&self, turn: Option<Duration>) -> Option<Duration> {
        self.ctx.shared.clock.now().checked_add(turn?)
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
