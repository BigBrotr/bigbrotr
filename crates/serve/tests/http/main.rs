//! The HTTP surface over a socket and the engines of compose.yaml (docs/spec/api.md): the shared rules on probe routes
//! (`http`), and the resources of `/v1` (`api`).

#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "../common/mod.rs"]
mod common;
#[path = "../../../query/tests/common/mod.rs"]
mod record;

mod access;
mod hidden;
mod http;
mod openapi;
mod pages;
mod place;
mod problem;
mod public;
mod recorded;
mod story;
mod world;
