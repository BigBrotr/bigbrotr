//! The part of `wanted` that one relay may take (docs/spec/flow.md#wanted-share): the stage asks it before it adds need
//! ids, the plan before it starts a NIP-77 session. No I/O and no clock.
//!
//! The part is of the rows that the other relays leave, never of the whole table: so relays at their cap, however many,
//! never fill `wanted` to its bound, where the governor holds the sessions of every relay.

use crate::config::WantedRows;

/// The most rows of a relay while the other relays have `others` rows: with none its cap in `bounds`, else the same
/// part of what they leave.
pub(crate) fn cap(bounds: WantedRows, others: u64) -> u64 {
    let left = u128::from(bounds.total.saturating_sub(others));
    let cap = u128::from(bounds.per_relay) * left / u128::from(bounds.total.max(1));
    u64::try_from(cap).unwrap_or(bounds.per_relay)
}

/// Whether a relay with `rows` rows may start a NIP-77 session: it has less than half of its cap, so the session starts
/// with room for as many rows as its relay has, and the others leave at least a tenth of the table, as a session
/// with room for a few rows compares a whole window for them.
pub(crate) fn starts(bounds: WantedRows, rows: u64, others: u64) -> bool {
    let cap = cap(bounds, others);
    rows < cap.div_ceil(2) && cap >= bounds.per_relay.div_ceil(10)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOUNDS: WantedRows = WantedRows {
        total: 1_000_000,
        per_relay: 200_000,
    };

    /// The rows of `n` relays that fill their part one after the other, each to its cap.
    fn one_by_one(n: u64) -> u64 {
        (0..n).fold(0, |all, _| all + cap(BOUNDS, all))
    }

    // Property: relays at their cap leave room for the others: the table never reaches its bound, and up to ten of them,
    // whichever way they came, leave a relay with no row its session. Source of truth: the series by hand of
    // docs/spec/flow.md#wanted-share: each takes a fifth of what the ones before left, so n of them leave 0.8^n; at one
    // time they take equal parts, 1/(4 + n) of the bound each. Restricted: no row, one row below half of the cap and
    // at it, a table with no room, a bound of 0.
    #[test]
    fn relays_at_their_cap_leave_room() {
        let rows = [1, 2, 5, 10].map(one_by_one);
        // 1 − 0.8, 1 − 0.8², 1 − 0.8⁵, 1 − 0.8¹⁰ of 1,000,000, each step rounded down.
        for (rows, by_hand) in rows.into_iter().zip([200_000, 360_000, 672_320, 892_626]) {
            assert!(by_hand - rows <= 10, "{rows} for {by_hand}");
            assert!(starts(BOUNDS, 0, rows), "{rows}");
        }
        assert!(!starts(BOUNDS, 0, one_by_one(11)), "a tenth is not left");
        assert!(one_by_one(1_000) < BOUNDS.total);
        for n in 1..100 {
            let each = BOUNDS.total / (4 + n);
            let room = cap(BOUNDS, (n - 1) * each);
            assert!(room.abs_diff(each) <= n, "{n} relays: {room} for {each}");
        }

        for (rows, others, may) in [
            (0, 0, true),
            (99_999, 0, true),
            (100_000, 0, false),
            (49_999, 500_000, true),
            (50_000, 500_000, false),
            (0, 900_000, true),
            (0, 900_005, false),
            (0, 1_000_000, false),
            (0, u64::MAX, false),
        ] {
            assert_eq!(starts(BOUNDS, rows, others), may, "{rows} beside {others}");
        }
        let none = WantedRows {
            total: 0,
            per_relay: 0,
        };
        assert_eq!((cap(none, 0), starts(none, 0, 0)), (0, false));
    }
}
