//! The commands of lane data-io on real engines: the export folder read by DuckDB, by ClickHouse, by `sha256sum` and by
//! the Nostr event check, each against the rows that the fixture wrote; and the round of `keep`.
// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod export;
mod fixture;
mod format;
mod keep;
// The record as the statistics tests write it.
#[path = "../stats/rig.rs"]
#[allow(dead_code)]
mod rig;
mod schema;
mod views;
