use bigbrotr_core::doc::KindCount;

use super::*;

// Property: the line under the title says what this installation does: it collects from its relays, it checks relays, or it
// asks none and holds imported data. A number that was not read is not said as 0.
#[test]
fn the_line_says_what_an_installation_does() {
    let of = |collects: bool, only_checks: bool| Known {
        collects,
        only_checks,
        ..Known::default()
    };
    let (reads, checks, imports) = (of(true, false), of(false, true), of(false, false));
    let says = |known: &Known| {
        let line = does(known);
        line.split("This installation ").nth(1).unwrap().to_owned()
    };
    assert_eq!(says(&reads), "collects from the relays that it finds.");
    assert_eq!(says(&checks), "checks relays and collects no events.");
    assert_eq!(says(&imports), "asks no relay: it shows what was imported.");
    // the relays of the registry: an alias and a blocked one, which nobody checks, are two of them
    let counts = include_str!("../../../../core/tests/golden/relay_counts-1.json");
    let known = Known {
        up: Some(serde_json::from_str(counts).unwrap()),
        ..of(false, true)
    };
    assert_eq!(says(&known), says(&checks));
}

// Property: "no event is stored" is said only where the record was read and has none: not while a read failed, and not by an
// installation that collects nothing.
#[test]
fn no_event_is_said_only_where_it_is_known() {
    let of = |collects: bool, kinds: Option<Vec<KindCount>>| Known {
        collects,
        kinds: kinds.map(|kinds| KindsSoFar {
            kinds,
            is_about: false,
        }),
        ..Known::default()
    };
    let note = KindCount { kind: 1, count: 3 };
    assert!(notice(&of(true, Some(Vec::new()))).is_some());
    assert!(notice(&of(true, None)).is_none());
    assert!(notice(&of(true, Some(vec![note]))).is_none());
    assert!(notice(&of(false, Some(Vec::new()))).is_none());
}
