//! The value of the installation (docs/spec/census.md#pace, rule 1): what makes the times and the choices of this
//! census differ from those of every other installation with the same seed list, and stay the same over its restarts.
//! It gives each relay its check points, the first canary pool its relays, and the canary probe its delay.

use bigbrotr_core::RelayId;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_store::Store;

/// The canary probe starts at most this long after the boundary (start value, docs/spec/census.md#canary).
pub const PROBE_DELAY_MAX_MS: i64 = 20_000;

/// The `system_identifier` of the PostgreSQL cluster of the installation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Installation(u64);

impl Installation {
    pub const fn new(system_identifier: i64) -> Installation {
        Installation(system_identifier.cast_unsigned())
    }

    /// Reads the value (`Store::installation_value`).
    pub async fn read(store: &Store) -> Result<Installation, bigbrotr_store::Error> {
        store.installation_value().await.map(Installation::new)
    }

    /// The fixed offset of `relay` in `period`: the same in every run of the installation.
    pub fn offset(self, relay: RelayId, period: i64) -> i64 {
        below(mix(self.0 ^ mix(u64::from(relay.0))), period)
    }

    /// The check point of `relay`, one each `period` at its fixed offset, that is in `[started, finished)`; `None`: it
    /// is not due there. Rounds tile the time, so each point is in one round.
    pub fn point(self, relay: RelayId, period: i64, started: i64, finished: i64) -> Option<i64> {
        let point = started + (self.offset(relay, period) - started).rem_euclid(period);
        (point < finished).then_some(point)
    }

    /// The number of the interval of `period` that holds `at_ms`, for the relay or the host with the number `id`: the
    /// intervals of each start at an offset of its own, so its checks of one interval do not come with those of all.
    pub fn interval(self, id: u32, period: i64, at_ms: i64) -> i64 {
        (at_ms - self.offset(RelayId(id), period)).div_euclid(period)
    }

    /// The time from a boundary to the canary probe.
    pub fn probe_delay_ms(self) -> i64 {
        below(mix(self.0), PROBE_DELAY_MAX_MS + 1)
    }

    /// The place of `url` in the order of this installation among other URLs.
    pub(crate) fn order(self, url: &RelayUrl) -> u64 {
        let bytes = url.as_str().bytes();
        bytes.fold(mix(self.0), |h, b| mix(h ^ u64::from(b)))
    }
}

/// The finalizer of SplitMix64: each bit of `z` changes about half of the bits of the result.
fn mix(z: u64) -> u64 {
    let z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// `hash mod end`, for an `end` above 0.
fn below(hash: u64, end: i64) -> i64 {
    let end = u64::try_from(end.max(1)).unwrap_or(1);
    i64::try_from(hash % end).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the intervals of a subject tile the time: each has the length of the period, a new one starts at its
    // check point and nowhere else, before the epoch too; and two subjects of an installation start theirs at other
    // times. Source of truth: docs/spec/census.md#cadence ("intervals at a fixed offset"); `point`, the check point of
    // the same number.
    #[test]
    fn intervals() {
        const PERIOD: i64 = 21_600_000;
        let of = Installation::new(7_446_019_283_745_120_001);
        let mut starts = Vec::new();
        for from in [-PERIOD, 1_796_853_600_000] {
            for id in 1..=20 {
                let start = of
                    .point(RelayId(id), PERIOD, from, from + PERIOD)
                    .expect("one point a period");
                let number = of.interval(id, PERIOD, start);
                assert_eq!(of.interval(id, PERIOD, start - 1), number - 1);
                assert_eq!(of.interval(id, PERIOD, start + PERIOD - 1), number);
                assert_eq!(of.interval(id, PERIOD, start + PERIOD), number + 1);
                starts.push(start);
            }
        }
        starts.sort_unstable();
        starts.dedup();
        assert_eq!(starts.len(), 40);
    }
}
