//! The HTTP surface over a socket and the engines of compose.yaml (docs/spec/api.md). A resource joins later: here
//! each route is a probe that uses the shared rules as a resource does.

#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "../common/mod.rs"]
mod common;
#[path = "../../../query/tests/common/mod.rs"]
mod record;
#[allow(dead_code)]
#[path = "../../../store/tests/lookup/world.rs"]
mod world;

mod access;
mod http;
mod problem;
