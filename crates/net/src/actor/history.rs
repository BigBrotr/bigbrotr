//! The history queue of one actor (docs/spec/collect.md#req-walk, rule 5): one history socket per relay, one
//! subscription at a time on it, the windows and body fetches in turn, at most one request in flight. Every request waits for
//! room under the ceiling of its host (rule 6), and every message read holds a history permit (docs/spec/flow.md#permits).

use std::time::Duration;

use bigbrotr_core::permit::PoolKind;
use bigbrotr_core::session::Status;
use bigbrotr_core::{EventId, Method, Received, SessionId, Window};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::{self, Message, error::CapacityError};

use super::{Ctx, GOODBYE_WAIT, Report, Running, SEND_WAIT, closed_status, stop_signal};
use crate::addr::Kind;
use crate::dial::{self, Resolve, Socket};
use crate::msg::{ClientMsg, Filter, RelayMsg};

/// The history socket closes after this long without work (docs/spec/collect.md#limits).
const IDLE: Duration = Duration::from_secs(600);
/// A body fetch asks at most this many ids in one filter (docs/spec/collect.md#nip77).
const IDS_PER_FILTER: usize = 500;

/// One item of the queue.
pub(super) enum Work {
    Window {
        w: Window,
        session: SessionId,
    },
    Fetch {
        ids: Vec<EventId>,
        session: SessionId,
    },
}

pub(super) struct History<R> {
    ctx: Ctx<R>,
    queue: mpsc::UnboundedReceiver<Work>,
    stopped: watch::Receiver<Option<super::Stop>>,
    socket: Option<Socket>,
    /// The number of the last subscription id. Each request has its own id: a relay can still send an `EVENT` of a
    /// subscription after its `EOSE`, or a `CLOSED` in answer to its `CLOSE`, and such a frame must not count for the
    /// next request.
    subs: u64,
}

/// How a request ended other than at its `EOSE`: the status of its session, and the instant.
struct End {
    status: Status,
    at: i64,
}

impl<R: Resolve + Send + Sync + 'static> History<R> {
    pub(super) fn new(
        ctx: Ctx<R>,
        queue: mpsc::UnboundedReceiver<Work>,
        stopped: watch::Receiver<Option<super::Stop>>,
    ) -> Self {
        Self {
            ctx,
            queue,
            stopped,
            socket: None,
            subs: 0,
        }
    }

    /// Takes the work in turn until `stop`, the end of the `Handle`, or the end of collect.
    pub(super) async fn run(mut self) {
        loop {
            let open = self.socket.is_some();
            let work = tokio::select! {
                // A stop wins over queued work: the work that waits is dropped unasked.
                biased;
                () = stop_signal(&mut self.stopped) => None,
                () = self.ctx.sink.closed() => None,
                w = self.queue.recv() => w,
                () = self.ctx.shared.clock.sleep(IDLE), if open => {
                    self.close().await;
                    continue;
                }
            };
            match work {
                Some(Work::Window { w, session }) => self.window(w, session).await,
                Some(Work::Fetch { ids, session }) => self.fetch(&ids, session).await,
                None => break,
            }
        }
        self.close().await;
    }

    /// One window: its session opens, asks the window with one `REQ` and ends. The request checks nothing, so the
    /// written window is empty (docs/spec/collect.md#sessions, "Partial coverage, one rule"); the asked window is in
    /// the filter. The walk and NIP-77 replace the single request.
    async fn window(&mut self, w: Window, session: SessionId) {
        // `since` and `until` are both included: `[t_from, t_to)` ends at `t_to` − 1.
        let filter = Filter {
            since: Some(w.t_from),
            until: Some(w.t_to.saturating_sub(1)),
            limit: None,
        };
        let at = self.ctx.shared.clock.unix_ms();
        let nothing = Window {
            t_from: w.t_to,
            t_to: w.t_to,
        };
        let mut s = self
            .ctx
            .open(session, Method::Req, filter, None, at, nothing)
            .await;
        let end = match self
            .request(|sub| ClientMsg::Req { sub, filter }, &mut s)
            .await
        {
            Ok(at) => End {
                status: Status::Interrupted,
                at,
            },
            Err(end) => end,
        };
        self.ctx.end(s, end.status, end.at).await;
    }

    /// Bodies by id for `session`, one filter of at most 500 ids at a time. The copies are `req` copies of
    /// `session`; its row, with the counts of the fetch, belongs to the NIP-77 session that asked for the ids.
    async fn fetch(&mut self, ids: &[EventId], session: SessionId) {
        let at = self.ctx.shared.clock.unix_ms();
        let empty = Window { t_from: 0, t_to: 0 };
        let mut s = self
            .ctx
            .running(session, Method::Req, Filter::default(), None, at, empty);
        for chunk in ids.chunks(IDS_PER_FILTER) {
            let req = |sub| ClientMsg::ReqIds {
                sub,
                ids: chunk.to_vec(),
            };
            if self.request(req, &mut s).await.is_err() {
                return;
            }
        }
    }

    /// One request on a new history subscription, `req` of its id, read to its `EOSE`, after which the subscription
    /// is closed: `Ok` with the instant of the `EOSE`. On any other end the socket goes, but after a `CLOSED`, which
    /// ends only the subscription.
    async fn request(
        &mut self,
        req: impl FnOnce(String) -> ClientMsg,
        s: &mut Running,
    ) -> Result<i64, End> {
        let clock = self.ctx.shared.clock.clone();
        let interrupted = |at| End {
            status: Status::Interrupted,
            at,
        };
        let mut socket = match self.socket.take() {
            Some(socket) => socket,
            None => self
                .dial()
                .await
                .ok_or_else(|| interrupted(clock.unix_ms()))?,
        };
        tokio::select! {
            biased;
            () = stop_signal(&mut self.stopped) => return Err(interrupted(clock.unix_ms())),
            _slot = self.ctx.shared.table.request(&self.ctx.url) => {}
        }
        self.subs += 1;
        let id = format!("h{}", self.subs);
        if send(&mut socket, req(id.clone()).encode()).await.is_err() {
            return Err(interrupted(clock.unix_ms()));
        }
        let silent = Duration::from_secs(u64::from(self.ctx.shared.limits.silent_s));
        loop {
            let frame = tokio::select! {
                biased;
                () = stop_signal(&mut self.stopped) => return Err(interrupted(clock.unix_ms())),
                f = socket.ws.next() => Some(f),
                () = clock.sleep(silent) => None,
            };
            let at = clock.unix_ms();
            let text = match frame {
                Some(Some(Ok(Message::Text(text)))) => Bytes::from(text),
                // A ping gets its pong from the WebSocket layer; a binary frame is no NIP-01 message.
                Some(Some(Ok(
                    Message::Ping(_) | Message::Pong(_) | Message::Binary(_) | Message::Frame(_),
                ))) => continue,
                Some(Some(Err(tungstenite::Error::Capacity(CapacityError::MessageTooLong {
                    ..
                })))) => {
                    s.message_limit = true;
                    return Err(interrupted(at));
                }
                // Silence, a close, or a socket error: the request ends where it got to.
                None | Some(None | Some(Ok(Message::Close(_)) | Err(_))) => {
                    return Err(interrupted(at));
                }
            };
            let permit = tokio::select! {
                biased;
                () = stop_signal(&mut self.stopped) => return Err(interrupted(clock.unix_ms())),
                p = self.ctx.permit(PoolKind::History, text.len()) => p,
            };
            let Some(permit) = permit else {
                // Larger than the whole history pool: it can never be held, like a message above the limit.
                s.message_limit = true;
                return Err(interrupted(at));
            };
            s.frame(text.len());
            match RelayMsg::parse(&text) {
                Ok(RelayMsg::Event { sub, event }) if sub == id => {
                    let r = Received {
                        relay: self.ctx.relay,
                        session: s.id,
                        method: s.method,
                        raw: text.slice_ref(event),
                        recv_ms: at,
                    };
                    match s.admit(&r, &self.ctx.shared.limits) {
                        Ok(Some(copy)) => self.ctx.report(Report::Copy { copy, permit }).await,
                        Ok(None) => {}
                        Err(()) => {
                            return Err(End {
                                status: Status::Violation,
                                at,
                            });
                        }
                    }
                }
                Ok(RelayMsg::Eose { sub }) if sub == id => {
                    s.pages += 1;
                    let close = ClientMsg::Close { sub: id };
                    if send(&mut socket, close.encode()).await.is_ok() {
                        self.socket = Some(socket);
                    }
                    return Ok(at);
                }
                Ok(RelayMsg::Closed { sub, message }) if sub == id => {
                    self.socket = Some(socket);
                    return Err(End {
                        status: closed_status(&message),
                        at,
                    });
                }
                // A `NOTICE`, a frame of an earlier request or of no request of ours, or no NIP-01 message: counted, then
                // dropped.
                _ => {}
            }
        }
    }

    /// The history socket of the relay, on its own place of the per-address table. `None`: the dial failed or
    /// `stop` came first.
    async fn dial(&mut self) -> Option<Socket> {
        let s = &self.ctx.shared;
        let dialled = tokio::select! {
            biased;
            () = stop_signal(&mut self.stopped) => return None,
            d = dial::dial(&self.ctx.url, &s.guard, s.resolver.as_ref(), &s.table, Kind::Other, s.limits.message_max) => d,
        };
        match dialled {
            Ok(open) => Some(open.socket),
            Err(e) => {
                tracing::debug!(relay = self.ctx.relay.0, reason = %e, "history dial failed");
                None
            }
        }
    }

    /// The history socket closes; its place in the per-address table returns when it drops.
    async fn close(&mut self) {
        if let Some(mut socket) = self.socket.take() {
            let _ = tokio::time::timeout(GOODBYE_WAIT, socket.ws.close(None)).await;
        }
    }
}

/// A send under the limit of every send of the actor (`SEND_WAIT`); on `Err` the caller drops the socket.
async fn send(socket: &mut Socket, text: String) -> Result<(), ()> {
    match tokio::time::timeout(SEND_WAIT, socket.ws.send(Message::text(text))).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) | Err(_) => Err(()),
    }
}
