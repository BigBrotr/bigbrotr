//! The NIP-77 client: the `NEG-*` frames, the `COUNT` that sizes a window, and the reconciliation as a pure state
//! machine (docs/spec/collect.md#nip77). No socket, no clock, no task: the session sends what `Step::Send` holds and
//! ends on every other step. The reconciliation is the pinned `negentropy` crate; the framing is our own.

use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};
use std::ops::Range;
use std::sync::Arc;

use bigbrotr_core::EventId;
use negentropy::{Bound, Id, Item, Negentropy, NegentropyStorageBase, NegentropyStorageVector};

use crate::msg::{Malformed, Reader, nibble};

/// The largest message inside a NIP-77 session, in bytes (docs/spec/flow.md#path, step 2).
pub const MESSAGE_MAX: usize = 2 << 20;
/// The client frame limit lies in these bounds (docs/spec/collect.md#class): the smallest limit that the negentropy
/// reference accepts, and the strfry frame. Our largest frame in hex is so about 1 MB, below `MESSAGE_MAX`.
pub const FRAME_MIN: u64 = 4_096;
pub const FRAME_MAX: u64 = 500_000;
/// The largest relay set of one window: a window is cut to at most 1,000,000 events, strfry's `maxSyncEvents`
/// (docs/spec/collect.md#nip77, "Windows"). It bounds `need`.
pub const SET_MAX: usize = 1_000_000;

/// Why a reconciliation ended without its lists. Caused by the relay: a session state, never a program error.
#[derive(Debug, PartialEq, Eq)]
pub enum NegError {
    /// The window holds no second.
    EmptyWindow,
    /// A frame over `MESSAGE_MAX`, read no further.
    TooLarge,
    /// Not a `NEG-MSG` or `NEG-ERR` frame of the NIP-77 shape, in strict JSON.
    Malformed,
    /// The `NEG-MSG` payload is not hex of whole bytes.
    BadHex,
    /// A frame for another subscription.
    UnknownSub,
    /// The client would send a frame it sent before. Its answer to a range depends on the range only, never on the
    /// relay's fingerprint, so the relay would get the same question again: a loop. An honest exchange cuts each
    /// range finer and never repeats a client frame.
    NoProgress,
    /// The relay named more than `SET_MAX` ids that the client lacks: more than one window can hold.
    SetTooLarge,
    /// The relay sent more rounds than an honest exchange needs for the two sets (`Client::rounds_max`).
    TooManyRounds,
    /// A frame after the reconciliation ended.
    Ended,
    /// `NEG-ERR` with a reason other than `blocked`.
    Closed { reason: String },
    /// The payload breaks the negentropy protocol.
    Protocol(negentropy::Error),
}

impl From<Malformed> for NegError {
    fn from(_: Malformed) -> Self {
        NegError::Malformed
    }
}

/// A frame from the client to the relay. `encode` writes the subscription id with no JSON escape: the ids that
/// `Client` makes hold digits and `-` only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientMsg {
    Open {
        sub: String,
        since: u64,
        until: u64,
        payload: Vec<u8>,
    },
    Msg {
        sub: String,
        payload: Vec<u8>,
    },
    Close {
        sub: String,
    },
    /// `COUNT` (NIP-45) of the window `[since, until]`, both included: the size of a window before its `NEG-OPEN`
    /// (docs/spec/collect.md#nip77, "Windows").
    Count {
        sub: String,
        since: u64,
        until: u64,
    },
}

impl ClientMsg {
    /// The JSON text of the frame.
    pub fn encode(&self) -> String {
        match self {
            ClientMsg::Open {
                sub,
                since,
                until,
                payload,
            } => format!(
                r#"["NEG-OPEN","{sub}",{{"since":{since},"until":{until}}},"{}"]"#,
                to_hex(payload)
            ),
            ClientMsg::Msg { sub, payload } => {
                format!(r#"["NEG-MSG","{sub}","{}"]"#, to_hex(payload))
            }
            ClientMsg::Close { sub } => format!(r#"["NEG-CLOSE","{sub}"]"#),
            ClientMsg::Count { sub, since, until } => {
                format!(r#"["COUNT","{sub}",{{"since":{since},"until":{until}}}]"#)
            }
        }
    }
}

/// A frame from the relay to the client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayMsg {
    /// `["NEG-MSG", sub, hex]`, the payload decoded.
    Msg { sub: String, payload: Vec<u8> },
    /// `["NEG-ERR", sub, reason]`, or with a 4th element: the largest set the relay serves
    /// (docs/spec/collect.md#nip77, "Windows").
    Err {
        sub: String,
        reason: String,
        max: Option<u64>,
    },
}

impl RelayMsg {
    /// Strict JSON of the NIP-77 shape, at most `MESSAGE_MAX` bytes; the length is checked before any byte is read.
    pub fn parse(raw: &[u8]) -> Result<Self, NegError> {
        if raw.len() > MESSAGE_MAX {
            return Err(NegError::TooLarge);
        }
        let mut r = Reader { raw, at: 0 };
        r.token(b'[')?;
        let kind = r.string()?;
        r.token(b',')?;
        let sub = r.string()?;
        r.token(b',')?;
        let msg = match kind.as_str() {
            "NEG-MSG" => RelayMsg::Msg {
                sub,
                payload: from_hex(&r.string()?).ok_or(NegError::BadHex)?,
            },
            "NEG-ERR" => {
                let reason = r.string()?;
                let max = if r.next_is(b',') {
                    r.token(b',')?;
                    Some(r.uint()?)
                } else {
                    None
                };
                RelayMsg::Err { sub, reason, max }
            }
            _ => return Err(NegError::Malformed),
        };
        r.token(b']')?;
        if r.next_is_end() {
            Ok(msg)
        } else {
            Err(NegError::Malformed)
        }
    }
}

/// The message type of a relay frame: the first string of its array, unchecked past it. `None`: no array that
/// starts with a string. A NIP-77 session reads it to know which parser a frame of the history socket needs.
pub fn kind(raw: &[u8]) -> Option<String> {
    let mut r = Reader { raw, at: 0 };
    r.token(b'[').ok()?;
    r.string().ok()
}

/// A `COUNT` answer of the relay (NIP-45).
#[derive(Debug, PartialEq, Eq)]
pub struct Count {
    pub sub: String,
    pub count: u64,
    /// The relay marked the count `approximate`: any value of the member but `false`, so that a relay that writes it
    /// in another form is not taken at its word. An approximate count serves the cut of a window, never as proof of
    /// its size.
    pub approximate: bool,
}

/// `["COUNT", sub, {"count": n, …}]` (NIP-45), in strict JSON. Members other than `count` and `approximate` (`hll`)
/// are read past. At most `MESSAGE_MAX` bytes, checked before any byte is read.
pub fn count(raw: &[u8]) -> Result<Count, NegError> {
    if raw.len() > MESSAGE_MAX {
        return Err(NegError::TooLarge);
    }
    let mut r = Reader { raw, at: 0 };
    r.token(b'[')?;
    if r.string()? != "COUNT" {
        return Err(NegError::Malformed);
    }
    r.token(b',')?;
    let sub = r.string()?;
    r.token(b',')?;
    r.token(b'{')?;
    let mut count = None;
    let mut approximate = false;
    if !r.next_is(b'}') {
        loop {
            let key = r.string()?;
            r.token(b':')?;
            if key == "count" && count.is_none() {
                count = Some(r.uint()?);
            } else if key == "count" {
                return Err(NegError::Malformed);
            } else if key == "approximate" {
                approximate |= r.value()? != b"false";
            } else {
                r.value()?;
            }
            if !r.next_is(b',') {
                break;
            }
            r.token(b',')?;
        }
    }
    r.token(b'}')?;
    r.token(b']')?;
    match count {
        Some(count) if r.next_is_end() => Ok(Count {
            sub,
            count,
            approximate,
        }),
        _ => Err(NegError::Malformed),
    }
}

/// What the session does next.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Send(ClientMsg),
    /// `need`: the relay has them, we did not see them there; NIP-77 sends ids only, so no `created_at` comes with
    /// them. `have`: we saw them there, the relay no longer has them. Both sorted, no id twice, no id in both.
    /// `remote_ids`: the size of the relay's set for the window, local ids − `have` + `need`.
    Done {
        need: Vec<EventId>,
        have: Vec<(EventId, u64)>,
        remote_ids: u64,
    },
    /// `NEG-ERR blocked`: the set is too large; `max` is the largest the relay serves, when it says so.
    Blocked {
        max: Option<u64>,
        reason: String,
    },
    Error(NegError),
}

/// The client side of one reconciliation. Each relay frame gives one `Step`; every step but `Send` ends it.
pub struct Client {
    sub: String,
    window: Range<u64>,
    local: Arc<NegentropyStorageVector>,
    neg: Negentropy<'static, Shared>,
    first: Vec<u8>,
    need: HashSet<Id>,
    have: HashSet<Id>,
    /// The hashes of the client frames sent, the first one included.
    sent: HashSet<u64>,
    hasher: RandomState,
    rounds: usize,
    rounds_max: usize,
    ended: bool,
}

impl Client {
    /// `window`: the `created_at` range, its end excluded. Only local ids inside it enter the set; so an id with
    /// `created_at` 2^64 − 1 never does, the value the protocol keeps for its open bound
    /// (docs/spec/collect.md#req-walk, rule 10). `frame_limit` is held between `FRAME_MIN` and `FRAME_MAX`.
    pub fn new(
        window: Range<u64>,
        local: Vec<(u64, EventId)>,
        frame_limit: usize,
    ) -> Result<Self, NegError> {
        if window.is_empty() {
            return Err(NegError::EmptyWindow);
        }
        let mut set = NegentropyStorageVector::with_capacity(local.len());
        for (at, id) in local.into_iter().filter(|(at, _)| window.contains(at)) {
            set.insert(at, Id::from_byte_array(id.0))
                .map_err(NegError::Protocol)?;
        }
        set.seal().map_err(NegError::Protocol)?;
        let local = Arc::new(set);
        let limit = u64::try_from(frame_limit)
            .unwrap_or(u64::MAX)
            .clamp(FRAME_MIN, FRAME_MAX);
        let mut neg =
            Negentropy::owned(Shared(Arc::clone(&local)), limit).map_err(NegError::Protocol)?;
        let first = neg.initiate().map_err(NegError::Protocol)?;
        let hasher = RandomState::new();
        let rounds_max = Self::rounds_max(local.size().map_err(NegError::Protocol)?);
        Ok(Self {
            sub: format!("neg-{}-{}", window.start, window.end),
            window,
            local,
            neg,
            sent: HashSet::from([hasher.hash_one(&first)]),
            first,
            need: HashSet::new(),
            have: HashSet::new(),
            hasher,
            rounds: 0,
            rounds_max,
            ended: false,
        })
    }

    /// The most relay frames a session of `local` ids reads. A relay can name new bounds in every round, so neither
    /// the repeat check nor `SET_MAX` alone ends it. Measured with the `negentropy` crate on both sides, frames of
    /// 4,096 B, no id shared: 400,000 ids per side took 8,681 rounds (1 per 92 ids of the two sets), 400,000 ids on
    /// the relay only took 5,371 (1 per 74); frames of 500,000 B took 14 rounds for 100,000 ids per side. The bound
    /// allows 1 round per 16 ids of the local set and of the largest relay set, 4 times the worst measured rate.
    fn rounds_max(local: usize) -> usize {
        64 + (local + SET_MAX) / 16
    }

    /// The subscription id of the reconciliation: a frame of another one is not for this client.
    pub fn sub(&self) -> &str {
        &self.sub
    }

    /// `NEG-OPEN` with the window as `since` and `until` (both included by NIP-01).
    pub fn open(&self) -> ClientMsg {
        ClientMsg::Open {
            sub: self.sub.clone(),
            since: self.window.start,
            until: self.window.end - 1,
            payload: self.first.clone(),
        }
    }

    /// `NEG-CLOSE`, sent after `Done` and after an `Error`.
    pub fn close(&self) -> ClientMsg {
        ClientMsg::Close {
            sub: self.sub.clone(),
        }
    }

    pub fn on_msg(&mut self, msg: &RelayMsg) -> Step {
        if self.ended {
            return Step::Error(NegError::Ended);
        }
        let step = self.step(msg);
        self.ended = !matches!(step, Step::Send(_));
        step
    }

    fn step(&mut self, msg: &RelayMsg) -> Step {
        match msg {
            RelayMsg::Msg { sub, .. } | RelayMsg::Err { sub, .. } if *sub != self.sub => {
                Step::Error(NegError::UnknownSub)
            }
            RelayMsg::Err { reason, max, .. } => {
                if reason == "blocked" || reason.starts_with("blocked:") {
                    Step::Blocked {
                        max: *max,
                        reason: reason.clone(),
                    }
                } else {
                    Step::Error(NegError::Closed {
                        reason: reason.clone(),
                    })
                }
            }
            RelayMsg::Msg { payload, .. } => {
                self.rounds += 1;
                if self.rounds > self.rounds_max {
                    return Step::Error(NegError::TooManyRounds);
                }
                let (mut have, mut need) = (Vec::new(), Vec::new());
                match self.neg.reconcile_with_ids(payload, &mut have, &mut need) {
                    Err(e) => Step::Error(NegError::Protocol(e)),
                    Ok(next) => {
                        self.have.extend(have);
                        self.need.extend(need);
                        if self.need.len() > SET_MAX {
                            return Step::Error(NegError::SetTooLarge);
                        }
                        match next {
                            // A repeated frame also catches a repeated payload: the same payload gets the same answer.
                            Some(payload) if !self.sent.insert(self.hasher.hash_one(&payload)) => {
                                Step::Error(NegError::NoProgress)
                            }
                            Some(payload) => Step::Send(ClientMsg::Msg {
                                sub: self.sub.clone(),
                                payload,
                            }),
                            None => self.done(),
                        }
                    }
                }
            }
        }
    }

    /// The lists, read against the local set: `have` gets each id's `created_at`, and `need` loses every local id,
    /// which only a relay that lists one id in two ranges can put there.
    fn done(&mut self) -> Step {
        let mut need = std::mem::take(&mut self.need);
        let mut have = Vec::with_capacity(self.have.len());
        let size = match self.local.size() {
            Ok(size) => size,
            Err(e) => return Step::Error(NegError::Protocol(e)),
        };
        let scan = self.local.iterate(0, size, &mut |item: Item, _| {
            if self.have.contains(&item.id) {
                have.push((EventId(*item.id), item.timestamp));
            }
            need.remove(&item.id);
            Ok(true)
        });
        if let Err(e) = scan {
            return Step::Error(NegError::Protocol(e));
        }
        let mut need: Vec<EventId> = need.into_iter().map(|id| EventId(*id)).collect();
        need.sort_unstable();
        let remote = size - have.len() + need.len();
        Step::Done {
            need,
            have,
            remote_ids: u64::try_from(remote).unwrap_or(u64::MAX),
        }
    }
}

/// The local set, held by the negentropy instance and by the client, which reads the `created_at` of the have ids
/// from it, so the set is in memory once (about 40 B per id, docs/spec/collect.md#nip77).
struct Shared(Arc<NegentropyStorageVector>);

impl NegentropyStorageBase for Shared {
    fn size(&self) -> Result<usize, negentropy::Error> {
        self.0.size()
    }

    fn get_item(&self, i: usize) -> Result<Option<Item>, negentropy::Error> {
        self.0.get_item(i)
    }

    fn iterate(
        &self,
        begin: usize,
        end: usize,
        cb: &mut dyn FnMut(Item, usize) -> Result<bool, negentropy::Error>,
    ) -> Result<(), negentropy::Error> {
        self.0.iterate(begin, end, cb)
    }

    fn find_lower_bound(&self, first: usize, last: usize, value: &Bound) -> usize {
        self.0.find_lower_bound(first, last, value)
    }
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    s.as_bytes()
        .chunks(2)
        .map(|pair| match pair {
            [hi, lo] => Some((nibble(*hi)? << 4) | nibble(*lo)?),
            _ => None,
        })
        .collect()
}

fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0xf)]));
    }
    out
}
