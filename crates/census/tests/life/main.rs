//! The judgement of the rounds on the engines of compose.yaml (docs/spec/census.md#life-cycle, #health-evidence): a
//! census run on a clock that the test moves, replay relays on loopback, and a stand-in for collect that holds real
//! sockets to them and writes the rows of `checks` that collect writes. The checks are SQL and replay counters read
//! here, never values read from the census.
#![allow(clippy::unwrap_used, clippy::panic)]

mod canary;
#[path = "../common/clock.rs"]
mod clock;
#[path = "../common/mod.rs"]
mod common;
mod cycle;
mod judge;
#[allow(dead_code, reason = "the tests of `net` use the rest of it")]
#[path = "../../../net/tests/common/log.rs"]
mod log;
mod own_events;
mod pace;
mod refusal;
#[allow(dead_code, reason = "the tests of `net` use the rest of it")]
#[path = "../../../net/tests/common/socks.rs"]
mod socks;
mod status;
mod tor;
mod world;
