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
// with a clock that was wrong; one that failed is asked an hour later, and one that rests after its rest. Source of truth:
// the table, in hours from a midnight.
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

// Property: the row holds the three facts that a restart needs under the names that other reads know, and nothing of the
// memory; a row with none of them is a line that never ran. Source of truth: `job::STARTS`, which the alert reads.
#[test]
fn what_a_restart_finds() {
    let line = Line::default().begun();
    let row = serde_json::to_value(&line).unwrap();
    assert_eq!(row[bigbrotr_store::pg::rows::job::STARTS], 1);
    let waits = line.ended(
        Ok(Turn::Waits(Waits::Live)),
        When::Night,
        (MIDNIGHT, MIDNIGHT),
        QUIET,
    );
    assert!(waits.waits.is_some() && !waits.differs(&Line::default()));
    let row = serde_json::to_value(&waits).unwrap();
    assert_eq!(
        serde_json::from_value::<Line>(row).unwrap(),
        Line::default()
    );
    let other = serde_json::json!({ "started_ms": 5, "done": true });
    assert_eq!(
        serde_json::from_value::<Line>(other).unwrap(),
        Line::default()
    );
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
                    let row = serde_json::to_value(line.begun()).unwrap();
                    line = serde_json::from_value(row).unwrap();
                    kills += 1;
                }
                Step::IsStopped => {
                    line = line.begun().stopped();
                    kills = 0;
                }
                Step::Runs(ms, how) => {
                    prop_assert!(!done.contains(&tonight));
                    let from = now;
                    now += ms;
                    line = line.begun();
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
