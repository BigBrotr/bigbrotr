//! The waits of the failure and violation classes (docs/spec/collect.md#backoff): one function per class, for
//! collect and the census. The refused class is `refusal::Pause`. No clock and no random here: the caller passes
//! the counts, the time since the first failure and the spread.

use std::time::Duration;

use crate::refusal::SPREAD_PERMILLE;

/// The first wait of a run of failures; it doubles at each further failure in the first hour.
pub const FIRST_S: u64 = 2;
/// The largest wait in the first hour of a run.
pub const FIRST_HOUR_MAX_S: u64 = 900;
/// The wait from 1 h to 24 h after the first failure.
pub const HOURLY_S: u64 = 3_600;
/// The wait from 24 h after the first failure.
pub const LATE_S: u64 = 21_600;
/// The first violation wait; it doubles at each further violation in a row.
pub const VIOLATION_FIRST_S: u64 = 900;
/// The largest violation wait.
pub const VIOLATION_MAX_S: u64 = 86_400;

const HOUR_S: u64 = 3_600;
const DAY_S: u64 = 86_400;

/// The wait after failure number `failures` of a run (1 for the first; 0 counts as 1), when `since_first` has
/// passed since the first failure of the run. A successful request ends the run. `spread`: a random value in
/// ±`SPREAD_PERMILLE` thousandths of the wait, so relays that fail together do not come back together; a value
/// outside is clamped.
pub fn failure(failures: u32, since_first: Duration, spread: i32) -> Duration {
    let base_s = if since_first < Duration::from_secs(HOUR_S) {
        doubled(FIRST_S, failures, FIRST_HOUR_MAX_S)
    } else if since_first < Duration::from_secs(DAY_S) {
        HOURLY_S
    } else {
        LATE_S
    };
    spread_out(base_s, spread)
}

/// The wait after violation number `violations` in a row (1 for the first; 0 counts as 1): 15 min, doubling up to
/// 24 h. `spread` as in `failure`.
pub fn violation(violations: u32, spread: i32) -> Duration {
    spread_out(
        doubled(VIOLATION_FIRST_S, violations, VIOLATION_MAX_S),
        spread,
    )
}

/// `first` doubled `n - 1` times, at most `max`.
fn doubled(first: u64, n: u32, max: u64) -> u64 {
    let steps = n.saturating_sub(1);
    // A factor past u64 is above every cap.
    2u64.checked_pow(steps)
        .and_then(|f| first.checked_mul(f))
        .map_or(max, |s| s.min(max))
}

fn spread_out(base_s: u64, spread: i32) -> Duration {
    let base_ms = base_s.saturating_mul(1_000);
    let permille = spread.clamp(-SPREAD_PERMILLE, SPREAD_PERMILLE);
    // |permille| ≤ 200, so the change is at most a fifth of the wait.
    let change = base_ms / 1_000 * u64::from(permille.unsigned_abs());
    Duration::from_millis(if permille < 0 {
        base_ms - change
    } else {
        base_ms + change
    })
}
