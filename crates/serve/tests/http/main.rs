//! The HTTP surface over a socket and the engines of compose.yaml (docs/spec/api.md): the shared rules on probe routes
//! (`http`), and the resources of `/v1` (`api`).

#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "../common/mod.rs"]
mod common;
#[path = "../../../query/tests/common/mod.rs"]
mod record;
#[allow(dead_code)]
#[path = "../../../store/tests/lookup/world.rs"]
mod world;

mod access;
mod api;
mod http;
mod index;
mod links;
mod lists;
mod openapi;
mod pages;
mod place;
mod problem;
mod public;
mod rank_from;
mod recorded;
mod story;
