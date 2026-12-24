//! `time_value` (docs/spec/code.md#fuzz): no panic at any request time; the first instant of a value is never after its
//! last one; a span keeps its number and its unit, a day and a month the text they were written with; a month is its first and its last second.
#![no_main]

use bigbrotr_core::time::{Axis, Date, DayOrMonth, End, Time, month, parse, quantity};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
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
                // `030 days` is written back as `30d`.
                let (n, unit) = quantity(text).unwrap_or_else(|| panic!("{text:?} is no quantity"));
                assert!(unit.starts_with(['h', 'd']), "{text:?}");
                assert_eq!(first.to_string(), format!("{n}{}", &unit[..1]));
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
        assert_eq!(i64::try_from(last + 1), Ok(start.next_month().days() * 86_400));
    }
});
