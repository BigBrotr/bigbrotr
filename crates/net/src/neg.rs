//! The NIP-77 client: the reconciliation as a pure state machine (docs/spec/collect.md#nip77). No socket, no clock,
//! no task: the session sends what `Step::Send` holds and ends on every other step. The reconciliation is the pinned
//! `negentropy` crate; the frames are those of `msg`. The server side is `server`.

use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;

use bigbrotr_core::{EventId, Kind, Window};
use negentropy::{Bound, Id, Item, Negentropy, NegentropyStorageBase, NegentropyStorageVector};

use crate::msg::{ClientMsg, Filter, Malformed, RelayMsg};

mod server;
pub use server::{Caps, Refused, ServerSet, Session};

/// The largest message inside a NIP-77 session, in bytes (docs/spec/flow.md#path, step 2).
pub const MESSAGE_MAX: usize = 2 << 20;
/// The client frame limit lies in these bounds (docs/spec/collect.md#class): the smallest limit that the negentropy
/// reference accepts, and the strfry frame. Our largest frame in hex is so about 1 MB, below `MESSAGE_MAX`.
pub const FRAME_MIN: u64 = 4_096;
pub const FRAME_MAX: u64 = 500_000;
/// The largest relay set of one window (start value, `actor::Limits::neg_set_max`): a window is cut to at most
/// 1,000,000 events, strfry's `maxSyncEvents` (docs/spec/collect.md#nip77, "Windows"). It bounds `need`.
pub const SET_MAX: usize = 1_000_000;

/// Why a reconciliation ended early. Caused by the other side: a session state, never a program error.
#[derive(Debug, PartialEq, Eq)]
pub enum NegError {
    /// The window holds no second.
    EmptyWindow,
    /// A frame over `MESSAGE_MAX`, read no further.
    TooLarge,
    /// Not a `COUNT`, `NEG-MSG` or `NEG-ERR` frame of its shape, in strict JSON; or, for the reconciliation, a
    /// frame of another type; or, for the server side, a payload with a range that is not of the protocol's layout.
    Malformed,
    /// The `NEG-MSG` payload is not hex of whole bytes.
    BadHex,
    /// A frame for another subscription.
    UnknownSub,
    /// The client would send a frame it sent before. Its answer to a range depends on the range only, never on the
    /// relay's fingerprint, so the relay would get the same question again: a loop. An honest exchange cuts each
    /// range finer and never repeats a client frame.
    NoProgress,
    /// The relay named more than `set_max` ids that the client lacks: more than one window can hold.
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
    window: Window,
    local: Arc<NegentropyStorageVector>,
    neg: Negentropy<'static, Shared>,
    first: Vec<u8>,
    need: HashSet<Id>,
    have: HashSet<Id>,
    /// The hashes of the client frames sent, the first one included.
    sent: HashSet<u64>,
    hasher: RandomState,
    set_max: usize,
    rounds: usize,
    rounds_max: usize,
    ended: bool,
}

impl Client {
    /// `window`: the `created_at` window, `t_to` excluded. Only local ids inside it enter the set; so an id with
    /// `created_at` 2^64 − 1 never does, the value the protocol keeps for its open bound
    /// (docs/spec/collect.md#req-walk, rule 10). `frame_limit` is held between `FRAME_MIN` and `FRAME_MAX`.
    /// `set_max`: the largest relay set of the window.
    pub fn new(
        window: Window,
        local: Vec<(u64, EventId)>,
        frame_limit: usize,
        set_max: usize,
    ) -> Result<Self, NegError> {
        if window.is_empty() {
            return Err(NegError::EmptyWindow);
        }
        let mut set = NegentropyStorageVector::with_capacity(local.len());
        for (at, id) in local.into_iter().filter(|(at, _)| window.contains(*at)) {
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
        let rounds_max = Self::rounds_max(local.size().map_err(NegError::Protocol)?, set_max);
        Ok(Self {
            sub: format!("neg-{}-{}", window.t_from, window.t_to),
            window,
            local,
            neg,
            sent: HashSet::from([hasher.hash_one(&first)]),
            first,
            need: HashSet::new(),
            have: HashSet::new(),
            hasher,
            set_max,
            rounds: 0,
            rounds_max,
            ended: false,
        })
    }

    /// The most relay frames a session of `local` ids reads. A relay can name new bounds in every round, so neither
    /// the repeat check nor `set_max` alone ends it. Measured with the `negentropy` crate on both sides, frames of
    /// 4,096 B, no id shared: 400,000 ids per side took 8,681 rounds (1 per 92 ids of the two sets), 400,000 ids on
    /// the relay only took 5,371 (1 per 74); frames of 500,000 B took 14 rounds for 100,000 ids per side. The bound
    /// allows 1 round per 16 ids of the local set and of the largest relay set, 4 times the worst measured rate.
    fn rounds_max(local: usize, set_max: usize) -> usize {
        64 + (local + set_max) / 16
    }

    /// The subscription id of the reconciliation: a frame of another one is not for this client.
    pub fn sub(&self) -> &str {
        &self.sub
    }

    /// `NEG-OPEN` with the window as `since` and `until` (both included by NIP-01), and `kinds` when the session lists
    /// them: the local set then holds ids of those kinds only (`actor::LocalSet`).
    pub fn open(&self, kinds: Option<Arc<[Kind]>>) -> ClientMsg {
        ClientMsg::NegOpen {
            sub: self.sub.clone(),
            filter: Filter {
                kinds,
                since: Some(self.window.t_from),
                until: Some(self.window.t_to - 1),
                limit: None,
            },
            payload: self.first.clone(),
        }
    }

    /// `NEG-CLOSE`, sent after `Done` and after an `Error`.
    pub fn close(&self) -> ClientMsg {
        ClientMsg::NegClose {
            sub: self.sub.clone(),
        }
    }

    /// The step after a `NEG-MSG` or a `NEG-ERR` of the relay.
    pub fn on_msg(&mut self, msg: &RelayMsg<'_>) -> Step {
        if self.ended {
            return Step::Error(NegError::Ended);
        }
        let step = self.step(msg);
        self.ended = !matches!(step, Step::Send(_));
        step
    }

    fn step(&mut self, msg: &RelayMsg<'_>) -> Step {
        match msg {
            RelayMsg::NegMsg { sub, .. } | RelayMsg::NegErr { sub, .. } if *sub != self.sub => {
                Step::Error(NegError::UnknownSub)
            }
            RelayMsg::NegErr { reason, max, .. } => {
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
            RelayMsg::NegMsg { payload, .. } => {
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
                        if self.need.len() > self.set_max {
                            return Step::Error(NegError::SetTooLarge);
                        }
                        match next {
                            // A repeated frame also catches a repeated payload: the same payload gets the same answer.
                            Some(payload) if !self.sent.insert(self.hasher.hash_one(&payload)) => {
                                Step::Error(NegError::NoProgress)
                            }
                            Some(payload) => Step::Send(ClientMsg::NegMsg {
                                sub: self.sub.clone(),
                                payload,
                            }),
                            None => self.done(),
                        }
                    }
                }
            }
            _ => Step::Error(NegError::Malformed),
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
