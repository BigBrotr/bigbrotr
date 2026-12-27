//! The NIP-77 session of one window (docs/spec/collect.md#nip77, "Windows"), on the history socket of the actor.
//! A `COUNT` sizes each piece of the window before its `NEG-OPEN`; a piece above the largest set the relay serves is
//! cut by its count, and a piece that the relay refuses with `NEG-ERR blocked` is cut by the maximum it names, else
//! halved, down to 1 h. A `blocked` that the relay's own numbers show is not for size is for age: the piece's proven
//! size is at most the maximum the relay names, or at most a set it reconciled in the session, by its `COUNT` before
//! the `NEG-OPEN` and again by a second `COUNT` after the refusal, as the set can grow between the two. A count proves
//! a size only when it is 0 or below another count of the session, since relays cut `COUNT` at a limit that no answer
//! names.
//! A reconciliation keeps its need ids and its have ids in RAM, so it runs only with room for them in the share of the
//! lists (docs/spec/flow.md#neg-lists), waited for with no history permit held (`History::lists`).
//! One whose lists pass that room, or that takes more than `TURN` of the relay's time, is cut as one that the relay
//! refuses for its size. One that the relay does not answer within the silence limit goes on with its newest hour, and
//! the later pieces of the session are at most half as long; an hour without an answer ends the session.
//! Each piece is one reconciliation of `neg::Client`. Its need list goes to collect as `Need`, which collect takes
//! whole or not at all by the room of the session (`Sized`): a piece that found no room is asked again shorter, down to
//! one second. Then come its have list as `Have`, and its bounds, its `COUNT` and the sizes of its lists as `Piece`. A
//! refusal of a `COUNT`, a `NEG-OPEN` or the dial of the history socket pauses the host (`Ctx::refused`) and ends the
//! session `refused`. At credit 0 the session waits for no credit: a request, a round or an answer past its reservation
//! stops, and the session ends `no_credit` (docs/spec/collect.md#scheduler, "Budget"). The session ends `ok` with the
//! stretch of the pieces that collect took: the asked window, or the newest part of it when the room of the session is
//! used. Any other end covers nothing.

use std::time::Duration;

use bigbrotr_core::permit::Permit;
use bigbrotr_core::session::Status;
use bigbrotr_core::time::Partition;
use bigbrotr_core::{Access, EventId, Method, SessionId, Window};
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::Message;

use super::{Answer, History, Outcomes, Read, Request, Sub};
use crate::actor::{
    Fit, IdOutcome, Judged, LocalSet, Note, Report, Room, Running, SAMPLE_MAX, Took, stop_signal,
    write,
};
use crate::addr::Table;
use crate::dial::{Resolve, Socket};
use crate::msg::{ClientMsg, Filter, RelayMsg};
use crate::neg::{self, Client, ListPermit, Local, NegError, Step};
use crate::refused;
use crate::walk::EVENT_BYTES_START;

/// A piece of at most this many seconds that the relay still refuses for its size ends the session `refused_size`;
/// a cut by count makes no piece shorter.
const HOUR: u64 = 3_600;
/// The most time of the relay that one reconciliation takes, summed over its answers, while others wait for the room
/// that it holds (start value, docs/spec/flow.md#neg-lists).
const TURN: Duration = Duration::from_secs(600);
/// A session that waits for the room of its lists looks this often whether the credit is gone.
const CREDIT_LOOK: Duration = Duration::from_secs(1);
/// The attempts of the need sample: an id not served by the last is not served (docs/spec/collect.md#spot-checks).
const NEED_ATTEMPTS: usize = 3;
/// The reservation of the answers of the three samples: one event of the p95 size per id
/// (docs/spec/collect.md#spot-checks, docs/spec/flow.md#permits, item 3).
const SAMPLE_BYTES: usize = 3 * SAMPLE_MAX * EVENT_BYTES_START;

/// A part of the asked window on `created_at`, with the relay's `COUNT` of it once asked.
#[derive(Clone, Copy, Debug)]
pub(super) struct Piece {
    pub(super) w: Window,
    pub(super) count: Option<Count>,
}

/// The pieces of a session that it has not asked yet. A stack: the newest is last, so it goes first.
struct Todo {
    pieces: Vec<Piece>,
    /// What the session asks: its range of history, or the newest month of it once the answer did not fit in one list
    /// (docs/spec/collect.md#ranges).
    w: Window,
    /// The window can rise to a month: it is no revisit.
    by_month: bool,
    fit: Fit,
}

impl Todo {
    fn new(w: Window, by_month: bool) -> Todo {
        Todo {
            pieces: vec![Piece { w, count: None }],
            w,
            by_month,
            fit: Fit::Whole,
        }
    }

    /// The newest month of a range of several months, whole, takes the place of the range: `false` when there is one
    /// month, or a revisit. Such a range is one piece until then, so nothing of it was taken. `fit`: why it falls.
    fn falls(&mut self, fit: Fit) -> bool {
        let month = Partition::of(self.w.t_to.saturating_sub(1)).start();
        if !self.by_month || month <= self.w.t_from {
            return false;
        }
        self.fit = fit;
        self.w.t_from = month;
        self.pieces = vec![Piece {
            w: self.w,
            count: None,
        }];
        true
    }

    /// `parts` of the piece out, the oldest first, go before the other pieces. The first cut of a range of several
    /// months leaves its newest month alone.
    fn cut(&mut self, parts: Vec<Piece>) {
        if parts.len() > 1 {
            if self.falls(Fit::Cut) {
                return;
            }
            if self.fit == Fit::Whole {
                self.fit = Fit::Cut;
            }
        }
        self.pieces.extend(parts);
    }
}

/// The relay's `COUNT` of a piece.
#[derive(Clone, Copy, Debug)]
pub(super) struct Count {
    n: u64,
    /// NIP-45 marks it `approximate`: it sizes a cut and proves nothing.
    approximate: bool,
}

impl Piece {
    /// The whole hours of the piece, at least 1: the most pieces a cut by count makes of it.
    fn hours(&self) -> u64 {
        (self.length() / HOUR).max(1)
    }

    /// No cut for size makes the piece shorter.
    fn shortest(&self) -> bool {
        self.length() <= HOUR
    }

    /// Its length in seconds.
    fn length(&self) -> u64 {
        self.w.t_to - self.w.t_from
    }

    /// Its newest `length` seconds, at least one, after the rest of it: the stack of the session takes the newest first.
    /// The piece itself when it is no longer.
    fn newest(self, length: u64) -> Vec<Piece> {
        let at = self.w.t_to.saturating_sub(length.max(1));
        if at <= self.w.t_from {
            return vec![self];
        }
        let part = |t_from, t_to| Piece {
            w: Window { t_from, t_to },
            count: None,
        };
        vec![part(self.w.t_from, at), part(at, self.w.t_to)]
    }

    /// The size of the relay's set in the piece, when its count proves it (docs/spec/collect.md#nip77, "Windows").
    /// A relay cuts `COUNT` at a limit of its own and answers that one number for every set above it, so a count
    /// below `top`, the largest count of the session, is below the limit, and 0 is no limit. A count that none
    /// exceeds can be the limit: it proves nothing.
    fn size(&self, top: u64) -> Option<u64> {
        self.count
            .filter(|c| !c.approximate && (c.n == 0 || c.n < top))
            .map(|c| c.n)
    }

    /// `k` pieces of equal length, the oldest first, so that the stack of the session takes the newest first; none is
    /// empty while `k` is at most the length.
    fn cut(&self, k: u64) -> Vec<Piece> {
        let span = u128::from(self.w.t_to - self.w.t_from);
        let k = u128::from(k).clamp(1, span.max(1));
        let at = |i: u128| self.w.t_from + u64::try_from(span * i / k).unwrap_or(0);
        (0..k)
            .map(|i| Piece {
                w: Window {
                    t_from: at(i),
                    t_to: at(i + 1),
                },
                count: None,
            })
            .collect()
    }
}

/// `n` × `a` ÷ `b`; `u64::MAX` for a `b` of 0.
fn scaled(n: u64, a: u64, b: u64) -> u64 {
    let of = (u128::from(n) * u128::from(a)).checked_div(u128::from(b));
    of.and_then(|x| u64::try_from(x).ok()).unwrap_or(u64::MAX)
}

/// What sizes the next piece of a session (docs/spec/collect.md#nip77, "Pieces"): the room that collect says is left
/// for ids without a body, and what the pieces that it took named.
struct Sized {
    room: u64,
    /// The need ids of the pieces taken, and those of them without a body.
    named: u64,
    wanted: u64,
    /// The last piece taken: its length and its need ids.
    last: Option<(u64, u64)>,
}

impl Sized {
    fn new(room: u64) -> Sized {
        Sized {
            room,
            named: 0,
            wanted: 0,
            last: None,
        }
    }

    /// Collect took a piece of `length` with `named` need ids.
    fn took(&mut self, length: u64, named: u64, took: &Took) {
        self.room = took.room;
        self.named = self.named.saturating_add(named);
        self.wanted = self.wanted.saturating_add(took.wanted);
        self.last = Some((length, named));
    }

    /// The need ids whose bodies the room takes at the share of missing bodies so far.
    fn at_share(&self) -> u64 {
        scaled(self.room, self.named, self.wanted)
    }

    /// The most ids new here that the next piece may name by its `COUNT`: what the room takes with no body known; after
    /// a piece also twice as many as it named, up to what the room takes at the share of missing bodies so far.
    fn most(&self) -> u64 {
        let more = self
            .last
            .map_or(0, |(_, named)| named.saturating_mul(2).min(self.at_share()));
        self.room.max(more)
    }

    /// The most length of the next piece on a relay with no `COUNT`, or after a piece without an answer, by the same rule
    /// on the density of the last piece; `None` for no limit.
    fn length(&self) -> Option<u64> {
        let (length, named) = self.last?;
        Some(
            length
                .saturating_mul(2)
                .min(scaled(length, self.at_share(), named))
                .max(1),
        )
    }

    /// Half of the room of the session is used, or there was none.
    fn half_used(&self) -> bool {
        self.wanted >= self.room
    }
}

/// The length of the newest part of `p`, a piece of which `room` ids of `ids` find room: that share of it, and at most
/// half of it, so that a set that lies in bursts is not asked again and again a little shorter.
fn shorter(p: &Piece, room: u64, ids: u64) -> u64 {
    scaled(p.length(), room, ids).min(p.length() / 2).max(1)
}

/// How a `COUNT` ended.
enum Counted {
    Of(Count),
    /// No count from this relay: a `CLOSED`, a `NOTICE`, silence, or a `COUNT` that breaks NIP-45. The session goes
    /// on without `COUNT`, with whole pieces and halving.
    Unsupported,
    /// The socket ended before an answer.
    Lost,
    End(Status),
}

/// The spot check of one session while it asks.
struct Check<'a> {
    sub: &'a mut Sub,
    r: &'a mut Running,
    outcomes: Outcomes,
    /// A have or a held-elsewhere id was served.
    inconsistent: bool,
}

/// How the reconciliation of one piece ended.
pub(super) enum Reconciled {
    Done {
        need: Vec<EventId>,
        have: Vec<(EventId, u64)>,
        remote_ids: u64,
        /// The largest `NEG-MSG` payload of the relay, in bytes before hex: the probe measures the frame limit by it.
        largest: u64,
        /// The `NEG-MSG`s of the relay.
        rounds: u32,
        /// The room of the two lists.
        room: ListPermit,
    },
    /// The lists passed their room, or the relay took more than `TURN`: the piece is too large to reconcile here.
    Above,
    /// `NEG-ERR blocked`, with the largest set the relay serves when it names it.
    Blocked(Option<u64>),
    /// Nothing within the silence limit; the socket is gone.
    Silent,
    End(Status),
}

impl<R: Resolve + Send + Sync + 'static> History<R> {
    /// One window of a NIP-77 relay against `local`: its session opens, the pieces are reconciled newest first, as
    /// a walk goes back from the end of its window, and the session ends with `remote_ids` summed over those that collect
    /// took.
    /// With `Shared::samples` the answers of its samples hold a history permit to the end, but for the waits of
    /// `Standing`; at credit 0 before that permit comes, the session ends `no_credit`.
    pub(super) async fn sync(
        &mut self,
        w: Window,
        session: SessionId,
        local: LocalSet,
        note: Option<Note>,
    ) {
        // The kinds of the history sessions when they are listed (docs/spec/config.md#filters): collect gives a local
        // set of those kinds only, so a local id of another kind is no `have` id.
        let asks = local.asks.unwrap_or_else(|| self.ctx.history.now());
        let no_kind = asks.kinds().is_some_and(|k| k.is_empty());
        let mut s = self
            .open_window(w, (session, None), Method::Neg, asks, note)
            .await;
        if no_kind {
            // No history kind is kept (each kept kind is ephemeral, or none is): no `COUNT` and no `NEG-OPEN`, as a walk
            // of no kind asks no page (`Walk::new`), since some relays read `"kinds":[]` as every kind. The window holds
            // nothing to ask, so the session covers it, with the note of its kinds, and asks no sample.
            if w.t_from < w.t_to {
                s.window = w;
            }
            let ended = self.ctx.shared.clock.unix_ms();
            self.ctx.end(s, Status::Ok, ended).await;
            return;
        }
        let room = local.room;
        let local = Local::from(local.ids);
        if self.ctx.shared.samples {
            // The answers of the samples are reserved from the start, so the checks go out at credit 0 too, on a socket
            // that needs no dial (docs/spec/collect.md#spot-checks).
            self.samples.bytes = u64::try_from(SAMPLE_BYTES).unwrap_or(u64::MAX);
        }
        let ended = match self.reserve(0).await {
            Err(answer) => Err(unsent(&answer)),
            Ok(_) => {
                let todo = Todo::new(w, note.is_none());
                self.pieces(todo, (&local, room), session, &mut s).await
            }
        };
        self.set_max(self.ctx.shared.limits.message_max);
        // The spot checks take the reservation; every other end gives it back. The local set goes with it: no later
        // step reads it, and the end of the session can wait for room in the channel of collect.
        drop(local);
        let answers = std::mem::take(&mut self.samples).permit;
        let status = match (ended, answers) {
            (Ok(stretch), answers) => {
                let checked = match answers {
                    Some(answers) if !stretch.is_empty() => {
                        self.spot(session, stretch, &mut s, answers).await
                    }
                    _ => Status::Ok,
                };
                if checked == Status::Ok && !stretch.is_empty() {
                    s.window = stretch;
                }
                checked
            }
            (Err(status), _) => status,
        };
        self.credit(&None);
        let ended = self.ctx.shared.clock.unix_ms();
        self.ctx.end(s, status, ended).await;
    }

    /// The answer of collect on a reply; `Err`: `stop`, or collect ended.
    async fn reply<T>(&mut self, given: oneshot::Receiver<T>) -> Result<T, Status> {
        tokio::select! {
            biased;
            () = stop_signal(&mut self.stopped) => Err(Status::Interrupted),
            given = given => given.map_err(|_| Status::Interrupted),
        }
    }

    /// The pieces of `w`, the newest first, each sized by the room of the session and by its `COUNT`, and reconciled:
    /// the stretch of those that collect took, the whole window when it took every one. `Err`: the status of a session
    /// that covers nothing. An empty window asks nothing.
    async fn pieces(
        &mut self,
        mut todo: Todo,
        (local, room): (&Local, Room),
        session: SessionId,
        s: &mut Running,
    ) -> Result<Window, Status> {
        let w = todo.w;
        if w.is_empty() {
            return Ok(w);
        }
        let mut stretch = Window {
            t_from: w.t_to,
            t_to: w.t_to,
        };
        if room.ids == 0 {
            return Ok(stretch);
        }
        let mut sized = Sized::new(room.ids);
        if let Some(first) = room.first
            && let Some(p) = todo.pieces.pop()
        {
            todo.cut(p.newest(first));
        }
        // The largest set that the relay serves: strfry's `maxSyncEvents`, until a `NEG-ERR` names a lower one.
        let mut cap = u64::try_from(self.ctx.shared.limits.neg_set_max).unwrap_or(u64::MAX);
        // The most ids that the two lists of a piece keep before the piece is cut.
        let kept = u64::try_from(self.kept().0.max(1)).unwrap_or(u64::MAX);
        let mut counts = true;
        // The largest count, not approximate, that the relay answered in this session.
        let mut top = 0;
        // The largest set that the relay reconciled in this session.
        let mut served = 0;
        // No piece is longer than half of one that the relay left without an answer.
        let mut longest = u64::MAX;
        while let Some(mut p) = todo.pieces.pop() {
            s.filter.since = Some(todo.w.t_from);
            // Until it took every piece.
            s.fit = match todo.fit {
                Fit::Whole => Fit::Cut,
                fit => fit,
            };
            // After a silence the pieces grow from the hour that follows it, also with `COUNT`: at most one more silence
            // finds the length that the relay serves, and the session fits the connections that history has in a row.
            let grows = !counts || longest < u64::MAX;
            let by_room = if grows { sized.length() } else { None };
            let length = by_room.map_or(longest, |l| l.min(longest));
            if p.length() > length {
                todo.cut(p.newest(length));
                continue;
            }
            if counts && p.count.is_none() {
                match self.count(&p, Some(s)).await {
                    Counted::Of(c) => {
                        p.count = Some(c);
                        if !c.approximate {
                            top = top.max(c.n);
                        }
                        // The ids that only the relay can have, at least: they come as need ids, and what
                        // the lists or the room cannot keep is cut before its first round.
                        let ours = u64::try_from(local.within(p.w).len()).unwrap_or(u64::MAX);
                        let new = c.n.saturating_sub(ours);
                        let k = c.n.div_ceil(cap).max(new.div_ceil(kept)).min(p.hours());
                        let most = sized.most();
                        let length = if new > most {
                            shorter(&p, most, new)
                        } else {
                            u64::MAX
                        };
                        if length < p.length() / k.max(1) {
                            todo.cut(p.newest(length));
                            continue;
                        }
                        if k > 1 {
                            todo.cut(p.cut(k));
                            continue;
                        }
                    }
                    Counted::Unsupported => {
                        counts = false;
                        todo.pieces.push(p);
                        continue;
                    }
                    Counted::Lost => return Err(Status::Interrupted),
                    Counted::End(status) => return Err(status),
                }
            }
            match self.reconcile(&p, local, s).await {
                Reconciled::Done {
                    need,
                    have,
                    remote_ids,
                    mut room,
                    ..
                } => {
                    let named = u64::try_from(need.len()).unwrap_or(u64::MAX);
                    let piece = Report::Piece {
                        session,
                        window: p.w,
                        count: p.count.map(|c| c.n),
                        need: named,
                        have: u64::try_from(have.len()).unwrap_or(u64::MAX),
                    };
                    let of_need = room.split(need.len());
                    let of_have = room.split(have.len());
                    // What the lists did not fill goes back before the reports, which can wait for collect.
                    drop(room);
                    served = served.max(remote_ids);
                    let (reply, took) = oneshot::channel();
                    let list = Report::Need {
                        session,
                        window: p.w,
                        local: u64::try_from(local.within(p.w).len()).unwrap_or(u64::MAX),
                        shared: local.oldest_beside(p.w, &have),
                        remote_ids,
                        ids: need,
                        room: of_need,
                        reply,
                    };
                    self.ctx.report(list).await;
                    let took = self.reply(took).await?;
                    if !took.taken {
                        if took.room == 0 || !stretch.is_empty() {
                            return Ok(stretch);
                        }
                        // A second is not cut: the window goes to pages (docs/spec/collect.md#nip77, "Pieces").
                        if p.length() == 1 {
                            return Err(Status::RefusedSize);
                        }
                        sized.room = took.room;
                        let length = shorter(&p, took.room, took.wanted);
                        todo.cut(p.newest(length));
                        continue;
                    }
                    if !have.is_empty() {
                        let list = Report::Have {
                            session,
                            ids: have,
                            room: of_have,
                        };
                        self.ctx.report(list).await;
                    }
                    self.ctx.report(piece).await;
                    s.remote_ids = s.remote_ids.saturating_add(remote_ids);
                    stretch.t_from = p.w.t_from;
                    sized.took(p.length(), named, &took);
                    if sized.half_used() && !todo.pieces.is_empty() {
                        return Ok(stretch);
                    }
                }
                // A range of several months: the relay is asked its newest month before it is taken at its word.
                Reconciled::Blocked(_) | Reconciled::Above if todo.falls(Fit::Cut) => {
                    note(&p, "months");
                }
                Reconciled::Silent if todo.falls(Fit::Silent) => note(&p, "silence"),
                Reconciled::Blocked(max) => {
                    // The relay's own numbers rule out the size: the refusal is for the age of the window. It needs
                    // proof, since `refused_age` asks nothing further back. An empty piece is at most `served`.
                    let age = |p: &Piece, top: u64| {
                        p.size(top)
                            .is_some_and(|n| n <= served || max.is_some_and(|m| n <= m))
                    };
                    if age(&p, top) {
                        // The set can grow past the proof between its `COUNT` and its `NEG-OPEN`: its count of now
                        // must prove it again. One request, at the end of the session.
                        match self.count(&p, Some(s)).await {
                            Counted::Of(c) => {
                                p.count = Some(c);
                                if !c.approximate {
                                    top = top.max(c.n);
                                }
                                if age(&p, top) {
                                    return Err(Status::RefusedAge);
                                }
                            }
                            // No count now: no proof, and the piece is cut as one refused for its size.
                            Counted::Unsupported => counts = false,
                            Counted::Lost => return Err(Status::Interrupted),
                            Counted::End(status) => return Err(status),
                        }
                    }
                    if p.shortest() {
                        return Err(Status::RefusedSize);
                    }
                    if let Some(m) = max {
                        cap = cap.min(m.max(1));
                    }
                    let k = match (p.count, max) {
                        (Some(c), Some(_)) => c.n.div_ceil(cap).min(p.hours()).max(2),
                        _ => 2,
                    };
                    note(&p, "blocked");
                    todo.cut(p.cut(k));
                }
                Reconciled::Above if p.shortest() => return Err(Status::RefusedSize),
                Reconciled::Above => {
                    note(&p, "lists");
                    todo.cut(p.cut(2));
                }
                // The relay needs longer than the silence limit for so large a set, or it is down: its newest hour
                // tells which, at the cost of one more silence.
                Reconciled::Silent if p.shortest() => return Err(Status::Interrupted),
                Reconciled::Silent => {
                    note(&p, "silence");
                    longest = (p.length() / 2).max(HOUR);
                    todo.cut(p.newest(HOUR));
                }
                Reconciled::End(status) => return Err(status),
            }
        }
        s.fit = todo.fit;
        Ok(todo.w)
    }

    /// The relay's `COUNT` of `w` for `Handle::count`: `reply` drops when the request did not go out or was refused.
    pub(super) async fn count_of(&mut self, w: Window, reply: oneshot::Sender<Option<u64>>) {
        let counted = self.count(&Piece { w, count: None }, None).await;
        self.set_max(self.ctx.shared.limits.message_max);
        let _ = match counted {
            Counted::Of(c) => reply.send(Some(c.n)),
            Counted::Unsupported | Counted::Lost => reply.send(None),
            Counted::End(_) => return,
        };
    }

    /// The relay's `COUNT` of the piece, inside the host ceiling, for the NIP-77 session `s`; with none, its messages
    /// count in the next session.
    async fn count(&mut self, p: &Piece, mut s: Option<&mut Running>) -> Counted {
        if let Err(status) = self.may_ask() {
            return Counted::End(status);
        }
        let sub = self.sub().id;
        let msg = ClientMsg::Count {
            sub: sub.clone(),
            filter: Filter {
                kinds: (s.as_ref())
                    .map_or_else(|| self.ctx.history.now().kinds(), |s| s.kinds.asked()),
                since: Some(p.w.t_from),
                until: Some(p.w.t_to - 1),
                limit: None,
            },
        };
        let method = s.as_ref().map_or(Method::Req, |s| s.method);
        let mut socket = match self
            .request(msg.encode(), method, s.as_deref_mut(), &mut None)
            .await
        {
            Ok(socket) => socket,
            Err(status) => return Counted::End(status),
        };
        let mut deadline = self.deadline();
        let mut none = None;
        loop {
            let read = self
                .read(&mut socket, s.as_deref_mut(), &mut none, &mut deadline)
                .await;
            let (text, _permit) = match read {
                Read::Text(text, permit, _) => (text, permit),
                Read::Silent => {
                    // The socket is sound: the relay only does not answer `COUNT`.
                    self.keep(socket);
                    return Counted::Unsupported;
                }
                // At credit 0 the answer does not wait for credit, and the socket drops with it.
                Read::NoCredit => return Counted::End(Status::NoCredit),
                Read::Closed | Read::Limit => return Counted::Lost,
                Read::Stopped => return Counted::End(Status::Interrupted),
                Read::Unsent(answer) => return Counted::End(unsent(&answer)),
            };
            let answer = match RelayMsg::parse_neg(&text) {
                Ok(RelayMsg::Count {
                    sub: of,
                    count,
                    approximate,
                }) if of == sub => Counted::Of(Count {
                    n: count,
                    approximate,
                }),
                // A refusal pauses the host (docs/spec/collect.md#backoff); any other `CLOSED` or `NOTICE` makes a
                // relay without `COUNT`.
                Ok(RelayMsg::Closed {
                    sub: of,
                    message,
                    params,
                }) if of == sub => {
                    let answer = refused::Answer::Closed {
                        message: &message,
                        params: params.as_deref(),
                    };
                    if self.ctx.refused(&answer).await {
                        Counted::End(Status::Refused)
                    } else {
                        Counted::Unsupported
                    }
                }
                // The `COUNT` has no other answer yet: its answer ends this read.
                Ok(RelayMsg::Notice { message }) => {
                    let answer = refused::Answer::Notice {
                        text: &message,
                        answered: false,
                    };
                    if self.ctx.refused(&answer).await {
                        Counted::End(Status::Refused)
                    } else {
                        Counted::Unsupported
                    }
                }
                // A `COUNT` or a `NOTICE` that is not of its shape is still the answer.
                Err(_) if matches!(RelayMsg::kind(&text).as_deref(), Some("COUNT" | "NOTICE")) => {
                    Counted::Unsupported
                }
                // A late frame of an earlier request.
                _ => continue,
            };
            self.keep(socket);
            return answer;
        }
    }

    /// The most ids that the lists of a reconciliation keep before its piece is cut, and at 1 h, where no cut is left:
    /// there the largest set of a window, or the whole share.
    fn kept(&self) -> (usize, usize) {
        let limits = &self.ctx.shared.limits;
        let most = limits.neg_set_max.min(self.ctx.shared.lists.ids());
        (limits.neg_kept_max.min(most), most)
    }

    /// Room for `ids` ids in the share of the lists, behind the sessions that wait already. A session that waits holds
    /// no history permit, so the one with the room gets the permits of its rounds. The history socket is read
    /// meanwhile, each frame with a permit of its own bytes that goes with it: the relay gets its pongs and keeps the
    /// socket open. One that the relay closes is gone, and the session keeps its place. `Err`: `no_credit` at credit 0,
    /// `interrupted` at `stop`.
    async fn lists(&mut self, ids: usize, s: &mut Running) -> Result<ListPermit, Status> {
        let lists = self.ctx.shared.lists.clone();
        if let Some(room) = lists.try_take(ids) {
            return Ok(room);
        }
        // Set aside for the wait: `Ctx::take` takes the reservation of the samples again with each frame.
        let samples = std::mem::take(&mut self.samples).bytes;
        self.credit(&None);
        let clock = self.ctx.shared.clock.clone();
        let mut socket = self.socket.take();
        let turn = lists.take(ids);
        tokio::pin!(turn);
        let got = loop {
            let mut look = clock.now() + CREDIT_LOOK;
            let read = async {
                match socket.as_mut() {
                    Some(socket) => self.read(socket, Some(s), &mut None, &mut look).await,
                    None => tokio::select! {
                        biased;
                        () = stop_signal(&mut self.stopped) => Read::Stopped,
                        () = clock.sleep(CREDIT_LOOK) => Read::Silent,
                    },
                }
            };
            let read = tokio::select! {
                biased;
                room = &mut turn => break Ok(room),
                read = read => read,
            };
            match read {
                Read::Stopped => return Err(Status::Interrupted),
                // No request is out, so none goes out again.
                Read::Closed | Read::Limit | Read::Unsent(_) => socket = None,
                // A late frame of an earlier request, or none.
                Read::Text(..) | Read::Silent | Read::NoCredit => {}
            }
            if self.ctx.pool.credit().get() == 0 {
                break Err(Status::NoCredit);
            }
        };
        self.samples.bytes = samples;
        if let Some(socket) = socket {
            self.keep(socket);
        }
        got
    }

    /// The history socket and the room for the lists of a reconciliation of `ids` ids. The dial comes first and holds
    /// nothing, as it can wait for a connection (`History::open`), and so does the wait for the ceiling of the host and for a
    /// hold of collect. The slot itself comes with the request, after the room: it counts the request at the time that
    /// it is given. When the relay closed the socket while the session waited for our room, one more dial goes out with
    /// the room in hand, so the wait was not for nothing, for at most the time of an answer.
    async fn room(&mut self, ids: usize, s: &mut Running) -> Result<ListPermit, Status> {
        let socket = self
            .open(Some(s), &mut None)
            .await
            .map_err(|a| unsent(&a))?;
        self.keep(socket);
        let free = self.unheld(Table::history_request_room).await;
        free.ok_or(Status::Interrupted)?;
        // The pause of the host, or credit 0, that came during the wait.
        self.may_ask()?;
        let room = self.lists(ids, s).await?;
        if self.socket.is_none() {
            let (clock, silent) = (self.ctx.shared.clock.clone(), self.ctx.silent());
            let socket = tokio::select! {
                biased;
                socket = self.dial() => socket.map_err(|a| unsent(&a))?,
                () = clock.sleep(silent) => return Err(Status::Interrupted),
            };
            self.keep(socket);
        }
        Ok(room)
    }

    /// The reconciliation of the piece against the local ids inside it. One whose lists pass `neg_kept_max` is
    /// `Above`; at 1 h, where no cut makes it smaller, it runs once more with all the room that it can get.
    pub(super) async fn reconcile(
        &mut self,
        p: &Piece,
        local: &Local,
        s: &mut Running,
    ) -> Reconciled {
        let (kept, most) = self.kept();
        match self.rounds(p, local, s, kept).await {
            Reconciled::Above if p.shortest() && kept < most => {
                self.rounds(p, local, s, most).await
            }
            reconciled => reconciled,
        }
    }

    /// One reconciliation of the piece whose lists keep at most `kept` ids. Its `NEG-OPEN` counts in the host ceiling,
    /// its `NEG-MSG` rounds do not; each goes out with the permit for its answer: twice the last answer, at most
    /// the NIP-77 message limit (docs/spec/flow.md#permits, item 3). At credit 0 that permit does not come, and an
    /// answer past it is not read: `no_credit`.
    async fn rounds(
        &mut self,
        p: &Piece,
        local: &Local,
        s: &mut Running,
        kept: usize,
    ) -> Reconciled {
        if let Err(status) = self.may_ask() {
            return Reconciled::End(status);
        }
        // Held to the end of the reconciliation, whatever ends it.
        let room = match self.room(kept, s).await {
            Ok(room) => room,
            Err(status) => return Reconciled::End(status),
        };
        // A frame goes out as hex: two bytes for each of its own.
        let frame = self.frame_limit.min(self.ctx.message_room() / 2);
        let Ok(mut client) = Client::new(p.w, local.clone(), frame, kept) else {
            return Reconciled::End(Status::Interrupted);
        };
        let sub = client.sub().to_owned();
        let most = self.ctx.shared.limits.neg_message_max;
        let mut reserve = match self.reserve(most).await {
            Ok(permit) => Some(permit),
            Err(answer) => return Reconciled::End(unsent(&answer)),
        };
        let open = client.open(s.kinds.asked()).encode();
        let mut socket = match self.request(open, Method::Neg, Some(s), &mut reserve).await {
            Ok(socket) => socket,
            Err(status) => return Reconciled::End(status),
        };
        // No frame of the relay came since our last NIP-77 frame: a close or a `NOTICE` now answers that frame.
        let mut fresh = true;
        // A frame of the reconciliation came: the `NEG-OPEN`, the request, is answered, so a `NOTICE` refuses nothing.
        let mut answered = false;
        let mut deadline = self.deadline();
        let mut largest = 0;
        let mut rounds = 0u32;
        // The time that the relay took for its answers.
        let mut turn = Duration::ZERO;
        loop {
            let (text, frame) = match self
                .read(&mut socket, Some(s), &mut reserve, &mut deadline)
                .await
            {
                Read::Text(text, permit, _) => (text, permit),
                Read::Closed => {
                    if fresh {
                        self.halve();
                    }
                    return Reconciled::End(Status::Interrupted);
                }
                Read::Silent => {
                    self.ctx.silence();
                    return Reconciled::Silent;
                }
                // At credit 0 a frame past the reservation is not read, and the socket drops with it.
                Read::NoCredit => return Reconciled::End(Status::NoCredit),
                Read::Unsent(answer) => return Reconciled::End(unsent(&answer)),
                Read::Limit | Read::Stopped => {
                    return Reconciled::End(Status::Interrupted);
                }
            };
            let answers = std::mem::replace(&mut fresh, false);
            let msg = match RelayMsg::parse_neg(&text).map_err(|_| RelayMsg::kind(&text)) {
                Ok(msg @ (RelayMsg::NegMsg { .. } | RelayMsg::NegErr { .. })) => msg,
                Ok(RelayMsg::Notice { message }) => {
                    // A `NOTICE` of the refused class while the `NEG-OPEN` waits refuses it
                    // (docs/spec/collect.md#backoff, rule 5): the relay may still hold the reconciliation, so it is
                    // closed. A refusal says nothing of the frame size, so it leaves the frame limit.
                    let answer = refused::Answer::Notice {
                        text: &message,
                        answered,
                    };
                    if self.ctx.refused(&answer).await {
                        self.neg_close(socket, &sub).await;
                        return Reconciled::End(Status::Refused);
                    }
                    if answers {
                        self.halve();
                    }
                    continue;
                }
                // Its subscription is unread: the frame of a reconciliation that cannot go on.
                Err(Some(kind)) if kind == "NEG-MSG" || kind == "NEG-ERR" => {
                    self.neg_close(socket, &sub).await;
                    return Reconciled::End(Status::Interrupted);
                }
                // A `NOTICE` that is not of its shape refuses nothing.
                Err(Some(kind)) if kind == "NOTICE" => {
                    if answers {
                        self.halve();
                    }
                    continue;
                }
                // A late frame of an earlier request.
                _ => continue,
            };
            match &msg {
                RelayMsg::NegMsg { sub: of, payload } if *of == sub => {
                    largest = largest.max(u64::try_from(payload.len()).unwrap_or(u64::MAX));
                    rounds = rounds.saturating_add(1);
                    s.cost.pages += 1;
                }
                RelayMsg::NegErr { sub: of, .. } if *of == sub => {}
                // A late frame of an earlier reconciliation.
                _ => continue,
            }
            answered = true;
            // Our own waits moved the deadline, so they are not in the time of the answer.
            let now = self.ctx.shared.clock.now();
            turn += (now + self.ctx.silent()).saturating_sub(deadline);
            let step = client.on_msg(&msg);
            // The frame goes before any wait for the next answer: sessions that each kept one while they wait for the
            // pool would wait for each other.
            let read = text.len();
            drop(msg);
            drop((text, frame));
            match step {
                Step::Send(_) if turn > TURN => {
                    self.neg_close(socket, &sub).await;
                    return Reconciled::Above;
                }
                // The rounds of an open reconciliation are no new requests: no host pause stops them, and the permit
                // of each answer waits for room under the credit. At credit 0 it does not come: the relay still holds
                // the reconciliation, which is closed.
                Step::Send(next) => {
                    drop(reserve.take());
                    let permit = match self.reserve(read.saturating_mul(2).min(most)).await {
                        Ok(permit) => permit,
                        Err(answer) => {
                            if matches!(answer, Answer::NoPermit) {
                                self.neg_close(socket, &sub).await;
                            }
                            return Reconciled::End(unsent(&answer));
                        }
                    };
                    // A `NEG-MSG` is a request of its own for the budget: what the answer before it did not read
                    // goes back, and its first take is its permit.
                    socket.ws.get_mut().settle();
                    let Some(take) = self.budget(permit.bytes()).await else {
                        return Reconciled::End(Status::Interrupted);
                    };
                    reserve = Some(permit);
                    if write(&mut socket, Message::text(next.encode()))
                        .await
                        .is_err()
                    {
                        return Reconciled::End(Status::Interrupted);
                    }
                    if let Some(take) = take {
                        socket.ws.get_mut().allow(take);
                    }
                    fresh = true;
                    deadline = self.deadline();
                }
                Step::Done {
                    need,
                    have,
                    remote_ids,
                } => {
                    // A complete NIP-77 round is a successful request (docs/spec/collect.md#backoff).
                    self.ctx.shared.table.on_success(&self.ctx.url);
                    self.neg_close(socket, &sub).await;
                    return Reconciled::Done {
                        need,
                        have,
                        remote_ids,
                        largest,
                        rounds,
                        room,
                    };
                }
                Step::Blocked { max, .. } => {
                    // The relay closed the subscription with its `NEG-ERR` (NIP-77).
                    self.keep(socket);
                    return Reconciled::Blocked(max);
                }
                // A `NEG-ERR` closes the reconciliation as a `CLOSED` closes a subscription (NIP-77), and with
                // `rate-limited:` it refuses as one: the host pauses.
                Step::Error(NegError::Closed { reason }) => {
                    self.keep(socket);
                    let answer = refused::Answer::Closed {
                        message: &reason,
                        params: None,
                    };
                    let status = if self.ctx.refused(&answer).await {
                        Status::Refused
                    } else {
                        Status::Interrupted
                    };
                    return Reconciled::End(status);
                }
                Step::Error(NegError::TooManyIds) => {
                    self.neg_close(socket, &sub).await;
                    return Reconciled::Above;
                }
                Step::Error(_) => {
                    self.neg_close(socket, &sub).await;
                    return Reconciled::End(Status::Interrupted);
                }
            }
        }
    }

    /// The spot checks of the `stretch` that a session finished (docs/spec/collect.md#spot-checks): collect gives the
    /// ids of its three samples on the reply of `Report::Samples`, and the actor asks them by id on one subscription,
    /// each answer read out of `answers`, the reservation of the session: also at credit 0, where a message past it
    /// ends the request (`Answer::Budget`). The first request asks the three samples together. Collect gets what came of
    /// each id (`Report::Checked`), judges the need ids, and can name more of them (`Judged::Ask`), which are asked with
    /// permits of their own. The copies are `req` copies of the session, as the bodies of a fetch: their sightings stay
    /// whatever the status. The status of the session: `violation` by the verdict of collect, else `inconsistent` for a
    /// served have or held-elsewhere id, else `ok`. A request that cannot go out ends it as one of the walk: `refused` in
    /// a host pause or at a refusal, `no_credit` at credit 0 with the reservation spent or given back for a dial
    /// (`History::open`), `interrupted` for a failed dial or send and at `stop`; the 1% rule `violation`.
    async fn spot(
        &mut self,
        session: SessionId,
        stretch: Window,
        s: &mut Running,
        answers: Permit,
    ) -> Status {
        let (reply, given) = oneshot::channel();
        let samples = Report::Samples {
            session,
            window: stretch,
            cut: stretch.t_from > s.filter.since.unwrap_or(0),
            reply,
        };
        self.ctx.report(samples).await;
        let given = tokio::select! {
            biased;
            () = stop_signal(&mut self.stopped) => return Status::Interrupted,
            given = given => given.unwrap_or_default(),
        };
        // The three samples of one month go out in one request.
        let each = SAMPLE_MAX.min(self.ctx.ids_per_request() / 3).max(1);
        let mut need = given.need;
        need.truncate(each);
        // The have and the held-elsewhere ids: asked once. Those of the other months of a range follow the first
        // request.
        let mut once = given.have;
        once.extend(given.elsewhere);
        let more = once.split_off(once.len().min(2 * each));
        let at = self.ctx.shared.clock.unix_ms();
        let mut r = self
            .ctx
            .running(session, Access::Anon, Method::Req, Filter::default(), at);
        r.asked = s.asked;
        let mut sub = self.sub();
        let mut check = Check {
            sub: &mut sub,
            r: &mut r,
            outcomes: Outcomes::default(),
            inconsistent: false,
        };
        let mut reserve = Some(answers);
        let mut asked = self.ask_ids(need, once, &mut check, &mut reserve).await;
        drop(reserve);
        if asked.is_ok() {
            asked = self.ask_months(&more, &mut check).await;
        }
        let status = loop {
            let outcomes = std::mem::take(&mut check.outcomes);
            let status = match asked {
                Err(status) => {
                    self.checked(session, outcomes).await;
                    break status;
                }
                Ok(()) if outcomes.0.is_empty() => Status::Ok,
                Ok(()) => {
                    let (reply, judged) = oneshot::channel();
                    let checked = Report::Checked {
                        session,
                        ids: outcomes.0,
                        reply: Some(reply),
                    };
                    self.ctx.report(checked).await;
                    match self.reply(judged).await {
                        Err(status) => break status,
                        Ok(Judged::Violation) => break Status::Violation,
                        Ok(Judged::Passed) => Status::Ok,
                        // A served have or held-elsewhere id fails the session already.
                        Ok(Judged::Ask(_)) if check.inconsistent => Status::Ok,
                        Ok(Judged::Ask(more)) => {
                            asked = self.ask_more(&more, &mut check).await;
                            continue;
                        }
                    }
                }
            };
            break if check.inconsistent {
                Status::Inconsistent
            } else {
                status
            };
        };
        s.takes(r);
        if matches!(status, Status::Ok | Status::Inconsistent) {
            self.ask_targets(session, &mut sub, s).await;
        }
        self.unsubscribe(&sub).await;
        status
    }

    /// The have and the held-elsewhere ids of a range of several months that the first request had no place for, each
    /// asked once, as many a request as the relay takes. All of them, also after one served: each month with a served
    /// id is asked again alone.
    async fn ask_months(&mut self, more: &[EventId], check: &mut Check<'_>) -> Result<(), Status> {
        for ids in more.chunks(self.ctx.ids_per_request()) {
            let bytes = ids.len().saturating_mul(EVENT_BYTES_START);
            let mut reserve = Some(self.reserve(bytes).await.map_err(|a| unsent(&a))?);
            self.ask_ids(Vec::new(), ids.to_vec(), check, &mut reserve)
                .await?;
        }
        Ok(())
    }

    /// The need ids that collect names after its sample, as many a request as the relay takes, each with a permit for
    /// its answer.
    /// An answer that leaves its ids not checkable stops the others: the ids asked so far give the verdict.
    async fn ask_more(&mut self, more: &[EventId], check: &mut Check<'_>) -> Result<(), Status> {
        for ids in more.chunks(self.ctx.ids_per_request()) {
            let bytes = ids.len().saturating_mul(EVENT_BYTES_START);
            let mut reserve = Some(self.reserve(bytes).await.map_err(|a| unsent(&a))?);
            self.ask_ids(ids.to_vec(), Vec::new(), check, &mut reserve)
                .await?;
            let last = check.outcomes.0.last();
            if last.is_some_and(|c| c.outcome == IdOutcome::NotCheckable) {
                break;
            }
        }
        Ok(())
    }

    /// Asks `need` and `once` by id in one request; then the need ids that it did not serve again, up to `NEED_ATTEMPTS`
    /// answers that serve none of them: an answer that served some can be a cut (docs/spec/collect.md#class, "Limits from
    /// measurement"). A copy that passes admission proves its id served, whatever ends the answer; a `CLOSED` that
    /// refuses nothing (`auth-required:`, `restricted:` or another prefix) and an answer with no `EOSE` (silence, a
    /// closed socket, a message above the limit) leave the ids of the request not checkable. `Err`: another end stopped
    /// the session.
    async fn ask_ids(
        &mut self,
        mut need: Vec<EventId>,
        mut once: Vec<EventId>,
        check: &mut Check<'_>,
        reserve: &mut Option<Permit>,
    ) -> Result<(), Status> {
        let (mut attempts, mut asked) = (0, false);
        let mut left = IdOutcome::NotServed;
        let mut ended = Ok(());
        while attempts < NEED_ATTEMPTS && !(need.is_empty() && once.is_empty()) {
            let ids: Vec<EventId> = need.iter().chain(&once).copied().collect();
            let (answer, served) = self.by_ids(ids, check.sub, check.r, reserve).await;
            let at = check.r.sent_ms;
            if let Some(served) = &served {
                asked = true;
                check.inconsistent |= once.iter().any(|id| served.contains(id));
                check.outcomes.once(&once, served, &answer, at);
                once.clear();
                let before = need.len();
                let came = need.extract_if(.., |id| served.contains(id));
                check.outcomes.add(came, IdOutcome::Served, at);
                // Some of the need ids: the relay can have cut the answer, so the ids left count no attempt.
                if need.len() == before {
                    attempts += 1;
                }
            }
            left = IdOutcome::NotCheckable;
            match answer {
                Answer::Eose => {
                    left = IdOutcome::NotServed;
                    continue;
                }
                Answer::Closed(_) => {}
                Answer::Lost if !self.stopping() => {}
                Answer::Lost | Answer::Unsent => ended = Err(Status::Interrupted),
                Answer::Violation => {
                    // The 1% rule ends an answer whose bodies failed the verification: those ids were not served.
                    left = IdOutcome::NotServed;
                    ended = Err(Status::Violation);
                }
                Answer::Refused { .. } | Answer::Paused => ended = Err(Status::Refused),
                Answer::Budget | Answer::NoPermit => ended = Err(Status::NoCredit),
            }
            break;
        }
        if asked {
            check.outcomes.add(need, left, check.r.sent_ms);
        }
        ended
    }

    /// The message limit of the history socket, when it is open.
    fn set_max(&mut self, max: usize) {
        if let Some(socket) = self.socket.as_mut() {
            socket.ws.get_mut().set_max(max);
        }
    }

    /// Whether a new request may go out: a host pause that stops it is a refusal (docs/spec/collect.md#backoff), and
    /// no credit is `no_credit`.
    fn may_ask(&self) -> Result<(), Status> {
        if self.paused() {
            Err(Status::Refused)
        } else if self.ctx.pool.credit().get() == 0 {
            Err(Status::NoCredit)
        } else {
            Ok(())
        }
    }

    /// A `COUNT` or a `NEG-OPEN` for the session `s` of `method`, that reads its answer from `reserve` (`History::send`).
    /// `Err`: `refused` for a refused upgrade (the host pause began), for a pause that the dial met, or for one that began
    /// while the request waited for its slot (the socket stays); `no_credit` when the permits that the dial gave back do
    /// not come back at credit 0, or when the credit fell to 0 while the request waited for its slot, as a new request
    /// does not go out at credit 0 (`may_ask`; the socket stays); else `interrupted`: the dial or the send failed, or
    /// `stop`, and the socket is gone.
    async fn request(
        &mut self,
        text: String,
        method: Method,
        s: Option<&mut Running>,
        reserve: &mut Option<Permit>,
    ) -> Result<Socket, Status> {
        let request = Request {
            text,
            method,
            neg: true,
        };
        let sent = self.send(request, s, reserve).await;
        sent.map_err(|answer| unsent(&answer))
    }

    /// `NEG-CLOSE` of a reconciliation that the relay still holds; a send that fails drops the socket.
    async fn neg_close(&mut self, mut socket: Socket, sub: &str) {
        let close = ClientMsg::NegClose {
            sub: sub.to_owned(),
        };
        if write(&mut socket, Message::text(close.encode()))
            .await
            .is_ok()
        {
            self.keep(socket);
        }
    }

    /// The relay closed the socket or sent a `NOTICE` that refuses nothing right after one of our NIP-77 frames: the
    /// frame limit halves, down to the smallest the negentropy reference takes (docs/spec/collect.md#class).
    fn halve(&mut self) {
        let min = usize::try_from(neg::FRAME_MIN).unwrap_or(usize::MAX);
        self.frame_limit = (self.frame_limit / 2).max(min);
    }
}

/// A piece that the session asks again in shorter ones, and why.
fn note(p: &Piece, why: &str) {
    tracing::debug!(t_from = p.w.t_from, t_to = p.w.t_to, why, "piece cut");
}

/// The status of a session whose request did not go out for `answer`: `refused` in a host pause or at a refusal,
/// `no_credit` with no permit at credit 0, else `interrupted` (a failed dial, `stop`).
fn unsent(answer: &Answer) -> Status {
    match answer {
        Answer::Refused { .. } | Answer::Paused => Status::Refused,
        Answer::NoPermit => Status::NoCredit,
        _ => Status::Interrupted,
    }
}
