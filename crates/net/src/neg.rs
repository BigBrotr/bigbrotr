//! The NIP-77 client: the `NEG-*` frames and the reconciliation as a pure state machine
//! (docs/spec/collect.md#nip77). No socket, no clock, no task: the session sends what `Step::Send` holds and ends on
//! every other step. The reconciliation is the pinned `negentropy` crate; the framing is our own.

use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};
use std::ops::Range;
use std::sync::Arc;

use bigbrotr_core::EventId;
use negentropy::{Bound, Id, Item, Negentropy, NegentropyStorageBase, NegentropyStorageVector};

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

/// A cursor over one frame: strict JSON, only the parts a NIP-77 frame holds (strings and one unsigned integer).
struct Reader<'a> {
    raw: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn skip_space(&mut self) {
        while matches!(self.raw.get(self.at), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn next_is(&mut self, c: u8) -> bool {
        self.skip_space();
        self.raw.get(self.at) == Some(&c)
    }

    fn next_is_end(&mut self) -> bool {
        self.skip_space();
        self.at == self.raw.len()
    }

    fn token(&mut self, c: u8) -> Result<(), NegError> {
        if self.next_is(c) {
            self.at += 1;
            Ok(())
        } else {
            Err(NegError::Malformed)
        }
    }

    fn byte(&mut self) -> Result<u8, NegError> {
        let c = *self.raw.get(self.at).ok_or(NegError::Malformed)?;
        self.at += 1;
        Ok(c)
    }

    fn string(&mut self) -> Result<String, NegError> {
        self.token(b'"')?;
        let mut out = Vec::new();
        loop {
            match self.byte()? {
                b'"' => break,
                b'\\' => {
                    let c = match self.byte()? {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => self.code_point()?,
                        _ => return Err(NegError::Malformed),
                    };
                    out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                }
                c if c < 0x20 => return Err(NegError::Malformed),
                c => out.push(c),
            }
        }
        String::from_utf8(out).map_err(|_| NegError::Malformed)
    }

    /// The character of a `\u` escape whose `\u` is read; a surrogate only as a high and low pair.
    fn code_point(&mut self) -> Result<char, NegError> {
        let first = self.hex4()?;
        let code = match first {
            0xD800..=0xDBFF => {
                if self.byte()? != b'\\' || self.byte()? != b'u' {
                    return Err(NegError::Malformed);
                }
                let low = self.hex4()?;
                if !(0xDC00..=0xDFFF).contains(&low) {
                    return Err(NegError::Malformed);
                }
                0x10000 + ((first - 0xD800) << 10) + (low - 0xDC00)
            }
            _ => first,
        };
        char::from_u32(code).ok_or(NegError::Malformed)
    }

    fn hex4(&mut self) -> Result<u32, NegError> {
        let mut n = 0;
        for _ in 0..4 {
            n = (n << 4) | u32::from(nibble(self.byte()?).ok_or(NegError::Malformed)?);
        }
        Ok(n)
    }

    /// A JSON integer ≥ 0 that fits a u64: no sign, fraction or exponent, no leading zero.
    fn uint(&mut self) -> Result<u64, NegError> {
        self.skip_space();
        let start = self.at;
        let mut n: u64 = 0;
        while let Some(c) = self.raw.get(self.at).filter(|c| c.is_ascii_digit()) {
            n = n
                .checked_mul(10)
                .and_then(|n| n.checked_add(u64::from(c - b'0')))
                .ok_or(NegError::Malformed)?;
            self.at += 1;
        }
        let digits = self.at - start;
        if digits == 0 || (digits > 1 && self.raw[start] == b'0') {
            return Err(NegError::Malformed);
        }
        Ok(n)
    }
}

fn nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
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
