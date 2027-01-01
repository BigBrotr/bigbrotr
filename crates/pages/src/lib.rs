//! What the product says, as a page and as a screen of the terminal.
//!
//! Each place has a module of its own (`event`): its answer, a struct of raw values that is also its JSON, and
//! `page(&answer)`, a list of parts. `html` and `text` print the same `Page`. Numbers and times are written in `say`,
//! places in `to`; `lists` takes one list of an answer. Text of strangers is made safe in `markup` and in `ink`, and nowhere
//! else. No engine and no clock.

pub mod changes;
pub mod compare;
pub mod copies;
pub mod data;
mod draw;
pub mod event;
pub mod events;
pub mod filter;
pub mod groups;
pub mod guide;
pub mod html;
mod ink;
pub mod installation;
pub mod kind;
pub mod kinds;
pub mod list;
pub mod lists;
mod markup;
pub mod overview;
pub mod page;
pub mod problem;
pub mod pubkey;
pub mod pubkeys;
pub mod relay;
pub mod relays;
pub mod say;
pub mod search;
pub mod shape;
pub mod statistics;
pub mod style;
pub mod tag;
pub mod tags;
pub mod text;
pub mod things;
pub mod to;
