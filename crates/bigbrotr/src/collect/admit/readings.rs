//! The readings that run, as the admission stage holds them: each has its rule (`reading::Past`) and the actor that waits for
//! an answer. What is to write, to read and to tell the runner comes out of here in the order in which it is to be done; the
//! stage does it. No I/O, no clock and no await.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use bigbrotr_core::reading::{End, LooksAt, Reason};
use bigbrotr_core::{EventId, Kind, KindRuns, RelayId, Window};
use bigbrotr_net::actor::{Began, Ended, Verdict};
use bigbrotr_net::neg::ListPermit;
use bigbrotr_net::reading::Settled;
use bigbrotr_store::chain::Item;
use bigbrotr_store::dedupe::KnownId;
use bigbrotr_store::presence::{Copy, Place};
use bigbrotr_store::writer::{
    Judged, Looked, LookedAt, PresenceChange, Reading, ReadingRows, Stop, What,
};
use tokio::sync::oneshot;

use crate::collect::reading::{Asked, How, Next, Past, Read, Step};

/// What the runner hears of the readings.
#[derive(Debug)]
pub(in crate::collect) enum Told {
    /// Live hears the relay from this time on, Unix milliseconds, with a question of these kinds.
    Hears(RelayId, i64, KindRuns),
    /// This time was looked at. A reading of the past says it stretch by stretch, a live one at its end.
    Looked(Looked),
    /// A reading of the past ended, and all that came of it is on its way to the record. `is_new`: it brought a copy that the
    /// record did not have.
    Ended { e: Ended, is_new: bool },
}

/// A question to the record for the reading `of`.
#[derive(Debug)]
pub(in crate::collect) struct Asks {
    of: u64,
    pub(in crate::collect) relay: RelayId,
    pub(in crate::collect) kinds: KindRuns,
    pub(in crate::collect) read: Read,
}

/// What came of `Readings`, to do in this order.
#[derive(Debug, Default)]
pub(super) struct Out {
    pub(super) items: Vec<Item>,
    pub(super) told: Vec<Told>,
}

#[derive(Default)]
pub(super) struct Readings {
    /// Copies of the past give no row that says where they were (`provenance = "off"`), so no reading compares anything.
    is_bare: bool,
    is_stopping: bool,
    open: BTreeMap<u64, Open>,
    /// The reading of the past of each relay whose copies come now.
    now: HashMap<RelayId, u64>,
    count: u64,
    live: HashMap<RelayId, Began>,
    asks: VecDeque<Asks>,
    out: Out,
}

/// A reading of the past, until its last row.
struct Open {
    began: Began,
    past: Past,
    /// Its copies that wait for the known read.
    waits: usize,
    /// The room of the ids that the relay announced, down to the second until which each has to stay.
    rooms: Vec<(u64, ListPermit)>,
    /// What the actor asks: down to where all is to be judged, and which of the ids that it asked last the relay did not give.
    judge: Option<(u64, Option<HashSet<EventId>>)>,
    reply: Option<oneshot::Sender<Verdict>>,
    /// All from this second up is judged.
    judged: u64,
    /// The counts of the actor as it said them last.
    so_far: Option<Ended>,
    has_ended: bool,
    is_closing: bool,
    /// The record is asked now.
    asks: bool,
    /// The end that its last row says: a later row has a later one, as it takes the place of the row before.
    row_ms: i64,
}

fn kinds(b: &Began) -> KindRuns {
    KindRuns::asked(b.kinds.as_deref())
}

impl Readings {
    /// `provenance`: the record says which relay gave what.
    pub(super) fn new(provenance: bool) -> Readings {
        Readings {
            is_bare: !provenance,
            ..Readings::default()
        }
    }

    pub(super) fn take(&mut self) -> Out {
        std::mem::take(&mut self.out)
    }

    pub(super) fn next_asks(&mut self) -> Option<Asks> {
        self.asks.pop_front()
    }

    /// Every actor has ended: each reading gets its last row now. A copy that is not compared yet comes again, as the time
    /// that it is of does not count as read.
    /// `false`: it knew already.
    pub(super) fn stop(&mut self) -> bool {
        let is_new = !std::mem::replace(&mut self.is_stopping, true);
        for asks in std::mem::take(&mut self.asks) {
            self.closes(asks.of);
        }
        is_new
    }

    /// Every reading has its last row.
    pub(super) fn is_empty(&self) -> bool {
        self.open.is_empty()
    }

    /// The reading of the past that a copy of `relay` is of now; `None`: the runner asked for the event.
    pub(super) fn of(&self, relay: RelayId) -> Option<u64> {
        self.now.get(&relay).copied()
    }

    pub(super) fn relay(&self, of: u64) -> Option<RelayId> {
        self.open.get(&of).map(|open| open.began.relay)
    }

    pub(super) fn began(&mut self, b: Began) {
        if b.looks_at == LooksAt::Live {
            let hears = Told::Hears(b.relay, b.started_ms, kinds(&b));
            self.out.told.push(hears);
            self.out
                .items
                .extend(rows(&live_row(&b, None, Stop::Open), &[]));
            self.live.insert(b.relay, b);
            return;
        }
        self.count += 1;
        self.now.insert(b.relay, self.count);
        let past = Past::new(Asked {
            window: b.window,
            kinds: kinds(&b),
            access: b.access,
            started_ms: b.started_ms,
        });
        let open = Open {
            past,
            waits: 0,
            rooms: Vec::new(),
            judge: None,
            reply: None,
            judged: b.window.t_to,
            so_far: None,
            has_ended: false,
            is_closing: false,
            asks: false,
            row_ms: b.started_ms,
            began: b,
        };
        self.open.insert(self.count, open);
    }

    /// A copy of `of` waits for the known read.
    pub(super) fn waits(&mut self, of: u64) {
        if let Some(open) = self.open.get_mut(&of) {
            open.waits += 1;
        }
    }

    /// A copy of `of` waits no more: `came` tells of it before.
    pub(super) fn waited(&mut self, of: u64) {
        if let Some(open) = self.open.get_mut(&of) {
            open.waits = open.waits.saturating_sub(1);
            self.goes_on(of);
        }
    }

    pub(super) fn came(&mut self, of: u64, place: Place, kind: Kind, how: How, at_ms: i64) {
        if let Some(open) = self.open.get_mut(&of).filter(|_| !self.is_bare) {
            open.past.came(place, kind, how, at_ms);
        }
    }

    pub(super) fn settled(&mut self, relay: RelayId, s: Settled) {
        let open = self.now.get(&relay).and_then(|of| self.open.get_mut(of));
        if let Some(open) = open {
            s.unread.into_iter().for_each(|at| open.past.is_unread(at));
        }
    }

    /// The relay announced `known`, whose bodies are stored, and no more those of `gone`.
    pub(super) fn announced(
        &mut self,
        (of, window): (u64, Window),
        (known, gone): (Vec<KnownId>, Vec<EventId>),
        room: ListPermit,
        at_ms: i64,
    ) {
        if let Some(open) = self.open.get_mut(&of).filter(|_| !self.is_bare) {
            let gone = gone.into_iter().collect();
            open.past.announced(window, gone, at_ms);
            open.rooms.push((window.t_from, room));
        }
        for k in known {
            let place = (k.created_at(), k.id());
            self.came(of, place, k.kind(), How::Announced, at_ms);
        }
    }

    /// The actor waits for the verdict on all from second `from` up. `not_given`: which ids of the one before the relay did not
    /// give.
    pub(super) fn judge(
        &mut self,
        so_far: Ended,
        from: u64,
        not_given: Option<HashSet<EventId>>,
        reply: oneshot::Sender<Verdict>,
    ) {
        let Some(of) = self.of(so_far.relay) else {
            return;
        };
        if let Some(open) = self.open.get_mut(&of) {
            open.so_far = Some(so_far);
            (open.judge, open.reply) = (Some((from, not_given)), Some(reply));
        }
        self.goes_on(of);
    }

    /// A live reading goes on.
    pub(super) fn so_far(&mut self, e: &Ended) {
        if let Some(b) = self.live.get(&e.relay) {
            self.out
                .items
                .extend(rows(&live_row(b, Some(e), Stop::Open), &[]));
        }
    }

    pub(super) fn ended(&mut self, e: Ended) {
        if e.looks_at == LooksAt::Live {
            let Some(b) = self.live.remove(&e.relay) else {
                return;
            };
            let stop = match e.end {
                End::Short { reason, .. } if reason != Reason::Stopped => Stop::Short(reason),
                _ => Stop::Whole,
            };
            self.out
                .items
                .extend(rows(&live_row(&b, Some(&e), stop), &[]));
            self.out.told.push(Told::Looked(Looked {
                relay: e.relay,
                access: e.access,
                kinds: kinds(&b),
                at: LookedAt::Heard {
                    from_ms: e.started_ms,
                    until_ms: e.ended_ms,
                },
            }));
            return;
        }
        let Some(of) = self.now.remove(&e.relay) else {
            return;
        };
        if let Some(open) = self.open.get_mut(&of) {
            (open.so_far, open.has_ended) = (Some(e), true);
        }
        self.goes_on(of);
    }

    /// What the record has, as `asks` asked.
    pub(super) fn known(&mut self, asks: &Asks, known: &[Copy], is_cut: bool) {
        if let Some(open) = self.open.get_mut(&asks.of) {
            open.asks = false;
            let step = open.past.known(known, is_cut);
            self.does(asks.of, step);
        }
    }

    /// Does the next thing of `of` that waits for nothing.
    fn goes_on(&mut self, of: u64) {
        let Some(open) = self.open.get_mut(&of) else {
            return;
        };
        if open.waits > 0 || open.asks {
            return;
        }
        let now_ms = open.so_far.as_ref().map_or(0, |e| e.ended_ms);
        let judge = open.judge.take();
        let step = match (judge, self.is_bare) {
            (Some((from, not_given)), false) => open.past.judge(from, not_given.as_ref(), now_ms),
            (Some((from, _)), true) => Step {
                there: Vec::new(),
                judged: Some((from, Vec::new())),
                next: Next::Done,
            },
            (None, _) if open.has_ended && !open.is_closing => {
                open.is_closing = true;
                if self.is_stopping {
                    return self.closes(of);
                }
                open.past.ends()
            }
            (None, _) => return,
        };
        self.does(of, step);
    }

    fn does(&mut self, of: u64, step: Step) {
        let Some(open) = self.open.get_mut(&of) else {
            return;
        };
        let (relay, access) = (open.began.relay, open.began.access);
        let there = step.there.into_iter();
        let there = there.map(|c| Item::Change(c, relay, access));
        self.out.items.extend(there);
        if let Some((from, gone)) = step.judged {
            open.judged = open.judged.min(from);
            open.rooms.retain(|(until, _)| *until < from);
            let row = open.row(Stop::Open);
            self.out.items.extend(rows(&row, &gone));
        }
        match step.next {
            Next::Read(read) => {
                open.asks = true;
                self.asks.push_back(Asks {
                    of,
                    relay,
                    kinds: open.past.asked().kinds.clone(),
                    read,
                });
                return;
            }
            Next::Done if open.is_closing => {
                self.closes(of);
                return;
            }
            next => {
                let ask = match next {
                    Next::Ask(ids) => ids,
                    _ => Vec::new(),
                };
                let verdict = Verdict {
                    ask,
                    judged: open.judged,
                };
                // An actor that stopped waits for no answer, and its end comes.
                let _ = open.reply.take().map(|reply| reply.send(verdict));
            }
        }
        self.goes_on(of);
    }

    fn closes(&mut self, of: u64) {
        let Some(mut open) = self.open.remove(&of) else {
            return;
        };
        let Some(mut e) = open.so_far.clone() else {
            return;
        };
        let why = match e.end {
            End::Short { reason, .. } => reason,
            End::Complete => Reason::Stopped,
        };
        let row = open.row(Stop::Short(why));
        self.out.items.extend(rows(&row, &[]));
        e.end = match open.is_whole() {
            true => End::Complete,
            false => End::Short {
                reached: open.judged,
                reason: why,
            },
        };
        // Once for a reading, as the record says it after a start.
        if open.judged < open.began.window.t_to {
            self.out.told.push(Told::Looked(Looked {
                relay: open.began.relay,
                access: open.began.access,
                kinds: open.past.asked().kinds.clone(),
                at: LookedAt::Read {
                    window: Window {
                        t_from: open.judged,
                        ..open.began.window
                    },
                    started_ms: open.began.started_ms,
                    not_given: e.unserved,
                },
            }));
        }
        let is_new = open.past.is_new();
        self.out.told.push(Told::Ended { e, is_new });
    }
}

impl Open {
    fn is_whole(&self) -> bool {
        self.judged <= self.began.window.t_from
    }

    /// Its row as far as it is judged; `stop` holds when it is not whole.
    fn row(&mut self, stop: Stop) -> Reading {
        let (began, e) = (&self.began, self.so_far.as_ref());
        self.row_ms = e.map_or(0, |e| e.ended_ms).max(self.row_ms + 1);
        Reading {
            relay: began.relay,
            started_ms: began.started_ms,
            ended_ms: self.row_ms,
            of: What::Past {
                listed: e.and_then(|e| e.listed),
                window: began.window,
                reached: self.judged.clamp(began.window.t_from, began.window.t_to),
                stop,
                judged: Judged {
                    unserved: e.map_or(0, |e| e.unserved),
                    ..self.past.found()
                },
            },
            access: began.access,
            kinds: self.past.asked().kinds.clone(),
            received: e.map_or(0, |e| e.received),
            rejected: rejected(e),
            bytes: e.map_or(0, |e| e.bytes),
        }
    }
}

/// `e`: what it heard up to now; `None` at its start.
fn live_row(b: &Began, e: Option<&Ended>, stop: Stop) -> Reading {
    Reading {
        relay: b.relay,
        started_ms: b.started_ms,
        ended_ms: e.map_or(b.started_ms, |e| e.ended_ms),
        of: What::Live(stop),
        access: b.access,
        kinds: kinds(b),
        received: e.map_or(0, |e| e.received),
        rejected: rejected(e),
        bytes: e.map_or(0, |e| e.bytes),
    }
}

fn rejected(e: Option<&Ended>) -> Vec<(String, u32)> {
    let rejected = e.into_iter().flat_map(|e| &e.rejected);
    rejected.map(|(why, n)| (why.clone(), *n)).collect()
}

/// The row of `r` with what vanished. One that the reading does not prove is a fault of ours: it is not written.
fn rows(r: &Reading, gone: &[PresenceChange]) -> Option<Item> {
    let rows = ReadingRows::new(r, gone).or_else(|e| {
        tracing::error!(error = %e, relay_id = r.relay.0, "what vanished is not written");
        ReadingRows::new(r, &[])
    });
    Some(Item::Reading(Box::new(rows.ok()?)))
}
