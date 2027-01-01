//! The pages of serve (docs/spec/web.md, docs/spec/security.md#output): the frame, the shared blocks, the error pages
//! and the charts. A page joins later with its fixture in the list of `web::pages`.

#![allow(clippy::unwrap_used, clippy::panic)]

mod chart;
#[allow(dead_code)] // each test binary uses its part
#[path = "../common/mod.rs"]
mod common;
mod events;
mod first_day;
mod frame;
mod go;
mod installation;
mod links;
mod markup;
mod place;
mod public;
mod rank;
#[allow(dead_code)]
#[path = "../http/recorded.rs"]
mod recorded;
mod search;
mod status;
mod story;
mod web;
#[allow(dead_code)]
#[path = "../../../store/tests/lookup/world.rs"]
mod world;
