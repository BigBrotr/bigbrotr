use super::*;

const MIN: u64 = 60;

fn s(n: u64) -> Duration {
    Duration::from_secs(n)
}

// Property: a gap starts at 3 s, doubles at each refusal and halves after each 10 minutes without one, until none is left; it
// passes no hour, whatever a server says. Source of truth: the row counted by hand.
#[test]
fn a_gap_doubles_and_halves() {
    let mut gap = Gap::default();
    assert_eq!((gap.at(s(5)), gap.left(s(5))), (s(0), s(0)));
    for want in [3, 6, 12] {
        gap.refused(s(100));
        assert_eq!(gap.at(s(100)), s(want));
    }
    for (after, want) in [
        (0, 12),
        (10 * MIN - 1, 12),
        (10 * MIN, 6),
        (20 * MIN, 3),
        (30 * MIN, 0),
    ] {
        assert_eq!(gap.at(s(100 + after)), s(want), "after {after} s");
    }
    // A refusal after a quiet time doubles what is left of the gap.
    gap.refused(s(100 + 10 * MIN));
    assert_eq!(gap.at(s(100 + 10 * MIN)), s(12));
    for _ in 0..100 {
        gap.refused(s(5_000));
    }
    assert_eq!(gap.at(s(5_000)), LONGEST);
    assert!(gap.is_none(s(5_000 + 24 * 3_600)));
}

// Property: against a host that takes so many questions a minute, from 1 in 5 minutes to 100, the questions settle around that
// number: over the last day of two it refuses at most 6 an hour and answers at least a fifth of what it could. Source of
// truth: the host, which counts in windows of its own.
#[test]
fn the_pace_settles_at_what_a_host_takes() {
    for (takes, window) in [(1, 300), (1, 60), (10, 60), (20, 60), (100, 60)] {
        let mut gap = Gap::default();
        let (mut now, mut asked) = (Duration::ZERO, std::collections::VecDeque::new());
        let (mut answered, mut refused) = (0_u32, 0_u32);
        let day = s(24 * 3_600);
        while now < day * 2 {
            now += gap.left(now);
            if !gap.left(now).is_zero() {
                continue;
            }
            while asked.front().is_some_and(|at| *at + s(window) <= now) {
                asked.pop_front();
            }
            let is_taken = asked.len() < takes;
            if is_taken {
                asked.push_back(now);
            } else {
                gap.refused(now);
            }
            gap.asked = now;
            if now >= day {
                let count = if is_taken {
                    &mut answered
                } else {
                    &mut refused
                };
                *count += 1;
            }
            // A question and its answer.
            now += Duration::from_millis(200);
        }
        let could = u32::try_from(takes).unwrap() * u32::try_from(24 * 3_600 / window).unwrap();
        // One each 10 minutes, with one at each end of the day.
        assert!(
            refused <= 6 * 24 + 1,
            "{takes} in {window} s: refused {refused}"
        );
        assert!(
            answered >= could / 5,
            "{takes} in {window} s: {answered} of {could}"
        );
    }
}
