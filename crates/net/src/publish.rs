//! Signed events to one relay (docs/spec/code.md#workspace, `publish`). The write probe of the census sends one
//! (docs/spec/census.md#write-probe): a fresh connection through `dial::dial`, `["EVENT", <event>]`, the relay's `OK`,
//! then the socket closes. The own events (docs/spec/nip66.md#own-events) share one connection (`Opened::send_all`),
//! which stays open between two batches (`Opened::ended`), with no `AUTH`. With a key, an `OK false` with
//! `auth-required:` gets one NIP-42 `AUTH` on the same socket, when the relay sent a challenge on it by then, and
//! after its `OK true` one retry of the event; both answers are kept (docs/spec/census.md#write-probe, "AUTH, payment,
//! PoW"). No other `AUTH`, no other retry.
//!
//! Every text of the relay is read for its type, its id and its prefix; the message of an `OK` is kept for the caller
//! and never logged.

use std::collections::VecDeque;
use std::time::Duration;

use bigbrotr_core::EventId;
use bigbrotr_core::refusal::{Closed, Pause, Refusal};
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::sign::Signer;
use bigbrotr_core::url::RelayUrl;
use futures_util::StreamExt;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use crate::actor::{spread, write};
use crate::addr::{Kind, Table};
use crate::auth::{self, Nip42};
use crate::dial::{self, Guard, Resolve, Socket};
use crate::msg::{ClientMsg, RelayMsg, Reply};
use crate::refused;
use crate::validate::{self, CLOSE_WAIT, Failure, MESSAGE_MAX, Validation};

/// The `OK` of an `EVENT` comes within this long: the `write` timeout of the census on clearnet, from the `EVENT` to
/// its `OK` (docs/spec/census.md#checks), start value.
pub const ACK_WAIT: Duration = Duration::from_secs(10);

/// What the relay answered to the event: the first time, and after AUTH.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ack {
    pub first: Answer,
    /// The answer to the one retry after an `AUTH` that the relay accepted. `None` when no retry went out: no
    /// `auth-required:` first, no key, no challenge of the relay on the socket, or an `AUTH` that the relay did not
    /// accept (`OK false`, no `OK` within `auth::OK_WAIT`, the socket ended).
    pub after_auth: Option<Answer>,
}

/// One answer to an `EVENT`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The `OK` of the event. `message` is relay text: read for its prefix (`Closed::parse`), never logged.
    Ok { accepted: bool, message: String },
    /// No `OK`: the dial failed (its reason), `ACK_WAIT` passed (`timeout`), or the socket ended or a send failed
    /// (`protocol`). Nothing was dialled for an overlay URL (`not-applicable`, as in `validate`) and for bytes that
    /// are no event (`invalid`).
    Failed(Failure),
    /// An answer of the refused class (an upgrade answer, or a `NOTICE` before the `OK`), and the relay's own wait in
    /// seconds: the pause of the host is set in the table.
    Refused(Refusal, Option<u32>),
    /// The pause of the host ran before the event went out: it was not sent.
    Paused(Pause),
}

impl Answer {
    fn failed(reason: CheckReason) -> Self {
        Answer::Failed(Failure {
            reason,
            http_status: None,
        })
    }

    /// An `OK false` with `auth-required:`: the one answer that the retry after AUTH follows.
    fn wants_auth(&self) -> bool {
        matches!(self, Answer::Ok { accepted: false, message } if Closed::parse(message) == Closed::AuthRequired)
    }
}

/// Sends the signed event whose JSON is `bytes` to the relay at `url`, byte for byte, and reads its `OK` (the module
/// header). `auth`: the key that answers a challenge after `auth-required:`; `None` never sends `AUTH`. The dial goes
/// through `guard` and the per-address `table`, as every dial; an upgrade answer of the refused class pauses the host
/// as in `validate`. The `AUTH` event has the time of the table's clock.
// Not a parser: the bytes are an event of this installation; `bigbrotr_core::parse`, which has a target, gives its id.
pub async fn publish(
    url: &RelayUrl,
    bytes: &[u8],
    auth: Option<&Signer>,
    guard: &Guard,
    resolver: &impl Resolve,
    table: &Table,
) -> Ack {
    let opened = match Outgoing::of(bytes) {
        Ok(event) => open(url, Kind::Other, guard, resolver, table)
            .await
            .map(|opened| (event, opened)),
        Err(invalid) => Err(invalid),
    };
    match opened {
        Ok((event, opened)) => opened.send(&event, auth, url, table).await.0,
        Err(first) => Ack {
            first,
            after_auth: None,
        },
    }
}

/// The event as it goes out twice at most: its frame, and the id that its `OK` names.
pub struct Outgoing {
    id: EventId,
    frame: String,
}

impl Outgoing {
    /// The event whose JSON is `bytes`; `Err`: they are no event.
    // Not a parser: the bytes are an event of this installation; `bigbrotr_core::parse`, which has a target, reads them.
    pub fn of(bytes: &[u8]) -> Result<Outgoing, Answer> {
        let invalid = || Answer::failed(CheckReason::Invalid);
        let id = bigbrotr_core::parse(bytes).map_err(|_| invalid())?.event.id;
        let json = std::str::from_utf8(bytes)
            .map_err(|_| invalid())?
            .to_owned();
        let frame = ClientMsg::Event { json }.encode();
        Ok(Outgoing { id, frame })
    }
}

/// A connection of its own to one relay, for one event (`Opened::send`), one read of it (`crate::read_back`) or the own
/// events (`Opened::send_all`), with the NIP-42 state of its socket.
pub struct Opened {
    pub(crate) socket: Socket,
    pub(crate) nip42: Nip42,
}

/// Opens the connection through `guard` and the per-address `table`, on a place of `kind`: `Kind::Live` for one that
/// stays open. `Err` with why there is none.
pub async fn open(
    url: &RelayUrl,
    kind: Kind,
    guard: &Guard,
    resolver: &impl Resolve,
    table: &Table,
) -> Result<Opened, Answer> {
    if !guard.dials(url.network()) {
        return Err(Answer::failed(CheckReason::NotApplicable));
    }
    let paused = || table.paused(url).map_or(Ok(()), |p| Err(Answer::Paused(p)));
    paused()?;
    let dialled = dial::dial(url, guard, resolver, table, kind, MESSAGE_MAX).await;
    let socket = dialled
        .map_err(|failed| match validate::dial_failed(url, table, &failed) {
            Validation::Fail(failure) => Answer::Failed(failure),
            Validation::Refused(refusal, own) => Answer::Refused(refusal, own),
            Validation::Paused(pause) => Answer::Paused(pause),
            // A failed dial never passes.
            Validation::Pass => Answer::failed(CheckReason::Protocol),
        })?
        .socket;
    // A pause that another connection to the host met while this one opened.
    paused()?;
    Ok(Opened {
        socket,
        nip42: Nip42::default(),
    })
}

impl Opened {
    /// Sends `event` and reads its `OK` as `publish` does, then closes the connection. Also the milliseconds from the
    /// last `EVENT` to its `OK`; `None` with no `OK`.
    pub async fn send(
        mut self,
        event: &Outgoing,
        auth: Option<&Signer>,
        url: &RelayUrl,
        table: &Table,
    ) -> (Ack, Option<u32>) {
        let mut sent = Instant::now();
        let first = send(&mut self.socket, &mut self.nip42, event, url, table).await;
        let mut ms = took(&first, sent);
        let mut after_auth = None;
        if let Some(signer) = auth.filter(|_| first.wants_auth())
            && authenticate(&mut self.socket, &mut self.nip42, signer, url, table).await
        {
            sent = Instant::now();
            let again = send(&mut self.socket, &mut self.nip42, event, url, table).await;
            ms = took(&again, sent);
            after_auth = Some(again);
        }
        self.close().await;
        (Ack { first, after_auth }, ms)
    }

    /// Sends `events` in their order, the first one `gap` from now and each other one `gap` after the one before:
    /// `Batch::next` gives the answers.
    pub fn send_all<'a>(
        &'a mut self,
        events: &'a [Outgoing],
        gap: Duration,
        url: &'a RelayUrl,
        table: &'a Table,
    ) -> Batch<'a> {
        Batch {
            opened: self,
            events,
            gap,
            url,
            table,
            next: 0,
            last: events.len(),
            at: Instant::now() + gap,
            sent: VecDeque::new(),
            end: None,
        }
    }

    /// Reads past what the relay sends, so its pings get their answer, and ends when the connection has.
    pub async fn ended(&mut self) {
        while let Some(Ok(_)) = self.socket.ws.next().await {}
    }

    pub(crate) async fn close(mut self) {
        let _ = tokio::time::timeout(CLOSE_WAIT, self.socket.ws.close(None)).await;
    }
}

/// Some events on their way over one connection (`Opened::send_all`). No `AUTH`, no retry.
pub struct Batch<'a> {
    opened: &'a mut Opened,
    events: &'a [Outgoing],
    gap: Duration,
    url: &'a RelayUrl,
    table: &'a Table,
    /// The events that did not go out: from `next` to `last`, the first one at `at`.
    next: usize,
    last: usize,
    at: Instant,
    /// The events with no answer yet and the time of each, the oldest first.
    sent: VecDeque<(usize, Instant)>,
    /// What ended the connection: the answer to every event of `sent`.
    end: Option<Answer>,
}

impl Batch<'_> {
    /// Sends on, and gives the next answer with the place of its event: its `OK`, which can come after the events after
    /// it went out, a `timeout` when none came within `ACK_WAIT`, or the end of the connection. `None`: every event
    /// that went out has its answer.
    ///
    /// An `OK false` with `rate-limited:` and a `NOTICE` of the refused class, which also pauses the host, end the
    /// sending: the events after it did not go out and have no answer.
    pub async fn next(&mut self) -> Option<(usize, Answer)> {
        loop {
            if let Some(end) = &self.end {
                let (i, _) = self.sent.pop_front()?;
                return Some((i, end.clone()));
            }
            let more = self.next < self.last;
            let until = match self.sent.front() {
                None if !more => return None,
                None => self.at,
                Some((_, first)) => *first + ACK_WAIT,
            };
            let socket = &mut self.opened.socket;
            tokio::select! {
                () = tokio::time::sleep_until(self.at), if more => {
                    let frame = self.events[self.next].frame.clone();
                    self.sent.push_back((self.next, Instant::now()));
                    self.next += 1;
                    self.at = Instant::now() + self.gap;
                    if write(socket, Message::text(frame)).await.is_err() {
                        self.end = Some(Answer::failed(CheckReason::Protocol));
                    }
                }
                text = next_text(socket, until), if !self.sent.is_empty() => match text {
                    Err(CheckReason::Timeout) => {
                        let (i, _) = self.sent.pop_front()?;
                        return Some((i, Answer::failed(CheckReason::Timeout)));
                    }
                    Err(reason) => self.end = Some(Answer::failed(reason)),
                    Ok(text) => {
                        if let Some(answer) = self.ok(&text) {
                            return Some(answer);
                        }
                        self.end = refused_notice(&text, self.url, self.table);
                    }
                },
            }
        }
    }

    /// The `OK` that `text` is of an event with no answer yet.
    fn ok(&mut self, text: &str) -> Option<(usize, Answer)> {
        let Some(Reply::Ok {
            id,
            accepted,
            message,
        }) = RelayMsg::reply(text.as_bytes())
        else {
            return None;
        };
        let of = |(i, _): &(usize, Instant)| self.events[*i].id == id;
        let place = self.sent.iter().position(of)?;
        let (i, _) = self.sent.remove(place)?;
        if !accepted && Closed::parse(&message) == Closed::RateLimited {
            self.last = self.next;
        }
        Some((i, Answer::Ok { accepted, message }))
    }

    /// Whether the connection takes more, once `next` gave `None`.
    pub fn stays(&self) -> bool {
        self.end.is_none()
    }
}

/// The time from `sent` to `answer`, when it is an `OK`.
fn took(answer: &Answer, sent: Instant) -> Option<u32> {
    matches!(answer, Answer::Ok { .. })
        .then(|| u32::try_from(sent.elapsed().as_millis()).unwrap_or(u32::MAX))
}

/// The event and its answer, read until `ACK_WAIT`: the `OK` of its id, or a `NOTICE` of the refused class before it,
/// which pauses the host. A challenge on the way is kept in `nip42`.
async fn send(
    socket: &mut Socket,
    nip42: &mut Nip42,
    event: &Outgoing,
    url: &RelayUrl,
    table: &Table,
) -> Answer {
    if write(socket, Message::text(event.frame.clone()))
        .await
        .is_err()
    {
        return Answer::failed(CheckReason::Protocol);
    }
    let deadline = Instant::now() + ACK_WAIT;
    loop {
        let text = match next_text(socket, deadline).await {
            Ok(text) => text,
            Err(reason) => return Answer::failed(reason),
        };
        if let Some(Reply::Ok {
            id,
            accepted,
            message,
        }) = RelayMsg::reply(text.as_bytes())
            && id == event.id
        {
            return Answer::Ok { accepted, message };
        }
        nip42.read(text.as_bytes());
        if let Some(refused) = refused_notice(&text, url, table) {
            return refused;
        }
    }
}

/// The answer that `text` is when it is a `NOTICE` of the refused class; the pause of the host is set in the table.
fn refused_notice(text: &str, url: &RelayUrl, table: &Table) -> Option<Answer> {
    let Ok(RelayMsg::Notice { message }) = RelayMsg::parse(text.as_bytes()) else {
        return None;
    };
    let refusal = refused::classify(&refused::Answer::Notice {
        text: &message,
        answered: false,
    })?;
    table.refused(url, refusal, None, spread());
    Some(Answer::Refused(refusal, None))
}

/// The one `AUTH` of the socket, when the relay sent a challenge on it. Whether the relay accepted it within
/// `auth::OK_WAIT`.
pub(crate) async fn authenticate(
    socket: &mut Socket,
    nip42: &mut Nip42,
    signer: &Signer,
    url: &RelayUrl,
    table: &Table,
) -> bool {
    let Some(frame) = nip42.answer(signer, url, table.unix_ms()) else {
        return false;
    };
    if write(socket, Message::text(frame)).await.is_err() {
        return false;
    }
    let deadline = Instant::now() + auth::OK_WAIT;
    while let Ok(text) = next_text(socket, deadline).await {
        if let Some(accepted) = nip42.read(text.as_bytes()) {
            return accepted;
        }
    }
    false
}

/// The next text frame before `deadline`. `Err`: `timeout` when it passed, `protocol` when the socket ended or failed.
/// Other frames are read past: a close frame ends the socket at the next read, a binary message is a mark of a message
/// above the limit (`limit::Limit`), and tungstenite answers a ping.
pub(crate) async fn next_text(
    socket: &mut Socket,
    deadline: Instant,
) -> Result<String, CheckReason> {
    loop {
        match tokio::time::timeout_at(deadline, socket.ws.next()).await {
            Err(_) => return Err(CheckReason::Timeout),
            Ok(Some(Ok(Message::Text(text)))) => return Ok(text.to_string()),
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(_)) | None) => return Err(CheckReason::Protocol),
        }
    }
}
