use super::{Events, Facts, Keep, Removed, Rule, Since, Stored, pubkey8};
use crate::policy::{KindClass, KindRuns, Selector};
use crate::time::{Date, Partition};
use crate::{EventId, Kind, PubKey, Window};

fn day(text: &str) -> Date {
    Date::parse_day(text).unwrap()
}

fn second(text: &str) -> u64 {
    u64::try_from(day(text).start_ms() / 1_000).unwrap()
}

fn all() -> Keep {
    Keep {
        events: Events::Since(Since::All),
        text: Since::All,
        text_max: None,
        kinds: Vec::new(),
        others: Stored::Whole,
    }
}

// Property: a time asks for the whole of each month of which one day is young enough. Source of truth: the calendar, by hand.
#[test]
fn a_month_is_kept_as_long_as_one_day_of_it_is() {
    let cases = [
        (Since::All, "2026-12-31", "1970-01-01"),
        (Since::Months(18), "2026-12-31", "2025-06-01"),
        (Since::Months(18), "2027-01-01", "2025-07-01"),
        (Since::Months(1), "2024-03-31", "2024-02-01"),
        (Since::Day(day("2024-01-31")), "2026-12-31", "2024-01-01"),
    ];
    for (since, today, oldest) in cases {
        assert_eq!(
            since.oldest(day(today)),
            second(oldest),
            "{since:?} on {today}"
        );
    }
}

// Property: what is stored of an event is the least that one line of the rule leaves of it; age takes no profile and no
// contact list; and a month goes only when its last second is too old. Source of truth: the cases, by hand.
#[test]
fn a_rule_leaves_of_each_event_what_its_lines_say() {
    let note = |created_at, content_len| Facts {
        id: EventId([1; 32]),
        pubkey: PubKey([2; 32]),
        kind: Kind(1),
        created_at: second(created_at),
        content_len,
    };
    let old = note("2024-01-31", 9);
    let new = note("2026-12-31", 9);
    let of_kind = |kind, of: Facts| Facts {
        kind: Kind(kind),
        ..of
    };
    let removed = || Removed {
        pubkeys: [pubkey8(&[2; 32])].into(),
        ..Removed::default()
    };
    let none_removed = Removed::default;
    let (whole, bare, none) = (Stored::Whole, Stored::WithoutText, Stored::Nothing);
    let by_kind = Keep {
        kinds: vec![
            (Selector::Class(KindClass::Regular), none),
            (Selector::Kind(Kind(1)), bare),
        ],
        ..all()
    };
    let short = Keep {
        text_max: Some(8),
        ..all()
    };
    let february = second("2024-02-01");
    // (what, the rule, its two floors, what was removed, the event, what is stored of it)
    let cases = [
        ("all", all(), (0, 0), none_removed(), old, whole),
        ("its pubkey is removed", all(), (0, 0), removed(), new, none),
        (
            "an older event",
            all(),
            (february, 0),
            none_removed(),
            old,
            none,
        ),
        (
            "the first second that is kept",
            all(),
            (february, 0),
            none_removed(),
            note("2024-02-01", 9),
            whole,
        ),
        (
            "an older profile",
            all(),
            (february, february),
            none_removed(),
            of_kind(0, old),
            whole,
        ),
        (
            "an older text",
            all(),
            (0, february),
            none_removed(),
            old,
            bare,
        ),
        (
            "an older event that never had a text",
            all(),
            (0, february),
            none_removed(),
            note("2024-01-31", 0),
            whole,
        ),
        (
            "a text that is too long",
            short.clone(),
            (0, 0),
            none_removed(),
            of_kind(4, new),
            bare,
        ),
        (
            "one of just that length",
            short.clone(),
            (0, 0),
            none_removed(),
            of_kind(4, note("2026-12-31", 8)),
            whole,
        ),
        (
            "a long text of a kind that people read",
            short,
            (0, 0),
            none_removed(),
            new,
            whole,
        ),
        (
            "a kind beats its class",
            by_kind,
            (0, 0),
            none_removed(),
            new,
            bare,
        ),
        (
            "an ephemeral kind that no line names",
            all(),
            (0, 0),
            none_removed(),
            of_kind(20_001, new),
            none,
        ),
    ];
    for (name, keep, (floor, text_floor), removed, event, stored) in cases {
        let rule = Rule::new(&keep, floor, text_floor, removed).unwrap();
        assert_eq!(rule.stored(&event), stored, "{name}");
        // Beside a rule that keeps all, whichever of the two is newer.
        let wide = Rule::new(&Keep::ALL, 0, 0, Removed::default()).unwrap();
        let both = [rule.and(&wide), wide.and(&rule)];
        assert_eq!(both.map(|r| r.stored(&event)), [stored; 2], "{name}");
    }
    let rule = Rule::new(&all(), second("2025-06-01"), 0, Removed::default()).unwrap();
    let goes = |month| rule.takes_month(Partition::new(month).unwrap());
    assert_eq!(
        [0, 202_505, 202_506, 1].map(goes),
        [true, true, false, false]
    );
}

// Property: the stored rule is the rule that was written. Source of truth: the value itself.
#[test]
fn a_rule_comes_back_from_its_row_as_it_was() {
    let keep = Keep {
        events: Events::Size(500 << 30),
        text: Since::Day(day("2024-01-31")),
        text_max: Some(16 << 10),
        kinds: vec![
            (Selector::Class(KindClass::Regular), Stored::Whole),
            (Selector::Kind(Kind(4)), Stored::WithoutText),
        ],
        others: Stored::Nothing,
    };
    let of = |events| Keep {
        events,
        ..keep.clone()
    };
    for keep in [
        of(Events::New),
        of(Events::Since(Since::Months(18))),
        keep.clone(),
    ] {
        let json = serde_json::to_string(&keep).unwrap();
        assert_eq!(serde_json::from_str::<Keep>(&json).unwrap(), keep, "{json}");
    }
}

// Property: a reading never says that it read what the rule left out, nor less than the record kept of it. Source of truth:
// `keeps`, for each kind and second of the question.
#[test]
fn a_reading_says_only_what_was_kept() {
    let keep = Keep {
        kinds: vec![(Selector::Range(Kind(6), Kind(7)), Stored::Nothing)],
        ..all()
    };
    let rule = Rule::new(&keep, 100, 0, Removed::default()).unwrap();
    let kinds = |kinds: &[u16]| kinds.iter().map(|k| Kind(*k)).collect::<KindRuns>();
    let time = |t_from, t_to| Window { t_from, t_to };
    let cases = [
        (
            "above the floor",
            kinds(&[1, 3, 7, 8]),
            time(100, 200),
            (kinds(&[1, 3, 8]), time(100, 200)),
        ),
        (
            "over the floor",
            kinds(&[1, 3]),
            time(50, 200),
            (kinds(&[1, 3]), time(100, 200)),
        ),
        (
            "over the floor, lists alone",
            kinds(&[0, 3, 6]),
            time(50, 200),
            (kinds(&[0, 3]), time(50, 200)),
        ),
        (
            "below the floor",
            kinds(&[1, 3]),
            time(50, 100),
            (kinds(&[3]), time(50, 100)),
        ),
        (
            "below the floor, nothing kept",
            kinds(&[1, 6]),
            time(50, 100),
            (kinds(&[]), time(50, 100)),
        ),
        (
            "a kind that is not kept",
            kinds(&[6, 7]),
            time(100, 200),
            (kinds(&[]), time(100, 200)),
        ),
    ];
    for (what, asked, of, want) in cases {
        assert_eq!(rule.read(&asked, of), want, "{what}");
    }
    let (every, _) = rule.read(&KindRuns::all(), time(100, 200));
    for kind in (0..=u16::MAX).map(Kind) {
        let keeps = rule.keeps(&EventId([0; 32]), [0; 8], kind, 100);
        assert_eq!(every.contains(kind), keeps, "kind {}", kind.0);
    }
}
