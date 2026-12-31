use super::*;

/// The day counters start again at 0 at the UTC day change, and only then; the other values stay. Source of
/// truth: the UTC day boundaries, by hand (1,700,006,400 s is 2023-11-15T00:00:00Z).
#[test]
fn day_counters_start_again_at_the_utc_day_change() {
    let midnight_ms = 1_700_006_400_000;
    let mut s = Status::new(midnight_ms - 1);
    s.served_today = 5;
    s.silence_closes = 2;
    s.read_pause = Duration::from_millis(41);
    s.attempts = 3;
    s.roll(midnight_ms - 1);
    assert_eq!((s.served_today, s.silence_closes), (5, 2));
    s.roll(midnight_ms);
    assert_eq!(
        (s.served_today, s.silence_closes, s.read_pause, s.attempts),
        (0, 0, Duration::ZERO, 3)
    );
    assert_eq!(s.day, 1_700_006_400 / 86_400);
}

/// The rate is the events of a whole span over its length; a span that has not ended gives none. Source of
/// truth: counts and times by hand.
#[test]
fn rate_of_each_span() {
    let mut r = Rate::new(Duration::ZERO);
    for _ in 0..25 {
        r.event();
    }
    assert_eq!(r.roll(Duration::from_secs(9)), None);
    assert_eq!(r.roll(Duration::from_secs(10)), Some(2.5));
    assert_eq!(r.ends_at(), Duration::from_secs(20));
    assert_eq!(r.roll(Duration::from_secs(20)), Some(0.0));
}
