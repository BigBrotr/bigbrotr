use proptest::prelude::*;

use super::*;

const HOUR: i64 = 3_600_000;
const QUIET: i64 = 3 * HOUR;
/// Midnight of the day 20,000.
const MIDNIGHT: i64 = 20_000 * DAY_MS;

fn failed(tried_ms: i64) -> Option<Failed> {
    Some(Failed {
        since_ms: tried_ms - DAY_MS,
        tried_ms,
        why: "no answer".to_owned(),
    })
}

// Property: a line of the night is asked once from the quiet hour on, also after nights that the program did not run and
// with a clock that was wrong; one that fails for a day is asked an hour later, and one that rests after its rest. Source of
// truth: the table, in hours from a midnight.
#[test]
fn due_by_the_table() {
    let night = When::Night;
    let every = When::Every(HOUR);
    for (case, when, last, tried, rests, now, due) in [
        ("never ran", night, None, None, None, 1, 1),
        (
            "ended last night, before the hour",
            night,
            Some(19_998),
            None,
            None,
            1,
            1,
        ),
        (
            "ended that of yesterday, before the hour",
            night,
            Some(19_999),
            None,
            None,
            1,
            3,
        ),
        (
            "ended that of yesterday, at the hour",
            night,
            Some(19_999),
            None,
            None,
            3,
            3,
        ),
        ("ended tonight", night, Some(20_000), None, None, 4, 27),
        ("off for a week", night, Some(19_990), None, None, 12, 12),
        (
            "the clock went back a little",
            night,
            Some(20_000),
            None,
            None,
            2,
            27,
        ),
        (
            "the clock was years ahead",
            night,
            Some(25_000),
            None,
            None,
            4,
            4,
        ),
        ("failed now", night, None, Some(4), None, 4, 5),
        (
            "failed half an hour before the next",
            night,
            Some(19_999),
            Some(2),
            None,
            3,
            3,
        ),
        (
            "failed by a clock that was ahead",
            night,
            None,
            Some(900),
            None,
            4,
            4,
        ),
        ("at any hour", every, Some(20_000), None, None, 4, 4),
        (
            "at any hour, and it failed",
            every,
            None,
            Some(4),
            None,
            4,
            5,
        ),
        ("it had nothing to do", every, None, None, Some(5), 4, 5),
        (
            "it rests by a clock that was ahead",
            every,
            None,
            None,
            Some(900),
            4,
            4,
        ),
    ] {
        let at = |hour: i64| MIDNIGHT + hour * HOUR;
        let line = Line {
            night: last,
            failed: tried.and_then(|hour| failed(at(hour))),
            rests_ms: rests.map(at),
            ..Line::default()
        };
        assert_eq!(line.due_ms(when, at(now), QUIET), at(due), "{case}");
    }
}

// Property: an engine that starts again costs a line a minute, and a line that always fails is tried once an hour: the pause
// is as long as it has failed. Source of truth: the table, in minutes.
#[test]
fn the_pause_grows_with_the_failure() {
    let line = |since: i64, tried: i64| Line {
        failed: Some(Failed {
            since_ms: MIDNIGHT + since * MINUTE_MS,
            tried_ms: MIDNIGHT + tried * MINUTE_MS,
            why: "no answer".to_owned(),
        }),
        ..Line::default()
    };
    for (since, tried, next) in [
        (0, 0, 1),
        (0, 1, 2),
        (0, 7, 14),
        (0, 60, 120),
        (0, 600, 660),
        // The clock went back.
        (9, 7, 8),
    ] {
        let now = MIDNIGHT + tried * MINUTE_MS;
        let due = line(since, tried).due_ms(When::Every(HOUR), now, QUIET);
        assert_eq!(due, MIDNIGHT + next * MINUTE_MS, "{since} {tried}");
    }
}

// Property: the row holds the facts that a restart needs, and nothing of the memory: what a line waits for is asked again;
// a row with none of them is a line that never ran. Source of truth: the row by its keys.
#[test]
fn what_a_restart_finds() {
    let line = Line::default().begun(MIDNIGHT);
    let row = serde_json::to_value(&line).unwrap();
    assert_eq!(row["open_ms"], MIDNIGHT);
    assert_eq!(row["starts"], 1);
    let waits = line.ended(
        Ok(Turn::Waits(Waits::Live)),
        When::Night,
        (MIDNIGHT, MIDNIGHT),
        QUIET,
    );
    assert!(waits.waits.is_some() && waits.differs(&line));
    let row = serde_json::to_value(&waits).unwrap();
    let open = Line {
        open_ms: Some(MIDNIGHT),
        ..Line::default()
    };
    assert_eq!(serde_json::from_value::<Line>(row).unwrap(), open);
    let other = serde_json::json!({ "started_ms": 5, "done": true });
    assert_eq!(
        serde_json::from_value::<Line>(other).unwrap(),
        Line::default()
    );
}

// Property: work waits since the first step that did not finish it, over a kill, a stop, a failure and a new process, and
// no more once a step ended it; with none begun, since the line had to be asked. Source of truth: the hours of the table.
#[test]
fn work_waits_since_it_was_first_there() {
    let at = |hour: i64| MIDNIGHT + hour * HOUR;
    let (soon, night) = (When::Every(HOUR), When::Night);
    let late = |line: &Line, when, hour| line.late_ms(when, at(hour), QUIET) / HOUR;
    let ended = |line: Line, how, when, hour| line.ended(how, when, (at(hour), at(hour)), QUIET);

    // a process that starts at 1 and comes to the line at 9: a step of another line ran
    let asked = Line::default().taken_up(at(1));
    assert_eq!([late(&asked, soon, 1), late(&asked, soon, 9)], [0, 8]);
    for how in [
        Ok(Turn::More),
        Ok(Turn::Waits(Waits::Live)),
        Err("no answer".to_owned()),
    ] {
        let open = ended(asked.begun(at(10)), how, soon, 11);
        assert_eq!(late(&open, soon, 30), 20, "{open:?}");
        let killed = serde_json::to_value(open.begun(at(12))).unwrap();
        let killed: Line = serde_json::from_value(killed).unwrap();
        let line = killed.taken_up(at(20)).begun(at(21)).stopped();
        assert_eq!(late(&line, soon, 30), 20, "{line:?}");
        // it has none left: the next look is an hour later
        let done = ended(line, Ok(Turn::Done), soon, 31);
        assert_eq!([late(&done, soon, 32), late(&done, soon, 34)], [0, 2]);
    }
    // a night that ended, and the next one that nobody began: since 3:00
    let done = ended(asked, Ok(Turn::Done), night, 4);
    assert_eq!([late(&done, night, 26), late(&done, night, 30)], [0, 3]);
    // a clock that went back
    assert_eq!(late(&done.begun(at(40)), night, 30), 0);
}

#[derive(Clone, Debug)]
enum Step {
    Passes(i64),
    Runs(i64, Result<Turn, String>),
    IsKilled,
    IsStopped,
}

fn step() -> impl Strategy<Value = Step> {
    let how = prop_oneof![
        3 => Just(Ok(Turn::Done)),
        3 => Just(Ok(Turn::More)),
        1 => Just(Ok(Turn::Waits(Waits::Live))),
        1 => Just(Err("no answer".to_owned())),
    ];
    prop_oneof![
        4 => (1..30 * HOUR).prop_map(Step::Passes),
        4 => (1..3 * HOUR, how).prop_map(|(ms, how)| Step::Runs(ms, how)),
        1 => Just(Step::IsKilled),
        1 => Just(Step::IsStopped),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(20_000))]

    // Property: whatever ends, waits, fails, is stopped or killed, a night that was begun and not ended is due again within
    // the hour, one that ended never, and the next one at its hour; only kills are counted. Source of truth: a list of the
    // nights that ended, and the time of the last try.
    #[test]
    fn each_night_ends_once(steps in prop::collection::vec(step(), 1..60)) {
        let (mut now, mut line) = (MIDNIGHT, Line::default());
        let (mut done, mut tried, mut kills) = (Vec::new(), None, 0);
        for step in steps {
            let tonight = (now - QUIET).div_euclid(DAY_MS);
            match step {
                Step::Passes(ms) => now += ms,
                _ if line.due_ms(When::Night, now, QUIET) > now => {
                    let rests = tried.is_some_and(|(at, ms)| now - at < ms);
                    prop_assert!(done.last() == Some(&tonight) || rests);
                }
                // A new process has the row alone.
                Step::IsKilled => {
                    let row = serde_json::to_value(line.begun(now)).unwrap();
                    line = serde_json::from_value(row).unwrap();
                    kills += 1;
                }
                Step::IsStopped => {
                    line = line.begun(now).stopped();
                    kills = 0;
                }
                Step::Runs(ms, how) => {
                    prop_assert!(!done.contains(&tonight));
                    let from = now;
                    now += ms;
                    line = line.begun(now);
                    prop_assert_eq!(line.starts, kills + 1);
                    kills = 0;
                    tried = match &how {
                        Ok(Turn::Done | Turn::More) => None,
                        Ok(Turn::Waits(_)) => Some((now, WAITS_MS)),
                        Err(_) => Some((now, HOUR)),
                    };
                    if how == Ok(Turn::Done) {
                        done.push(tonight);
                    }
                    line = line.ended(how, When::Night, (from, now), QUIET);
                    prop_assert_eq!(line.starts, 0);
                }
            }
        }
        prop_assert!(line.due_ms(When::Night, now, QUIET) <= now + DAY_MS + HOUR);
    }
}
