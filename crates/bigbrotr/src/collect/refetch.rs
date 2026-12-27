//! The bodies of a refetch (docs/spec/collect.md#refetch): the ids that a job wrote into `refetch` because the store
//! holds them at a lower level. At each plan step with credit the runner reads the rows and gives each id to one of its
//! relays, at most one request a relay. The rows alone are kept; the attempts of an id are in RAM, so a restart asks it
//! again from the first one. A row goes once an acknowledged epoch holds the body (`admit::Hub::take_stored`), after
//! `ATTEMPTS` answers without it, or when none of its relays could be asked for `WAIT`.
//!
//! No NIP-77 id is here: a session asks the bodies of its own piece (`scheduler::piece`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, SystemTime};

use bigbrotr_core::{EventId, RelayId, SessionId};
use bigbrotr_store::pg::rows::refetch::{ATTEMPTS, Row};

use super::scheduler::piece::REQUEST;

/// An id loses its row when none of its relays could be asked for this long, of the time with credit
/// (docs/spec/collect.md#refetch, start value): a relay that never comes back would hold the job for ever.
const WAIT: Duration = Duration::from_secs(3_600);

#[derive(Default)]
pub(super) struct Refetch {
    ids: BTreeMap<EventId, Asks>,
    /// The ids of the open request of each relay.
    pub(super) asked: HashMap<RelayId, Vec<EventId>>,
    /// The session of each relay under which it is asked, with no row, for the life of the runner (`Hub::refetch`).
    pub(super) sessions: HashMap<RelayId, SessionId>,
    /// How long the plan has had credit, step by step, and the time of the last step when it had some: at credit 0
    /// nothing is asked, so that time is no wait for a relay.
    credited: Duration,
    credit_at: Option<SystemTime>,
}

/// An id with a row.
#[derive(Debug, Default)]
struct Asks {
    /// The relays that can hold it, the one to ask first at the front.
    relays: Vec<RelayId>,
    /// The answers without it.
    attempts: u8,
    /// The value of `credited` at the first step of those in a row that found no relay to ask.
    unasked: Option<Duration>,
    /// A request has it, or its body came and waits for its epoch.
    out: bool,
}

/// What a step does (`Refetch::step`).
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Step {
    pub(super) requests: BTreeMap<RelayId, Vec<EventId>>,
    /// The ids with no relay to ask for `WAIT`: their rows go.
    pub(super) lost: Vec<EventId>,
}

impl Refetch {
    /// The plan step at `now`, which has credit or not.
    pub(super) fn credited(&mut self, now: SystemTime, credit: bool) {
        if let Some(at) = self.credit_at {
            self.credited += now.duration_since(at).unwrap_or_default();
        }
        self.credit_at = credit.then_some(now);
    }

    /// The rows of now: an id with none is asked no more.
    pub(super) fn rows(&mut self, rows: Vec<Row>) {
        let mut before = std::mem::take(&mut self.ids);
        for row in rows {
            let id = EventId(row.id);
            let relays = row.relays.iter().filter_map(|r| u32::try_from(*r).ok());
            let relays: Vec<RelayId> = relays.map(RelayId).collect();
            // Two jobs can name an id: the first one says which relays.
            self.ids.entry(id).or_insert_with(|| Asks {
                relays,
                ..before.remove(&id).unwrap_or_default()
            });
        }
    }

    /// The rows of each relay.
    pub(super) fn by_relay(&self) -> HashMap<RelayId, u64> {
        let mut by_relay = HashMap::new();
        for relay in self.ids.values().flat_map(|a| &a.relays) {
            *by_relay.entry(*relay).or_default() += 1;
        }
        by_relay
    }

    /// The requests of a step with credit, `REQUEST` ids each: an id goes to the first relay, from the next one of its
    /// turn on, that `can` be asked, when `take` has a place for its request.
    pub(super) fn step(
        &mut self,
        can: impl Fn(RelayId) -> bool,
        mut take: impl FnMut(RelayId) -> bool,
    ) -> Step {
        let mut step = Step::default();
        // The relays that have no place in this step.
        let mut full = HashSet::new();
        for (id, a) in self.ids.iter_mut().filter(|(_, a)| !a.out) {
            let turn = usize::from(a.attempts) % a.relays.len().max(1);
            let order = a.relays[turn..].iter().chain(&a.relays[..turn]);
            let mut askable = order.copied().filter(|r| can(*r)).peekable();
            if askable.peek().is_none() {
                let since = *a.unasked.get_or_insert(self.credited);
                if self.credited.saturating_sub(since) >= WAIT {
                    step.lost.push(*id);
                }
                continue;
            }
            a.unasked = None;
            let to = askable.find(|r| match step.requests.get(r) {
                Some(ids) => ids.len() < REQUEST,
                None if self.asked.contains_key(r) || full.contains(r) => false,
                None if take(*r) => true,
                None => {
                    full.insert(*r);
                    false
                }
            });
            if let Some(relay) = to {
                a.out = true;
                step.requests.entry(relay).or_default().push(*id);
            }
        }
        for id in &step.lost {
            self.ids.remove(id);
        }
        step
    }

    /// The request to `relay` ended: `missed` had an attempt, those of `unsent` none, and the bodies of the others came.
    /// Returns the ids with no attempt left: their rows go.
    pub(super) fn came(
        &mut self,
        relay: RelayId,
        missed: &[EventId],
        unsent: &[EventId],
    ) -> Vec<EventId> {
        self.asked.remove(&relay);
        for id in unsent {
            if let Some(a) = self.ids.get_mut(id) {
                a.out = false;
            }
        }
        let mut ended = Vec::new();
        for id in missed {
            let Some(a) = self.ids.get_mut(id) else {
                continue;
            };
            a.out = false;
            a.attempts += 1;
            if a.attempts >= ATTEMPTS {
                ended.push(*id);
                self.ids.remove(id);
            }
        }
        ended
    }

    /// The actor of `relay` stops: its request gives no answer.
    pub(super) fn stop_relay(&mut self, relay: RelayId) {
        if let Some(ids) = self.asked.remove(&relay) {
            self.came(relay, &[], &ids);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::collections::BTreeMap;
    use std::time::{Duration, SystemTime};

    use bigbrotr_core::{EventId, RelayId};
    use bigbrotr_store::pg::rows::refetch::Row;

    use super::{REQUEST, Refetch, Step, WAIT};

    fn id(n: usize) -> EventId {
        let mut b = [0; 32];
        b[..8].copy_from_slice(&n.to_be_bytes());
        EventId(b)
    }

    fn rows(n: usize, relays: &[i32]) -> Vec<Row> {
        let row = |i| Row {
            id: id(i).0,
            relays: relays.to_vec(),
        };
        (0..n).map(row).collect()
    }

    /// The step in which every relay but those of `down` can be asked, and has a place.
    fn step(r: &mut Refetch, down: &[u32]) -> Step {
        let step = r.step(|relay| !down.contains(&relay.0), |_| true);
        for (relay, ids) in &step.requests {
            r.asked.insert(*relay, ids.clone());
        }
        step
    }

    // Property: an id goes to its relays in their order, the next one after each answer without it, and its row goes after
    // three; a refused request counts nothing; an id whose body came waits for its epoch and is asked no more, until its
    // row is gone. One request a relay, of 500 ids: the others go to the next relay that has it. Source of truth:
    // docs/spec/collect.md#refetch.
    #[test]
    fn an_id_goes_from_relay_to_relay() {
        let mut r = Refetch::default();
        r.rows(rows(1, &[1, 2]));
        for (relay, ended) in [(1, false), (2, false), (1, true)] {
            let relay = RelayId(relay);
            let want: BTreeMap<_, _> = [(relay, vec![id(0)])].into();
            assert_eq!(step(&mut r, &[]).requests, want);
            // Asked: not again, and refused: again.
            assert_eq!(step(&mut r, &[]), Step::default());
            assert!(r.came(relay, &[], &[id(0)]).is_empty());
            r.rows(rows(1, &[1, 2]));
            assert_eq!(step(&mut r, &[]).requests, want);
            assert_eq!(!r.came(relay, &[id(0)], &[]).is_empty(), ended);
        }
        r.rows(Vec::new());
        r.rows(rows(1, &[2]));
        assert_eq!(step(&mut r, &[]).requests.len(), 1);
        assert!(r.came(RelayId(2), &[], &[]).is_empty());
        r.rows(rows(1, &[2]));
        assert_eq!(step(&mut r, &[]), Step::default());
        r.rows(Vec::new());
        assert!(r.by_relay().is_empty());

        r.rows(rows(REQUEST + 3, &[1, 2]));
        let requests = step(&mut r, &[]).requests;
        let of = |n: u32| requests[&RelayId(n)].len();
        assert_eq!((of(1), of(2)), (REQUEST, 3));
        assert_eq!(r.by_relay()[&RelayId(2)], 503);
        // Its actor stops: another one takes them.
        r.stop_relay(RelayId(1));
        assert!(r.came(RelayId(2), &[], &[]).is_empty());
        assert_eq!(step(&mut r, &[1]).requests[&RelayId(2)].len(), REQUEST);
    }

    // Property: an id whose relays cannot be asked loses its row after an hour of steps with credit; a step that finds a
    // relay, also one with no place for it, starts that wait anew, and the time at credit 0 is no part of it. Source of
    // truth: docs/spec/collect.md#refetch.
    #[test]
    fn no_relay_for_an_hour() {
        let mut r = Refetch::default();
        r.rows(rows(1, &[1]));
        let mut now = SystemTime::UNIX_EPOCH;
        let mut pass = |r: &mut Refetch, by: Duration, credit: bool| {
            now += by;
            r.credited(now, credit);
        };
        pass(&mut r, Duration::ZERO, true);
        assert_eq!(step(&mut r, &[1]), Step::default());
        pass(&mut r, WAIT - Duration::from_secs(1), false);
        assert_eq!(r.step(|_| true, |_| false), Step::default());
        pass(&mut r, 3 * WAIT, true);
        assert_eq!(step(&mut r, &[1]), Step::default());
        pass(&mut r, WAIT - Duration::from_secs(1), true);
        assert_eq!(step(&mut r, &[1]), Step::default());
        pass(&mut r, Duration::from_secs(1), true);
        assert_eq!(step(&mut r, &[1]).lost, [id(0)]);
    }
}
