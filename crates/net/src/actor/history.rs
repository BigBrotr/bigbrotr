//! The history queue of one actor (docs/spec/collect.md#req-walk, rule 5): one history socket per relay, one
//! subscription at a time on it, the windows and body fetches in turn, at most one request in flight. A window is
//! read by the paged REQ walk (`crate::walk`), with its spot checks; a body fetch asks ids, 500 per filter. Every
//! request waits for room under the ceiling of its host (rule 6) and goes out only with the permit for its answer
//! (rule 7, docs/spec/flow.md#permits); every message read holds a history permit, and a dial of the history socket
//! holds none (`open`). Under a bandwidth budget
//! (`Shared::bandwidth`) a request goes out only with its first take, the bytes its permit reserves, and the socket
//! reads no byte past its takes (docs/spec/flow.md#governor, "Bandwidth"). A window of a NIP-77 relay is reconciled
//! instead (`sync`). The class probe runs in the same queue (`probe`). With `Shared::auth`, a window that the relay
//! refused for AUTH gets the one `AUTH` of the socket, and after its `OK true` one more walk as a new session with
//! `access = auth` (`window`).

mod probe;
mod sync;

use std::collections::{HashMap, HashSet, VecDeque};
use std::mem::Discriminant;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::task::Poll;
use std::time::Duration;

use bigbrotr_core::permit::{Permit, PoolKind};
use bigbrotr_core::refusal::{Closed, Pause};
use bigbrotr_core::session::Status;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::verify::{Admitted, Reject};
use bigbrotr_core::{Access, EventId, Method, Received, SessionId, Window};
use bytes::Bytes;
use futures_util::StreamExt;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::{self, Message, error::CapacityError};

use super::{
    CheckedId, Control, Cost, Ctx, Deliveries, Fit, GOODBYE_WAIT, HistoryAsks, IdOutcome, LocalSet,
    Missed, Note, Report, Retry, Running, delivery, report_ends, stop_signal, write,
};
use crate::addr::{Kind, Reach, RequestSlot, Table};
use crate::auth::{self, Nip42};
use crate::bandwidth::Take;
use crate::dial::{DialError, Resolve, Socket};
use crate::limit::Mark;
use crate::msg::{ClientMsg, Filter, RelayMsg};
use crate::proof::Seen;
use crate::refused;
use crate::walk::{Broke, CheckResult, EVENT_BYTES_START, Fate, PAGE_START, Rejects, Step, Walk};

/// The history socket closes after this long without work (docs/spec/collect.md#limits).
const IDLE: Duration = Duration::from_secs(600);
/// The most time that a relay takes for one answer, without our own waits (start value): each event of it starts the 30 s
/// of silence again, so one that sends live events and no `EOSE` would hold a place of history for as long as it likes
/// (docs/spec/collect.md#req-walk, rule 8).
const ANSWER_TIME: Duration = Duration::from_secs(600);
/// The frame limit of a relay until the probe measures it (#583): the strfry frame, the largest the spec allows.
const FRAME_START: usize = 500_000;

/// One item of the queue.
pub(super) enum Work {
    Window {
        w: Window,
        session: SessionId,
        /// `None`: what history asks the relay now, by the `note`.
        kinds: Option<HistoryAsks>,
        note: Option<Note>,
        /// Of a revisit (`Handle::recent`): the walk asks no page after so many answers with `EOSE`.
        pages: Option<u64>,
    },
    /// The relay's `COUNT` of a window (`Handle::count`).
    Count {
        w: Window,
        reply: oneshot::Sender<Option<u64>>,
    },
    /// A window of a NIP-77 relay.
    Sync {
        w: Window,
        session: SessionId,
        local: LocalSet,
        note: Option<Note>,
    },
    Fetch {
        ids: Vec<EventId>,
        session: SessionId,
    },
    Probe {
        ids: Vec<EventId>,
        reply: oneshot::Sender<crate::probe::Probed>,
    },
    /// `Handle::forget`.
    Forget { revisit: bool },
}

/// The answer of collect to a `Report::Checkpoint`.
pub(super) struct Check {
    pub(super) session: SessionId,
    pub(super) ids: Vec<EventId>,
}

pub(super) struct History<R> {
    ctx: Ctx<R>,
    queue: mpsc::UnboundedReceiver<Work>,
    checks: mpsc::UnboundedReceiver<Check>,
    targets: mpsc::UnboundedReceiver<Check>,
    stopped: watch::Receiver<Option<super::Stop>>,
    /// The hold of collect (`Handle::hold_history`): no request goes out while it holds.
    control: watch::Receiver<Control>,
    socket: Option<Socket>,
    /// The number of the last subscription id. Each request goes out on an id that no request before it left open
    /// (`Sub`): a relay can still send an `EVENT` of a subscription after its `EOSE`, or a `CLOSED` in answer to its
    /// `CLOSE`, and such a frame must not count for the next request.
    subs: u64,
    /// The largest negentropy frame of the client, in bytes before hex (docs/spec/collect.md#class): halved, down to
    /// `neg::FRAME_MIN`, by a close or a `NOTICE` that refuses nothing right after one of our NIP-77 frames.
    frame_limit: usize,
    /// The reservation of the running NIP-77 session for the answers of its samples, until its spot checks take it
    /// (`sync`).
    samples: Standing,
    /// What the last NIP-77 session of history, and the last revisit, left when it was stopped (`sync::Course`).
    courses: [Option<sync::Course>; 2],
    /// Collect did not know the NIP-77 session that runs: it holds no ids of it for a next one.
    unanswered: bool,
    /// What the history socket received in the bucket that runs (`Report::Delivered`), shared with `report_ends`.
    delivered: Arc<watch::Sender<Deliveries>>,
    /// The NIP-42 state of the history socket: new with each dial.
    nip42: Nip42,
    /// The messages read while no session of the socket ran (`authenticate`, `next`): the next one counts them.
    held: Cost,
    /// The history socket is one that the work in hand found open, and no request of the work went out on it.
    stood: bool,
    /// The request that went out last, while the relay can have closed such a socket before it: until its first frame.
    unheard: Option<Request>,
    /// What a page of a walk reserves for each event: the mean size of those of the last page that had one, and a quarter
    /// more, at least `EVENT_BYTES_START` (docs/spec/flow.md#permits, item 3).
    event_bytes: usize,
    /// The events of the page that credit 0 cut last, with the one that did not fit, until a page comes whole: the next walk
    /// starts with a page of so many (docs/spec/collect.md#page).
    came: Option<usize>,
    /// The events of the largest answer to a question without ids.
    largest: usize,
    /// The last answer that the relay broke off, until its answers come whole for some time, by the kind of the walk: each goes on
    /// from where the last one of its own kind stopped, so a second that breaks off in the one says nothing in the other.
    broke: HashMap<Option<Discriminant<Note>>, Broke>,
    /// The time that the relay took for the answer that is read now, without our own waits (`read`).
    waited: Duration,
}

/// One request of the history socket (`History::send`).
struct Request {
    text: String,
    method: Method,
    /// A `COUNT` or a `NEG-OPEN`: the NIP-77 message limit holds from it on, and at credit 0 it does not go out.
    neg: bool,
}

/// The history subscription of a walk, a fetch or a probe step: its id, whether a request went out on it, and
/// whether the relay holds it open. Each request goes out on an id of its own, after the `CLOSE` of the one before
/// when the relay holds that open (docs/spec/collect.md#req-walk, rule 5): NIP-01 lets the relay push new events that
/// match the open filter until it reads that `CLOSE`, and they are then frames of an earlier subscription, not events
/// of the next request.
struct Sub {
    id: String,
    used: bool,
    open: bool,
}

/// The body requests of one session: their counts, and their subscription.
struct Bodies {
    r: Running,
    sub: Sub,
    /// The `created_at` of each id that came of the last call of `History::bodies`, those of a kind at `skip` too.
    came: Vec<u64>,
}

/// How a call of `History::bodies` ended.
struct Asked {
    of: Missed,
    /// What stopped it; `None`: every request had its answer.
    end: Option<Status>,
}

/// A history permit that a session holds beside the reservation of its request; `bytes` is 0 when it needs none. A
/// session that waits for the pool holds nothing of it (`Ctx::take`), so `permit` is gone while it waits, and while
/// the history socket dials.
#[derive(Default)]
struct Standing {
    bytes: u64,
    permit: Option<Permit>,
}

/// One read of the history socket (`History::read`).
enum Read {
    /// A text frame, the permit of its bytes, and the time it came in Unix milliseconds.
    Text(Bytes, Permit, i64),
    /// No frame before the deadline.
    Silent,
    /// The relay closed the socket, or it failed.
    Closed,
    /// A message above the limit, or one larger than the whole history pool.
    Limit,
    /// At credit 0 the rest of the reservation does not cover the message.
    NoCredit,
    Stopped,
    /// The relay had closed the socket before the request, which did not go out again: why (`History::again`).
    Unsent(Answer),
}

/// How one request ended.
enum Answer {
    /// `EOSE`, or the end of `Running::within`: the subscription stays open on the relay until its `CLOSE`.
    Eose,
    /// `CLOSED`, with the relay's text: the relay ended the subscription.
    Closed(String),
    /// No answer: silence, the socket ended, a message above the limit, or `stop`. The socket is gone.
    Lost,
    /// The request did not go out: the dial or the send failed. The socket is gone.
    Unsent,
    /// The 1% rule (docs/spec/collect.md#verification). The socket is gone.
    Violation,
    /// The relay refused the request or the history socket: the host pause began (`Ctx::refused`). `open`: the
    /// subscription stays open on the relay, after a refused `NOTICE`; a `CLOSED` or a refused dial leaves none.
    Refused { open: bool },
    /// The pause of the host began before the request went out: nothing was sent.
    Paused,
    /// At credit 0 a message came that the rest of the reservation does not cover: it is dropped, and the request
    /// ends there. The socket drops with it: the rest of the answer would come before the answer of the next request
    /// on it.
    Budget,
    /// No permit for the request at credit 0 (`History::reserve`), also the permits that the dial of the history
    /// socket gave back (`History::open`), or no reservation when its slot came at credit 0 (`History::exchange`):
    /// nothing was sent, and the socket, when open, stays for the next request.
    NoPermit,
}

/// What came of the ids of one spot check (`Report::Checked`).
#[derive(Default)]
struct Outcomes(Vec<CheckedId>);

impl Outcomes {
    /// `ids`, asked last at `asked_ms`, came to `outcome`.
    fn add(&mut self, ids: impl IntoIterator<Item = EventId>, outcome: IdOutcome, asked_ms: i64) {
        self.0.extend(ids.into_iter().map(|id| CheckedId {
            id,
            outcome,
            asked_ms,
        }));
    }

    /// `ids`, asked once at `asked_ms` in a request that went out, served the ids `served` and ended with `answer`.
    fn once(&mut self, ids: &[EventId], served: &HashSet<EventId>, answer: &Answer, asked_ms: i64) {
        let (came, left): (Vec<EventId>, _) = ids.iter().partition(|id| served.contains(id));
        self.add(came, IdOutcome::Served, asked_ms);
        let outcome = match answer {
            Answer::Eose => IdOutcome::NotServed,
            _ => IdOutcome::NotCheckable,
        };
        self.add(left, outcome, asked_ms);
    }

    fn served(&self) -> bool {
        self.0.iter().any(|c| c.outcome == IdOutcome::Served)
    }
}

/// What `mark` costs `s` when its request reads past the message (`Running::past`): each message takes one of them
/// with its first mark, and its end takes none. `None`: the message ends the request.
fn past(s: &mut Running, mark: Option<&Mark>) -> Option<Cost> {
    match mark? {
        Mark::Head { bytes, .. } => {
            s.past = s.past.checked_sub(1)?;
            if let Some(lost) = &mut s.lost {
                lost.add(None);
                s.message_limit = true;
            }
            Some(Cost::dropped(1, *bytes))
        }
        // Its first mark ended no request, so this one ends none.
        Mark::Tail { bytes } => Some(Cost::dropped(0, *bytes)),
        Mark::Large { .. } => None,
    }
}

/// The permit of one message read, out of `Ctx::carve`, or of a take (`Ctx::take`). No history wait for room outlasts
/// the credit: when the governor removes it, a history session closes `no_credit` at the point reached
/// (docs/spec/collect.md#scheduler, "Budget").
enum Carved {
    Permit(Permit),
    /// Larger than the whole history pool: it can never be held, like a message above the limit.
    TooLarge,
    /// Credit 0, with no reservation that covers the bytes.
    NoCredit,
}

impl Answer {
    /// Whether the subscription is open on the relay after this answer, so that its end needs a `CLOSE`. `None`:
    /// the request did not go out, and the subscription is as it was.
    fn open(&self) -> Option<bool> {
        match self {
            Self::Paused | Self::NoPermit => None,
            Self::Eose | Self::Refused { open: true } => Some(true),
            Self::Closed(_)
            | Self::Budget
            | Self::Lost
            | Self::Unsent
            | Self::Violation
            | Self::Refused { open: false } => Some(false),
        }
    }
}

/// One walk that reached its end, before the end of its session.
struct Walked {
    s: Running,
    status: Status,
    ended: i64,
}

/// What the `AUTH` of the history socket gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Authenticated {
    /// `OK true`.
    Yes,
    /// It did not go out: the clock of the host is wrong (`auth::Identity`).
    Unsigned,
    /// `stop` or credit 0 came before its `OK` was read.
    Unread,
    No,
}

impl<R: Resolve + Send + Sync + 'static> History<R> {
    pub(super) fn new(
        ctx: Ctx<R>,
        queue: mpsc::UnboundedReceiver<Work>,
        (checks, targets): (
            mpsc::UnboundedReceiver<Check>,
            mpsc::UnboundedReceiver<Check>,
        ),
        stopped: watch::Receiver<Option<super::Stop>>,
        control: watch::Receiver<Control>,
    ) -> Self {
        Self {
            ctx,
            queue,
            checks,
            targets,
            stopped,
            control,
            socket: None,
            subs: 0,
            frame_limit: FRAME_START,
            samples: Standing::default(),
            courses: [None, None],
            unanswered: false,
            delivered: Arc::default(),
            nip42: Nip42::default(),
            held: Cost::default(),
            stood: false,
            unheard: None,
            event_bytes: EVENT_BYTES_START,
            came: None,
            largest: 0,
            broke: HashMap::new(),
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
                Work::Window {
                    w,
                    session,
                    kinds,
                    note,
                    pages,
                } => self.window(w, session, kinds, (note, pages)).await,
                Work::Count { w, reply } => self.count_of(w, reply).await,
                Work::Sync {
                    w,
                    session,
                    local,
                    note,
                } => self.sync(w, session, local, note).await,
                Work::Fetch { ids, session } => self.fetch(ids, session).await,
                Work::Probe { ids, reply } => self.probe(&ids, reply).await,
                Work::Forget { revisit } => self.courses[usize::from(revisit)] = None,
            }
            // Here, for every work and however it ended: the next one reads anonymously, and has an `AUTH` of its own
            // also after one that the relay did not take.
            if self.nip42.sent() {
                self.leave_auth().await;
            }
            // Between two items the actor holds no history permit, and collect has the deliveries of the item.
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
    /// `Report::Delivered`. The wait for room in the channel of collect is our own brake, not silence of the relay:
    /// it moves `deadline` (docs/spec/collect.md#req-walk, rule 7).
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

    /// One window of the scheduler, walked anonymously (`walk`). When the relay refused it for AUTH
    /// (docs/spec/collect.md#auth), with `Shared::auth` and a challenge of the relay on the socket, the socket sends its
    /// one `AUTH`, and after its `OK true` the window is walked once more from its top, as a new session with the next
    /// id and `access = auth`: the refused session covers nothing, so its pages before the refusal count for no
    /// session. No other `AUTH` and no other walk follow, whatever the second walk ends with. The walks of a revisit ask
    /// no page after `pages` requests together.
    async fn window(
        &mut self,
        w: Window,
        session: SessionId,
        kinds: Option<HistoryAsks>,
        (note, pages): (Option<Note>, Option<u64>),
    ) {
        let own = kinds.clone();
        let mut first = self.walk(w, (session, None), own, (note, pages)).await;
        let left = pages.map(|pages| pages.saturating_sub(first.s.cost.pages));
        if first.status == Status::RefusedAuth {
            first.s.retry = self.retry().await;
        }
        let retry = first.s.retry;
        self.ctx.end(first.s, first.status, first.ended).await;
        if let Some(Retry::Auth(next)) = retry {
            let as_auth = (next, Some(session));
            let second = self.walk(w, as_auth, kinds, (note, left)).await;
            self.ctx.end(second.s, second.status, second.ended).await;
        }
    }

    /// Whether the window that the relay refused for AUTH is asked again: after the `AUTH` of the socket, or by a later
    /// session.
    async fn retry(&mut self) -> Option<Retry> {
        match self.authenticate().await {
            _ if self.stopping() => Some(Retry::Unread),
            Authenticated::Yes => Some(Retry::Auth(self.ctx.shared.ids.next().await)),
            Authenticated::Unsigned => Some(Retry::Clock),
            Authenticated::Unread => Some(Retry::Unread),
            Authenticated::No => None,
        }
    }

    /// The socket that sent an `AUTH` closes: the next request reads anonymously on a new one.
    async fn leave_auth(&mut self) {
        self.close().await;
        self.nip42 = Nip42::default();
    }

    /// The one `AUTH` of the history socket, which the walk that the relay refused for AUTH left open: with
    /// `Shared::auth` and a challenge of the relay on the socket. Whether the relay accepted it with `OK true` within
    /// `auth::OK_WAIT`; every other frame is read past, and does not move that time. `OK false`, silence or the
    /// end of the socket: no.
    async fn authenticate(&mut self) -> Authenticated {
        let Some(identity) = self.ctx.shared.auth.as_ref() else {
            return Authenticated::No;
        };
        let Some(signer) = identity.signer() else {
            return if self.nip42.can_answer() {
                self.ctx.own.unsigned();
                Authenticated::Unsigned
            } else {
                Authenticated::No
            };
        };
        let Some(mut socket) = self.socket.take() else {
            return Authenticated::No;
        };
        let now_ms = self.ctx.shared.clock.unix_ms();
        let Some(frame) = self.nip42.answer(signer, &self.ctx.url, now_ms) else {
            self.keep(socket);
            return Authenticated::No;
        };
        if write(&mut socket, Message::text(frame)).await.is_err() {
            return Authenticated::No;
        }
        let mut deadline = self.ctx.shared.clock.now() + auth::OK_WAIT;
        while self.nip42.waits() {
            match self.read(&mut socket, None, &mut None, &mut deadline).await {
                Read::Text(..) => {}
                Read::Silent => break,
                Read::NoCredit | Read::Stopped => return Authenticated::Unread,
                Read::Closed | Read::Limit | Read::Unsent(_) => return Authenticated::No,
            }
        }
        self.keep(socket);
        if self.nip42.accepted() {
            Authenticated::Yes
        } else {
            Authenticated::No
        }
    }

    /// One walk of window `w`: its session opens, and the walk reads it page by page with its spot checks. The caller
    /// ends the session with the status and the written window of the walk (docs/spec/collect.md#sessions); the asked
    /// window is in the filter. `retries`: the anonymous session that the relay refused before the `AUTH` of this
    /// socket; `None` walks anonymously. `most`: the requests with an `EOSE` after which no page of a revisit goes
    /// out, as at credit 0; the row then asks no more than it covers.
    async fn walk(
        &mut self,
        w: Window,
        (session, retries): (SessionId, Option<SessionId>),
        kinds: Option<HistoryAsks>,
        (note, most): (Option<Note>, Option<u64>),
    ) -> Walked {
        // A short list of the kept kinds of history is asked by name (docs/spec/config.md#filters), and so are the
        // known kinds on a relay that refuses a filter with none (docs/spec/collect.md#class). A relay that ignores
        // `kinds` sends the others all the same: admission counts those of a kind at `skip` (rule 2), and a kept
        // ephemeral kind, which history does not list, is a copy (`Walk::on_page`).
        let asks = kinds.unwrap_or_else(|| match note {
            Some(Note::Present) => self.ctx.history.present(),
            _ => self.ctx.history.now(),
        });
        // A walk of a few kinds claims no window, so it needs no spot check.
        let claims = !matches!(note, Some(Note::Joined(_)));
        let kinds = asks.kinds();
        let mut s = self
            .open_window(w, (session, retries), Method::Req, asks, (note, None))
            .await;
        let (page, page_max) = (self.ctx.page.load(Ordering::Relaxed), self.ctx.page_max());
        let mut walk = Walk::new(
            w,
            kinds.map(|k| k.to_vec()),
            self.ctx.at_most(page.min(page_max)),
        );
        if self.ctx.status.borrow().page.is_none() {
            walk = walk.up_to(self.ctx.at_most(page_max));
        }
        let fits = match self.event_bytes > EVENT_BYTES_START {
            true => self.page_room() / self.event_bytes,
            false => usize::MAX,
        };
        walk = walk.starts_at(self.came.unwrap_or(usize::MAX).min(fits));
        let kind = note.as_ref().map(std::mem::discriminant);
        walk = walk
            .knows(self.seen())
            .after(self.broke.get(&kind).copied());
        if most.is_none() {
            walk = walk.by_month();
        }
        let mut sub = self.sub();
        // The reservation of the last page. What its answer did not use is held to the next request of the walk: a
        // spot check reads its answer from it (docs/spec/flow.md#permits, item 3).
        let mut reserve = None;
        let mut cuts = false;
        let outcome = loop {
            match walk.next() {
                Step::Done(outcome) => break outcome,
                Step::Request(filter) => {
                    if self.paused() {
                        // A host pause that stops the next request is a refusal (docs/spec/collect.md#backoff).
                        walk.on_refused();
                        continue;
                    }
                    let cut = most.is_some_and(|pages| s.cost.pages >= pages);
                    if cut {
                        walk.on_no_credit();
                        cuts = true;
                        continue;
                    }
                    if self.ctx.pool.credit().get() == 0 {
                        walk.on_no_credit();
                        continue;
                    }
                    drop(reserve.take());
                    let need = self.page_bytes(filter.limit);
                    // A larger page does not wait: its room never comes under a low credit, and the walks beside it take each
                    // part of the room that comes free.
                    if !self.fits(need) && walk.on_no_room() {
                        continue;
                    }
                    match self.reserve(need).await {
                        Ok(permit) => reserve = Some(permit),
                        // The credit fell to 0 while the page waited for room.
                        Err(Answer::NoPermit) => {
                            walk.on_no_credit();
                            continue;
                        }
                        // `stop`.
                        Err(_) => {
                            walk.on_unsent();
                            continue;
                        }
                    }
                    let (before, mut events) = (s.cost.bytes, 0);
                    s.past = filter.limit;
                    s.lost = Some(Rejects::of(filter.since, filter.until));
                    let answer = self
                        .ask(
                            |sub| ClientMsg::ReqPage { sub, filter },
                            &mut sub,
                            &mut s,
                            &mut reserve,
                            |copy| {
                                events += 1;
                                match copy {
                                    Ok(copy) => {
                                        let e = copy.event();
                                        walk.on_page(&[(e.id, e.created_at, e.kind)], false)
                                            .pop()
                                            .unwrap_or(Fate::Out)
                                    }
                                    Err(Reject::Skipped { id, created_at }) => {
                                        walk.on_skipped(id, created_at)
                                    }
                                    // `Running::lost` has it.
                                    Err(_) => Fate::Out,
                                }
                            },
                        )
                        .await;
                    s.past = 0;
                    walk.on_rejected(s.lost.take().unwrap_or_default());
                    let bytes = s.cost.bytes.saturating_sub(before);
                    match answer {
                        Answer::Eose => {
                            if events > 0 {
                                self.measured(events, bytes);
                                self.came = None;
                            }
                            let _ = walk.on_page(&[], true);
                        }
                        Answer::Closed(text) => walk.on_closed(Closed::parse(&text)),
                        Answer::Lost if !self.is_ours() => walk.on_break(),
                        Answer::Lost | Answer::Unsent => walk.on_unsent(),
                        Answer::Violation => walk.on_violation(),
                        // The next request cannot go out: the walk ends `refused` at the point reached.
                        Answer::Refused { open: true } => walk.on_notice(),
                        Answer::Refused { open: false } | Answer::Paused => walk.on_refused(),
                        // Credit 0, and the page is larger than its reservation: what came of it counts in no page. The
                        // next walk asks that and the event that did not fit, with a reservation of their size, so it gets
                        // below that event.
                        Answer::Budget => {
                            self.measured(events + 1, bytes);
                            self.came = Some(events + 1);
                            walk.on_no_credit();
                        }
                        // The reservation did not come back after the dial.
                        Answer::NoPermit => walk.on_no_credit(),
                    }
                }
                Step::Check { .. } if !claims => walk.on_check(CheckResult::Passed),
                Step::Check { stretch, saturated } => {
                    self.credit(&reserve);
                    self.ctx
                        .report(Report::Checkpoint {
                            session,
                            stretch,
                            saturated,
                        })
                        .await;
                    let Some(ids) = self.answer(session).await else {
                        walk.on_unsent();
                        continue;
                    };
                    self.check(&ids, &mut sub, &mut s, &mut reserve, &mut walk)
                        .await;
                }
            }
        };
        drop(reserve);
        self.credit(&None);
        let ended = self.ctx.shared.clock.unix_ms();
        self.unsubscribe(&sub).await;
        // A walk that `stop` ended says nothing of the page that was out. A cut that is kept stays until a probe: a walk
        // finds a lower one again, and a relay that leaves events out of its answers would lower it with each walk.
        let kept = self.ctx.status.borrow().page.is_some();
        match outcome.broke {
            Some(broke) => self.broke.insert(kind, broke),
            None => self.broke.remove(&kind),
        };
        if !self.stopping() && !kept {
            self.ctx.page.store(outcome.page, Ordering::Relaxed);
            if let Some(cut) = outcome.cut {
                let cut = u32::try_from(cut).unwrap_or(u32::MAX);
                self.ctx.note(|s| s.page = Some(cut));
            }
        }
        if claims {
            self.saw(outcome.seen);
            (s.window, s.unclaimed) = (outcome.window, outcome.unclaimed);
        } else {
            // Also past a place that keeps nothing: the next one goes on from there.
            s.read = Some(outcome.unclaimed.unwrap_or(outcome.window).t_from);
        }
        if outcome.whole {
            s.fit = Fit::Whole;
        }
        s.saturated = outcome.saturated;
        s.filter.since = Some(outcome.asked.t_from);
        if claims && cuts && outcome.status == Status::NoCredit && !outcome.window.is_empty() {
            s.filter.since = Some(outcome.window.t_from);
        }
        Walked {
            s,
            status: outcome.status,
            ended,
        }
    }

    /// What the relay was seen to do with questions without ids.
    fn seen(&self) -> Seen {
        let answers = self.ctx.answers();
        let status = self.ctx.status.borrow();
        // Where it cuts its answers is the number of its largest ones.
        let cut = status.page.and_then(|n| usize::try_from(n).ok());
        Seen {
            largest: answers.then_some(self.largest.max(cut.unwrap_or(0))),
            leaves_out: status.leaves_out_ms.is_some(),
        }
    }

    /// After an answer to one, or a walk.
    fn saw(&mut self, seen: Seen) {
        if let Some(largest) = seen.largest {
            self.largest = largest;
            self.ctx.gave_event();
        }
        if seen.leaves_out && self.ctx.status.borrow().leaves_out_ms.is_none() {
            let now = self.ctx.shared.clock.unix_ms();
            self.ctx.note(|s| s.leaves_out_ms = Some(now));
        }
    }

    /// The session of the history window `w` opens (docs/spec/collect.md#sessions), with `access = auth` when it
    /// `retries` a refused one, and its `note`. The asked window is in its filter, where `since` and `until`
    /// are both included: `[t_from, t_to)` ends at `t_to` − 1, with the kinds of `asks`, which its row notes. Its own
    /// window covers nothing until its end writes one.
    pub(super) async fn open_window(
        &mut self,
        w: Window,
        (session, retries): (SessionId, Option<SessionId>),
        method: Method,
        asks: HistoryAsks,
        (note, resumes): (Option<Note>, Option<i64>),
    ) -> Running {
        // A walk of a few kinds asks no window of the relay, and a row with no `until` says so to every reader.
        let is_window = !matches!(note, Some(Note::Joined(_)));
        let asked = Filter {
            kinds: asks.kinds(),
            since: Some(w.t_from),
            until: is_window.then_some(w.t_to.saturating_sub(1)),
            limit: None,
        };
        let at = self.ctx.shared.clock.unix_ms();
        let access = match retries {
            Some(_) => Access::Auth,
            None => Access::Anon,
        };
        let mut s = self.ctx.running(session, access, method, asked, at);
        (s.kinds, s.listed) = (asks.kinds, asks.listed);
        s.retries = retries;
        s.note = note;
        s.resumes = resumes;
        s.asked = Some(false);
        s.cost = std::mem::take(&mut self.held);
        s.window = Window {
            t_from: w.t_to,
            t_to: w.t_to,
        };
        self.ctx.report(self.ctx.open_row(&s)).await;
        s
    }

    /// What a page of `events` reserves: the size that events have at the relay, but no more than `page_room` for what is
    /// above the start value (docs/spec/flow.md#permits, item 3).
    fn page_bytes(&self, events: usize) -> usize {
        let measured = events.saturating_mul(self.event_bytes);
        let least = events.saturating_mul(EVENT_BYTES_START);
        measured.min(self.page_room()).max(least)
    }

    /// The most that one page reserves for events above the start value: 1/20 of the pool, the first step of the credit
    /// (docs/spec/flow.md#governor), as a part of the traffic quota can end within that step. The first page of a relay and
    /// any two messages fit in it all the same.
    fn page_room(&self) -> usize {
        let part = self.ctx.pool.size(PoolKind::History) / 20;
        usize::try_from(part)
            .unwrap_or(usize::MAX)
            .max(PAGE_START.saturating_mul(EVENT_BYTES_START))
            .max(self.ctx.shared.limits.message_max.saturating_mul(2))
    }

    /// A page brought `events` in `bytes`, one that was cut with the event that did not fit. The quarter is for a next page
    /// with somewhat larger events (start value): with the mean alone each second page would not fit.
    fn measured(&mut self, events: usize, bytes: u64) {
        let mean = usize::try_from(bytes)
            .unwrap_or(usize::MAX)
            .div_ceil(events);
        self.event_bytes = mean.saturating_add(mean / 4).max(EVENT_BYTES_START);
    }

    /// The spot check of a stretch: `ids` and the targets that collect named with them (`Handle::targets`) asked once by
    /// id on the walk's subscription, then its result goes to the walk, and what came of each id to collect
    /// (`Report::Checked`, `Report::Targets`). A stretch with one of either not asked is not claimed. Each request reads
    /// its answer from what is left of the reservation of the walk, or from a permit of its own (`can_check`).
    async fn check(
        &mut self,
        ids: &[EventId],
        sub: &mut Sub,
        s: &mut Running,
        reserve: &mut Option<Permit>,
        walk: &mut Walk,
    ) {
        let targets = self.named(s.id);
        let mut outcomes = Outcomes::default();
        let mut stopped = None;
        for chunk in [ids, &targets].concat().chunks(self.ctx.ids_per_request()) {
            let (answer, served) = match self.can_check(chunk.len(), sub, s, reserve).await {
                Ok(()) => self.by_ids(chunk.to_vec(), sub, s, reserve).await,
                Err(answer) => (answer, None),
            };
            if let Some(served) = served {
                outcomes.once(chunk, &served, &answer, s.sent_ms);
            }
            match answer {
                // An id that got no answer is not checkable, neither served nor not served: a relay that never answers a
                // question by ids would else be asked its pages for ever.
                Answer::Eose | Answer::Closed(_) => {}
                Answer::Lost if !self.is_ours() => {}
                answer => {
                    stopped = Some(answer);
                    break;
                }
            }
        }
        let of = outcomes.0.extract_if(.., |c| targets.contains(&c.id));
        let of = Outcomes(of.collect());
        self.targeted(s.id, of).await;
        let served = outcomes.served();
        self.checked(s.id, outcomes).await;
        match stopped {
            None => walk.on_check(if served {
                CheckResult::Served
            } else {
                CheckResult::Passed
            }),
            Some(Answer::Violation) => walk.on_violation(),
            // A check does not go out during a host pause: the stretch stays unproved.
            Some(Answer::Refused { .. } | Answer::Paused) => walk.on_refused(),
            // At credit 0 the answer does not fit its permit, or the check could not go out (`can_check`): the stretch stays
            // unproved.
            Some(Answer::Budget | Answer::NoPermit) => walk.on_no_credit(),
            Some(_) => walk.on_unsent(),
        }
    }

    /// What a request of a check for `ids` ids needs before it goes out (docs/spec/collect.md#spot-checks). The permit of its
    /// answer, when less is left of the reservation of the walk, comes from the room of the pool whatever the credit is,
    /// at once or not at all: a check that waited would hold the walk open. At credit 0 a history socket that is gone, as
    /// after a page that the credit cut, is dialled once, with no permit held; not in a pause of the host, while a fault
    /// of this installation is in the way, for a login that went with the socket, or with no new connection left. `Err`:
    /// the request does not go out.
    async fn can_check(
        &mut self,
        ids: usize,
        sub: &mut Sub,
        s: &Running,
        reserve: &mut Option<Permit>,
    ) -> Result<(), Answer> {
        // A `CLOSE` that fails shows here that the socket is gone.
        self.renew(sub).await;
        if self.socket.is_none() && self.ctx.pool.credit().get() == 0 {
            if self.paused() {
                return Err(Answer::Paused);
            }
            if self.nip42.may_be_in() || self.ctx.own.fault().is_some() || !self.redials() {
                return Err(Answer::NoPermit);
            }
            drop(reserve.take());
            let socket = match self.open(Some(s), &mut None).await {
                // The credit stopped the walk, and no failed dial changes that.
                Err(Answer::Unsent) => return Err(Answer::NoPermit),
                socket => socket?,
            };
            self.keep(socket);
        }
        // With less the request goes out all the same: its answer is almost always empty.
        self.past_credit(ids.saturating_mul(EVENT_BYTES_START), reserve);
        Ok(())
    }

    /// `reserve` has `bytes`: what is left of it, or a permit from the room of the pool whatever the credit is, at once.
    /// `false`: the pool has no room now, and `reserve` is as it was.
    fn past_credit(&self, bytes: usize, reserve: &mut Option<Permit>) -> bool {
        let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
        if reserve.as_ref().map_or(0, Permit::bytes) >= bytes {
            return true;
        }
        let permit = self.ctx.pool.try_take_past_credit(bytes);
        let took = permit.is_some();
        *reserve = permit.or(reserve.take());
        took
    }

    /// One request of a spot check for `ids`, and those of them that it served: `None` when it did not go out, as in a
    /// host pause and at credit 0 with no reservation for its answer (docs/spec/collect.md#req-walk, rule 7). An id not
    /// asked, or a body that fails verification, is no served id.
    async fn by_ids(
        &mut self,
        ids: Vec<EventId>,
        sub: &mut Sub,
        s: &mut Running,
        reserve: &mut Option<Permit>,
    ) -> (Answer, Option<HashSet<EventId>>) {
        if self.paused() {
            return (Answer::Paused, None);
        }
        if reserve.is_none() && self.ctx.pool.credit().get() == 0 {
            return (Answer::NoPermit, None);
        }
        let asked: HashSet<EventId> = ids.iter().copied().collect();
        let mut served = HashSet::new();
        s.sent = None;
        let answer = self
            .ask(
                |sub| ClientMsg::ReqIds { sub, ids },
                sub,
                s,
                reserve,
                |copy| match copy {
                    Ok(copy) if asked.contains(&copy.event().id) => {
                        served.insert(copy.event().id);
                        Fate::New
                    }
                    _ => Fate::Out,
                },
            )
            .await;
        let sent = s.sent.is_some();
        (answer, sent.then_some(served))
    }

    /// The targets that collect named for `session` since the last time.
    fn named(&mut self, session: SessionId) -> Vec<EventId> {
        let mut ids = Vec::new();
        while let Ok(named) = self.targets.try_recv() {
            // Those of a session that ended before are dropped.
            if named.session == session {
                ids = named.ids;
            }
        }
        ids
    }

    /// Asks the targets that collect named for the NIP-77 `session`, once and by id, and gives it what came of them. It
    /// counts in no rule of the session: only its copies, its cost and its rejects are of it. Nothing goes out at credit
    /// 0.
    async fn ask_targets(&mut self, session: SessionId, sub: &mut Sub, s: &mut Running) {
        let ids = self.named(session);
        if ids.is_empty() {
            return;
        }
        let Ok(reserve) = self
            .reserve(ids.len().saturating_mul(EVENT_BYTES_START))
            .await
        else {
            return;
        };
        let at = self.ctx.shared.clock.unix_ms();
        let filter = Filter::default();
        let mut r = (self.ctx).running(session, s.access, Method::Req, filter, at);
        r.asked = s.asked;
        let (mut reserve, mut outcomes) = (Some(reserve), Outcomes::default());
        for chunk in ids.chunks(self.ctx.ids_per_request()) {
            let (answer, served) = self.by_ids(chunk.to_vec(), sub, &mut r, &mut reserve).await;
            if let Some(served) = served {
                outcomes.once(chunk, &served, &answer, r.sent_ms);
            }
            if !matches!(answer, Answer::Eose) {
                break;
            }
        }
        drop(reserve);
        self.credit(&None);
        s.takes(r);
        self.targeted(session, outcomes).await;
    }

    /// Gives collect what came of the targets of `session`, when a request went out.
    async fn targeted(&self, session: SessionId, o: Outcomes) {
        if !o.0.is_empty() {
            let ids = o.0;
            self.ctx.report(Report::Targets { session, ids }).await;
        }
    }

    /// Gives collect what came of the ids of a spot check of `session`, when a request went out.
    async fn checked(&self, session: SessionId, o: Outcomes) {
        if !o.0.is_empty() {
            let checked = Report::Checked {
                session,
                ids: o.0,
                reply: None,
            };
            self.ctx.report(checked).await;
        }
    }

    /// The ids that collect gives for the checkpoint of `session`. `None`: `stop`, or collect ended.
    async fn answer(&mut self, session: SessionId) -> Option<Vec<EventId>> {
        loop {
            let check = tokio::select! {
                biased;
                () = stop_signal(&mut self.stopped) => return None,
                () = self.ctx.sink.closed() => return None,
                c = self.checks.recv() => c?,
            };
            // An answer for a walk that already ended is dropped.
            if check.session == session {
                return Some(check.ids);
            }
        }
    }
    /// A body fetch (`Handle::fetch`): its ids in requests of at most `Ctx::ids_per_request`, one after the other, then one
    /// `Fetched`. After `stop` it reports nothing.
    async fn fetch(&mut self, ids: Vec<EventId>, session: SessionId) {
        let mut b = self.bodies_of(session, None);
        let mut once = HashSet::with_capacity(ids.len());
        let ids: Vec<EventId> = ids.into_iter().filter(|id| once.insert(*id)).collect();
        let asked = self.bodies(ids, &mut b).await;
        // Also a stop that comes during the `CLOSE`.
        self.unsubscribe(&b.sub).await;
        if self.stopping() {
            return;
        }
        self.ctx
            .report(Report::Fetched {
                session,
                relay: self.ctx.relay,
                missed: asked.of.missed,
                unsent: asked.of.unsent,
                refused: asked.end == Some(Status::Refused),
                budget: asked.end == Some(Status::NoCredit),
                rejected: b.r.rejected,
                violation: asked.end == Some(Status::Violation),
            })
            .await;
    }

    /// The body requests of `session`, none sent yet. `asked`: as `Running::asked`.
    fn bodies_of(&mut self, session: SessionId, asked: Option<bool>) -> Bodies {
        let at = self.ctx.shared.clock.unix_ms();
        let mut r = self
            .ctx
            .running(session, Access::Anon, Method::Req, Filter::default(), at);
        r.bad = Some(HashMap::new());
        r.asked = asked;
        Bodies {
            r,
            sub: self.sub(),
            came: Vec::new(),
        }
    }

    /// Asks `ids`, each once in it, by id (docs/spec/collect.md#class, "Limits from measurement"). An answer with some of the
    /// ids of its request and not all can be a cut, so the ids left are asked again, with no attempt more. It ends at a
    /// refusal, a host pause, credit 0, the 1% rule, a lost socket and `stop`.
    async fn bodies(&mut self, ids: Vec<EventId>, b: &mut Bodies) -> Asked {
        let mut of = Missed::default();
        let mut end = None;
        b.came.clear();
        // The requests that did not go out yet.
        let mut requests: VecDeque<Vec<EventId>> = ids
            .chunks(self.ctx.ids_per_request())
            .map(<[_]>::to_vec)
            .collect();
        while let Some(chunk) = requests.pop_front() {
            if self.paused() {
                // A host pause that stops a request is a refusal (docs/spec/collect.md#backoff): nothing goes out,
                // and the socket is not dialled.
                end = Some(Status::Refused);
                of.unsent.extend(chunk);
                break;
            }
            let mut reserve = match self
                .reserve(chunk.len().saturating_mul(EVENT_BYTES_START))
                .await
            {
                Ok(permit) => Some(permit),
                Err(answer) => {
                    // Else `stop`.
                    end = Some(match answer {
                        Answer::NoPermit => Status::NoCredit,
                        _ => Status::Interrupted,
                    });
                    of.unsent.extend(chunk);
                    break;
                }
            };
            let ids = chunk.clone();
            b.r.past = chunk.len();
            // The ids that nothing came for, and those that came as a kind at `skip`: collect says whether they came.
            let (mut left, mut skipped) = (chunk.clone(), Vec::new());
            let came = &mut b.came;
            let answer = self
                .ask(
                    |sub| ClientMsg::ReqIds { sub, ids },
                    &mut b.sub,
                    &mut b.r,
                    &mut reserve,
                    // An id not asked, or a body that fails verification, answers nothing.
                    |copy| match copy {
                        Ok(copy) if chunk.contains(&copy.event().id) => {
                            came.push(copy.event().created_at);
                            left.retain(|id| *id != copy.event().id);
                            skipped.retain(|id| *id != copy.event().id);
                            Fate::New
                        }
                        Err(Reject::Skipped { id, created_at }) if chunk.contains(&id) => {
                            came.push(created_at);
                            skipped.extend(left.extract_if(.., |asked| *asked == id));
                            Fate::New
                        }
                        _ => Fate::Out,
                    },
                )
                .await;
            let large = chunk.len() - b.r.past;
            if matches!(answer, Answer::Eose | Answer::Lost)
                && (1..chunk.len()).contains(&left.len())
                && left.len() > large
            {
                // Some of its ids and not all, and more are left than came too large: the relay can have cut the
                // answer at its own limit, or ended the socket in it. Each such answer leaves fewer ids, so the
                // requests end.
                of.missed.extend(skipped);
                requests.push_front(left);
                continue;
            }
            let rest = left.into_iter().chain(skipped);
            end = match answer {
                // The relay answered the request: the next one goes on the same socket.
                Answer::Eose | Answer::Closed(_) => {
                    of.missed.extend(rest);
                    continue;
                }
                Answer::Lost => {
                    of.missed.extend(rest);
                    Some(Status::Interrupted)
                }
                Answer::Violation => {
                    of.missed.extend(rest);
                    Some(Status::Violation)
                }
                Answer::Refused { .. } | Answer::Paused => {
                    of.unsent.extend(rest);
                    Some(Status::Refused)
                }
                Answer::Unsent => {
                    of.unsent.extend(rest);
                    Some(Status::Interrupted)
                }
                // At credit 0 the answer past the reservation, or the permits that a dial gave back, did not come.
                Answer::Budget | Answer::NoPermit => {
                    of.unsent.extend(rest);
                    Some(Status::NoCredit)
                }
            };
            break;
        }
        of.unsent.extend(requests.into_iter().flatten());
        Asked { of, end }
    }

    /// The socket has a challenge of the relay that the one `AUTH` of it can still answer.
    fn can_sign_in(&self) -> bool {
        self.ctx.shared.auth.is_some() && self.nip42.can_answer()
    }

    /// Our own side ended the last answer: it says nothing of the relay.
    fn is_ours(&self) -> bool {
        self.stopping() || self.ctx.own.fault().is_some()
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

    /// The slot of the next request under the ceiling of the host (`Table::history_request`), taken only while
    /// collect does not hold the relay (docs/spec/flow.md#path, step 6): a hold that begins while the slot waits drops
    /// the wait, which counts no request, and the wait starts again when the hold ends. While the slot waits for the
    /// ceiling, and only then, the relay counts in `Table::holding` (`Status::host_wait`). `None`: `stop`, or the end
    /// of the `Handle`.
    async fn slot(&mut self) -> Option<Result<RequestSlot, Pause>> {
        self.unheld(Table::history_request).await
    }

    /// The end of `wait` on the ceiling of the host while collect does not hold the relay, as `slot` says.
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

    /// Whether the history pool has room for `bytes` now, under its credit.
    fn fits(&self, bytes: usize) -> bool {
        let pool = &self.ctx.pool;
        let used = pool.in_use(PoolKind::History);
        let room = pool.credit().get().saturating_sub(used);
        u64::try_from(bytes).is_ok_and(|bytes| bytes <= room)
    }

    /// A history permit of `bytes`, at most the whole pool, waited for under the credit: for the answer of a request
    /// (a request larger than the pool reserves the pool, and its answer takes top-ups), or for the permits that a
    /// dial gave back (`open`). Waiting for room is not silence. The wait ends at credit 0, also when the credit falls
    /// to 0 while it waits: the governor removed the credit, and a history session closes `no_credit` at the point
    /// reached (docs/spec/collect.md#scheduler, "Budget"). `Err`: `NoPermit` at credit 0, `Lost` at `stop`.
    async fn reserve(&mut self, bytes: usize) -> Result<Permit, Answer> {
        let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
        loop {
            let size = self.ctx.pool.size(PoolKind::History);
            let bytes = bytes.min(size);
            let taken = tokio::select! {
                biased;
                () = stop_signal(&mut self.stopped) => return Err(Answer::Lost),
                taken = self.ctx.take(&mut self.samples, bytes) => taken,
            };
            match taken {
                Carved::Permit(permit) => return Ok(permit),
                // The pool got smaller since its size was read: at most the pool of now.
                Carved::TooLarge if self.ctx.pool.size(PoolKind::History) < size => {}
                // Beside the reservation of the samples the whole pool is too much.
                Carved::TooLarge | Carved::NoCredit => return Err(Answer::NoPermit),
            }
        }
    }

    /// One request on the subscription `sub`, read to its `EOSE` or its `CLOSED`; `msg` makes it from the id. A
    /// request after another goes out on a new id, also after a `CLOSED`; a subscription that the relay holds open
    /// gets its `CLOSE` first. `fate` decides each `EVENT` of `sub`: an admitted copy, or why admission made none;
    /// only a `New` copy goes to collect, one of a kind at `skip` as `Report::Skipped`, and that one is counted unless it
    /// is `Seen`.
    async fn ask(
        &mut self,
        msg: impl FnOnce(String) -> ClientMsg,
        sub: &mut Sub,
        s: &mut Running,
        reserve: &mut Option<Permit>,
        fate: impl FnMut(Result<&Admitted, Reject>) -> Fate,
    ) -> Answer {
        self.renew(sub).await;
        let answer = self
            .exchange(msg(sub.id.clone()), &sub.id, s, reserve, fate)
            .await;
        if let Some(open) = answer.open() {
            sub.used = true;
            sub.open = open;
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

    /// The request `msg` of the subscription `sub`, sent and read to its answer (`ask`).
    async fn exchange(
        &mut self,
        msg: ClientMsg,
        sub: &str,
        s: &mut Running,
        reserve: &mut Option<Permit>,
        mut fate: impl FnMut(Result<&Admitted, Reject>) -> Fate,
    ) -> Answer {
        let request = Request {
            text: msg.encode(),
            method: s.method,
            neg: false,
        };
        let mut socket = match self.send(request, Some(s), reserve).await {
            Ok(socket) => socket,
            Err(answer) => return answer,
        };
        let clock = self.ctx.shared.clock.clone();
        let mut deadline = self.deadline();
        self.waited = Duration::ZERO;
        // A frame of `sub` came: a `NOTICE` after it is no refusal of this request.
        let mut answered = false;
        let over = |s: &Running| s.until().is_some_and(|end| clock.now() >= end);
        loop {
            let (text, permit, at) = match self
                .read(&mut socket, Some(s), reserve, &mut deadline)
                .await
            {
                Read::Text(text, permit, at) => (text, permit, at),
                Read::Silent if answered && over(s) => {
                    self.keep(socket);
                    return Answer::Eose;
                }
                Read::Silent => {
                    self.ctx.silence();
                    return Answer::Lost;
                }
                // A message above the limit ends the request with the gap (`read` names it in `s`); a close, a
                // socket error or `stop` ends it where it got to.
                Read::Closed | Read::Limit | Read::Stopped => return Answer::Lost,
                Read::NoCredit => return Answer::Budget,
                Read::Unsent(answer) => return answer,
            };
            match RelayMsg::parse(&text) {
                Ok(RelayMsg::Event { sub: of, event }) if of == sub => {
                    // A busy relay gives the read no silent moment.
                    if over(s) {
                        self.keep(socket);
                        return Answer::Eose;
                    }
                    answered = true;
                    if self.waited > ANSWER_TIME {
                        self.ctx.silence();
                        return Answer::Lost;
                    }
                    let r = Received {
                        relay: self.ctx.relay,
                        session: s.id,
                        method: s.method,
                        access: s.access,
                        raw: text.slice_ref(event),
                        recv_ms: at,
                        permit,
                    };
                    let Ok(verdict) = s.admit(r, &self.ctx.shared).await else {
                        return Answer::Violation;
                    };
                    let skipped = s.skip.take();
                    let decided = verdict
                        .as_ref()
                        .map(|(copy, _)| copy)
                        .map_err(|reject| *reject);
                    match (fate(decided), verdict) {
                        (Fate::New, Ok((copy, permit))) => {
                            s.found += 1;
                            self.ctx.report(Report::Copy { copy, permit }).await;
                        }
                        (Fate::Out, Ok(_)) => {
                            *s.rejected.entry("out_of_filter".to_owned()).or_default() += 1;
                        }
                        // A walk reads the copies of its boundary second twice (rule 2): a skipped one counts once,
                        // and goes to collect once; a probe step's copy is `Seen`, so none goes. One that was not
                        // asked only counts: a relay could fill the dedupe map with them.
                        (fate @ (Fate::New | Fate::Out), Err(Reject::Skipped { .. })) => {
                            s.skipped();
                            if fate == Fate::New {
                                self.ctx.skip(skipped).await;
                            }
                        }
                        // A seen copy; or a reject, which admission counted.
                        (Fate::Seen, _) | (_, Err(_)) => {}
                    }
                    // The relay answered the request: its silence counts from here, after the report, so a wait of
                    // collect for room in its channel is not silence (rule 7). No other frame moves the deadline
                    // (docs/spec/collect.md#req-walk, rule 8).
                    deadline = self.deadline();
                    if let Some(end) = s.until() {
                        deadline = deadline.min(end);
                    }
                }
                Ok(RelayMsg::Eose { sub: of }) if of == sub => {
                    s.cost.pages += 1;
                    self.keep(socket);
                    self.ctx.shared.table.on_success(&self.ctx.url);
                    return Answer::Eose;
                }
                Ok(RelayMsg::Closed {
                    sub: of,
                    message,
                    params,
                }) if of == sub => {
                    self.keep(socket);
                    let answer = refused::Answer::Closed {
                        message: &message,
                        params: params.as_deref(),
                    };
                    if self.ctx.refused(&answer).await {
                        return Answer::Refused { open: false };
                    }
                    return Answer::Closed(message);
                }
                // A `NOTICE` of the refused class before any other answer refuses the request: the relay will send
                // nothing more for it (docs/spec/collect.md#backoff).
                Ok(RelayMsg::Notice { message }) => {
                    let answer = refused::Answer::Notice {
                        text: &message,
                        answered,
                    };
                    if self.ctx.refused(&answer).await {
                        self.keep(socket);
                        return Answer::Refused { open: true };
                    }
                }
                // A frame of an earlier subscription or of none of ours, or no NIP-01 message: dropped.
                _ => {}
            }
        }
    }

    /// Sends `r` for the session `s` on the history socket, dialled when there is none (`open`), after its first take from
    /// the bandwidth budget, the bytes that `reserve` holds for its answer, and with the slot of the host ceiling. A
    /// socket that the work found open can be one that the relay closed: when this send fails, or the relay closes
    /// before its first frame (`again`), the request goes out once more, on a new connection (`redials`).
    /// `Err`: nothing went out; as `open`, and `Paused` for a pause that began while the request waited for its slot (the
    /// socket stays), `Unsent` when the send failed, `Lost` at `stop`.
    async fn send(
        &mut self,
        mut r: Request,
        s: Option<&mut Running>,
        reserve: &mut Option<Permit>,
    ) -> Result<Socket, Answer> {
        let socket = loop {
            // The permits of the request and of the samples are held from here on, also while it waits for the budget
            // and its slot on an open socket.
            self.credit(reserve);
            let mut socket = self.open(s.as_deref(), reserve).await?;
            let stood = std::mem::take(&mut self.stood);
            let received = self.ctx.shared.table.metrics().received(r.method);
            let limit = socket.ws.get_mut();
            if r.neg {
                limit.set_max(self.ctx.shared.limits.neg_message_max);
            }
            limit.count(received);
            let reserved = reserve.as_ref().map_or(0, Permit::bytes);
            let take = self.budget(reserved).await.ok_or(Answer::Lost)?;
            let Ok(slot) = self.slot().await.ok_or(Answer::Lost)? else {
                self.keep(socket);
                return Err(Answer::Paused);
            };
            // The slot can come after the governor removed the credit. A request with no reservation would then read
            // nothing of its answer (`read`: `NoCredit`; a probe step of `limit` 0 reserves 0 B): it stays here, and its
            // slot is spent (docs/spec/flow.md#permits, item 3).
            if (r.neg || reserved == 0) && self.ctx.pool.credit().get() == 0 {
                self.keep(socket);
                return Err(Answer::NoPermit);
            }
            let text = match stood {
                true => r.text.clone(),
                false => std::mem::take(&mut r.text),
            };
            match self.ctx.request(&mut socket, slot, text).await {
                Ok(()) => {}
                Err(()) => {
                    // Its place returns before `redials` reads the table.
                    drop(socket);
                    if stood && self.redials() {
                        continue;
                    }
                    return Err(Answer::Unsent);
                }
            }
            if let Some(take) = take {
                socket.ws.get_mut().allow(take);
            }
            self.unheard = stood.then_some(r);
            break socket;
        };
        if let Some(s) = s {
            s.sent = Some(self.ctx.shared.clock.now());
            s.sent_ms = self.ctx.shared.clock.unix_ms();
        }
        Ok(socket)
    }

    /// Whether the relay has a new connection left for history. A request that found its socket closed, and the next request
    /// of a session whose socket ended, go out only on such a one: the wait for the next one would hold the session
    /// and its window till then (docs/spec/collect.md#history-reach).
    fn redials(&self) -> bool {
        self.ctx.shared.table.reach(&self.ctx.url) != Reach::Wait
    }

    /// The relay closed `socket`. When the request that waits on it went out on a socket that stood without work, and no
    /// frame came since, the relay had closed it before: the request goes out once more, on a new connection that takes
    /// the place of `socket`, when there is one left (`redials`). `None`: it is out again. `Some`: the read that this
    /// close is.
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
            return Some(Read::Unsent(Answer::Unsent));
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
    /// not that answer do not move it, so a relay that sends other frames cannot hold a request open
    /// (docs/spec/collect.md#req-walk, rule 8).
    fn deadline(&self) -> Duration {
        self.ctx.shared.clock.now() + self.ctx.silent()
    }

    /// The next text frame before `deadline`, with the permit of its bytes out of `reserve` (`Ctx::carve`), for a REQ
    /// walk, a body fetch, a probe step and a NIP-77 session alike. Each message counts in `s`, whatever it holds, also
    /// one of an earlier request; with no `s`, in the next session. A dropped message above the limit is the gap of
    /// `s`, and the bytes read of it count. A wait for the budget or for the permit of a frame is not silence
    /// (docs/spec/collect.md#req-walk, rules 6 and 7): it moves `deadline` for the caller too, so the read after a
    /// frame that is no answer does not start past it. At credit 0 a frame past the reservation is `NoCredit`.
    async fn read(
        &mut self,
        socket: &mut Socket,
        mut s: Option<&mut Running>,
        reserve: &mut Option<Permit>,
        deadline: &mut Duration,
    ) -> Read {
        let read = self
            .arrival(socket, s.as_deref_mut(), reserve, deadline)
            .await;
        self.unheard = None;
        // The first read after its first request: here the actor knows that the request did not go into a closed socket.
        // A stop that comes first says nothing of the relay.
        if let Some(s) = s
            && s.asked == Some(false)
            && s.sent.is_some()
            && !matches!(read, Read::Stopped)
        {
            s.asked = Some(true);
            self.ctx.report(Report::Asked { session: s.id }).await;
        }
        read
    }

    /// `read`, with no word to collect.
    async fn arrival(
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
            // A wait for the budget is not silence: the silence clock starts again after it.
            if frame.is_none() && ours {
                *deadline = clock.now() + silent;
                continue;
            }
            let Some(frame) = frame else {
                self.unended(socket, s);
                return Read::Silent;
            };
            match self.frame(socket, s.as_deref_mut(), frame, deadline).await {
                Ok(Some(text)) => break text,
                Ok(None) => {}
                Err(Read::Closed) => {
                    self.unended(socket, s.as_deref_mut());
                    if let Some(read) = self.again(socket, s.as_deref_mut(), reserve).await {
                        return read;
                    }
                    *deadline = self.deadline();
                }
                Err(read) => return read,
            }
        };
        let before = clock.now();
        let permit = tokio::select! {
            biased;
            () = stop_signal(&mut self.stopped) => return Read::Stopped,
            p = self.ctx.carve(&mut self.samples, reserve, text.len()) => p,
        };
        // The wait for the permit of the frame is our own brake, not silence.
        *deadline += clock.now().saturating_sub(before);
        match permit {
            Carved::Permit(permit) => Read::Text(text, permit, at),
            Carved::TooLarge => {
                if let Some(s) = s {
                    s.message_limit = true;
                }
                Read::Limit
            }
            Carved::NoCredit => Read::NoCredit,
        }
    }

    /// What came of a read of `socket` for `s`, with no wait for a permit: a text frame and the time it came, counted in
    /// `s` (`received`); `None` for a frame that answers no request. `Err`: `Closed` or `Limit`.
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
                self.received(s, Cost::message(text.len()));
                self.ctx
                    .served(u64::try_from(text.len()).unwrap_or(u64::MAX));
                // A challenge of the relay holds for the socket, whatever request it came in; the `OK` of the
                // `AUTH` is the answer that `authenticate` waits for.
                self.nip42.read(text.as_bytes());
                self.deliver(Some(text.as_bytes()), at, deadline).await;
                Ok(Some((Bytes::from(text), at)))
            }
            // A mark of `limit::Limit`, which drops every binary message of the relay: the `Head` of a message
            // above the limit, the first mark of the socket.
            Some(Ok(Message::Binary(_))) => {
                let limit = socket.ws.get_mut();
                let mark = limit.mark();
                let unmarked = limit.unmarked();
                let past = s.as_deref_mut().and_then(|s| past(s, mark.as_ref()));
                if let Some(Mark::Head { head, .. }) = &mark {
                    self.deliver(Some(head), at, deadline).await;
                }
                if let Some(cost) = past {
                    self.ctx.served(cost.bytes);
                    self.received(s, cost);
                    self.unheard = None;
                    // The answer goes on: no silence.
                    *deadline = self.deadline();
                    return Ok(None);
                }
                if let Some(Mark::Head { bytes, .. }) = mark {
                    let read = bytes.saturating_add(unmarked);
                    self.ctx.served(read);
                    self.received(s.as_deref_mut(), Cost::dropped(1, read));
                }
                if let Some(s) = s {
                    s.message_limit = true;
                }
                Err(Read::Limit)
            }
            Some(Err(tungstenite::Error::Capacity(CapacityError::MessageTooLong { .. }))) => {
                if let Some(s) = s {
                    s.message_limit = true;
                }
                Err(Read::Limit)
            }
            Some(Ok(Message::Pong(_))) => {
                self.deliver(None, at, deadline).await;
                Ok(None)
            }
            // A ping gets its pong from the WebSocket layer; it answers no request.
            Some(Ok(Message::Ping(_) | Message::Frame(_))) => Ok(None),
            None | Some(Ok(Message::Close(_)) | Err(_)) => Err(Read::Closed),
        }
    }

    /// The answer ends inside a message above the limit that it reads past: what came of it counts too.
    fn unended(&mut self, socket: &Socket, s: Option<&mut Running>) {
        let read = socket.ws.get_ref().unmarked();
        self.ctx.served(read);
        self.received(s, Cost::dropped(0, read));
    }

    /// `cost` counts in `s`; with no session, in the next one.
    fn received(&mut self, s: Option<&mut Running>, cost: Cost) {
        match s {
            Some(s) => s.cost += cost,
            None => self.held += cost,
        }
    }

    /// The socket stays for the next request; what the answer of the last one did not read of its takes goes back
    /// to the budget.
    fn keep(&mut self, mut socket: Socket) {
        socket.ws.get_mut().settle();
        self.socket = Some(socket);
    }

    /// The first take of a request from the bandwidth budget: `bytes`, at most the budget size, waited for in the
    /// queue of the budget (docs/spec/flow.md#governor, "Bandwidth"). `Some(None)`: no budget. `None`: `stop`.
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

    /// The history socket for the next request, dialled when there is none. A dial can wait long in the per-address
    /// table, for a place of the address or for a new connection, and relays that are gone keep it
    /// waiting, so the actor holds no history permit while it dials (docs/spec/flow.md#idle-pools): `reserve` and the
    /// answers of the samples give their bytes back for the dial and take them again once the socket is open, so the
    /// request still goes out with the permit of its answer (docs/spec/flow.md#permits, item 3). That take is a new
    /// take under the credit (`reserve`): it ends at credit 0, so no request waits for credit there
    /// (docs/spec/collect.md#scheduler, "Budget"; docs/spec/collect.md#spot-checks). A history session `s` that had its
    /// `Report::Asked` waits for no new connection (`redials`). `Err` as `dial`; `Unsent` also for that, and when the
    /// socket that was authenticated is gone: a new one reads anonymously, and the session of the walk has
    /// `access = auth`; `NoPermit` at credit 0, with the socket kept; `Lost` when `stop` comes before the permits are back.
    async fn open(
        &mut self,
        s: Option<&Running>,
        reserve: &mut Option<Permit>,
    ) -> Result<Socket, Answer> {
        if let Some(socket) = self.socket.take() {
            return Ok(socket);
        }
        if self.nip42.may_be_in() {
            return Err(Answer::Unsent);
        }
        if s.is_some_and(|s| s.asked == Some(true)) && !self.redials() {
            return Err(Answer::Unsent);
        }
        // The permits drop here, their bytes back in the pool for the dial.
        let held = reserve.take().map(|p| p.bytes());
        self.samples.permit = None;
        self.credit(&None);
        let socket = self.dial().await?;
        if held.is_none() && self.samples.bytes == 0 {
            return Ok(socket);
        }
        // A permit that the actor held fits the pool.
        let bytes = usize::try_from(held.unwrap_or(0)).unwrap_or(usize::MAX);
        match self.reserve(bytes).await {
            Ok(permit) => {
                *reserve = held.map(|_| permit);
                self.credit(reserve);
                Ok(socket)
            }
            Err(answer) => {
                if matches!(answer, Answer::NoPermit) {
                    self.keep(socket);
                }
                Err(answer)
            }
        }
    }

    /// The history socket of the relay, on its own place of the per-address table. `Err`: `Refused` for an upgrade
    /// answer of the refused class, `Paused` when the pause of the host runs or begins while the dial waits for room
    /// (`Table::admit`), `Unsent` when the dial failed, `Lost` when `stop` came first. tungstenite takes the larger of
    /// the two message limits, so that a NIP-77 session can raise the limit of `Limit` on the same socket; `Limit`
    /// reads with `message_max` until it does. Only `open` dials.
    async fn dial(&mut self) -> Result<Socket, Answer> {
        let s = &self.ctx.shared;
        let most = s.limits.message_max.max(s.limits.neg_message_max);
        let Some(dialled) = self.ctx.dial(Kind::Other, most, &mut self.stopped).await else {
            return Err(Answer::Lost);
        };
        match dialled {
            Ok(mut open) => {
                let limit = open.socket.ws.get_mut();
                limit.set_max(s.limits.message_max);
                if let Some(bandwidth) = &s.bandwidth {
                    limit.gate(bandwidth.clone());
                }
                self.ctx.dialled(None);
                self.nip42 = Nip42::default();
                self.stood = false;
                Ok(open.socket)
            }
            // The request cannot go out (docs/spec/collect.md#backoff, rule 3); no connection was tried.
            Err(e) if matches!(e.reason, DialError::Paused(_)) => Err(Answer::Paused),
            Err(e) => {
                if self.ctx.refused_dial(&e).await {
                    return Err(Answer::Refused { open: false });
                }
                tracing::debug!(relay_id = self.ctx.relay.0, reason = %e, "history dial failed");
                self.ctx.dialled(Some(e.reason));
                Err(Answer::Unsent)
            }
        }
    }

    /// The history permits that the actor holds now: `reserve` and the answers of the samples (`Status::credit_bytes`).
    fn credit(&self, reserve: &Option<Permit>) {
        let held = reserve
            .as_ref()
            .map_or(0, Permit::bytes)
            .saturating_add(self.samples.permit.as_ref().map_or(0, Permit::bytes));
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
    /// The `bytes` of a message read on the history socket (`Status::served_today`), also of one above the message
    /// limit up to its drop.
    fn served(&self, bytes: u64) {
        self.note(|s| s.served_today = s.served_today.saturating_add(bytes));
    }

    /// A history request ended by its silence (`Status::silence_closes`).
    fn silence(&self) {
        self.note(|s| s.silence_closes = s.silence_closes.saturating_add(1));
    }

    /// The permit of a message of `len` bytes, moved out of the reservation of its request: no take, so it needs no
    /// credit, and a page in flight, a spot check or a NIP-77 round is read at credit 0 as far as its reservation
    /// goes. A message that the rest of the reservation does not cover gives that rest back and waits for a take of
    /// its whole size, the top-up: without room the socket is not read (docs/spec/flow.md#permits, item 3), and at
    /// credit 0 none comes.
    async fn carve(
        &self,
        standing: &mut Standing,
        reserve: &mut Option<Permit>,
        len: usize,
    ) -> Carved {
        let bytes = u64::try_from(len).unwrap_or(u64::MAX);
        if let Some(permit) = reserve.as_mut().and_then(|r| r.split(bytes)) {
            return Carved::Permit(permit);
        }
        drop(reserve.take());
        self.take(standing, bytes).await
    }

    /// A take of `bytes` from the history pool, waited for under the credit. The wait ends at credit 0, which only
    /// the governor raises: a drop of the credit wakes the wait (`Credit::set`). Without room at once, the permit of
    /// `standing` goes back for the wait, and comes again in one take with `bytes`: sessions that kept such permits
    /// while each waited for bytes of the others would wait for ever.
    async fn take(&self, standing: &mut Standing, bytes: u64) -> Carved {
        let spent = || self.pool.credit().get() == 0;
        if standing.permit.is_some()
            && !spent()
            && let Some(permit) = self.pool.try_take(PoolKind::History, bytes)
        {
            return Carved::Permit(permit);
        }
        standing.permit = None;
        let all = standing.bytes.saturating_add(bytes);
        let mut taken = std::future::poll_fn(|cx| {
            if spent() {
                return Poll::Ready(Carved::NoCredit);
            }
            match self.pool.poll_take(PoolKind::History, all, cx) {
                // The read above and `poll_take` hold the pool lock one after the other: a drop to 0 between them
                // woke no one, as this waker was not in the list yet, so the credit is read again once it is.
                Poll::Pending if spent() => Poll::Ready(Carved::NoCredit),
                p => p.map(|p| p.map_or(Carved::TooLarge, Carved::Permit)),
            }
        })
        .await;
        if standing.bytes > 0
            && let Carved::Permit(permit) = &mut taken
        {
            standing.permit = permit.split(standing.bytes);
        }
        taken
    }
}

/// The socket waited for the budget since `starved` was read from it, or waits now (`Limit::starved`).
fn starving(socket: &Socket, starved: u64) -> bool {
    let now = socket.ws.get_ref().starved();
    now != starved || now % 2 == 1
}

#[cfg(test)]
mod tests {
    use super::Answer;

    /// A request that a pause kept from going out is no answer of the relay: the subscription stays as it was, so
    /// a walk whose last page left it open still sends its `CLOSE`. Source of truth: the meaning of each answer, by
    /// hand.
    #[test]
    fn paused_leaves_the_subscription() {
        assert_eq!(Answer::Paused.open(), None);
        assert_eq!(Answer::Refused { open: true }.open(), Some(true));
        assert_eq!(Answer::Refused { open: false }.open(), Some(false));
        assert_eq!(Answer::Unsent.open(), Some(false));
    }
}
