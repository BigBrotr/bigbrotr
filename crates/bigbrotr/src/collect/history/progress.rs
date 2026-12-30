//! What the runner tells the stage summary at each plan: how far the history of each relay is, what the
//! relays with work left wait for, and when history ends (docs/spec/flow.md#history-progress).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Duration;

use bigbrotr_core::doc::PresentLeft;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{Class, RelayId, Window};
use bigbrotr_net::actor::OwnFault;

use super::Runner;
use crate::collect::scheduler::ends::{self, ends};
use crate::collect::scheduler::plan::{self, Far, Inputs, Months};
use crate::collect::scheduler::ways::Ways;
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
        match self.fault(relay) {
            // It goes on over the socket that it has.
            Some(OwnFault::Path) if can => {}
            Some(fault) => return Some(Wait::Fault(fault)),
            None => {}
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

    /// What `relay` waits for once the plan gave its sessions out at `credit`: `runs` are the relays with one, `ways` what
    /// those left of the connections, and `waits` what `wait_of` said before.
    pub(super) fn wait(
        &self,
        relay: RelayId,
        (runs, ways): (&HashSet<RelayId>, &Ways),
        waits: &HashMap<RelayId, Wait>,
        class: Option<Class>,
        credit: u64,
    ) -> Wait {
        if self.coming.contains_key(&relay) || runs.contains(&relay) {
            return Wait::Asked;
        }
        waits.get(&relay).copied().unwrap_or_else(|| {
            if credit == 0 {
                Wait::Credit
            } else if class.is_some_and(|c| self.lacks.contains(&c)) {
                Wait::Memory
            } else if !ways.can(relay) {
                Wait::Connection
            } else {
                Wait::Place
            }
        })
    }

    /// The progress of the relays of `inputs`, those of `left` with a window to ask. `Progress::left` waits for the end
    /// of the plan.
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
            .map(|(coverage, since_ms)| coverage.pace_since(since_ms))
            .unwrap_or_default();
        // the reference of its endpoint walks the history of a relay that walks none
        let asked = || inputs.relays.iter().filter(|r| r.walks_history);
        let far: Vec<Far> = asked().map(|r| plan::how_far(r, inputs)).collect();
        let mut months = Months::default();
        for f in &far {
            months += f.months;
        }
        let relays: Vec<ends::Relay> = asked()
            .zip(&far)
            .filter_map(|(r, far)| {
                Some(ends::Relay {
                    host: self.parts.board.url(r.id)?.host().to_owned(),
                    months: far.months,
                    events: coverage.map_or(0, |c| {
                        c.events(r.id, plan::range(r, inputs).unwrap_or(Window::EMPTY))
                    }),
                    pace: paced.get(&r.id).copied().unwrap_or_default(),
                })
            })
            .collect();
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
            reached: reached(&far),
            ends: span.and_then(|span| ends(&relays, span)),
            present: present(&far, inputs.since),
        }
    }
}

/// The day down to which half of the relays, or more, have given their history; `None` when half of them are done, or
/// with none.
fn reached(relays: &[Far]) -> Option<String> {
    let mut tops: Vec<u64> = relays.iter().map(|r| r.top).collect();
    tops.sort_unstable();
    let half = tops.len().checked_sub(1)? / 2;
    let top = tops.get(half).filter(|t| **t > 0)?;
    let day = i64::try_from(top / DAY_S).ok()?;
    Some(Date::from_days(day).to_string())
}

/// The relays that still give the present state of people from before `since`, the first second of history; `None` with
/// none.
fn present(relays: &[Far], since: u64) -> Option<PresentLeft> {
    let left = relays.iter().filter(|r| r.present).count();
    Some(PresentLeft {
        before: Date::from_days(i64::try_from(since / DAY_S).ok()?).to_string(),
        relays: u32::try_from(left).ok().filter(|n| *n > 0)?,
        alone: relays.iter().all(|r| r.top == 0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collect::scheduler::range::Range;
    use crate::collect::scheduler::ways::Ways;

    // 2023-11-01, 2023-12-01 and 2024-03-01, by `date -u -d @<t>`.
    const NOV: u64 = 1_698_796_800;
    const DEC: u64 = 1_701_388_800;
    const MAR: u64 = 1_709_251_200;
    /// 2024-03-20 12:00.
    const NOW: u64 = 1_710_936_000;

    /// A relay whose first session started on 2024-03-10, and that has given what is newer than `down_to`.
    fn relay(id: u32, down_to: u64) -> plan::Relay {
        let top = MAR + 9 * DAY_S;
        plan::Relay {
            id: RelayId(id),
            class: Class::Paged,
            top: Some(top),
            served: 0,
            depth_limit: None,
            covered: vec![Window {
                t_from: down_to,
                t_to: top,
            }],
            present: Vec::new(),
            revisited: None,
            rest: None,
            denied: None,
            broad_filters: false,
            probed_at: None,
            refused: Vec::new(),
            recovered: Vec::new(),
            range: Range::default(),
            walks_history: true,
            sync: None,
        }
    }

    /// The inputs of a policy that keeps the present state of people, with `since` as the first second of history.
    fn since(since: u64) -> Inputs {
        Inputs {
            clock: NOW,
            since,
            present: true,
            relays: Vec::new(),
            busy: HashSet::new(),
            credit: 1,
            ways: Ways::default(),
        }
    }

    // Property: the relays that gave all since the first day of history and still give the present state from before it
    // are counted with that day, whatever a lost live connection leaves to ask above; once no relay has a month left they
    // are alone; with none of them there is nothing to say, and with every second asked for every kind neither. Source of
    // truth: docs/spec/collect.md#present-state, the windows here.
    #[test]
    fn the_second_range_is_said() {
        let inputs = since(DEC);
        let of = |relays: &[plan::Relay]| {
            let far: Vec<Far> = relays.iter().map(|r| plan::how_far(r, &inputs)).collect();
            present(&far, inputs.since).map(|p| (p.before, p.relays, p.alone))
        };
        let [open, first] = [(1, DEC), (2, MAR)].map(|(n, t)| relay(n, t));
        let mut whole = relay(3, DEC);
        whole.present = vec![Window {
            t_from: 0,
            t_to: DEC,
        }];
        let mut restarted = open.clone();
        restarted.recovered = vec![Window {
            t_from: NOW - 3_600,
            t_to: NOW - 3_540,
        }];
        let day = || "2023-12-01".to_owned();
        assert_eq!(of(&[open.clone(), first.clone()]), Some((day(), 1, false)));
        let both = [open, restarted, whole.clone()];
        assert_eq!(of(&both), Some((day(), 2, true)));
        assert_eq!(of(&[whole, first]), None);
        assert_eq!(of(&[]), None);
        let all = since(0);
        assert_eq!(present(&[plan::how_far(&relay(4, 0), &all)], 0), None);
    }

    // Property: the day is the highest one that half of the relays have below them, a relay that is done counts below
    // every day, and there is none once half of them are done; the seconds that a lost live connection leaves to ask
    // above the range of a relay move it to no newer day, and add no month to those that are left. Source of truth:
    // docs/spec/flow.md#history-progress, the windows here.
    #[test]
    fn half_of_the_relays() {
        let inputs = since(0);
        let far = |r: &plan::Relay| plan::how_far(r, &inputs);
        let of = |relays: &[plan::Relay]| reached(&relays.iter().map(far).collect::<Vec<_>>());
        let [nov, dec, mar, done] =
            [(1, NOV), (2, DEC), (3, MAR), (4, 0)].map(|(n, t)| relay(n, t));
        assert_eq!(
            of(std::slice::from_ref(&mar)).as_deref(),
            Some("2024-03-01")
        );
        let three = [mar.clone(), nov, dec.clone()];
        assert_eq!(of(&three).as_deref(), Some("2023-12-01"));
        assert_eq!(
            of(&[mar.clone(), dec.clone()]).as_deref(),
            Some("2023-12-01")
        );
        assert_eq!(
            of(&[done.clone(), mar.clone(), dec.clone()]).as_deref(),
            Some("2023-12-01")
        );
        assert_eq!(of(&[done.clone(), mar.clone()]), None);
        assert_eq!(of(&[]), None);

        // A restart an hour ago: each live connection has a minute to ask again.
        let after_a_restart = |r: &plan::Relay| plan::Relay {
            recovered: vec![Window {
                t_from: NOW - 3_600,
                t_to: NOW - 3_540,
            }],
            ..r.clone()
        };
        assert_eq!(
            of(&three.each_ref().map(after_a_restart)).as_deref(),
            Some("2023-12-01")
        );
        assert_eq!(of(&[&done, &mar].map(after_a_restart)), None);
        for r in [&done, &mar, &dec] {
            assert_eq!(far(&after_a_restart(r)), far(r));
        }
        assert_eq!(far(&done).months.done, far(&done).months.all);
    }
}
