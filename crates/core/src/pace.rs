//! How often the census connects to the relays of one host (docs/spec/census.md#pace, rule 2; #cadence). One rule for
//! the census, which plans by it, and for `relay show`, which prints it.

/// The interval of the `open` + `read` check of an `active` relay that answers, in seconds (start value).
pub const OPEN_READ_S: u32 = 1_800;
/// `OPEN_READ_S` in the unit of a check's time.
pub const OPEN_READ_MS: i64 = 1_800_000;
/// New connections to a host in a UTC hour, of all roles together (start value, docs/spec/collect.md#limits).
pub const HOST_PER_HOUR: u32 = 60;
/// The connections of the census to a relay that it checks every `OPEN_READ_S`, in an hour: two checks and the NIP-11
/// `GET` of every second one.
const CENSUS_PER_RELAY: u32 = 3;

/// The interval of the `open` + `read` check of an `active` relay on a host with `active` active relays, in seconds:
/// the smallest multiple of `OPEN_READ_S` that keeps the connections of the census to the host at `HOST_PER_HOUR` or
/// fewer.
pub fn host_interval_s(active: u64) -> u32 {
    let times = active
        .saturating_mul(u64::from(CENSUS_PER_RELAY))
        .div_ceil(u64::from(HOST_PER_HOUR))
        .max(1);
    u32::try_from(u64::from(OPEN_READ_S).saturating_mul(times)).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the interval of a host is the smallest multiple of 30 min at which 3 census connections for each two
    // checks of a relay stay at 60 an hour or fewer: 30 min up to 20 relays, 60 min up to 40, 90 min from 41. No
    // relay and the largest count have an interval too. Source of truth: docs/spec/census.md#pace, rule 2 (3
    // connections of a relay at 30 min, 60 of a host), the counts worked out by hand.
    #[test]
    fn host_intervals() {
        for (relays, min) in [
            (0, 30),
            (1, 30),
            (20, 30),
            (21, 60),
            (40, 60),
            (41, 90),
            (60, 90),
            (61, 120),
        ] {
            assert_eq!(host_interval_s(relays), min * 60, "{relays}");
        }
        assert_eq!(host_interval_s(u64::MAX), u32::MAX);
        assert_eq!(i64::from(OPEN_READ_S) * 1_000, OPEN_READ_MS);
    }
}
