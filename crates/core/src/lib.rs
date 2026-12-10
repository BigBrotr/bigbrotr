//! The types that cross lanes: the event, its parsing and verification, the admitted copy, byte permits, canonical URLs. No I/O, not async.

// The dependency set of v0.1 and v0.2: cargo warns on a dependency that no code uses. Each line goes when code uses its crate.
use bytes as _;
use hex as _;
use idna as _;
use schemars as _;
use secp256k1 as _;
use sha2 as _;
