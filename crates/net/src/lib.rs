//! Everything that talks to a relay: the dial guard, one actor per relay, the message codec, live, the REQ walk, the NIP-77 client.

pub mod walk;

// The dependency set of v0.1 and v0.2: cargo warns on a dependency that no code uses. Each line goes when code uses its crate.
use hex as _;
use hickory_resolver as _;
use negentropy as _;
use prometheus_client as _;
use tokio_tungstenite as _;
use tracing as _;
use webpki_roots as _;
