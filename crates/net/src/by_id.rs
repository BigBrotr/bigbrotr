//! Which of some events a relay does not give. They are asked by their ids alone, so that whatever the relay has comes, be it one
//! event an answer. Where nothing comes, they are asked once more beside a sign, an event that the relay gave just now: the
//! sign alone comes, so the relay answers and does not give the others. An answer with an event that was not asked, or with no
//! end, is none, and says nothing of any id. No socket and no clock is here.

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
    /// Asked for, and neither they nor any other event came: the relay gives nothing now. Whether it has them it does not say.
    pub in_vain: HashSet<EventId>,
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
    /// Those of the question that runs, beside the sign.
    asked: HashSet<EventId>,
    /// The most ids of a question beside the sign.
    most: usize,
    /// An event that the relay gave just now.
    sign: Option<EventId>,
    /// What the answer has by now.
    came: HashSet<EventId>,
    ask: Ask,
    found: Found,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ask {
    Ids,
    /// The ids once more: they brought nothing alone.
    WithSign,
    Newest,
    Done,
    Trouble,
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
            came: HashSet::new(),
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
            Ask::Ids => Next::Ask(self.asked.iter().copied().collect()),
            Ask::WithSign => Next::Ask(self.asked.iter().copied().chain(self.sign).collect()),
            Ask::Newest => Next::Newest,
            Ask::Done => Next::Done,
            Ask::Trouble => Next::Trouble,
        }
    }

    /// An event of the answer.
    pub fn event(&mut self, id: EventId) -> Fate {
        let is_first = self.came.insert(id);
        match self.ask {
            Ask::Newest => {
                self.sign = Some(id);
                Fate::Again
            }
            _ if self.asked.contains(&id) => match is_first {
                true => Fate::New,
                false => Fate::Again,
            },
            Ask::WithSign if self.sign == Some(id) => Fate::Again,
            _ => Fate::Wrong,
        }
    }

    /// The answer came to its end (`EOSE`).
    pub fn answered(&mut self) {
        self.ends(true);
    }

    /// The answer had no end: the relay closed it, or the connection, or fell silent. What came of it came all the same, and
    /// the others are asked again.
    pub fn broken(&mut self) {
        self.ends(false);
    }

    fn ends(&mut self, is_whole: bool) {
        let came = mem::take(&mut self.came);
        match self.ask {
            Ask::Newest if self.sign.is_none() => self.ask = Ask::Trouble,
            Ask::Newest => self.goes_on(),
            Ask::Ids | Ask::WithSign => {
                let given: Vec<EventId> = self.asked.intersection(&came).copied().collect();
                self.asked.retain(|id| !came.contains(id));
                self.found.given.extend(&given);
                let signs = self
                    .sign
                    .filter(|sign| self.ask == Ask::WithSign && came.contains(sign));
                match given.last() {
                    _ if came.len() > given.len() + signs.iter().len() => self.fails(),
                    // The answer can be cut, so the others are asked until one brings nothing.
                    Some(id) => {
                        (self.sign, self.found.broke) = (Some(*id), 0);
                        self.goes_on();
                    }
                    None if !is_whole => self.fails(),
                    None if signs.is_some() => {
                        self.found.broke = 0;
                        self.found.not_given.extend(self.asked.drain());
                        self.goes_on();
                    }
                    None if self.ask == Ask::WithSign => self.fails(),
                    None if self.sign.is_none() => self.ask = Ask::Newest,
                    None => self.ask = Ask::WithSign,
                }
            }
            Ask::Done | Ask::Trouble => {}
        }
    }

    /// No answer. The sign can be gone from the relay since, so another one takes its place.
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
        let in_vain = match self.ask {
            Ask::Trouble => self.asked,
            _ => HashSet::new(),
        };
        Found {
            sign: self.sign,
            in_vain,
            ..self.found
        }
    }
}
