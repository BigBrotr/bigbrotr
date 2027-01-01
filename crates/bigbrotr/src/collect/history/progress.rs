//! What the runner tells the status: how far the history of each relay is, what those with work left wait for, and when it
//! ends.

use std::collections::BTreeMap;
use std::time::Duration;

use bigbrotr_core::doc::HistoryState;
use bigbrotr_core::reading::Reason;
use bigbrotr_core::{RelayId, Window};
use bigbrotr_net::addr::Reach;

use super::Runner;
use crate::collect::ends::{self, Months, ends};
use crate::collect::plan::ReadingPlan;
use crate::collect::stages::{Progress, Wait};
use crate::date::Date;
use crate::status::stages::Received;

const HOUR: u64 = 3_600;
const DAY_S: u64 = 86_400;

/// What the readings of a relay brought since the start.
#[derive(Clone, Debug, Default)]
pub(super) struct Gave {
    events: u64,
    bytes: u64,
    /// The events of each hour of the last day.
    hours: BTreeMap<u64, u64>,
    /// The months that were left when the status was told first.
    left: Option<u32>,
}

impl Gave {
    pub(super) fn add(&mut self, now: u64, events: u64, bytes: u64) {
        self.events += events;
        self.bytes += bytes;
        if events > 0 {
            *self.hours.entry(now / HOUR).or_default() += events;
        }
        self.hours.retain(|hour, _| *hour + 24 > now / HOUR);
    }
}

impl Runner {
    pub(super) fn tells(&mut self) {
        let now = self.now_s();
        let none = ReadingPlan::default();
        let mut states = BTreeMap::new();
        let mut progress = Progress::default();
        let mut tops = Vec::new();
        let mut relays = Vec::new();
        let mut received = Received {
            events: 0,
            bytes: 0,
        };
        for relay in self.crew.running() {
            let Some(since) = self.wants.since.filter(|_| !self.crew.is_copy(relay)) else {
                states.insert(relay, HistoryState::NotAsked);
                continue;
            };
            let plan = self.plans.get(&relay).unwrap_or(&none);
            let left = plan.left(&self.wants, now);
            let all = Window {
                t_from: since,
                t_to: now,
            };
            let months = Months::of(all, &left);
            let gave = self.gave.entry(relay).or_default();
            let to_read = months.all - months.done;
            let read = gave.left.get_or_insert(to_read).saturating_sub(to_read);
            received.events += gave.events;
            received.bytes += gave.bytes;
            let (reach, host) = match self.crew.reach(relay) {
                Some((reach, host)) => (Some(reach), host),
                None => (None, String::new()),
            };
            relays.push(ends::Relay {
                host: host.clone(),
                left: to_read,
                read,
                events: gave.events,
                hours: gave.hours.values().copied().collect(),
            });
            progress.relays.insert(relay);
            progress.months += months;
            tops.push(left.first().map_or(0, |w| w.t_to));
            states.insert(relay, state(plan, &left));
            if left.is_empty() {
                continue;
            }
            progress.begun += usize::from(months.done > 0);
            let wait = self.waits(relay, plan, reach);
            if matches!(wait, Wait::Host | Wait::Connection) {
                progress.holding.insert(host);
            }
            progress.left.insert(relay, wait);
        }
        self.parts.board.history(states);
        let now_ms = i64::try_from(now * 1_000).unwrap_or(i64::MAX);
        let since_ms = self.parts.tally.paced_since_ms(now_ms);
        let span = since_ms.map(|s| Duration::from_millis(now_ms.abs_diff(s)));
        progress.received = Some(received);
        progress.reached = reached(tops);
        progress.ends = span.and_then(|span| ends(&relays, span));
        self.parts.tally.history(progress);
    }

    fn waits(&self, relay: RelayId, plan: &ReadingPlan, reach: Option<Reach>) -> Wait {
        let now = self.now_s();
        if let Some(fault) = self.crew.fault(relay) {
            return Wait::Fault(fault);
        }
        if plan.reads().is_some() {
            return Wait::Asked;
        }
        if self.crew.is_paused(relay) {
            return Wait::Host;
        }
        // Where one time rests, the others go on.
        let rests = plan.stuck().is_some_and(|(_, until)| until > now);
        if rests && plan.next(None, &self.wants, now).is_none() {
            return Wait::Relay;
        }
        match reach {
            _ if !self.parts.pool.history_goes() => Wait::History,
            Some(Reach::Wait) | None => Wait::Connection,
            _ if self.parts.account.held() => Wait::Memory,
            _ => Wait::Place,
        }
    }
}

fn state(plan: &ReadingPlan, left: &[Window]) -> HistoryState {
    match plan.stuck() {
        _ if left.is_empty() => HistoryState::Done,
        Some((Reason::TooOld, _)) => HistoryState::RefusedAge,
        Some((Reason::TooLarge, _)) => HistoryState::RefusedSize,
        Some((why, _)) if why.wants_auth() => HistoryState::RefusedAuth,
        _ => HistoryState::Asking,
    }
}

/// The day down to which half of the relays, or more, have given their history; `None` when half of them are done, or with
/// none.
fn reached(mut tops: Vec<u64>) -> Option<String> {
    tops.sort_unstable();
    let half = tops.len().checked_sub(1)? / 2;
    let top = tops.get(half).filter(|t| **t > 0)?;
    let day = i64::try_from(top / DAY_S).ok()?;
    Some(Date::from_days(day).to_string())
}
