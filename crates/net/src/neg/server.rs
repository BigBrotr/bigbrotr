//! The NIP-77 server: the responder over the records of one filter (docs/spec/api.md#archive-relay). No socket and
//! no store: the relay gives the records and sends each answer in a `NEG-MSG`.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use bigbrotr_core::EventId;
use negentropy::{
    FINGERPRINT_SIZE, ID_SIZE, Id, Negentropy, NegentropyStorageVector, PROTOCOL_VERSION,
};

use super::{FRAME_MAX, MESSAGE_MAX, NegError};

/// What the server side holds at once. `START` is the row "NIP-77 server" of docs/spec/config.md#constants.
#[derive(Clone, Copy, Debug)]
pub struct Caps {
    /// Records in the set of one session.
    pub records: usize,
    /// Records in memory for all sessions, `RECORD` bytes each.
    pub in_memory: usize,
    /// Open sessions of one connection.
    pub per_connection: usize,
    /// Open sessions of the instance.
    pub per_instance: usize,
}

impl Caps {
    pub const START: Caps = Caps {
        records: 1_000_000,
        in_memory: 16_000_000,
        per_connection: 2,
        per_instance: 16,
    };

    /// The most records of one session: also one that is alone leaves room for the next.
    pub fn of_one(&self) -> usize {
        self.records.min(self.in_memory / 2)
    }
}

/// The bytes of a record in a set and in the list of its session: the second and the id.
pub const RECORD: usize = 40;
/// The records that go from the list to the set before the list gives their memory back.
const STEP: usize = 1 << 16;

/// Why no session opened. `count` is what the asked session would make, so it is above `cap`. The text is the reason
/// of the `NEG-ERR`: a client that reads `blocked` asks a smaller set, so a refusal that no smaller set helps is
/// `rate-limited`.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    Records {
        count: usize,
        cap: usize,
    },
    Connection {
        count: usize,
        cap: usize,
    },
    Instance {
        count: usize,
        cap: usize,
    },
    /// The other sessions hold the memory: a session may have `room` records now.
    Memory {
        room: usize,
    },
    /// The `negentropy` crate did not take the set.
    Protocol(negentropy::Error),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Records { count, cap } => {
                write!(
                    f,
                    "blocked: {count} records, limit {cap}; narrow the filter"
                )
            }
            Self::Connection { count, cap } => {
                write!(
                    f,
                    "rate-limited: {count} sessions on this connection, limit {cap}"
                )
            }
            Self::Instance { count, cap } => {
                write!(
                    f,
                    "rate-limited: {count} sessions on this relay, limit {cap}"
                )
            }
            Self::Memory { room } => {
                write!(
                    f,
                    "rate-limited: the sessions of this relay leave room for {room} records; ask later, or narrow the \
                     filter"
                )
            }
            Self::Protocol(e) => write!(f, "error: negentropy: {e}"),
        }
    }
}

impl core::error::Error for Refused {}

impl From<negentropy::Error> for Refused {
    fn from(e: negentropy::Error) -> Self {
        Self::Protocol(e)
    }
}

/// The server side of one instance: it opens each session and counts the open ones against the caps.
pub struct ServerSet {
    caps: Caps,
    open: Arc<Mutex<Places>>,
}

#[derive(Default)]
struct Places {
    /// The connection of each open session.
    conns: Vec<u64>,
    /// The records that they hold in memory, and what `room` gave.
    held: usize,
}

impl ServerSet {
    pub fn new(caps: Caps) -> Self {
        Self {
            caps,
            open: Arc::default(),
        }
    }

    /// A session of the connection `conn` over `records`. The first record is read once the session has its place, so
    /// an iterator that reads the store costs nothing for a connection at its cap.
    pub fn open(
        &self,
        conn: u64,
        records: impl IntoIterator<Item = (u64, EventId)>,
    ) -> Result<Session, Refused> {
        self.seat(conn)?.open(records.into_iter().collect())
    }

    /// The place of a session of the connection `conn`, before its records are read; free again when it drops.
    pub fn seat(&self, conn: u64) -> Result<Seat, Refused> {
        Ok(Seat {
            slot: self.slot(conn)?,
            caps: self.caps,
        })
    }

    /// Room for `records` that are no session, in the memory of the sessions; free again when it drops.
    pub fn room(&self, records: usize) -> Result<Room, Refused> {
        let mut slot = Slot {
            conn: None,
            held: 0,
            open: Arc::clone(&self.open),
        };
        slot.hold(records, self.caps.in_memory)?;
        Ok(Room { _slot: slot })
    }

    fn slot(&self, conn: u64) -> Result<Slot, Refused> {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let Caps {
            per_connection,
            per_instance,
            ..
        } = self.caps;
        let count = open.conns.iter().filter(|c| **c == conn).count() + 1;
        if count > per_connection {
            return Err(Refused::Connection {
                count,
                cap: per_connection,
            });
        }
        let count = open.conns.len() + 1;
        if count > per_instance {
            return Err(Refused::Instance {
                count,
                cap: per_instance,
            });
        }
        open.conns.push(conn);
        Ok(Slot {
            conn: Some(conn),
            held: 0,
            open: Arc::clone(&self.open),
        })
    }
}

/// A place for a session among those of its connection and of the instance.
pub struct Seat {
    slot: Slot,
    caps: Caps,
}

impl Seat {
    /// The most records that may be read for this session now, whose memory it holds from here on: half of what is free,
    /// so that a session that opens beside it has room too, and never above the most of one.
    pub fn room(&mut self) -> usize {
        let mut open = self
            .slot
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let free = self.caps.in_memory.saturating_sub(open.held);
        let room = self.caps.of_one().min(free / 2);
        open.held += room;
        self.slot.held += room;
        room
    }

    /// The session over `records`, (`created_at`, id) in any order; a repeated record counts against the cap and enters
    /// the set once. A record at 2^64 − 1 is left out, the value the protocol keeps for its open bound
    /// (docs/spec/collect.md#req-walk, rule 10).
    pub fn open(self, mut records: Vec<(u64, EventId)>) -> Result<Session, Refused> {
        let Seat { mut slot, caps } = self;
        let cap = caps.of_one();
        records.retain(|(at, _)| *at != u64::MAX);
        let count = records.len();
        if count > cap {
            return Err(Refused::Records { count, cap });
        }
        slot.hold(count, caps.in_memory)?;
        let mut set = NegentropyStorageVector::with_capacity(count);
        // The list gives its memory back as the set takes it, so a session never holds its records twice.
        while !records.is_empty() {
            let step = records.len().saturating_sub(STEP);
            for (at, id) in records.drain(step..) {
                set.insert(at, Id::from_byte_array(id.0))?;
            }
            records.shrink_to_fit();
        }
        set.seal()?;
        Ok(Session(Some((Negentropy::owned(set, FRAME_MAX)?, slot))))
    }
}

/// What `ServerSet::room` gave, until it drops.
pub struct Room {
    _slot: Slot,
}

/// The place, until it drops.
struct Slot {
    /// `None`: of no session.
    conn: Option<u64>,
    /// Its part of `Places::held`.
    held: usize,
    open: Arc<Mutex<Places>>,
}

impl Slot {
    /// Holds `records` in memory in place of what it holds now, of `most` for all sessions.
    fn hold(&mut self, records: usize, most: usize) -> Result<(), Refused> {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let room = most.saturating_sub(open.held - self.held);
        if records > room {
            return Err(Refused::Memory { room });
        }
        open.held = open.held - self.held + records;
        self.held = records;
        Ok(())
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        open.held -= self.held;
        if let Some(i) = open.conns.iter().position(|c| Some(*c) == self.conn) {
            open.conns.swap_remove(i);
        }
    }
}

/// The server side of one reconciliation: the relay drops it at `NEG-CLOSE` and when the socket ends. An error ends it
/// at once: its set and its place are free before the relay drops it. The set goes before the place, so the caps bound
/// the sets in memory.
pub struct Session(Option<(Negentropy<'static, NegentropyStorageVector>, Slot)>);

impl Session {
    /// The payload of the `NEG-MSG` that answers `msg`, the payload of the client's `NEG-OPEN` or `NEG-MSG`; at most
    /// `FRAME_MAX` bytes. A message of another protocol version gets the version of this side alone, as NIP-77 asks.
    pub fn message(&mut self, msg: &[u8]) -> Result<Vec<u8>, NegError> {
        let Some((neg, _)) = &mut self.0 else {
            return Err(NegError::Ended);
        };
        // The hex of a longer payload is over `MESSAGE_MAX` alone.
        let answer = if msg.len() > MESSAGE_MAX / 2 {
            Err(NegError::TooLarge)
        } else if !whole(msg) {
            Err(NegError::Malformed)
        } else {
            neg.reconcile(msg).map_err(NegError::Protocol)
        };
        if answer.is_err() {
            self.0 = None;
        }
        answer
    }
}

/// Every range of the message has the layout of the protocol. The crate does not see every fault: it takes a number that
/// the end of the message cuts, or one above 64 bits, for a smaller one, and it reads no range after its answer fills
/// the frame. The version byte is its own to judge: it reads it first, and the layout of another version is unknown.
fn whole(msg: &[u8]) -> bool {
    let Some((version, mut rest)) = msg.split_first() else {
        return true;
    };
    if u64::from(*version) != PROTOCOL_VERSION {
        return true;
    }
    while !rest.is_empty() {
        if range(&mut rest).is_none() {
            return false;
        }
    }
    true
}

/// Reads past one range: its upper bound (a time, then the length of an id prefix and the prefix), its mode, and the
/// body of the mode. `None`: it is cut, or no range.
fn range(rest: &mut &[u8]) -> Option<()> {
    varint(rest)?;
    let prefix = usize::try_from(varint(rest)?).ok()?;
    if prefix > ID_SIZE {
        return None;
    }
    *rest = rest.get(prefix..)?;
    let body = match varint(rest)? {
        0 => 0,
        1 => FINGERPRINT_SIZE,
        2 => usize::try_from(varint(rest)?).ok()?.checked_mul(ID_SIZE)?,
        _ => return None,
    };
    *rest = rest.get(body..)?;
    Some(())
}

/// Base 128, the most significant group first, the high bit set on every byte but the last.
fn varint(rest: &mut &[u8]) -> Option<u64> {
    let mut n = 0u64;
    loop {
        let (b, tail) = rest.split_first()?;
        *rest = tail;
        n = n.checked_mul(128)? | u64::from(b & 0x7f);
        if *b < 0x80 {
            return Some(n);
        }
    }
}
