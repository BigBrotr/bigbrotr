//! All statistics on a large and on a new installation, and one of each form.

use bigbrotr_core::kinds::Family;
use bigbrotr_core::time::Date;
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::say::Unit;
use bigbrotr_pages::shape::*;
use bigbrotr_pages::statistics::{self, All, Block, Form, NotYet, One};
use bigbrotr_pages::to::Place;

use super::kinds::{by_month, copies, delay};
use super::pubkey::{hours, rows};
use super::world::*;

fn all() -> All {
    let count = Count::new;
    All {
        as_of: NOW,
        counted_to: yesterday(),
        asked: Asked::default(),
        over_time: months(vec![
            course(count("events", "Events"), 22_060_000.0, 21_440_000.0, 0),
            course(
                Count::of(Unit::Seconds, "delay", "Delay").note("half of the events within"),
                1.2,
                1.3,
                54,
            ),
            course(count("zaps", "Zaps"), 1_209_122.0, 1_154_800.0, 24),
            course(
                count("active-pubkeys", "Active pubkeys"),
                402_771.0,
                393_300.0,
                0,
            ),
            course(
                Count::share("returning-pubkeys", "Returning pubkeys"),
                0.184,
                0.181,
                0,
            ),
            course(
                Count::of(Unit::Average, "copies-per-event", "Copies per event"),
                3.6,
                3.5,
                0,
            ),
            course(
                count("no-longer-found", "No longer found"),
                14_204_118.0,
                13_375_000.0,
                54,
            ),
            course(
                count("relays-online", "Relays online"),
                1_297.0,
                1_285.0,
                25,
            ),
            course(
                Count::share("groups-of-relays", "Groups of relays"),
                0.264,
                0.26,
                25,
            ),
        ]),
        not_yet: vec![NotYet {
            statistic: "relay-lists",
            from: None,
        }],
        hours: Some(hours(900_000)),
    }
}

/// On its first day.
fn new() -> All {
    let wait = |statistic, from| NotYet { statistic, from };
    All {
        over_time: OverTime {
            counts: vec![],
            read_from: None,
            ..all().over_time
        },
        not_yet: vec![
            wait("events", Date::new(2027, 1, 1)),
            wait("active-pubkeys", Date::new(2027, 1, 30)),
            wait("copies-per-event", None),
            wait("relays-online", Date::new(2027, 1, 1)),
        ],
        hours: None,
        ..all()
    }
}

fn measure(count: Count, now: f64, before: Option<f64>, of: Option<Thing>) -> Measure {
    Measure {
        count,
        now: Some(Moved { now, before }),
        of,
    }
}

fn block(id: &'static str, name: &'static str, note: &'static str, form: Form) -> Block {
    Block {
        id,
        name,
        note,
        form: Some(form),
        all: None,
    }
}

fn one(
    statistic: &'static str,
    facts: Vec<Measure>,
    over_time: Option<OverTime>,
    blocks: Vec<Block>,
) -> One {
    One {
        as_of: NOW,
        counted_to: yesterday(),
        asked: Asked::default(),
        statistic,
        names: names(),
        facts,
        over_time,
        blocks,
    }
}

fn events() -> One {
    let all = 22_060_000;
    let family =
        |family, n: u64, before: f64| (Thing::Family(family), vec![n.into(), before.into()]);
    let nip = |nip: &str, n: u64| (Thing::Nip(nip.into()), vec![n.into(), by_month(n)]);
    let families = Counts::first(
        vec![EVENTS, Count::share("before", "November")],
        vec![
            family(Family::Reaction, 10_157_116, 0.471),
            family(Family::Note, 2_805_491, 0.124),
        ],
        13,
    );
    let nips = Counts::first(
        vec![EVENTS, BY_MONTH],
        vec![nip("25", 10_120_004), nip("", 262_204)],
        97,
    );
    one(
        "events",
        vec![
            measure(
                Count::new("in_30_days", "In 30 days"),
                22_060_000.0,
                Some(21_440_000.0),
                None,
            ),
            measure(Count::new("in_all", "In all"), 585_204_118.0, None, None),
            measure(
                Count::new("highest_day", "Highest day"),
                1_111_402.0,
                None,
                Date::new(2026, 12, 24).map(Thing::Day),
            ),
            Measure {
                count: Count::new("kinds", "Kinds"),
                now: None,
                of: None,
            },
        ],
        Some(months(vec![course(EVENTS, 22_060_000.0, 21_440_000.0, 0)])),
        vec![
            block(
                "families",
                "Families",
                "30 days.",
                Form::Counts("Family", families.of(all)),
            ),
            Block {
                all: Some(Place::Kinds.into()),
                ..block(
                    "nips",
                    "By NIP",
                    "30 days.",
                    Form::Counts("NIP", nips.of(all)),
                )
            },
        ],
    )
}

fn active_pubkeys() -> One {
    let groups = [
        ("active the month before too", 297_261),
        ("came back", 44_306),
        ("new", 61_204),
    ];
    let part = |key, name, now| course(Count::new(key, name), now, now, 0);
    let moved = months(vec![
        part("active_before", "Active the month before too", 297_261.0),
        part("came_back", "Came back", 44_306.0),
        part("new", "New", 61_204.0),
    ]);
    one(
        "active-pubkeys",
        vec![measure(
            Count::new("in_30_days", "In 30 days"),
            402_771.0,
            Some(393_300.0),
            None,
        )],
        Some(months(vec![course(PUBKEYS, 402_771.0, 393_300.0, 0)])),
        vec![
            block(
                "groups",
                "30 days",
                "",
                Form::Counts("Group", words(PUBKEYS, &groups, 402_771)),
            ),
            block(
                "new-and-back",
                "New and back",
                "By month.",
                Form::Layers(moved),
            ),
        ],
    )
}

fn in_common() -> One {
    let names = ["longharbor", "ninefold", "tidewater"];
    let pair = |a: &str, b: &str, n: u64| {
        (
            Thing::Relays(vec![url(a), url(b)]),
            vec![n.into(), 0.547.into(), 0.614.into()],
        )
    };
    let pairs = Counts::first(
        vec![
            IN_BOTH,
            Count::share("of_first", "Of the first"),
            Count::share("of_second", "Of the second"),
        ],
        vec![
            pair("longharbor", "ninefold", 117_204_118),
            pair("ninefold", "tidewater", 3_277_197),
        ],
        51_204,
    );
    let row = |name: &&str| (Thing::Relay(url(name)), vec![Some(0.9), Some(0.3), None]);
    one(
        "events-in-common",
        vec![measure(
            Count::new("pairs", "Pairs of relays with 90 % in common"),
            1_204.0,
            Some(1_186.0),
            None,
        )],
        None,
        vec![
            block("pairs", "Pairs", "", Form::Counts("Relays", pairs)),
            block(
                "largest",
                "The largest relays",
                "Stronger is more.",
                Form::Matrix(Matrix {
                    rows: names.iter().map(row).collect(),
                }),
            ),
        ],
    )
}

fn returning_pubkeys() -> One {
    let first = |i: u32| {
        let months = usize::try_from(12 - i).unwrap();
        (
            Thing::Month(Date::new(2026, i, 1).unwrap()),
            (0..months)
                .map(|n| Some(0.24 / (1.0 + f64::from(u32::try_from(n).unwrap()))))
                .collect(),
        )
    };
    one(
        "returning-pubkeys",
        vec![measure(
            Count::share("after_1_month", "After 1 month"),
            0.184,
            Some(0.181),
            None,
        )],
        None,
        vec![block(
            "again",
            "Active again",
            "Months after the first event. Stronger is more.",
            Form::Matrix(Matrix {
                rows: (1..12).map(first).collect(),
            }),
        )],
    )
}

fn simple() -> [One; 4] {
    let fact = || vec![measure(EVENTS, 20_118_204.0, None, None)];
    let cited: Vec<_> = rows()
        .into_iter()
        .take(4)
        .map(|row| bigbrotr_pages::events::Row {
            cited_by_pubkeys: Some(1_811),
            cited_by_events: Some(2_411),
            ..row
        })
        .collect();
    [
        one(
            "delay",
            fact(),
            None,
            vec![block(
                "to-first",
                "To the first relay",
                "30 days.",
                Form::Counts("After", delay(20_118_204)),
            )],
        ),
        one(
            "copies-per-event",
            fact(),
            None,
            vec![
                block(
                    "relays",
                    "Relays with the event",
                    "",
                    Form::Counts("Relays", copies(585_204_118)),
                ),
                Block {
                    form: None,
                    ..block("by-kind", "By kind", "", Form::Hours(Hours(vec![])))
                },
            ],
        ),
        one(
            "hours-of-the-week",
            fact(),
            None,
            vec![block(
                "hours",
                "Events",
                "Stronger is more.",
                Form::Hours(hours(900_000)),
            )],
        ),
        one(
            "most-cited-events",
            fact(),
            None,
            vec![block(
                "events",
                "Events",
                "",
                Form::Events(list(1_000, cited)),
            )],
        ),
    ]
}

pub(crate) fn states() -> Vec<super::Made> {
    let page = |name, answer: &One| super::made(name, answer, statistics::one);
    let [delay, copies, hours, cited] = simple();
    vec![
        super::made("statistics", &all(), statistics::all),
        super::made("statistics-small", &new(), statistics::all),
        page("statistic-events", &events()),
        page("statistic-active-pubkeys", &active_pubkeys()),
        page("statistic-events-in-common", &in_common()),
        page("statistic-returning-pubkeys", &returning_pubkeys()),
        page("statistic-delay", &delay),
        page("statistic-copies-per-event", &copies),
        page("statistic-hours-of-the-week", &hours),
        page("statistic-most-cited-events", &cited),
    ]
}
