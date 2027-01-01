//! What a reading of the past of one relay changes in the record. It holds what came until the record was asked for the same
//! time, piece by piece from new to old: then a copy is new there, back again, or known. A known one that did not come is
//! asked by its id. The relay does not give it any more only when the actor says that it was asked for that very id and gave
//! another event in the same answer; without an answer nothing changes for the copy. No I/O and no clock.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, HashSet};

use bigbrotr_core::{Access, EventId, Kind, KindRuns, Method, PubKey, Window, reading};
use bigbrotr_store::presence::{Copy, Place};
use bigbrotr_store::writer::{Judged, PresenceChange};

/// The ids that are asked before the time above the next one counts as judged: one question, with the event that shows that the
/// relay answers.
const IDS: usize = 499;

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
    /// Of this author.
    Served(PubKey),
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
            How::Served(_) | How::New => Method::Req,
        }
    }

    fn pubkey(self) -> Option<PubKey> {
        match self.how {
            How::Served(pubkey) => Some(pubkey),
            How::Announced | How::New => None,
        }
    }
}

/// What the relay announced of a time.
#[derive(Debug)]
struct List {
    window: Window,
    /// Known there, and announced no more. The other known ones are there.
    gone: HashSet<EventId>,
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
    /// These are asked by id: the next `Past::judge` takes what the relay did not give.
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
    is_new: bool,
    counts: Judged,
}

/// The part that is compared now, down to its lowest place.
#[derive(Debug)]
struct Piece {
    bottom: Place,
    /// Known there, and they did not come: the newest first. The first `IDS` of them are asked now.
    missing: Vec<Copy>,
    /// Asked for, and not given.
    gone: Vec<Copy>,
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
            is_new: false,
            counts: Judged::default(),
        }
    }

    pub(crate) fn asked(&self) -> &Asked {
        &self.asked
    }

    /// It brought a copy that the record did not have.
    pub(crate) fn is_new(&self) -> bool {
        self.is_new
    }

    pub(crate) fn found(&self) -> Judged {
        Judged {
            unread: self.unread.iter().copied().collect(),
            ..self.counts.clone()
        }
    }

    pub(crate) fn came(&mut self, (created_at, id): Place, kind: Kind, how: How, at_ms: i64) {
        self.is_new |= how == How::New;
        let came = Came { kind, how, at_ms };
        self.came.entry((created_at, id)).or_insert(came);
    }

    /// The relay announced a time: `gone` are known there and it announces them no more. Those that are new come by `came`.
    pub(crate) fn announced(&mut self, window: Window, gone: HashSet<EventId>, at_ms: i64) {
        self.lists.push(List {
            window,
            gone,
            at_ms,
        });
    }

    /// This second holds more events than the relay shows.
    pub(crate) fn is_unread(&mut self, second: u64) {
        self.unread.insert(second);
    }

    /// The relay was read down to the second `from`. `not_given`: those of the ids that were asked last that the relay did not
    /// give; `None`: none were. `now_ms`: when its last answer came, which is when that was noticed.
    pub(crate) fn judge(
        &mut self,
        from: u64,
        not_given: Option<&HashSet<EventId>>,
        now_ms: i64,
    ) -> Step {
        self.from = self.from.min(from);
        let mut there = Vec::new();
        if let (Some(piece), Some(not_given)) = (&mut self.piece, not_given) {
            let rest = piece.missing.split_off(IDS.min(piece.missing.len()));
            for k in std::mem::replace(&mut piece.missing, rest) {
                if let Some(came) = self.came.remove(&(k.created_at, k.id)) {
                    self.counts.compared += 1;
                    self.counts.served_by_id += 1;
                    there.extend(self.asked.is_there(&k, came));
                } else if not_given.contains(&k.id) {
                    self.counts.compared += 1;
                    piece.gone.push(k);
                } else {
                    self.counts.unanswered = self.counts.unanswered.saturating_add(1);
                }
            }
        }
        self.step(there, now_ms)
    }

    /// No answer comes any more. What came and is not compared yet is there, and nothing else changes.
    pub(crate) fn ends(&mut self) -> Step {
        (self.is_over, self.piece) = (true, None);
        self.lists.clear();
        self.step(Vec::new(), 0)
    }

    /// `known`: what the record has, as `Next::Read` asked; `is_cut`: there can be more under the last one.
    pub(crate) fn known(&mut self, known: &[Copy], is_cut: bool) -> Step {
        let (known, lowest) = self.whole_seconds(known, is_cut);
        let mut came = self.came.split_off(&lowest);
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
                there.extend(self.asked.is_there(k, came));
            } else if self.is_missing(k) {
                missing.push(*k);
            }
        }
        there.extend(self.are_new(came));
        self.piece = Some(Piece {
            bottom: lowest,
            missing,
            gone: Vec::new(),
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

    /// Those that the relay never had as far as the record knows.
    fn are_new(&mut self, came: BTreeMap<Place, Came>) -> Vec<PresenceChange> {
        let came = came.into_iter().filter(|(_, came)| came.how != How::New);
        let rows = came.map(|((created_at, id), came)| PresenceChange {
            created_at,
            id,
            kind: came.kind,
            pubkey: came.pubkey(),
            seq: 0,
            method: came.method(),
            noticed_ms: came.at_ms,
        });
        let rows: Vec<PresenceChange> = rows.collect();
        self.is_new |= !rows.is_empty();
        rows
    }

    /// The next thing to do, and what is judged by now: down to the next copy that has to be asked, or to the end of the piece.
    fn step(&mut self, mut there: Vec<PresenceChange>, now_ms: i64) -> Step {
        let mut judged = None;
        let mut ask = Vec::new();
        if let Some(mut piece) = self.piece.take() {
            let next = piece.missing.first();
            let done = next.map_or(piece.bottom, |k| bottom(k.created_at + 1));
            if next.is_none() || !piece.gone.is_empty() {
                self.done = self.done.min(done);
                let came = self.came.split_off(&self.done);
                there.extend(self.are_new(came));
                self.lists.retain(|l| bottom(l.window.t_from) < self.done);
                let rest = piece.gone.partition_point(|k| k.created_at >= done.0);
                let rest = piece.gone.split_off(rest);
                let gone = std::mem::replace(&mut piece.gone, rest).into_iter();
                let gone = gone.filter_map(|k| {
                    Some(PresenceChange {
                        seq: k.seq.checked_add(1)?,
                        method: Method::Req,
                        noticed_ms: now_ms,
                        ..change(&k)
                    })
                });
                judged = (!self.is_over).then(|| (done.0, gone.collect()));
            }
            ask = piece.missing.iter().take(IDS).map(|k| k.id).collect();
            self.piece = (!ask.is_empty()).then_some(piece);
        }
        let next = match self.is_over {
            _ if !ask.is_empty() => Next::Ask(ask),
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

    /// The reading looked for it, and it did not come.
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
            && k.noticed_ms < *started_ms
            && !self.unread.contains(&k.created_at)
    }
}

impl Asked {
    /// What the record lacks of a known copy that is there.
    fn is_there(&self, k: &Copy, came: Came) -> Option<PresenceChange> {
        Some(PresenceChange {
            pubkey: came.pubkey(),
            seq: k.came(came.method(), self.access)?,
            method: came.method(),
            noticed_ms: came.at_ms,
            ..change(k)
        })
    }
}

/// The last change of `k`, which is known by its id.
fn change(k: &Copy) -> PresenceChange {
    PresenceChange {
        created_at: k.created_at,
        id: k.id,
        kind: k.kind,
        pubkey: None,
        seq: k.seq,
        method: Method::Req,
        noticed_ms: k.noticed_ms,
    }
}
