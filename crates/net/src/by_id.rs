//! Which of some events a relay does not give. Each is asked by its id. Where nothing comes, it is asked beside one that the
//! relay gave just now: that one comes and the other does not, so the relay did not give it. An answer without that one, or
//! with no end, says nothing of the others. No socket and no clock is here.

#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::mem;
use std::vec::IntoIter;

use bigbrotr_core::EventId;

use crate::reading::Fate;

/// After so many questions by id in a row without an answer, from a relay that gives other events, it counts as one that does
/// not answer them (start value).
const BROKE: u32 = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    /// These, as many as a question can have.
    Ask(Vec<EventId>),
    /// The newest events of the relay, whatever they are: the id of one goes with the next question.
    Newest,
    /// `Found` says what the relay gave and did not give; of any other id it is not known.
    Done,
    /// The relay gives nothing now, wherever it is asked.
    Trouble,
}

/// What came of the ids.
#[derive(Debug, Default)]
pub struct Found {
    pub given: HashSet<EventId>,
    /// Asked for, and not in an answer that came to its end, of a relay that gave another event with it.
    pub not_given: HashSet<EventId>,
    /// The questions in a row that had no answer: the next `ById` of the relay goes on from there.
    pub broke: u32,
    /// The last event that showed that the relay answers.
    pub sign: Option<EventId>,
}

impl Found {
    /// The relay answers questions by id.
    pub fn is_answered(&self) -> bool {
        self.broke < BROKE
    }
}

pub struct ById {
    rest: IntoIter<EventId>,
    /// Those of the question that runs, but the ones that came.
    asked: HashSet<EventId>,
    /// The most ids of a question beside the sign.
    most: usize,
    /// An event that the relay gave just now.
    sign: Option<EventId>,
    came: Came,
    ask: Ask,
    found: Found,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ask {
    Ids,
    Newest,
    Done,
    Trouble,
}

/// What the answer has as it comes.
#[derive(Default)]
struct Came {
    sign: bool,
    others: bool,
}

impl ById {
    /// `most`: the ids that a question can have; `sign`: an event that the relay gave just now; `broke`: `Found::broke` of the
    /// last one.
    pub fn new(ids: Vec<EventId>, most: usize, sign: Option<EventId>, broke: u32) -> ById {
        let mut by_id = ById {
            rest: ids.into_iter(),
            asked: HashSet::new(),
            most: most.saturating_sub(1).max(1),
            sign,
            came: Came::default(),
            ask: Ask::Done,
            found: Found {
                broke,
                ..Found::default()
            },
        };
        by_id.goes_on();
        by_id
    }

    /// The same until the next answer.
    pub fn next(&self) -> Next {
        match self.ask {
            Ask::Ids => Next::Ask(self.asked.iter().copied().chain(self.sign).collect()),
            Ask::Newest => Next::Newest,
            Ask::Done => Next::Done,
            Ask::Trouble => Next::Trouble,
        }
    }

    /// An event of the answer.
    pub fn event(&mut self, id: EventId) -> Fate {
        if self.ask == Ask::Newest {
            self.sign = Some(id);
            return Fate::Again;
        }
        if self.asked.remove(&id) {
            self.came.others = true;
            self.sign = Some(id);
            self.found.given.insert(id);
            return Fate::New;
        }
        let is_sign = self.sign == Some(id);
        self.came.sign |= is_sign;
        match is_sign || self.found.given.contains(&id) {
            true => Fate::Again,
            false => Fate::Wrong,
        }
    }

    /// The answer came to its end (`EOSE`).
    pub fn answered(&mut self) {
        let came = mem::take(&mut self.came);
        match self.ask {
            Ask::Newest if self.sign.is_none() => self.ask = Ask::Trouble,
            Ask::Ids if !came.sign && !came.others => match self.sign {
                Some(_) => self.fails(),
                None => self.ask = Ask::Newest,
            },
            Ask::Ids => {
                self.found.broke = 0;
                // An answer with some of them can be cut, so the others are asked until one brings nothing.
                if !came.others {
                    self.found.not_given.extend(self.asked.drain());
                }
                self.goes_on();
            }
            Ask::Newest => self.goes_on(),
            Ask::Done | Ask::Trouble => {}
        }
    }

    /// The answer had no end: the relay closed it, or the connection, or fell silent. What came of it came all the same, and
    /// the others are asked again.
    pub fn broken(&mut self) {
        let came = mem::take(&mut self.came);
        match self.ask {
            Ask::Newest if self.sign.is_none() => self.ask = Ask::Trouble,
            Ask::Newest => self.goes_on(),
            Ask::Ids if came.others => {
                self.found.broke = 0;
                self.goes_on();
            }
            Ask::Ids => self.fails(),
            Ask::Done | Ask::Trouble => {}
        }
    }

    /// No answer, or one without the sign: that event can be gone from the relay since, so another one takes its place.
    fn fails(&mut self) {
        self.found.broke = self.found.broke.saturating_add(1);
        self.sign = None;
        self.ask = match self.found.is_answered() {
            true => Ask::Newest,
            false => Ask::Done,
        };
    }

    fn goes_on(&mut self) {
        while self.asked.is_empty() && self.rest.len() > 0 {
            let part = self.rest.by_ref().take(self.most);
            let known =
                |id: &EventId| self.found.given.contains(id) || self.found.not_given.contains(id);
            self.asked = part.filter(|id| !known(id)).collect();
        }
        self.ask = match self.asked.is_empty() {
            true => Ask::Done,
            false => Ask::Ids,
        };
    }

    /// What is known by now.
    pub fn found(self) -> Found {
        Found {
            sign: self.sign,
            ..self.found
        }
    }
}
