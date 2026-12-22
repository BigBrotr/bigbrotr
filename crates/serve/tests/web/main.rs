//! The pages of serve (docs/spec/web.md, docs/spec/security.md#output): the frame, the shared blocks, the error pages
//! and the charts. A page joins later with its fixture in the list of `web::pages`.

#![allow(clippy::unwrap_used, clippy::panic)]

mod chart;
#[allow(dead_code)] // each test binary uses its part
#[path = "../common/mod.rs"]
mod common;
mod markup;
mod web;
