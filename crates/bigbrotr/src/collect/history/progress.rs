//! What the runner tells the stage summary at each step of the plan: how far the history of each relay is, what the
//! relays with work left wait for, and when history ends (docs/spec/flow.md#history-progress).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Duration;

use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{Class, RelayId, Window};

use super::Runner;
use crate::collect::scheduler::ends::{self, ends};
use crate::collect::scheduler::plan::{self, Inputs, Months};
use crate::collect::stages::{Progress, Wait};
use crate::date::Date;
use crate::status::stages::Received;

const DAY_S: u64 = 86_400;

impl Runner {
    /// What keeps `relay` from a session before the plan chooses; `None`: nothing of its own. `can`: it has a way to it;
    /// `held`: the relay whose host holds it.
    pub(super) fn wait_of(
        &self,
        relay: RelayId,
        can: bool,
        held: Option<&RelayUrl>,
        now_ms: i64,
    ) -> Option<Wait> {
        if self.own_fault(relay) {
            return Some(Wait::Fault);
        }
        if held.is_some_and(|u| self.parts.table.paused(u).is_some()) {
            return Some(Wait::Host);
        }
        if self.probing.contains(&relay) {
            return Some(Wait::Asked);
        }
        let later = u64::try_from(now_ms).unwrap_or(0);
        if self.down(relay) || self.ladder.waits(relay, later) {
            return Some(Wait::Relay);
        }
        (!can).then_some(Wait::Connection)
    }

    /// What `relay` waits for once the plan gave its sessions out: `runs` are the relays with one, and `waits` what
    /// `wait_of` said before.
    pub(super) fn wait(
        &self,
        relay: RelayId,
        runs: &HashSet<RelayId>,
        waits: &HashMap<RelayId, Wait>,
        class: Option<Class>,
    ) -> Wait {
        if self.coming.contains_key(&relay) || runs.contains(&relay) {
            return Wait::Asked;
        }
        waits.get(&relay).copied().unwrap_or_else(|| {
            if class.is_some_and(|c| self.lacks.contains(&c)) {
                Wait::Memory
            } else {
                Wait::Place
            }
        })
    }

    /// The progress of the relays of `inputs`, those of `left` with the next window that each is asked. `Progress::left`
    /// waits for the end of the step.
    pub(super) fn progress(
        &self,
        inputs: &Inputs,
        left: &BTreeMap<RelayId, Window>,
        holding: BTreeSet<String>,
        now_ms: i64,
    ) -> Progress {
        let coverage = self.coverage.as_ref();
        let since_ms = self.parts.tally.paced_since_ms(now_ms);
        let paced = coverage
            .zip(since_ms)
            .map(|(coverage, since_ms)| coverage.events_since(since_ms))
            .unwrap_or_default();
        let mut months = Months::default();
        let relays: Vec<ends::Relay> = (inputs.relays.iter())
            .filter_map(|r| {
                let own = plan::months(r, inputs);
                months += own;
                Some(ends::Relay {
                    host: self.parts.board.url(r.id)?.host().to_owned(),
                    months: own,
                    events: coverage.map_or(0, |c| c.events(r.id)),
                    of_span: paced.get(&r.id).copied().unwrap_or(0),
                })
            })
            .collect();
        // the reference of its endpoint walks the history of a relay that walks none
        let asked = || inputs.relays.iter().filter(|r| r.walks_history);
        let span = since_ms.map(|s| Duration::from_millis(now_ms.abs_diff(s)));
        let received = coverage.map(|c| c.received());
        Progress {
            relays: asked().map(|r| r.id).collect(),
            left: BTreeMap::new(),
            begun: asked()
                .filter(|r| r.top.is_some() && left.contains_key(&r.id))
                .count(),
            holding,
            months,
            received: received.map(|r| Received {
                events: r.events,
                bytes: r.bytes,
            }),
            reached: reached(asked().map(|r| left.get(&r.id))),
            ends: span.and_then(|span| ends(&relays, span)),
        }
    }
}

/// The day down to which half of the relays, or more, have given their history, by the next window of each; `None` when
/// half of them are done, or with none.
fn reached<'a>(next: impl Iterator<Item = Option<&'a Window>>) -> Option<String> {
    let mut tops: Vec<u64> = next.map(|w| w.map_or(0, |w| w.t_to)).collect();
    tops.sort_unstable();
    let half = tops.len().checked_sub(1)? / 2;
    let top = tops.get(half).filter(|t| **t > 0)?;
    let day = i64::try_from(top / DAY_S).ok()?;
    Some(Date::from_days(day).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the day is the highest one that half of the relays have below them, a relay that is done counts below
    // every day, and there is none once half of them are done. Source of truth: the windows here; the dates by
    // `date -u -d @<t>`.
    #[test]
    fn half_of_the_relays() {
        let next = |t_to| Window {
            t_from: t_to - DAY_S,
            t_to,
        };
        // 2023-11-01, 2023-12-01 and 2024-03-01.
        let [nov, dec, mar] = [1_698_796_800, 1_701_388_800, 1_709_251_200].map(next);
        let of = |windows: &[Option<&Window>]| reached(windows.iter().copied());
        assert_eq!(of(&[Some(&mar)]).as_deref(), Some("2024-03-01"));
        assert_eq!(
            of(&[Some(&mar), Some(&nov), Some(&dec)]).as_deref(),
            Some("2023-12-01")
        );
        assert_eq!(of(&[Some(&mar), Some(&dec)]).as_deref(), Some("2023-12-01"));
        assert_eq!(
            of(&[None, Some(&mar), Some(&dec)]).as_deref(),
            Some("2023-12-01")
        );
        assert_eq!(of(&[None, Some(&mar)]), None);
        assert_eq!(of(&[]), None);
    }
}
