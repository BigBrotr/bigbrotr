//! What a reading of the past of one relay changes in the record. It holds what came until the record was asked for the same
//! time, piece by piece from new to old: then a copy is new there, back again, or known. A known one that did not come is
//! asked once by its id before it counts as vanished, as some relays leave single events out of their answers; where a relay
//! shows nothing at all under some second, a few of the ids speak for the others. No I/O and no clock.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use bigbrotr_core::{Access, EventId, Kind, KindRuns, Method, Window, reading};
use bigbrotr_store::presence::{Copy, Place};
use bigbrotr_store::writer::{Judged, PresenceChange};

/// The ids of one question.
const IDS: usize = 500;

/// The lowest place of a second.
fn bottom(second: u64) -> Place {
    (second, EventId([0; 32]))
}

/// The question of the reading.
#[derive(Clone, Debug)]
pub(crate) struct Asked {
    pub(crate) window: Window,
    pub(crate) kinds: KindRuns,
    pub(crate) access: Access,
    pub(crate) started_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum How {
    /// The relay announced it and was not asked for it, as its body is stored.
    Announced,
    Served,
    /// Served, and its body was new: the row that says so goes with the body.
    New,
}

#[derive(Clone, Copy, Debug)]
struct Came {
    kind: Kind,
    how: How,
    at_ms: i64,
}

impl Came {
    fn method(self) -> Method {
        match self.how {
            How::Announced => Method::Neg,
            How::Served | How::New => Method::Req,
        }
    }
}

/// What the relay announced of a time.
#[derive(Debug)]
struct List {
    window: Window,
    /// Known there, and announced no more. The other known ones are there.
    gone: HashSet<EventId>,
    /// Asked for, and not served until now.
    lacks: HashSet<EventId>,
    at_ms: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Read {
    /// The copies of the relay under the place, down to the second: the newest first, as many as there is room for.
    Under(Place, u64),
    These(Vec<Place>),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Next {
    /// What the record has: `Past::known` takes it.
    Read(Read),
    /// These are asked by id: the next `Past::judge` takes what came.
    Ask(Vec<EventId>),
    Done,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Step {
    /// What is on the relay, and the record does not say so.
    pub(crate) there: Vec<PresenceChange>,
    /// All from this second up is judged, and these vanished.
    pub(crate) judged: Option<(u64, Vec<PresenceChange>)>,
    pub(crate) next: Next,
}

#[derive(Debug)]
pub(crate) struct Past {
    asked: Asked,
    /// What came and is not compared yet.
    came: BTreeMap<Place, Came>,
    lists: Vec<List>,
    /// The seconds with more events than the relay shows, or than one piece has room for: nothing vanishes there.
    unread: BTreeSet<u64>,
    /// All from this second up is to be compared; and all from this place up is.
    from: u64,
    done: Place,
    piece: Option<Piece>,
    is_over: bool,
    counts: Judged,
}

/// The part that is compared now, down to its lowest place.
#[derive(Debug)]
struct Piece {
    bottom: Place,
    missing: Missing,
}

impl Past {
    pub(crate) fn new(asked: Asked) -> Past {
        Past {
            from: asked.window.t_to,
            done: bottom(asked.window.t_to),
            asked,
            came: BTreeMap::new(),
            lists: Vec::new(),
            unread: BTreeSet::new(),
            piece: None,
            is_over: false,
            counts: Judged::default(),
        }
    }

    pub(crate) fn asked(&self) -> &Asked {
        &self.asked
    }

    pub(crate) fn found(&self) -> Judged {
        Judged {
            unread: self.unread.iter().copied().collect(),
            ..self.counts.clone()
        }
    }

    pub(crate) fn came(&mut self, (created_at, id): Place, kind: Kind, how: How, at_ms: i64) {
        for list in &mut self.lists {
            if how != How::Announced {
                list.lacks.remove(&id);
            }
        }
        let came = Came { kind, how, at_ms };
        self.came.entry((created_at, id)).or_insert(came);
    }

    /// The relay announced a time: `gone` are known there and it announces them no more; `lacks` have no body here, and are
    /// asked for now. Those whose body is stored come by `came`.
    pub(crate) fn announced(
        &mut self,
        window: Window,
        gone: HashSet<EventId>,
        lacks: HashSet<EventId>,
        at_ms: i64,
    ) {
        self.lists.push(List {
            window,
            gone,
            lacks,
            at_ms,
        });
    }

    /// This second holds more events than the relay shows.
    pub(crate) fn is_unread(&mut self, second: u64) {
        self.unread.insert(second);
    }

    /// The relay was read down to the second `from`. `given`: what came of the ids that were asked last.
    pub(crate) fn judge(
        &mut self,
        from: u64,
        given: Option<&HashSet<EventId>>,
        now_ms: i64,
    ) -> Step {
        self.from = self.from.min(from);
        let mut there = Vec::new();
        if let (Some(piece), Some(given)) = (&mut self.piece, given) {
            for k in piece.missing.answered(given) {
                self.counts.served_by_id += 1;
                let came = self.came.remove(&(k.created_at, k.id));
                there.extend(came.and_then(|came| self.asked.is_there(&k, came)));
            }
        }
        self.step(there, now_ms)
    }

    /// No answer comes any more. What came and is not compared yet is there, and nothing more vanishes.
    pub(crate) fn ends(&mut self) -> Step {
        (self.is_over, self.piece) = (true, None);
        let lacks = self.lists.drain(..).map(|l| count(l.lacks.len())).sum();
        self.counts.unserved = self.counts.unserved.saturating_add(lacks);
        self.step(Vec::new(), 0)
    }

    /// `known`: what the record has, as `Next::Read` asked; `is_cut`: there can be more under the last one.
    pub(crate) fn known(&mut self, known: &[Copy], is_cut: bool) -> Step {
        let (known, lowest) = self.whole_seconds(known, is_cut);
        let mut came = self.came.split_off(&lowest);
        let mut oldest = Oldest::default();
        came.iter()
            .for_each(|((at, _), came)| oldest.shows(*at, came.kind));
        let (mut there, mut missing) = (Vec::new(), Vec::new());
        for k in known {
            let came = came.remove(&(k.created_at, k.id)).or_else(|| {
                let list = self.list(k)?;
                (!list.gone.contains(&k.id)).then_some(Came {
                    kind: k.kind,
                    how: How::Announced,
                    at_ms: list.at_ms,
                })
            });
            if let Some(came) = came {
                self.counts.compared += u64::from(k.is_there());
                oldest.shows(k.created_at, k.kind);
                there.extend(self.asked.is_there(k, came));
            } else if self.is_missing(k) {
                self.counts.compared += 1;
                missing.push(*k);
            }
        }
        there.extend(self.asked.are_new(came));
        self.piece = Some(Piece {
            bottom: lowest,
            missing: Missing::new(missing, &oldest),
        });
        self.step(there, 0)
    }

    /// The part of `known` that is compared now, and its lowest place. A cut leaves the last second for the next piece; one
    /// that alone is more than a piece has room for is compared in parts, and nothing vanishes there.
    fn whole_seconds<'a>(&mut self, known: &'a [Copy], is_cut: bool) -> (&'a [Copy], Place) {
        let (first, last) = match (known, is_cut) {
            ([first, .., last], true) => (first, last),
            ([one], true) => (one, one),
            _ if self.is_over => return (known, bottom(0)),
            _ => return (known, bottom(self.from)),
        };
        if first.created_at == last.created_at {
            self.unread.insert(last.created_at);
            return (known, (last.created_at, last.id));
        }
        let above = known.partition_point(|k| k.created_at > last.created_at);
        (&known[..above], bottom(last.created_at + 1))
    }

    /// `now_ms`: when the last answer by id came, which is when what vanished was noticed.
    fn step(&mut self, mut there: Vec<PresenceChange>, now_ms: i64) -> Step {
        let mut judged = None;
        if let Some(piece) = self.piece.take() {
            if let Some(ids) = piece.missing.ask() {
                self.piece = Some(piece);
                return Step {
                    there,
                    judged: None,
                    next: Next::Ask(ids),
                };
            }
            self.done = piece.bottom;
            there.extend(self.asked.are_new(self.came.split_off(&self.done)));
            let from = self.done.0;
            let is_done = |l: &mut List| bottom(l.window.t_from) >= self.done;
            for list in self.lists.extract_if(.., is_done) {
                let lacks = count(list.lacks.len());
                self.counts.unserved = self.counts.unserved.saturating_add(lacks);
            }
            let gone = piece.missing.gone.iter();
            let gone = gone.filter_map(|k| {
                Some(PresenceChange {
                    seq: k.seq.checked_add(1)?,
                    method: Method::Req,
                    noticed_ms: now_ms,
                    ..change(k)
                })
            });
            judged = (!self.is_over).then(|| (from, gone.collect()));
        }
        let next = match self.is_over {
            true if self.came.is_empty() => Next::Done,
            true => Next::Read(Read::These(self.came.keys().copied().collect())),
            false if self.done <= bottom(self.from) => Next::Done,
            false => Next::Read(Read::Under(self.done, self.from)),
        };
        Step {
            there,
            judged,
            next,
        }
    }

    /// The list that says of a known copy whether it is there.
    fn list(&self, k: &Copy) -> Option<&List> {
        let is_asked = k.is_there()
            && k.noticed_ms < self.asked.started_ms
            && self.asked.kinds.contains(k.kind);
        let mut lists = self.lists.iter();
        lists.find(|l| is_asked && l.window.contains(k.created_at))
    }

    /// The reading would have shown it, and did not.
    fn is_missing(&self, k: &Copy) -> bool {
        let Asked {
            window,
            kinds,
            access,
            started_ms,
        } = &self.asked;
        !self.is_over
            && k.is_there()
            && reading::proves(*window, kinds, k.created_at, k.kind)
            && (*access == Access::Auth || k.access == Access::Anon)
            && (!k.is_only_announced || self.list(k).is_some())
            && k.noticed_ms < *started_ms
            && !self.unread.contains(&k.created_at)
    }
}

impl Asked {
    /// What the record lacks of a known copy that is there.
    fn is_there(&self, k: &Copy, came: Came) -> Option<PresenceChange> {
        Some(PresenceChange {
            seq: k.came(came.method(), self.access)?,
            method: came.method(),
            noticed_ms: came.at_ms,
            ..change(k)
        })
    }

    /// Those that the relay never had as far as the record knows.
    fn are_new(&self, came: BTreeMap<Place, Came>) -> impl Iterator<Item = PresenceChange> {
        let came = came.into_iter().filter(|(_, came)| came.how != How::New);
        came.map(|((created_at, id), came)| PresenceChange {
            created_at,
            id,
            kind: came.kind,
            seq: 0,
            method: came.method(),
            noticed_ms: came.at_ms,
        })
    }
}

/// The last change of `k`.
fn change(k: &Copy) -> PresenceChange {
    PresenceChange {
        created_at: k.created_at,
        id: k.id,
        kind: k.kind,
        seq: k.seq,
        method: Method::Req,
        noticed_ms: k.noticed_ms,
    }
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// The oldest event that the relay showed, of all kinds and of each.
#[derive(Debug, Default)]
struct Oldest {
    of_all: Option<u64>,
    of_kind: HashMap<Kind, u64>,
}

impl Oldest {
    fn shows(&mut self, at: u64, kind: Kind) {
        self.of_all = Some(self.of_all.map_or(at, |oldest| oldest.min(at)));
        let of_kind = self.of_kind.entry(kind).or_insert(at);
        *of_kind = (*of_kind).min(at);
    }
}

/// What did not come, until all of it is asked by id.
#[derive(Debug)]
struct Missing {
    /// Copies under every event that came, of all kinds or of one: `IDS` of each run are asked for all of it.
    runs: Vec<Vec<Copy>>,
    single: Vec<Copy>,
    /// Asked by id, and not given.
    gone: Vec<Copy>,
}

impl Missing {
    fn new(missing: Vec<Copy>, oldest: &Oldest) -> Missing {
        let mut runs = BTreeMap::<Option<Kind>, Vec<Copy>>::new();
        let mut single = Vec::new();
        for k in missing {
            let is_under = |oldest: Option<u64>| oldest.is_none_or(|oldest| k.created_at < oldest);
            let of = match k.kind {
                _ if is_under(oldest.of_all) => runs.entry(None).or_default(),
                kind if is_under(oldest.of_kind.get(&kind).copied()) => {
                    runs.entry(Some(kind)).or_default()
                }
                _ => &mut single,
            };
            of.push(k);
        }
        Missing {
            runs: runs.into_values().collect(),
            single,
            gone: Vec::new(),
        }
    }

    /// The next question by id; `None`: all is known.
    fn ask(&self) -> Option<Vec<EventId>> {
        let ids: Vec<EventId> = match self.runs.last() {
            // Some from its whole length.
            Some(run) => {
                let step = run.len().div_ceil(IDS).max(1);
                run.iter().step_by(step).map(|k| k.id).collect()
            }
            None => self.single.iter().take(IDS).map(|k| k.id).collect(),
        };
        (!ids.is_empty()).then_some(ids)
    }

    /// The whole answer to `ask`, the ids that the relay gave: those of them that were asked.
    fn answered(&mut self, given: &HashSet<EventId>) -> Vec<Copy> {
        let came = |k: &Copy| given.contains(&k.id);
        let asked = match self.runs.pop() {
            Some(run) if !run.iter().any(came) => {
                self.gone.extend(run);
                return Vec::new();
            }
            // It holds some of them, so each one is asked.
            Some(run) => {
                let (came, rest) = run.into_iter().partition(came);
                self.single.extend::<Vec<Copy>>(rest);
                return came;
            }
            None => {
                let rest = self.single.split_off(self.single.len().min(IDS));
                std::mem::replace(&mut self.single, rest)
            }
        };
        let (came, gone): (Vec<Copy>, Vec<Copy>) = asked.into_iter().partition(came);
        self.gone.extend(gone);
        came
    }
}
