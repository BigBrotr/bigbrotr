//! One look at a relay: a connection, one question, its answer, and the end. It is how this installation sees how a relay
//! stands when it has no other reason to connect, and how two addresses are compared. The guard, the pace and the pauses
//! of the host are those of every other connection.

use std::collections::HashSet;
use std::time::Duration;

use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{EventId, verify};
use futures_util::StreamExt;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use crate::actor::{self, FirstAnswer, Opened, Unopened, spread};
use crate::addr::{Kind, Table};
use crate::dial::{self, DialError, Guard, Resolve, Socket};
use crate::msg::{ClientMsg, Filter, RelayMsg, Reply};
use crate::refused::{self, Answer};

/// From the question to the end of its answer.
const ANSWER: Duration = Duration::from_secs(10);
/// A relay that reads nothing holds the close frame so long at most.
const CLOSE: Duration = Duration::from_secs(1);
/// The largest message that is read.
const MESSAGE_MAX: usize = 513 * 1024;
const SUB: &str = "look";

/// What one connection saw.
#[derive(Debug)]
pub struct Look {
    /// Unix milliseconds: when the connection was counted.
    pub at_ms: i64,
    pub outcome: Result<Opened, Unopened>,
    /// The `Server` header of the host.
    pub server: Option<String>,
    /// `None`: no connection, or a pause of the host began before the question could go.
    pub said: Option<Said>,
}

/// What came after the question.
#[derive(Debug)]
pub struct Said {
    /// Never `Auth`: a challenge is no answer to the question, and `was_challenged` has it.
    pub first: FirstAnswer,
    pub first_ms: u32,
    pub was_challenged: bool,
    /// The valid events of the answer.
    pub events: HashSet<EventId>,
    /// An event came whose id or signature is wrong: what never answered before is no relay then.
    pub was_forged: bool,
    /// An end came, or a closing word.
    pub is_whole: bool,
}

/// Connects to `url` and asks for the newest `events` events up to `until` (Unix seconds).
pub async fn look(
    url: &RelayUrl,
    (events, until): (u32, Option<u64>),
    guard: &Guard,
    resolver: &impl Resolve,
    table: &Table,
) -> Look {
    let unix_ms = table.unix_ms();
    if let Some(pause) = table.paused(url) {
        return Look::unopened(unix_ms, DialError::Paused(pause));
    }
    table.request_room(url, 1).await;
    let dialed = match dial::dial(url, guard, resolver, table, Kind::Other, MESSAGE_MAX).await {
        Ok(dialed) => dialed,
        Err(failed) => {
            if let DialError::Http(status) = failed.reason {
                let answer = Answer::Upgrade {
                    status,
                    retry_after: failed.kept.retry_after.as_deref(),
                };
                pause(url, table, &answer);
            }
            return Look {
                at_ms: failed.at_ms.unwrap_or(unix_ms),
                server: failed.kept.server.clone(),
                outcome: Err(Unopened {
                    reason: failed.reason,
                    kept: failed.kept,
                    phases: failed.phases,
                    peer: failed.peer,
                    families: failed.families.now(),
                }),
                said: None,
            };
        }
    };
    let mut socket = dialed.socket;
    let outcome = Ok(Opened {
        peer: socket.peer,
        family: dialed.family,
        phases: dialed.phases,
    });
    let said = match table.request(url).await {
        Ok(slot) => {
            let filter = Filter {
                until,
                ..Filter::newest(events)
            };
            let sub = SUB.to_owned();
            let question = ClientMsg::Req { sub, filter }.encode();
            let sent = actor::request(&mut socket, slot, question).await;
            Some(match sent {
                Ok(_) => answer(&mut socket, url, table).await,
                Err(_) => Said::new(),
            })
        }
        Err(_) => None,
    };
    let _ = tokio::time::timeout(CLOSE, socket.ws.close(None)).await;
    Look {
        at_ms: dialed.at_ms,
        outcome,
        server: dialed.server,
        said,
    }
}

/// A no that asks for patience holds the host for all that this installation does there.
fn pause(url: &RelayUrl, table: &Table, answer: &Answer<'_>) {
    if let Some(refusal) = refused::classify(answer) {
        let own = refused::own_wait_s(answer, table.unix_ms());
        table.refused(url, refusal, own, spread());
    }
}

impl Look {
    fn unopened(at_ms: i64, reason: DialError) -> Look {
        Look {
            at_ms,
            outcome: Err(Unopened {
                reason,
                kept: dial::Kept::default(),
                phases: dial::Phases::default(),
                peer: None,
                families: dial::Outcomes::default(),
            }),
            server: None,
            said: None,
        }
    }
}

impl Said {
    fn new() -> Said {
        Said {
            first: FirstAnswer::Silence,
            first_ms: 0,
            was_challenged: false,
            events: HashSet::new(),
            was_forged: false,
            is_whole: false,
        }
    }
}

async fn answer(socket: &mut Socket, url: &RelayUrl, table: &Table) -> Said {
    let sent = Instant::now();
    let mut said = Said::new();
    let first = |said: &mut Said, what: FirstAnswer| {
        if said.first == FirstAnswer::Silence {
            said.first = what;
            said.first_ms = dial::millis(sent.elapsed());
        }
    };
    while let Ok(Some(Ok(frame))) = tokio::time::timeout_at(sent + ANSWER, socket.ws.next()).await {
        let Message::Text(text) = frame else { continue };
        match RelayMsg::parse(text.as_bytes()) {
            Ok(RelayMsg::Event { sub, event }) if sub == SUB => {
                let event = bigbrotr_core::parse(event).ok();
                match event.filter(|parsed| verify::stored(&parsed.event).is_ok()) {
                    Some(parsed) => {
                        said.events.insert(parsed.event.id);
                        first(&mut said, FirstAnswer::Event);
                    }
                    None => said.was_forged = true,
                }
            }
            Ok(RelayMsg::Eose { sub }) if sub == SUB => {
                first(&mut said, FirstAnswer::Eose);
                said.is_whole = true;
                break;
            }
            Ok(RelayMsg::Closed {
                sub,
                message,
                params,
            }) if sub == SUB => {
                let answer = Answer::Closed {
                    message: &message,
                    params: params.as_deref(),
                };
                pause(url, table, &answer);
                first(&mut said, FirstAnswer::Closed(message.clone()));
                said.is_whole = true;
                break;
            }
            Ok(RelayMsg::Other) => {
                said.was_challenged |=
                    matches!(RelayMsg::reply(text.as_bytes()), Some(Reply::Auth { .. }));
            }
            Ok(_) | Err(_) => {}
        }
    }
    if matches!(said.first, FirstAnswer::Eose | FirstAnswer::Event) {
        table.on_success(url);
    }
    said
}
