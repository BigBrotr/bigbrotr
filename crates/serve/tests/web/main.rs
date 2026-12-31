//! The pages of serve (docs/spec/web.md, docs/spec/security.md#output): the frame, the shared blocks, the error pages
//! and the charts. A page joins later with its fixture in the list of `web::pages`.

#![allow(clippy::unwrap_used, clippy::panic)]

mod analytics;
mod answers;
mod author;
mod chart;
mod choices;
mod cited;
#[allow(dead_code)] // each test binary uses its part
#[path = "../common/mod.rs"]
mod common;
mod compare;
mod coverage;
mod event;
mod events;
mod first_day;
mod frame;
mod go;
mod home;
mod installation;
mod kinds;
mod links;
mod map;
mod markup;
mod public;
mod question;
mod questions;
mod rank;
mod reads;
#[allow(dead_code)]
#[path = "../http/recorded.rs"]
mod recorded;
mod relay;
mod relays;
mod search;
mod states;
mod status;
mod story;
mod watched;
mod web;
#[allow(dead_code)]
#[path = "../../../store/tests/lookup/world.rs"]
mod world;
mod zaps;
