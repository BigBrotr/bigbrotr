//! How a relay is read, from the newest second of a time down to its oldest: which question comes next, and what each
//! answer proves. No socket and no clock is here: the actor sends what `next` names, gives back each event as it comes,
//! and says how the answer ended.
//!
//! A relay cuts an answer where it likes, so one that gives the newest events first is true above its oldest event and says
//! nothing below it, and a cut one in another order says nothing at all. No limit of a relay is learned. Where nothing came,
//! the next event below says how far down that is true; where the relay has none, it has to show that it answers at all, by an
//! event of any age. A question that is refused is asked in another form, and not only smaller.

#[cfg(test)]
mod tests;

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::mem;
use std::sync::Arc;

use bigbrotr_core::policy::KindClass;
use bigbrotr_core::reading::Reason;
use bigbrotr_core::{EventId, Kind, Window};

/// The events of one question (start value of the key).
pub const EVENTS: usize = 500;
/// What a question asks beyond the events that a second is known to have, to see one below it.
const MORE: usize = 20;
/// The lowest limit of a relay that was seen is 30: fewer events than this are no cut answer.
pub(crate) const FEW: usize = 20;
/// Events that are not of the question, or not valid, end the reading from this many on, when they are over 1 %.
pub(crate) const WRONG: usize = 20;
/// Seconds in a row that a relay does not answer, though it gives other events, before the reading ends there.
const HOLES: usize = 3;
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
    /// The relay gives nothing now, wherever it is asked, or not what was asked. What was proven stays.
    Trouble,
    /// It gives other events, but the questions of the seconds under what is settled have no end.
    Stuck,
}

/// What an answer settled: the time under the one that was settled before.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settled {
    /// Every event that the relay shows of this time came, but for those of `unread`.
    pub window: Window,
    /// The seconds that the relay does not show whole, the newest first.
    pub unread: Vec<u64>,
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
    /// The newest event up to this second shows that the relay answers.
    now: u64,
    ask: Ask,
    /// What `ask` sends.
    next: Next,
    came: Came,
    order: Order,
    /// The ids of the second `top` that came already.
    again: HashSet<EventId>,
    span: Span,
    /// The oldest second down to which an answer had nothing.
    empty: u64,
    /// The seconds that the next empty answer proves.
    step: u64,
    /// The seconds between what was told as settled and `top`: questions of them had no end. They count as seconds that the
    /// relay does not show once something under them is read.
    holes: Vec<u64>,
    /// All from this second up was told as settled.
    told: u64,
    /// The events of the largest answer: a shorter one was not cut by the limit of the relay.
    largest: usize,
    /// The events of all answers before, those of the question and the others.
    events: usize,
    wrong: usize,
    /// Those of `wrong` that are valid, but not of the question.
    others: usize,
}

/// How far below `top` the next page goes.
#[derive(Clone, Copy)]
enum Span {
    /// Down to the first second of the time.
    All,
    /// It names no first second: the relay refused one.
    Open,
    /// So many seconds, after an answer that broke or was refused.
    Of(u64),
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
    /// Any event of the relay, as the answer before was none, or empty.
    Proof(Then, Sign),
    Trouble,
    Stuck,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Then {
    /// The empty answer is true.
    Empty,
    /// The second `top` came whole, and the question of what is below it had no end.
    Whole,
    /// The question was too large: half the time.
    Half,
    /// The second cannot be read.
    Hole,
    /// The relay refuses the second `top`, and with it all that is older.
    Refused,
}

/// The event that shows that the relay answers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sign {
    /// Its newest one.
    Newest,
    /// The newest under the seconds whose question had no end: what the relay cannot give can be its newest event.
    Below,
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
    /// Those that are not valid, or not of the question.
    wrong: usize,
    oldest: Option<u64>,
    at_oldest: HashSet<EventId>,
    kinds: BTreeSet<Kind>,
}

/// In which order a relay gives its events.
#[derive(Clone, Copy, Default)]
pub(crate) struct Order {
    last: Option<u64>,
    /// How many came after an older one, and how many after a newer one.
    up: usize,
    down: usize,
}

impl Order {
    pub(crate) fn next(&mut self, created_at: u64) {
        let last = self.last.replace(created_at).unwrap_or(created_at);
        self.up += usize::from(created_at > last);
        self.down += usize::from(created_at < last);
    }

    /// The next event is of another answer.
    fn starts(&mut self) {
        self.last = None;
    }

    /// The newest come first, so what the relay cut is older than all that came. Events of one second do not show that, and a
    /// new event that comes between the others changes nothing.
    pub(crate) fn falls(self) -> bool {
        self.down > self.up
    }

    fn rises(self) -> bool {
        self.up > self.down
    }
}

impl Reading {
    /// `kinds: None` reads every kind; `limit` is what each question asks; `now` in Unix seconds.
    pub fn new(window: Window, kinds: Option<Arc<[Kind]>>, limit: usize, now: u64) -> Self {
        let asks_nothing = window.is_empty() || kinds.as_ref().is_some_and(|k| k.is_empty());
        let mut reading = Self {
            from: window.t_from,
            top: window.t_to.checked_sub(1).filter(|_| !asks_nothing),
            kinds,
            limit: limit.max(1),
            now,
            ask: Ask::Page,
            next: Next::Done,
            came: Came::default(),
            order: Order::default(),
            again: HashSet::new(),
            span: Span::All,
            empty: u64::MAX,
            step: DAY,
            holes: Vec::new(),
            told: window.t_to,
            largest: 0,
            events: 0,
            wrong: 0,
            others: 0,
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
        if self.is_wrong() {
            return Next::Trouble;
        }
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
            Ask::Page => {
                let is_open = matches!(self.span, Span::Open);
                question((!is_open).then(|| self.since(top)), top, self.limit)
            }
            Ask::Below { limit, .. } => question(None, top, *limit),
            Ask::Under { .. } => question(None, top.saturating_sub(1), MORE.min(self.limit)),
            Ask::Kinds(k) => Next::Ask(Question {
                since: None,
                until: top,
                kinds: Some(k.ask.as_slice().into()),
                limit: self.limit,
            }),
            Ask::Proof(_, Sign::Newest) => question(None, self.now, 1),
            Ask::Proof(then, Sign::Below) => {
                let from = if *then == Then::Half {
                    self.since(top)
                } else {
                    top
                };
                question(None, from.saturating_sub(1), 1)
            }
            Ask::Trouble => Next::Trouble,
            Ask::Stuck => Next::Stuck,
        }
    }

    fn since(&self, top: u64) -> u64 {
        match self.span {
            Span::All | Span::Open => self.from,
            Span::Of(seconds) => self.from.max(top.saturating_sub(seconds)),
        }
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
            self.others += 1;
            self.wrong();
            return Fate::Wrong;
        }
        self.came.events += 1;
        self.order.next(created_at);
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
        match matches!(self.ask, Ask::Proof(..)) || self.again.contains(&id) {
            true => Fate::Again,
            false => Fate::New,
        }
    }

    /// An event of the answer that is not valid: nothing that it states is used.
    pub fn wrong(&mut self) {
        self.came.wrong += 1;
    }

    /// Why it came to no end, if an answer that the relay broke off does not say it.
    pub fn why(&self) -> Reason {
        match self.ask {
            _ if self.others > 0 && self.others * 2 > self.wrong => Reason::GaveOthers,
            _ if self.is_wrong() => Reason::BadEvents,
            Ask::Stuck => Reason::NoAnswer,
            _ => Reason::GaveNothing,
        }
    }

    /// Too many events were not valid, or not of the question.
    pub fn is_wrong(&self) -> bool {
        self.wrong >= WRONG && self.wrong > (self.events + self.wrong) / 100
    }

    /// The answer came to its end (`EOSE`).
    pub fn answered(&mut self) -> Option<Settled> {
        // One with nothing of the question but other events is no answer to it.
        if self.came.oldest.is_none() && self.came.wrong > 0 {
            self.broken();
            return None;
        }
        let came = self.ends();
        let settled = match self.is_wrong() {
            true => None,
            false => self.reads(came),
        };
        self.next = self.names();
        settled
    }

    fn ends(&mut self) -> Came {
        self.order.starts();
        self.events += self.came.events;
        self.wrong += self.came.wrong;
        mem::take(&mut self.came)
    }

    fn reads(&mut self, came: Came) -> Option<Settled> {
        let top = self.top?;
        let asked = match &self.next {
            Next::Ask(question) => question.limit,
            _ => 0,
        };
        let is_whole = came.events < asked && self.is_whole(came.events);
        // All above its oldest event is in it.
        let is_true = is_whole || self.order.falls();
        self.largest = self.largest.max(came.events);
        match mem::replace(&mut self.ask, Ask::Trouble) {
            Ask::Page => match came.oldest {
                Some(oldest) if oldest < top && is_true => {
                    return Some(self.goes_on(came, oldest));
                }
                // It can lack events of any age.
                Some(oldest) if oldest < top && self.order.rises() => self.halves(top),
                // Events above these would show the order.
                Some(oldest) if oldest < top => {
                    self.span = Span::Of(top - oldest - 1);
                    self.ask = Ask::Page;
                }
                Some(_) => {
                    self.again = came.at_oldest;
                    if came.events >= self.limit {
                        return self.by_kind(&came.kinds);
                    }
                    self.below(came.events);
                }
                None if matches!(self.span, Span::Open) => self.nothing_below(),
                None => {
                    self.empty = self.since(top);
                    self.below(0);
                }
            },
            Ask::Below { held, limit } => match came.oldest {
                Some(oldest) if oldest < top && is_true => {
                    return Some(self.goes_on(came, oldest));
                }
                // The relay answers, and that says nothing of the second `top`.
                Some(oldest) if oldest < top => match held {
                    0 => return self.proven(Then::Empty, top),
                    _ if self.is_whole(held) => return self.proven(Then::Whole, top),
                    _ => return self.by_kind(&BTreeSet::new()),
                },
                Some(_) if came.events >= self.limit => return self.by_kind(&came.kinds),
                Some(_) if came.events >= limit => self.below(self.limit),
                Some(_) => {
                    self.ask = Ask::Under {
                        held: came.events,
                        kinds: came.kinds,
                    }
                }
                None if held == 0 => self.nothing_below(),
                // The page before had an event there.
                None => self.ask = Ask::Proof(Then::Hole, Sign::Newest),
            },
            Ask::Under { held, kinds } => {
                if came.oldest.is_some() && top > 0 || !self.is_whole(held) {
                    return self.by_kind(&kinds);
                }
                self.nothing_below();
                return Some(self.settle(top));
            }
            Ask::Kinds(mut k) => {
                if !(is_whole || is_true && came.oldest < Some(top)) {
                    k.split(&came.kinds);
                }
                return self.next_kinds(k);
            }
            Ask::Proof(then, sign) if came.oldest.is_none() => self.asks_below(then, sign, top),
            Ask::Proof(then, _) => return self.proven(then, top),
            Ask::Trouble | Ask::Stuck => {}
        }
        None
    }

    /// The answer had no event down to the first second of all.
    fn nothing_below(&mut self) {
        self.empty = 0;
        self.ask = Ask::Proof(Then::Empty, Sign::Newest);
    }

    /// An answer of so many events was not cut by the limit of the relay.
    fn is_whole(&self, events: usize) -> bool {
        events < FEW || events < self.largest
    }

    /// The relay refused the question. What it refuses can be how far back it goes, how long it is or its first second: the same
    /// time without one comes next, then the newest second alone. One that refuses that too has no answer for less, if it gives
    /// any event at all.
    pub fn refused(&mut self) {
        let Some(top) = self.top else { return };
        match (&self.ask, self.span) {
            (Ask::Page, Span::All) => self.span = Span::Open,
            (Ask::Page, Span::Open) => self.span = Span::Of(0),
            (Ask::Page, Span::Of(_)) if self.since(top) < top => self.halves(top),
            (Ask::Page, Span::Of(_)) => self.ask = Ask::Proof(Then::Refused, Sign::Newest),
            (Ask::Proof(..), _) => self.ask = Ask::Trouble,
            _ => return self.broken(),
        }
        self.ends();
        self.next = self.names();
    }

    /// The answer had no end: the relay closed the connection, or fell silent.
    pub fn broken(&mut self) {
        self.ends();
        let Some(top) = self.top else { return };
        let proof = |then| Ask::Proof(then, Sign::Newest);
        match self.ask {
            Ask::Trouble | Ask::Stuck => {}
            Ask::Proof(then, sign) => self.asks_below(then, sign, top),
            Ask::Page if self.since(top) < top => self.ask = proof(Then::Half),
            Ask::Below { held: 0, .. } => self.ask = proof(Then::Empty),
            Ask::Below { held, .. } | Ask::Under { held, .. } if self.is_whole(held) => {
                self.ask = proof(Then::Whole);
            }
            Ask::Page | Ask::Below { .. } | Ask::Under { .. } | Ask::Kinds(_) => {
                self.ask = proof(Then::Hole);
            }
        }
        self.next = self.names();
    }

    /// The relay did not give the event `sign`. An answer that was empty down to the first event of all has nothing below it.
    fn asks_below(&mut self, then: Then, sign: Sign, top: u64) {
        let has_below = then != Then::Empty && sign == Sign::Newest && top > 0;
        self.ask = match has_below {
            true => Ask::Proof(then, Sign::Below),
            false => Ask::Trouble,
        };
    }

    /// The relay answers, so the answer before says what it says.
    fn proven(&mut self, then: Then, top: u64) -> Option<Settled> {
        self.ask = Ask::Page;
        match then {
            Then::Empty => {
                let from = (top + 1).saturating_sub(self.step).max(self.empty);
                self.step = self.step.saturating_mul(2);
                let settled = self.settle(from);
                if self.top.is_some_and(|top| top >= self.empty) {
                    self.below(0);
                }
                Some(settled)
            }
            Then::Whole => Some(self.settle(top)),
            Then::Half => {
                self.halves(top);
                None
            }
            Then::Refused => {
                self.ask = Ask::Stuck;
                None
            }
            Then::Hole => {
                self.holes.push(top);
                self.top = top.checked_sub(1).filter(|top| *top >= self.from);
                self.again.clear();
                if self.top.is_none() {
                    return Some(self.tells(top));
                }
                if self.holes.len() >= HOLES {
                    self.ask = Ask::Stuck;
                }
                None
            }
        }
    }

    /// The next page asks half the time.
    fn halves(&mut self, top: u64) {
        self.span = Span::Of((top - self.since(top)) / 2);
        self.ask = Ask::Page;
    }

    /// The answer has an event below `top`, the oldest of `oldest`: all above that second is read.
    fn goes_on(&mut self, came: Came, oldest: u64) -> Settled {
        let settled = self.settle(oldest.saturating_add(1));
        self.again = came.at_oldest;
        self.step = DAY;
        self.ask = Ask::Page;
        settled
    }

    fn below(&mut self, held: usize) {
        let limit = held.saturating_add(MORE).min(self.limit);
        self.ask = Ask::Below { held, limit };
    }

    /// The seconds from `from` to `top` are read.
    fn settle(&mut self, from: u64) -> Settled {
        let from = from.max(self.from);
        self.top = from.checked_sub(1).filter(|top| *top >= self.from);
        self.again.clear();
        if let Span::Of(seconds) = &mut self.span {
            *seconds = (*seconds).max(1).saturating_mul(2);
        }
        self.tells(from)
    }

    /// All from `from` up is settled, with the seconds above it that had no answer.
    fn tells(&mut self, from: u64) -> Settled {
        let t_to = mem::replace(&mut self.told, from);
        Settled {
            window: Window { t_from: from, t_to },
            unread: mem::take(&mut self.holes),
        }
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
        let top = self.top?;
        self.ask = Ask::Page;
        if k.is_open {
            self.holes.push(top);
        }
        Some(self.settle(top))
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
