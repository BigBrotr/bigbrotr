//! Property: `Window` is the `created_at` range `[t_from, t_to)` of docs/spec/code.md#interfaces: `t_from` is in it,
//! `t_to` is not, and a window with `t_to <= t_from` holds nothing.
//! Source of truth: `std::ops::Range<u64>`, the half-open range of the standard library.

use bigbrotr_core::Window;
use bigbrotr_core::time::Partition;
use proptest::prelude::*;

/// Values near each other and near the ends of `u64`, so the bounds meet often.
fn point() -> impl Strategy<Value = u64> {
    prop_oneof![0u64..8, (u64::MAX - 8)..=u64::MAX, any::<u64>()]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 4_096, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn window_is_half_open_range(t_from in point(), t_to in point(), created_at in point()) {
        let w = Window { t_from, t_to };
        let range = t_from..t_to;
        prop_assert_eq!(w.contains(created_at), range.contains(&created_at));
        prop_assert_eq!(w.is_empty(), range.is_empty());
    }
}

#[test]
fn window_bounds() {
    let w = Window {
        t_from: 10,
        t_to: 20,
    };
    assert!(!w.contains(9));
    assert!(w.contains(10));
    assert!(w.contains(19));
    assert!(!w.contains(20));
    assert!(!w.is_empty());
    let point = Window {
        t_from: 20,
        t_to: 20,
    };
    assert!(point.is_empty());
    assert!(!point.contains(20));
    let reversed = Window {
        t_from: 21,
        t_to: 20,
    };
    assert!(reversed.is_empty());
    assert!(!reversed.contains(20));
}

/// `Window::EMPTY` holds no `created_at`: the window of a session that covers nothing.
#[test]
fn empty_window_holds_nothing() {
    assert!(Window::EMPTY.is_empty());
    assert!(!Window::EMPTY.contains(0));
    assert_eq!(Window::EMPTY, Window { t_from: 0, t_to: 0 });
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]

    // Property: the months of a window are the partitions of its seconds, the newest first, and none of an empty one;
    // it spans months when there is more than one. Source of truth: the partition of one second of each day of the
    // window, and of its last one: no month is shorter than a day.
    #[test]
    fn months_of_a_window(t_from in 1_500_000_000_u64..2_300_000_000, length in 0_u64..200_000_000, point in any::<bool>()) {
        let w = Window { t_from, t_to: t_from + if point { length % 2 } else { length } };
        let mut days: Vec<Partition> = (w.t_from..w.t_to)
            .step_by(86_400)
            .chain((!w.is_empty()).then(|| w.t_to - 1))
            .map(Partition::of)
            .collect();
        days.dedup();
        prop_assert!(w.months().eq(days.iter().rev().copied()));
        prop_assert_eq!(w.spans_months(), days.len() > 1);
        prop_assert_eq!(usize::try_from(w.month_count()).unwrap(), days.len());
    }
}
