use bigbrotr_core::time::Date;

use super::is_over;

// Property: a day of the tray is over once no number that was taken before its end is open. Source of truth: the
// milliseconds of the day, by hand.
#[test]
fn a_day_is_over_when_nobody_can_write_there() {
    // 1 January 2027 is the day 20,819.
    let day = Date::parse_day("2027-01-01").unwrap();
    let end = 20_820 * 86_400_000;
    let cases = [
        (None, true),
        (Some(1), false),
        (Some(end - 1), false),
        (Some(end), true),
        (Some(end + 1), true),
    ];
    for (open, over) in cases {
        assert_eq!(is_over(day, open), over, "{open:?}");
    }
}
