//! When history ends (docs/spec/flow.md#history-days): what each relay has left by what it gave so far, over what its
//! host gave in the last 24 h. An estimate. No I/O and no clock.

use std::collections::BTreeMap;
use std::time::Duration;

use bigbrotr_core::num::float;

use super::plan::Months;
use crate::status::stages::Ends;

/// A relay of the history classes.
#[derive(Clone, Debug)]
pub(crate) struct Relay {
    pub(crate) host: String,
    pub(crate) months: Months,
    /// The events that its history sessions received, and those of them that came in the span of the pace.
    pub(crate) events: u64,
    pub(crate) of_span: u64,
}

/// The end of the history of `relays`, whose pace is that of `span`; `None` when no host with months left gave an event
/// in it.
///
/// A month left has as many events as a month done of the same relay had, or of all relays when it has none done. A host
/// that gave nothing in the span has no pace: it does not answer, or had no turn, and its events count in the end of all
/// alone.
pub(crate) fn ends(relays: &[Relay], span: Duration) -> Option<Ends> {
    let each = |events: u64, done: u32| (done > 0).then(|| float(events) / f64::from(done));
    let done = relays.iter().map(|r| r.months.done).sum();
    let of_all = each(
        relays.iter().map(|r| r.events).fold(0, u64::saturating_add),
        done,
    );
    // The events left and those of the span.
    let mut hosts: BTreeMap<&str, (f64, f64)> = BTreeMap::new();
    for r in relays {
        let month = each(r.events, r.months.done).or(of_all).unwrap_or(0.0);
        let host = hosts.entry(&r.host).or_default();
        host.0 += f64::from(r.months.all.saturating_sub(r.months.done)) * month;
        host.1 += float(r.of_span);
    }
    let days = |(left, gave): (f64, f64)| left / gave * span.as_secs_f64() / 86_400.0;
    let paced = hosts
        .iter()
        .filter(|(_, (left, gave))| *left > 0.0 && *gave > 0.0);
    let (host, host_days) = paced
        .map(|(host, of)| (*host, days(*of)))
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    let all = (hosts.values()).fold((0.0, 0.0), |sum, of| (sum.0 + of.0, sum.1 + of.1));
    Some(Ends {
        host: host.to_owned(),
        host_days,
        all_days: days(all),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relay(host: &str, (done, all): (u32, u32), events: u64, of_span: u64) -> Relay {
        Relay {
            host: host.to_owned(),
            months: Months { all, done },
            events,
            of_span,
        }
    }

    // Property: a relay has left the events of a month done of its own, or of all relays with none done, for each month
    // left; the relays of one host share its pace, and the host that takes longest sets the end. A host with no event in
    // the span has no pace, but its events count in the end of all. With no pace at all there is no end. Source of truth:
    // docs/spec/flow.md#history-days, the numbers worked by hand here.
    #[test]
    fn the_host_that_takes_longest() {
        let day = Duration::from_secs(86_400);
        let relays = [
            // 10 months left of 100 events each, at 50 a day: 20 days.
            relay("slow.example", (10, 20), 1_000, 50),
            // 40 months of 1,000, at 10,000 a day: 4 days.
            relay("large.example", (20, 60), 20_000, 9_000),
            relay("large.example", (1, 1), 0, 1_000),
            // Done.
            relay("done.example", (84, 84), 9_000, 9_000),
            // Nothing done yet: 30,000 events in 115 months done, 23 months left: 6,000.
            relay("new.example", (0, 23), 0, 0),
        ];
        let got = ends(&relays, day).unwrap();
        assert_eq!(got.host, "slow.example");
        assert!((got.host_days - 20.0).abs() < 1e-9, "{got:?}");
        // 1,000 + 40,000 + 6,000 left, at 19,050 a day.
        let all = 47_000.0 / 19_050.0;
        assert!((got.all_days - all).abs() < 1e-9, "{got:?}");
        // The same events in 6 h are four times the pace.
        let faster = ends(&relays, day / 4).unwrap();
        assert!((faster.host_days - 5.0).abs() < 1e-9, "{faster:?}");

        assert_eq!(
            ends(&relays[3..], day),
            None,
            "no pace of a host with work left"
        );
        assert_eq!(ends(&[], day), None);
        let full = [relay("a.example", (1, u32::MAX), u64::MAX, 1)];
        assert!(ends(&full, day).unwrap().host_days.is_finite());
    }
}
