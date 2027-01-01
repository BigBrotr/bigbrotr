//! Numbers, units, times and addresses, at their edges.

use bigbrotr_pages::say::*;
use bigbrotr_pages::to::{Place, To};

/// 31 December 2026, 20:58:11 UTC.
const NOW: u64 = 1_798_750_691;
const DAY: u64 = 86_400;

#[test]
fn a_part_is_never_nothing_and_never_the_whole() {
    for (ratio, words) in [
        (0.0, "0.0 %"),
        (1e-9, "< 0.01 %"),
        (0.000_4, "0.04 %"),
        (0.001, "0.1 %"),
        (0.8271, "82.7 %"),
        (0.999_99, "99.9 %"),
        (1.0, "100.0 %"),
    ] {
        assert_eq!(share(ratio), words, "{ratio}");
    }
}

#[test]
fn a_number_has_its_unit() {
    assert_eq!(
        [0, 999, 1_000, 585_204_118].map(count),
        ["0", "999", "1,000", "585,204,118"]
    );
    assert_eq!(
        [7, 999, 5_004_321, 585_204_118].map(about),
        [
            "about 7",
            "about 999",
            "about 5,000,000",
            "about 585,000,000"
        ]
    );
    assert_eq!(
        [0, 1, 2].map(|n| many(n, "reply", "replies")),
        ["0 replies", "1 reply", "2 replies"]
    );
    assert_eq!(
        [1, 184, 65_536, 2_621_440, 4_294_967_296, 3_298_534_883_328].map(size),
        [
            "1 byte",
            "184 bytes",
            "64 KB",
            "2.5 MB",
            "4.0 GB",
            "3.00 TB"
        ]
    );
    assert_eq!(
        [
            0,
            840,
            41_000,
            3_599_000,
            7_200_000,
            86_400_000,
            300 * 86_400_000,
            u64::MAX
        ]
        .map(span),
        [
            "0.0 s",
            "0.8 s",
            "41 s",
            "59 min",
            "2 h",
            "1 day",
            "10 months",
            "584,942,417 years"
        ]
    );
    for (value, unit, words) in [
        (1_204.0, Unit::Count, "1,204"),
        (3.64, Unit::Average, "3.6"),
        (22_060_000.0, Unit::Count, "22.1 M"),
        (0.43, Unit::Share, "43.0 %"),
        (1.2, Unit::Seconds, "1.2 s"),
        (1_024.0, Unit::Bytes, "1 KB"),
    ] {
        assert_eq!(amount(value, unit), words);
    }
}

#[test]
fn a_time_is_told_from_now() {
    for (at, from_now, close, exact) in [
        (NOW, "0 s ago", "0 s ago", "31 Dec, 20:58:11"),
        (NOW - 1_020, "17 min ago", "17 min ago", "31 Dec, 20:41:11"),
        (NOW - DAY + 1, "23 h ago", "23 h ago", "30 Dec, 20:58:12"),
        (NOW - DAY, "yesterday", "yesterday", "30 Dec, 20:58:11"),
        (
            NOW - 47 * DAY,
            "47 days ago",
            "14 Nov, 20:58",
            "14 Nov, 20:58:11",
        ),
        (
            1_715_444_429,
            "2 years ago",
            "11 May 2024, 16:20",
            "11 May 2024, 16:20:29",
        ),
        (
            0,
            "57 years ago",
            "1 Jan 1970, 00:00",
            "1 Jan 1970, 00:00:00",
        ),
        (
            NOW + 3 * DAY,
            "in 3 days",
            "in 3 days",
            "3 Jan 2027, 20:58:11",
        ),
        (
            u64::MAX,
            "in 584,942,417 years",
            "in 584,942,417 years",
            "after year 9999",
        ),
    ] {
        assert_eq!(
            [ago(at, NOW), near(at, NOW), second(at, NOW)],
            [from_now, close, exact],
            "{at}"
        );
    }
    assert_eq!(moment(1_794_647_560), "14 Nov 2026, 09:12:40 UTC");
}

#[test]
fn each_place_has_one_word_for_its_page_its_data_and_its_command() {
    let place = To::from;
    for (to, page, data, command) in [
        (place(Place::Overview), "/", "/v1/overview", "overview"),
        (
            place(Place::Groups).with("by", "company"),
            "/groups-of-relays?by=company",
            "/v1/groups-of-relays?by=company",
            "groups-of-relays --by company",
        ),
        (
            place(Place::Kind(1)).with("after", "50"),
            "/kind/1?after=50",
            "/v1/kind/1?after=50",
            "kind 1 --after 50",
        ),
        (
            place(Place::Copies("0a".into())),
            "/event/0a/relays",
            "/v1/event/0a/relays",
            "event 0a --relays",
        ),
        (
            place(Place::Statistic("zaps")),
            "/statistic/zaps",
            "/v1/statistic/zaps",
            "statistic zaps",
        ),
        // what a stranger wrote stays one piece of an address and one word of a command
        (
            place(Place::TagValue("t".into(), "a/b?c=\"d\" & e".into())),
            "/tag/t/a%2Fb%3Fc%3D%22d%22%20%26%20e",
            "/v1/tag/t/a%2Fb%3Fc%3D%22d%22%20%26%20e",
            "tag t 'a/b?c=\"d\" & e'",
        ),
        (
            place(Place::Relay("wss://tide.example/a%20b".into())),
            "/relay/wss/tide.example/a%2520b",
            "/v1/relay/wss/tide.example/a%2520b",
            "relay wss://tide.example/a%20b",
        ),
    ] {
        assert_eq!(to.address(), page);
        assert_eq!(to.command().as_deref(), Some(command));
        assert_eq!(to.data().address(), data);
    }
    assert_eq!(place(Place::Guide).command(), None);
}

#[test]
fn a_change_is_a_percent_of_many_and_a_number_of_few() {
    for (now, before, unit, words) in [
        (2_466_140.0, 2_320_000.0, Unit::Count, "+6.3 %"),
        (118.0, 120.0, Unit::Count, "−2"),
        (31.0, 31.0, Unit::Count, ""),
        (1_211.0, 1_211.2, Unit::Count, "0.0"),
        (0.346, 0.338, Unit::Share, "+0.8"),
        (1.2, 1.3, Unit::Seconds, "−0.1"),
        (3.6, 3.5, Unit::Average, "+0.1"),
        (5.0, 0.0, Unit::Count, "+5"),
    ] {
        assert_eq!(moved(now, before, unit), words, "{now} {before}");
    }
}

#[test]
fn a_step_says_its_unit_once() {
    for (from, to, unit, words) in [
        (Some(1), Some(1), Unit::Count, "1"),
        (Some(1_001), Some(10_000), Unit::Count, "1,001 to 10,000"),
        (Some(100), None, Unit::Count, "100 or more"),
        (None, Some(1), Unit::Seconds, "up to 1 s"),
        (Some(5), Some(60), Unit::Seconds, "5 s to 1 min"),
        (Some(1), Some(5), Unit::Seconds, "1 to 5 s"),
        (Some(86_400), None, Unit::Seconds, "more than 1 day"),
        (Some(1_024), None, Unit::Bytes, "1 KB or more"),
    ] {
        assert_eq!(range(from, to, unit), words);
    }
}
