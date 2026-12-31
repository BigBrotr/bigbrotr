//! How a relay that announces its ids (NIP-77) is read: its list is compared with what is known, a piece of the time at a
//! time, the newest first. Some relays cut the list and do not say so, so each list has to prove itself by two questions;
//! where it cannot, `reading` reads the piece. No socket and no clock is here.

#[cfg(test)]
mod tests;

use std::sync::Arc;

use bigbrotr_core::{Kind, Window};

use crate::reading::{FEW, Question, Settled};

/// A piece of so many seconds that is still too large is read by pages.
const SHORT: u64 = 60;
/// After a piece without an answer this much of it is tried once more.
const HOUR: u64 = 3_600;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    /// The ids of this time against those that are known there.
    Compare(Window),
    /// Does the relay have events that its list lacks?
    Ask(Question),
    /// No list proves this time: `Reading` reads it, and `paged` says so.
    Pages(Window),
    Done,
}

/// How a comparison ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compared {
    /// Both sides know the ids of the other. `oldest`: the oldest second of an announced event, as far as its time is
    /// known: an id that the relay did not serve has none.
    Whole {
        oldest: Option<u64>,
    },
    /// More ids than the relay compares, or than we have room for.
    TooLarge,
    NoAnswer,
    /// The relay does not speak NIP-77.
    Unknown,
}

pub struct Listing {
    from: u64,
    /// All from this second up is read.
    top: u64,
    kinds: Option<Arc<[Kind]>>,
    /// The events of one question.
    limit: usize,
    /// The seconds of a piece.
    length: u64,
    /// A piece was too large, so the next ones grow slowly.
    was_too_large: bool,
    /// The last comparison had no answer.
    was_silent: bool,
    came: Came,
    ask: Ask,
}

/// The answer to a question as it comes.
#[derive(Default)]
struct Came {
    events: usize,
    oldest: Option<u64>,
    /// It has an event that the list lacks.
    is_more: bool,
}

#[derive(Clone, Copy)]
enum Ask {
    Compare,
    /// The newest events up to this second, the oldest one of the list. A list can be cut inside a second.
    Below(u64),
    /// The newest events of the piece.
    Top,
    Pages,
    /// The rest of the time by pages: the relay has no lists.
    Rest,
}

impl Listing {
    /// `length`: the seconds of the first piece, as the last reading of the relay left them (`length`).
    pub fn new(window: Window, kinds: Option<Arc<[Kind]>>, limit: usize, length: u64) -> Self {
        Self {
            from: window.t_from,
            top: window.t_to.max(window.t_from),
            kinds,
            limit: limit.max(1),
            length: length.max(1),
            was_too_large: false,
            was_silent: false,
            came: Came::default(),
            ask: Ask::Compare,
        }
    }

    /// The seconds that a piece of this relay can have.
    pub fn length(&self) -> u64 {
        self.length
    }

    /// The same until the next answer.
    pub fn next(&self) -> Next {
        let piece = self.piece();
        if piece.is_empty() {
            return Next::Done;
        }
        let question = |until| {
            Next::Ask(Question {
                since: Some(piece.t_from),
                until,
                kinds: self.kinds.clone(),
                limit: self.limit,
            })
        };
        match self.ask {
            Ask::Compare => Next::Compare(piece),
            Ask::Below(oldest) => question(oldest),
            Ask::Top => question(piece.t_to - 1),
            Ask::Pages | Ask::Rest => Next::Pages(piece),
        }
    }

    fn piece(&self) -> Window {
        let from = match self.ask {
            Ask::Rest => self.from,
            _ => self.from.max(self.top.saturating_sub(self.length)),
        };
        Window {
            t_from: from,
            t_to: self.top,
        }
    }

    /// The answer to `Next::Compare`, once every announced event came or was asked for.
    pub fn compared(&mut self, how: Compared) {
        let piece = self.piece();
        let length = piece.t_to - piece.t_from;
        let was_silent = std::mem::replace(&mut self.was_silent, how == Compared::NoAnswer);
        self.ask = match how {
            // A relay with nothing there has to show that it answers at all, and `Reading` knows how.
            Compared::Whole { oldest: None } => Ask::Pages,
            Compared::Whole { oldest: Some(at) } => Ask::Below(at),
            Compared::TooLarge if length <= SHORT => Ask::Pages,
            Compared::TooLarge => {
                self.was_too_large = true;
                self.length = length / 2;
                Ask::Compare
            }
            Compared::NoAnswer if !was_silent && length > HOUR => {
                self.was_too_large = true;
                self.length = HOUR;
                Ask::Compare
            }
            Compared::NoAnswer | Compared::Unknown => Ask::Rest,
        };
    }

    /// A valid event of the answer to `Next::Ask`, of its time and its kinds.
    pub fn event(&mut self, created_at: u64, is_announced: bool) {
        let oldest = self.came.oldest.unwrap_or(created_at);
        self.came = Came {
            events: self.came.events + 1,
            oldest: Some(oldest.min(created_at)),
            is_more: self.came.is_more || !is_announced,
        };
    }

    /// The answer to `Next::Ask` came to its end (`EOSE`). `Some`: the list proved the piece.
    pub fn answered(&mut self) -> Option<Settled> {
        let came = std::mem::take(&mut self.came);
        // The list has events there, so an answer with none proves nothing.
        let is_same = came.events > 0 && !came.is_more;
        self.ask = match self.ask {
            // Many events of the one second and none older: the relay can have cut its answer there.
            Ask::Below(at) if is_same && (came.events < FEW || came.oldest < Some(at)) => Ask::Top,
            Ask::Top if is_same => return Some(self.settle()),
            Ask::Below(_) | Ask::Top => Ask::Pages,
            ask => ask,
        };
        None
    }

    /// The answer to `Next::Ask` had no end.
    pub fn broken(&mut self) {
        self.came = Came::default();
        self.ask = Ask::Pages;
    }

    /// The time of `Next::Pages` was read to its end.
    pub fn paged(&mut self) {
        self.settle();
    }

    fn settle(&mut self) -> Settled {
        let window = self.piece();
        self.top = window.t_from;
        self.ask = Ask::Compare;
        // The past is thinner than the present, so a piece can be longer there.
        let more = match self.was_too_large {
            true => self.length / 4,
            false => self.length,
        };
        self.length = self.length.saturating_add(more);
        Settled {
            window,
            is_read: true,
        }
    }
}
