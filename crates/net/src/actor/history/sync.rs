//! The NIP-77 session of one window (docs/spec/collect.md#nip77, "Windows"), on the history socket of the actor.
//! A `COUNT` sizes each piece of the window before its `NEG-OPEN`; a piece above the largest set the relay serves is
//! cut by its count, and a piece that the relay refuses with `NEG-ERR blocked` is cut by the maximum it names, else
//! halved, down to 1 h. A `blocked` that the relay's own numbers show is not for size is for age: the piece's proven
//! size is at most the maximum the relay names, or at most a set it reconciled in the session. A count proves a size
//! only when it is 0 or below another count of the session, since relays cut `COUNT` at a limit that no answer names.
//! Each piece is one reconciliation of `neg::Client`, and its lists go to collect as `Need` and `Have`, then its
//! bounds, its `COUNT` and the sizes of its lists as `Piece`. A refusal of a `COUNT`, a `NEG-OPEN` or the dial of the
//! history socket pauses the host (`Ctx::refused`) and ends the session `refused`. The session is all or nothing: it
//! ends `ok` with the asked window only when every piece completed, and at the first piece that does not, it ends
//! with that status and covers nothing.

use std::time::Duration;

use bigbrotr_core::permit::{Permit, PoolKind};
use bigbrotr_core::session::Status;
use bigbrotr_core::{EventId, Method, SessionId, Window};
use bytes::Bytes;
use futures_util::StreamExt;
use tokio_tungstenite::tungstenite::Message;

use super::{Answer, AtZero, Carved, History, starving};
use crate::actor::{LocalSet, Report, Running, request, stop_signal, write};
use crate::dial::{Resolve, Socket};
use crate::limit::Mark;
use crate::msg::{self, Filter};
use crate::neg::{self, Client, ClientMsg, NegError, Step};
use crate::refused;

/// A piece of at most this many seconds that the relay still refuses for its size ends the session `refused_size`;
/// a cut by count makes no piece shorter.
const HOUR: u64 = 3_600;
/// The bytes of one id of the local set in RAM: its `created_at` and the id (docs/spec/flow.md#permits, item 4).
const LOCAL_ID_BYTES: usize = 40;

/// A part of the asked window, `[from, to)` on `created_at`, with the relay's `COUNT` of it once asked.
#[derive(Clone, Copy, Debug)]
pub(super) struct Piece {
    pub(super) from: u64,
    pub(super) to: u64,
    pub(super) count: Option<Count>,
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
        ((self.to - self.from) / HOUR).max(1)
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
        let span = u128::from(self.to - self.from);
        let k = u128::from(k).clamp(1, span.max(1));
        let at = |i: u128| self.from + u64::try_from(span * i / k).unwrap_or(0);
        (0..k)
            .map(|i| Piece {
                from: at(i),
                to: at(i + 1),
                count: None,
            })
            .collect()
    }
}

/// How a `COUNT` ended.
enum Counted {
    Of(Count),
    /// No count from this relay: a `CLOSED`, a `NOTICE`, silence, or a `COUNT` that breaks NIP-45. The session goes
    /// on without `COUNT`, with whole pieces and halving.
    Unsupported,
    End(Status),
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
    },
    /// `NEG-ERR blocked`, with the largest set the relay serves when it names it.
    Blocked(Option<u64>),
    End(Status),
}

/// One read of the history socket during the session.
enum Read {
    /// A text frame and the permit of its bytes.
    Text(Bytes, Permit),
    /// No answer within `silent_s` of the request.
    Silent,
    /// The relay closed the socket, or it failed.
    Closed,
    /// A message above the limit, or one larger than the whole history pool.
    Limit,
    Stopped,
}

impl<R: Resolve + Send + Sync + 'static> History<R> {
    /// One window of a NIP-77 relay against `local`: its session opens, the pieces are reconciled newest first, as
    /// a walk goes back from the end of its window, and the session ends with `remote_ids` summed over its pieces.
    /// The local set holds a history permit to the end; a set that leaves no room in the whole history pool for one
    /// answer beside it can never run: `budget`, as with no credit at the start.
    pub(super) async fn sync(&mut self, w: Window, session: SessionId, mut local: LocalSet) {
        let asked = Filter {
            kinds: None,
            since: Some(w.t_from),
            until: Some(w.t_to.saturating_sub(1)),
            limit: None,
        };
        let nothing = Window {
            t_from: w.t_to,
            t_to: w.t_to,
        };
        let at = self.ctx.shared.clock.unix_ms();
        let mut s = self
            .ctx
            .open(session, Method::Neg, asked, None, at, nothing)
            .await;
        // Sorted, so the slice of a piece is found by its bounds; no id twice, which the negentropy set refuses.
        local.0.sort_unstable();
        local.0.dedup();
        let held = local.0.len().saturating_mul(LOCAL_ID_BYTES);
        let pool = usize::try_from(self.ctx.pool.size(PoolKind::History)).unwrap_or(usize::MAX);
        let no_room = held.saturating_add(self.ctx.shared.limits.neg_message_max) > pool;
        let status = if no_room || self.ctx.pool.credit().get() == 0 {
            Status::Budget
        } else {
            match self.reserve(held).await {
                Some(held) => {
                    self.local = held.bytes();
                    let status = self.pieces(w, &local.0, session, &mut s).await;
                    self.local = 0;
                    status
                }
                None => Status::Interrupted,
            }
        };
        drop(local);
        self.credit(&None);
        if let Some(socket) = self.socket.as_mut() {
            socket
                .ws
                .get_mut()
                .set_max(self.ctx.shared.limits.message_max);
        }
        let ended = self.ctx.shared.clock.unix_ms();
        if status == Status::Ok && w.t_from < w.t_to {
            s.window = w;
        }
        self.ctx.end(s, status, ended).await;
    }

    /// The pieces of `w`, each sized by `COUNT` and reconciled; the status of the session. An empty window asks
    /// nothing.
    async fn pieces(
        &mut self,
        w: Window,
        local: &[(u64, EventId)],
        session: SessionId,
        s: &mut Running,
    ) -> Status {
        if w.t_from >= w.t_to {
            return Status::Ok;
        }
        // A stack: the newest piece is last, so it goes first.
        let mut todo = vec![Piece {
            from: w.t_from,
            to: w.t_to,
            count: None,
        }];
        // The largest set that the relay serves: strfry's `maxSyncEvents`, until a `NEG-ERR` names a lower one.
        let mut cap = u64::try_from(neg::SET_MAX).unwrap_or(u64::MAX);
        let mut counts = true;
        // The largest count, not approximate, that the relay answered in this session.
        let mut top = 0;
        // The largest set that the relay reconciled in this session.
        let mut served = 0;
        while let Some(mut p) = todo.pop() {
            if counts && p.count.is_none() {
                match self.count(&p).await {
                    Counted::Of(c) => {
                        p.count = Some(c);
                        if !c.approximate {
                            top = top.max(c.n);
                        }
                        let k = c.n.div_ceil(cap).min(p.hours());
                        if k > 1 {
                            todo.extend(p.cut(k));
                            continue;
                        }
                    }
                    Counted::Unsupported => counts = false,
                    Counted::End(status) => return status,
                }
            }
            match self.reconcile(&p, local, s).await {
                Reconciled::Done {
                    need,
                    have,
                    remote_ids,
                    ..
                } => {
                    let piece = Report::Piece {
                        session,
                        window: Window {
                            t_from: p.from,
                            t_to: p.to,
                        },
                        count: p.count.map(|c| c.n),
                        need: u64::try_from(need.len()).unwrap_or(u64::MAX),
                        have: u64::try_from(have.len()).unwrap_or(u64::MAX),
                    };
                    if !need.is_empty() {
                        self.ctx.report(Report::Need { session, ids: need }).await;
                    }
                    if !have.is_empty() {
                        self.ctx.report(Report::Have { session, ids: have }).await;
                    }
                    self.ctx.report(piece).await;
                    s.remote_ids = s.remote_ids.saturating_add(remote_ids);
                    served = served.max(remote_ids);
                }
                Reconciled::Blocked(max) => {
                    // The relay's own numbers rule out the size: the refusal is for the age of the window. It needs
                    // proof, since `refused_age` asks nothing further back. An empty piece is at most `served`.
                    let age = p
                        .size(top)
                        .is_some_and(|n| n <= served || max.is_some_and(|m| n <= m));
                    if age {
                        return Status::RefusedAge;
                    }
                    if p.to - p.from <= HOUR {
                        return Status::RefusedSize;
                    }
                    if let Some(m) = max {
                        cap = cap.min(m.max(1));
                    }
                    let k = match (p.count, max) {
                        (Some(c), Some(_)) => c.n.div_ceil(cap).min(p.hours()).max(2),
                        _ => 2,
                    };
                    todo.extend(p.cut(k));
                }
                Reconciled::End(status) => return status,
            }
        }
        Status::Ok
    }

    /// The relay's `COUNT` of the piece, inside the host ceiling.
    async fn count(&mut self, p: &Piece) -> Counted {
        if let Err(status) = self.may_ask() {
            return Counted::End(status);
        }
        let sub = self.sub();
        let msg = ClientMsg::Count {
            sub: sub.clone(),
            since: p.from,
            until: p.to - 1,
        };
        let mut socket = match self.request(msg.encode(), 0).await {
            Ok(socket) => socket,
            Err(status) => return Counted::End(status),
        };
        let mut deadline = self.deadline();
        let mut none = None;
        loop {
            let (text, _permit) = match self.read(&mut socket, None, &mut none, &mut deadline).await
            {
                Read::Text(text, permit) => (text, permit),
                Read::Silent => {
                    // The socket is sound: the relay only does not answer `COUNT`.
                    self.keep(socket);
                    return Counted::Unsupported;
                }
                Read::Closed | Read::Limit | Read::Stopped => {
                    return Counted::End(Status::Interrupted);
                }
            };
            let answer = match neg::kind(&text).as_deref() {
                Some("COUNT") => match neg::count(&text) {
                    Ok(c) if c.sub == sub => Counted::Of(Count {
                        n: c.count,
                        approximate: c.approximate,
                    }),
                    Ok(_) => continue,
                    Err(_) => Counted::Unsupported,
                },
                // A refusal pauses the host (docs/spec/collect.md#backoff); any other `CLOSED` or `NOTICE` makes a
                // relay without `COUNT`.
                Some("CLOSED") => match msg::RelayMsg::parse(&text) {
                    Ok(msg::RelayMsg::Closed {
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
                    _ => continue,
                },
                // The `COUNT` has no other answer yet: its answer ends this read.
                Some("NOTICE") => match msg::RelayMsg::parse(&text) {
                    Ok(msg::RelayMsg::Notice { message }) => {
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
                    _ => Counted::Unsupported,
                },
                // A late frame of an earlier request.
                _ => continue,
            };
            self.keep(socket);
            return answer;
        }
    }

    /// One reconciliation of the piece against the local ids inside it. Its `NEG-OPEN` counts in the host ceiling,
    /// its `NEG-MSG` rounds do not; each goes out with the permit for its answer: twice the last answer, at most
    /// the NIP-77 message limit (docs/spec/flow.md#permits, item 3). `messages` and `bytes` count the `NEG-OPEN` and
    /// `NEG-MSG` frames both ways, the traffic of the bytes per remote id (docs/spec/collect.md#nip77).
    pub(super) async fn reconcile(
        &mut self,
        p: &Piece,
        local: &[(u64, EventId)],
        s: &mut Running,
    ) -> Reconciled {
        if let Err(status) = self.may_ask() {
            return Reconciled::End(status);
        }
        let first = local.partition_point(|(at, _)| *at < p.from);
        let end = local.partition_point(|(at, _)| *at < p.to);
        let ids = local[first..end].to_vec();
        let Ok(mut client) = Client::new(p.from..p.to, ids, self.frame_limit) else {
            return Reconciled::End(Status::Interrupted);
        };
        let sub = client.sub().to_owned();
        let most = self.ctx.shared.limits.neg_message_max;
        let Some(permit) = self.reserve(most).await else {
            return Reconciled::End(Status::Interrupted);
        };
        let mut reserve = Some(permit);
        let open = client.open().encode();
        let sent = open.len();
        let mut socket = match self
            .request(open, reserve.as_ref().map_or(0, Permit::bytes))
            .await
        {
            Ok(socket) => socket,
            Err(status) => return Reconciled::End(status),
        };
        s.frame(sent);
        s.sent = Some(self.ctx.shared.clock.now());
        // No frame of the relay came since our last NIP-77 frame: a close or a `NOTICE` now answers that frame.
        let mut fresh = true;
        // A frame of the reconciliation came: the `NEG-OPEN`, the request, is answered, so a `NOTICE` refuses nothing.
        let mut answered = false;
        let mut deadline = self.deadline();
        let mut largest = 0;
        let mut rounds = 0u32;
        loop {
            let (text, _permit) = match self
                .read(&mut socket, Some(s), &mut reserve, &mut deadline)
                .await
            {
                Read::Text(text, permit) => (text, permit),
                Read::Closed => {
                    if fresh {
                        self.halve();
                    }
                    return Reconciled::End(Status::Interrupted);
                }
                Read::Silent => {
                    self.ctx.silence();
                    return Reconciled::End(Status::Interrupted);
                }
                Read::Limit | Read::Stopped => {
                    return Reconciled::End(Status::Interrupted);
                }
            };
            let answers = std::mem::replace(&mut fresh, false);
            match neg::kind(&text).as_deref() {
                Some("NEG-MSG" | "NEG-ERR") => {}
                Some("NOTICE") => {
                    if answers {
                        self.halve();
                    }
                    // A `NOTICE` of the refused class while the `NEG-OPEN` waits refuses it
                    // (docs/spec/collect.md#backoff, rule 5): the relay may still hold the reconciliation, so it is
                    // closed.
                    if let Ok(msg::RelayMsg::Notice { message }) = msg::RelayMsg::parse(&text) {
                        let answer = refused::Answer::Notice {
                            text: &message,
                            answered,
                        };
                        if self.ctx.refused(&answer).await {
                            self.neg_close(socket, &sub).await;
                            return Reconciled::End(Status::Refused);
                        }
                    }
                    continue;
                }
                // A late frame of an earlier request.
                _ => continue,
            }
            let Ok(msg) = neg::RelayMsg::parse(&text) else {
                // Its subscription is unread: the frame of a reconciliation that cannot go on.
                self.neg_close(socket, &sub).await;
                return Reconciled::End(Status::Interrupted);
            };
            match &msg {
                neg::RelayMsg::Msg { sub: of, payload } if *of == sub => {
                    s.frame(text.len());
                    largest = largest.max(u64::try_from(payload.len()).unwrap_or(u64::MAX));
                    rounds = rounds.saturating_add(1);
                }
                neg::RelayMsg::Err { sub: of, .. } if *of == sub => {}
                // A late frame of an earlier reconciliation.
                _ => continue,
            }
            answered = true;
            match client.on_msg(&msg) {
                // The rounds of an open reconciliation are no new requests: no host pause and no lack of credit stops
                // them, while the permit of each answer waits for room under the credit.
                Step::Send(next) => {
                    drop(reserve.take());
                    let Some(permit) = self.reserve(text.len().saturating_mul(2).min(most)).await
                    else {
                        return Reconciled::End(Status::Interrupted);
                    };
                    // A `NEG-MSG` is a request of its own for the budget: what the answer before it did not read
                    // goes back, and its first take is its permit.
                    socket.ws.get_mut().settle();
                    let Some(take) = self.budget(permit.bytes()).await else {
                        return Reconciled::End(Status::Interrupted);
                    };
                    reserve = Some(permit);
                    let next = next.encode();
                    s.frame(next.len());
                    if write(&mut socket, Message::text(next)).await.is_err() {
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
                    // A complete NIP-77 round: the next refusal of the host starts a new run
                    // (docs/spec/collect.md#backoff).
                    self.ctx.shared.table.on_success(&self.ctx.url);
                    self.neg_close(socket, &sub).await;
                    return Reconciled::Done {
                        need,
                        have,
                        remote_ids,
                        largest,
                        rounds,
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
                Step::Error(_) => {
                    self.neg_close(socket, &sub).await;
                    return Reconciled::End(Status::Interrupted);
                }
            }
        }
    }

    /// Whether a new request may go out: a host pause that stops it is a refusal (docs/spec/collect.md#backoff), and
    /// no credit is `budget`.
    fn may_ask(&self) -> Result<(), Status> {
        if self.paused() {
            Err(Status::Refused)
        } else if self.ctx.pool.credit().get() == 0 {
            Err(Status::Budget)
        } else {
            Ok(())
        }
    }

    /// A `COUNT` or a `NEG-OPEN`: on the history socket, dialled when there is none, with the NIP-77 message limit,
    /// after its first take of `reserved` bytes from the bandwidth budget and the slot of the host ceiling. `Err`:
    /// `refused` for a refused upgrade (the host pause began), or for a pause that began while the request waited for
    /// its slot (the socket stays); else `interrupted`: the dial or the send failed, or `stop`, and the socket is gone.
    async fn request(&mut self, text: String, reserved: u64) -> Result<Socket, Status> {
        let mut socket = match self.socket.take() {
            Some(socket) => socket,
            None => self.dial().await.map_err(|answer| match answer {
                Answer::Refused { .. } => Status::Refused,
                _ => Status::Interrupted,
            })?,
        };
        let most = self.ctx.shared.limits.neg_message_max;
        let received = self.ctx.shared.table.metrics().received(Method::Neg);
        let limit = socket.ws.get_mut();
        limit.set_max(most);
        limit.count(received);
        let Some(take) = self.budget(reserved).await else {
            return Err(Status::Interrupted);
        };
        let Some(slot) = self.slot().await else {
            return Err(Status::Interrupted);
        };
        let Ok(slot) = slot else {
            self.keep(socket);
            return Err(Status::Refused);
        };
        request(&mut socket, slot, text)
            .await
            .map_err(|()| Status::Interrupted)?;
        if let Some(take) = take {
            socket.ws.get_mut().allow(take);
        }
        Ok(socket)
    }

    /// The clock time by which the answer to the request just sent must come: `silent_s` from now. Frames that are
    /// not that answer do not move it, so a relay that sends other frames cannot hold the session open.
    fn deadline(&self) -> Duration {
        let silent = Duration::from_secs(u64::from(self.ctx.shared.limits.silent_s));
        self.ctx.shared.clock.now() + silent
    }

    /// The next text frame before `deadline`, with the permit of its bytes out of `reserve`. A dropped message above
    /// the limit counts in `s`, when given, as in a walk. A wait for the budget moves `deadline` for the caller too, so
    /// the read after a late frame of an earlier request does not start past it.
    async fn read(
        &mut self,
        socket: &mut Socket,
        s: Option<&mut Running>,
        reserve: &mut Option<Permit>,
        deadline: &mut Duration,
    ) -> Read {
        let clock = self.ctx.shared.clock.clone();
        self.credit(reserve);
        let silent = Duration::from_secs(u64::from(self.ctx.shared.limits.silent_s));
        let text = loop {
            let wait = deadline.saturating_sub(clock.now());
            let starved = socket.ws.get_ref().starved();
            let frame = tokio::select! {
                biased;
                () = stop_signal(&mut self.stopped) => return Read::Stopped,
                f = socket.ws.next() => Some(f),
                () = clock.sleep(wait) => None,
            };
            // A wait for the budget is not silence: the silence clock starts again after it.
            if frame.is_none() && starving(socket, starved) {
                *deadline = clock.now() + silent;
                continue;
            }
            match frame {
                Some(Some(Ok(Message::Text(text)))) => {
                    self.ctx.served(text.len());
                    break Bytes::from(text);
                }
                // A mark of `limit::Limit`: the `Head` of a message above the limit.
                Some(Some(Ok(Message::Binary(_)))) => {
                    let limit = socket.ws.get_mut();
                    if let (Some(s), Some(Mark::Head { bytes, .. })) = (s, limit.mark()) {
                        s.messages += 1;
                        s.bytes = s
                            .bytes
                            .saturating_add(bytes)
                            .saturating_add(limit.unmarked());
                        s.message_limit = true;
                    }
                    return Read::Limit;
                }
                Some(Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)))) => {}
                None => return Read::Silent,
                Some(None | Some(Ok(Message::Close(_)) | Err(_))) => return Read::Closed,
            }
        };
        let permit = tokio::select! {
            biased;
            () = stop_signal(&mut self.stopped) => return Read::Stopped,
            p = self.ctx.carve(reserve, text.len(), AtZero::Wait) => p,
        };
        match permit {
            Carved::Permit(permit) => Read::Text(text, permit),
            // `NoCredit` does not come: a round waits for credit.
            Carved::TooLarge | Carved::NoCredit => Read::Limit,
        }
    }

    /// `NEG-CLOSE` of a reconciliation that the relay still holds; a send that fails drops the socket.
    async fn neg_close(&mut self, mut socket: Socket, sub: &str) {
        let close = ClientMsg::Close {
            sub: sub.to_owned(),
        };
        if write(&mut socket, Message::text(close.encode()))
            .await
            .is_ok()
        {
            self.keep(socket);
        }
    }

    /// The relay closed the socket or sent a `NOTICE` right after one of our NIP-77 frames: the frame limit halves,
    /// down to the smallest the negentropy reference takes (docs/spec/collect.md#class).
    fn halve(&mut self) {
        let min = usize::try_from(neg::FRAME_MIN).unwrap_or(usize::MAX);
        self.frame_limit = (self.frame_limit / 2).max(min);
    }
}
