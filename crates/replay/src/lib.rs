//! Fake relays on real sockets, with hostile modes, for tests and the load test. Never in the binary or the image.

// The edges of the layer table (crates/bigbrotr/tests/layers.rs) until code uses them.
use bigbrotr_core as _;

// The dependency set of v0.1 and v0.2: cargo warns on a dependency that no code uses. Each line goes when code uses its crate.
use clap as _;
use negentropy as _;
use tokio_tungstenite as _;
