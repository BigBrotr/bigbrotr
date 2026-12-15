//! The scheduler (docs/spec/collect.md#scheduler): who gets history, on which window, and which ids each spot check
//! asks. The decisions are pure functions of plain inputs, so every rule is tested in depth without engines or
//! sockets; the role reads the inputs, runs them and applies the result.
//!
//! - `plan`: which history windows open and close, which relay gets credit next, how a window is cut to the memory
//!   left (rules 2 and 3, the order of history).
//! - `samples`: the ids of each spot check, never of a kind of the restricted set, and the class after a run of
//!   failed sessions (docs/spec/collect.md#spot-checks, #restricted).

pub(crate) mod plan;
pub(crate) mod samples;
