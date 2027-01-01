use std::collections::{HashMap, HashSet};

use bigbrotr_core::Window;
use proptest::prelude::*;

use super::{At, DAY, HOUR, LATE, LONGEST, Now, Times, Why, rest};

/// Noon of a day that is long after the oldest second wanted.
const NOW: u64 = 1_000 * DAY + 12 * HOUR;
const SINCE: u64 = 900 * DAY;

fn w(t_from: u64, t_to: u64) -> Window {
    Window { t_from, t_to }
}

fn at(now: u64) -> Now {
    Now {
        now,
        since: SINCE,
        until: now,
        again: true,
    }
}

/// What is read first.
fn next(times: &Times, now: Now) -> Option<(Why, Window)> {
    times.due(now).next()
}

#[test]
fn a_new_relay_is_read_from_now_down() {
    let mut times = Times::default();
    assert_eq!(next(&times, at(NOW)), Some((Why::New, w(SINCE, NOW))));
    // One turn read a part of it.
    times.read(w(NOW - 5 * DAY, NOW), NOW, 0);
    times.heard(NOW, NOW + 600);
    assert_eq!(
        next(&times, at(NOW + 600)),
        Some((Why::New, w(SINCE, NOW - 5 * DAY)))
    );
}

#[test]
fn a_gap_of_live_is_read_at_once_with_the_minutes_before_it() {
    let mut times = Times::default();
    times.read(w(SINCE, NOW), NOW, 0);
    times.heard(NOW, NOW + 5 * HOUR);
    times.heard(NOW + 6 * HOUR, NOW + 7 * HOUR);
    let gap = w(NOW + 5 * HOUR - LATE, NOW + 6 * HOUR);
    assert_eq!(next(&times, at(NOW + 7 * HOUR)), Some((Why::New, gap)));
    times.read(gap, NOW + 7 * HOUR, 0);
    assert_eq!(next(&times, at(NOW + 7 * HOUR)), None);
}

/// With no live, the last day is read every hour, and never less than an hour of it.
#[test]
fn a_relay_with_no_live_is_read_each_hour() {
    let mut times = Times::default();
    times.read(w(SINCE, NOW), NOW, 0);
    assert_eq!(next(&times, at(NOW + HOUR - 1)), None);
    let now = NOW + HOUR;
    assert_eq!(next(&times, at(now)), Some((Why::New, w(now - DAY, now))));
}

/// A day is read when it is 1, 2, 4, 8 days old, and so on, then once a month.
#[test]
fn a_day_is_read_again_when_its_age_doubled() {
    let end = 1_000 * DAY;
    let mut times = Times::default();
    times.read(w(SINCE, end - DAY), end, 0);
    times.heard(end - DAY, end + 300 * DAY + LATE);
    let mut ages = Vec::new();
    for hour in 0..200 * 24 {
        let now = end + hour * HOUR;
        // Every other day of these is read as it falls due too.
        while let Some((why, window)) = next(&times, at(now)) {
            assert_eq!(why, Why::Again);
            if window.contains(end - 1) {
                ages.push((now - end) / DAY);
            }
            times.read(window, now, 0);
        }
    }
    assert_eq!(ages, [1, 2, 4, 8, 16, 32, 62, 92, 122, 152, 182]);
}

/// What is due side by side is one window, the far past too, and it rests a month.
#[test]
fn the_far_past_is_read_again_each_month() {
    let mut times = Times::default();
    times.read(w(SINCE, NOW), NOW, 0);
    times.heard(NOW, NOW + 2 * LONGEST);
    let old = w(SINCE, 970 * DAY);
    let month = NOW / DAY * DAY + LONGEST;
    // What is young is due before.
    while let Some((_, window)) = next(&times, at(month - 1)) {
        assert!(window.t_from >= old.t_to, "{window:?}");
        times.read(window, month - 1, 0);
    }
    let is_due = |now| times.due(at(now)).any(|due| due == (Why::Again, old));
    assert!(!is_due(month - 1) && is_due(month));
}

/// An event that the relay lists and does not give is still to get: its time is asked the next day, however old it is, and less
/// and less often while it does not come. Then the time rests as its age says.
#[test]
fn a_time_with_an_event_to_get_is_asked_the_next_day() {
    let old = w(SINCE, SINCE + 10 * DAY);
    let mut times = Times::default();
    times.read(w(SINCE, NOW), NOW, 0);
    times.heard(NOW, NOW + 400 * DAY);
    times.read(old, NOW, 2);
    let is_due = |times: &Times, day: u64| {
        let now = NOW + day * DAY;
        times.due(at(now)).any(|(_, due)| due.contains(old.t_from))
    };
    let mut asked = Vec::new();
    for day in 0..100 {
        if is_due(&times, day) {
            asked.push(day);
            times.read(old, NOW + day * DAY, 2);
        }
    }
    assert_eq!(asked, [1, 2, 4, 8, 16, 32, 62, 92]);
    times.read(old, NOW + 100 * DAY, 0);
    assert!(!is_due(&times, 129) && is_due(&times, 130));
}

/// What a relay gives bit by bit is one part a day, so what is kept of it, and the start that reads it back, stay small. The day
/// is read again as one.
#[test]
fn a_day_that_came_bit_by_bit_is_one() {
    let mut times = Times::default();
    let day = NOW / DAY * DAY;
    for hour in 1..=24 {
        times.read(w(day, day + hour * HOUR), day + hour * HOUR, 0);
    }
    for n in 0..40_000 {
        times.read(w(day - 2 * n - 2, day - 2 * n), day + DAY + n, 0);
    }
    assert_eq!(times.0.len(), 1);
    let now = Now {
        since: day - DAY / 2,
        ..at(day + 2 * DAY)
    };
    let again = times.due(now).find(|(why, _)| *why == Why::Again);
    assert_eq!(again, Some((Why::Again, w(day - DAY / 2, day + DAY))));
}

/// The past of 100 days needs about 8 days read each day: 5 young ones and 3 of the old. With less time than that no day
/// waits for ever: one that is due is read within the time of two passes over all of them.
#[test]
fn with_too_little_time_no_day_waits_for_ever() {
    const PAST: u64 = 100;
    let start = 1_000;
    for a_day in [8, 4, 2, 1] {
        let mut times = Times::default();
        times.read(w((start - PAST) * DAY, start * DAY), start * DAY, 0);
        let mut read_at: HashMap<u64, u64> = HashMap::new();
        let last = |read_at: &HashMap<u64, u64>, day| {
            read_at.get(&day).copied().unwrap_or(start.max(day + 1))
        };
        for today in start..start + 5 * PAST {
            times.heard((today - 1) * DAY, today * DAY + LATE);
            let now = Now {
                now: today * DAY,
                since: (today - PAST) * DAY,
                until: today * DAY,
                again: true,
            };
            for _ in 0..a_day {
                let Some((_, window)) = next(&times, now) else {
                    break;
                };
                let day = window.t_to / DAY - 1;
                times.read(w(day * DAY, window.t_to), today * DAY, 0);
                read_at.insert(day, today);
            }
            let waits = (today - PAST..today).map(|day| (today - last(&read_at, day), day));
            let (most, day) = waits.max().unwrap();
            assert!(
                most <= 30 + 2 * PAST / a_day,
                "{a_day} a day: the day {} days ago waits for {most} days",
                today - day
            );
        }
    }
}

#[test]
fn reading_again_waits_for_a_gap_and_goes_before_the_past() {
    let mut times = Times::default();
    times.read(w(NOW - 10 * DAY, NOW - 2 * DAY), NOW - 2 * DAY, 0);
    times.heard(NOW - 2 * DAY, NOW - 5 * HOUR);
    times.heard(NOW - HOUR, NOW);
    let gap = w(NOW - 5 * HOUR - LATE, NOW - HOUR);
    assert_eq!(next(&times, at(NOW)), Some((Why::New, gap)));
    times.read(gap, NOW, 0);
    let (why, window) = next(&times, at(NOW)).unwrap();
    assert!(why == Why::Again && window.t_from >= NOW - 10 * DAY);
    let past = Some((Why::New, w(SINCE, NOW - 10 * DAY)));
    assert_eq!(
        next(
            &times,
            Now {
                again: false,
                ..at(NOW)
            }
        ),
        past
    );
}

#[test]
fn how_long_a_relay_waits() {
    assert_eq!(rest(10, 25), 30, "a quarter of its time");
    assert_eq!((rest(10, 100), rest(0, 25)), (0, 0));
}

/// A reading says nothing of what is dated after its start, as a clock that stepped back can make it.
#[test]
fn a_reading_says_nothing_of_the_time_after_it() {
    let mut times = Times::default();
    times.read(w(SINCE, NOW), NOW, 0);
    let before = times.clone();
    for _ in 0..100 {
        times.read(w(NOW - DAY, NOW), NOW - 2 * DAY, 0);
    }
    assert_eq!(times, before);
    times.read(w(NOW, NOW + 900), NOW + 60, 0);
    times.read(w(NOW, NOW + 900), NOW + 60, 0);
    assert_eq!(times.0.last().map(|p| p.to), Some(NOW + 60));
    assert_eq!(times.0.len(), 1);
}

/// A day after all the hours of the case.
const READ: u64 = 1_000 * DAY;

#[derive(Clone, Debug)]
enum Input {
    Heard(u64, u64),
    Read(u64, u64),
}

/// The same, hour by hour: 0 is neither heard nor read, 1 heard, and the rest is when it was read.
fn plain(hours: &mut [u64], input: &Input, turn: u64) {
    let (range, what) = match *input {
        Input::Heard(from, to) => (from..to, 1),
        Input::Read(from, to) => (from..to, turn + 2),
    };
    for hour in range {
        let hour = &mut hours[usize::try_from(hour).unwrap()];
        if what > 1 || *hour == 0 {
            *hour = what;
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(5_000))]

    #[test]
    fn the_parts_say_what_a_list_of_hours_says(
        inputs in prop::collection::vec((any::<bool>(), 0..90_u64, 0..40_u64), 0..25),
    ) {
        let mut times = Times::default();
        let mut hours = vec![0; 140];
        for (turn, (is_read, from, length)) in (0..).zip(inputs) {
            let to = from + length;
            let input = if is_read { Input::Read(from, to) } else { Input::Heard(from, to) };
            plain(&mut hours, &input, turn);
            match input {
                Input::Heard(from, to) => times.heard(from * HOUR, to * HOUR + LATE),
                Input::Read(from, to) => times.read(w(from * HOUR, to * HOUR), READ + turn * DAY, 0),
            }
        }
        for pair in times.0.windows(2) {
            prop_assert!(pair[0].to <= pair[1].from);
            prop_assert!(pair[0].to < pair[1].from || pair[0].at != pair[1].at);
        }
        for (n, hour) in (0..).zip(&hours) {
            let part = times.0.iter().find(|p| w(p.from, p.to).contains(n * HOUR));
            let says = part.map_or(0, |p| match p.at {
                At::Heard(_) => 1,
                At::Read { day, .. } => day - READ / DAY + 2,
            });
            prop_assert_eq!(says, *hour, "hour {}", n);
        }
        // Whoever reads what is named, in turns of any length, comes to the end of what is new.
        let now = Now { now: 139 * HOUR, since: 3 * HOUR, until: 139 * HOUR, again: false };
        for turn in 0.. {
            let Some((why, window)) = next(&times, now) else { break };
            prop_assert!(why == Why::New && turn < 300);
            let from = window.t_from.max(window.t_to.saturating_sub(7 * HOUR));
            times.read(Window { t_from: from, ..window }, READ, 0);
        }
        let is_new = |n: u64| !times.0.iter().any(|p| w(p.from, p.to).contains(n * HOUR));
        prop_assert!(!(3..138).any(is_new));
    }
}

/// What a clock wrote that was wrong is read again as soon as the clock is right, and live is heard there.
#[test]
fn what_is_dated_later_than_now_counts_for_nothing() {
    let mut times = Times::default();
    times.read(w(SINCE, NOW - DAY), NOW - DAY, 0);
    times.heard(NOW - DAY, NOW - DAY + HOUR + LATE);
    times.read(w(SINCE, NOW + 9 * DAY), NOW + 365 * DAY, 0);
    times.heard(NOW, NOW + 365 * DAY);
    let left = |times: &Times, now| times.unread(at(now)).collect::<Vec<_>>();
    assert_eq!(
        left(&times.at(NOW + HOUR, None), NOW + HOUR),
        [w(SINCE, NOW + HOUR)]
    );
    let heard = times.at(NOW + HOUR, Some(NOW));
    assert_eq!(left(&heard, NOW + HOUR), [w(SINCE, NOW)]);
    assert_eq!(left(&times.at(NOW + 365 * DAY, None), NOW + 9 * DAY), []);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(5_000))]

    /// A turn reads as much as it can of the first thing that is due. However short the turns are, all that is due is read, and
    /// no hour of it twice.
    #[test]
    fn what_was_just_read_is_not_read_again(
        parts in prop::collection::vec((0..60 * 24_u64, 1..400_u64, 0..90 * 24_u64), 1..25),
        turn in 1..40_u64,
    ) {
        let mut times = Times::default();
        times.read(w(NOW - 60 * DAY, NOW), NOW - HOUR, 0);
        let mut parts = parts;
        parts.sort_by_key(|(.., ago)| std::cmp::Reverse(*ago));
        for (from, length, ago) in parts {
            let from = NOW - 60 * DAY + from * HOUR;
            times.read(w(from, from + length * HOUR), NOW - ago * HOUR, 0);
        }
        let mut read = HashSet::new();
        let now = Now { since: NOW - 60 * DAY, ..at(NOW) };
        while let Some((_, window)) = next(&times, now) {
            let from = window.t_from.max(window.t_to.saturating_sub(turn * HOUR));
            for hour in from / HOUR..window.t_to.div_ceil(HOUR) {
                prop_assert!(read.insert(hour), "hour {} of {:?}", hour, window);
            }
            times.read(Window { t_from: from, ..window }, NOW, 0);
        }
    }
}
