use super::{Counted, number};

// Property: the number of a statement of an older day is smaller, so a sweep by the number spares what is new, and the first
// number of a count says the day on which it began. Source of truth: the times written here.
#[test]
fn a_number_grows_with_its_day() {
    const DAY: i64 = 86_400_000;
    assert!(number(20_000 * DAY - 1, u64::MAX) < number(20_000 * DAY, 0));
    assert_ne!(number(5, 1 << 20), number(5, 1 << 21));
    let counted = Counted {
        fills: vec![number(20_001 * DAY - 1, u64::MAX), number(20_001 * DAY, 0)],
        ..Counted::default()
    };
    assert_eq!(counted.began(), 20_000);
}
