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
    self::spread(Duration::from_secs(base_s), spread)
}

/// The time from the first failure of a run to the end of the wait after its failure number `failures`, by the ladder
/// with no spread and no time in the connections: where a run stands whose count is all that is known, after a restart
/// of collect. At most the 24 h from which the wait is the last one.
pub fn failing_for(failures: u32) -> Duration {
    let day = Duration::from_secs(DAY_S);
    let mut since = Duration::ZERO;
    for n in 1..=failures {
        since += failure(n, since, 0);
        if since >= day {
            return day;
        }
    }
    since
}

/// The wait after violation number `violations` in a row (1 for the first; 0 counts as 1): 15 min, doubling up to
/// 24 h. `spread` as in `failure`.
pub fn violation(violations: u32, spread: i32) -> Duration {
    let base = Duration::from_secs(doubled(VIOLATION_FIRST_S, violations, VIOLATION_MAX_S));
    self::spread(base, spread)
}

/// `first` doubled `n - 1` times, at most `max`.
fn doubled(first: u64, n: u32, max: u64) -> u64 {
    let steps = n.saturating_sub(1);
    // A factor past u64 is above every cap.
    2u64.checked_pow(steps)
        .and_then(|f| first.checked_mul(f))
        .map_or(max, |s| s.min(max))
}

/// `wait` moved by `spread` thousandths of itself: the one spread of every wait of collect and the census, the
/// refusal pause too. `spread` is a random value in ±`SPREAD_PERMILLE`; a value outside is clamped. Exact to the
/// millisecond for a wait of whole seconds.
pub fn spread(wait: Duration, spread: i32) -> Duration {
    let wait_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
    let permille = spread.clamp(-SPREAD_PERMILLE, SPREAD_PERMILLE);
    // |permille| ≤ 200, so the change is at most a fifth of the wait.
    let change = wait_ms / 1_000 * u64::from(permille.unsigned_abs());
    Duration::from_millis(if permille < 0 {
        wait_ms - change
    } else {
        wait_ms.saturating_add(change)
    })
}
