//! Kinds and tags, all and one, and an event on all its relays.

use bigbrotr_core::kinds::Family;
use bigbrotr_core::time::Date;
use bigbrotr_pages::copies::{self, Copies, Copy, Question};
use bigbrotr_pages::event::{Method, State};
use bigbrotr_pages::events::Latest;
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::kind::{self, Kind};
use bigbrotr_pages::kinds::{self, Kinds};
use bigbrotr_pages::page::CountedTo;
use bigbrotr_pages::say::Unit;
use bigbrotr_pages::shape::*;
use bigbrotr_pages::tag::{self, Tag};
use bigbrotr_pages::tags::{self, Tags};
use bigbrotr_pages::things::KindInfo;

use super::pubkey::{row, rows};
use super::world::*;

/// Events of a thing by month, as a cell.
pub(crate) fn by_month(n: u64) -> Value {
    let events = |i: u32| Some(f64::from(u32::try_from(n).unwrap() / 72 * i / 36));
    let values = (0..72).map(events).collect();
    Value::Months(Date::new(2021, 1, 1).unwrap(), values)
}

fn word(n: &'static str) -> Value {
    Value::Thing(Thing::Word(n))
}

pub(crate) fn found(n: usize, checked: usize) -> Vec<Has> {
    let state = |i: usize| match (i * 7_919) % 2_585 {
        i if i < n => Has::Found,
        i if i < checked => Has::NotFound,
        _ => Has::NotChecked,
    };
    (0..2_585).map(state).collect()
}

pub(crate) fn delay(all: u64) -> Counts {
    let range = |from, to, n: u64| (Thing::Range(from, to, Unit::Seconds), n * all / 1000);
    let rows = vec![
        (Thing::Word("before its own time"), all * 4 / 1000),
        range(None, Some(1), 416),
        range(Some(1), Some(5), 442),
        range(Some(5), Some(60), 98),
        range(Some(60), Some(3_600), 19),
        range(Some(3_600), Some(86_400), 8),
        range(Some(86_400), None, 13),
    ];
    Counts::parts(EVENTS, rows, all)
}

pub(crate) fn copies(all: u64) -> Counts {
    let share = |from, to, n: u64| (from, to, n * all / 1000);
    let rows = [
        share(1, 1, 273),
        share(2, 2, 408),
        share(3, 5, 180),
        share(6, 10, 79),
        share(11, u64::MAX, 60),
    ];
    steps(EVENTS, Unit::Count, &rows, all)
}

/// Relays with their events and those that no other relay has, parts of `all`.
fn with_alone(rows: &[(&str, u64)], total: u64, all: u64) -> Counts {
    let row =
        |(name, n): &(&str, u64)| (Thing::Relay(url(name)), vec![(*n).into(), (n / 25).into()]);
    Counts::first(
        vec![EVENTS, ON_NO_OTHER],
        rows.iter().map(row).collect(),
        total,
    )
    .of(all)
}

fn tags(rows: &[(&str, u64)], total: u64, all: u64) -> Counts {
    let row = |(name, n): &(&str, u64)| (Thing::Tag((*name).into()), *n);
    Counts {
        total: Some(total),
        ..Counts::parts(EVENTS, rows.iter().map(row).collect(), all)
    }
}

pub(crate) fn none() -> Option<Counts> {
    Some(Counts::first(vec![], vec![], 0))
}

fn short_text_note() -> Kind {
    let all = 134_011_743;
    Kind {
        as_of: NOW,
        counted_to: Some(CountedTo::Day(yesterday())),
        asked: Asked::default(),
        info: KindInfo::of(1),
        names: names(),
        events: Some(all),
        share_of_all: Some(0.229),
        in_30_days: Some(Moved::new(2_466_140.0, 2_320_000.0)),
        pubkeys: Some(2_904_118),
        pubkeys_in_30_days: Some(188_402),
        copies_per_event: Some(4.3),
        on_one_relay_only: Some(0.273),
        first_event: None,
        on_relays: Some(found(1_267, 1_812)),
        over_time: Some(months(vec![
            course(EVENTS, 2_466_140.0, 2_320_000.0, 0),
            course(PUBKEYS, 188_402.0, 186_700.0, 0),
            course(RELAYS, 1_267.0, 1_262.0, 0),
            course(AVERAGE_COPIES, 4.3, 4.2, 0),
            course(DELAY, 1.1, 1.2, 54),
        ])),
        relays: Some(with_alone(
            &[
                ("longharbor", 41_141_605),
                ("ninefold", 38_863_405),
                ("paperlantern", 30_152_642),
                ("tidewater", 2_208_859),
            ],
            1_267,
            all,
        )),
        copies: Some(copies(all)),
        tags: Some(tags(
            &[
                ("p", 95_148_338),
                ("e", 78_128_846),
                ("t", 24_926_184),
                ("client", 19_029_668),
            ],
            2_204,
            all,
        )),
        delay: Some(delay(2_269_000)),
        pubkeys_by_events: Some(words(
            EVENTS,
            &[
                ("the first 10", 221_953),
                ("the next 90", 313_200),
                ("the next 900", 401_981),
                ("all others", 1_529_006),
            ],
            2_466_140,
        )),
        reasons: None,
        replies: Some(words(
            EVENTS,
            &[
                ("reply", 78_128_846),
                ("no reply", 50_522_427),
                ("quote", 5_360_470),
            ],
            all,
        )),
        length: Some(steps(
            EVENTS,
            Unit::Bytes,
            &[
                (0, 0, 804_070),
                (1, 63, 41_811_664),
                (64, 255, 53_738_709),
                (256, 1_023, 29_348_572),
                (1_024, u64::MAX, 8_308_728),
            ],
            all,
        )),
        fields: none(),
        example: None,
    }
}

fn unnamed() -> Kind {
    let all = 1_311_840;
    Kind {
        info: KindInfo::of(37_001),
        events: Some(all),
        share_of_all: Some(0.0022),
        in_30_days: Some(Moved::new(261_906.0, 261_644.0)),
        pubkeys: Some(31),
        pubkeys_in_30_days: Some(24),
        copies_per_event: Some(1.5),
        on_one_relay_only: Some(0.845),
        first_event: Some(NOW - 118 * DAY),
        on_relays: Some(found(14, 1_812)),
        over_time: Some(months(vec![
            course(EVENTS, 261_906.0, 261_644.0, 56),
            course(PUBKEYS, 24.0, 21.0, 56),
        ])),
        relays: Some(with_alone(
            &[
                ("meadowford", 1_260_678),
                ("reedquay", 72_151),
                ("ashbridge", 10_495),
            ],
            14,
            all,
        )),
        copies: None,
        tags: Some(tags(
            &[("d", all), ("p", 1_193_774), ("zz", 1_180_656)],
            3,
            all,
        )),
        delay: None,
        pubkeys_by_events: Some(pubkeys(
            EVENTS,
            &[("Oren Vale", 407_982), ("x", 267_615)],
            (29, 636_243),
            all,
        )),
        reasons: None,
        replies: none(),
        length: none(),
        fields: Some(Counts::parts(
            EVENTS,
            ["v", "cells"]
                .map(|name| (Thing::Name(name.into()), 1_272_484))
                .into(),
            all,
        )),
        example: Some(row(
            "nobody",
            37_001,
            "{\"v\":2,\"cells\":[[14,3],[14,4]],\"turn\":\"b\"}",
            &[],
            2,
        )),
        ..short_text_note()
    }
}

fn all_kinds() -> Kinds {
    let row = |kind: u16, n: u64, pubkeys: Value, relays: u64| {
        let info = KindInfo::of(kind);
        let values = vec![
            n.into(),
            by_month(n),
            pubkeys,
            relays.into(),
            2.4.into(),
            0.535.into(),
            word(info.class),
            Value::Thing(Thing::Nip(info.nip.into())),
        ];
        (Thing::Kind(kind), values)
    };
    let columns = vec![
        EVENTS,
        BY_MONTH,
        PUBKEYS,
        RELAYS,
        AVERAGE_COPIES,
        SHARE_ONE_RELAY,
        Count::new("class", "Class"),
        Count::new("nip", "NIP"),
    ];
    let family = |family, n: u64, kinds: u64| (Thing::Family(family), vec![n.into(), kinds.into()]);
    let nip = |nip: &str, n: u64, pubkeys: u64, kinds: u64| {
        (
            Thing::Nip(nip.into()),
            vec![n.into(), pubkeys.into(), kinds.into(), by_month(n)],
        )
    };
    let part = |key, name, now| course(Count::new(key, name), now, now, 0);
    Kinds {
        as_of: NOW,
        counted_to: Some(CountedTo::Day(yesterday())),
        asked: Asked::default(),
        known: Some(1_212),
        with_name: Some(304),
        kinds: Some(Counts {
            next: Some("c5".into()),
            ..Counts::first(
                columns,
                vec![
                    row(7, 204_236_237, 1_188_402.into(), 1_204),
                    row(1, 134_011_743, 2_904_118.into(), 1_267),
                    row(1_059, 51_204_411, word("one-time pubkeys"), 611),
                    row(3, 18_141_328, 1_604_227.into(), 1_140),
                    row(38_104, 2_204_118, 12.into(), 9),
                ],
                1_212,
            )
        }),
        families: Some(
            Counts::first(
                vec![EVENTS, KINDS],
                vec![
                    family(Family::Reaction, 243_594_853, 5),
                    family(Family::Note, 141_976_470, 44),
                    family(Family::Message, 64_733_777, 21),
                    family(Family::Other, 6_446_352, 753),
                ],
                13,
            )
            .of(585_204_118),
        ),
        families_by_month: Some(months(vec![
            part("reactions", "Reactions", 41.6),
            part("texts", "Texts", 24.3),
            part("chats", "Chats", 11.1),
            part("others", "Others", 23.0),
        ])),
        nips: Some(
            Counts::first(
                vec![EVENTS, PUBKEYS, KINDS, BY_MONTH],
                vec![
                    nip("25", 204_236_237, 1_188_402, 2),
                    nip("10", 134_011_743, 2_904_118, 1),
                    nip("57", 31_841_904, 64_220, 2),
                    nip("", 7_204_118, 1_204, 908),
                ],
                97,
            )
            .of(585_204_118),
        ),
    }
}

fn no_kinds() -> Kinds {
    Kinds {
        asked: Asked(vec![("name", "harbour".into()), ("nip", "57".into())]),
        kinds: Some(Counts::first(vec![], vec![], 0)),
        families: None,
        families_by_month: None,
        nips: None,
        ..all_kinds()
    }
}

fn values(tag: &str, rows: &[(&str, u64, u64)], total: u64) -> Counts {
    let row = |(value, pubkeys, events): &(&str, u64, u64)| {
        (
            Thing::Value(tag.into(), (*value).into()),
            vec![(*pubkeys).into(), (*events).into()],
        )
    };
    Counts::first(vec![PUBKEYS, EVENTS], rows.iter().map(row).collect(), total)
}

fn hashtag() -> Tag {
    let value = |value: &str, events: u64, pubkeys: u64| {
        (
            Thing::Value("t".into(), value.into()),
            vec![events.into(), by_month(events), pubkeys.into()],
        )
    };
    Tag {
        as_of: NOW,
        counted_to: Some(CountedTo::Day(yesterday())),
        asked: Asked::default(),
        tag: "t".into(),
        names: names(),
        events: Some(31_220_418),
        share_of_all: Some(0.053),
        in_30_days: Some(Moved::new(1_231_118.0, 1_216_500.0)),
        pubkeys: Some(1_204_118),
        pubkeys_in_30_days: Some(188_204),
        tags_per_event: Some(2.4),
        most_in_one_event: Some(1_811),
        values_known: Some(8_104_220),
        values_in_30_days: Some(89_618),
        kinds: Some(Counts {
            total: Some(77),
            ..kinds(
                &[(1, 24_926_184), (30_023, 2_811_402), (20, 511_204)],
                (74, 2_971_628),
                31_220_418,
            )
        }),
        values: Some(Counts {
            next: Some("c3".into()),
            ..Counts::first(
                vec![EVENTS, BY_MONTH, PUBKEYS],
                vec![
                    value("weather", 288_104, 31),
                    value("photography", 101_204, 8_118),
                    value("music", 88_402, 6_911),
                ],
                89_618,
            )
        }),
        over_time: Some(months(vec![
            course(EVENTS, 1_231_118.0, 1_216_500.0, 0),
            course(
                Count::share("share_of_all", "Share of all events"),
                0.056,
                0.057,
                0,
            ),
            course(PUBKEYS, 188_204.0, 186_000.0, 0),
            course(Count::new("values", "Values"), 89_618.0, 87_800.0, 0),
        ])),
    }
}

/// A tag that no NIP has, of which little is counted.
fn unknown_tag() -> Tag {
    Tag {
        tag: "zz".into(),
        events: Some(1_180_656),
        share_of_all: None,
        in_30_days: None,
        pubkeys: None,
        tags_per_event: None,
        values_known: None,
        kinds: None,
        values: None,
        over_time: None,
        ..hashtag()
    }
}

fn photography() -> tag::Value {
    tag::Value {
        as_of: NOW,
        tag: "t".into(),
        value: "photography".into(),
        names: names(),
        events: Some(1_825_203),
        first_event: Some(NOW - 1_483 * DAY),
        in_30_days: Some(Moved::new(101_204.0, 95_300.0)),
        pubkeys_in_30_days: Some(8_118),
        of_first_10_pubkeys: Some(0.114),
        copies_per_event: Some(5.8),
        on_one_relay_only: Some(0.382),
        also_written: Some(vec!["Photography".into(), "PHOTOGRAPHY".into()]),
        events_by_month: Some(months(vec![course(EVENTS, 101_204.0, 95_300.0, 23)])),
        latest: Some(list(1_825_203, rows().into_iter().take(4).collect()).into()),
        kinds: Some(kinds(&[(1, 80_418), (20, 14_022)], (9, 6_764), 101_204)),
        together_with: Some(Counts::parts(
            IN_BOTH,
            [("art", 18_204), ("winter", 9_022)]
                .map(|(v, n)| (Thing::Value("t".into(), v.into()), n))
                .into(),
            101_204,
        )),
        relays: Some(Counts {
            total: Some(611),
            ..relays(
                EVENTS,
                &[("longharbor", 61_204), ("ninefold", 58_118)],
                101_204,
            )
        }),
    }
}

/// Its events are older than the rule keeps.
fn photography_of_before() -> tag::Value {
    tag::Value {
        latest: Some(Latest {
            list: list(0, vec![]),
            not_kept_before: Some(1_790_812_800),
        }),
        ..photography()
    }
}

fn all_tags() -> Tags {
    let row = |name: &str, n: u64, pubkeys: u64, kind: u16, nip: &str| {
        let values = vec![
            n.into(),
            by_month(n),
            pubkeys.into(),
            Value::Thing(Thing::Kind(kind)),
            Value::Thing(Thing::Nip(nip.into())),
        ];
        (Thing::Tag(name.into()), values)
    };
    let columns = vec![
        EVENTS,
        BY_MONTH,
        PUBKEYS,
        Count::new("first_kind", "Most in"),
        Count::new("nip", "NIP"),
    ];
    Tags {
        as_of: NOW,
        counted_to: Some(CountedTo::Day(yesterday())),
        asked: Asked::default(),
        known: Some(8_431),
        tags: Some(Counts {
            next: Some("c4".into()),
            ..Counts::first(
                columns,
                vec![
                    row("p", 415_204_118, 3_490_442, 7, "01"),
                    row("e", 371_008_442, 3_522_541, 7, "01"),
                    row("client", 33_904_117, 835_638, 1, "89"),
                    row("zz", 1_180_656, 31, 37_001, ""),
                ],
                8_431,
            )
            .of(585_204_118)
        }),
        hashtags: Some(values(
            "t",
            &[("photography", 8_118, 101_204), ("coffee", 7_402, 31_118)],
            89_618,
        )),
        clients: Some(values(
            "client",
            &[("Skiff", 41_204, 602_114), ("Gannet", 27_011, 340_118)],
            1_598,
        )),
        other_protocols: Some(values(
            "proxy",
            &[("activitypub", 58_204, 548_204), ("rss", 2_911, 150_402)],
            2,
        )),
        hosts_of_files: None,
    }
}

fn on_all_relays() -> Copies {
    let window = Some(NOW - 47 * DAY);
    let copy = |name: &str, state, method, came, in_relay_list| Copy {
        relay: url(name),
        state,
        first_seen_ms: (state == State::Found).then_some(1_795_000_000_000),
        last_seen_ms: (state == State::Found).then_some(1_798_700_000_000),
        last_check: (state != State::NotChecked).then(|| Question {
            at_ms: 1_798_690_000_000,
            method,
            from: window.filter(|_| method != Method::Id),
            to: window
                .filter(|_| method != Method::Id)
                .map(|from| from + 7_200),
            came,
        }),
        in_relay_list: Some(in_relay_list),
    };
    let state = |i: usize| match i {
        0..214 => State::Found,
        214..226 => State::IdOnly,
        226..230 => State::NoLongerFound,
        230..1_089 => State::NotFound,
        _ => State::NotChecked,
    };
    Copies {
        as_of: NOW,
        asked: Asked(vec![("state", "not_found".into())]),
        id: hex("an event"),
        kind: 1,
        pubkey: hex("Marta Quill"),
        created_at: NOW - 47 * DAY,
        names: names(),
        copies: Some((0..2_585).map(state).collect()),
        relays: list(
            859,
            vec![
                copy("ravenfield", State::NotFound, Method::Past, 412, true),
                copy("ashbridge", State::NotFound, Method::Ids, 38_204, false),
                copy("saffronbridge", State::NotFound, Method::Id, 0, false),
                copy("longharbor", State::Found, Method::Live, 1, true),
                copy("ashyard", State::NotChecked, Method::Id, 0, false),
            ],
        ),
    }
}

fn reports() -> Kind {
    let reasons = [
        ("spam", 30_204),
        ("nudity", 4_118),
        ("impersonation", 1_204),
    ];
    let reasons = reasons.map(|(name, n)| (Thing::Name(name.into()), n));
    Kind {
        info: KindInfo::of(1984),
        events: Some(41_204),
        reasons: Some(Counts::parts(EVENTS, reasons.into(), 41_204)),
        replies: none(),
        ..short_text_note()
    }
}

/// Before the first count.
fn uncounted_kind() -> Kind {
    Kind {
        info: KindInfo::of(1),
        counted_to: None,
        events: None,
        share_of_all: None,
        in_30_days: None,
        pubkeys: None,
        pubkeys_in_30_days: None,
        copies_per_event: None,
        on_one_relay_only: None,
        first_event: None,
        on_relays: None,
        over_time: None,
        relays: None,
        tags: None,
        pubkeys_by_events: None,
        replies: None,
        length: None,
        fields: None,
        example: None,
        ..unnamed()
    }
}

fn uncounted_kinds() -> Kinds {
    Kinds {
        counted_to: None,
        known: None,
        with_name: None,
        asked: Asked::default(),
        kinds: None,
        ..no_kinds()
    }
}

fn uncounted_tag() -> Tag {
    Tag {
        counted_to: None,
        events: None,
        ..unknown_tag()
    }
}

fn uncounted_tags() -> Tags {
    Tags {
        counted_to: None,
        known: None,
        tags: None,
        hashtags: None,
        clients: None,
        other_protocols: None,
        ..all_tags()
    }
}

pub(crate) fn states() -> Vec<super::Made> {
    let kind = |name, answer: Kind| super::made(name, &answer, kind::page);
    vec![
        super::made("event-relays", &on_all_relays(), copies::page),
        kind("kind", short_text_note()),
        kind("kind-reports", reports()),
        kind("kind-unnamed", unnamed()),
        kind("kind-uncounted", uncounted_kind()),
        super::made("kinds-uncounted", &uncounted_kinds(), kinds::page),
        super::made("tag-uncounted", &uncounted_tag(), tag::page),
        super::made("tags-uncounted", &uncounted_tags(), tags::page),
        super::made("kinds", &all_kinds(), kinds::page),
        super::made("kinds-none", &no_kinds(), kinds::page),
        super::made("tag", &hashtag(), tag::page),
        super::made("tag-no-data", &unknown_tag(), tag::page),
        super::made("tag-value", &photography(), tag::value_page),
        super::made("value-not-kept", &photography_of_before(), tag::value_page),
        super::made("tags", &all_tags(), tags::page),
    ]
}
