//! Where the events of a pubkey are, from what was noticed of each: the numbers of its page, without the engine.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use bigbrotr_core::num;
use bigbrotr_pages::pubkey::Share;
use clickhouse::Row;
use serde::Deserialize;

use crate::counted::Sum;
use crate::reader::whole;

/// More than this share of the events is "over 90 %".
const NEARLY_ALL: f64 = 0.9;

/// An event that a relay gave once, and each relay that did.
#[derive(Clone, Debug, Row, Deserialize)]
pub(super) struct Held {
    pub(super) created_at: u64,
    pub(super) relays: Vec<OnOne>,
}

/// The relay, whether it still has the event, and when the event was last found there, in Unix seconds.
pub(super) type OnOne = (u32, bool, u64);

/// A relay that gave one of the events or more.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Here {
    /// Those that it still has.
    pub(super) events: u64,
    /// Those of them that no other relay has.
    pub(super) alone: u64,
    pub(super) last_seen: u64,
}

pub(super) struct Copied {
    /// All of them together.
    pub(super) sum: Sum,
    /// The events by the number of relays that have them.
    pub(super) by_relays: Vec<(u32, u64)>,
    pub(super) relays: HashMap<u32, Here>,
    held: Vec<Held>,
}

impl Copied {
    /// `events`: all that the record has of the pubkey, those without any copy too.
    pub(super) fn of(events: u64, held: &[Held]) -> Copied {
        let mut relays: HashMap<u32, Here> = HashMap::new();
        let mut by_relays: BTreeMap<u32, u64> = BTreeMap::new();
        let mut sum = Sum {
            events: events.max(whole(held.len())),
            ..Sum::default()
        };
        for event in held {
            let n = event
                .relays
                .iter()
                .filter(|(_, is_there, _)| *is_there)
                .count();
            *by_relays
                .entry(u32::try_from(n).unwrap_or(u32::MAX))
                .or_default() += 1;
            sum.copies += whole(n);
            sum.found += u64::from(n > 0);
            sum.on_one += u64::from(n == 1);
            for (relay, is_there, at) in &event.relays {
                let here = relays.entry(*relay).or_default();
                here.last_seen = here.last_seen.max(*at);
                here.events += u64::from(*is_there);
                here.alone += u64::from(*is_there && n == 1);
            }
        }
        *by_relays.entry(0).or_default() += sum.events - whole(held.len());
        Copied {
            sum,
            by_relays: by_relays.into_iter().collect(),
            relays,
            held: held.to_vec(),
        }
    }

    /// How much of the events the relay has. Of one that gave none nobody says that it has none: whether it was asked for
    /// each of them is not read here.
    pub(super) fn share(&self, relay: u32) -> Share {
        match self.relays.get(&relay) {
            None => Share::NotChecked,
            Some(Here { events: 0, .. }) => Share::NoLongerFound,
            Some(here) if num::float(here.events) > NEARLY_ALL * num::float(self.sum.events) => {
                Share::Over90
            }
            Some(_) => Share::APart,
        }
    }

    /// The share of the events since `since` that one of `relays` has; `None` without any such event.
    pub(super) fn found_on_one_of(&self, relays: &[u32], since: u64) -> Option<f64> {
        let new = self.held.iter().filter(|event| event.created_at >= since);
        let is_found = |event: &&Held| {
            let mut all = event.relays.iter();
            all.any(|(relay, is_there, _)| *is_there && relays.contains(relay))
        };
        let (all, found) = (new.clone().count(), new.filter(is_found).count());
        (all > 0).then(|| num::float(whole(found)) / num::float(whole(all)))
    }

    /// The relays that still have an event that was written up to `until`.
    pub(super) fn with_events_until(&self, until: u64) -> BTreeSet<u32> {
        let old = self.held.iter().filter(|event| event.created_at <= until);
        let there = old
            .flat_map(|event| &event.relays)
            .filter(|(_, is_there, _)| *is_there);
        there.map(|(relay, ..)| *relay).collect()
    }
}
