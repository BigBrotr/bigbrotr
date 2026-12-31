//! When history ends: what each relay has left by what it gave since the start, over what its host gave in the last 24 h. An
//! estimate. No I/O and no clock.

use std::collections::BTreeMap;
use std::time::Duration;

use bigbrotr_core::Window;
use bigbrotr_core::num::float;

use crate::status::stages::{Ends, HostEnd};

/// A host has a pace once it gave events in this part of the hours of the span: a few events after readings that failed
/// say nothing of the days that it takes.
const OF_THE_HOURS: f64 = 0.25;

/// The months of `created_at` that history asks of a relay, and those of them with no second left to ask.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Months {
    pub(crate) all: u32,
    pub(crate) done: u32,
}

impl Months {
    /// Those of `all`; `left`: what is not read yet, the newest first and apart.
    pub(crate) fn of(all: Window, left: &[Window]) -> Months {
        // Two windows can have one month in common: the last of the one, the first of the other.
        let shared = left.windows(2).filter(|pair| {
            let gap = Window {
                t_from: pair[1].t_to - 1,
                t_to: pair[0].t_from + 1,
            };
            !gap.spans_months()
        });
        let shared = u32::try_from(shared.count()).unwrap_or(0);
        let left: u32 = left.iter().map(|w| w.month_count()).sum();
        let all = all.month_count();
        Months {
            all,
            done: all.saturating_sub(left - shared),
        }
    }
}

impl std::ops::AddAssign for Months {
    fn add_assign(&mut self, more: Months) {
        self.all += more.all;
        self.done += more.done;
    }
}

/// A relay that history asks.
#[derive(Clone, Debug)]
pub(crate) struct Relay {
    pub(crate) host: String,
    /// Its months that are left, and those that were read since the start with their events.
    pub(crate) left: u32,
    pub(crate) read: u32,
    pub(crate) events: u64,
    /// The events of each hour of the span that had some.
    pub(crate) hours: Vec<u64>,
}

/// The end of the history of `relays`, whose pace is that of `span`; `None` with no event in it, or nothing left.
///
/// A month left has as many events as a month read of the same relay had, or of all relays when it has none. A host with no
/// pace (`OF_THE_HOURS`) does not answer, or had few turns: its events count in the end of all alone.
pub(crate) fn ends(relays: &[Relay], span: Duration) -> Option<Ends> {
    let each = |events: u64, read: u32| (read > 0).then(|| float(events) / f64::from(read));
    let of_all = each(
        relays.iter().map(|r| r.events).fold(0, u64::saturating_add),
        relays.iter().map(|r| r.read).sum(),
    );
    // The events left, those of the span, and its hours with events.
    let mut hosts: BTreeMap<&str, (f64, f64, usize)> = BTreeMap::new();
    for r in relays {
        let month = each(r.events, r.read).or(of_all).unwrap_or(0.0);
        let host = hosts.entry(&r.host).or_default();
        host.0 += f64::from(r.left) * month;
        host.1 += float(r.hours.iter().sum());
        host.2 = host.2.max(r.hours.len());
    }
    let days = |left: f64, gave: f64| left / gave * span.as_secs_f64() / 86_400.0;
    let least = OF_THE_HOURS * span.as_secs_f64() / 3_600.0;
    let hours = |n: usize| f64::from(u32::try_from(n).unwrap_or(u32::MAX));
    let slowest = (hosts.iter())
        .filter(|(_, (left, _, n))| *left > 0.0 && hours(*n) >= least)
        .map(|(host, (left, gave, _))| (*host, days(*left, *gave)))
        .max_by(|a, b| a.1.total_cmp(&b.1));
    let (left, gave) = (hosts.values()).fold((0.0, 0.0), |sum, of| (sum.0 + of.0, sum.1 + of.1));
    (left > 0.0 && gave > 0.0).then(|| Ends {
        slowest: slowest.map(|(host, days)| HostEnd {
            host: host.to_owned(),
            days,
        }),
        all_days: days(left, gave),
    })
}
