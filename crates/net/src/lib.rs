//! Everything that talks to a relay: the dial guard, the per-address table, one actor per relay with its live session, the verify pool that checks its copies, the message codec, the REQ walk, the NIP-77 client, the class probe, the validation of a candidate.

pub mod actor;
pub mod addr;
pub mod bandwidth;
pub mod dial;
pub mod limit;
pub mod live;
pub mod metrics;
pub mod msg;
pub mod neg;
pub mod probe;
pub mod refused;
pub mod validate;
pub mod verify;
pub mod walk;

/// The `User-Agent` of every upgrade and every HTTP request of the installation (docs/spec/collect.md#user-agent):
/// the software, its version and the operators page, the one place of that URL. It names no person; the contact of
/// `[identity]` comes with v0.5.
pub const USER_AGENT: &str = concat!(
    "bigbrotr/",
    env!("CARGO_PKG_VERSION"),
    " (+https://bigbrotr.com/operators)"
);
