//! The first page, changes, search, compare, groups, this installation, data, guide, and the pages that say one thing.

use bigbrotr_core::time::Date;
use bigbrotr_pages::changes::{self, Changes};
use bigbrotr_pages::compare::{self, Compare};
use bigbrotr_pages::data::{self, Data, DataTable};
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::groups::{self, Groups};
use bigbrotr_pages::guide::{self, Guide};
use bigbrotr_pages::installation::{self, *};
use bigbrotr_pages::overview::{self, Overview, ReadingBack};
use bigbrotr_pages::page::CountedTo;
use bigbrotr_pages::problem::{self, Problem};
use bigbrotr_pages::say::Unit;
use bigbrotr_pages::search::{self, Search};
use bigbrotr_pages::shape::*;
use bigbrotr_pages::things::RelayState;

use super::kinds::{by_month, none};
use super::pubkey::rows;
use super::relay::{how, many as tidewater};
use super::world::*;

const TB: u64 = 1_099_511_627_776;
const GB: u64 = TB / 1024;
const SINCE: Count = Count::new("since", "Since");

/// So many relays in each state: online, auth required, refuses, error, no answer, not checked.
fn states_of(numbers: [usize; 6]) -> Vec<RelayState> {
    let words = [
        "online",
        "auth_required",
        "refuses",
        "error",
        "no_answer",
        "not_checked",
    ];
    let states = words.map(|word| RelayState::of_word(word).unwrap());
    let of = states.iter().zip(numbers);
    let of: Vec<RelayState> = of.flat_map(|(state, n)| vec![*state; n]).collect();
    (0..of.len()).map(|i| of[(i * 7_919) % of.len()]).collect()
}

fn overview() -> Overview {
    Overview {
        as_of: NOW,
        installation: Some("Lowmarsh".into()),
        since: Some(1_675_209_600),
        counted_to: Some(CountedTo::Day(yesterday())),
        names: names(),
        relays: Some(states_of([1_143, 154, 33, 12, 1_008, 235])),
        events: 585_204_118,
        newest_ms: Some(1_798_750_690_000),
        events_counted: Some(584_990_317),
        copies: Some(2_095_030_742),
        pubkeys: Some(7_204_118),
        pubkeys_in_30_days: Some(402_771),
        copies_per_event: Some(3.6),
        on_one_relay_only: Some(0.43),
        relays_for_90_percent: Some(118),
        delay_s: Some(1.2),
        no_longer_found_in_30_days: Some(14_204_118),
        reading_back: None,
        events_by_month: Some(months(vec![course(EVENTS, 22_060_000.0, 21_440_000.0, 0)])),
        over_time: Some(months(vec![
            course(
                Count::new("active_pubkeys", "Active pubkeys"),
                402_771.0,
                393_300.0,
                0,
            ),
            course(AVERAGE_COPIES, 3.6, 3.5, 0),
            course(
                Count::new("relays_online", "Relays online"),
                1_297.0,
                1_285.0,
                25,
            ),
        ])),
        changes: Some(changes()),
        kinds: Some(Counts {
            total: Some(1_212),
            ..kinds(
                &[(7, 204_236_237), (1, 134_011_743), (1_059, 51_204_411)],
                (1_209, 195_751_727),
                585_204_118,
            )
        }),
        latest: None,
    }
}

/// Eight hours old, with five relays.
fn small_overview() -> Overview {
    Overview {
        installation: None,
        since: Some(NOW - 8 * 3_600),
        counted_to: None,
        relays: Some(states_of([4, 1, 0, 0, 0, 0])),
        events: 264_118,
        events_counted: None,
        copies: None,
        pubkeys: None,
        pubkeys_in_30_days: None,
        copies_per_event: None,
        on_one_relay_only: None,
        relays_for_90_percent: None,
        delay_s: None,
        no_longer_found_in_30_days: None,
        reading_back: Some(ReadingBack {
            done: 0.09,
            left_ms: Some(5 * DAY * 1000),
        }),
        events_by_month: None,
        over_time: None,
        changes: None,
        kinds: None,
        latest: Some(list(264_118, rows().into_iter().take(4).collect()).into()),
        ..overview()
    }
}

fn changes() -> Changes {
    let since = |rows: &[(&str, u64)], total| {
        let row = |(name, days): &(&str, u64)| {
            (Thing::Relay(url(name)), vec![Value::At(NOW - days * DAY)])
        };
        Some(Counts::first(
            vec![SINCE],
            rows.iter().map(row).collect(),
            total,
        ))
    };
    let usual = |thing, now: u64, usual: u64, change: f64| {
        (thing, vec![now.into(), usual.into(), Value::Change(change)])
    };
    let columns = || {
        vec![
            Count::new("now", "Week"),
            Count::new("usual", "Usual"),
            Count::new("change", "Change"),
        ]
    };
    let value = |tag: &str, value: &str| Thing::ValueOf(tag.into(), value.into());
    let day = Date::new(2026, 12, 24).unwrap();
    Changes {
        as_of: NOW,
        asked: Asked::default(),
        from: Date::new(2026, 12, 23).unwrap(),
        to: yesterday(),
        names: names(),
        new: since(&[("ashquay22", 1), ("larktower79", 2)], 14),
        no_answer: since(&[("paperlantern", 2), ("mossfield", 4)], 214),
        refuse_us: since(&[("hazelfield", 3)], 1),
        errors: since(&[("ashyard", 2)], 1),
        online_again: Some(Counts::first(
            vec![Count::new("days", "Days with no answer")],
            vec![(Thing::Relay(url("cobaltbay")), vec![9.into()])],
            196,
        )),
        events_by_day: Some(by_day(EVENTS, 735_333.0)),
        unusual_days: Some(Counts::first(
            vec![
                EVENTS,
                Count::new("usual", "Usual"),
                Count::new("change", "Change"),
            ],
            vec![usual(Thing::Day(day), 1_111_402, 716_000, 0.55)],
            1,
        )),
        more: Some(Counts::first(
            columns(),
            vec![
                usual(Thing::Kind(22), 7_331, 2_350, 2.12),
                usual(value("t", "newyear"), 1_800, 625, 1.88),
            ],
            2,
        )),
        less: Some(Counts::first(
            columns(),
            vec![usual(value("client", "Pier"), 5_347, 9_548, -0.44)],
            1,
        )),
        no_longer_found: Some(Counts {
            total: Some(902),
            ..relays(
                COPIES,
                &[("amberridge", 1_204_118), ("ninefold", 104_771)],
                1_450_000,
            )
        }),
        on_no_relay: Some(Counts::parts(
            EVENTS,
            vec![
                (Thing::Name("2026".into()), 14_204),
                (Thing::Word("before"), 6_840),
            ],
            21_044,
        )),
    }
}

fn search() -> Search {
    let followers = Count::new("followers", "Followers");
    Search {
        as_of: NOW,
        asked: "harbor".into(),
        was_secret_key: false,
        opens: None,
        form: None,
        not_kept_before: None,
        names: names(),
        kinds: none(),
        pubkeys: Some(Counts::first(
            vec![followers],
            vec![(Thing::Pubkey(hex("Marta Quill")), vec![9_377.into()])],
            84,
        )),
        relays: Some(Counts::first(
            vec![EVENTS, Count::new("state", "Now")],
            vec![(
                Thing::Relay(url("longharbor")),
                vec![214_300_110.into(), Value::Standing(now(RelayState::Online))],
            )],
            44,
        )),
        hashtags: Some(Counts::first(
            vec![EVENTS],
            vec![(
                Thing::Value("t".into(), "harbor".into()),
                vec![8_204.into()],
            )],
            1,
        )),
        events: Some(list(41_204, rows().into_iter().take(3).collect())),
    }
}

fn search_nothing(asked: &str, form: Option<&'static str>, was_secret_key: bool) -> Search {
    Search {
        asked: asked.into(),
        was_secret_key,
        form,
        pubkeys: none(),
        relays: none(),
        kinds: none(),
        hashtags: none(),
        events: Some(list(0, vec![])),
        ..search()
    }
}

fn compare() -> Compare {
    let other = |name: &str| bigbrotr_pages::relay::Relay {
        url: url(name),
        ..tidewater()
    };
    let both = |names: &[&str]| Thing::Relays(names.iter().map(|name| url(name)).collect());
    let of = |key, name, now| course(Count::share(key, name), now, now, 26);
    Compare {
        as_of: NOW,
        counted_to: Some(CountedTo::Day(yesterday())),
        asked: Asked(vec![("relay", url("tidewater")), ("with", url("ninefold"))]),
        relays: vec![tidewater(), other("ninefold"), other("longharbor")],
        in_common: Some(vec![
            vec![None, Some(0.681), Some(0.577)],
            vec![Some(0.017), None, Some(0.614)],
            vec![Some(0.013), Some(0.547), None],
        ]),
        of_the_first: Some(Counts::parts(
            EVENTS,
            vec![
                (both(&["ninefold", "longharbor"]), 2_502_412),
                (both(&["ninefold"]), 774_785),
                (Thing::Word("neither"), 1_260_831),
            ],
            4_812_330,
        )),
        over_time: Some(months(vec![
            of("with", "On the second relay", 0.681),
            of("and", "On the third relay", 0.577),
        ])),
    }
}

fn compare_nothing() -> Compare {
    Compare {
        asked: Asked::default(),
        relays: vec![],
        in_common: None,
        of_the_first: None,
        over_time: None,
        ..compare()
    }
}

fn groups_of_relays() -> Groups {
    let columns = || {
        vec![
            RELAYS,
            Count::new("online", "Online"),
            Count::share("found", "Found there").one_in(16),
            Count::share("only", "Only there").one_in(16),
            BY_MONTH,
        ]
    };
    let group = |name: &str, relays: u64| {
        let values = vec![
            relays.into(),
            (relays / 2).into(),
            0.582.into(),
            0.264.into(),
            by_month(relays * 72),
        ];
        (Thing::Name(name.into()), values)
    };
    let others = (
        Thing::Others(209),
        vec![
            691.into(),
            439.into(),
            Value::NoData,
            Value::NoData,
            Value::NoData,
        ],
    );
    let of = |name: &str, n| {
        Some(Counts::first(
            columns(),
            vec![group(name, n), others.clone()],
            211,
        ))
    };
    Groups {
        as_of: NOW,
        counted_to: Some(CountedTo::Day(yesterday())),
        asked: Asked::default(),
        names: names(),
        relays: Some(1_812),
        with_company: Some(1_435),
        with_country: Some(924),
        with_software: Some(1_502),
        with_operator: None,
        only_in_one: Some(Counts::parts(
            EVENTS,
            vec![
                (Thing::Name("skerry".into()), 6_410_560),
                (Thing::Name("Larkfield Hosting".into()), 5_660_160),
            ],
            21_440_000,
        )),
        companies: of("Larkfield Hosting", 311),
        as_numbers: of("AS64501", 204),
        countries: of("Finland", 97),
        software: of("skerry", 522),
        operators: None,
        nips: Some(Counts::first(
            vec![
                Count::new("stated", "State it"),
                Count::new("found", "Found on"),
            ],
            vec![
                (Thing::Nip("11".into()), vec![1_204.into(), 1_204.into()]),
                (Thing::Nip("50".into()), vec![188.into(), Value::NoData]),
            ],
            58,
        )),
    }
}

/// Before the first count.
fn uncounted_groups() -> Groups {
    Groups {
        counted_to: None,
        with_company: None,
        with_country: None,
        with_software: None,
        only_in_one: None,
        companies: None,
        as_numbers: None,
        countries: None,
        software: None,
        nips: None,
        ..groups_of_relays()
    }
}

fn installation() -> Installation {
    let signs = |nip, about| Signs {
        nip,
        about,
        is_on: true,
        pubkey: Some(hex("Marta Quill")),
        also_sent_to: vec![url("northnest"), url("longharbor")],
    };
    let error = |words: &str, n: u64, ago| {
        (
            Thing::Name(words.into()),
            vec![n.into(), Value::At(NOW - ago)],
        )
    };
    let of_day = |count, now| by_day(count, now).counts.remove(0);
    Installation {
        as_of: NOW,
        name: Some("Lowmarsh".into()),
        contact: Some("ops@lowmarsh.example".into()),
        since: Some(1_675_209_600),
        version: "0.5.0".into(),
        public: true,
        record_answers: true,
        names: names(),
        events: 585_204_118,
        copies: Some(2_095_030_742),
        newest_ms: Some(1_798_750_690_000),
        counted_to: Some(CountedTo::Day(yesterday())),
        looks_at: LooksAt {
            relays: 2_585,
            live: 1_098,
            with_events: 1_812,
            read_to_first: 1_211,
            finds_relays: true,
            relays_from_file: 12,
            excluded: list(25, vec![url("thistlegate"), url("lindenhaven")]),
            reads_back_to: None,
            kept_shorter: vec![],
            auth_at_relays: false,
            memory_limit: Some(32 * GB),
            traffic_limit_a_month: Some(4 * TB),
        },
        reading: None,
        found_by_day: Some(by_day(EVENTS, 1_140_000.0)),
        read_by_month: Some(months(vec![course(
            Count::share("read", "Read"),
            0.97,
            0.96,
            0,
        )])),
        not_valid: Some(words(
            EVENTS,
            &[("wrong signature", 18), ("wrong id", 2)],
            20,
        )),
        relay: Some(ItsRelay {
            url: Some("wss://lowmarsh.example/relay".into()),
            reads: None,
            writes: false,
            nips: vec![1, 11, 42, 45, 50, 66, 67, 77, 85],
            max_limit: 500,
        }),
        signs: vec![signs("66", "relays"), signs("85", "pubkeys")],
        work: Work {
            behind_ms: Some(1_900),
            reading_back: Some(ReadingBack {
                done: 0.668,
                left_ms: Some(9 * DAY * 1000),
            }),
            checks_in_24_hours: Some(35_390),
            counted_at: Some(NOW - 62_000),
            counted_in_ms: Some(2_280_000),
            parts: vec![
                Running {
                    name: "collect".into(),
                    is_well: true,
                    last_at: NOW - 4,
                },
                Running {
                    name: "backup".into(),
                    is_well: false,
                    last_at: NOW - 25_000,
                },
            ],
        },
        backup: Some(Backup {
            last_at: Some(NOW - 155_000),
            goes_to: Date::new(2026, 12, 29),
            size: Some(268 * GB),
            outside_this_machine: true,
            target: None,
        }),
        machine: Some(OverTime {
            counts: vec![
                of_day(Count::share("processor", "Processor"), 0.18),
                of_day(Count::of(Unit::Bytes, "memory", "Memory"), 22_978_000_000.0),
            ],
            ..by_day(EVENTS, 1.0)
        }),
        disk: Some(Disk {
            free: 3 * TB,
            total: 3 * TB + 600 * GB,
            growth_a_month: Some(25 * GB),
            full_in_ms: Some(4_000 * DAY * 1000),
            reading_stops_at: 86 * GB,
            collecting_stops_at: 43 * GB,
        }),
        room: Some(Counts::parts(
            Count::of(Unit::Bytes, "bytes", "Size"),
            vec![
                (Thing::Word("text of the events"), 120 * GB),
                (Thing::Word("counts"), 59 * GB),
            ],
            412 * GB,
        )),
        errors: Some(Counts::first(
            vec![
                Count::new("in_24_hours", "24 hours"),
                Count::new("last", "Last"),
            ],
            vec![
                error("host name not found", 11_204, 1),
                error("connection refused", 5_118, 4),
            ],
            2,
        )),
        operator: None,
    }
}

fn for_operator() -> Installation {
    let token = |name: &str, may: &str, last_used| Token {
        name: name.into(),
        may: may.into(),
        last_used,
    };
    Installation {
        backup: installation().backup.map(|backup| Backup { target: Some("s3://lowmarsh-backup/bigbrotr".into()), ..backup }),
        operator: Some(Operator {
            to_do: vec![ToDo {
                title: "Backup refused".into(),
                words: "The target answers 403: the key is not taken any more. Put a new one in secrets/backup_credentials, then:".into(),
                since: Some(NOW - 25_000),
                commands: vec!["./bigbrotr backup now".into()],
            }],
            readers: Some(Readers { pages: 41_204, api: 18_402, refused: 212, searches: 2_204 }),
            tokens: Some(list(2, vec![token("operator", "everything", Some(NOW)), token("study", "SQL", None)])),
            settings: "[site]\naccess = \"public\"\n\n[backup]\nkey = \"(set)\"".into(),
        }),
        ..installation()
    }
}

/// Its relay is on, and the settings do not say its address.
fn no_address() -> Installation {
    let mut installation = installation();
    if let Some(relay) = &mut installation.relay {
        relay.url = None;
    }
    installation
}

fn small_installation() -> Installation {
    let back = |name: &str, events: u64, days| {
        let values = vec![
            events.into(),
            Value::At(NOW - days * DAY),
            0.04.into(),
            Value::Standing(now(RelayState::Online)),
        ];
        (Thing::Relay(url(name)), values)
    };
    let columns = vec![
        EVENTS,
        Count::new("read_back_to", "Read back to"),
        Count::share("done", "Done"),
        Count::new("state", "Now"),
    ];
    Installation {
        name: None,
        contact: None,
        since: Some(NOW - 8 * 3_600),
        public: false,
        events: 264_118,
        copies: None,
        counted_to: None,
        looks_at: LooksAt {
            relays: 5,
            live: 4,
            with_events: 4,
            read_to_first: 0,
            finds_relays: false,
            excluded: list(0, vec![]),
            ..installation().looks_at
        },
        reading: Some(Counts::first(
            columns,
            vec![
                back("longharbor", 148_204, 28),
                back("ninefold", 121_411, 22),
            ],
            2,
        )),
        found_by_day: None,
        read_by_month: None,
        not_valid: None,
        relay: None,
        signs: vec![Signs {
            nip: "66",
            about: "relays",
            is_on: false,
            pubkey: None,
            also_sent_to: vec![],
        }],
        work: Work {
            behind_ms: None,
            counted_at: None,
            counted_in_ms: None,
            ..installation().work
        },
        backup: Some(Backup {
            last_at: None,
            goes_to: None,
            size: None,
            outside_this_machine: false,
            target: None,
        }),
        machine: None,
        disk: Some(Disk {
            growth_a_month: None,
            full_in_ms: None,
            ..installation().disk.unwrap()
        }),
        room: None,
        errors: None,
        ..installation()
    }
}

fn data() -> Data {
    let table = |name: &str, answers: &str, cost: &str| DataTable {
        name: name.into(),
        answers: answers.into(),
        cost: cost.into(),
    };
    Data {
        address: "https://lowmarsh.example".into(),
        with_token: false,
        name: Some("Lowmarsh".into()),
        version: "0.5.0".into(),
        counted_to: Some(CountedTo::Day(yesterday())),
        relay: Some("wss://lowmarsh.example/relay".into()),
        rows_a_minute: Some(600_000_000),
        questions_at_once: Some(64),
        tables: Some(list(
            10,
            vec![
                table(
                    "bb.events",
                    "Which events are stored?",
                    "slow: filter by kind",
                ),
                table("bb.copies", "Which relays have an event?", "ms"),
            ],
        )),
    }
}

fn guide(is_relay: bool) -> Guide {
    Guide {
        is_relay,
        relay: is_relay.then(|| "wss://lowmarsh.example/relay".into()),
        signs_relays: is_relay.then(|| hex("signs relays")),
        signs_pubkeys: is_relay.then(|| hex("signs pubkeys")),
        pubkeys_signed: Some(68_431),
        start_pubkeys: 12,
        how_we_read: how(true),
    }
}

pub(crate) fn states() -> Vec<super::Made> {
    use super::made;
    let problem = |name, problem| made(name, &problem, problem::page);
    let search = |name, answer: Search| made(name, &answer, search::page);
    vec![
        made("overview", &overview(), overview::page),
        made("overview-small", &small_overview(), overview::page),
        made("changes", &changes(), changes::page),
        search("search", self::search()),
        search(
            "search-none",
            search_nothing("note1qqzz84fk", Some("event"), false),
        ),
        search("search-secret", search_nothing("", None, true)),
        search(
            "search-no-data",
            Search {
                events: None,
                ..self::search()
            },
        ),
        search(
            "search-kind",
            Search {
                kinds: Some(Counts::first(
                    vec![EVENTS],
                    vec![(Thing::Kind(10_002), vec![1_204_551.into()])],
                    1,
                )),
                ..search_nothing("relay list", None, false)
            },
        ),
        search(
            "search-not-kept",
            Search {
                not_kept_before: Some(1_790_812_800),
                ..search_nothing("a7c1", Some("event"), false)
            },
        ),
        search("search-empty", search_nothing("", None, false)),
        made("compare", &compare(), compare::page),
        made("compare-none", &compare_nothing(), compare::page),
        made("groups", &groups_of_relays(), groups::page),
        made("groups-uncounted", &uncounted_groups(), groups::page),
        made("installation", &installation(), installation::page),
        made("installation-operator", &for_operator(), installation::page),
        made(
            "installation-small",
            &small_installation(),
            installation::page,
        ),
        made("data", &data(), data::page),
        made("guide", &guide(true), guide::page),
        made("guide-no-relay", &guide(false), guide::page),
        made(
            "guide-no-address",
            &Guide {
                relay: None,
                ..guide(true)
            },
            guide::page,
        ),
        made("installation-no-address", &no_address(), installation::page),
        problem("login", Problem::LogIn),
        problem("login-wrong", Problem::WrongToken),
        problem("not-found", Problem::NoSuchPage),
        problem(
            "not-found-event",
            Problem::EventNotKept {
                before: 1_790_812_800,
            },
        ),
        problem(
            "not-understood",
            Problem::NotUnderstood {
                why: "since: no day has the form 2026-13-01".into(),
            },
        ),
        problem("too-many", Problem::TooMany { wait_s: 30 }),
        problem(
            "no-answer",
            Problem::NoAnswer {
                title: "This list is not known now".into(),
                why: "it was not read in time, or this installation has not counted it yet".into(),
                next: vec!["ask again in a minute".into()],
            },
        ),
        problem(
            "no-answer-commands",
            Problem::NoAnswer {
                title: "collect has written no status row yet".into(),
                why: "collect writes the first one up to 2 min after its start".into(),
                next: vec![
                    "docker compose up -d --no-recreate collect".into(),
                    "bigbrotr status collect".into(),
                ],
            },
        ),
        problem(
            "error",
            Problem::Failed {
                number: "7f3a-20c1".into(),
            },
        ),
        problem(
            "away",
            Problem::NoDatabase {
                as_of: NOW,
                since: Some(NOW - 1_020),
                live_relays: Some(1_098),
                events_waiting: Some(31_204),
            },
        ),
    ]
}
