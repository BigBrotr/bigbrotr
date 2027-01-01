//! What the product says, as a page and as a screen of the terminal.
//!
//! Each place has a module of its own (`event`): its answer, a struct of raw values that is also its JSON, and
//! `page(&answer)`, a list of parts. `html` and `text` print the same `Page`. Numbers and times are written in `say`,
//! places in `to`; `data` takes one list of an answer. Text of strangers is made safe in `markup` and in `ink`, and nowhere else. No engine and no clock.

pub mod data;
mod draw;
pub mod event;
pub mod html;
mod ink;
pub mod list;
mod markup;
pub mod page;
pub mod say;
pub mod style;
pub mod text;
pub mod to;
