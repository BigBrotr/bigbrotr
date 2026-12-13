//! The types that cross lanes: the event, its parsing and verification, the admitted copy, the session status, byte permits, the refused class, canonical URLs. No I/O, not async.

// The dependency set of v0.1 and v0.2: cargo warns on a dependency that no code uses. Each line goes when code uses its crate.
use idna as _;
use schemars as _;

mod event;
pub mod permit;
pub mod refusal;
pub mod session;
pub mod verify;

pub use event::{Parsed, parse};

/// SHA-256 of the NIP-01 serialization of an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EventId(pub [u8; 32]);

/// The x-only public key of the author (BIP-340).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PubKey(pub [u8; 32]);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Kind(pub u16);

/// Never reused, also after a restore.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RelayId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(pub u64);

/// One event as `parse` read it: the seven fields of NIP-01, nothing else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub id: EventId,
    pub pubkey: PubKey,
    pub created_at: u64,
    pub kind: Kind,
    pub tags: Vec<Vec<String>>,
    pub content: String,
    pub sig: [u8; 64],
}

/// The storage level of a kind; stored as meta = 10, lean = 20, full = 30; `Skip` stores nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Level {
    Full,
    Lean,
    Meta,
    Skip,
}

/// The level of each kind. v0.1 has one level for every kind; the kinds, ranges, the `encrypted` group and the
/// classes come with the levels at v0.2 (docs/spec/collect.md#levels).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KindPolicy {
    every: Level,
}

impl KindPolicy {
    /// One level for every kind (v0.1: `Level::Full`).
    pub fn all(level: Level) -> Self {
        Self { every: level }
    }

    pub fn level(&self, _kind: Kind) -> Level {
        self.every
    }
}

/// How a copy reached us.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Method {
    Live,
    Req,
    Neg,
    Import,
}

/// The access of a session; store writes (`Method`, `Auth`) as the reserved `live_auth`, `req_auth`, `neg_auth`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Access {
    Anon,
    Auth,
}

/// How history is asked from a relay (docs/spec/collect.md#class).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    Nip77,
    Paged,
    Live,
}

/// One message as a relay sent it: the event object, its bytes untouched. The byte permit joins it at v0.2
/// (docs/spec/flow.md#permits).
#[derive(Clone, Debug)]
pub struct Received {
    pub relay: RelayId,
    pub session: SessionId,
    pub method: Method,
    pub raw: bytes::Bytes,
    pub recv_ms: i64,
}
