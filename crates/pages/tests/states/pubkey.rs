//! Pubkeys with many events and with few, the list of all, and events in a list.

use bigbrotr_core::time::Date;
use bigbrotr_pages::events::{self, Events, NotKept, Without};
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::list::List;
use bigbrotr_pages::page::CountedTo;
use bigbrotr_pages::pubkey::*;
use bigbrotr_pages::pubkeys::{self, Pubkeys, Ranking};
use bigbrotr_pages::shape::*;
use bigbrotr_pages::things::RelayState;

use super::world::*;

const SINCE: u64 = 1_671_408_000;

/// Hours of the week, most in the afternoon.
pub(crate) fn hours(most: u64) -> Hours {
    let hour = |i: u64| {
        if (1..10).contains(&(i % 24)) {
            0
        } else {
            (i % 24) * most / 24 + i % 5
        }
    };
    Hours((0..168).map(hour).collect())
}

/// An event in a list.
pub(crate) fn row(
    name: &str,
    kind: u16,
    content: &str,
    tags: &[&[&str]],
    found_on: u64,
) -> events::Row {
    let mut event = super::plain(name, kind, NOW - 7 * found_on, content).event;
    event.tags = super::tags(tags);
    events::Row {
        event,
        found_on: Some(found_on),
        relays: None,
        first_seen_ms: None,
        cited_by_pubkeys: None,
        cited_by_events: None,
        sats: (kind == 9735).then_some(2_100),
    }
}

pub(crate) fn rows() -> Vec<events::Row> {
    let (marta, oren) = (hex("Marta Quill"), hex("Oren Vale"));
    vec![
        row(
            "Sunniva Dahl",
            1,
            "Snow on the pier this evening. The lamp is still warm.",
            &[],
            12,
        ),
        row("Jun Halloway", 7, "+", &[&["e", &marta], &["p", &marta]], 9),
        row(
            "Amina Croft",
            4,
            "AgKx9v0S3dT7mQ1uVn5Zk8rPq2Lw0y",
            &[&["p", &oren]],
            3,
        ),
        row(
            "Teodor Lisk",
            30023,
            "Long.",
            &[&["d", "rope"], &["title", "Which rope for which boat"]],
            1,
        ),
        row(
            "Lamplight Pay",
            9735,
            "",
            &[&["e", &marta], &["p", &marta]],
            6,
        ),
        row("Marta Quill", 0, "{\"name\":\"Marta Quill\"}", &[], 31),
        row("Petra Nyman", 6, "", &[&["e", &marta], &["p", &marta]], 8),
        row(
            "Oren Vale",
            10002,
            "",
            &[&["r", "wss://a.example"], &["r", "wss://b.example"]],
            22,
        ),
        row("Petra Nyman", 1984, "", &[&["p", &oren, "spam"]], 2),
        row(
            "nobody",
            37001,
            "{\"v\":2,\"cells\":[[14,3],[14,4]]}",
            &[],
            2,
        ),
        row("Matthis Orrin", 5, "", &[&["e", &marta]], 11),
        row("Matthis Orrin", 3, "", &[&["p", &marta], &["p", &oren]], 27),
        row("Jun Halloway", 1, "山の上はもう雪です。", &[], 14),
    ]
}

fn on(name: &str, state: RelayState, for_: (bool, bool), events: Option<u64>) -> OnRelay {
    OnRelay {
        relay: url(name),
        now: now(state),
        write: for_.0,
        read: for_.1,
        answered: for_.0.then_some(0.998),
        events,
        on_no_other_relay: events.filter(|_| for_.0).map(|n| n / 90),
        last_seen: events.map(|n| NOW - 10 * n),
    }
}

fn shares(numbers: [usize; 4]) -> Vec<Share> {
    let [over, part, gone, not] = numbers;
    let share = |i: usize| match (i * 7_919) % 2_585 {
        i if i < over => Share::Over90,
        i if i < over + part => Share::APart,
        i if i < over + part + gone => Share::NoLongerFound,
        i if i < over + part + gone + not => Share::NotFound,
        _ => Share::NotChecked,
    };
    (0..2_585).map(share).collect()
}

/// Nothing but its events is known.
fn plain(name: &str) -> Pubkey {
    Pubkey {
        as_of: NOW,
        pubkey: hex(name),
        metadata: None,
        names: names(),
        first_event: Some(NOW - 19 * DAY),
        last_event: Some(NOW - 50),
        events: Some(41),
        on_relays: None,
        on_one_relay_only: None,
        on_no_relay: None,
        copies_per_event: None,
        relay_list: None,
        relays: None,
        latest: None,
        over_time: None,
        hours: None,
        kinds: None,
        hashtags: None,
        clients: None,
        traffic: None,
        copies: None,
        followers: None,
        follows: None,
        versions: None,
        deletion_requests: None,
        vanish_requests: None,
        rank: None,
        signed: None,
    }
}

fn many() -> Pubkey {
    let counts = |key, name| Count::new(key, name);
    let tag = |tag: &str, value: &str, n: u64| (Thing::Value(tag.into(), value.into()), n);
    let versions = |kind, n: u64, days| {
        (
            Thing::Kind(kind),
            vec![n.into(), Value::At(NOW - days * DAY)],
        )
    };
    let ranked = |name: &str, place: u64| (Thing::Pubkey(hex(name)), vec![place.into()]);
    let follow = |name: &str, back| Followed {
        pubkey: hex(name),
        follows_back: back,
    };
    let latest: Vec<_> = rows().into_iter().take(5).collect();
    Pubkey {
        metadata: Some(Metadata {
            name: Some("Marta Quill".into()),
            about: Some(
                "I take slow boats and write about them. Photographs, harbors, bread.".into(),
            ),
            nip05: Some("marta@quill.example".into()),
            picture: Some("https://img.quayside.example/marta.jpg".into()),
            website: None,
            lightning_address: Some("marta@lamplight.example".into()),
        }),
        first_event: Some(SINCE),
        last_event: Some(NOW - 11_000),
        events: Some(18_204),
        on_relays: Some(shares([3, 38, 9, 1_036])),
        on_one_relay_only: Some(412),
        on_no_relay: Some(96),
        copies_per_event: Some(6.2),
        relay_list: Some(RelayList {
            id: Some(hex("relay list")),
            created_at: Some(NOW - 89 * DAY),
            relays: 5,
            no_answer: 1,
            events_found: Some(0.979),
        }),
        relays: Some(list(
            41,
            vec![
                on("northnest", RelayState::Online, (true, true), Some(17_861)),
                on("tidewater", RelayState::Online, (true, true), Some(16_402)),
                on(
                    "sagewatch",
                    RelayState::NoAnswer,
                    (true, false),
                    Some(1_711),
                ),
                on("ashyard", RelayState::AuthRequired, (false, true), None),
                on(
                    "longharbor",
                    RelayState::Online,
                    (false, false),
                    Some(17_003),
                ),
                on(
                    "paperlantern",
                    RelayState::NoAnswer,
                    (false, false),
                    Some(2_221),
                ),
            ],
        )),
        latest: Some(list(18_204, latest).into()),
        over_time: Some(OverTime {
            read_from: None,
            ..months(vec![
                course(
                    counts("short_text_notes", "Short text notes"),
                    212.0,
                    194.0,
                    23,
                ),
                course(counts("reactions", "Reactions"), 402.0, 433.0, 23),
                course(counts("new_followers", "New followers"), 104.0, 98.0, 23),
                course(counts("lost_followers", "No longer follow"), 61.0, 65.0, 23),
                course(counts("zaps", "Zaps"), 88.0, 76.0, 23),
            ])
        }),
        hours: Some(hours(210)),
        kinds: Some(Counts {
            total: Some(23),
            ..kinds(
                &[(7, 8_102), (1, 5_889), (6, 1_438), (4, 1_118)],
                (19, 1_657),
                18_204,
            )
        }),
        hashtags: Some(Counts::parts(
            EVENTS,
            vec![tag("t", "ferry", 1_204), tag("t", "harbor", 902)],
            18_204,
        )),
        clients: Some(Counts::parts(
            EVENTS,
            vec![
                tag("client", "Skiff", 9_118),
                tag("client", "Gannet", 1_204),
            ],
            18_204,
        )),
        traffic: Some(Traffic {
            reactions_received: Some(48_310),
            reactions_sent: Some(8_102),
            zaps_received: Some(3_918),
            zaps_sent: None,
            encrypted_direct_messages_received: Some(904),
            encrypted_direct_messages_sent: Some(1_118),
            short_text_notes: Some(5_889),
            replies: Some(2_685),
            reported_by: Some(2),
            reports_sent: Some(3),
            muted_by: Some(41),
        }),
        copies: Some(steps(
            EVENTS,
            bigbrotr_pages::say::Unit::Count,
            &[
                (0, 0, 96),
                (1, 1, 412),
                (2, 4, 6_204),
                (5, 19, 11_204),
                (20, u64::MAX, 288),
            ],
            18_204,
        )),
        followers: Some(Followers {
            new_in_30_days: Some(104),
            lost_in_30_days: Some(61),
            list: Counts::first(
                vec![counts("rank", "Rank")],
                vec![
                    ranked("Oren Vale", 2),
                    ranked("Petra Nyman", 5),
                    ranked("Jun Halloway", 7),
                ],
                9_377,
            ),
        }),
        follows: Some(Follows {
            follow_back: Some(411),
            list: list(
                612,
                vec![
                    follow("Jun Halloway", Some(true)),
                    follow("Petra Nyman", Some(false)),
                    follow("x", None),
                ],
            ),
        }),
        versions: Some(Counts::first(
            vec![counts("versions", "Versions"), counts("newest", "Newest")],
            vec![
                versions(3, 211, 3),
                versions(0, 38, 59),
                versions(10002, 6, 89),
            ],
            3,
        )),
        deletion_requests: Some(DeletionRequests {
            requests: 58,
            events: Some(words(
                EVENTS,
                &[
                    ("on no relay", 33),
                    ("on fewer relays", 19),
                    ("on as many relays", 9),
                    ("never found", 3),
                ],
                64,
            )),
        }),
        vanish_requests: Some(vec![]),
        rank: Some(Rank {
            place: Some(4_120),
            of: 1_911_204,
            made_at: NOW - 62_000,
            scale_of_100: Some(38),
            distance: Some(2),
            start_pubkeys: 12,
            seen_from: Some(SeenFrom {
                pubkey: hex("Jun Halloway"),
                place: Some(212),
                distance: Some(1),
            }),
        }),
        signed: Some(super::relay::signed(
            30382,
            &[&["d", &hex("Marta Quill")], &["rank", "38"]],
        )),
        ..plain("Marta Quill")
    }
}

/// A pubkey without user metadata, that asked all relays to forget it.
fn few() -> Pubkey {
    Pubkey {
        on_relays: Some(shares([1, 1, 0, 311])),
        on_one_relay_only: Some(22),
        on_no_relay: Some(0),
        copies_per_event: Some(1.5),
        relay_list: Some(RelayList {
            id: None,
            created_at: None,
            relays: 0,
            no_answer: 0,
            events_found: None,
        }),
        relays: Some(list(
            2,
            vec![
                on("meadowford", RelayState::Online, (false, false), Some(39)),
                on("reedquay", RelayState::Online, (false, false), Some(21)),
            ],
        )),
        latest: Some(list(41, rows().into_iter().skip(9).take(1).collect()).into()),
        hours: Some(hours(3)),
        kinds: Some(kinds(&[(37001, 38), (1, 3)], (0, 0), 41)),
        hashtags: Some(Counts::parts(EVENTS, vec![], 41)),
        clients: Some(Counts::parts(EVENTS, vec![], 41)),
        followers: Some(Followers {
            new_in_30_days: Some(0),
            lost_in_30_days: Some(0),
            list: Counts::first(vec![Count::new("rank", "Rank")], vec![], 0),
        }),
        follows: Some(Follows {
            follow_back: Some(0),
            list: list(0, vec![]),
        }),
        versions: Some(Counts::first(vec![], vec![], 0)),
        deletion_requests: Some(DeletionRequests {
            requests: 0,
            events: None,
        }),
        vanish_requests: Some(vec![Vanish {
            id: hex("vanish"),
            created_at: NOW - DAY,
            reason: "a new key".into(),
            relays: None,
            still_found_on: Some(2),
        }]),
        rank: Some(Rank {
            place: None,
            of: 1_911_204,
            made_at: NOW - 62_000,
            scale_of_100: None,
            distance: None,
            start_pubkeys: 12,
            seen_from: None,
        }),
        ..plain("nobody")
    }
}

fn all_pubkeys() -> Pubkeys {
    let row = |name: &str, followers: u64, rank, events| pubkeys::Row {
        pubkey: hex(name),
        nip05: (events % 2 == 0)
            .then(|| format!("{}@vale.example", name.to_lowercase().replace(' ', "."))),
        followers: Some(followers),
        rank,
        events: Some(events),
        events_in_30_days: Some(events / 29),
        relay_list: Some(rank.map_or(0, |n| 3 + n % 4)),
        relay_list_no_answer: Some(rank.map_or(0, |n| n % 2)),
        first_month: Date::new(2021, 1, 1).unwrap(),
        by_month: (0..72)
            .map(|i| (i != 30).then_some(events / 90 * (i % 7)))
            .collect(),
    };
    let distance = [(1, 2_204), (2, 93_377), (3, 605_931), (4, 902_118)];
    Pubkeys {
        as_of: NOW,
        counted_to: Some(CountedTo::Day(yesterday())),
        asked: Asked::default(),
        names: names(),
        known: Some(7_204_118),
        active_in_30_days: Some(402_771),
        pubkeys: Some(list(
            7_204_118,
            vec![
                row("Oren Vale", 355_895, Some(2), 192_308),
                row("Sunniva Dahl", 305_851, Some(1), 2_518),
                row("Teodor Lisk", 208_255, Some(3), 22_875),
                row("nobody", 30_198, None, 134_609),
            ],
        )),
        ranking: Some(Ranking {
            made_at: NOW - 62_000,
            start_pubkeys: 12,
            pubkeys: 1_911_204,
            follow_lists: 1_604_227,
        }),
        distance: Some(steps(
            PUBKEYS,
            bigbrotr_pages::say::Unit::Count,
            &distance.map(|(at, n)| (at, at, n)),
            1_911_204,
        )),
    }
}

/// Before the first count.
fn uncounted_pubkeys() -> Pubkeys {
    Pubkeys {
        counted_to: None,
        known: None,
        active_in_30_days: None,
        pubkeys: None,
        ranking: None,
        distance: None,
        ..all_pubkeys()
    }
}

/// The first count is there, and the first ranking is not.
fn unranked_pubkeys() -> Pubkeys {
    Pubkeys {
        pubkeys: None,
        ranking: None,
        distance: None,
        ..all_pubkeys()
    }
}

fn all_events() -> Events {
    Events {
        known_approximate: true,
        as_of: NOW,
        asked: Asked::default(),
        names: names(),
        known: Some(585_204_118),
        newest_ms: Some(1_798_750_690_000),
        events: List {
            approximate: true,
            ..list(585_204_118, rows())
        },
        not_kept: NotKept::default(),
        without: vec![],
        counted: None,
    }
}

fn no_events() -> Events {
    Events {
        asked: Asked(vec![
            ("search", "harbour lamp".into()),
            ("kind", "9802".into()),
            ("since", "2026-03-02".into()),
        ]),
        events: list(0, vec![]),
        without: vec![
            Without {
                approximate: false,
                choice: "since",
                events: 12,
            },
            Without {
                approximate: false,
                choice: "kind",
                events: 3,
            },
        ],
        ..all_events()
    }
}

/// `events --count --by kind`
fn counted_events() -> Events {
    Events {
        asked: Asked(vec![
            ("author", hex("Marta Quill")),
            ("count", "kind".into()),
        ]),
        events: list(18_204, vec![]),
        counted: Some(kinds(&[(7, 8_102), (1, 5_889)], (21, 4_213), 18_204)),
        ..all_events()
    }
}

pub(crate) fn states() -> Vec<super::Made> {
    let pubkey = |name, answer: Pubkey| super::made(name, &answer, page);
    let events = |name, answer: Events| super::made(name, &answer, events::page);
    vec![
        pubkey("pubkey", many()),
        pubkey("pubkey-few", few()),
        pubkey("pubkey-no-data", plain("Oren Vale")),
        super::made("pubkeys", &all_pubkeys(), pubkeys::page),
        super::made("pubkeys-uncounted", &uncounted_pubkeys(), pubkeys::page),
        super::made("pubkeys-unranked", &unranked_pubkeys(), pubkeys::page),
        events("events", all_events()),
        events("events-none", no_events()),
        events(
            "events-not-kept",
            Events {
                not_kept: NotKept {
                    kinds: vec![9_802],
                    before: Some(1_790_812_800),
                },
                ..no_events()
            },
        ),
        events("events-counted", counted_events()),
    ]
}
