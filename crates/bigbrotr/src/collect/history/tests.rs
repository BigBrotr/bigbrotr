use super::highest;

// Property: while collect runs, history never asks for more than it did at its start: the bottom rises with the floor of the
// rule, up to nothing at all, and a wider rule leaves it. Source of truth: the table.
#[test]
fn the_bottom_never_sinks() {
    for (now, rule, want) in [
        (Some(5), Some(7), Some(7)),
        (Some(5), Some(5), Some(5)),
        (Some(5), Some(0), Some(5)),
        (Some(5), None, None),
        (None, Some(5), None),
        (None, None, None),
    ] {
        assert_eq!(highest(now, rule), want, "from {now:?} with {rule:?}");
    }
}
