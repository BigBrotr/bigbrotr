use super::*;

// Property: the last complete month is the month of the last complete day only when that day ends it, also over the end of a
// year and in a leap year. Source of truth: the calendar.
#[test]
fn a_month_is_complete_with_its_last_day() {
    for (day, month) in [
        ("2026-12-08", "2026-11"),
        ("2026-11-30", "2026-11"),
        ("2026-11-29", "2026-10"),
        ("2027-01-01", "2026-12"),
        ("2028-02-28", "2028-01"),
        ("2028-02-29", "2028-02"),
    ] {
        assert_eq!(last_month(day).as_deref(), Some(month), "{day}");
    }
}
