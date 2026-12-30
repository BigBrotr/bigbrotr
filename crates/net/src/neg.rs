//! The NIP-77 client: the reconciliation as a pure state machine (docs/spec/collect.md#nip77). No socket, no clock,
//! no task: the session sends what `Step::Send` holds and ends on every other step. The reconciliation is the pinned
//! `negentropy` crate; the frames are those of `msg`. The server side is `server`.

use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};
use std::ops::Range;
use std::sync::Arc;

use bigbrotr_core::{EventId, Kind, Window};
use negentropy::{Bound, Id, Item, Negentropy, NegentropyStorageBase};

use crate::msg::{ClientMsg, Filter, Malformed, RelayMsg};

mod room;
mod server;
pub use room::{ListPermit, ListRoom};
pub use server::{Caps, RECORD, Refused, Room, Seat, ServerSet, Session};

/// The largest message inside a NIP-77 session, in bytes (docs/spec/flow.md#path, step 2).
pub const MESSAGE_MAX: usize = 2 << 20;
/// The client frame limit lies in these bounds (docs/spec/collect.md#class): the smallest limit that the negentropy
/// reference accepts, and the strfry frame. Our largest frame in hex is so about 1 MB, below `MESSAGE_MAX`.
pub const FRAME_MIN: u64 = 4_096;
pub const FRAME_MAX: u64 = 500_000;
/// The largest relay set of one window (start value, `actor::Limits::neg_set_max`): a window is cut to at most
/// 1,000,000 events, strfry's `maxSyncEvents` (docs/spec/collect.md#nip77, "Windows").
pub const SET_MAX: usize = 1_000_000;
/// The most ids that a reconciliation keeps before its window is cut (start value, `actor::Limits::neg_kept_max`,
/// docs/spec/flow.md#neg-lists).
pub const KEPT_MAX: usize = 65_536;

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
    /// The two lists have more than `kept_max` ids: the window is too large for the room of the lists.
    TooManyIds,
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

/// The ids that this installation saw on the relay, each with its `created_at`, in the order of the protocol and no
/// id twice. The pieces of a session read it in place, so the set is in memory once (about 40 B per id,
/// docs/spec/collect.md#nip77).
#[derive(Clone, Debug, Default)]
pub struct Local(Arc<Vec<(u64, EventId)>>);

impl From<Vec<(u64, EventId)>> for Local {
    fn from(mut ids: Vec<(u64, EventId)>) -> Self {
        ids.sort_unstable();
        ids.dedup();
        // The set stays for the whole session, and the room that a `Vec` grew beyond it is counted nowhere.
        ids.shrink_to_fit();
        Self(Arc::new(ids))
    }
}

impl Local {
    /// The places of the ids inside `w`.
    pub(crate) fn within(&self, w: Window) -> Range<usize> {
        let below = |t: u64| self.0.partition_point(|(at, _)| *at < t);
        below(w.t_from)..below(w.t_to)
    }

    /// The `created_at` of the oldest id inside `w` that is not in `have`, the list of a reconciliation of `w`, which has
    /// the order of the set: the oldest one that both sides hold.
    pub(crate) fn oldest_beside(&self, w: Window, have: &[(EventId, u64)]) -> Option<u64> {
        let ids = self.0.get(self.within(w)).unwrap_or_default();
        let lost = ids.iter().zip(have).take_while(|((_, a), (b, _))| a == b);
        ids.get(lost.count()).map(|(at, _)| *at)
    }

    /// The ids of the second `at` that are not in `have`, as in `oldest_beside`.
    pub(crate) fn beside_at<'a>(
        &'a self,
        at: u64,
        have: &'a [(EventId, u64)],
    ) -> impl Iterator<Item = &'a EventId> {
        let from = have.partition_point(|(_, t)| *t < at);
        let lost = have[from..].iter().take_while(move |(_, t)| *t == at);
        let mut lost = lost.map(|(id, _)| id).peekable();
        let second = Window {
            t_from: at,
            t_to: at.saturating_add(1),
        };
        let ids = self.0.get(self.within(second)).unwrap_or_default();
        // Both have the order of the set.
        ids.iter()
            .map(|(_, id)| id)
            .filter(move |id| lost.next_if_eq(id).is_none())
    }
}

/// The client side of one reconciliation. Each relay frame gives one `Step`; every step but `Send` ends it.
pub struct Client {
    sub: String,
    window: Window,
    local: Part,
    neg: Negentropy<'static, Part>,
    first: Vec<u8>,
    /// The two lists as the rounds gave them: a relay can name an id again, so an id can be here twice (`keep`).
    need: Vec<Id>,
    have: Vec<Id>,
    /// The hashes of the client frames sent, the first one included.
    sent: HashSet<u64>,
    hasher: RandomState,
    kept_max: usize,
    rounds: usize,
    rounds_max: usize,
    ended: bool,
}

impl Client {
    /// `window`: the `created_at` window, `t_to` excluded. Only local ids inside it enter the set; so an id with
    /// `created_at` 2^64 − 1 never does, the value the protocol keeps for its open bound
    /// (docs/spec/collect.md#req-walk, rule 10). `frame_limit` is held between `FRAME_MIN` and `FRAME_MAX`.
    /// `kept_max`: the most ids of the two lists together. The relay's set can be larger: an id that both sides have
    /// is in no list.
    pub fn new(
        window: Window,
        local: impl Into<Local>,
        frame_limit: usize,
        kept_max: usize,
    ) -> Result<Self, NegError> {
        if window.is_empty() {
            return Err(NegError::EmptyWindow);
        }
        let set = local.into();
        let at = set.within(window);
        let local = Part { set, at };
        let limit = u64::try_from(frame_limit)
            .unwrap_or(u64::MAX)
            .clamp(FRAME_MIN, FRAME_MAX);
        let mut neg = Negentropy::owned(local.clone(), limit).map_err(NegError::Protocol)?;
        let first = neg.initiate().map_err(NegError::Protocol)?;
        let hasher = RandomState::new();
        let rounds_max = Self::rounds_max(local.at.len(), kept_max);
        Ok(Self {
            sub: format!("neg-{}-{}", window.t_from, window.t_to),
            window,
            local,
            neg,
            sent: HashSet::from([hasher.hash_one(&first)]),
            first,
            need: Vec::new(),
            have: Vec::new(),
            hasher,
            kept_max,
            rounds: 0,
            rounds_max,
            ended: false,
        })
    }

    /// The most relay frames a session of `local` ids reads. A relay can name new bounds in every round, so neither
    /// the repeat check nor `kept_max` alone ends it. Measured with the `negentropy` crate on both sides, frames of
    /// 4,096 B, no id shared: 400,000 ids per side took 8,681 rounds (1 per 92 ids of the two sets), 400,000 ids on
    /// the relay only took 5,371 (1 per 74); frames of 500,000 B took 14 rounds for 100,000 ids per side. The bound
    /// allows 1 round per 16 ids of the local set and of the ids that only the relay can have, 4 times the worst
    /// measured rate.
    fn rounds_max(local: usize, kept_max: usize) -> usize {
        64 + (local + kept_max) / 16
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
                    Ok(_) if !is_whole(payload) => {
                        Step::Error(NegError::Protocol(negentropy::Error::ParseEndsPrematurely))
                    }
                    Ok(next) => {
                        if !self.keep(have, need) {
                            return Step::Error(NegError::TooManyIds);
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

    /// Adds the lists of one round; whether the ids kept stay within `kept_max`. An id that a relay names again and
    /// again counts once: the repeats leave when the lists pass the limit.
    fn keep(&mut self, have: Vec<Id>, need: Vec<Id>) -> bool {
        self.have.extend(have);
        self.need.extend(need);
        let within = |c: &Self| c.have.len() + c.need.len() <= c.kept_max;
        if !within(self) {
            self.sort();
        }
        within(self)
    }

    /// The lists in the order of the ids, no id twice in one of them.
    fn sort(&mut self) {
        for list in [&mut self.have, &mut self.need] {
            list.sort_unstable();
            list.dedup();
        }
    }

    /// The lists, read against the local set: `have` gets each id's `created_at`, and `need` loses every local id,
    /// which only a relay that lists one id in two ranges can put there.
    fn done(&mut self) -> Step {
        self.sort();
        let (listed, mut need) = (
            std::mem::take(&mut self.have),
            std::mem::take(&mut self.need),
        );
        let mut have = Vec::with_capacity(listed.len());
        let mut local = Vec::new();
        for (at, id) in self.local.ids() {
            let key = Id::from_byte_array(id.0);
            if listed.binary_search(&key).is_ok() {
                have.push((*id, *at));
            }
            if need.binary_search(&key).is_ok() {
                local.push(key);
            }
        }
        if !local.is_empty() {
            local.sort_unstable();
            need.retain(|id| local.binary_search(id).is_err());
        }
        let need: Vec<EventId> = need.into_iter().map(|id| EventId(*id)).collect();
        let remote = self.local.at.len() - have.len() + need.len();
        Step::Done {
            need,
            have,
            remote_ids: u64::try_from(remote).unwrap_or(u64::MAX),
        }
    }
}

/// Whether `payload` ends where one of its ranges ends. The `negentropy` crate reads a number that is cut off as 0, so
/// `61 00 00 02` would say that the relay has no id that we do not name.
fn is_whole(payload: &[u8]) -> bool {
    // The first byte is the version of the protocol.
    let mut rest = payload.get(1..).unwrap_or_default();
    while !rest.is_empty() {
        if range(&mut rest).is_none() {
            return false;
        }
    }
    true
}

/// Takes one range off `rest`: the time of its upper bound, the length and the bytes of an id prefix, its mode, and
/// nothing, a fingerprint of 16 bytes or a count of ids and the ids. `None`: it is cut off.
fn range(rest: &mut &[u8]) -> Option<()> {
    let _time = number(rest)?;
    let prefix = number(rest)?;
    rest.split_off(..usize::try_from(prefix).ok()?)?;
    let body = match number(rest)? {
        1 => 16,
        2 => number(rest)?.checked_mul(32)?,
        _ => 0,
    };
    rest.split_off(..usize::try_from(body).ok()?)?;
    Some(())
}

/// A number of the protocol: groups of 7 bits, the highest first, the high bit set on every byte but the last.
fn number(rest: &mut &[u8]) -> Option<u64> {
    let mut n = 0;
    loop {
        let byte = *rest.split_off_first()?;
        n = (n << 7) | u64::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            return Some(n);
        }
    }
}

/// The local ids of one window, read in place by the negentropy instance and by the client.
#[derive(Clone)]
struct Part {
    set: Local,
    at: Range<usize>,
}

impl Part {
    fn ids(&self) -> &[(u64, EventId)] {
        self.set.0.get(self.at.clone()).unwrap_or_default()
    }
}

fn item((at, id): &(u64, EventId)) -> Item {
    Item::with_timestamp_and_id(*at, Id::from_byte_array(id.0))
}

impl NegentropyStorageBase for Part {
    fn size(&self) -> Result<usize, negentropy::Error> {
        Ok(self.at.len())
    }

    fn get_item(&self, i: usize) -> Result<Option<Item>, negentropy::Error> {
        Ok(self.ids().get(i).map(item))
    }

    fn iterate(
        &self,
        begin: usize,
        end: usize,
        cb: &mut dyn FnMut(Item, usize) -> Result<bool, negentropy::Error>,
    ) -> Result<(), negentropy::Error> {
        let ids = self.ids().get(begin..end);
        for (i, id) in ids.ok_or(negentropy::Error::BadRange)?.iter().enumerate() {
            if !cb(item(id), begin + i)? {
                break;
            }
        }
        Ok(())
    }

    fn find_lower_bound(&self, first: usize, last: usize, value: &Bound) -> usize {
        let ids = self.ids().get(first..last).unwrap_or_default();
        first + ids.partition_point(|id| item(id) < value.item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the clients of the pieces of a window copy no id of the local set, so collect counts it once, at 40 B an
    // id. Source of truth: 8 B of `created_at` and 32 B of id, and the addresses that each client and its negentropy
    // instance read. Hostile: an id twice, in a `Vec` with more room than ids.
    #[test]
    fn pieces_read_the_local_set_in_place() {
        let mut ids = Vec::with_capacity(5_000);
        ids.extend((0..1_000).map(|t| (t, EventId([7; 32]))));
        ids.push((0, EventId([7; 32])));
        let local = Local::from(ids);
        assert_eq!((local.0.len(), local.0.capacity()), (1_000, 1_000));
        assert_eq!(size_of_val(local.0.as_slice()), 40 * 1_000);
        let set = local.0.as_ptr_range();
        let clients: Vec<Client> = (0..4)
            .map(|k| Window {
                t_from: k * 250,
                t_to: (k + 1) * 250,
            })
            .map(|w| Client::new(w, local.clone(), 500_000, KEPT_MAX).unwrap())
            .collect();
        for client in &clients {
            let piece = client.local.ids().as_ptr_range();
            assert_eq!(client.local.at.len(), 250);
            assert!(set.start <= piece.start && piece.end <= set.end);
        }
        // The set of this test, and for each client its own reference and that of its instance.
        assert_eq!(Arc::strong_count(&local.0), 1 + 2 * clients.len());
    }
}
