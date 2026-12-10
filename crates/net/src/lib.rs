//! Everything that talks to a relay: the dial guard, one actor per relay, the message codec, live, the REQ walk, the NIP-77 client.

// The edges of the layer table (crates/bigbrotr/tests/layers.rs) until code uses them.
use bigbrotr_core as _;
