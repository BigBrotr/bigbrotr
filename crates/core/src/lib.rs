//! The types that cross lanes, listed in docs/spec/code.md#workspace. No I/O, not async.

pub mod asks;
pub mod clock;
pub mod csv;
pub mod doc;
mod event;
pub mod fault;
pub mod filter;
pub mod keep;
pub mod kinds;
pub mod metrics;
pub mod named;
pub mod near;
pub mod nip19;
pub mod nip66;
pub mod num;
pub mod pace;
pub mod path;
pub mod permit;
pub mod policy;
pub mod rank;
pub mod reading;
pub mod refusal;
pub mod relay_check;
pub mod relay_fact;
pub mod relay_lines;
pub mod relay_state;
pub mod relay_turns;
pub mod retry;
pub mod said;
pub mod same_relay;
pub mod service;
mod shell;
pub mod sign;
pub mod time;
pub mod url;
pub mod verify;

pub use event::{Parsed, parse};
pub use policy::{KindPolicy, KindRuns};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
/// The one SHA-256 of the workspace, for a crate that hashes what it stores: the NIP-11 documents of the census.
pub use sha2::{Digest, Sha256};
pub use shell::{is_hidden, shell_word, typed, typed_name, visible_json};
pub use time::unix_ms;

/// SHA-256 of the NIP-01 serialization of an event. It is read from its 32 bytes, as the record has it, and not from hex.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Deserialize)]
pub struct EventId(pub [u8; 32]);

/// The x-only public key of the author (BIP-340).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Deserialize)]
pub struct PubKey(pub [u8; 32]);

impl PubKey {
    /// The 32 bytes are the x coordinate of a point of secp256k1. For any other 32 bytes no signature is valid, so no
    /// event is of that key.
    pub fn is_key(&self) -> bool {
        secp256k1::XOnlyPublicKey::from_byte_array(self.0).is_ok()
    }
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct Kind(pub u16);

/// Never reused, also after a restore.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RelayId(pub u32);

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

// Stored as meta = 10, lean = 20, full = 30.
/// The storage level of a kind; `skip` stores nothing. A closed list.
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    serde::Serialize,
    serde::Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Full,
    Lean,
    Meta,
    Skip,
}

impl Level {
    /// The name in `bigbrotr.toml`, in `events.level` and in the documents.
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Full => "full",
            Level::Lean => "lean",
            Level::Meta => "meta",
            Level::Skip => "skip",
        }
    }

    /// The level of a name that `as_str` gives.
    pub fn named(name: &str) -> Option<Level> {
        [Level::Full, Level::Lean, Level::Meta, Level::Skip]
            .into_iter()
            .find(|level| level.as_str() == name)
    }
}

/// How a copy reached us; the documents name it in lower case. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Method {
    Live,
    Req,
    Neg,
    Import,
}

impl Method {
    /// The lower-case name of the documents, for a metric label and a log field.
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Live => "live",
            Method::Req => "req",
            Method::Neg => "neg",
            Method::Import => "import",
        }
    }
}

/// The access of a session; store writes (`Method`, `Auth`) as the reserved `live_auth`, `req_auth`, `neg_auth`. An
/// open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Anon,
    Auth,
}

impl Access {
    /// The word of the documents.
    pub fn as_str(self) -> &'static str {
        match self {
            Access::Anon => "anon",
            Access::Auth => "auth",
        }
    }

    pub fn of_auth(with_auth: bool) -> Access {
        match with_auth {
            true => Access::Auth,
            false => Access::Anon,
        }
    }
}

// docs/spec/collect.md#class.
/// How history is asked from a relay. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Class {
    Nip77,
    Paged,
    Live,
}

// docs/spec/code.md#interfaces.
/// A range of `created_at`, `[t_from, t_to)`: the history window that the scheduler gives an actor, and the stretch of
/// a walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Window {
    pub t_from: u64,
    pub t_to: u64,
}

impl Window {
    /// The window of a session that has no window of `created_at`, or covers none of it yet.
    pub const EMPTY: Window = Window { t_from: 0, t_to: 0 };

    /// `t_from` is in the window, `t_to` is not.
    pub fn contains(&self, created_at: u64) -> bool {
        self.t_from <= created_at && created_at < self.t_to
    }

    /// No `created_at` is in the window: `t_to` is at or before `t_from`.
    pub fn is_empty(&self) -> bool {
        self.t_to <= self.t_from
    }

    /// What both have.
    #[must_use]
    pub fn and(self, other: Window) -> Window {
        Window {
            t_from: self.t_from.max(other.t_from),
            t_to: self.t_to.min(other.t_to),
        }
    }

    /// What is not in `hole`: below it, and above it.
    pub fn without(self, hole: Window) -> impl Iterator<Item = Window> {
        let below = Window {
            t_to: self.t_to.min(hole.t_from),
            ..self
        };
        let above = Window {
            t_from: self.t_from.max(hole.t_to),
            ..self
        };
        [below, above].into_iter().filter(|w| !w.is_empty())
    }

    /// The months of the record (`time::Partition`) that the window touches, the newest first; none of an empty one.
    pub fn months(self) -> impl Iterator<Item = time::Partition> {
        let mut top = (!self.is_empty()).then(|| self.t_to - 1);
        std::iter::from_fn(move || {
            let month = time::Partition::of(top?);
            top = month.start().checked_sub(1).filter(|t| *t >= self.t_from);
            Some(month)
        })
    }

    /// How many months `months` gives, without a walk over them.
    pub fn month_count(self) -> u32 {
        if self.is_empty() {
            return 0;
        }
        let last = time::Partition::of(self.t_to - 1).ordinal();
        last - time::Partition::of(self.t_from).ordinal() + 1
    }

    /// The window touches more than one month of the record.
    pub fn spans_months(self) -> bool {
        !self.is_empty() && time::Partition::of(self.t_to - 1).start() > self.t_from
    }
}

// docs/spec/flow.md#permits.
/// One message as a relay sent it: the event object, its bytes untouched, and the permit taken for those bytes. The
/// permit travels with the copy from the socket read to the acknowledged epoch: a live copy takes it from the live
/// pool, a history copy splits it off its request reservation (`Permit::split`). Not `Clone`: two copies of one message
/// would hold its bytes once.
#[derive(Debug)]
pub struct Received {
    pub relay: RelayId,
    pub method: Method,
    /// `auth`: the relay had taken an `AUTH` of this installation on the socket.
    pub access: Access,
    pub raw: bytes::Bytes,
    pub recv_ms: i64,
    pub permit: permit::Permit,
}
