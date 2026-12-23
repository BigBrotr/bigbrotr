//! The HTTP surface over a socket and the engines of compose.yaml (docs/spec/api.md): the shared rules on probe routes
//! (`http`), and the resources of `/v1` (`api`).

#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "../common/mod.rs"]
mod common;

mod api;
mod http;
#[allow(dead_code)]
#[path = "../../../store/tests/lookup/world.rs"]
mod registry;
mod world;
