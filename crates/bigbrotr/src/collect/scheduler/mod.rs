//! The scheduler (docs/spec/collect.md#scheduler): who gets history, on which window, and which ids each spot check
//! asks. The decisions are pure functions of plain inputs, so every rule is tested in depth without engines or
//! sockets; the role reads the inputs, runs them and applies the result.
//!
//! - `plan`: which relay gets credit next, and which window its history asks (rules 2 and 3, the order of history).
//! - `range`: how many months of it one session asks (docs/spec/collect.md#ranges).
//! - `ladder`: the history wait of each relay whose history sessions fail or end `violation`: while it runs the
//!   relay is not in the plan's relays (docs/spec/collect.md#history-wait).
//! - `samples`: the ids of each spot check, never of a kind of the restricted set, and the class after a run of
//!   failed sessions (docs/spec/collect.md#spot-checks, #restricted).
//! - `ends`: when history ends (docs/spec/flow.md#history-days).
//! - `fetch`: which relay each wanted body is asked of, when an id has failed, and when a session that waits on its
//!   wanted ids ends (docs/spec/collect.md#nip77).
//! - `unserved`: how a NIP-77 session ends by the ids that its relay announced and never served
//!   (docs/spec/collect.md#nip77, "Unserved ids").
//! - `revisit`: when a relay is asked again for its recent window, by which window, and the part of the request budget
//!   of its host that the daily walks take (docs/spec/collect.md#recent-walk).
//! - `audit`: when the set of a NIP-77 relay is compared again with ours in a month that history covered
//!   (docs/spec/collect.md#audit).
//! - `registry`: the actors that a read of the registry stops (docs/spec/collect.md#relays).
//! - `share`: how many `wanted` rows a relay may have, and whether it may start a NIP-77 session
//!   (docs/spec/flow.md#wanted-share).
//! - `ways`: which relays can get work now, and what each new work takes of the history pool and of the connections of
//!   the hour (docs/spec/collect.md#limits, "History sockets").

pub(crate) mod audit;
pub(crate) mod ends;
pub(crate) mod fetch;
pub(crate) mod ladder;
pub(crate) mod plan;
pub(crate) mod range;
pub(crate) mod registry;
pub(crate) mod revisit;
pub(crate) mod samples;
pub(crate) mod share;
pub(crate) mod unserved;
pub(crate) mod ways;

#[cfg(test)]
mod tests;
