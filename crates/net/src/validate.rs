//! Steps 1 to 3 of the validation of a candidate (docs/spec/census.md#candidates): what proves that a URL is a Nostr
//! relay. One fresh connection through `dial::dial`, one `REQ` with `limit` 1, one answer read and every `EVENT`
//! checked, then the socket closes. The census and the CLI (`relay add`) call `attempt`; the candidate rows, the
//! attempt ladder and the budget rows of PostgreSQL are theirs. Step 4, the alias test, comes with v0.5.
//!
//! Every text of the relay is read for its type, its subscription and its prefix, never kept or logged.

use std::time::Duration;

use bigbrotr_core::refusal::{Pause, Refusal};
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_core::verify;
use futures_util::StreamExt;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use crate::actor::{self, spread};
use crate::addr::{Kind, Table};
use crate::dial::{self, DialError, Guard, Resolve, Socket};
use crate::msg::{ClientMsg, Filter, Reader, RelayMsg};
use crate::refused::{self, Answer};

/// The read timeout on clearnet: from the `REQ` to its answer (docs/spec/census.md#checks).
pub const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// The subscription of step 2.
pub const SUB: &str = "validate";
/// The largest message read: the start value of `max_event_size` and 1 KiB for the envelope
/// (docs/spec/collect.md#verification, step 5). A larger one is read past and dropped (`limit::Limit`), so it is no
/// answer and no `EVENT` to check.
const MESSAGE_MAX: usize = 513 * 1024;
/// The close frame at the end waits this long at most: a relay that reads nothing does not hold the validation.
const CLOSE_WAIT: Duration = Duration::from_secs(1);

/// The result of one attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Validation {
    /// Steps 1 to 3 passed: the URL is a Nostr relay.
    Pass,
    Fail(Failure),
    /// An answer of the refused class (docs/spec/census.md#refused) and the relay's own wait in it, in seconds: no
    /// pass and no failure. The pause of the host is set in the table; the attempt does not count, and is made again
    /// after the pause.
    Refused(Refusal, Option<u32>),
    /// The pause of the host ran at the start, or began before the `REQ` went out: nothing was asked, so nothing is
    /// judged. Like `Refused`, the attempt does not count, and is made again after the pause.
    Paused(Pause),
}

/// Why an attempt failed: a reason of the closed list of docs/spec/census.md#check-result, with the status of an
/// HTTP answer other than `101`. `not-applicable` (an overlay URL, not dialled before v0.5) and `monitor` (no route
/// on this host) are not relay evidence: the caller does not count them as a failed attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failure {
    pub reason: CheckReason,
    pub http_status: Option<u16>,
}

impl Failure {
    fn of(reason: CheckReason) -> Validation {
        Validation::Fail(Failure {
            reason,
            http_status: None,
        })
    }
}

/// Steps 1 to 3 on `url` (docs/spec/census.md#candidates):
///
/// 1. the upgrade, through `dial::dial` with the guard and the per-address table, must answer `101`;
/// 2. `["REQ", SUB, {"limit":1}]` must get `EOSE`, an `EVENT` of `SUB`, `CLOSED` of `SUB` with a message, or an
///    `AUTH` challenge, within `READ_TIMEOUT`. A `NOTICE` alone fails `protocol`; silence fails `timeout`;
///    a socket that ends with no answer, or a frame that is no NIP-01 message, fails `protocol`;
/// 3. every `EVENT` read, of any subscription, must have a valid id and signature (`core::verify`): one forged event
///    fails `protocol`.
///
/// After an `EVENT` of `SUB` or an `AUTH` challenge the socket is read on to `EOSE` or `CLOSED`, at most to the end
/// of `READ_TIMEOUT`, so that a forged event after a valid one is seen. A refusal pauses the host in `table`
/// (`Table::refused`) as one of collect would; a pass ends the run of refusals of the host. The `REQ` goes out with
/// a request slot of the host ceiling, taken after the open; the dial waits for its room before the open
/// (`Table::request_room`). An overlay URL is refused before any dial.
pub async fn attempt(
    url: &RelayUrl,
    guard: &Guard,
    resolver: &impl Resolve,
    table: &Table,
) -> Validation {
    if url.network() != Network::Clearnet {
        return Failure::of(CheckReason::NotApplicable);
    }
    // A pause that runs is read before the lookup; one that begins while the dial waits for room ends the dial.
    if let Some(pause) = table.paused(url) {
        return Validation::Paused(pause);
    }
    // The room of the `REQ` before the open, its slot after it: the socket does not wait idle for the slot.
    table.request_room(url).await;
    let mut socket = match dial::dial(url, guard, resolver, table, Kind::Other, MESSAGE_MAX).await {
        Ok(dialed) => dialed.socket,
        Err(failed) => return dial_failed(url, table, &failed),
    };
    let slot = match table.request(url).await {
        Ok(slot) => slot,
        Err(pause) => return Validation::Paused(pause),
    };
    let req = ClientMsg::Req {
        sub: SUB.to_owned(),
        filter: Filter {
            limit: Some(1),
            ..Filter::default()
        },
    };
    let got = if actor::request(&mut socket, slot, req.encode())
        .await
        .is_ok()
    {
        read(&mut socket, table, Instant::now() + READ_TIMEOUT).await
    } else {
        Read::Broken
    };
    let _ = tokio::time::timeout(CLOSE_WAIT, socket.ws.close(None)).await;
    match got {
        Read::Answer => {
            table.on_success(url);
            Validation::Pass
        }
        Read::Refusal(refusal, own) => {
            table.refused(url, refusal, own, spread());
            Validation::Refused(refusal, own)
        }
        Read::Broken => Failure::of(CheckReason::Protocol),
        Read::Silent => Failure::of(CheckReason::Timeout),
    }
}

/// How the read of step 2 ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Read {
    /// A valid answer of step 2, and no forged event.
    Answer,
    Refusal(Refusal, Option<u32>),
    /// A forged `EVENT`, a text frame that is no NIP-01 message, a `CLOSED` of `SUB` with no message before an
    /// answer, a socket that ended with no answer, or only `NOTICE`s that are no refusal: `protocol`.
    Broken,
    /// `READ_TIMEOUT` passed with no frame that is an answer or a `NOTICE`.
    Silent,
}

/// Reads the answer to the `REQ` of `SUB` until `deadline`.
async fn read(socket: &mut Socket, table: &Table, deadline: Instant) -> Read {
    // An `EVENT` of `SUB` or an `AUTH` challenge came: the answer is there, and the read goes on to its end.
    let mut answered = false;
    let mut notice = false;
    loop {
        let frame = match tokio::time::timeout_at(deadline, socket.ws.next()).await {
            Ok(Some(Ok(frame))) => frame,
            Ok(Some(Err(_)) | None) => break,
            Err(_) if answered => return Read::Answer,
            Err(_) if notice => return Read::Broken,
            Err(_) => return Read::Silent,
        };
        let Message::Text(text) = frame else {
            // A close frame ends the socket at the next read; a binary message is a mark of a message above the
            // limit (`limit::Limit`) or no NIP-01 message, and a ping is answered by tungstenite.
            continue;
        };
        let Ok(msg) = RelayMsg::parse(text.as_bytes()) else {
            return Read::Broken;
        };
        match msg {
            RelayMsg::Event { sub, event } => {
                let valid =
                    bigbrotr_core::parse(event).is_ok_and(|p| verify::stored(&p.event).is_ok());
                if !valid {
                    return Read::Broken;
                }
                answered |= sub == SUB;
            }
            RelayMsg::Eose { sub } if sub == SUB => return Read::Answer,
            RelayMsg::Closed {
                sub,
                message,
                params,
            } if sub == SUB => {
                let answer = Answer::Closed {
                    message: &message,
                    params: params.as_deref(),
                };
                if let Some(refusal) = refused::classify(&answer) {
                    return Read::Refusal(refusal, refused::own_wait_s(&answer, table.unix_ms()));
                }
                // An empty CLOSED is no answer of its own, but it ends a read that has one.
                return if message.is_empty() && !answered {
                    Read::Broken
                } else {
                    Read::Answer
                };
            }
            RelayMsg::Notice { message } => {
                let answer = Answer::Notice {
                    text: &message,
                    answered,
                };
                if let Some(refusal) = refused::classify(&answer) {
                    return Read::Refusal(refusal, None);
                }
                notice = true;
            }
            RelayMsg::Other => answered |= is_auth(text.as_bytes()),
            // A frame of another subscription; `parse` reads no `COUNT` and no `NEG-*`.
            RelayMsg::Eose { .. }
            | RelayMsg::Closed { .. }
            | RelayMsg::Count { .. }
            | RelayMsg::NegMsg { .. }
            | RelayMsg::NegErr { .. } => {}
        }
    }
    if answered { Read::Answer } else { Read::Broken }
}

/// `["AUTH", <challenge>]`: the NIP-42 challenge of a relay, which is a NIP-01 answer.
fn is_auth(raw: &[u8]) -> bool {
    let mut r = Reader { raw, at: 0 };
    r.token(b'[').is_ok()
        && r.string().is_ok_and(|kind| kind == "AUTH")
        && r.token(b',').is_ok()
        && r.string().is_ok()
        && r.token(b']').is_ok()
        && r.next_is_end()
}

/// The result of a dial that failed: an upgrade answer of the refused class pauses the host and is `Refused`, the
/// pause of the host is `Paused`, any other failure is its reason.
fn dial_failed(url: &RelayUrl, table: &Table, failed: &dial::Failed) -> Validation {
    let status = match failed.reason {
        DialError::Http(status) => status,
        DialError::Paused(pause) => return Validation::Paused(pause),
        other => return Failure::of(other.reason()),
    };
    let answer = Answer::Upgrade {
        status,
        retry_after: failed.kept.retry_after.as_deref(),
    };
    match refused::classify(&answer) {
        Some(refusal) => {
            let own = refused::own_wait_s(&answer, table.unix_ms());
            table.refused(url, refusal, own, spread());
            Validation::Refused(refusal, own)
        }
        None => Validation::Fail(Failure {
            reason: CheckReason::Http,
            http_status: Some(status),
        }),
    }
}
