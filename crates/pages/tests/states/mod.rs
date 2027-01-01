//! Each place in each state that the drawing has, filled by hand. Every name and number is invented. The event stands
//! here, each other place in a file of its own.
#![allow(dead_code)] // each file of tests takes what it needs

mod kinds;
mod others;
mod pubkey;
pub(crate) mod relay;
mod statistics;
mod world;

use std::collections::BTreeMap;

use bigbrotr_core::Digest;
use bigbrotr_core::Sha256;
use bigbrotr_pages::event::*;
use bigbrotr_pages::list::List;
use bigbrotr_pages::lists::{self, JsonSchema};
use bigbrotr_pages::page::Page;
use serde::Serialize;
use serde_json::Value;

/// 31 December 2026, 20:58:11 UTC.
pub(crate) const NOW: u64 = 1_798_750_691;
const DAY: u64 = 86_400;
const RELAYS: usize = 2_585;

/// 64 hex characters for a name.
pub(crate) fn hex(name: &str) -> String {
    Sha256::digest(name)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The first rows of a list of `total`.
fn first<T>(total: u64, rows: Vec<T>) -> Option<List<T>> {
    let shown = rows.len().to_string();
    let next = (total > u64::try_from(rows.len()).unwrap()).then_some(shown);
    Some(List {
        approximate: false,
        total: Some(total),
        first: 1,
        rows,
        next,
    })
}

fn whole<T>(rows: Vec<T>) -> Option<List<T>> {
    first(u64::try_from(rows.len()).unwrap(), rows)
}

fn url(name: &str) -> String {
    format!("wss://{name}.example")
}

fn ms(at: u64) -> i64 {
    i64::try_from(at * 1000).unwrap()
}

/// As many relays in each state as `numbers` says, the first states more often on the first relays.
fn places(numbers: &[(State, usize)]) -> Vec<State> {
    let looked: usize = numbers.iter().map(|(_, n)| n).sum();
    let mut left: Vec<(State, usize)> = numbers.to_vec();
    left.push((State::NotChecked, RELAYS - looked));
    let mut seed = 1_u64;
    let mut out = Vec::new();
    while out.len() < RELAYS {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let pull = |state: State| {
            if matches!(state, State::NotFound | State::NotChecked) {
                1
            } else {
                1 + 30 / (1 + out.len() / 60)
            }
        };
        let total: usize = left.iter().map(|(state, n)| n * pull(*state)).sum();
        let mut at = usize::try_from(seed >> 33).unwrap() % total;
        let chosen = left.iter().position(|(state, n)| {
            let weight = n * pull(*state);
            let hit = at < weight;
            at = at.saturating_sub(weight);
            hit
        });
        let chosen = &mut left[chosen.unwrap()];
        out.push(chosen.0);
        chosen.1 -= 1;
    }
    out
}

fn copy(relay: &str, state: State, first: u64, last: u64, in_relay_list: bool) -> OnRelay {
    let days = (0..47).map(|i| match (i, state) {
        (0 | 19, _) => None,
        (_, State::NoLongerFound) => Some(NOW - (46 - i) * DAY <= last),
        (_, _) if NOW - (46 - i) * DAY > last + DAY => None,
        _ => Some(true),
    });
    let live = Check {
        at_ms: ms(first) + 300,
        method: Method::Live,
        found: true,
    };
    let gone = Check {
        at_ms: ms(last + DAY),
        method: Method::Ids,
        found: false,
    };
    let checks = [Some(live), (state == State::NoLongerFound).then_some(gone)];
    OnRelay {
        relay: url(relay),
        state,
        first_seen_ms: Some(ms(first)),
        last_seen_ms: Some(ms(last)),
        days: Some(days.collect()),
        in_relay_list: Some(in_relay_list),
        versions: None,
        has_version_of: None,
        deletion_request_ms: None,
        older_than_all: Some(false),
        checks: checks.into_iter().flatten().collect(),
    }
}

/// An event that one relay sent and that nobody cited.
pub(crate) fn plain(name: &str, kind: u16, created_at: u64, content: &str) -> Event {
    let author = hex(name);
    let seen = |at_ms| {
        Some(Seen {
            relay: url("northnest"),
            at_ms,
        })
    };
    Event {
        as_of: NOW,
        size: 300 + u64::try_from(content.len()).unwrap(),
        characters: u64::try_from(content.chars().count()).ok(),
        content_removed: None,
        names: BTreeMap::from([(author.clone(), name.to_owned())]),
        event: Signed {
            id: hex(&format!("{name}{kind}{created_at}")),
            pubkey: author,
            created_at,
            kind,
            tags: vec![],
            content: Some(content.to_owned()),
            sig: hex(name) + &hex(content),
        },
        copies: Some(places(&[(State::Found, 1), (State::NotFound, 1_084)])),
        relays: whole(vec![copy(
            "northnest",
            State::Found,
            created_at + 1,
            NOW - 1_020,
            false,
        )]),
        first_seen: seen(ms(created_at) + 800),
        last_seen: seen(ms(NOW - 1_020)),
        relay_list: Some(RelayList {
            relays: 0,
            found_on: 0,
        }),
        deletion_requests: Some(vec![]),
        cited_by: Some(Citations {
            events: 0,
            pubkeys: 0,
            kinds: vec![],
            first_day: 0,
            days: vec![],
        }),
        thread: whole(vec![]),
        replies: Some(0),
        follows: None,
        versions: None,
        versions_since: None,
        growth: None,
        relays_with_lower_limit: Some(0),
    }
}

fn tags(tags: &[&[&str]]) -> Vec<Vec<String>> {
    tags.iter()
        .map(|tag| tag.iter().map(|part| (*part).to_owned()).collect())
        .collect()
}

fn reply(e: &mut Event, depth: usize, name: &str, created_at: u64, text: &str) -> Reply {
    e.names.insert(hex(name), name.to_owned());
    let event = Written {
        pubkey: hex(name),
        created_at,
        text: text.to_owned(),
    };
    Reply {
        depth,
        id: hex(text),
        event: Some(event),
    }
}

fn kinds(numbers: &[(u16, u64)]) -> Vec<KindCount> {
    numbers
        .iter()
        .map(|(kind, events)| KindCount {
            kind: *kind,
            events: *events,
        })
        .collect()
}

const NOTE: &str = "Took the early ferry to the island. The harbor was empty, only gulls and one person who mended a net. I will post the pictures when I am back on land.";

/// On many relays, with a thread and citations.
pub(crate) fn many() -> Event {
    let at = 1_794_647_560;
    let mut e = plain("Marta Quill", 1, at, NOTE);
    let parent = hex("Is anyone awake on the coast?");
    e.event.tags = tags(&[
        &["t", "ferry"],
        &["e", &parent, "", "root"],
        &["client", "Skiff"],
    ]);
    e.copies = Some(places(&[
        (State::Found, 214),
        (State::IdOnly, 12),
        (State::NoLongerFound, 4),
        (State::NotFound, 859),
    ]));
    e.relays = first(
        230,
        vec![
            copy("northnest", State::Found, at + 1, NOW - 1_020, true),
            copy("longharbor", State::Found, at + 1, NOW - 1_080, true),
            copy("tidewater", State::Found, at + 1, NOW - 1_020, true),
            copy("ninefold", State::Found, at + 2, NOW - 3_700, true),
            copy("cobaltmill", State::Found, at + 2, NOW - 1_200, false),
            copy("sagewatch", State::Found, at + 4, 1_796_234_520, false),
            copy(
                "opalmooring",
                State::NoLongerFound,
                at + 9,
                1_796_234_520,
                false,
            ),
            copy("marshmill", State::Found, at + 151_600, NOW - 90_000, false),
            copy(
                "cobaltorchard",
                State::IdOnly,
                at + 181_600,
                NOW - 90_000,
                false,
            ),
        ],
    );
    e.relay_list = Some(RelayList {
        relays: 4,
        found_on: 4,
    });
    e.cited_by = Some(Citations {
        events: 2_904,
        pubkeys: 2_204,
        kinds: kinds(&[(7, 2_402), (6, 388), (9735, 61), (1, 53)]),
        first_day: i64::try_from(at / DAY).unwrap(),
        days: (0..48)
            .map(|i| (i != 19).then(|| 1_900 / (1 + i * i) + 9 * (i % 3)))
            .collect(),
    });
    let mut posts = vec![
        reply(
            &mut e,
            0,
            "Jun Halloway",
            at - 1_358,
            "Is anyone awake on the coast?",
        ),
        reply(
            &mut e,
            1,
            "Marta Quill",
            at,
            "Took the early ferry to the island. …",
        ),
        reply(
            &mut e,
            2,
            "Petra Nyman",
            at + 440,
            "Say hello to the gulls.",
        ),
        reply(&mut e, 3, "Marta Quill", at + 1_100, "They say hello back."),
        reply(
            &mut e,
            2,
            "Kofi Lindqvist",
            at + 2_960,
            "Which island? I was there in spring.",
        ),
        Reply {
            depth: 2,
            id: hex("lost"),
            event: None,
        },
        reply(
            &mut e,
            3,
            "Edda Morrow",
            at + 81_080,
            "Waiting for the pictures.",
        ),
    ];
    posts[1].id.clone_from(&e.event.id);
    e.thread = first(42, posts);
    e.replies = Some(41);
    e
}

pub(crate) fn few() -> Event {
    let at = 1_794_646_202;
    let mut e = plain("Jun Halloway", 1, at, "Is anyone awake on the coast?");
    e.copies = Some(places(&[
        (State::Found, 3),
        (State::IdOnly, 1),
        (State::NoLongerFound, 1),
        (State::NotFound, 1_080),
    ]));
    e.relays = whole(vec![
        copy("velvetmill", State::Found, at + 1, NOW - 1_020, true),
        copy("ashbridge", State::Found, at + 3, NOW - 7_300, true),
        copy("sagewatch", State::Found, at + 12, 1_796_234_520, true),
        copy(
            "cobaltorchard",
            State::IdOnly,
            at + 183_000,
            NOW - 90_000,
            false,
        ),
        copy(
            "amberridge",
            State::NoLongerFound,
            at + 235_498,
            1_796_839_320,
            false,
        ),
    ]);
    e.relay_list = Some(RelayList {
        relays: 4,
        found_on: 3,
    });
    e.cited_by = Some(Citations {
        events: 2,
        pubkeys: 2,
        kinds: kinds(&[(1, 1), (7, 1)]),
        first_day: 0,
        days: vec![],
    });
    let mut posts = vec![
        reply(
            &mut e,
            0,
            "Jun Halloway",
            at,
            "Is anyone awake on the coast?",
        ),
        reply(
            &mut e,
            1,
            "Marta Quill",
            at + 1_358,
            "Took the early ferry to the island. …",
        ),
    ];
    posts[0].id.clone_from(&e.event.id);
    e.thread = whole(posts);
    e.replies = Some(1);
    e
}

/// A follow list of 4,341 pubkeys, on relays with several versions.
pub(crate) fn list() -> Event {
    let at = 1_798_670_829;
    let mut e = plain("Oren Vale", 3, at, "");
    let people = [
        "Sunniva Dahl",
        "Ilario Penn",
        "Teodor Lisk",
        "Amina Croft",
        "",
        "Petra Nyman",
        "Caspian Roe",
        "Wilhelmina Oduya",
    ];
    let keys: Vec<String> = (0..4_341)
        .map(|i| {
            hex(people
                .get(i)
                .filter(|n| !n.is_empty())
                .map_or(&format!("{i}"), |n| n))
        })
        .collect();
    e.event.tags = keys
        .iter()
        .map(|key| vec!["p".to_owned(), key.clone()])
        .collect();
    e.names.extend(
        people
            .iter()
            .filter(|name| !name.is_empty())
            .map(|name| (hex(name), (*name).to_owned())),
    );
    e.size = 421_888;
    let follow = |(i, key): (u64, &String)| Follow {
        pubkey: key.clone(),
        relay: (i % 3 != 1).then(|| url("northwatch")),
        last_event: (i != 6).then(|| NOW - 1 - i * i * i * 900),
        follows_back: (i != 7).then_some(i != 2),
    };
    e.follows = first(4_341, (0..).zip(&keys[..50]).map(follow).collect());
    let states = [
        (State::Found, 220),
        (State::OlderVersion, 155),
        (State::NoLongerFound, 29),
        (State::NotFound, 689),
    ];
    e.copies = Some(places(&states));
    let mut old = copy(
        "amberridge",
        State::OlderVersion,
        1_710_201_600,
        NOW - 55_000,
        false,
    );
    old.has_version_of = Some(1_710_201_600);
    e.relays = whole(vec![
        copy("longharbor", State::Found, at + 1, NOW - 720, true),
        copy("ninefold", State::Found, at + 1, NOW - 2_400, true),
        old,
    ]);
    e.relay_list = Some(RelayList {
        relays: 9,
        found_on: 9,
    });
    let version = |(i, tags): (u64, u64)| Version {
        id: if i == 0 {
            e.event.id.clone()
        } else {
            hex(&format!("v{i}"))
        },
        created_at: at - i * 2 * DAY,
        found_on: Some(220 / (1 + i * i)),
        characters: Some(0),
        tags,
    };
    let newest = (0..)
        .zip([4_341, 4_329, 4_330, 4_310])
        .map(version)
        .collect();
    e.versions = first(812, newest);
    e.versions_since = Some(1_673_395_200);
    let months = || (0..48_u64).map(|i| (i, i != 41));
    let counts = |of: fn(u64) -> u64| {
        months()
            .map(|(i, is_known)| is_known.then_some(of(i)))
            .collect()
    };
    e.growth = Some(Growth {
        first_day: 19_358,
        new_versions: counts(|i| 4 + i * 7 % 29),
        tags: counts(|i| 420 + i * 84),
        new_versions_30_days: 31,
        new_versions_30_days_before: 27,
        tags_30_days_ago: Some(4_283),
    });
    e.relays_with_lower_limit = Some(71);
    for (copy, versions) in e
        .relays
        .iter_mut()
        .flat_map(|list| &mut list.rows)
        .zip([806, 790, 188])
    {
        copy.versions = Some(versions);
        copy.days = None;
        copy.checks.clear();
    }
    e.event
        .tags
        .extend(tags(&[&["t", "boats"], &["client", "Skiff"]]));
    e
}

const ARTICLE: [&str; 2] = [
    "The lamp was first lit in the autumn of a bad year. Three boats had met the rocks in one week, and the village had enough of it. Nobody asked the state for money. Each house gave a day of work and a barrel of oil.",
    "The first keeper left a book. It has one line for each night: the wind, the hour of the lamp, and what passed. For forty years there is no night without a line. On one page stands only: “Fog. I rang the bell until morning.”",
];

pub(crate) fn long() -> Event {
    let at = 1_798_567_391;
    let article = ARTICLE.repeat(40).join("\n\n");
    let mut e = plain("Teodor Lisk", 30023, at, &article);
    e.event.tags = tags(&[
        &["d", "lighthouse-history"],
        &["title", "A short history of the lighthouse"],
        &["t", "history"],
        &["t", "harbor"],
        &["published_at", "1772446500"],
        &["summary", "A book with one line for each night"],
    ]);
    e.copies = Some(places(&[
        (State::Found, 61),
        (State::OlderVersion, 12),
        (State::NewerVersion, 4),
        (State::NotFound, 1_020),
    ]));
    e.relays = whole(vec![
        copy("tidewater", State::Found, at + 2, NOW - 2_200, true),
        copy("longharbor", State::Found, at + 2, NOW - 2_200, true),
    ]);
    e.relay_list = Some(RelayList {
        relays: 5,
        found_on: 5,
    });
    e.cited_by = Some(Citations {
        events: 212,
        pubkeys: 188,
        kinds: kinds(&[(7, 190), (6, 22)]),
        first_day: 20_816,
        days: vec![Some(90), Some(82), Some(40)],
    });
    let version = |id: String, created_at, found_on, characters| Version {
        id,
        created_at,
        found_on: Some(found_on),
        characters,
        tags: 6,
    };
    e.versions = whole(vec![
        version(e.event.id.clone(), at, 61, e.characters),
        version(hex("v2"), 1_793_689_920, 9, e.characters.map(|n| n + 88)),
        version(hex("v1"), 1_772_446_500, 0, Some(11_085)),
    ]);
    e.versions_since = Some(1_772_446_500);
    e
}

pub(crate) fn encrypted() -> Event {
    let at = NOW - 7;
    let mut e = plain(
        "Amina Croft",
        4,
        at,
        "AgKx9v0S3dT7mQ1uVn5Zk8rPq2Lw0yHc6BtXeJ4sGfAiDoNzR7Mj3UhKpW9vYb2Tq5Xn0Ls8GdFe4RcMi6JaVwOy1Hu7Bz?iv=Qm81xLzP7v0cRt5YbN2kWg==",
    );
    e.names.insert(hex("Oren Vale"), "Oren Vale".to_owned());
    e.event.tags = tags(&[&["p", &hex("Oren Vale")]]);
    e.copies = Some(places(&[(State::Found, 3), (State::NotFound, 211)]));
    let mut relays = vec![
        copy("longharbor", State::Found, at + 1, NOW, true),
        copy("ninefold", State::Found, at + 1, NOW, true),
        copy("tidewater", State::Found, at + 3, NOW, false),
    ];
    relays.iter_mut().for_each(|copy| copy.days = None);
    e.relays = whole(relays);
    e.last_seen = Some(Seen {
        relay: url("tidewater"),
        at_ms: ms(NOW),
    });
    e.relay_list = Some(RelayList {
        relays: 3,
        found_on: 2,
    });
    e
}

pub(crate) fn without_text() -> Event {
    let at = 1_715_444_429;
    let mut e = plain("Yara Sundell", 1, at, "");
    e.event.content = None;
    e.characters = Some(212);
    e.content_removed = Some(Removed {
        at: 1_778_457_600,
        kept_days: 730,
    });
    e.event.tags = tags(&[&["t", "tide"], &["client", "Skiff"]]);
    e.copies = Some(places(&[
        (State::Found, 38),
        (State::NoLongerFound, 6),
        (State::NotFound, 1_042),
    ]));
    e.relays = whole(vec![
        copy("longharbor", State::Found, at + 1, NOW - 7_300, true),
        copy(
            "ashbridge",
            State::NoLongerFound,
            at + 6,
            1_796_839_320,
            false,
        ),
    ]);
    e.cited_by = Some(Citations {
        events: 17,
        pubkeys: 14,
        kinds: kinds(&[(7, 11), (1, 4), (6, 2)]),
        first_day: 0,
        days: vec![],
    });
    e
}

pub(crate) fn deletion() -> Event {
    let at = 1_795_203_068;
    let mut e = plain(
        "Bastian Kroll",
        1,
        at,
        "Low water at the old quay, eleven boats on their side.",
    );
    e.deletion_requests = Some(vec![Request {
        id: hex("request"),
        created_at: 1_796_234_580,
        reason: "wrong picture".to_owned(),
        found_on: 11,
    }]);
    e.copies = Some(places(&[
        (State::Found, 1),
        (State::NoLongerFound, 4),
        (State::NotFound, 1_079),
    ]));
    let gone = |relay, last, request: Option<u64>| OnRelay {
        deletion_request_ms: request.map(ms),
        older_than_all: Some(request.is_none()),
        ..copy(relay, State::NoLongerFound, at + 2, last, false)
    };
    let mut relays = vec![
        OnRelay {
            state: State::Found,
            ..gone("opalmooring", NOW - 2_760, Some(1_796_234_640))
        },
        gone("cobaltmill", 1_797_678_840, None),
        gone("cobaltorchard", 1_796_263_200, Some(1_796_262_000)),
        gone("velvetmill", 1_796_234_520, Some(1_796_234_580)),
        gone("ashbridge", 1_796_233_800, Some(1_796_234_700)),
    ];
    relays.iter_mut().for_each(|copy| copy.days = None);
    e.relays = whole(relays);
    e
}

/// On no relay any more; its own end has passed.
pub(crate) fn nowhere() -> Event {
    let at = 1_791_562_831;
    let mut e = plain(
        "Rafe Tamsin",
        1,
        at,
        "Net mending in the shed on Saturday, coffee from nine. Bring gloves.",
    );
    e.event.tags = tags(&[&["expiration", "1791633600"]]);
    e.copies = Some(places(&[
        (State::NoLongerFound, 3),
        (State::NotFound, 1_081),
    ]));
    let gone = |relay, last| OnRelay {
        days: None,
        ..copy(relay, State::NoLongerFound, at + 1, last, false)
    };
    e.relays = whole(vec![
        gone("velvetmill", 1_791_633_120),
        gone("ashbridge", 1_791_624_660),
        gone("reedquay", 1_791_584_100),
    ]);
    e.last_seen = Some(Seen {
        relay: url("velvetmill"),
        at_ms: ms(1_791_633_120),
    });
    e
}

/// A kind that no NIP names, of a pubkey without a name.
pub(crate) fn unnamed() -> Event {
    let mut e = plain(
        "",
        37001,
        NOW - 50,
        r#"{"v":2,"cells":[[14,3],[14,4]],"turn":"b"}"#,
    );
    e.event.tags = tags(&[&["d", "table-4"], &["p", &hex("x8")], &["zz", "0,14,3"]]);
    e.copies = Some(places(&[(State::Found, 2)]));
    e.relays = whole(vec![
        copy("reedquay", State::Found, NOW - 49, NOW, false),
        copy("meadowford", State::Found, NOW - 41, NOW, false),
    ]);
    let version = Version {
        id: e.event.id.clone(),
        created_at: e.event.created_at,
        found_on: Some(2),
        characters: e.characters,
        tags: 3,
    };
    e.versions = whole(vec![version]);
    e.versions_since = Some(e.event.created_at);
    e
}

/// Nothing but the event itself could be read.
pub(crate) fn without_data() -> Event {
    Event {
        copies: None,
        relays: None,
        first_seen: None,
        last_seen: None,
        relay_list: None,
        deletion_requests: None,
        cited_by: None,
        thread: None,
        replies: None,
        ..plain("Marta Quill", 1, 1_794_647_560, NOTE)
    }
}

/// What a stranger can send to break a page or a terminal.
pub(crate) const HOSTILE: &str = "</p><script>alert(1)</script> & \" ' \u{202e}gpj.exe\u{2066} \u{1b}[31m\u{1b}]0;t\u{7}\u{0}\u{9b}1m שלום مرحبا 山の上";

pub(crate) fn hostile() -> Event {
    let mut e = many();
    let text = || HOSTILE.to_owned();
    for name in e.names.values_mut() {
        *name = text();
    }
    e.event.content = Some(HOSTILE.repeat(1_000));
    e.event.tags = vec![
        vec![text(), text()],
        vec!["t".to_owned(), text()],
        vec!["client".to_owned(), text()],
        vec![],
    ];
    for copy in e.relays.iter_mut().flat_map(|list| &mut list.rows) {
        copy.relay = format!("wss://{HOSTILE}");
    }
    e.deletion_requests = Some(vec![Request {
        id: text(),
        created_at: u64::MAX,
        reason: text(),
        found_on: 1,
    }]);
    e
}

pub(crate) fn all() -> Vec<(&'static str, Event)> {
    let mut all = vec![
        ("event", many()),
        ("event-few", few()),
        ("event-list", list()),
        ("event-long", long()),
        ("event-encrypted", encrypted()),
        ("event-no-text", without_text()),
        ("event-deletion", deletion()),
        ("event-nowhere", nowhere()),
        ("event-unnamed", unnamed()),
        ("event-no-data", without_data()),
        ("event-hostile", hostile()),
    ];
    for list in all
        .iter_mut()
        .filter_map(|(_, event)| Some((event.relays.as_ref()?.rows.clone(), event)))
    {
        let (mut rows, event) = list;
        rows.retain(|copy| !matches!(copy.state, State::OlderVersion | State::NewerVersion));
        let seen = |copy: &OnRelay, at_ms| Seen {
            relay: copy.relay.clone(),
            at_ms,
        };
        let first = rows
            .iter()
            .filter_map(|copy| Some(seen(copy, copy.first_seen_ms? - 200)));
        event.first_seen = first.min_by_key(|seen| seen.at_ms);
        let last = rows
            .iter()
            .filter_map(|copy| Some(seen(copy, copy.last_seen_ms?)));
        event.last_seen = last.max_by_key(|seen| seen.at_ms);
    }
    all
}

/// A list of an answer as a file, by its name.
pub(crate) type File = Box<dyn Fn(&str) -> Option<String>>;

/// A place as it is printed.
pub(crate) struct Made {
    pub(crate) name: &'static str,
    pub(crate) page: Page,
    pub(crate) json: Value,
    pub(crate) file: File,
}

fn made<A: Serialize + JsonSchema>(name: &'static str, answer: &A, page: fn(&A) -> Page) -> Made {
    let json = serde_json::to_value(answer).unwrap();
    let whole = json.clone();
    Made {
        name,
        page: page(answer),
        json,
        file: Box::new(move |name| {
            let list = lists::find::<A>(name)?;
            Some(lists::file(&whole, &list, ',').unwrap())
        }),
    }
}

/// Every place in every state.
pub(crate) fn every_place() -> Vec<Made> {
    let events = all().into_iter();
    let events = events.map(|(name, event)| made(name, &event, bigbrotr_pages::event::page));
    let others = [
        relay::states(),
        pubkey::states(),
        kinds::states(),
        statistics::states(),
        others::states(),
    ];
    events.chain(others.into_iter().flatten()).collect()
}
