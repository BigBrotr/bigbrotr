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
    /// Open sessions of one connection.
    pub per_connection: usize,
    /// Open sessions of the instance.
    pub per_instance: usize,
}

impl Caps {
    pub const START: Caps = Caps {
        records: 1_000_000,
        per_connection: 2,
        per_instance: 16,
    };
}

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
    /// The connection of each open session.
    open: Arc<Mutex<Vec<u64>>>,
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
        self.seat(conn)?.open(records)
    }

    /// The place of a session of the connection `conn`, before its records are read; free again when it drops.
    pub fn seat(&self, conn: u64) -> Result<Seat, Refused> {
        Ok(Seat {
            slot: self.slot(conn)?,
            cap: self.caps.records,
        })
    }

    fn slot(&self, conn: u64) -> Result<Slot, Refused> {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let Caps {
            per_connection,
            per_instance,
            ..
        } = self.caps;
        let count = open.iter().filter(|c| **c == conn).count() + 1;
        if count > per_connection {
            return Err(Refused::Connection {
                count,
                cap: per_connection,
            });
        }
        let count = open.len() + 1;
        if count > per_instance {
            return Err(Refused::Instance {
                count,
                cap: per_instance,
            });
        }
        open.push(conn);
        Ok(Slot {
            conn,
            open: Arc::clone(&self.open),
        })
    }
}

/// A place for a session among those of its connection and of the instance.
pub struct Seat {
    slot: Slot,
    cap: usize,
}

impl Seat {
    /// The session over `records`, (`created_at`, id) in any order; a repeated record counts against the cap and enters
    /// the set once. A record at 2^64 − 1 is left out, the value the protocol keeps for its open bound
    /// (docs/spec/collect.md#req-walk, rule 10). No more than the cap is held.
    pub fn open(
        self,
        records: impl IntoIterator<Item = (u64, EventId)>,
    ) -> Result<Session, Refused> {
        let Seat { slot, cap } = self;
        let records = records.into_iter();
        let mut set = NegentropyStorageVector::with_capacity(records.size_hint().0.min(cap));
        let mut count = 0;
        for (at, id) in records.filter(|(at, _)| *at != u64::MAX) {
            count += 1;
            if count <= cap {
                set.insert(at, Id::from_byte_array(id.0))?;
            }
        }
        if count > cap {
            return Err(Refused::Records { count, cap });
        }
        set.seal()?;
        Ok(Session(Some((Negentropy::owned(set, FRAME_MAX)?, slot))))
    }
}

/// The place, until it drops.
struct Slot {
    conn: u64,
    open: Arc<Mutex<Vec<u64>>>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(i) = open.iter().position(|c| *c == self.conn) {
            open.swap_remove(i);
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
