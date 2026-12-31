//! One comparison by NIP-77: the ids that the relay has in a piece of time against those that are known there. It keeps both
//! lists in memory until collect has read them, so it runs only with room for them, and waits for that room with no other
//! memory held: readings that each kept some while they wait for more would wait for each other.

use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::reading::Reason;
use bigbrotr_core::refusal::Closed;
use bigbrotr_core::{EventId, Kind, Method, Window};
use tokio_tungstenite::tungstenite::Message;

use super::{Answer, History, Read, Request};
use crate::actor::{Running, stop_signal, write};
use crate::addr::Table;
use crate::dial::{Resolve, Socket};
use crate::listing::Compared;
use crate::msg::{ClientMsg, RelayMsg};
use crate::neg::{Client, FRAME_MIN, ListPermit, Local, NegError, Step};
use crate::refused;

/// The most time of the relay that one comparison takes while others wait for the room that it holds (start value).
const TURN: Duration = Duration::from_secs(600);
/// Who waits for the room looks this often whether the credit is gone.
const LOOK: Duration = Duration::from_secs(1);
/// A relay that does not know NIP-77 says so in a `NOTICE`, and nothing else comes (start value).
const AFTER_NOTICE: Duration = Duration::from_secs(3);

pub(super) enum Listed {
    Is {
        /// The relay has them and they are not known there.
        need: Vec<EventId>,
        /// They are known there and the relay has them no more.
        have: Vec<EventId>,
        /// That of the two lists.
        room: ListPermit,
        rounds: u32,
        /// The bytes of the largest message of the relay, before hex.
        largest: u64,
    },
    Not(Compared),
}

fn halts(answer: Answer) -> Reason {
    match answer {
        // Only a text frame gives no end, and no caller asks for one.
        Answer::Whole => Reason::BadEvents,
        Answer::Broken(reason) | Answer::Halt(reason) => reason,
    }
}

impl<R: Resolve + Send + Sync + 'static> History<R> {
    /// `Err`: no question goes out now.
    pub(super) async fn compare(
        &mut self,
        piece: Window,
        kinds: Option<Arc<[Kind]>>,
        known: &Local,
        s: &mut Running,
    ) -> Result<Listed, Reason> {
        let limits = self.ctx.shared.limits;
        let kept = limits.neg_kept_max.min(self.ctx.shared.lists.ids());
        // Held to the end, whatever ends it.
        let room = self.room(kept, s).await?;
        // A frame goes out as hex: two bytes for each of its own.
        let frame = self.frame_limit.min(self.ctx.message_room() / 2);
        let client = Client::new(piece, known.clone(), frame, kept.min(room.ids()));
        let Ok(mut client) = client else {
            return Ok(Listed::Not(Compared::Unknown));
        };
        let listed = self.rounds(&mut client, kinds, room, s).await;
        let count = |ids: usize| u32::try_from(ids).unwrap_or(u32::MAX);
        match &listed {
            Ok(Listed::Is { need, have, .. }) => {
                let ids = (known.ids_of(piece).len() + need.len()).saturating_sub(have.len());
                s.listed = Some(s.listed.unwrap_or(0).saturating_add(count(ids)));
            }
            _ => s.cut_list = s.cut_list.max(client.came().map(count)),
        }
        let listed = listed?;
        s.has_lists = match listed {
            Listed::Is { .. } => Some(true),
            Listed::Not(Compared::Unknown) => Some(false),
            Listed::Not(_) => s.has_lists,
        };
        Ok(listed)
    }

    async fn rounds(
        &mut self,
        client: &mut Client,
        kinds: Option<Arc<[Kind]>>,
        room: ListPermit,
        s: &mut Running,
    ) -> Result<Listed, Reason> {
        let sub = client.sub().to_owned();
        let most = self.ctx.shared.limits.neg_message_max;
        let mut reserve = Some(self.reserve(most).await?);
        let open = Request {
            text: client.open(kinds).encode(),
            method: Method::Neg,
        };
        let sent = self.send(open, Some(s), &mut reserve).await;
        let mut socket = sent.map_err(halts)?;
        let clock = self.ctx.shared.clock.clone();
        let mut deadline = self.deadline();
        self.waited = Duration::ZERO;
        // Nothing came since our last frame: a close now answers that frame.
        let mut is_fresh = true;
        let (mut rounds, mut largest, mut is_noticed) = (0_u32, 0, false);
        loop {
            let (text, permit) = match self
                .read(&mut socket, Some(s), &mut reserve, &mut deadline)
                .await
            {
                Read::Text(text, permit, _) => (text, permit),
                Read::Silent if is_noticed => {
                    self.keep(socket);
                    return Ok(Listed::Not(Compared::Unknown));
                }
                Read::Silent => {
                    self.ctx.silence();
                    return Ok(Listed::Not(Compared::NoAnswer));
                }
                Read::Closed => {
                    if is_fresh {
                        self.frame_limit = (self.frame_limit / 2).max(frame_min());
                    }
                    return Ok(Listed::Not(Compared::NoAnswer));
                }
                Read::Limit => return Ok(Listed::Not(Compared::NoAnswer)),
                read => return Err(halts(read.ends())),
            };
            is_fresh = false;
            let msg = match RelayMsg::parse_neg(&text) {
                Ok(msg @ (RelayMsg::NegMsg { .. } | RelayMsg::NegErr { .. })) => msg,
                Ok(RelayMsg::Notice { message }) => {
                    let answer = refused::Answer::Notice {
                        text: &message,
                        answered: rounds > 0,
                    };
                    if self.ctx.refused(&answer).await {
                        // The relay can hold the comparison all the same.
                        self.leave(socket, client.close()).await;
                        return Err(Reason::Said(Closed::RateLimited));
                    }
                    if rounds == 0 {
                        is_noticed = true;
                        deadline = deadline.min(clock.now() + AFTER_NOTICE);
                    }
                    continue;
                }
                // A frame of a comparison that cannot be read.
                Err(_)
                    if matches!(
                        RelayMsg::kind(&text).as_deref(),
                        Some("NEG-MSG" | "NEG-ERR")
                    ) =>
                {
                    self.leave(socket, client.close()).await;
                    return Ok(Listed::Not(Compared::NoAnswer));
                }
                // A late frame of an earlier question.
                _ => continue,
            };
            match &msg {
                RelayMsg::NegMsg { sub: of, payload } if *of == sub => {
                    largest = largest.max(u64::try_from(payload.len()).unwrap_or(u64::MAX));
                    rounds = rounds.saturating_add(1);
                }
                RelayMsg::NegErr { sub: of, .. } if *of == sub => {}
                _ => continue,
            }
            let step = client.on_msg(&msg);
            // Before any wait for the next answer.
            let read = text.len();
            drop(msg);
            drop((text, permit));
            match step {
                Step::Send(_) if self.waited > TURN => {
                    self.leave(socket, client.close()).await;
                    return Ok(Listed::Not(Compared::TooLarge));
                }
                // No new question: neither the pace nor a pause of the server stops it, only our own room.
                Step::Send(next) => {
                    drop(reserve.take());
                    let permit = match self.reserve(read.saturating_mul(2).min(most)).await {
                        Ok(permit) => permit,
                        Err(reason) => {
                            self.leave(socket, client.close()).await;
                            return Err(reason);
                        }
                    };
                    // For the budget it is a question of its own.
                    socket.ws.get_mut().settle();
                    let take = self.budget(permit.bytes()).await;
                    let take = take.ok_or(Reason::Stopped)?;
                    reserve = Some(permit);
                    let frame = Message::text(next.encode());
                    if write(&mut socket, frame).await.is_err() {
                        return Ok(Listed::Not(Compared::NoAnswer));
                    }
                    if let Some(take) = take {
                        socket.ws.get_mut().allow(take);
                    }
                    is_fresh = true;
                    deadline = self.deadline();
                }
                Step::Done { need, have } => {
                    self.ctx.shared.table.on_success(&self.ctx.url);
                    self.leave(socket, client.close()).await;
                    return Ok(Listed::Is {
                        need,
                        have,
                        room,
                        rounds,
                        largest,
                    });
                }
                // The relay closed the comparison with its `NEG-ERR`.
                Step::Blocked => {
                    self.keep(socket);
                    return Ok(Listed::Not(Compared::TooLarge));
                }
                Step::Error(NegError::Closed { reason }) => {
                    self.keep(socket);
                    return match self.said(&reason, None).await {
                        // The pages ask for the login.
                        Answer::Halt(Reason::Said(word)) if word.wants_login() => {
                            Ok(Listed::Not(Compared::Unknown))
                        }
                        Answer::Halt(reason) => Err(reason),
                        Answer::Whole | Answer::Broken(_) => Ok(Listed::Not(Compared::NoAnswer)),
                    };
                }
                Step::Error(e) => {
                    self.leave(socket, client.close()).await;
                    return Ok(Listed::Not(match e {
                        NegError::TooManyIds => Compared::TooLarge,
                        _ => Compared::NoAnswer,
                    }));
                }
            }
        }
    }

    /// The socket, then the room for `ids` ids. The dial and the turn at the server can take long, so they come first and
    /// hold nothing. When the relay closed the socket during the wait for the room, one more dial goes out with the room in
    /// hand, for at most the time of an answer.
    async fn room(&mut self, ids: usize, s: &mut Running) -> Result<ListPermit, Reason> {
        let socket = self.open(&mut None).await.map_err(halts)?;
        self.keep(socket);
        let turn = self.unheld(Table::history_request_room).await;
        turn.ok_or(Reason::Stopped)?;
        if self.paused() || self.ctx.pool.credit().get() == 0 {
            return Err(Reason::Paused);
        }
        let room = self.lists(ids, s).await?;
        if self.socket.is_none() {
            let (clock, silent) = (self.ctx.shared.clock.clone(), self.ctx.silent());
            let socket = tokio::select! {
                biased;
                socket = self.dial() => socket.map_err(halts)?,
                () = clock.sleep(silent) => return Err(Reason::NoAnswer),
            };
            self.keep(socket);
        }
        Ok(room)
    }

    /// Behind the readings that wait already. The socket is read meanwhile, so the relay gets its pongs.
    async fn lists(&mut self, ids: usize, s: &mut Running) -> Result<ListPermit, Reason> {
        let lists = self.ctx.shared.lists.clone();
        if let Some(room) = lists.try_take(ids) {
            return Ok(room);
        }
        let clock = self.ctx.shared.clock.clone();
        let mut socket = self.socket.take();
        let turn = lists.take(ids);
        tokio::pin!(turn);
        let got = loop {
            let mut look = clock.now() + LOOK;
            let read = async {
                match socket.as_mut() {
                    Some(socket) => self.read(socket, Some(s), &mut None, &mut look).await,
                    None => tokio::select! {
                        biased;
                        () = stop_signal(&mut self.stopped) => Read::Stopped,
                        () = clock.sleep(LOOK) => Read::Silent,
                    },
                }
            };
            let read = tokio::select! {
                biased;
                room = &mut turn => break Ok(room),
                read = read => read,
            };
            match read {
                Read::Stopped => break Err(Reason::Stopped),
                Read::Closed | Read::Limit | Read::Unsent(_) => socket = None,
                // A late frame of an earlier question, or none.
                Read::Text(..) | Read::Silent | Read::NoCredit => {}
            }
            if self.ctx.pool.credit().get() == 0 {
                break Err(Reason::Paused);
            }
        };
        if let Some(socket) = socket {
            self.keep(socket);
        }
        got
    }

    /// The end of a comparison that the relay can hold open; the socket stays when it takes it.
    async fn leave(&mut self, mut socket: Socket, close: ClientMsg) {
        let close = Message::text(close.encode());
        if write(&mut socket, close).await.is_ok() {
            self.keep(socket);
        }
    }
}

fn frame_min() -> usize {
    usize::try_from(FRAME_MIN).unwrap_or(usize::MAX)
}
