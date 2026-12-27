//! NIP-42 AUTH (docs/spec/collect.md#auth, docs/spec/census.md#keys): the signed answer to the challenge of a relay,
//! and the one `AUTH` that a socket may send. A challenge alone is never answered: the actor answers it only after
//! the relay refused a read with `auth-required:` or `restricted:`, and `crate::publish` only after an `EVENT` got
//! `auth-required:`. The key is the one the caller gives. A socket sends at most one `AUTH`, and the request that it
//! re-sends is never re-sent, so no relay can hold a client in a loop of challenges and refusals.
//!
//! The challenge is relay bytes: it is copied into the answer as it came and is never read, logged or kept past its
//! socket. Only `Signer::sign` signs it, inside an event whose id is the hash of the whole event, so the relay chooses
//! no message that the key signs.

use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::sign::{Signer, Template, may_sign};
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{Event, EventId, Kind};
use tokio::sync::watch;

use crate::msg::{ClientMsg, RelayMsg, Reply};

/// The kind of a NIP-42 answer.
pub const KIND: Kind = Kind(22242);

/// The `OK` of an `AUTH` comes within this long, or the relay did not accept it: the `write` timeout of the census on
/// clearnet, from the `EVENT` to its `OK` (docs/spec/census.md#checks), start value.
pub const OK_WAIT: Duration = Duration::from_secs(10);

/// A challenge longer than this many bytes is none (docs/spec/collect.md#auth), start value: each socket keeps its
/// challenge outside every permit, and the `AUTH` sends it back.
pub const CHALLENGE_MAX: usize = 1_024;

/// Who answers the challenges of the relays that collect reads (docs/spec/collect.md#auth). `Debug` shows no key.
#[derive(Clone, Debug)]
pub struct Identity {
    signer: Arc<Signer>,
    /// The offset of the clock of the host in seconds, `None` while it is not known.
    offset_s: watch::Receiver<Option<i64>>,
}

impl Identity {
    /// `offset_s` is read at each answer.
    pub fn new(signer: Arc<Signer>, offset_s: watch::Receiver<Option<i64>>) -> Self {
        Self { signer, offset_s }
    }

    /// The key; `None` while the clock of the host is wrong (`core::sign::may_sign`): a relay would refuse the answer
    /// for its `created_at`, and that is no fact of the relay.
    pub(crate) fn signer(&self) -> Option<&Signer> {
        may_sign(*self.offset_s.borrow()).then_some(&*self.signer)
    }

    /// Ends once the clock lets the key sign.
    pub(crate) async fn signs(&self) {
        let mut offset_s = self.offset_s.clone();
        if offset_s.wait_for(|s| may_sign(*s)).await.is_err() {
            // Nobody reads the clock any more: the process ends.
            std::future::pending::<()>().await;
        }
    }
}

/// The answer to `challenge` of the relay at `relay`, signed by `signer` (NIP-42): kind 22242, the tags `relay` (the
/// canonical URL that this installation dialled, never a URL of the relay's choice) and `challenge`, an empty
/// content, `created_at` = `now` in Unix seconds of the caller's clock, and `aux` the auxiliary random bytes of the
/// signature. Pure: the same arguments give the same event.
// Not a parser: the challenge is copied into its tag as the relay sent it, never read.
pub fn event(challenge: &str, relay: &RelayUrl, signer: &Signer, now: u64, aux: [u8; 32]) -> Event {
    let template = Template {
        created_at: now,
        kind: KIND,
        tags: vec![
            vec!["relay".to_owned(), relay.to_string()],
            vec!["challenge".to_owned(), challenge.to_owned()],
        ],
        content: String::new(),
    };
    signer.sign(template, aux)
}

/// The NIP-42 state of one socket: the newest challenge of the relay on it, and its one `AUTH`. A new socket starts
/// with none, so a challenge of one socket never answers on another. No `Debug`: it would print the challenge.
#[derive(Default)]
pub(crate) struct Nip42 {
    /// NIP-42: a challenge holds until the relay sends the next one.
    challenge: Option<String>,
    sent: Sent,
}

/// The one `AUTH` of a socket.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Sent {
    #[default]
    None,
    /// It went out with this id, and no `OK` of it came. The caller waits `OK_WAIT` at most, but the id stays: the
    /// relay can still accept it later on this socket, which is authenticated from then on.
    Waits(EventId),
    /// `OK true`: the socket is authenticated.
    Accepted,
    /// `OK false`: the socket reads as before, and sends no other `AUTH`.
    Failed,
}

impl Nip42 {
    /// A text frame of the relay. A challenge is kept; one above `CHALLENGE_MAX` leaves the socket with none, as it
    /// ends the one before. `Some` with the answer of the relay to the `AUTH` of the socket, at its first `OK`, however
    /// late; `None` for every other frame, also an `OK` of another id.
    pub(crate) fn read(&mut self, text: &[u8]) -> Option<bool> {
        match RelayMsg::reply(text)? {
            Reply::Auth { challenge } => {
                self.challenge = Some(challenge).filter(|c| c.len() <= CHALLENGE_MAX);
                None
            }
            Reply::Ok { id, accepted, .. } => {
                if self.sent != Sent::Waits(id) {
                    return None;
                }
                self.sent = if accepted {
                    Sent::Accepted
                } else {
                    Sent::Failed
                };
                Some(accepted)
            }
        }
    }

    /// A refused request can have the one `AUTH` of the socket: it holds a challenge, and sent none yet.
    pub(crate) fn can_answer(&self) -> bool {
        !self.sent() && self.challenge.is_some()
    }

    /// The `AUTH` frame that answers the challenge held, signed by `signer` for `relay` at the Unix milliseconds
    /// `now_ms`, when the socket sent none yet: its `OK` waits from here. `None` with no challenge, or after the one
    /// `AUTH` of the socket. Only a refused request asks for it.
    pub(crate) fn answer(
        &mut self,
        signer: &Signer,
        relay: &RelayUrl,
        now_ms: i64,
    ) -> Option<String> {
        if self.sent() {
            return None;
        }
        let challenge = self.challenge.take()?;
        let now = u64::try_from(now_ms.div_euclid(1000)).unwrap_or(0);
        let event = event(&challenge, relay, signer, now, rand::random());
        self.sent = Sent::Waits(event.id);
        Some(ClientMsg::Auth { event }.encode())
    }

    /// The socket holds a challenge that no `AUTH` answered.
    pub(crate) fn challenged(&self) -> bool {
        self.challenge.is_some()
    }

    /// The `AUTH` of the socket went out and its `OK` did not come yet.
    pub(crate) fn waits(&self) -> bool {
        matches!(self.sent, Sent::Waits(_))
    }

    /// The relay accepted the `AUTH` of the socket.
    pub(crate) fn accepted(&self) -> bool {
        self.sent == Sent::Accepted
    }

    /// The socket is authenticated, or can be from one moment to the next: not one that the relay answered `OK false`.
    pub(crate) fn may_be_in(&self) -> bool {
        self.waits() || self.accepted()
    }

    /// An `AUTH` went out on the socket, whatever its answer.
    pub(crate) fn sent(&self) -> bool {
        self.sent != Sent::None
    }
}
