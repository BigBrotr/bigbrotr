//! A relay in each state of the drawing, and the list of all.

use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::relay::*;
use bigbrotr_pages::relays::{Relays, Row, Terms};
use bigbrotr_pages::say::Unit;
use bigbrotr_pages::shape::*;
use bigbrotr_pages::things::{Names, RelayState};

use super::world::*;

/// Nothing is known of it but its address and its last check.
fn plain(name: &str, state: RelayState) -> Relay {
    Relay {
        as_of: NOW,
        url: url(name),
        now: now(state),
        checked_at: Some(NOW - 40),
        words: None,
        excluded_since: None,
        known_since: 1_677_715_200,
        found_in: Some("a relay list"),
        nearly_the_same: vec![],
        names: Names::new(),
        stated: None,
        no_document: Some(match state {
            RelayState::Refuses => NoDocument::Refused,
            _ => NoDocument::NotReadYet,
        }),
        found: Found::default(),
        other_addresses: vec![],
        host: None,
        network: "clearnet",
        days: vec![],
        answered: None,
        opened_in_ms: None,
        in_relay_lists: Some(18),
        events: None,
        over_time: None,
        kinds: None,
        copies: None,
        no_longer_found: None,
        pubkeys: None,
        in_common: None,
        asked: Asked::default(),
        checks: None,
        read_back: None,
        versions: None,
        how_we_read: None,
        signed: None,
    }
}

pub(crate) fn how(live: bool) -> HowWeRead {
    HowWeRead {
        user_agent: "bigbrotr/0.5.0 (+https://lowmarsh.example/guide; mailto:ops@lowmarsh.example)"
            .into(),
        contact: Some("ops@lowmarsh.example".into()),
        connections_open: live.into(),
        new_connections_an_hour: 12,
        live,
        negentropy: live,
        check_every_ms: 7_200_000,
        waits_until: None,
        waits_for: None,
    }
}

/// An event of this installation with these facts.
pub(crate) fn signed(kind: u16, tags: &[&[&str]]) -> Signed {
    let mut event = super::plain("Lowmarsh", kind, NOW - 2_760, "").event;
    event.tags = super::tags(tags);
    Signed {
        event,
        relay: "wss://lowmarsh.example/relay".into(),
    }
}

pub(crate) fn many() -> Relay {
    let of = |n: u64| Value::from(n);
    let common = |name: &str, both: u64, here: f64, there: f64| {
        (
            Thing::Relay(url(name)),
            vec![of(both), here.into(), there.into()],
        )
    };
    let share = |key, name| Count::share(key, name);
    let field = (0..2_585).map(|i| match (i * 7_919) % 2_585 {
        0..5 => Common::OverHalf,
        5..36 => Common::TenToFifty,
        36..1_143 => Common::Less,
        _ => Common::NotChecked,
    });
    let check = |ago: u64, ms: u64| Check {
        at: NOW - ago,
        r#type: if ago < DAY { "live" } else { "check" },
        now: RelayState::Online,
        words: None,
        opened_in_ms: Some(ms),
        first_event_in_ms: Some(ms / 2),
        steps: Some(Steps {
            name_ms: 4,
            connection_ms: 31,
            tls_ms: 40,
            upgrade_ms: ms - 75,
        }),
    };
    Relay {
        names: names(),
        stated: Some(Stated {
            name: Some("Tidewater".into()),
            description: Some("A quiet relay on the river. Two of us keep it since 2023.".into()),
            pubkey: Some(hex("Oren Vale")),
            contact: Some("mailto:river@tidewater.example".into()),
            writes: Some("open".into()),
            payment_required: Some(false),
            auth_required: Some(false),
            max_message_length: Some(65_536),
            max_limit: Some(500),
            reactions_kept_days: Some(90),
            nips: vec![1, 9, 11, 40, 50, 77],
            software: Some("lantern 1.4.2".into()),
            seen_at: NOW - 3_600,
            ..Stated::default()
        }),
        no_document: None,
        found: Found {
            auth_asked: Some(false),
            largest_event: Some(64_911),
            most_in_one_answer: Some(500),
            oldest_reaction_days: Some(214),
            deletions_asked: Some(100),
            deletions_done: Some(96),
            not_valid: Some(words(
                EVENTS,
                &[("wrong signature", 400), ("wrong id", 12)],
                412,
            )),
            vanish_asked: Some(31),
            vanish_done: Some(8),
            encrypted_direct_messages: Some(41_204),
            ids_listed: Some(136_790),
            ids_not_given: Some(75),
            negentropy: Some(720),
            searches: Some(2),
            searches_with_events: Some(0),
            certificate: Some(Certificate {
                verify: "ok".into(),
                until: Some(NOW + 61 * DAY),
                issuer: Some("Larkfield CA".into()),
                seen_at: NOW - 3_600,
            }),
            ..Found::default()
        },
        other_addresses: vec![OtherAddress {
            url: "wss://tidewater.example/inbox".into(),
            since: NOW - 19 * DAY,
        }],
        host: Some(Host {
            company: Some("Larkfield Hosting".into()),
            as_number: Some(64_501),
            country: Some("FI".into()),
            behind: None,
            seen_at: NOW - 3_600,
        }),
        days: days(&[48], &[87]),
        answered: Some(0.989),
        opened_in_ms: Some(112),
        in_relay_lists: Some(41_208),
        events: Some(Events {
            total: 4_812_330,
            place: Some((54, 1_812)),
            last_at: Some(NOW - 2),
            on_no_other_relay: Some(312_870),
            no_longer_found: Some(1_204),
            found_again: Some(12),
            delay_s: Some(0.8),
            delay_of_all_s: Some(1.2),
            first: Some(0.341),
            on_other_relays: Some(field.collect()),
        }),
        over_time: Some(OverTime {
            read_from: None,
            ..months(vec![
                course(EVENTS, 104_220.0, 101_180.0, 26),
                course(PUBKEYS, 18_402.0, 18_240.0, 26),
                course(ON_NO_OTHER, 6_120.0, 6_232.0, 26),
                course(NO_LONGER_FOUND, 1_204.0, 1_085.0, 54),
                course(share("online", "Online"), 0.991, 0.967, 26),
                course(DELAY, 0.8, 0.8, 54),
            ])
        }),
        kinds: Some(Counts {
            total: Some(212),
            ..kinds(
                &[
                    (1, 2_208_859),
                    (7, 1_154_959),
                    (6, 404_236),
                    (30023, 298_364),
                    (9735, 197_306),
                ],
                (207, 548_606),
                4_812_330,
            )
        }),
        copies: Some(steps(
            EVENTS,
            Unit::Count,
            &[
                (0, 0, 312_870),
                (1, 1, 418_450),
                (2, 4, 1_088_869),
                (5, 19, 1_894_273),
                (20, 99, 989_881),
                (100, u64::MAX, 107_987),
            ],
            4_812_330,
        )),
        no_longer_found: Some(words(
            COPIES,
            &[
                ("newer version", 702),
                ("deletion requested", 243),
                ("older than all that the relay has", 121),
                ("expired", 88),
            ],
            1_204,
        )),
        pubkeys: Some(Counts {
            total: Some(88_104),
            ..pubkeys(
                EVENTS,
                &[
                    ("Matthis Orrin", 44_018),
                    ("Amina Croft", 37_560),
                    ("Teodor Lisk", 20_102),
                ],
                (88_101, 4_710_650),
                4_812_330,
            )
        }),
        in_common: Some(Counts::first(
            vec![
                Count::new("in_both", "In both"),
                share("share_of_this", "Of this relay"),
                share("share_of_the_other", "Of the other"),
            ],
            vec![
                common("ninefold", 3_277_197, 0.681, 0.017),
                common("ravenfield", 2_935_521, 0.61, 0.061),
                common("longharbor", 2_776_714, 0.577, 0.013),
            ],
            311,
        )),
        checks: Some(list(
            84,
            vec![check(70, 112), check(7_390, 104), check(14_600, 4_100)],
        )),
        read_back: Some(ReadBack {
            to: Some(1_604_750_400),
            is_first_event: true,
            by_month: Some(months(vec![course(share("read", "Read"), 1.0, 1.0, 26)])),
            not_whole: vec![NotWhole {
                month: 1_793_491_200,
                share: 0.97,
                last_reading_at: Some(NOW - 41 * DAY),
                words: "the relay closed the connection".into(),
            }],
            live_since: Some(NOW - 25 * DAY),
            refused_at: None,
        }),
        versions: Some(list(
            9,
            vec![
                Change {
                    at: NOW - 59 * DAY,
                    field: "software".into(),
                    before: "lantern 1.3.9".into(),
                    after: "lantern 1.4.2".into(),
                },
                Change {
                    at: NOW - 139 * DAY,
                    field: "max_message_length".into(),
                    before: "32768".into(),
                    after: "65536".into(),
                },
            ],
        )),
        how_we_read: Some(how(true)),
        signed: Some(signed(
            30166,
            &[
                &["d", "wss://tidewater.example/"],
                &["n", "clearnet"],
                &["rtt-open", "112"],
                &["R", "!auth"],
            ],
        )),
        ..plain("tidewater", RelayState::Online)
    }
}

fn auth_required() -> Relay {
    Relay {
        stated: Some(Stated {
            name: Some("Ashyard".into()),
            writes: Some("payment required".into()),
            payment_required: Some(true),
            fees: Some("5,000 sats one time, for writes".into()),
            max_message_length: Some(131_072),
            nips: vec![1, 11, 42],
            software: Some("tidepool 0.9".into()),
            not_readable: vec!["limitation.max_limit: not a whole number".into()],
            seen_at: NOW - 3_600,
            ..Stated::default()
        }),
        no_document: None,
        found: Found {
            auth_asked: Some(true),
            ..Found::default()
        },
        days: days(&[], &[]),
        opened_in_ms: Some(88),
        how_we_read: Some(how(false)),
        signed: Some(signed(
            30166,
            &[&["d", "wss://ashyard.example/"], &["R", "auth"]],
        )),
        ..plain("ashyard", RelayState::AuthRequired)
    }
}

/// The first minutes of an installation: each relay stands, and ten at once are asked for what stays for days.
fn just_found() -> Relay {
    Relay {
        found: Found {
            auth_asked: Some(false),
            ..Found::default()
        },
        known_since: NOW - 240,
        found_in: Some("the list that BigBrotr begins with"),
        in_relay_lists: None,
        opened_in_ms: Some(95),
        versions: Some(list(0, vec![])),
        ..plain("larktower", RelayState::Online)
    }
}

fn refuses() -> Relay {
    Relay {
        words: Some("rate-limited: too many requests".into()),
        days: days(&[87, 88, 89], &[40, 41]),
        events: Some(Events {
            total: 19_663,
            place: None,
            last_at: Some(NOW - 3 * DAY),
            on_no_other_relay: Some(1_684),
            no_longer_found: None,
            found_again: None,
            delay_s: None,
            delay_of_all_s: None,
            first: None,
            on_other_relays: None,
        }),
        how_we_read: Some(HowWeRead {
            waits_until: Some(NOW + 3_600),
            waits_for: Some("rate-limited".into()),
            ..how(false)
        }),
        ..plain("hazelfield", RelayState::Refuses)
    }
}

fn never_answered() -> Relay {
    let check = |days: u64| Check {
        at: NOW - days * DAY,
        r#type: "check",
        now: RelayState::NoAnswer,
        words: Some("host name not found".into()),
        opened_in_ms: None,
        first_event_in_ms: None,
        steps: None,
    };
    let mut relay = plain("tidewatr", RelayState::NoAnswer);
    relay.now.since = None;
    relay.nearly_the_same = vec![url("tidewater")];
    relay.words = Some("host name not found".into());
    relay.checks = Some(list(212, vec![check(0), check(1), check(2)]));
    relay
}

fn excluded() -> Relay {
    Relay {
        excluded_since: Some(NOW - 47 * DAY),
        checked_at: None,
        ..plain("thistlegate", RelayState::NotChecked)
    }
}

fn row(name: &str, state: RelayState, events: u64, days: Vec<Option<bool>>) -> Row {
    let is_online = state == RelayState::Online;
    Row {
        relay: url(name),
        now: now(state),
        days,
        events: (events > 0).then_some(events),
        on_no_other_relay: (events > 0).then_some(0.068),
        delay_s: is_online.then_some(2.5),
        stated: is_online.then(|| Terms {
            writes: Some("open".into()),
            max_message_length: events.is_multiple_of(2).then_some(65_536),
            max_limit: Some(500),
            software: Some("moorhen".into()),
        }),
        no_document: match state {
            RelayState::Online => None,
            RelayState::Refuses => Some(NoDocument::Refused),
            _ => Some(NoDocument::NotReadYet),
        },
        country: Some("Finland".into()),
        in_relay_lists: (events > 0).then_some(events / 9_000),
    }
}

fn all_relays() -> Relays {
    let new = |name: &str, hours: u64, from| {
        (
            Thing::Relay(url(name)),
            vec![
                Value::At(NOW - hours * 3_600),
                Value::Thing(Thing::Word(from)),
            ],
        )
    };
    let rows = vec![
        row(
            "longharbor",
            RelayState::Online,
            214_300_110,
            days(&[], &[]),
        ),
        row(
            "ninefold",
            RelayState::Online,
            190_762_003,
            days(&[31], &[87]),
        ),
        row(
            "paperlantern",
            RelayState::NoAnswer,
            151_204_771,
            days(&[88, 89], &[87]),
        ),
        row(
            "hazelfield",
            RelayState::Refuses,
            19_663,
            days(&[86, 88, 89], &[87]),
        ),
        row("ashyard", RelayState::AuthRequired, 0, days(&[], &[])),
        row(
            "reednest",
            RelayState::NoAnswer,
            32_077_264,
            vec![Some(false); 90],
        ),
    ];
    Relays {
        as_of: NOW,
        asked: Asked::default(),
        known: 2_585,
        online: Some(1_297),
        relays: list(2_585, rows),
        not_known: 0,
        new: Some(Counts::first(
            vec![
                Count::new("online_since", "Online since"),
                Count::new("found_in", "Named in"),
            ],
            vec![
                new("ashquay22", 31, "a relay list"),
                new("larktower79", 59, "a short text note"),
            ],
            14,
        )),
        not_checked: Some(words(
            Count::new("addresses", "Addresses"),
            &[
                ("it answers, but not as a relay", 148),
                ("the connection closes with no answer", 52),
                ("the first try is to come", 33),
            ],
            235,
        )),
        only_listed: false,
    }
}

/// The settings list the relays: nobody asks the other addresses.
fn only_listed() -> Relays {
    Relays {
        not_checked: Some(words(
            Count::new("addresses", "Addresses"),
            &[("it was never tried", 722)],
            722,
        )),
        only_listed: true,
        ..all_relays()
    }
}

/// A filter that no relay has, and the two lists under it could not be read.
fn no_relay() -> Relays {
    Relays {
        asked: Asked(vec![
            ("now", "online".into()),
            ("country", "Atlantis".into()),
            ("kind", "1573".into()),
        ]),
        relays: list(0, vec![]),
        not_known: 212,
        new: None,
        not_checked: None,
        ..all_relays()
    }
}

pub(crate) fn states() -> Vec<super::Made> {
    let relay = |name, relay: Relay| super::made(name, &relay, bigbrotr_pages::relay::page);
    let relays = |name, relays: Relays| super::made(name, &relays, bigbrotr_pages::relays::page);
    vec![
        relay("relay", many()),
        relay("relay-auth-required", auth_required()),
        relay("relay-just-found", just_found()),
        relay("relay-refuses", refuses()),
        relay("relay-no-answer", never_answered()),
        relay("relay-excluded", excluded()),
        relays("relays", all_relays()),
        relays("relays-none", no_relay()),
        relays("relays-only-listed", only_listed()),
    ]
}
