use bigbrotr_core::questions::{COUNTS, Count, Source};

use super::{Counted, number, rule};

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

// Property: with another text of the statement or of the view that says what an event is, the numbers are of another rule, so
// they are never added to those of before. Source of truth: the texts, each with one word more.
#[test]
fn another_text_is_another_rule() {
    let count = COUNTS[0];
    let more = |text: &str| -> &'static str { format!("{text} more").leak() };
    let reads = Source {
        view: more(count.reads.view),
        ..*count.reads
    };
    let other_view = Count {
        reads: &*Box::leak(Box::new(reads)),
        ..*count
    };
    let other_statement = Count {
        insert: more(count.insert),
        ..*count
    };
    assert_ne!(rule(count), rule(&other_view));
    assert_ne!(rule(count), rule(&other_statement));
}
