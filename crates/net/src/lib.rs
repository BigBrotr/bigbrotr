//! Everything that talks to a relay: the dial guard, one actor per relay, the message codec, live, the REQ walk, the NIP-77 client.

// The edges of the layer table (crates/bigbrotr/tests/layers.rs) until code uses them.
use bigbrotr_core as _;

// The dependency set of v0.1 and v0.2: cargo warns on a dependency that no code uses. Each line goes when code uses its crate.
use hickory_resolver as _;
use negentropy as _;
use tokio_tungstenite as _;
use webpki_roots as _;
