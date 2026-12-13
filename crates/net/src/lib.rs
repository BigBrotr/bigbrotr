//! Everything that talks to a relay: the dial guard, the per-address table, one actor per relay, the message codec, live, the REQ walk, the NIP-77 client.

pub mod addr;
pub mod dial;
pub mod metrics;
pub mod neg;
pub mod walk;

// The dependency set of v0.1 and v0.2: cargo warns on a dependency that no code uses. Each line goes when code uses its crate.
use hex as _;
use tracing as _;
