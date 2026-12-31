//! How a relay is read, from the newest second of a time down to its oldest: which question comes next, and what each
//! answer proves. No socket and no clock is here: the actor sends what `next` names, gives back each event as it comes,
//! and says how the answer ended.
//!
//! Every relay gives the newest events first and cuts an answer where it likes, so an answer is true above its oldest
//! event and says nothing below it. No limit of a relay is learned. Where nothing came, the next event below says how far
//! down that is true; where the relay has none, it has to show that it answers at all.

#[cfg(test)]
mod tests;

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::mem;
use std::sync::Arc;

use bigbrotr_core::policy::KindClass;
use bigbrotr_core::{EventId, Kind, Window};

/// The events of one question (start value of the key).
pub const EVENTS: usize = 500;
/// What a question asks beyond the events that a second is known to have, to see one below it.
const MORE: usize = 20;
/// The lowest limit of a relay that was seen is 30: fewer events than this are no cut answer.
pub(crate) const FEW: usize = 20;
/// Events that are not of the question, or not valid, end the reading from this many on, when they are over 1 %.
const WRONG: usize = 20;
/// Seconds in a row that a relay does not answer, though it answers the proof, before it is in trouble.
const HOLES: u32 = 3;
/// The seconds that the first empty answer proves; each next one in a row proves twice as many.
const DAY: u64 = 86_400;

/// One NIP-01 filter: `since` and `until` are both included, `kinds: None` asks every kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub since: Option<u64>,
    pub until: u64,
    pub kinds: Option<Arc<[Kind]>>,
    pub limit: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    Ask(Question),
    /// All of the time is read, but for the seconds that were named.
    Done,
    /// The relay does not give an event that it must have, or gives what was not asked. What was proven stays.
    Trouble,
}

/// What an answer settled: the time under the one that was settled before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settled {
    pub window: Window,
    /// Every event that the relay shows of this time came. `false`: it is one second that the relay does not show whole.
    pub is_read: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    New,
    /// An answer before gave it too, or it is that of the proof.
    Again,
    /// Not of the question.
    Wrong,
}

pub struct Reading {
    from: u64,
    /// The newest second that is not settled; `None`: all are.
    top: Option<u64>,
    kinds: Option<Arc<[Kind]>>,
    limit: usize,
    /// The proof asks for the newest event up to this second.
    proof: u64,
    ask: Ask,
    /// What `ask` sends.
    next: Next,
    came: Came,
    /// The ids of the second `top` that came already.
    again: HashSet<EventId>,
    /// The seconds below `top` that the next page asks, after a broken answer; `None`: all that are left.
    span: Option<u64>,
    /// The oldest second down to which an answer had nothing.
    empty: u64,
    /// The seconds that the next empty answer proves.
    step: u64,
    holes: u32,
    /// The events of the largest answer: a shorter one was not cut by the limit of the relay.
    largest: usize,
    events: usize,
    wrong: usize,
}

enum Ask {
    /// The newest events of the time that is left.
    Page,
    /// The newest events up to `top`, however old: `held` of them are of that second.
    Below {
        held: usize,
        limit: usize,
    },
    /// The answer had `held` events of `top` and none below, though it was not full: is one below?
    Under {
        held: usize,
        kinds: BTreeSet<Kind>,
    },
    /// The second `top` has more events than one answer: some of its kinds at a time.
    Kinds(ByKind),
    /// The newest event of the relay but for the last hours: the answer before was none, or empty.
    Proof(Then),
    Trouble,
}

#[derive(Clone, Copy)]
enum Then {
    /// The empty answer is true.
    Empty,
    /// The question was too large: half the time.
    Half,
    /// The second cannot be read.
    Hole,
}

struct ByKind {
    ask: Vec<Kind>,
    rest: VecDeque<Vec<Kind>>,
    /// Events of the second can be missing.
    is_open: bool,
}

/// The answer as it comes.
#[derive(Default)]
struct Came {
    events: usize,
    oldest: Option<u64>,
    at_oldest: HashSet<EventId>,
    kinds: BTreeSet<Kind>,
}

impl Reading {
    /// `kinds: None` reads every kind; `limit` is what each question asks; `proof` is a second of which the relay has an
    /// event at or below.
    pub fn new(window: Window, kinds: Option<Arc<[Kind]>>, limit: usize, proof: u64) -> Self {
        let asks_nothing = window.is_empty() || kinds.as_ref().is_some_and(|k| k.is_empty());
        let mut reading = Self {
            from: window.t_from,
            top: window.t_to.checked_sub(1).filter(|_| !asks_nothing),
            kinds,
            limit: limit.max(1),
            proof,
            ask: Ask::Page,
            next: Next::Done,
            came: Came::default(),
            again: HashSet::new(),
            span: None,
            empty: u64::MAX,
            step: DAY,
            holes: 0,
            largest: 0,
            events: 0,
            wrong: 0,
        };
        reading.next = reading.names();
        reading
    }

    /// The same until the next answer.
    pub fn next(&self) -> &Next {
        &self.next
    }

    fn names(&self) -> Next {
        let Some(top) = self.top else {
            return Next::Done;
        };
        let question = |since, until, limit| {
            let kinds = self.kinds.clone();
            Next::Ask(Question {
                since,
                until,
                kinds,
                limit,
            })
        };
        match &self.ask {
            Ask::Page => question(Some(self.since(top)), top, self.limit),
            Ask::Below { limit, .. } => question(None, top, *limit),
            Ask::Under { .. } => question(None, top.saturating_sub(1), MORE.min(self.limit)),
            Ask::Kinds(k) => Next::Ask(Question {
                since: None,
                until: top,
                kinds: Some(k.ask.as_slice().into()),
                limit: self.limit,
            }),
            Ask::Proof(_) => question(None, self.proof, 1),
            Ask::Trouble => Next::Trouble,
        }
    }

    fn since(&self, top: u64) -> u64 {
        self.span
            .map_or(self.from, |span| self.from.max(top.saturating_sub(span)))
    }

    /// A valid event of the answer; `kind` is `None` for a kind that this installation does not keep: it says as much of
    /// the time as any other.
    pub fn event(&mut self, id: EventId, created_at: u64, kind: Option<Kind>) -> Fate {
        let Next::Ask(asked) = &self.next else {
            return Fate::Wrong;
        };
        // No list of kinds names an ephemeral one, and a relay that ignores the list sends it.
        let is_of = |k: Kind| {
            k.class() == Some(KindClass::Ephemeral)
                || asked.kinds.as_ref().is_none_or(|asked| asked.contains(&k))
        };
        let in_time = asked.since.unwrap_or(0) <= created_at && created_at <= asked.until;
        if !in_time || !kind.is_none_or(is_of) {
            self.wrong();
            return Fate::Wrong;
        }
        self.events += 1;
        self.came.events += 1;
        // A relay that keeps the last minutes alone has no older event to prove itself by.
        self.proof = self.proof.max(created_at);
        if self.came.oldest.is_none_or(|oldest| created_at < oldest) {
            self.came.oldest = Some(created_at);
            self.came.at_oldest.clear();
            self.came.kinds.clear();
        }
        if self.came.oldest == Some(created_at) {
            self.came.at_oldest.insert(id);
            self.came
                .kinds
                .extend(kind.filter(|k| k.class() != Some(KindClass::Ephemeral)));
        }
        // The proof shows that the relay answers; its event is one of the newest, which came before or comes in its turn.
        match matches!(self.ask, Ask::Proof(_)) || self.again.contains(&id) {
            true => Fate::Again,
            false => Fate::New,
        }
    }

    /// An event of the answer that is not valid: nothing that it states is used.
    pub fn wrong(&mut self) {
        self.wrong += 1;
    }

    /// Too many events were not valid, or not of the question.
    pub fn is_wrong(&self) -> bool {
        self.wrong >= WRONG && self.wrong > (self.events + self.wrong) / 100
    }

    /// The answer came to its end (`EOSE`).
    pub fn answered(&mut self) -> Option<Settled> {
        let came = mem::take(&mut self.came);
        let settled = self.reads(came);
        self.next = self.names();
        settled
    }

    fn reads(&mut self, came: Came) -> Option<Settled> {
        let top = self.top?;
        if self.is_wrong() {
            self.ask = Ask::Trouble;
            return None;
        }
        let is_short = came.events < FEW || came.events < self.largest;
        self.largest = self.largest.max(came.events);
        match mem::replace(&mut self.ask, Ask::Trouble) {
            Ask::Page => match came.oldest {
                Some(oldest) if oldest < top => return Some(self.goes_on(came, oldest)),
                Some(_) => {
                    self.again = came.at_oldest;
                    if came.events >= self.limit {
                        return self.by_kind(&came.kinds);
                    }
                    self.below(came.events);
                }
                None => {
                    self.empty = self.since(top);
                    self.below(0);
                }
            },
            Ask::Below { held, limit } => match came.oldest {
                Some(oldest) if oldest < top => return Some(self.goes_on(came, oldest)),
                Some(_) if came.events >= self.limit => return self.by_kind(&came.kinds),
                Some(_) if came.events >= limit => self.below(self.limit),
                Some(_) => {
                    self.ask = Ask::Under {
                        held: came.events,
                        kinds: came.kinds,
                    }
                }
                None if held == 0 => {
                    self.empty = 0;
                    self.ask = Ask::Proof(Then::Empty);
                }
                // The page before had an event there.
                None => self.ask = Ask::Proof(Then::Hole),
            },
            Ask::Under { held, kinds } => {
                let is_whole = held < FEW || held < self.largest;
                if came.oldest.is_some() && top > 0 || !is_whole {
                    return self.by_kind(&kinds);
                }
                self.empty = 0;
                self.ask = Ask::Proof(Then::Empty);
                return Some(self.settle(top, true));
            }
            Ask::Kinds(mut k) => {
                let is_whole = came.oldest.is_none_or(|oldest| oldest < top) || is_short;
                if !is_whole {
                    k.split(&came.kinds);
                }
                return self.next_kinds(k);
            }
            Ask::Proof(_) if came.oldest.is_none() => {}
            Ask::Proof(then) => return self.proven(then, top),
            Ask::Trouble => {}
        }
        None
    }

    /// The answer had no end: the relay closed it, or the connection, or fell silent.
    pub fn broken(&mut self) {
        self.came = Came::default();
        let Some(top) = self.top else { return };
        self.ask = match self.ask {
            Ask::Proof(_) | Ask::Trouble => Ask::Trouble,
            Ask::Page if self.since(top) < top => Ask::Proof(Then::Half),
            Ask::Below { held: 0, .. } => Ask::Proof(Then::Empty),
            Ask::Page | Ask::Below { .. } | Ask::Under { .. } | Ask::Kinds(_) => {
                Ask::Proof(Then::Hole)
            }
        };
        self.next = self.names();
    }

    /// The relay answers, so the answer before says what it says.
    fn proven(&mut self, then: Then, top: u64) -> Option<Settled> {
        match then {
            Then::Empty => {
                let from = (top + 1).saturating_sub(self.step).max(self.empty);
                self.step = self.step.saturating_mul(2);
                let settled = self.settle(from, true);
                if self.top.is_some_and(|top| top >= self.empty) {
                    self.below(0);
                } else {
                    self.ask = Ask::Page;
                }
                Some(settled)
            }
            Then::Half => {
                self.span = Some((top - self.since(top)) / 2);
                self.ask = Ask::Page;
                None
            }
            Then::Hole => {
                self.holes += 1;
                let settled = self.settle(top, false);
                self.ask = if self.holes < HOLES {
                    Ask::Page
                } else {
                    Ask::Trouble
                };
                Some(settled)
            }
        }
    }

    /// The answer has an event below `top`, the oldest of `oldest`: all above that second is read.
    fn goes_on(&mut self, came: Came, oldest: u64) -> Settled {
        let settled = self.settle(oldest.saturating_add(1), true);
        self.again = came.at_oldest;
        self.step = DAY;
        self.ask = Ask::Page;
        settled
    }

    fn below(&mut self, held: usize) {
        let limit = held.saturating_add(MORE).min(self.limit);
        self.ask = Ask::Below { held, limit };
    }

    /// The seconds from `from` to `top` are settled.
    fn settle(&mut self, from: u64, is_read: bool) -> Settled {
        let from = from.max(self.from);
        let t_to = self.top.map_or(from, |top| top.saturating_add(1));
        self.top = from.checked_sub(1).filter(|top| *top >= self.from);
        self.again.clear();
        if is_read {
            self.holes = 0;
            self.span = self.span.map(|span| span.max(1).saturating_mul(2));
        }
        let window = Window { t_from: from, t_to };
        Settled { window, is_read }
    }

    /// `present`: the kinds that the full answer had of the second.
    fn by_kind(&mut self, present: &BTreeSet<Kind>) -> Option<Settled> {
        let mut k = ByKind {
            ask: self
                .kinds
                .as_deref()
                .map(<[Kind]>::to_vec)
                .unwrap_or_default(),
            rest: VecDeque::new(),
            // NIP-01 has no question for every kind but some.
            is_open: self.kinds.is_none(),
        };
        k.split(present);
        self.next_kinds(k)
    }

    fn next_kinds(&mut self, mut k: ByKind) -> Option<Settled> {
        if let Some(ask) = k.rest.pop_front() {
            self.ask = Ask::Kinds(ByKind { ask, ..k });
            return None;
        }
        let settled = self.settle(self.top?, !k.is_open);
        self.ask = Ask::Page;
        Some(settled)
    }
}

impl ByKind {
    /// The answer to `ask` was full of events of the one second: each kind that it had alone, then the others together.
    fn split(&mut self, present: &BTreeSet<Kind>) {
        if self.ask.len() == 1 || present.is_empty() {
            self.is_open = true;
            return;
        }
        self.rest.extend(present.iter().map(|k| vec![*k]));
        let others = mem::take(&mut self.ask).into_iter();
        let others: Vec<Kind> = others.filter(|k| !present.contains(k)).collect();
        if !others.is_empty() {
            self.rest.push_back(others);
        }
    }
}
