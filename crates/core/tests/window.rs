//! Property: `Window` is the `created_at` range `[t_from, t_to)` of docs/spec/code.md#interfaces: `t_from` is in it,
//! `t_to` is not, and a window with `t_to <= t_from` holds nothing.
//! Source of truth: `std::ops::Range<u64>`, the half-open range of the standard library.

use bigbrotr_core::Window;
use proptest::prelude::*;

/// Values near each other and near the ends of `u64`, so the bounds meet often.
fn point() -> impl Strategy<Value = u64> {
    prop_oneof![0u64..8, (u64::MAX - 8)..=u64::MAX, any::<u64>()]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 4_096, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn window_is_narrow_open_range(t_from in point(), t_to in point(), created_at in point()) {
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
