//! Whether a relay still serves one event of this installation: the read-backs of the write probe
//! (docs/spec/census.md#write-probe, `stored` and `retained`). On a connection of its own the event is asked by its
//! id. An answer without it is asked once more: the same request 2 s later (`Again::Id`), or its address, which also
//! says whether another event took its place (`Again::Address`).
//!
//! The first request is anonymous. The second one is authenticated (NIP-42) when the relay sent a challenge by then: a
//! relay may serve the event only to its author. `Ask::challenge` waits up to `AGAIN` for one. With no challenge the
//! second request is anonymous too, and no `AUTH` goes out. So a read-back sends two requests and one `AUTH` at most,
//! and its last answer comes `AGAIN` and the round trips after the first.
//!
//! A frame of the relay is read for its type, its subscription and its prefix, and an event for its id and its address;
//! nothing of them is kept or logged.

use std::time::Duration;

use bigbrotr_core::refusal::{Closed, Pause, Refusal};
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::sign::Signer;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{EventId, Kind, PubKey};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use crate::actor::{spread, write};
use crate::addr::Table;
use crate::msg::{ClientMsg, RelayMsg};
use crate::publish::{Opened, authenticate, next_text};
use crate::refused::{self, Answer};
use crate::validate::Failure;

/// The answer to a request comes within this long: the `read` timeout of the census on clearnet
/// (docs/spec/census.md#checks), start value.
pub const READ_WAIT: Duration = Duration::from_secs(10);
/// An event that is not there is asked once more this long after the answer, and a challenge is waited for as long
/// (docs/spec/census.md#write-probe), start value.
pub const AGAIN: Duration = Duration::from_secs(2);

/// The event to read back.
#[derive(Clone, Copy, Debug)]
pub struct Ask {
    pub id: EventId,
    pub kind: Kind,
    pub author: PubKey,
    /// Its `d` tag: text of this installation that needs no JSON escape.
    pub d: &'static str,
    pub again: Again,
    /// The relay may answer its author only: the second request waits up to `AGAIN` for a challenge.
    pub challenge: bool,
}

/// What is asked after an answer without the event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Again {
    /// The id, `AGAIN` after the answer: a relay can need a moment until readers find an event that it took.
    Id,
    /// The address, at once, or when the challenge that is waited for came.
    Address,
}

/// What the relay serves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    /// The event.
    Event,
    /// Another event at its address.
    Other,
    /// Neither: the relay answered both requests without an event.
    Nothing,
    /// The read ended with no such answer: `CLOSED` (its reason), silence (`timeout`), an ended socket (`protocol`),
    /// or an `AUTH` that the relay did not accept (`auth-required`).
    Failed(Failure),
    /// An answer of the refused class, and the relay's own wait in seconds: the pause of the host is set in the table.
    Refused(Refusal, Option<u32>),
    /// The pause of the host ran before a request went out.
    Paused(Pause),
}

/// The end of a read-back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadBack {
    pub found: Found,
    /// The milliseconds from the last request to its answer; `None` with no answer.
    pub ms: Option<u32>,
    /// The requests that went out.
    pub requests: u32,
}

/// The answer to one request.
enum Answered {
    Event,
    Other,
    Empty,
    /// `CLOSED`, with no event before it.
    Closed(Closed),
    End(Found),
}

fn failed(reason: CheckReason) -> Found {
    Found::Failed(Failure {
        reason,
        http_status: None,
    })
}

impl Opened {
    /// Reads `ask` back (the module header), then closes the connection. `signer`: the key of the event.
    pub async fn read_back(
        mut self,
        ask: &Ask,
        signer: &Signer,
        url: &RelayUrl,
        table: &Table,
    ) -> ReadBack {
        let mut back = ReadBack {
            found: Found::Nothing,
            ms: None,
            requests: 0,
        };
        back.found = self.found(ask, signer, url, table, &mut back).await;
        self.close().await;
        back
    }

    async fn found(
        &mut self,
        ask: &Ask,
        signer: &Signer,
        url: &RelayUrl,
        table: &Table,
        back: &mut ReadBack,
    ) -> Found {
        let by_id = |sub: &str| ClientMsg::ReqIds {
            sub: sub.to_owned(),
            ids: vec![ask.id],
        };
        let first = self
            .ask(ask, "probe-1", by_id("probe-1"), url, table, back)
            .await;
        // A relay that wants its author can say so instead of an empty answer.
        let wants_auth = |c| matches!(c, Closed::AuthRequired | Closed::Restricted);
        let closed = match first {
            Answered::Event => return Found::Event,
            Answered::End(found) => return found,
            Answered::Closed(c) if wants_auth(c) => Some(c),
            Answered::Closed(c) => return failed(c.reason()),
            Answered::Empty | Answered::Other => None,
        };
        let waited = match ask.again {
            Again::Id => self.quiet(table, false).await,
            Again::Address if ask.challenge => self.quiet(table, true).await,
            Again::Address => Ok(()),
        };
        if let Err(reason) = waited {
            return failed(reason);
        }
        if self.nip42.challenged() {
            if !authenticate(&mut self.socket, &mut self.nip42, signer, url, table).await {
                return failed(CheckReason::AuthRequired);
            }
        } else if let Some(c) = closed {
            return failed(c.reason());
        }
        let again = match ask.again {
            Again::Id => by_id("probe-2"),
            Again::Address => ClientMsg::ReqAddress {
                sub: "probe-2".to_owned(),
                kind: ask.kind,
                author: ask.author,
                d: ask.d,
            },
        };
        match self.ask(ask, "probe-2", again, url, table, back).await {
            Answered::Event => Found::Event,
            Answered::Other => Found::Other,
            Answered::Empty => Found::Nothing,
            Answered::Closed(c) => failed(c.reason()),
            Answered::End(found) => found,
        }
    }

    /// Reads the socket for `AGAIN`, or with `challenge` until it holds a challenge. `Err`: the socket ended.
    async fn quiet(&mut self, table: &Table, challenge: bool) -> Result<(), CheckReason> {
        let passed = table.sleep(AGAIN);
        tokio::pin!(passed);
        // The frame wait has no end of its own: the sleep of the table is the one clock here.
        let never = Instant::now() + Duration::from_secs(86_400);
        while !(challenge && self.nip42.challenged()) {
            tokio::select! {
                // A challenge that is there already is read before the wait ends.
                biased;
                text = next_text(&mut self.socket, never) => {
                    self.nip42.read(text?.as_bytes());
                }
                () = &mut passed => return Ok(()),
            }
        }
        Ok(())
    }

    /// Sends `req`, whose subscription is `sub`, with a request slot of the host, and reads its answer.
    async fn ask(
        &mut self,
        ask: &Ask,
        sub: &str,
        req: ClientMsg,
        url: &RelayUrl,
        table: &Table,
        back: &mut ReadBack,
    ) -> Answered {
        let slot = match table.request(url).await {
            Ok(slot) => slot,
            Err(pause) => return Answered::End(Found::Paused(pause)),
        };
        let sent = write(&mut self.socket, Message::text(req.encode())).await;
        drop(slot);
        if sent.is_err() {
            return Answered::End(failed(CheckReason::Protocol));
        }
        back.requests += 1;
        let start = Instant::now();
        let deadline = start + READ_WAIT;
        let mut other = false;
        loop {
            let text = match next_text(&mut self.socket, deadline).await {
                Ok(text) => text,
                Err(_) if other => return Answered::Other,
                Err(reason) => return Answered::End(failed(reason)),
            };
            let answered = match RelayMsg::parse(text.as_bytes()) {
                Ok(RelayMsg::Event { sub: s, event }) if s == sub => match ask.reads(event) {
                    Some(true) => Answered::Event,
                    of => {
                        other |= of == Some(false);
                        continue;
                    }
                },
                Ok(RelayMsg::Eose { sub: s }) if s == sub => match other {
                    true => Answered::Other,
                    false => Answered::Empty,
                },
                Ok(RelayMsg::Closed {
                    sub: s,
                    message,
                    params,
                }) if s == sub => {
                    let answer = Answer::Closed {
                        message: &message,
                        params: params.as_deref(),
                    };
                    match (other, refused::classify(&answer)) {
                        (true, _) => Answered::Other,
                        (false, Some(refusal)) => {
                            let own = refused::own_wait_s(&answer, table.unix_ms());
                            table.refused(url, refusal, own, spread());
                            Answered::End(Found::Refused(refusal, own))
                        }
                        (false, None) => Answered::Closed(Closed::parse(&message)),
                    }
                }
                Ok(RelayMsg::Notice { message }) => {
                    let answer = Answer::Notice {
                        text: &message,
                        answered: other,
                    };
                    let Some(refusal) = refused::classify(&answer) else {
                        continue;
                    };
                    table.refused(url, refusal, None, spread());
                    Answered::End(Found::Refused(refusal, None))
                }
                _ => {
                    self.nip42.read(text.as_bytes());
                    continue;
                }
            };
            if !matches!(answered, Answered::End(_)) {
                back.ms = Some(u32::try_from(start.elapsed().as_millis()).unwrap_or(u32::MAX));
            }
            return answered;
        }
    }
}

impl Ask {
    /// Whether the event `raw` is the one that is asked (`true`) or another one of its address. `None` for every other
    /// one: a relay can answer with what the request did not name.
    fn reads(&self, raw: &[u8]) -> Option<bool> {
        let event = bigbrotr_core::parse(raw).ok()?.event;
        let here = event.kind == self.kind
            && event.pubkey == self.author
            && event.tags.iter().any(|t| {
                t.first().map(String::as_str) == Some("d")
                    && t.get(1).map(String::as_str) == Some(self.d)
            });
        // An id that is not the hash of its event names nothing.
        (here && event.computed_id() == event.id).then_some(event.id == self.id)
    }
}
