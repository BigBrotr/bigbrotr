//! When history ends (docs/spec/flow.md#history-days): what each relay has left by what it gave so far, over what its
//! host gave in the last 24 h. An estimate. No I/O and no clock.

use std::collections::BTreeMap;
use std::time::Duration;

use bigbrotr_core::num::float;
use bigbrotr_store::coverage::Pace;

use super::plan::Months;
use crate::status::stages::{Ends, HostEnd};

/// A host has a pace once it gave events in this part of the hours of the span: a few events after sessions that failed
/// say nothing of the days that it takes.
const OF_THE_HOURS: f64 = 0.25;

/// A relay of the history classes.
#[derive(Clone, Debug)]
pub(crate) struct Relay {
    pub(crate) host: String,
    pub(crate) months: Months,
    /// The events that its history sessions received.
    pub(crate) events: u64,
    /// What they received in the span.
    pub(crate) pace: Pace,
}

/// The end of the history of `relays`, whose pace is that of `span`; `None` with no event in it, or nothing left.
///
/// A month left has as many events as a month done of the same relay had, or of all relays when it has none done. A host
/// with no pace (`OF_THE_HOURS`) does not answer, or had few turns: its events count in the end of all alone.
pub(crate) fn ends(relays: &[Relay], span: Duration) -> Option<Ends> {
    let each = |events: u64, done: u32| (done > 0).then(|| float(events) / f64::from(done));
    let done = relays.iter().map(|r| r.months.done).sum();
    let of_all = each(
        relays.iter().map(|r| r.events).fold(0, u64::saturating_add),
        done,
    );
    // The events left, those of the span, and its hours with events.
    let mut hosts: BTreeMap<&str, (f64, f64, u32)> = BTreeMap::new();
    for r in relays {
        let month = each(r.events, r.months.done).or(of_all).unwrap_or(0.0);
        let host = hosts.entry(&r.host).or_default();
        host.0 += f64::from(r.months.all.saturating_sub(r.months.done)) * month;
        host.1 += float(r.pace.events);
        host.2 |= r.pace.hours;
    }
    let days = |left: f64, gave: f64| left / gave * span.as_secs_f64() / 86_400.0;
    let least = OF_THE_HOURS * span.as_secs_f64() / 3_600.0;
    let slowest = (hosts.iter())
        .filter(|(_, (left, _, hours))| *left > 0.0 && f64::from(hours.count_ones()) >= least)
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

#[cfg(test)]
mod tests {
    use super::*;

    /// `gave`: the events of the span, and the hours in which they came.
    fn relay(host: &str, (done, all): (u32, u32), events: u64, gave: (u64, u32)) -> Relay {
        Relay {
            host: host.to_owned(),
            months: Months { all, done },
            events,
            pace: Pace {
                events: gave.0,
                hours: gave.1,
            },
        }
    }

    /// The first `n` hours.
    fn hours(n: u32) -> u32 {
        (1 << n) - 1
    }

    // Property: a relay has left the events of a month done of its own, or of all relays with none done, for each month
    // left; the relays of one host share its pace, and the host that takes longest sets the end. A host that gave events
    // in under a quarter of the hours of the span has no pace, but its events count in the end of all; so with no such
    // host there is the end of all alone, and with no event none. Source of truth: docs/spec/flow.md#history-days, the
    // numbers worked by hand here.
    #[test]
    fn the_host_that_takes_longest() {
        let day = Duration::from_secs(86_400);
        let relays = [
            // 10 months left of 100 events each, at 50 a day: 20 days.
            relay("slow.example", (10, 20), 1_000, (50, hours(6))),
            // 40 months of 1,000, at 10,000 a day: 4 days.
            relay("large.example", (20, 60), 20_000, (9_000, hours(3))),
            relay("large.example", (1, 1), 0, (1_000, hours(6) << 3)),
            // Done.
            relay("done.example", (84, 84), 9_000, (9_000, hours(24))),
            // Nothing done yet: 30,000 events in 115 months done, 23 months left: 6,000.
            relay("new.example", (0, 23), 0, (0, 0)),
        ];
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        let slowest = |e: &Ends| {
            let s = e.slowest.clone().unwrap();
            (s.host, s.days)
        };
        let got = ends(&relays, day).unwrap();
        let (host, days) = slowest(&got);
        assert!(host == "slow.example" && near(days, 20.0), "{got:?}");
        // 1,000 + 40,000 + 6,000 left, at 19,050 a day.
        assert!(near(got.all_days, 47_000.0 / 19_050.0), "{got:?}");
        // The same events in 6 h are four times the pace.
        let faster = ends(&relays, day / 4).unwrap();
        assert!(near(slowest(&faster).1, 5.0), "{faster:?}");

        // 10 events after sessions that failed, in 5 hours of the day: 100 days for a host that has no pace.
        let mut few = relays.clone();
        few[0].pace = Pace {
            events: 10,
            hours: hours(5),
        };
        let got = ends(&few, day).unwrap();
        let (host, days) = slowest(&got);
        assert!(host == "large.example" && near(days, 4.0), "{got:?}");
        assert!(near(got.all_days, 47_000.0 / 19_010.0), "{got:?}");
        let alone = ends(&few[..1], day).unwrap();
        assert!(
            alone.slowest.is_none() && near(alone.all_days, 100.0),
            "{alone:?}"
        );

        assert_eq!(ends(&relays[4..], day), None, "no event came");
        assert_eq!(ends(&relays[3..4], day), None, "nothing is left");
        assert_eq!(ends(&[], day), None);
        let full = [relay("a.example", (1, u32::MAX), u64::MAX, (1, hours(24)))];
        assert!(slowest(&ends(&full, day).unwrap()).1.is_finite());
    }
}
