//! What a reading that ended well changes on a relay: which events that it gave are no longer there, and which are there
//! again. What did not come is asked once by its id before it counts as vanished, as some relays leave single events out
//! of their answers. Where a relay shows nothing at all below some second, a few of the ids speak for the others. No I/O
//! and no clock.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use bigbrotr_core::policy::RESTRICTED;
use bigbrotr_core::{Access, EventId, Kind, Window};

/// The ids of one question.
const IDS: usize = 500;

/// A copy as the record has it now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Known {
    pub(crate) created_at: u64,
    pub(crate) id: EventId,
    pub(crate) kind: Kind,
    /// The number of its last change: 0 it appeared, 1 vanished, 2 appeared again, and so on.
    pub(crate) seq: u16,
    /// When that was noticed, Unix ms.
    pub(crate) noticed_at_ms: i64,
    /// `Auth`: only sessions with a login got it.
    pub(crate) access: Access,
    /// The relay announced it by NIP-77 and never served it.
    pub(crate) only_announced: bool,
}

impl Known {
    fn is_there(&self) -> bool {
        self.seq.is_multiple_of(2)
    }
}

/// The question of the reading.
#[derive(Clone, Debug)]
pub(crate) struct Asked {
    pub(crate) window: Window,
    /// `None`: every kind.
    pub(crate) kinds: Option<Arc<[Kind]>>,
    pub(crate) access: Access,
    pub(crate) by_neg: bool,
    pub(crate) started_ms: i64,
}

impl Asked {
    /// Whether the answer says something of this copy when it lacks it.
    fn tells_of(&self, k: &Known) -> bool {
        self.window.contains(k.created_at)
            && self.kinds.as_ref().is_none_or(|kinds| kinds.contains(&k.kind))
            // Relays give these only to those who take part.
            && !RESTRICTED.contains(&k.kind)
            && (self.access == Access::Auth || k.access == Access::Anon)
            && (self.by_neg || !k.only_announced)
            && k.noticed_at_ms < self.started_ms
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Changes {
    /// The new state of each copy.
    pub(crate) copies: Vec<Known>,
    /// The events that were not in the answer and came when asked by id.
    pub(crate) served_by_id: usize,
}

/// What did not come, until all of it is asked by id.
#[derive(Debug)]
pub(crate) struct Missing {
    /// Copies below every event that came, of all kinds or of one: `IDS` of each run are asked for all of it.
    runs: Vec<Vec<Known>>,
    single: Vec<Known>,
    /// Asked by id, and not given.
    gone: Vec<Known>,
    again: Vec<Known>,
    served_by_id: usize,
}

impl Missing {
    /// `known`: the copies of the window; `came`: what the answers had there, new events too.
    pub(crate) fn new(
        asked: &Asked,
        known: &[Known],
        came: &HashMap<EventId, (u64, Kind)>,
    ) -> Self {
        let mut oldest = asked.window.t_to;
        let mut of_kind = HashMap::<Kind, u64>::new();
        for (at, kind) in came.values().filter(|(at, _)| asked.window.contains(*at)) {
            oldest = oldest.min(*at);
            let of_kind = of_kind.entry(*kind).or_insert(*at);
            *of_kind = (*at).min(*of_kind);
        }
        let mut runs = BTreeMap::<Option<Kind>, Vec<Known>>::new();
        let (mut single, mut again) = (Vec::new(), Vec::new());
        for k in known {
            match (k.is_there(), came.contains_key(&k.id)) {
                (false, true) => again.push(*k),
                (true, false) if asked.tells_of(k) => {
                    let is_below = of_kind
                        .get(&k.kind)
                        .is_none_or(|oldest| k.created_at < *oldest);
                    let run = match is_below {
                        _ if k.created_at < oldest => runs.entry(None).or_default(),
                        true => runs.entry(Some(k.kind)).or_default(),
                        false => &mut single,
                    };
                    run.push(*k);
                }
                _ => {}
            }
        }
        Self {
            runs: runs.into_values().collect(),
            single,
            gone: Vec::new(),
            again,
            served_by_id: 0,
        }
    }

    /// The next question by id; `None`: all is known.
    pub(crate) fn ask(&self) -> Option<Vec<EventId>> {
        let of = self.runs.last().unwrap_or(&self.single);
        // Of a run some from its whole length.
        let step = if self.runs.is_empty() {
            1
        } else {
            of.len().div_ceil(IDS)
        };
        let ids: Vec<EventId> = of
            .iter()
            .step_by(step.max(1))
            .take(IDS)
            .map(|k| k.id)
            .collect();
        (!ids.is_empty()).then_some(ids)
    }

    /// The whole answer to `ask`: the ids that the relay gave.
    pub(crate) fn answered(&mut self, given: &HashSet<EventId>) {
        self.served_by_id += given.len();
        let lacks = |k: &Known| !given.contains(&k.id);
        match self.runs.pop() {
            Some(run) if given.is_empty() => self.gone.extend(run),
            // It holds some of them, so each one is asked.
            Some(run) => self.single.extend(run.into_iter().filter(lacks)),
            None => {
                let rest = self.single.split_off(self.single.len().min(IDS));
                let asked = std::mem::replace(&mut self.single, rest);
                self.gone.extend(asked.into_iter().filter(lacks));
            }
        }
    }

    pub(crate) fn changes(self, now_ms: i64) -> Changes {
        let changed = self.gone.into_iter().chain(self.again).map(|k| Known {
            seq: k.seq + 1,
            noticed_at_ms: now_ms,
            ..k
        });
        Changes {
            copies: changed.collect(),
            served_by_id: self.served_by_id,
        }
    }
}
