//! All statistics on a large and on a new installation, and one of each form.

use bigbrotr_core::kinds::Family;
use bigbrotr_core::time::Date;
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::page::CountedTo;
use bigbrotr_pages::say::Unit;
use bigbrotr_pages::shape::*;
use bigbrotr_pages::statistics::{self, All, Block, Each, Form, One, Stand};
use bigbrotr_pages::to::Place;

use super::kinds::{by_month, copies, delay};
use super::pubkey::{hours, rows};
use super::world::*;

/// A number of each of the 17: now, before, and the months without data at the start.
const NUMBERS: [(&str, f64, f64, usize); 17] = [
    ("events", 22_060_000.0, 21_440_000.0, 0),
    ("delay", 1.2, 1.3, 54),
    ("most-cited-events", 1_811.0, 1_790.0, 60),
    ("zaps", 1_209_122.0, 1_154_800.0, 24),
    ("hours-of-the-week", 14_204_118.0, 14_001_500.0, 0),
    ("active-pubkeys", 402_771.0, 393_300.0, 0),
    ("returning-pubkeys", 0.184, 0.181, 0),
    ("most-active-pubkeys", 0.346, 0.338, 0),
    ("followers", 204_118.0, 202_700.0, 0),
    ("copies-per-event", 3.6, 3.5, 0),
    ("relays-for-most-events", 118.0, 120.0, 0),
    ("events-in-common", 1_204.0, 1_186.0, 25),
    ("no-longer-found", 14_204_118.0, 13_375_000.0, 54),
    ("deletion-requests", 291_452.0, 275_200.0, 0),
    ("relays-online", 1_297.0, 1_285.0, 25),
    ("relay-lists", 1_240_338.0, 1_225_600.0, 20),
    ("groups-of-relays", 0.264, 0.26, 25),
];

pub(crate) fn full() -> All {
    let stand = |slug| {
        let found = NUMBERS.iter().find(|(name, ..)| *name == slug);
        let (_, now, before, from) = *found.unwrap();
        let course = course(Count::new(slug, slug), now, before, from);
        Stand::Counted {
            now: course.now,
            values: course.values,
            // the record of the example is a large one
            one_in: match slug {
                "relays-for-most-events" | "groups-of-relays" => 16,
                _ => 1,
            },
        }
    };
    let start = Date::new(2021, 1, 1).unwrap();
    All {
        as_of: NOW,
        counted_to: Some(CountedTo::Day(yesterday())),
        asked: Asked::default(),
        no_whole_month: None,
        each: Each::of(start, months(vec![]).read_from, stand),
        hours: Some(hours(900_000)),
    }
}

/// The first day is not over, and is counted up to some minutes ago.
fn first_day() -> All {
    let until = NOW - 20 * 60;
    All {
        counted_to: Date::new(2026, 12, 31).map(|day| CountedTo::Open(day, until)),
        ..full()
    }
}

/// Before the first count.
pub(crate) fn empty() -> All {
    All {
        counted_to: None,
        each: Each::of(Date::new(2027, 1, 1).unwrap(), None, |_| Stand::NoData),
        hours: None,
        ..full()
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
        note: note.into(),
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
        counted_to: Some(CountedTo::Day(yesterday())),
        asked: Asked::default(),
        statistic,
        names: names(),
        no_whole_month: None,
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

/// One receipt states more than all bitcoin there is, and the sums keep each digit.
fn zaps() -> One {
    const STATED: &str = "30 days. The sats are stated in the receipts.";
    let columns = || {
        vec![
            Count::new("receipts", "Receipts"),
            Count::new("msat", "Sats"),
        ]
    };
    let values = |n: u64, msat| vec![n.into(), Value::Msat(msat)];
    let counts = |rows: Vec<(Thing, u64, i128)>, total: u64| {
        let all = rows.iter().map(|(_, n, _)| n).sum();
        let rows = rows.into_iter();
        let rows = rows.map(|(thing, n, msat)| (thing, values(n, msat)));
        Counts::first(columns(), rows.collect(), total).of(all)
    };
    let range = |from, to| Thing::Range(Some(from), to, Unit::Count);
    let amounts = vec![
        (Thing::Word("no amount stated"), 1_204, 0),
        (range(1, Some(21)), 804_118, 16_886_478_000),
        (range(22, Some(100)), 201_400, 14_098_000_000),
        (range(1_000_001, None), 3, 10_500_000_000_000_000_021),
    ];
    let services = vec![
        (Thing::Pubkey(hex("Marta Quill")), 902_771, 41_204_118_021),
        (
            Thing::Pubkey(hex("Oren Vale")),
            3,
            10_500_000_000_000_000_021,
        ),
    ];
    one(
        "zaps",
        vec![measure(EVENTS, 1_006_725.0, Some(954_800.0), None)],
        Some(months(vec![course(EVENTS, 1_006_725.0, 954_800.0, 24)])),
        vec![
            block(
                "amounts",
                "By amount",
                STATED,
                Form::Counts("Sats", counts(amounts, 4)),
            ),
            block(
                "services",
                "Who signed the receipts",
                STATED,
                Form::Counts("Pubkey", counts(services, 214)),
            ),
        ],
    )
}

fn simple() -> [One; 4] {
    let fact = || vec![measure(EVENTS, 20_118_204.0, None, None)];
    let cited: Vec<_> = rows()
        .into_iter()
        .take(4)
        .map(|row| bigbrotr_pages::events::Row {
            cited_by_pubkeys: Some(1_811),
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

/// A large record: what is counted of sets of relays is of one event in 16.
fn relay_lists() -> One {
    let found = Count::share("found_there", "Events found there").one_in(16);
    let relay = |name: &str, n: u64, found| {
        let values = vec![n.into(), (n - n / 9).into(), found];
        (Thing::Relay(url(name)), values)
    };
    let rows = vec![
        relay("longharbor", 402_771, 0.914.into()),
        relay("ninefold", 318_204, 0.882.into()),
        relay("tidewater", 41, Value::TooFew),
    ];
    let columns = vec![PUBKEYS, Count::new("for_writing", "For writing"), found];
    let on_lists = Count::share("on_their_relays", "Events on the relays of the list");
    one(
        "relay-lists",
        vec![
            measure(
                Count::new("pubkeys", "Pubkeys with a list"),
                1_240_338.0,
                None,
                None,
            ),
            measure(on_lists.note("30 days").one_in(16), 0.874, None, None),
        ],
        None,
        vec![block(
            "relays",
            "The relays that they name",
            "",
            Form::Counts("Relay", Counts::first(columns, rows, 2_204)),
        )],
    )
}

/// In the first 30 days nobody can say what became of the copies.
fn deletion_requests() -> One {
    let not_yet = Block {
        note: "They are looked at 30 days after the request: first on 31 Jan 2027.".into(),
        form: None,
        ..block("relays", "By relay", "", Form::Hours(Hours(vec![])))
    };
    one(
        "deletion-requests",
        vec![measure(EVENTS, 1_204.0, None, None)],
        None,
        vec![not_yet],
    )
}

pub(crate) fn states() -> Vec<super::Made> {
    let page = |name, answer: &One| super::made(name, answer, statistics::one);
    let [delay, copies, hours, cited] = simple();
    vec![
        super::made("statistics", &full(), statistics::all),
        super::made("statistics-small", &empty(), statistics::all),
        super::made("statistics-first-day", &first_day(), statistics::all),
        page("statistic-events", &events()),
        page("statistic-active-pubkeys", &active_pubkeys()),
        page("statistic-events-in-common", &in_common()),
        page("statistic-returning-pubkeys", &returning_pubkeys()),
        page("statistic-delay", &delay),
        page("statistic-zaps", &zaps()),
        page("statistic-copies-per-event", &copies),
        page("statistic-hours-of-the-week", &hours),
        page("statistic-most-cited-events", &cited),
        page("statistic-relay-lists", &relay_lists()),
        page("statistic-deletion-requests", &deletion_requests()),
    ]
}
