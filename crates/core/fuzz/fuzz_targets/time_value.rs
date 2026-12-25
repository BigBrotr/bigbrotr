//! `time_value` (docs/spec/code.md#fuzz): no panic at any request time; the first instant of a value is never after its
//! last one; a span keeps its number and its unit, `now` is itself, a day and a month the text they were written with;
//! a month is its first and its last second; the refusal of a value shows no secret key.
#![no_main]

use bigbrotr_core::doc::ProblemField;
use bigbrotr_core::time::{Axis, Date, DayOrMonth, End, Time, month, parse, quantity};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    // a refusal shows no value that can be a secret key
    let refused = ProblemField::of("since", text, "not a time");
    if text.to_ascii_lowercase().contains("nsec") {
        assert_eq!(refused.reason, "not a time");
    }
    for axis in [Axis::CreatedAt, Axis::Clock] {
        let ends = [End::First, End::Last].map(|end| parse(text, axis, end));
        for now_ms in [i64::MIN, 0, i64::MAX] {
            for value in ends.iter().flatten() {
                value.resolve(axis, now_ms);
            }
        }
        match ends {
            [Ok(Time::At(first)), Ok(Time::At(last))] => assert!(first <= last, "{text:?}"),
            [Ok(Time::Back(first)), Ok(Time::Back(last))] => {
                assert_eq!(first, last);
                // `030 days` is written back as `30d`, and `now` has no number.
                let written = match quantity(text) {
                    Some((n, unit)) if n > 0 && unit.starts_with(['h', 'd']) => {
                        format!("{n}{}", &unit[..1])
                    }
                    _ => "now".to_owned(),
                };
                assert_eq!(first.to_string(), written, "{text:?}");
                assert!(written != "now" || text == "now", "{text:?}");
            }
            [Err(_), Err(_)] => {}
            other => panic!("{text:?}: {other:?}"),
        }
    }
    let (day, of_month) = (Date::parse_day(text), Date::parse_month(text));
    for date in [day, of_month].into_iter().flatten() {
        assert!(date.to_string().starts_with(text), "{text:?}");
        assert_eq!(Date::from_days(date.days()), date);
    }
    assert_eq!(DayOrMonth::parse(text).is_ok(), day.or(of_month).is_some());
    if let Ok((first, last)) = month(text) {
        let start = of_month.unwrap_or_else(|| panic!("{text:?} is no month"));
        assert_eq!(i64::try_from(first), Ok(start.days() * 86_400));
        assert_eq!(
            i64::try_from(last + 1),
            Ok(start.next_month().days() * 86_400)
        );
    }
});
