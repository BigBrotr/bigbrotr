//! The offset of the clock of this host (docs/spec/census.md#clock): our time less the time that the hosts of the NIP-11
//! answers say (`Date`), the median over the hosts, one value a host. It asks nothing of its own, and it is good to about
//! a second: `Date` has whole seconds.
//!
//! A host can say a wrong time, so nothing here is a fact of a relay, and fewer than `HOSTS` hosts give no offset.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use bigbrotr_net::fetch::Dated;

/// Fewer hosts than this give no offset (start value).
const HOSTS: usize = 10;
/// The hosts of the last round decide, so a clock that is set right is seen after one round...
const ROUND: Duration = Duration::from_millis(crate::cycle::SLICE_MS.unsigned_abs());
/// ...and an installation with few relays takes older values, up to this age, until it has `HOSTS`: a relay gives a
/// document once an hour (docs/spec/census.md#cadence).
const OLDEST: Duration = Duration::from_mins(90);

/// The last value of each host, with its time on a clock that nobody sets.
#[derive(Default)]
pub(crate) struct Offsets(Mutex<HashMap<String, (Duration, i64)>>);

impl Offsets {
    /// Takes the time that `host` said in an answer that was read at `now_ms` of the clock of this host, `now` on the
    /// clock of the ages.
    pub(crate) fn heard(&self, host: &str, said: &Dated, now_ms: i64, now: Duration) {
        let ago = i64::try_from(said.at.elapsed().as_millis()).unwrap_or(i64::MAX);
        let offset_ms = now_ms.saturating_sub(ago).saturating_sub(said.unix_ms);
        let mut hosts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        hosts.retain(|_, (at, _)| now.saturating_sub(*at) <= OLDEST);
        hosts.insert(host.to_owned(), (now, offset_ms));
    }

    /// The clock of this host was set to another time: what the hosts said beside the one before counts no more.
    pub(crate) fn clear(&self) {
        let mut hosts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        hosts.clear();
    }

    /// The offset at `now` in whole seconds, above 0 when the clock of this host is ahead; `None`: too few hosts said a
    /// time, so it is not known.
    pub(crate) fn seconds(&self, now: Duration) -> Option<i64> {
        let hosts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut values: Vec<(Duration, i64)> = hosts
            .values()
            .map(|(at, offset_ms)| (now.saturating_sub(*at), *offset_ms))
            .filter(|(age, _)| *age <= OLDEST)
            .collect();
        drop(hosts);
        values.sort_unstable();
        let round = values.partition_point(|(age, _)| *age <= ROUND);
        let mut last: Vec<i64> = values
            .into_iter()
            .take(round.max(HOSTS))
            .map(|(_, offset_ms)| offset_ms)
            .collect();
        if last.len() < HOSTS {
            return None;
        }
        last.sort_unstable();
        let median = last.get(last.len() / 2)?;
        Some(median.saturating_add(500).div_euclid(1_000))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use tokio::time::Instant;

    use super::*;

    /// The real time in Unix milliseconds of these tests.
    const TRUE_MS: i64 = 1_796_083_200_000;

    /// `hosts` with this number heard at `at_s`, each `off_s` seconds behind our clock.
    fn hear(o: &Offsets, hosts: std::ops::Range<u32>, at_s: u64, off_s: i64) {
        for host in hosts {
            let said = Dated {
                unix_ms: TRUE_MS,
                at: Instant::now(),
            };
            let now_ms = TRUE_MS + off_s * 1_000;
            o.heard(
                &format!("h{host}"),
                &said,
                now_ms,
                Duration::from_secs(at_s),
            );
        }
    }

    fn at(o: &Offsets, s: u64) -> Option<i64> {
        o.seconds(Duration::from_secs(s))
    }

    // Property: under 10 hosts the offset is not known, however often they say a time; three hosts with a wrong time
    // among 30 change nothing; a clock that is set right is seen with the hosts of one round, and with few hosts once
    // more than half of the last 10 said a time after it; a value older than 90 min counts no more. Source of truth:
    // docs/spec/census.md#clock, the cases worked out by hand.
    #[test]
    fn median_of_hosts() {
        let o = Offsets::default();
        assert_eq!(at(&o, 0), None);
        for at_s in [0, 10] {
            hear(&o, 0..9, at_s, 90);
        }
        assert_eq!(at(&o, 10), None);
        hear(&o, 9..27, 10, 90);
        hear(&o, 27..30, 10, -86_400 * 365);
        assert_eq!(at(&o, 10), Some(90));

        // The next round, with the clock right: 12 other hosts, then none.
        hear(&o, 40..52, 400, 0);
        assert_eq!(at(&o, 400), Some(0));
        assert_eq!(at(&o, 400 + 5_400), Some(0));
        assert_eq!(at(&o, 401 + 5_400), None);

        let few = Offsets::default();
        hear(&few, 0..10, 0, -75);
        assert_eq!(at(&few, 3_000), Some(-75));
        for (host, expected) in [(0, -75), (1, -75), (2, -75), (3, -75), (4, 0)] {
            hear(&few, host..host + 1, 3_600, 0);
            assert_eq!(at(&few, 3_600), Some(expected), "{host}");
        }
    }
}
