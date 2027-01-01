//! The history queue of one actor: one socket beside that of live, one subscription at a time on it and one question in
//! flight. A reading of the past (`past`), a fetch of richer bodies and the probe of `relay check` take turns. Each question
//! waits for the room of its answer in memory and for its turn at the server, and for nothing else.

mod lists;
mod past;
mod probe;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use bigbrotr_core::permit::{Permit, PoolKind};
use bigbrotr_core::policy::KindClass;
use bigbrotr_core::reading::{LooksAt, Reason};
use bigbrotr_core::refusal::{Closed, Pause};
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::verify::{Admitted, Reject};
use bigbrotr_core::{Access, EventId, Method, Received};
use bytes::Bytes;
use futures_util::StreamExt;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::{self, Message, error::CapacityError};

use super::{
    Control, Ctx, Deliveries, GOODBYE_WAIT, Order, Report, Running, delivery, report_ends,
    stop_signal, write,
};
use crate::addr::{Kind, Reach, RequestSlot, Table};
use crate::auth::{self, Nip42};
use crate::bandwidth::Take;
use crate::by_id::{self, ById, Found};
use crate::dial::{DialError, Resolve, Socket};
use crate::limit::Mark;
use crate::msg::{ClientMsg, Filter, RelayMsg};
use crate::reading::{FEW, Fate, WRONG};
use crate::refused;

/// The history socket closes after this long without work.
const IDLE: Duration = Duration::from_secs(600);
/// The most time that a relay takes for one answer, without our own waits (start value): each event of it starts the wait
/// for the next one again, so one that sends live events and no `EOSE` would hold its place for as long as it likes.
const ANSWER_TIME: Duration = Duration::from_secs(600);
/// The frame limit of a relay until one of our frames breaks its connection: that of strfry, the largest there is.
const FRAME_START: usize = 500_000;
/// What an event reserves before the relay sent one: 95 of 100 are smaller.
const EVENT_BYTES: usize = 2_500;
/// The events of this size that one question can always reserve.
const FIRST: usize = 500;

/// One item of the queue.
pub(super) enum Work {
    Read(Order),
    /// Stored ids whose body the record wants richer.
    Fetch(Vec<EventId>),
    Probe {
        ids: Vec<EventId>,
        reply: oneshot::Sender<crate::probe::Probed>,
    },
}

pub(super) struct History<R> {
    ctx: Ctx<R>,
    queue: mpsc::UnboundedReceiver<Work>,
    stopped: watch::Receiver<Option<super::Stop>>,
    /// No question goes out while collect holds the relay (`Handle::hold_history`).
    control: watch::Receiver<Control>,
    socket: Option<Socket>,
    /// The number of the last subscription. Each question has a new one: a relay can still send an event of a subscription
    /// after its `EOSE`, and such a frame must not count for the next question.
    subs: u64,
    /// The largest negentropy frame of ours, in bytes before hex: halved when a relay breaks off right after one.
    frame_limit: usize,
    /// The start of the last reading.
    begun_ms: i64,
    /// The seconds that a piece can have whose lists this relay compares (`listing::Listing`).
    length: u64,
    /// The questions by id in a row that this relay did not answer (`by_id::Found`).
    broke: u32,
    /// What the socket received in the bucket that runs, shared with `report_ends`.
    delivered: Arc<watch::Sender<Deliveries>>,
    /// New with each dial.
    nip42: Nip42,
    /// The work in hand found the socket open, and no question of it went out yet.
    stood: bool,
    /// The question that went out last, while the relay can have closed such a socket before it.
    unheard: Option<Request>,
    /// The mean size of the events of the last answer and a quarter more.
    event_bytes: usize,
    /// The time that the relay took for the answer that is read now, without our own waits.
    waited: Duration,
}

struct Request {
    text: String,
    method: Method,
}

struct Sub {
    id: String,
    used: bool,
    /// The relay can hold it open: its end needs a `CLOSE`.
    open: bool,
}

/// How one question ended.
enum Answer {
    /// The relay said that this is all (`EOSE`).
    Whole,
    /// It broke off, was not understood or did not come. Another question can have an answer.
    Broken(Reason),
    /// No question has an answer now.
    Halt(Reason),
}

/// One read of the socket.
enum Read {
    /// A text frame, the permit of its bytes, and when it came in Unix milliseconds.
    Text(Bytes, Permit, i64),
    Silent,
    /// The relay closed the socket, or it failed.
    Closed,
    /// A message that cannot be read, or that all of the history pool cannot hold.
    Limit,
    /// The credit is 0, and what was reserved does not cover the message.
    NoCredit,
    Stopped,
    /// The relay had closed the socket before the question, which did not go out again.
    Unsent(Answer),
}

impl Read {
    /// What an end of the reads says of the question; a text frame is no end.
    fn ends(self) -> Answer {
        match self {
            Read::Text(..) | Read::Limit => Answer::Broken(Reason::BadEvents),
            Read::Silent => Answer::Broken(Reason::NoAnswer),
            Read::Closed => Answer::Broken(Reason::ConnectionLost),
            Read::NoCredit => Answer::Halt(Reason::Paused),
            Read::Stopped => Answer::Halt(Reason::Stopped),
            Read::Unsent(answer) => answer,
        }
    }
}

/// The room of one message. No wait for it outlasts the credit.
enum Carved {
    Permit(Permit),
    /// Larger than the whole history pool.
    TooLarge,
    NoCredit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Auth {
    /// The relay took it.
    Yes,
    No,
    /// It was not tried to its end: the clock of this host is wrong, or a stop or the credit came first.
    Untold,
}

/// What came of ids that were asked for (`by_id`).
struct Given {
    found: Found,
    /// It gave these, and we do not take them.
    bad: HashSet<EventId>,
    /// The oldest second of those that came.
    oldest: Option<u64>,
    /// Why the last question had no answer.
    broken: Option<Reason>,
    /// Why no question goes out now.
    stopped: Option<Reason>,
}

/// A valid event of an answer, also one that this installation does not keep.
struct Seen {
    id: EventId,
    created_at: u64,
    /// `None`: its kind is not kept.
    kind: Option<bigbrotr_core::Kind>,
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

    /// Its id, when the relay keeps such an event.
    fn sign(&self) -> Option<EventId> {
        let is_kept = |k: &bigbrotr_core::Kind| k.class() != Some(KindClass::Ephemeral);
        self.kind.filter(is_kept).map(|_| self.id)
    }
}

impl<R: Resolve + Send + Sync + 'static> History<R> {
    pub(super) fn new(
        ctx: Ctx<R>,
        queue: mpsc::UnboundedReceiver<Work>,
        stopped: watch::Receiver<Option<super::Stop>>,
        control: watch::Receiver<Control>,
    ) -> Self {
        Self {
            ctx,
            queue,
            stopped,
            control,
            socket: None,
            subs: 0,
            frame_limit: FRAME_START,
            begun_ms: 0,
            length: u64::MAX,
            broke: 0,
            delivered: Arc::default(),
            nip42: Nip42::default(),
            stood: false,
            unheard: None,
            event_bytes: EVENT_BYTES,
            waited: Duration::ZERO,
        }
    }

    /// The work until its end, and beside it the report of each bucket at its end: a walk can wait past it for
    /// credit, a request slot, a permit or a frame.
    pub(super) async fn run(self) {
        let delivered = Arc::clone(&self.delivered);
        let (clock, sink) = (Arc::clone(&self.ctx.shared.clock), self.ctx.sink.clone());
        let work = self.work();
        tokio::pin!(work);
        tokio::select! {
            biased;
            () = &mut work => {}
            // Collect stops: the work sees it and ends.
            () = report_ends(&delivered, &*clock, &sink) => work.await,
        }
    }

    /// Takes the work in turn until `stop`, the end of the `Handle`, or the end of collect.
    async fn work(mut self) {
        while let Some(work) = self.next().await {
            match work {
                Work::Read(order) => self.past(order).await,
                Work::Fetch(ids) => self.fetch(ids).await,
                Work::Probe { ids, reply } => self.probe(&ids, reply).await,
            }
            // The next work reads without a login, however this one ended.
            if self.nip42.sent() {
                self.leave_auth().await;
            }
            self.credit(&None);
            self.deliveries_done().await;
        }
        self.close().await;
        self.deliveries_done().await;
    }

    /// The next work; `None` at `stop`, the end of the `Handle` or of collect. The open socket keeps its place in the
    /// pool until another relay needs it, at most `IDLE`, and is read: a ping gets its pong, what else comes answers no
    /// request and is dropped, and a socket that the relay closes gives its place back at once. The scheduler takes an
    /// open socket as work with no new connection, so one that is gone must not count as open.
    async fn next(&mut self) -> Option<Work> {
        let clock = self.ctx.shared.clock.clone();
        let mut until = clock.now() + IDLE;
        let mut idle = self.socket.as_mut().map(|socket| {
            let most = self.ctx.shared.limits.message_max;
            socket.ws.get_mut().idle(Some(most));
            self.ctx.shared.table.idle()
        });
        loop {
            let asked = async {
                match &idle {
                    Some(idle) => idle.asked().await,
                    None => std::future::pending().await,
                }
            };
            let frame = async {
                match self.socket.as_mut() {
                    Some(socket) => socket.ws.next().await,
                    None => std::future::pending().await,
                }
            };
            let left = until.saturating_sub(clock.now());
            let frame = tokio::select! {
                // A stop wins over queued work: the work that waits is dropped unasked.
                biased;
                () = stop_signal(&mut self.stopped) => return None,
                () = self.ctx.sink.closed() => return None,
                work = self.queue.recv() => {
                    self.stood = self.socket.is_some();
                    if let Some(socket) = self.socket.as_mut() {
                        socket.ws.get_mut().idle(None);
                    }
                    return work;
                }
                () = asked => None,
                () = clock.sleep(left), if idle.is_some() => None,
                frame = frame => Some(frame),
            };
            let Some(frame) = frame else {
                idle = None;
                self.close().await;
                continue;
            };
            if let Some(mut socket) = self.socket.take() {
                let read = self.frame(&mut socket, None, frame, &mut until).await;
                if read.is_ok() {
                    self.socket = Some(socket);
                } else {
                    idle = None;
                }
            }
        }
    }

    /// The bucket in progress to collect (`Report::Delivered`).
    async fn deliveries_done(&mut self) {
        let mut done = None;
        self.delivered.send_if_modified(|d| {
            done = d.0.take();
            false
        });
        if let Some(done) = done {
            self.ctx.report(Report::Delivered(done)).await;
        }
    }

    /// With `Shared::evidence`: a message of the relay at `at` (`text`, or a pong for `None`) that counts in
    /// `Report::Delivered`. The wait for room in the channel of collect is our own brake, not silence of the relay: it
    /// moves `deadline`.
    async fn deliver(&mut self, text: Option<&[u8]>, at: i64, deadline: &mut Duration) {
        if !self.ctx.shared.evidence {
            return;
        }
        let event = match text.map(delivery) {
            None => false,
            Some(Some(event)) => event,
            Some(None) => return,
        };
        let mut done = None;
        self.delivered.send_if_modified(|d| {
            let before = d.ends_ms();
            done = d.add(self.ctx.relay, at, event);
            // Another bucket: `report_ends` waits for its end.
            d.ends_ms() != before
        });
        if let Some(done) = done {
            let before = self.ctx.shared.clock.now();
            self.ctx.report(Report::Delivered(done)).await;
            *deadline += self.ctx.shared.clock.now().saturating_sub(before);
        }
    }

    /// The socket that sent an `AUTH` closes: the next request reads anonymously on a new one.
    async fn leave_auth(&mut self) {
        self.close().await;
        self.nip42 = Nip42::default();
    }

    /// The one auth (NIP-42) of the socket, after the relay asked for it. Every other frame is read past until its `OK`.
    async fn authenticate(&mut self) -> Auth {
        let Some(identity) = self.ctx.shared.auth.as_ref() else {
            return Auth::No;
        };
        let Some(signer) = identity.signer() else {
            if !self.nip42.can_answer() {
                return Auth::No;
            }
            self.ctx.own.unsigned();
            return Auth::Untold;
        };
        let Some(mut socket) = self.socket.take() else {
            return Auth::No;
        };
        let now_ms = self.ctx.shared.clock.unix_ms();
        let Some(frame) = self.nip42.answer(signer, &self.ctx.url, now_ms) else {
            self.keep(socket);
            return Auth::No;
        };
        if write(&mut socket, Message::text(frame)).await.is_err() {
            return Auth::No;
        }
        let mut deadline = self.ctx.shared.clock.now() + auth::OK_WAIT;
        while self.nip42.waits() {
            match self.read(&mut socket, None, &mut None, &mut deadline).await {
                Read::Text(..) => {}
                Read::Silent => break,
                Read::NoCredit | Read::Stopped => return Auth::Untold,
                Read::Closed | Read::Limit | Read::Unsent(_) => return Auth::No,
            }
        }
        self.keep(socket);
        match self.nip42.accepted() {
            true => Auth::Yes,
            false => Auth::No,
        }
    }

    /// The richer bodies of `ids`, then one `Report::Fetched`; none after a stop.
    async fn fetch(&mut self, ids: Vec<EventId>) {
        let mut s = self.ctx.running(Access::Anon, LooksAt::Past);
        let mut sub = self.sub();
        let answer = self
            .by_ids(ids.clone(), None, Duration::MAX, &mut sub, &mut s)
            .await;
        self.unsubscribe(&sub).await;
        if self.stopping() {
            return;
        }
        let Found {
            given, not_given, ..
        } = answer.found;
        let unsent = ids.into_iter().collect::<HashSet<EventId>>();
        let unsent = unsent.into_iter().filter(|id| !given.contains(id));
        let unsent: Vec<EventId> = unsent.filter(|id| !not_given.contains(id)).collect();
        let fetched = Report::Fetched {
            relay: self.ctx.relay,
            missed: not_given.into_iter().collect(),
            broken: answer
                .stopped
                .or(answer.broken)
                .filter(|_| !unsent.is_empty()),
            unsent,
            rejected: s.rejected,
        };
        self.ctx.report(fetched).await;
    }

    /// Asks for `ids` as `by_id` says; what comes goes to collect. `sign`: an event that the relay gave just now. No question
    /// goes out from the clock time `until` on.
    async fn by_ids(
        &mut self,
        ids: Vec<EventId>,
        sign: Option<EventId>,
        until: Duration,
        sub: &mut Sub,
        s: &mut Running,
    ) -> Given {
        // A cut answer leaves an id whose body is bad, and asking again brings the same body: it counts once.
        s.bad = Some(HashMap::new());
        let mut rule = ById::new(ids, self.ctx.ids_per_request(), sign, self.broke);
        let (mut oldest, mut broken) = (None, None);
        let stopped = loop {
            let now = self.ctx.shared.clock.now();
            let next = rule.next();
            let (most, ids) = match next {
                by_id::Next::Done => break None,
                by_id::Next::Trouble => break Some(broken.unwrap_or(Reason::GaveNothing)),
                _ if now >= until => break Some(Reason::TurnOver),
                by_id::Next::Ask(ids) => (ids.len(), Some(ids)),
                by_id::Next::Newest => (FEW, None),
            };
            let now_s = self.now_s();
            let msg = |sub| match ids {
                Some(ids) => ClientMsg::ReqIds { sub, ids },
                None => {
                    let filter = Filter {
                        kinds: None,
                        since: None,
                        until: Some(now_s),
                        limit: u32::try_from(most).ok(),
                    };
                    ClientMsg::Req { sub, filter }
                }
            };
            let answer = self
                .ask(msg, most, sub, s, |copy| {
                    let Some(seen) = Seen::of(copy) else {
                        return Fate::Wrong;
                    };
                    let fate = rule.event(seen.id);
                    if fate == Fate::New {
                        oldest = oldest.into_iter().chain([seen.created_at]).min();
                    }
                    fate
                })
                .await;
            match answer {
                Answer::Whole => {
                    broken = None;
                    rule.answered();
                }
                Answer::Halt(reason) if !reason.wants_auth() => break Some(reason),
                Answer::Broken(reason) | Answer::Halt(reason) => {
                    broken = Some(reason);
                    rule.broken();
                }
            }
        };
        let found = rule.found();
        self.broke = found.broke;
        Given {
            found,
            bad: s.bad.take().unwrap_or_default().into_keys().collect(),
            oldest,
            broken,
            stopped,
        }
    }

    fn now_s(&self) -> u64 {
        u64::try_from(self.ctx.shared.clock.unix_ms() / 1_000).unwrap_or(0)
    }

    /// What a page of `events` reserves: the size that events have at the relay, but no more than `page_room` for what
    /// is above the start value.
    fn page_bytes(&self, events: usize) -> usize {
        let measured = events.saturating_mul(self.event_bytes);
        let least = events.saturating_mul(EVENT_BYTES);
        measured.min(self.page_room()).max(least)
    }

    /// The most that one page reserves for events above the start value: 1/20 of the pool, the first step of the
    /// credit, as a part of the traffic quota can end within that step. The first page of a relay and any two messages
    /// fit in it all the same.
    fn page_room(&self) -> usize {
        let part = self.ctx.pool.size(PoolKind::History) / 20;
        usize::try_from(part)
            .unwrap_or(usize::MAX)
            .max(FIRST.saturating_mul(EVENT_BYTES))
            .max(self.ctx.shared.limits.message_max.saturating_mul(2))
    }

    /// A page brought `events` in `bytes`, one that was cut with the event that did not fit. The quarter is for a next page
    /// with somewhat larger events (start value): with the mean alone each second page would not fit.
    fn measured(&mut self, events: usize, bytes: u64) {
        let mean = usize::try_from(bytes)
            .unwrap_or(usize::MAX)
            .div_ceil(events);
        self.event_bytes = mean.saturating_add(mean / 4).max(EVENT_BYTES);
    }

    /// `stop`, the end of the `Handle`, or the end of collect.
    fn stopping(&self) -> bool {
        // A dropped `Handle` leaves no `Stop` in the channel, only the channel closed.
        self.stopped.borrow().is_some()
            || self.stopped.has_changed().is_err()
            || self.ctx.sink.is_closed()
    }

    /// A new subscription, not open yet.
    fn sub(&mut self) -> Sub {
        self.subs += 1;
        Sub {
            id: format!("h{}", self.subs),
            used: false,
            open: false,
        }
    }

    fn paused(&self) -> bool {
        self.ctx.shared.table.paused(&self.ctx.url).is_some()
    }

    /// The place of the next question at its server, taken only while collect does not hold the relay: a hold that begins
    /// meanwhile ends the wait, which starts again after it. `None`: `stop`, or the end of the `Handle`.
    async fn slot(&mut self) -> Option<Result<RequestSlot, Pause>> {
        self.unheld(Table::history_request).await
    }

    /// The end of `wait` while collect does not hold the relay, as `slot` says.
    async fn unheld<T>(&mut self, wait: impl AsyncFn(&Table, &RelayUrl) -> T) -> Option<T> {
        let (table, url) = (&self.ctx.shared.table, &self.ctx.url);
        loop {
            tokio::select! {
                biased;
                () = stop_signal(&mut self.stopped) => return None,
                free = self.control.wait_for(|c| !c.hold_history) => free.ok()?,
            };
            tokio::select! {
                biased;
                () = stop_signal(&mut self.stopped) => return None,
                _ = self.control.wait_for(|c| c.hold_history) => {}
                got = wait(table, url) => return Some(got),
            }
        }
    }

    /// Room for `bytes`, at most the whole pool, waited for as long as there is credit.
    async fn reserve(&mut self, bytes: usize) -> Result<Permit, Reason> {
        let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
        loop {
            let size = self.ctx.pool.size(PoolKind::History);
            let taken = tokio::select! {
                biased;
                () = stop_signal(&mut self.stopped) => return Err(Reason::Stopped),
                taken = self.ctx.take(bytes.min(size)) => taken,
            };
            match taken {
                Carved::Permit(permit) => return Ok(permit),
                // The pool got smaller since its size was read.
                Carved::TooLarge if self.ctx.pool.size(PoolKind::History) < size => {}
                Carved::TooLarge | Carved::NoCredit => return Err(Reason::Paused),
            }
        }
    }

    /// One question on a new subscription, with room for `events` events, read to the end of its answer; `msg` makes it from
    /// the subscription. `fate` decides each event: one that passed admission, or why it did not. Only `Fate::New` goes to
    /// collect.
    async fn ask(
        &mut self,
        msg: impl FnOnce(String) -> ClientMsg,
        events: usize,
        sub: &mut Sub,
        s: &mut Running,
        fate: impl FnMut(Result<&Admitted, Reject>) -> Fate,
    ) -> Answer {
        self.renew(sub).await;
        // What the server said to another relay of its own holds for this one too.
        if self.paused() {
            return Answer::Halt(Reason::Paused);
        }
        let mut reserve = match self.reserve(self.page_bytes(events)).await {
            Ok(permit) => Some(permit),
            Err(reason) => return Answer::Halt(reason),
        };
        let (bytes, received) = (s.bytes, s.received);
        s.past = events;
        let text = msg(sub.id.clone()).encode();
        let answer = self
            .exchange(text, events, sub, s, &mut reserve, fate)
            .await;
        drop(reserve);
        self.credit(&None);
        let came = usize::try_from(s.received.saturating_sub(received)).unwrap_or(0);
        if came > 0 && matches!(answer, Answer::Whole) {
            self.measured(came, s.bytes.saturating_sub(bytes));
        }
        answer
    }

    /// `sub` is one that no request went out on: a used one gets its `CLOSE` and a new id.
    async fn renew(&mut self, sub: &mut Sub) {
        if sub.used {
            self.unsubscribe(sub).await;
            *sub = self.sub();
        }
    }

    /// `events`: an answer has so many, and a few that are not of it; one that goes on is over there.
    async fn exchange(
        &mut self,
        text: String,
        events: usize,
        sub: &mut Sub,
        s: &mut Running,
        reserve: &mut Option<Permit>,
        mut fate: impl FnMut(Result<&Admitted, Reject>) -> Fate,
    ) -> Answer {
        let request = Request {
            text,
            method: Method::Req,
        };
        let mut socket = match self.send(request, Some(s), reserve).await {
            Ok(socket) => socket,
            Err(answer) => return answer,
        };
        (sub.used, sub.open) = (true, true);
        let clock = self.ctx.shared.clock.clone();
        let mut deadline = self.deadline();
        self.waited = Duration::ZERO;
        // A frame of the answer came: a `NOTICE` after it refuses nothing.
        let mut is_answered = false;
        let mut left = events.saturating_add(WRONG);
        let is_over = |s: &Running| s.until().is_some_and(|end| clock.now() >= end);
        loop {
            let (text, permit, at) = match self
                .read(&mut socket, Some(s), reserve, &mut deadline)
                .await
            {
                Read::Text(text, permit, at) => (text, permit, at),
                Read::Silent if is_answered && is_over(s) => {
                    self.keep(socket);
                    return Answer::Whole;
                }
                read => {
                    if matches!(read, Read::Silent) {
                        self.ctx.silence();
                    }
                    return read.ends();
                }
            };
            match RelayMsg::parse(&text) {
                Ok(RelayMsg::Event { sub: of, event }) if of == sub.id => {
                    // A busy relay gives the read no silent moment.
                    if is_over(s) {
                        self.keep(socket);
                        return Answer::Whole;
                    }
                    is_answered = true;
                    let Some(fewer) = left.checked_sub(1) else {
                        s.rejects("over_limit");
                        self.keep(socket);
                        return Answer::Whole;
                    };
                    left = fewer;
                    if self.waited > ANSWER_TIME {
                        self.ctx.silence();
                        return Answer::Broken(Reason::NoAnswer);
                    }
                    let r = Received {
                        relay: self.ctx.relay,
                        // Served, also in a reading by lists.
                        method: Method::Req,
                        access: s.access,
                        raw: text.slice_ref(event),
                        recv_ms: at,
                        permit,
                    };
                    let Ok(verdict) = s.admit(r, &self.ctx.shared).await else {
                        return Answer::Halt(Reason::BadEvents);
                    };
                    let skipped = s.skip.take();
                    let decided = verdict.as_ref().map(|(copy, _)| copy).map_err(|r| *r);
                    match (fate(decided), verdict) {
                        (Fate::New, Ok((copy, permit))) => {
                            self.ctx.report(Report::Copy { copy, permit }).await;
                        }
                        (Fate::Wrong, Ok(_)) => s.rejects("out_of_filter"),
                        (fate @ (Fate::New | Fate::Wrong), Err(Reject::Skipped { .. })) => {
                            s.rejects(Reject::SKIPPED);
                            // One that was not asked only counts: a relay could fill the dedupe map with them.
                            if fate == Fate::New {
                                self.ctx.skip(skipped).await;
                            }
                        }
                        // Admission counted the reject.
                        (Fate::Again, _) | (_, Err(_)) => {}
                    }
                    // After the report: a wait of collect is no silence of the relay. No other frame moves the deadline.
                    deadline = self.deadline();
                    if let Some(end) = s.until() {
                        deadline = deadline.min(end);
                    }
                }
                Ok(RelayMsg::Eose { sub: of }) if of == sub.id => {
                    s.answers += 1;
                    self.keep(socket);
                    self.ctx.shared.table.on_success(&self.ctx.url);
                    return Answer::Whole;
                }
                Ok(RelayMsg::Closed {
                    sub: of,
                    message,
                    params,
                }) if of == sub.id => {
                    self.keep(socket);
                    sub.open = false;
                    return self.said(&message, params.as_deref()).await;
                }
                Ok(RelayMsg::Notice { message }) => {
                    let answer = refused::Answer::Notice {
                        text: &message,
                        answered: is_answered,
                    };
                    if self.ctx.refused(&answer).await {
                        self.keep(socket);
                        return Answer::Halt(Reason::Said(Closed::RateLimited));
                    }
                }
                // A frame of an earlier subscription, or no message that we know.
                _ => {}
            }
        }
    }

    /// The relay ended a question with `message`. A refusal and the wish for a login hold for the next question too.
    async fn said(&mut self, message: &str, params: Option<&str>) -> Answer {
        let word = Closed::parse(message);
        let is_refusal = self
            .ctx
            .refused(&refused::Answer::Closed { message, params })
            .await;
        match is_refusal || word.wants_auth() {
            true => Answer::Halt(Reason::Said(word)),
            false => Answer::Broken(Reason::Said(word)),
        }
    }

    /// Sends `r`, on a new connection when there is none, once the budget of bytes and the server let it go. A socket that
    /// the work found open can be one that the relay closed: then it goes out once more on a new one.
    async fn send(
        &mut self,
        mut r: Request,
        s: Option<&mut Running>,
        reserve: &mut Option<Permit>,
    ) -> Result<Socket, Answer> {
        let is_neg = r.method == Method::Neg;
        let socket = loop {
            self.credit(reserve);
            let mut socket = self.open(reserve).await?;
            let stood = std::mem::take(&mut self.stood);
            let received = self.ctx.shared.table.metrics().received(r.method);
            let limit = socket.ws.get_mut();
            if is_neg {
                limit.set_max(self.ctx.shared.limits.neg_message_max);
            }
            limit.count(received);
            let reserved = reserve.as_ref().map_or(0, Permit::bytes);
            let stopped = || Answer::Halt(Reason::Stopped);
            let take = self.budget(reserved).await.ok_or_else(stopped)?;
            let Ok(slot) = self.slot().await.ok_or_else(stopped)? else {
                self.keep(socket);
                return Err(Answer::Halt(Reason::Paused));
            };
            // The credit can be gone since. A question with no room of its own would then read nothing of its answer.
            if (is_neg || reserved == 0) && self.ctx.pool.credit().get() == 0 {
                self.keep(socket);
                return Err(Answer::Halt(Reason::Paused));
            }
            let text = match stood {
                true => r.text.clone(),
                false => std::mem::take(&mut r.text),
            };
            if self.ctx.request(&mut socket, slot, text).await.is_err() {
                // Its place returns before `redials` reads the table.
                drop(socket);
                if stood && self.redials() {
                    continue;
                }
                return Err(Answer::Broken(Reason::ConnectionLost));
            }
            if let Some(take) = take {
                socket.ws.get_mut().allow(take);
            }
            self.unheard = stood.then_some(r);
            break socket;
        };
        if let Some(s) = s {
            s.sent = Some(self.ctx.shared.clock.now());
        }
        Ok(socket)
    }

    /// Whether the relay has a new connection left for history. A request that found its socket closed, and the next
    /// request of a session whose socket ended, go out only on such a one: the wait for the next one would hold the
    /// session and its window till then.
    fn redials(&self) -> bool {
        self.ctx.shared.table.reach(&self.ctx.url) != Reach::Wait
    }

    /// The relay closed `socket`. When it had done so before the question that waits on it, the question goes out once more
    /// on a new connection. `None`: it did.
    async fn again(
        &mut self,
        socket: &mut Socket,
        mut s: Option<&mut Running>,
        reserve: &mut Option<Permit>,
    ) -> Option<Read> {
        let Some(r) = self.unheard.take() else {
            return Some(Read::Closed);
        };
        if let Some(s) = s.as_deref_mut() {
            s.sent = None;
        }
        // The dial can wait for the place.
        socket.leave();
        if !self.redials() {
            return Some(Read::Closed);
        }
        match self.send(r, s, reserve).await {
            Ok(new) => {
                *socket = new;
                None
            }
            Err(answer) => Some(Read::Unsent(answer)),
        }
    }

    /// The clock time by which the answer to the request just sent must come: `Ctx::silent` from now. Frames that are
    /// not that answer do not move it, so a relay that sends other frames cannot hold a request open.
    fn deadline(&self) -> Duration {
        self.ctx.shared.clock.now() + self.ctx.silent()
    }

    /// The next text frame before `deadline`, with the permit of its bytes out of `reserve`. Each message counts in
    /// `s`. Our own waits, for the budget and for the room of a frame, are no silence: they move `deadline`.
    async fn read(
        &mut self,
        socket: &mut Socket,
        mut s: Option<&mut Running>,
        reserve: &mut Option<Permit>,
        deadline: &mut Duration,
    ) -> Read {
        let clock = self.ctx.shared.clock.clone();
        self.credit(reserve);
        let silent = self.ctx.silent();
        let (text, at) = loop {
            let wait = deadline.saturating_sub(clock.now());
            let starved = socket.ws.get_ref().starved();
            let from = clock.now();
            let frame = tokio::select! {
                biased;
                () = stop_signal(&mut self.stopped) => return Read::Stopped,
                f = socket.ws.next() => Some(f),
                () = clock.sleep(wait) => None,
            };
            let ours = starving(socket, starved);
            if !ours {
                self.waited += clock.now().saturating_sub(from);
            }
            if frame.is_none() && ours {
                *deadline = clock.now() + silent;
                continue;
            }
            let Some(frame) = frame else {
                return Read::Silent;
            };
            match self.frame(socket, s.as_deref_mut(), frame, deadline).await {
                Ok(Some(text)) => break text,
                Ok(None) => {}
                Err(Read::Closed) => {
                    if let Some(read) = self.again(socket, s.as_deref_mut(), reserve).await {
                        return read;
                    }
                    *deadline = self.deadline();
                }
                Err(read) => return read,
            }
        };
        self.unheard = None;
        let before = clock.now();
        let permit = tokio::select! {
            biased;
            () = stop_signal(&mut self.stopped) => return Read::Stopped,
            p = self.ctx.carve(reserve, text.len()) => p,
        };
        *deadline += clock.now().saturating_sub(before);
        match permit {
            Carved::Permit(permit) => Read::Text(text, permit, at),
            Carved::TooLarge => Read::Limit,
            Carved::NoCredit => Read::NoCredit,
        }
    }

    /// What one read of `socket` gave: a text frame and when it came; `None` for a frame that answers nothing.
    async fn frame(
        &mut self,
        socket: &mut Socket,
        mut s: Option<&mut Running>,
        frame: Option<Result<Message, tungstenite::Error>>,
        deadline: &mut Duration,
    ) -> Result<Option<(Bytes, i64)>, Read> {
        let at = self.ctx.shared.clock.unix_ms();
        match frame {
            Some(Ok(Message::Text(text))) => {
                self.read_bytes(s, u64::try_from(text.len()).unwrap_or(u64::MAX));
                // A challenge holds for the socket, whatever it came in.
                self.nip42.read(text.as_bytes());
                self.deliver(Some(text.as_bytes()), at, deadline).await;
                Ok(Some((Bytes::from(text), at)))
            }
            // A mark of `limit::Limit`, which drops every binary message of the relay: a message above the limit. It holds
            // an event that the record does not keep, and the others of the answer come after it.
            Some(Ok(Message::Binary(_))) => {
                let mark = socket.ws.get_mut().mark();
                if let Some(Mark::Head { head, .. }) = &mark {
                    self.deliver(Some(head), at, deadline).await;
                }
                let (is_new, bytes) = match mark {
                    Some(Mark::Head { bytes, .. }) => (true, bytes),
                    Some(Mark::Tail { bytes }) => (false, bytes),
                    Some(Mark::Large { .. }) | None => return Err(Read::Limit),
                };
                self.read_bytes(s.as_deref_mut(), bytes);
                if is_new {
                    // One for each event that was asked: a relay cannot hold the socket with them.
                    let past = s.as_deref().and_then(|s| s.past.checked_sub(1));
                    let (Some(s), Some(past)) = (s, past) else {
                        return Err(Read::Limit);
                    };
                    s.past = past;
                    s.rejects("too_large");
                }
                self.unheard = None;
                *deadline = self.deadline();
                Ok(None)
            }
            Some(Err(tungstenite::Error::Capacity(CapacityError::MessageTooLong { .. }))) => {
                Err(Read::Limit)
            }
            Some(Ok(Message::Pong(_))) => {
                self.deliver(None, at, deadline).await;
                Ok(None)
            }
            // The WebSocket layer answers a ping.
            Some(Ok(Message::Ping(_) | Message::Frame(_))) => Ok(None),
            None | Some(Ok(Message::Close(_)) | Err(_)) => Err(Read::Closed),
        }
    }

    /// Bytes of a message that the socket read, also of one that is dropped. What comes while nothing runs is of no
    /// reading.
    fn read_bytes(&self, s: Option<&mut Running>, bytes: u64) {
        self.ctx
            .note(|s| s.served_today = s.served_today.saturating_add(bytes));
        if let Some(s) = s {
            s.read(bytes);
        }
    }

    /// The socket stays for the next request; what the answer of the last one did not read of its takes goes back
    /// to the budget.
    fn keep(&mut self, mut socket: Socket) {
        socket.ws.get_mut().settle();
        socket.answered();
        self.socket = Some(socket);
    }

    /// The first take of a request from the bandwidth budget: `bytes`, at most the budget size, waited for in the queue
    /// of the budget. `Some(None)`: no budget. `None`: `stop`.
    async fn budget(&mut self, bytes: u64) -> Option<Option<Take>> {
        let Some(bandwidth) = self.ctx.shared.bandwidth.clone() else {
            return Some(None);
        };
        tokio::select! {
            biased;
            () = stop_signal(&mut self.stopped) => None,
            take = bandwidth.take(bytes) => Some(Some(take)),
        }
    }

    /// The `CLOSE` of `sub` when the relay holds it open; a send that fails drops the socket. After `stop` the socket
    /// closes with no `CLOSE`.
    async fn unsubscribe(&mut self, sub: &Sub) {
        if !sub.open || self.stopping() {
            return;
        }
        if let Some(mut socket) = self.socket.take() {
            let close = ClientMsg::Close {
                sub: sub.id.clone(),
            };
            if write(&mut socket, Message::text(close.encode()))
                .await
                .is_ok()
            {
                self.socket = Some(socket);
            }
        }
    }

    /// The socket for the next question, dialled when there is none. A dial can wait long, so the room of the question goes
    /// back meanwhile and is taken again.
    async fn open(&mut self, reserve: &mut Option<Permit>) -> Result<Socket, Answer> {
        if let Some(socket) = self.socket.take() {
            return Ok(socket);
        }
        // The socket that was logged in is gone, and a new one reads without a login.
        if self.nip42.may_be_in() {
            return Err(Answer::Halt(Reason::ConnectionLost));
        }
        let held = reserve.take().map(|p| p.bytes());
        self.credit(&None);
        let socket = self.dial().await?;
        let Some(bytes) = held else {
            return Ok(socket);
        };
        match self
            .reserve(usize::try_from(bytes).unwrap_or(usize::MAX))
            .await
        {
            Ok(permit) => {
                *reserve = Some(permit);
                self.credit(reserve);
                Ok(socket)
            }
            Err(reason) => {
                self.keep(socket);
                Err(Answer::Halt(reason))
            }
        }
    }

    /// Only `open` dials. The larger of the two message limits is for tungstenite: `Limit` reads with that of an event until
    /// a list is asked for.
    async fn dial(&mut self) -> Result<Socket, Answer> {
        let s = &self.ctx.shared;
        let most = s.limits.message_max.max(s.limits.neg_message_max);
        let Some(dialled) = self.ctx.dial(Kind::Other, most, &mut self.stopped).await else {
            return Err(Answer::Halt(Reason::Stopped));
        };
        let failed = match dialled {
            Ok(mut open) => {
                let limit = open.socket.ws.get_mut();
                limit.set_max(s.limits.message_max);
                if let Some(bandwidth) = &s.bandwidth {
                    limit.gate(bandwidth.clone());
                }
                self.ctx.dialled(None);
                self.nip42 = Nip42::default();
                self.stood = false;
                return Ok(open.socket);
            }
            Err(failed) => failed,
        };
        let reason = match failed.reason {
            DialError::Paused(_) => return Err(Answer::Halt(Reason::Paused)),
            DialError::Http(status) => Reason::Http(status),
            _ => Reason::ConnectionLost,
        };
        if !self.ctx.refused_dial(&failed).await {
            tracing::debug!(relay_id = self.ctx.relay.0, reason = %failed, "history dial failed");
            self.ctx.dialled(Some(failed.reason));
        }
        // Nothing of ours is a fault of the relay.
        Err(Answer::Halt(match self.ctx.own.fault() {
            Some(_) => Reason::Paused,
            None => reason,
        }))
    }

    /// The room that the actor holds now (`Status::credit_bytes`).
    fn credit(&self, reserve: &Option<Permit>) {
        let held = reserve.as_ref().map_or(0, Permit::bytes);
        self.ctx.note(|s| s.credit_bytes = held);
    }

    /// The history socket closes; its place in the per-address table returns when it drops.
    async fn close(&mut self) {
        if let Some(mut socket) = self.socket.take() {
            let _ = tokio::time::timeout(GOODBYE_WAIT, socket.ws.close(None)).await;
        }
    }
}

impl<R> Ctx<R> {
    fn silence(&self) {
        self.note(|s| s.silence_closes = s.silence_closes.saturating_add(1));
    }

    /// The room of a message of `len` bytes out of that of its question, which needs no credit: an answer in flight is read
    /// at credit 0 too. A message that the rest does not cover gives the rest back and waits for all of its size.
    async fn carve(&self, reserve: &mut Option<Permit>, len: usize) -> Carved {
        let bytes = u64::try_from(len).unwrap_or(u64::MAX);
        if let Some(permit) = reserve.as_mut().and_then(|r| r.split(bytes)) {
            return Carved::Permit(permit);
        }
        drop(reserve.take());
        self.take(bytes).await
    }

    /// `bytes` of the history pool, waited for until the credit is 0; a fall of the credit wakes the wait.
    async fn take(&self, bytes: u64) -> Carved {
        let spent = || self.pool.credit().get() == 0;
        std::future::poll_fn(|cx| {
            if spent() {
                return Poll::Ready(Carved::NoCredit);
            }
            match self.pool.poll_take(PoolKind::History, bytes, cx) {
                // A fall between the read above and `poll_take` woke no one: this waker was not in the list yet.
                Poll::Pending if spent() => Poll::Ready(Carved::NoCredit),
                p => p.map(|p| p.map_or(Carved::TooLarge, Carved::Permit)),
            }
        })
        .await
    }
}

/// The socket waited for the budget since `starved` was read from it, or waits now.
fn starving(socket: &Socket, starved: u64) -> bool {
    let now = socket.ws.get_ref().starved();
    now != starved || now % 2 == 1
}
