//! The counts, night after night, on made worlds: each result against a count of the whole record in plain Rust, written
//! from the question and not from the SQL.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::keep::Keep;
use bigbrotr_core::policy::STANDING;
use bigbrotr_core::time::Partition;
use bigbrotr_core::{EventId, Kind, PubKey};
use bigbrotr_jobs::stats::counts::{self, Count, Done, From, Limits, RESULTS};
use bigbrotr_jobs::stats::run::Job;
use bigbrotr_store::dedupe::fallback::Key;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::door::{self, What};
use bigbrotr_store::governor::Full;
use bigbrotr_store::partition::partition;
use bigbrotr_store::pg::rows::keep_rule;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::upkeep::Turn;
use futures_util::{StreamExt, stream};

/// Table and key, and the sums.
type Results = BTreeMap<(&'static str, String), Vec<i64>>;

const DAY: u64 = 86_400;
/// The first insert day, 2026-12-09.
const D: u16 = 20_796;
/// 2026-11-01 and 2026-12-01.
const NOVEMBER: u64 = 1_793_491_200;
const DECEMBER: u64 = 1_796_083_200;
/// The pseudo relay of a file: it is no relay.
const FILE: u32 = 8;
/// A slice has fewer rows than one hour of a large world; a sample has the events of an even number, and two relays with the same
/// events are mirrors, however few these are.
const LIMITS: Limits = Limits {
    slice: 100,
    whole: 16,
    sample: 2,
    mirror: 1,
};
/// What is known of each relay, from 1 on, and whether it is online.
const RELAYS: [(bool, &[(&str, &str)]); 7] = [
    (
        true,
        &[
            ("company", "One"),
            ("as_number", "64500"),
            ("country", "IT"),
            ("software", "strfry"),
            ("operator", KEY),
        ],
    ),
    (
        true,
        &[
            ("company", "One"),
            ("as_number", "64500"),
            ("country", "IT"),
            ("software", "strfry"),
        ],
    ),
    (true, &[("company", "Edge")]),
    (
        true,
        &[
            ("company", "Two"),
            ("as_number", "64501"),
            ("country", "DE"),
            ("software", "khatru"),
        ],
    ),
    (true, &[]),
    (
        false,
        &[
            ("company", "Two"),
            ("as_number", "64501"),
            ("country", "DE"),
        ],
    ),
    (false, &[]),
];
const KEY: &str = "6464646464646464646464646464646464646464646464646464646464646464";
/// The newest relay list of a pubkey: URLs, and what each is for. The URL 9 is of no relay that is known.
const LISTS: [(u8, &[(u32, &str)]); 3] = [
    (0, &[(1, ""), (2, "write"), (9, "")]),
    (1, &[(3, "read"), (1, "write")]),
    (2, &[(4, "read")]),
];

/// The world of each push.
const FIXED: u64 = 1;

/// Splitmix64: a world is its seed.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// True once in `n`.
    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }

    fn of<T: Copy>(&mut self, all: &[T]) -> T {
        all[usize::try_from(self.below(u64::try_from(all.len()).unwrap())).unwrap()]
    }
}

/// A row of `copy_changes`. `came` is the day when the row is written, `day` the one that it says: a key that is written
/// twice has two.
#[derive(Clone, Debug)]
struct Row {
    event: usize,
    url: u32,
    change: u16,
    method: &'static str,
    with_auth: bool,
    import: u16,
    day: u16,
}

#[derive(Clone, Debug, Default)]
struct Event {
    id: [u8; 32],
    created_at: u64,
    kind: u16,
    /// The place of its `pubkey` in the alphabet.
    pubkey: u8,
    tags: Vec<Vec<String>>,
    bytes: u32,
}

impl Event {
    fn part(&self) -> u32 {
        partition(Kind(self.kind), self.created_at)
    }
}

#[derive(Default)]
struct World {
    events: Vec<Event>,
    rows: Vec<Row>,
    /// URL, relay, version, and the day when it comes.
    map: Vec<(u32, u32, u32, u16)>,
    /// What a removal takes on the morning of a day.
    removals: Vec<(u16, Taken)>,
    /// The only event of the first day is gone before the first count.
    early: bool,
}

#[derive(Clone, Copy, Debug)]
enum Taken {
    Event(usize),
    Pubkey(u8),
    Import(u16),
    /// The rule keeps nothing older from now on: nobody can count it again, so what was counted of it stands.
    Older(u64),
}

impl Taken {
    fn takes(self, row: &Row, event_of: &Event) -> bool {
        match self {
            Taken::Event(event) => row.event == event,
            Taken::Pubkey(pubkey) => event_of.pubkey == pubkey,
            Taken::Import(import) => row.import == import,
            Taken::Older(_) => self.takes_event(event_of),
        }
    }

    fn takes_event(self, event: &Event) -> bool {
        match self {
            Taken::Older(floor) => {
                event.created_at < floor && !STANDING.contains(&Kind(event.kind))
            }
            _ => false,
        }
    }
}

/// The pubkey a, and the event of these bytes.
const ID: &str = "6161610061616100616161616161616161616161616161616161616161616100";
/// The request of a zap that the pubkey b paid.
const PAID: &str = r#"{"kind":9734,"pubkey":"6262620062626200626262626262626262626262626262626262626262626200","tags":[]}"#;

fn tag(dice: &mut Dice) -> Vec<String> {
    const OTHER: &str = "6262620062626200626262626262626262626262626262626262626262626200";
    const ANON: &str = r#"{"kind":9734,"pubkey":"6363630063636300636363636363636363636363636363636363636363636300","tags":[["anon"]]}"#;
    let tags: [&[&str]; 23] = [
        &["d", "x"],
        &["expiration", "1796860800"],
        &["expiration", "1900000000"],
        &["e", OTHER, "", "root"],
        &["e", OTHER],
        &["q", OTHER],
        &["bolt11", "lnbc210n1rest"],
        &["bolt11", "LNBC1M1REST"],
        &["bolt11", "lnbc1rest"],
        &["description", PAID],
        &["description", ANON],
        &["e", ID, "", "reply"],
        &["e", ID, "", "mention"],
        &["q", ID],
        &["p", ID, "Spam"],
        &["e", ID, "nudity"],
        &["t", "Cat"],
        &["t", "cat"],
        &["client", "one"],
        &["proxy", "https://a.example/1", "ActivityPub"],
        &["imeta", "m image/png", "url https://Files.example/a.png"],
        &["url", "https://files.example/b"],
        &["alone"],
    ];
    dice.of(&tags).iter().map(|&t| t.to_owned()).collect()
}

/// A pubkey: the letter of the place `n` in the alphabet, and a zero where a short form of it ends, for the engine drops zeros at the
/// end of bytes that become a text.
fn pubkey(n: u8) -> [u8; 32] {
    let mut pubkey = [b'a' + n; 32];
    (pubkey[3], pubkey[7], pubkey[31]) = (0, 0, 0);
    pubkey
}

/// Its first bytes as `says` has them.
fn letters(n: u8, bytes: usize) -> String {
    as_text(&pubkey(n)[..bytes])
}

fn as_text(bytes: &[u8]) -> String {
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    text.trim_end_matches('\0').to_owned()
}

/// floor(4 * log2(n))
fn step(n: i64) -> i64 {
    i64::from(i128::from(n).pow(4).ilog2())
}

/// The step of a delay, in milliseconds.
fn at_most(noticed: u64, created_at: u64) -> u32 {
    const STEPS: [u32; 27] = [
        100, 200, 300, 500, 700, 1_000, 1_500, 2_000, 3_000, 5_000, 7_000, 10_000, 15_000, 20_000,
        30_000, 60_000, 120_000, 300_000, 600_000, 1_200_000, 1_800_000, 3_600_000, 7_200_000,
        10_800_000, 21_600_000, 43_200_000, 86_400_000,
    ];
    let Some(late) = created_at
        .checked_mul(1_000)
        .and_then(|at| noticed.checked_sub(at))
    else {
        return 0;
    };
    let step = STEPS.into_iter().find(|step| late <= u64::from(*step));
    step.unwrap_or(u32::MAX)
}

impl Row {
    /// When it was noticed, in milliseconds: on its day, at about the hour of the event.
    fn noticed(&self, event: &Event) -> u64 {
        let n = (u64::from(self.url) * 37
            + u64::from(self.change) * 11
            + u64::try_from(self.event).unwrap() * 53)
            % 60;
        (u64::from(self.day) * DAY + event.created_at % DAY) * 1_000 + n * n * n
    }
}

/// A count: the day that it counted, its morning, and its month when it was one from nothing.
#[derive(Clone, Copy, Debug)]
struct Act {
    day: u16,
    morning: u16,
    month: Option<u32>,
}

impl Act {
    fn night(day: u16, morning: u16) -> Act {
        Act {
            day,
            morning,
            month: None,
        }
    }
}

fn size<T>(of: &BTreeSet<T>) -> i64 {
    i64::try_from(of.len()).unwrap()
}

fn bits(n: i64) -> u32 {
    64 - n.leading_zeros()
}

fn months_of(month: u32) -> u32 {
    month / 100 * 12 + month % 100
}

fn add_to(found: &mut Results, table: &'static str, key: String, sums: &[i64]) {
    let row = found
        .entry((table, key))
        .or_insert_with(|| vec![0; sums.len()]);
    row.iter_mut().zip(sums).for_each(|(sum, n)| *sum += n);
}

fn month_of(day: u16) -> u32 {
    Partition::of(u64::from(day) * DAY).value()
}

/// The last month that is over at the end of `day`.
fn full_month(day: u16) -> u32 {
    let next = month_of(day + 1);
    (0..)
        .map(|n| month_of(day - n))
        .find(|m| *m != next)
        .unwrap()
}

impl World {
    /// `events` events on relays that change for `days` days.
    fn new(dice: &mut Dice, events: u8, days: u16) -> World {
        let mut world = World::default();
        let now = u64::from(D) * DAY;
        for n in 0..events {
            let created_at = match dice.below(8) {
                0 => dice.of(&[0, 1_577_836_799, 1_577_836_800, 2_208_988_800, u64::MAX]),
                1..=3 => now - dice.below(60 * DAY),
                _ => now + dice.below(3) * 3_600,
            };
            let mut id = [0; 32];
            id[0] = n;
            id[1..9].copy_from_slice(&dice.next().to_le_bytes());
            if n % 5 == 0 {
                (id[3], id[7]) = (0, 0);
            }
            id[31] = if n % 10 == 0 { 0 } else { n };
            world.events.push(Event {
                id,
                created_at,
                kind: dice.of(&[
                    0, 1, 1, 1, 4, 5, 5, 6, 7, 7, 1_059, 1_984, 9_735, 9_735, 30_023,
                ]),
                pubkey: dice.of(&[0, 0, 1, 2, 3, 4, 5]),
                tags: (0..dice.below(5)).map(|_| tag(dice)).collect(),
                bytes: dice.of(&[0, 1, 2, 3, 4, 300]),
            });
            for _ in 0..dice.below(6) {
                world.copy(dice, usize::from(n), days);
            }
        }
        // Each world has a zap with all that one has.
        let zap = &mut world.events[0];
        (zap.kind, zap.created_at) = (9_735, now);
        let tags = [
            ["bolt11", "lnbc210n1rest"],
            ["description", PAID],
            ["p", ID],
        ];
        zap.tags = tags.map(|t| t.map(str::to_owned).to_vec()).to_vec();
        while !world.rows.iter().any(|r| r.event == 0 && r.url != FILE) {
            world.copy(dice, 0, days);
        }
        // A request to delete names events, its own and those of others.
        let ids: Vec<String> = world.events.iter().map(|e| hex::encode(e.id)).collect();
        for event in world.events.iter_mut().filter(|e| e.kind == 5) {
            let named = (0..12).map(|_| ids[usize::try_from(dice.below(40)).unwrap()].clone());
            event.tags.extend(named.map(|id| vec!["e".to_owned(), id]));
        }
        for version in 1..=dice.below(5) {
            let (url, relay) = (1 + dice.below(7), 1 + dice.below(7));
            let day = D + u16::try_from(version * 2 + dice.below(2)).unwrap();
            let [url, relay, version] = [url, relay, version].map(|n| u32::try_from(n).unwrap());
            world.map.push((url, relay, version, day));
        }
        for _ in 0..dice.below(4) {
            let taken = match dice.below(4) {
                0 => Taken::Import(1),
                3 => Taken::Pubkey(dice.of(&[0, 1, 2])),
                1 if dice.one_in(2) => Taken::Older(dice.of(&[1_577_836_800, NOVEMBER, DECEMBER])),
                _ => Taken::Event(usize::try_from(dice.below(events.into())).unwrap()),
            };
            let day = D + 2 + u16::try_from(dice.below(u64::from(days) - 3)).unwrap();
            world.removals.push((day, taken));
        }
        // Of the kinds that stay in an old month, the counts of events do not follow a removal there.
        if (world.removals.iter()).any(|(_, taken)| matches!(taken, Taken::Older(_))) {
            let World {
                events,
                rows,
                removals,
                ..
            } = &mut world;
            rows.retain(|r| r.import != 1 || events[r.event].kind != 0);
            let stays = |e: &Event| e.kind == 0;
            removals.retain(|(_, taken)| match taken {
                Taken::Event(n) => !stays(&events[*n]),
                Taken::Pubkey(of) => !events.iter().any(|e| e.pubkey == *of && stays(e)),
                _ => true,
            });
        }
        world.early = dice.one_in(2);
        if world.early {
            world.rows.iter_mut().for_each(|r| r.day = r.day.max(D + 1));
            let event = Event {
                id: [events; 32],
                created_at: now,
                kind: 1,
                ..Event::default()
            };
            world.rows.push(Row {
                event: world.events.len(),
                url: 1,
                change: 0,
                method: "live",
                with_auth: false,
                import: 0,
                day: D,
            });
            world
                .removals
                .push((D + 1, Taken::Event(world.events.len())));
            world.events.push(event);
        }
        world.removals.sort_by_key(|(day, _)| *day);
        world
    }

    /// An event on a URL: found, maybe not found later, and found again, as one installation or one import says it.
    fn copy(&mut self, dice: &mut Dice, event: usize, days: u16) {
        let import = if dice.one_in(4) {
            1 + u16::try_from(dice.below(2)).unwrap()
        } else {
            0
        };
        let url = if import > 0 && dice.one_in(2) {
            FILE
        } else {
            1 + u32::try_from(dice.below(7)).unwrap()
        };
        if self
            .rows
            .iter()
            .any(|r| (r.event, r.url, r.import) == (event, url, import))
        {
            return;
        }
        let mut day = D + u16::try_from(dice.below(u64::from(days))).unwrap();
        for change in 0..1 + dice.below(4) {
            if day >= D + days {
                break;
            }
            let row = Row {
                event,
                url,
                change: u16::try_from(change).unwrap(),
                method: if import > 0 {
                    "import"
                } else {
                    dice.of(&["live", "req", "neg"])
                },
                with_auth: import == 0 && dice.one_in(3),
                import,
                day,
            };
            // the same change, noticed in another way or written twice, maybe days later
            if import == 0 && dice.one_in(6) {
                let day = (day + u16::try_from(dice.below(4)).unwrap()).min(D + days - 1);
                let method = dice.of(&["live", "req", "neg"]);
                self.rows.push(Row {
                    day,
                    method,
                    ..row.clone()
                });
            }
            self.rows.push(row);
            day += u16::try_from(dice.below(4)).unwrap();
        }
    }

    /// The results over the rows up to the day, by the map and without what the removals took up to the morning, of the last
    /// night of `acts`. An event of a partition that went whole is as the last night before that saw it.
    fn results(&self, acts: &[Act]) -> Results {
        let mut found = self.of_record(acts);
        let mut add = |table, key: String, sums: &[i64]| add_to(&mut found, table, key, sums);
        self.cited(acts, &mut add);
        self.deletions(acts, &mut add);
        // What is said of a month is what its last count said, and no later one changes it.
        let mut months: BTreeMap<(bool, u32), usize> = BTreeMap::new();
        for (n, act) in acts.iter().enumerate() {
            months.insert((false, month_of(act.day)), n);
            months.insert((true, full_month(act.day)), n);
        }
        for ((is_full, month), n) in months {
            let then = self.of_record(&acts[..=n]);
            if is_full {
                self.of_full_month(acts[n], month, &then, &mut add);
            } else {
                self.of_recent(acts[n], month, &then, &mut add);
                self.lost(acts[n], month, &then, &mut add);
                self.lists(acts[n], month, &mut add);
            }
        }
        found
    }

    /// What is counted of each event once, and of the pubkeys.
    fn of_record(&self, acts: &[Act]) -> Results {
        let nights: Vec<(u16, u16)> = (acts.iter().filter(|a| a.month.is_none()))
            .map(|a| (a.day, a.morning))
            .collect();
        let nights = &nights[..];
        let mut found = Results::new();
        let mut add = |table, key: String, sums: &[i64]| add_to(&mut found, table, key, sums);
        for (n, event) in self.events.iter().enumerate() {
            let Some((day, morning)) = self.last_seen(event, nights) else {
                continue;
            };
            let relay_of = |url: u32| {
                let rows = self.map.iter().filter(|m| m.0 == url && m.3 <= morning);
                rows.max_by_key(|m| m.2).map_or(url, |m| m.1)
            };
            let rows: Vec<&Row> = self
                .rows
                .iter()
                .filter(|r| r.event == n && self.is_there(r, day, morning))
                .collect();
            let month = Partition::of(event.created_at).value();
            // the day of a time that a date cannot hold is the last one that it can
            let day = event.created_at.min(u64::from(u32::MAX)) / DAY;
            let versioned = [0, 30_023].contains(&event.kind);
            let relays: BTreeSet<u32> = rows.iter().map(|r| relay_of(r.url)).collect();
            // (relay, whether it still has it, whether it ever gave it with no auth)
            let relays: Vec<(u32, bool, bool)> = relays
                .into_iter()
                .map(|relay| {
                    let of: Vec<&&Row> = rows.iter().filter(|r| relay_of(r.url) == relay).collect();
                    let open = of
                        .iter()
                        .any(|r| !r.with_auth && ["live", "req"].contains(&r.method));
                    let own = of.iter().any(|r| r.import == 0);
                    let mut last: BTreeMap<(u32, u16), u16> = BTreeMap::new();
                    for r in of.iter().filter(|r| !own || r.import == 0) {
                        let change = last.entry((r.url, r.import)).or_default();
                        *change = r.change.max(*change);
                    }
                    (relay, last.values().any(|change| change % 2 == 0), open)
                })
                .collect();
            if relays.is_empty() {
                continue;
            }
            let mut own: Vec<(u64, u32, bool)> = (rows.iter().filter(|r| r.import == 0))
                .map(|r| (r.noticed(event), relay_of(r.url), r.method == "live"))
                .collect();
            own.sort_unstable();
            if own.first().is_some_and(|r| r.2) && event.kind != 1_059 {
                let mut firsts: Vec<(u64, u32)> = Vec::new();
                for (time, relay, _) in own.into_iter().filter(|r| r.2) {
                    if !firsts.iter().any(|f| f.1 == relay) {
                        firsts.push((time, relay));
                    }
                }
                for (nth, (time, relay)) in (1..).zip(firsts) {
                    let late = at_most(time, event.created_at);
                    if [1, 2, 5].contains(&nth) {
                        let key = format!("{month} {day} {} {nth} {late}", event.kind);
                        add("delay_day", key, &[1]);
                    }
                    if nth == 1 {
                        let key = format!("{month} {day} {relay} {late}");
                        add("first_relay_day", key, &[1]);
                    }
                }
            }
            let held = relays.iter().filter(|r| r.1).count();
            add(
                "copies_per_event",
                format!("{month} {} ever {}", event.kind, relays.len()),
                &[1],
            );
            add(
                "copies_per_event",
                format!("{month} {} now {held}", event.kind),
                &[1],
            );
            for (relay, held, _) in &relays {
                add(
                    "relay_day",
                    format!("{relay} {versioned} {month} {day}"),
                    &[1, i64::from(*held)],
                );
            }
            for (relay, held, open) in &relays {
                add(
                    "relay_kind_month",
                    format!("{relay} {month} {}", event.kind),
                    &[1, i64::from(*held), i64::from(*open)],
                );
            }
            for (n, (one, ..)) in relays.iter().enumerate() {
                for (other, ..) in &relays[n + 1..] {
                    add("events_in_common", format!("{month} {one} {other}"), &[1]);
                }
            }
            for (relay, ..) in &relays {
                add(
                    "relay_others_month",
                    format!("{relay} {month} {}", relays.len() - 1),
                    &[1],
                );
            }
        }
        self.of_events(nights, &mut add);
        found
    }

    /// What is counted from the events themselves, and from it of the pubkeys.
    fn of_events(&self, nights: &[(u16, u16)], add: &mut impl FnMut(&'static str, String, &[i64])) {
        let Some(&(_, now_morning)) = nights.last() else {
            return;
        };
        // what each pubkey signed: by month, day, kind
        let mut signed: BTreeMap<u8, BTreeMap<(u32, u16, u16), i64>> = BTreeMap::new();
        for (n, event) in self.events.iter().enumerate() {
            let month = Partition::of(event.created_at).value();
            let seconds = event.created_at.min(u64::from(u32::MAX));
            let day = u16::try_from(seconds / DAY).unwrap();
            let kind = event.kind;
            let Some((counted, morning)) = self.last_seen(event, nights) else {
                continue;
            };
            if !self.has_body(n, counted, morning) {
                continue;
            }
            let hour = seconds / 3_600 % 24;
            let bytes = i64::from(event.bytes);
            add(
                "kind_hour",
                format!("{month} {kind} {day} {hour}"),
                &[1, bytes],
            );
            let length = format!("{month} length {kind} {}", bits(bytes));
            add("facet_month", length, &[1]);
            let has = |name: &str, not: &str| {
                let is = |t: &&Vec<String>| t[0] == name && t.get(3).is_none_or(|m| m != not);
                event.tags.iter().any(|t| is(&t))
            };
            if kind == 1 {
                let is = match (has("e", "mention"), has("q", "")) {
                    (true, _) => "reply",
                    (_, true) => "quote",
                    _ => "note",
                };
                add("facet_month", format!("{month} note {kind} {is}"), &[1]);
            }
            let words: BTreeSet<&str> = (event.tags.iter())
                .filter_map(|t| match (t[0].as_str(), t.get(2).map(String::as_str)) {
                    ("p", _) => Some("spam"),
                    ("e", Some("nudity")) => Some("nudity"),
                    _ => None,
                })
                .collect();
            for word in words.iter().filter(|_| kind == 1_984) {
                add("facet_month", format!("{month} report {kind} {word}"), &[1]);
            }
            let mut tags: BTreeMap<&str, i64> = BTreeMap::new();
            for t in &event.tags {
                *tags.entry(&t[0]).or_default() += 1;
            }
            for (name, tags) in tags {
                add("tag_month", format!("{month} {name} {kind}"), &[1, tags]);
            }
            let of_tag = |name: &str| {
                let tag = event.tags.iter().find(|t| t[0] == name);
                tag.and_then(|t| t.get(1)).map_or("", String::as_str)
            };
            if kind == 9_735 {
                let (sats, step) = match of_tag("bolt11") {
                    "lnbc210n1rest" => (21, 21),
                    "LNBC1M1REST" => (100_000, 100_000),
                    _ => (0, 0),
                };
                let target = match (of_tag("e"), of_tag("a")) {
                    ("", "") => "pubkey",
                    ("", _) => "address",
                    _ => "event",
                };
                let service = letters(event.pubkey, 32);
                let sums = [1, sats * 1_000];
                add(
                    "zap_day",
                    format!("{month} {day} {service} {target} {step}"),
                    &sums,
                );
                if !of_tag("p").is_empty() {
                    let key = format!("{month} {} received", letters(0, 8));
                    add("zap_pubkey_month", key, &sums);
                }
                if of_tag("description").ends_with("[]}") {
                    let key = format!("{month} {} paid", letters(1, 8));
                    add("zap_pubkey_month", key, &sums);
                }
            }
            // A removed pubkey leaves the counts of pubkeys also where the others stand.
            let is_out = (self.removals.iter()).any(|(on, taken)| {
                matches!(taken, Taken::Pubkey(of) if *of == event.pubkey)
                    && (morning + 1..=now_morning).contains(on)
            });
            if kind != 1_059 && !is_out {
                let days = signed.entry(event.pubkey).or_default();
                *days.entry((month, day, kind)).or_default() += 1;
            }
        }
        for (pubkey, days) in signed {
            let name = letters(pubkey, 8);
            let mut volume: BTreeMap<(u32, i32), i64> = BTreeMap::new();
            for (&(month, day, kind), &events) in &days {
                add(
                    "pubkey_day",
                    format!("{month} {name} {day} {kind}"),
                    &[events],
                );
                for kind in [i32::from(kind), -1] {
                    *volume.entry((month, kind)).or_default() += events;
                }
            }
            for ((month, kind), n) in volume {
                add(
                    "pubkey_volume",
                    format!("{month} {kind} {}", step(n)),
                    &[1, n],
                );
            }
            let mut months: Vec<u32> = days.keys().map(|d| d.0).collect();
            months.sort_by_key(|m| (*m == 1, *m));
            months.dedup();
            let mut before = 0;
            for &month in &months {
                let next = months_of(month) == months_of(before) + 1;
                add(
                    "pubkey_cohort",
                    format!("{month} {} {next}", months[0]),
                    &[1],
                );
                before = month;
            }
            let (first, last) = (
                days.keys().map(|d| d.1).min().unwrap(),
                days.keys().map(|d| d.1).max().unwrap(),
            );
            let month = days.keys().find(|d| d.1 == last).unwrap().0;
            let life = bits(i64::from(last - first));
            let all = bits(days.values().sum());
            add("pubkey_life", format!("{month} {last} {life} {all}"), &[1]);
        }
    }

    /// The relays that have each event, which had them at all and not before the count `act`, by the rules of a copy.
    fn held(&self, event: usize, act: Act) -> Vec<u32> {
        let rows: Vec<&Row> = self.rows_of(event, act);
        let relays: BTreeSet<u32> = rows.iter().map(|r| self.relay_of(r.url, act)).collect();
        let has = |relay: &u32| {
            let of: Vec<&&Row> = (rows.iter())
                .filter(|r| self.relay_of(r.url, act) == *relay)
                .collect();
            let own = of.iter().any(|r| r.import == 0);
            let of = of.iter().filter(|r| !own || r.import == 0);
            let mut last: BTreeMap<(u32, u16), u16> = BTreeMap::new();
            for r in of {
                let change = last.entry((r.url, r.import)).or_default();
                *change = r.change.max(*change);
            }
            last.values().any(|change| change % 2 == 0)
        };
        relays.into_iter().filter(has).collect()
    }

    fn rows_of(&self, event: usize, act: Act) -> Vec<&Row> {
        let of = |r: &&Row| r.event == event && self.is_there(r, act.day, act.morning);
        self.rows.iter().filter(of).collect()
    }

    fn relay_of(&self, url: u32, act: Act) -> u32 {
        let rows = self.map.iter().filter(|m| m.0 == url && m.3 <= act.morning);
        rows.max_by_key(|m| m.2).map_or(url, |m| m.1)
    }

    /// The events of the sample, of the days that `is_of` takes, each with the relays that have it.
    fn sample(&self, act: Act, is_of: impl Fn(u64) -> bool) -> Vec<(usize, Vec<u32>)> {
        let one_in = usize::from(self.one_in(act));
        let events = (self.events.iter().enumerate()).filter(|(n, e)| {
            n % one_in == 0 && e.created_at / DAY <= u64::from(act.day) && is_of(e.created_at / DAY)
        });
        let all = events.map(|(n, _)| (n, self.held(n, act)));
        all.filter(|(_, relays)| !relays.is_empty()).collect()
    }

    /// Few events are counted all: those of the last full month and of the last 30 days.
    fn one_in(&self, act: Act) -> u8 {
        let is_of = |(n, e): &(usize, &Event)| {
            let day = u16::try_from(e.created_at / DAY).unwrap_or(u16::MAX);
            day <= act.day
                && (day > act.day - 30 || month_of(day) == full_month(act.day))
                && self.has_body(*n, act.day, act.morning)
        };
        let events = self.events.iter().enumerate().filter(is_of).count();
        match u64::try_from(events).unwrap() <= LIMITS.whole {
            true => 1,
            false => LIMITS.sample,
        }
    }

    /// What is counted of the 30 days up to the one of `act`.
    fn of_recent(
        &self,
        act: Act,
        month: u32,
        then: &Results,
        add: &mut impl FnMut(&'static str, String, &[i64]),
    ) {
        let is_recent = |day: u16| (act.day - 29..=act.day).contains(&day);
        let mut names: BTreeMap<String, (i64, BTreeSet<u8>, BTreeSet<String>)> = BTreeMap::new();
        let mut values: BTreeMap<(String, String), (i64, BTreeSet<u8>)> = BTreeMap::new();
        for (n, event) in self.events.iter().enumerate() {
            let day = u16::try_from(event.created_at.min(u64::from(u32::MAX)) / DAY).unwrap();
            if !self.has_body(n, act.day, act.morning) || !is_recent(day) {
                continue;
            }
            let of: BTreeSet<&String> = event.tags.iter().map(|t| &t[0]).collect();
            for name in of {
                let (events, ..) = names.entry(name.clone()).or_default();
                *events += 1;
            }
            let mut of = BTreeSet::new();
            for t in &event.tags {
                let value = t.get(1).cloned().unwrap_or_default();
                let (_, pubkeys, all) = names.entry(t[0].clone()).or_default();
                pubkeys.insert(event.pubkey);
                all.insert(value.clone());
                match t[0].as_str() {
                    "e" | "p" | "q" | "alone" => {}
                    "t" => _ = of.insert((t[0].clone(), "cat".to_owned())),
                    "proxy" => _ = of.insert((t[0].clone(), "activitypub".to_owned())),
                    _ => _ = of.insert((t[0].clone(), value.chars().take(64).collect())),
                }
                if ["imeta", "url"].contains(&t[0].as_str()) {
                    of.insert((String::new(), "files.example".to_owned()));
                }
            }
            for value in of {
                let (events, pubkeys) = values.entry(value).or_default();
                *events += 1;
                pubkeys.insert(event.pubkey);
            }
        }
        for (tag, (events, pubkeys, values)) in names {
            let sums = [events, size(&pubkeys), size(&values)];
            add("tag_30_days", format!("{month} {tag}"), &sums);
        }
        for ((tag, value), (events, pubkeys)) in values {
            let sums = [events, size(&pubkeys)];
            add("tag_value_30_days", format!("{month} {tag} {value}"), &sums);
        }
        // of each pubkey and kind, and of any kind
        let mut recent: BTreeMap<(&str, i32), i64> = BTreeMap::new();
        for ((_, key), events) in then.iter().filter(|((table, _), _)| *table == "pubkey_day") {
            let of: Vec<&str> = key.split(' ').collect();
            if is_recent(of[2].parse().unwrap()) {
                for kind in [of[3].parse().unwrap(), -1] {
                    *recent.entry((of[1], kind)).or_default() += events[0];
                }
            }
        }
        for ((_, kind), n) in recent {
            add(
                "pubkeys_30_days",
                format!("{month} {kind} {}", step(n)),
                &[1, n],
            );
        }
    }

    /// The copies that were lost in the 30 days up to the one of `act`, and why, and those that came back.
    fn lost(
        &self,
        act: Act,
        month: u32,
        then: &Results,
        add: &mut impl FnMut(&'static str, String, &[i64]),
    ) {
        let mut oldest: BTreeMap<u32, u64> = BTreeMap::new();
        for ((_, key), sums) in then.iter().filter(|((table, _), _)| *table == "relay_day") {
            let of: Vec<&str> = key.split(' ').collect();
            if sums[1] > 0 {
                let day: u64 = of[3].parse().unwrap();
                let old = oldest.entry(of[0].parse().unwrap()).or_insert(day);
                *old = day.min(*old);
            }
        }
        for (n, event) in self.events.iter().enumerate() {
            let rows: Vec<&Row> = (self.rows_of(n, act).into_iter())
                .filter(|r| r.import == 0)
                .collect();
            // by relay and URL: the last change, and the first day on which it was noticed
            let mut last: BTreeMap<u32, BTreeMap<u32, (u16, u16)>> = BTreeMap::new();
            for r in rows {
                let of = last.entry(self.relay_of(r.url, act)).or_default();
                let (change, day) = of.entry(r.url).or_insert((r.change, r.day));
                if r.change > *change || r.change == *change && r.day < *day {
                    (*change, *day) = (r.change, r.day);
                }
            }
            for (relay, urls) in last {
                let is_new = |(change, day): &(u16, u16)| *change > 0 && *day > act.day - 30;
                if !urls.values().any(is_new) {
                    continue;
                }
                let mut whys = vec!["any"];
                if urls.values().any(|(change, _)| change % 2 == 0) {
                    whys = vec!["found_again"];
                } else {
                    let newer = self.events.iter().any(|e| {
                        self.place_of(e).is_some()
                            && self.place_of(e) == self.place_of(event)
                            && (e.created_at, std::cmp::Reverse(e.id))
                                > (event.created_at, std::cmp::Reverse(event.id))
                    });
                    if newer {
                        whys.push("newer_version");
                    }
                    if self.is_asked(n, relay) {
                        whys.push("deletion_requested");
                    }
                    let expires = event.tags.iter().find(|t| t[0] == "expiration");
                    let expires = expires.map(|t| t[1].parse::<u64>().unwrap());
                    if expires.is_some_and(|at| at / DAY <= u64::from(act.day)) {
                        whys.push("expired");
                    }
                    let day = event.created_at.min(u64::from(u32::MAX)) / DAY;
                    if oldest.get(&relay).is_some_and(|old| day < *old) {
                        whys.push("older_than_the_relay");
                    }
                }
                for why in whys {
                    add(
                        "lost_30_days",
                        format!("{month} {relay} {} {why}", event.kind),
                        &[1],
                    );
                }
            }
        }
    }

    /// The kind, the pubkey and the d tag, of an event that has versions.
    fn place_of<'a>(&self, event: &'a Event) -> Option<(u16, u8, &'a str)> {
        let d = event.tags.iter().find(|t| t[0] == "d");
        match event.kind {
            0 => Some((0, event.pubkey, "")),
            30_023 => Some((30_023, event.pubkey, d.map_or("", |t| &t[1]))),
            _ => None,
        }
    }

    /// Whether its author asked the relay to delete it, as `known` says it in `deletion`.
    fn is_asked(&self, event: usize, relay: u32) -> bool {
        let of = &self.events[event];
        let now = u64::from(D) * DAY;
        event.is_multiple_of(5)
            || self.place_of(of) == Some((30_023, 0, "")) && of.created_at <= now
            || of.pubkey == 1 && of.created_at <= now
            || of.pubkey == 2 && of.created_at <= now && [1, 2].contains(&relay)
    }

    /// The follow lists and the relay lists, which are the same each day, and the events found on the relays of these.
    fn lists(&self, act: Act, month: u32, add: &mut impl FnMut(&'static str, String, &[i64])) {
        // one pubkey with three followers, and one with one
        add("pubkey_followers", format!("{month} 6"), &[1, 3]);
        add("pubkey_followers", format!("{month} 0"), &[1, 1]);
        let named = |urls: &[(u32, &str)]| -> BTreeMap<u32, bool> {
            let mut of = BTreeMap::new();
            for (url, what) in urls {
                let relay = if *url == 9 {
                    u32::MAX
                } else {
                    self.relay_of(*url, act)
                };
                *of.entry(relay).or_default() |= *what != "read";
            }
            of
        };
        for (_, urls) in LISTS {
            let relays = named(urls);
            let writes = i64::from(relays.values().any(|w| *w));
            add(
                "relay_lists",
                format!("{month} 0 {}", urls.len()),
                &[1, writes],
            );
            for (relay, writes) in relays {
                add(
                    "relay_lists",
                    format!("{month} {relay} 0"),
                    &[1, i64::from(writes)],
                );
            }
        }
        let recent = self.sample(act, |day| day > u64::from(act.day) - 30);
        let with_events: BTreeSet<u32> = recent.iter().flat_map(|(_, r)| r.clone()).collect();
        for (event, relays) in &recent {
            let pubkey = self.events[*event].pubkey;
            let Some((_, urls)) = LISTS.iter().find(|(of, _)| *of == pubkey) else {
                continue;
            };
            let to: Vec<u32> = (named(urls).into_iter())
                .filter(|(relay, writes)| *writes && with_events.contains(relay))
                .map(|(relay, _)| relay)
                .collect();
            for relay in &to {
                let found = i64::from(relays.contains(relay));
                add("events_on_lists", format!("{month} {relay}"), &[1, found]);
            }
            if !to.is_empty() {
                let found = i64::from(to.iter().any(|relay| relays.contains(relay)));
                add("events_on_lists", format!("{month} 0"), &[1, found]);
            }
        }
    }

    /// What is counted of the sets of relays of a full month.
    fn of_full_month(
        &self,
        act: Act,
        month: u32,
        then: &Results,
        add: &mut impl FnMut(&'static str, String, &[i64]),
    ) {
        let events = self.sample(act, |day| month_of(u16::try_from(day).unwrap()) == month);
        let known = |relay: u32| RELAYS[usize::try_from(relay).unwrap() - 1];
        for (_, relays) in &events {
            add("group_month", format!("{month}  "), &[1, 1]);
            let groups: BTreeSet<&(&str, &str)> = relays.iter().flat_map(|r| known(*r).1).collect();
            for group in groups {
                let alone = relays.iter().all(|r| known(*r).1.contains(group));
                let key = format!("{month} {} {}", group.0, group.1);
                add("group_month", key, &[1, i64::from(alone)]);
            }
        }

        // the relay that adds the most, as long as one adds
        let mut left: Vec<Vec<u32>> = events.iter().map(|(_, relays)| relays.clone()).collect();
        left.retain(|relays| relays.iter().any(|relay| known(*relay).0));
        let all = left.len();
        for place in 0.. {
            if (1..all).contains(&(left.len() * 1_000)) {
                let rest = i64::try_from(left.len()).unwrap();
                add("relays_for_most", format!("{month} {place} 0"), &[rest]);
                break;
            }
            let adds = |relay: u32| left.iter().filter(|relays| relays.contains(&relay)).count();
            let online = (1..=7).filter(|relay| known(*relay).0);
            let Some(best) = online.rev().max_by_key(|relay| adds(*relay)) else {
                break;
            };
            if adds(best) == 0 {
                break;
            }
            let n = i64::try_from(adds(best)).unwrap();
            add("relays_for_most", format!("{month} {place} {best}"), &[n]);
            left.retain(|relays| !relays.contains(&best));
        }

        // two relays are mirrors when each has, or had, 99 of 100 events of the other
        let mut has: BTreeMap<u32, i64> = BTreeMap::new();
        let mut pairs: Vec<(u32, u32, i64)> = Vec::new();
        for ((table, key), sums) in then {
            let of: Vec<&str> = key.split(' ').collect();
            let n = |at: usize| of[at].parse::<u32>().unwrap();
            match *table {
                "relay_kind_month" if n(1) == month => *has.entry(n(0)).or_default() += sums[0],
                "events_in_common" if n(0) == month => pairs.push((n(1), n(2), sums[0])),
                _ => {}
            }
        }
        let mut first: BTreeMap<u32, u32> = (1..=7).map(|relay| (relay, relay)).collect();
        for _ in 0..7 {
            for (one, other, n) in &pairs {
                if n * 100 >= 99 * has[one].max(has[other]) {
                    let least = first[one].min(first[other]);
                    first.extend([(*one, least), (*other, least)]);
                }
            }
        }
        for (_, relays) in &events {
            let apart: BTreeSet<u32> = relays.iter().map(|relay| first[relay]).collect();
            add("copies_apart", format!("{month} {}", apart.len()), &[1]);
        }
    }

    /// What was asked to be deleted on each relay, 30 days after it had the request: as the last count of that day saw it. A month
    /// from nothing counts the days of its own, and the one before it.
    fn deletions(&self, acts: &[Act], add: &mut impl FnMut(&'static str, String, &[i64])) {
        for (n, event) in self.events.iter().enumerate() {
            let month = Partition::of(event.created_at).value();
            let gone = (self.removals.iter()).find(|(_, taken)| taken.takes_event(event));
            for day in D..D + 30 {
                let has_it = |act: &&Act| {
                    gone.is_none_or(|(on, _)| act.morning < *on)
                        && match act.month {
                            None => act.day == day + 30,
                            Some(of) => {
                                act.day >= day + 30
                                    && (month_of(day) == of || month_of(day + 1) == of)
                            }
                        }
                };
                let Some(act) = acts.iter().rfind(has_it) else {
                    continue;
                };
                // the relays that had a request from this day on
                let id = hex::encode(event.id);
                let asks = |e: &Event| {
                    e.kind == 5
                        && e.pubkey == event.pubkey
                        && e.tags.iter().any(|t| t[0] == "e" && t[1] == id)
                };
                let mut asked: BTreeSet<u32> = BTreeSet::new();
                for (q, _) in self.events.iter().enumerate().filter(|(_, e)| asks(e)) {
                    let mut days: BTreeMap<u32, u16> = BTreeMap::new();
                    for r in self
                        .rows_of(q, *act)
                        .iter()
                        .filter(|r| (r.change, r.import) == (0, 0))
                    {
                        let first = days.entry(self.relay_of(r.url, *act)).or_insert(r.day);
                        *first = r.day.min(*first);
                    }
                    asked.extend(
                        days.into_iter()
                            .filter(|(_, on)| *on == day)
                            .map(|(r, _)| r),
                    );
                }
                let has_on = |relay: u32, on: u16| {
                    let mut last: BTreeMap<u32, u16> = BTreeMap::new();
                    let rows = self.rows_of(n, *act).into_iter();
                    for r in rows.filter(|r| r.import == 0 && r.day <= on) {
                        if self.relay_of(r.url, *act) == relay {
                            let change = last.entry(r.url).or_default();
                            *change = r.change.max(*change);
                        }
                    }
                    last.values().any(|change| change % 2 == 0)
                };
                for relay in asked.into_iter().filter(|relay| has_on(*relay, day)) {
                    let key = format!("{month} {day} {} {relay}", event.kind);
                    add(
                        "deletion_day",
                        key,
                        &[1, i64::from(has_on(relay, day + 30))],
                    );
                }
            }
        }
    }

    /// The cited events of each day, as the last count with that day in it saw them: a night has the last 30 days, a month from
    /// nothing its own. They are far fewer than 1,000 a day.
    fn cited(&self, acts: &[Act], add: &mut impl FnMut(&'static str, String, &[i64])) {
        // by month, day and event: who cited it, and how
        let mut cited: BTreeMap<(u32, u16, String), BTreeSet<(u8, usize)>> = BTreeMap::new();
        for (n, event) in self.events.iter().enumerate() {
            let month = Partition::of(event.created_at).value();
            let day = u16::try_from(event.created_at.min(u64::from(u32::MAX)) / DAY).unwrap();
            let has_it = |act: &&Act| match act.month {
                Some(of) => of == month,
                None => (act.day - 29..=act.day).contains(&day),
            };
            let gone = self
                .removals
                .iter()
                .find(|(_, taken)| taken.takes_event(event));
            let before_it = |act: &&Act| gone.is_none_or(|(on, _)| act.morning < *on);
            let mut of_day = acts.iter().filter(has_it).filter(before_it);
            if !(of_day.next_back()).is_some_and(|act| self.has_body(n, act.day, act.morning)) {
                continue;
            }
            let e: Vec<&Vec<String>> = event.tags.iter().filter(|t| t[0] == "e").collect();
            let marked = |mark: &str| e.iter().find(|t| t.get(3).is_some_and(|m| m == mark));
            let last = || {
                let rest = |t: &&&Vec<String>| t.get(3).is_none_or(|m| m != "mention");
                e.iter().rev().find(rest)
            };
            let one = match event.kind {
                1 => (marked("reply").or_else(|| marked("root")).or_else(last)).map(|t| (1, t)),
                7 => e.last().map(|t| (2, t)),
                6 => e.first().map(|t| (3, t)),
                9_735 => e.first().map(|t| (5, t)),
                _ => None,
            };
            let quotes = (event.tags.iter()).filter(|t| t[0] == "q" && event.kind == 1);
            let of_quotes = quotes.map(|t| (4, t[1].clone()));
            let all: Vec<(usize, String)> = (one.map(|(how, t)| (how, t[1].clone())).into_iter())
                .chain(of_quotes)
                .collect();
            let who = if event.kind == 9_735 {
                match event.tags.iter().find(|t| t[0] == "description") {
                    Some(request) if request[1].ends_with("[]}") => 1,
                    Some(_) => 2,
                    None => continue,
                }
            } else {
                event.pubkey
            };
            for (how, id) in all {
                let id = as_text(&hex::decode(id).unwrap());
                cited
                    .entry((month, day, id))
                    .or_default()
                    .insert((who, how));
            }
        }
        for ((month, day, id), by) in cited {
            let of = |how: usize| by.iter().filter(|b| b.1 == how).count();
            let all: BTreeSet<u8> = by.iter().map(|b| b.0).collect();
            let sums = [all.len(), of(1), of(2), of(3), of(4), of(5)];
            let sums = sums.map(|n| i64::try_from(n).unwrap());
            add("cited_day", format!("{month} {day} {id}"), &sums);
        }
    }

    /// The last of `nights` before the rule took the event for its age: each has the day that it counted and its morning.
    fn last_seen(&self, event: &Event, nights: &[(u16, u16)]) -> Option<(u16, u16)> {
        let gone = (self.removals.iter())
            .filter(|(_, taken)| matches!(taken, Taken::Older(_)) && taken.takes_event(event));
        let gone = gone.map(|(on, _)| *on).min();
        let before_it = |(_, morning): &&(u16, u16)| gone.is_none_or(|on| *morning < on);
        nights.iter().rev().find(before_it).copied()
    }

    /// Whether the record lost the row, or never took it, up to the `morning`: a removal takes what is there when it runs,
    /// before the rows of its day, so the same event can come again; but never one that is too old.
    fn is_gone(&self, row: &Row, morning: u16) -> bool {
        self.removals.iter().any(|(on, taken)| {
            let meets = row.day < *on || matches!(taken, Taken::Older(_));
            *on <= morning && meets && taken.takes(row, &self.events[row.event])
        })
    }

    /// Whether the record has the event itself after the rows of `day` and the removals up to the `morning`: it comes with a
    /// copy, and goes with the last one.
    fn has_body(&self, event: usize, day: u16, morning: u16) -> bool {
        let rows = self
            .rows
            .iter()
            .filter(|r| r.event == event && r.day <= day);
        let mut rows = rows.filter(|row| !self.is_gone(row, morning));
        rows.next().is_some()
    }

    /// Whether the row is of a day up to `day` and in the record on the `morning`, and says something of a relay.
    fn is_there(&self, row: &Row, day: u16, morning: u16) -> bool {
        row.url != FILE && row.day <= day && !self.is_gone(row, morning)
    }
}

async fn ch(db: &TempDb, sql: &str) {
    let query = db.clickhouse().query_raw(sql);
    let done = query
        .with_setting("max_query_size", "10000000")
        .execute()
        .await;
    done.unwrap_or_else(|e| panic!("{sql}: {e}"));
}

async fn pg(db: &TempDb, sql: &str) {
    let done = db.postgres().batch_execute(sql).await;
    done.unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// What the other jobs know of the world: the checks of the relays, the lists, and what was asked to be deleted.
async fn known(db: &TempDb, world: &World) {
    let now = u64::from(D) * DAY;
    let pubkey = |n: u8| format!("unhex('{}')", hex::encode(pubkey(n)));
    let open = u64::MAX;
    // at the end of each day the last check says how it stands, and the one before says the contrary
    let of_days = (0..40).flat_map(|n| (1..).zip(RELAYS).map(move |of| (now + n * DAY, of)));
    let checks = of_days.flat_map(|(midnight, (relay, (online, _)))| {
        let row = |at: u64, online: bool| {
            let state = if online { "online" } else { "no_answer" };
            format!("({relay}, toDateTime({at}), 'check', 'online', '{state}', toDateTime({at}), toDateTime({at} + 7200))")
        };
        [row(midnight - 60, !online), row(midnight - 30, online)]
    });
    let checks: Vec<String> = checks.collect();
    let lists = LISTS.iter().flat_map(|(of, urls)| {
        let row = |(url, marker): &(u32, &str)| {
            format!(
                "({}, 'wss://{url}.example', '{marker}', 5, '', {open}, {D})",
                pubkey(*of)
            )
        };
        urls.iter().map(row).collect::<Vec<_>>()
    });
    let old = format!("({}, 'wss://5.example', '', 1, '', 5, {D})", pubkey(0));
    let lists: Vec<String> = lists.chain([old]).collect();
    let follow = |target: u8, author: u8, until: u64| {
        format!(
            "(3, {}, {}, 5, '', {until}, {D}, {D}, 0)",
            pubkey(target),
            pubkey(author)
        )
    };
    let mut follows: Vec<String> = [(0, 1), (0, 2), (0, 3), (1, 0)]
        .map(|(t, a)| follow(t, a, open))
        .into();
    follows.push(follow(1, 2, 9));
    follows.push(format!(
        "(3, '', {}, 5, '', {open}, {D}, {D}, 0)",
        pubkey(1)
    ));
    let mut asked = vec![
        format!(
            "('a', '30023:{}:', {}, '', {now})",
            hex::encode(self::pubkey(0)),
            pubkey(0)
        ),
        format!("('v', {0}, {0}, '', {now})", pubkey(1)),
        format!(
            "('v', {0}, {0}, 'wss://1.example wss://2.example', {now})",
            pubkey(2)
        ),
    ];
    let mut newest = Vec::new();
    for (n, event) in world.events.iter().enumerate() {
        let id = format!("unhex('{}')", hex::encode(event.id));
        // the request of another pubkey counts for nothing
        match n % 5 {
            0 => asked.push(format!("('e', {id}, {}, '', 1)", pubkey(event.pubkey))),
            1 => asked.push(format!(
                "('e', {id}, {}, '', {open})",
                pubkey(event.pubkey + 1)
            )),
            _ => {}
        }
        if let Some((kind, of, d)) = world.place_of(event) {
            newest.push(format!(
                "({kind}, {}, '{d}', ({}, bitNot({id})), 1)",
                pubkey(of),
                event.created_at
            ));
        }
    }
    let network = |asn: u32, company: &str| {
        format!(r#"{{"asn":{asn},"company":"{company}","prefix":"","cdn":null}}"#)
    };
    let document = |fields: &str| format!(r#"{{"doc":{{{fields}}},"unread":{{}},"bytes":9}}"#);
    let (strfry, khatru) = (
        format!(r#""software":"git+https://git.example/Strfry.git","pubkey":"{KEY}""#),
        r#""software":"https://git.example/khatru/""#,
    );
    let country = |of: &str| format!(r#"{{"country":"{of}","lat":null}}"#);
    let facts = [
        (1, 1, "network", network(1, "Old")),
        (1, 2, "network", network(64_500, "One")),
        (2, 1, "network", network(64_500, "One")),
        (
            3,
            1,
            "network",
            r#"{"asn":64502,"company":"Three","prefix":"","cdn":"Edge"}"#.to_owned(),
        ),
        (4, 1, "network", network(64_501, "Two")),
        (6, 1, "network", network(64_501, "Two")),
        (1, 1, "country", country("FR")),
        (1, 2, "country", country("IT")),
        (2, 1, "country", country("IT")),
        // it went behind a CDN, and this is where it was before
        (3, 1, "country", country("US")),
        (4, 1, "country", country("DE")),
        (6, 1, "country", country("DE")),
        (1, 1, "document", document(&strfry)),
        (
            2,
            1,
            "document",
            document(r#""software":"strfry 1.0","pubkey":"none""#),
        ),
        (
            3,
            1,
            "document",
            r#"{"doc":null,"unread":{},"bytes":0}"#.to_owned(),
        ),
        (4, 1, "document", document(khatru)),
    ];
    let facts = facts.map(|(relay, at, name, value)| {
        format!("({relay}, '{name}', toDateTime({at}), '{value}')")
    });
    for (into, rows) in [
        (
            "relay_checks (relay_url_id, at, opened_for, answer, state, since, until)",
            checks.join(", "),
        ),
        ("relay_facts", facts.join(", ")),
        ("write_relay_span", lists.join(", ")),
        ("list_span", follows.join(", ")),
        (
            "deletion (tk, target, author, scope, del_ca)",
            asked.join(", "),
        ),
        ("current", newest.join(", ")),
    ] {
        if !rows.is_empty() {
            ch(db, &format!("INSERT INTO {into} VALUES {rows}")).await;
        }
    }
}

/// A pair with the URLs, on which collect stopped well: each day before now is closed.
async fn database(world: &World) -> TempDb {
    let db = TempDb::without_fsync().await;
    ch(
        &db,
        "INSERT INTO relay_urls (id, url, network, host) SELECT number + 1, \
         if(number = 7, 'import:file', concat('wss://', toString(number + 1), '.example')), \
         if(number = 7, 'import', 'clearnet'), number + 1 FROM numbers(8)",
    )
    .await;
    pg(&db, "UPDATE collect_stop SET clean = true").await;
    known(&db, world).await;
    db
}

/// Removes `what` as the worker does, and lets it come in again. Through a store of its own: a count can stand still with
/// the connections of the other one.
async fn removed(db: &TempDb, what: What) {
    let store = db.store_as("bigbrotr").await;
    let id = door::ask(&store, what).await.unwrap().id;
    loop {
        match door::go_on(&store).await.unwrap() {
            Turn::More => {}
            Turn::Done => break,
            waits => panic!("{waits:?}"),
        }
    }
    assert!(door::allow(&store, id).await.unwrap());
}

/// Undoes an import, with no start of collect between its two halves.
async fn undone(db: &TempDb, import: u16) {
    let key = "created_at, id, relay_url_id, change_number, method, with_auth, import_id";
    let raised = "UPDATE rules_version SET version = version + 1 RETURNING version";
    let rules: i64 = db.postgres().query_one(raised, &[]).await.unwrap().get(0);
    for sql in [
        format!(
            "INSERT INTO removed_copies (removal, {key}, insert_day, noticed_at, kind) \
             SELECT {rules}, {key}, insert_day, noticed_at, kind FROM copy_changes WHERE import_id = {import}"
        ),
        format!("DELETE FROM copy_changes WHERE import_id = {import}"),
        "DELETE FROM events WHERE (created_at, id) NOT IN (SELECT created_at, id FROM copy_changes)"
            .to_owned(),
    ] {
        ch(db, &sql).await;
    }
    let done = format!(
        "INSERT INTO removal (what, target, asked_at, epoch, rules, copies_gone_at, done_at, allowed_at) \
         VALUES ('import', decode('0101', 'hex'), now(), 0, {rules}, now(), now(), now())"
    );
    pg(db, &done).await;
}

/// The rule of what is kept has the oldest time `floor` from now on, and took what is older.
async fn keeps_from(db: &TempDb, floor: u64) {
    let kinds = "[(1, 2), (4, 4), (6, 61), (63, 10001), (10003, 65535)]";
    let lost = format!(
        "INSERT INTO not_read (created_from, created_to, kinds, ended_from, ended_to, why, at) \
         VALUES (0, {floor}, {kinds}, 0, now64(3), 'rule', now64(3))"
    );
    ch(db, &lost).await;
    for table in ["copy_changes", "events"] {
        let older = format!("created_at < {floor} AND kind NOT IN (0, 3, 5, 62, 10002)");
        ch(db, &format!("DELETE FROM {table} WHERE {older}")).await;
    }
    let rule = format!(
        "INSERT INTO keep_rule (id, in_force, floor) VALUES (1, '{}', {floor}) \
         ON CONFLICT (id) DO UPDATE SET floor = greatest(keep_rule.floor, excluded.floor)",
        keep_rule::text(&Keep::ALL)
    );
    pg(db, &rule).await;
}

/// What a person and the census do in the morning of `day`, before the count: the removals and the map.
async fn morning(db: &TempDb, world: &World, day: u16) {
    for (_, taken) in world.removals.iter().filter(|r| r.0 == day) {
        match taken {
            Taken::Event(event) => {
                let of = &world.events[*event];
                let key = Key {
                    kind: Kind(of.kind),
                    pubkey: PubKey(pubkey(of.pubkey)),
                    created_at: of.created_at,
                    id: EventId(of.id),
                };
                removed(db, What::Event(key)).await;
            }
            Taken::Pubkey(n) => {
                removed(db, What::Pubkey(PubKey(pubkey(*n)))).await;
            }
            Taken::Import(import) => undone(db, *import).await,
            Taken::Older(floor) => {
                keeps_from(db, *floor).await;
            }
        }
    }
    for (url, relay, version, _) in world.map.iter().filter(|m| m.3 == day) {
        ch(db, &format!("INSERT INTO relay_of_url VALUES ({url}, {relay}, {version}, now64(3), 'alias-test')")).await;
    }
}

/// The tags as SQL writes them.
fn sql_of(tags: &[Vec<String>]) -> String {
    let word = |w: &String| format!("'{}'", w.replace('\\', "\\\\").replace('\'', "\\'"));
    let tag = |t: &Vec<String>| format!("[{}]", t.iter().map(word).collect::<Vec<_>>().join(","));
    format!("[{}]", tags.iter().map(tag).collect::<Vec<_>>().join(","))
}

/// The rows of `day` come into the record. PostgreSQL hears nothing of it: a job that waits in `Steps` has its connection.
async fn comes_in(db: &TempDb, world: &World, day: u16) {
    let of_day = |r: &&Row| r.day == day && !world.is_gone(r, day);
    let new: BTreeSet<usize> = (world.rows.iter().filter(of_day))
        .map(|r| r.event)
        .collect();
    let bodies: Vec<String> = (new.iter().map(|n| &world.events[*n]))
        .map(|e| {
            format!(
                "({}, unhex('{}'), {}, unhex('{}'), {}, {}, {day})",
                e.kind,
                hex::encode(pubkey(e.pubkey)),
                e.created_at,
                hex::encode(e.id),
                sql_of(&e.tags),
                e.bytes,
            )
        })
        .collect();
    if !bodies.is_empty() {
        let columns = "kind, pubkey, created_at, id, tags, content_len, insert_day";
        // An event that is there keeps its first day.
        let sql = format!(
            "INSERT INTO events ({columns}) SELECT * FROM values('kind UInt16, pubkey FixedString(32), created_at UInt64, \
             id FixedString(32), tags Array(Array(String)), content_len UInt32, insert_day UInt16', {}) \
             WHERE id NOT IN (SELECT id FROM events) SETTINGS max_partitions_per_insert_block = 0",
            bodies.join(", ")
        );
        ch(db, &sql).await;
        let places = "INSERT INTO ids (id8, created_at, kind, pk4) \
                      SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events";
        ch(db, places).await;
    }
    let rows: Vec<String> = (world.rows.iter().filter(of_day))
        .map(|r| {
            let e = &world.events[r.event];
            format!(
                "({}, unhex('{}'), {}, {}, '{}', {}, {}, ({day}, fromUnixTimestamp64Milli({}), '{}'), {})",
                e.created_at,
                hex::encode(e.id),
                r.url,
                r.change,
                r.method,
                r.with_auth,
                r.import,
                r.noticed(e),
                letters(e.pubkey, 8),
                e.kind
            )
        })
        .collect();
    if !rows.is_empty() {
        ch(
            db,
            &format!(
                "INSERT INTO copy_changes (created_at, id, relay_url_id, change_number, method, with_auth, import_id, \
                 first, kind) SETTINGS max_partitions_per_insert_block = 0 VALUES {}",
                rows.join(", ")
            ),
        )
        .await;
    }
}

/// What comes into the record on `day`.
async fn arrives(db: &TempDb, world: &World, day: u16) {
    comes_in(db, world, day).await;
    pg(
        db,
        &format!(
            "INSERT INTO batch (epoch, writer, w, insert_day, rows, chain_ms) VALUES ({day}, 'live', now(), {day}, 9, 1), \
             (1000000 + {day}, 'bulk', now(), {day}, 0, 1)"
        ),
    )
    .await;
}

/// 00:15 UTC on the day after `day`, and some seconds.
fn after(day: u16, seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs((u64::from(day) + 1) * DAY + 900 + seconds)
}

fn job<'a>(db: &'a TempDb, url: &'a str) -> Job<'a> {
    Job {
        store: db.store(),
        postgres_url: url,
        disk_free_min: DiskFreeMin::Bytes(1),
        full: Full::Waits,
    }
}

async fn run(db: &TempDb, now: SystemTime) -> Option<Done> {
    let url = db.postgres_url();
    Box::pin(counts::run(job(db, &url), now, LIMITS))
        .await
        .unwrap()
}

/// The count that is due, also while the lock of a killed one still stands.
async fn next(db: &TempDb, now: SystemTime) -> Done {
    loop {
        if let Some(done) = run(db, now).await {
            return done;
        }
    }
}

/// Whether nothing is left to count. A run alone cannot say it: it does nothing too while the lock of a killed one stands.
async fn rests(db: &TempDb, now: SystemTime) -> bool {
    !counts::due(job(db, &db.postgres_url()), now).await.unwrap()
}

/// Whether the count of `now` wrote rows of `table`: its number is its second.
async fn wrote(db: &TempDb, now: SystemTime, table: &str) -> bool {
    let number = now.duration_since(UNIX_EPOCH).unwrap().as_secs();
    let sql = format!("SELECT count() > 0 FROM {table} WHERE number = {number}");
    db.clickhouse().query(&sql).fetch_one().await.unwrap()
}

/// The count of `now`, killed at the statement after the first rows that it wrote in `table`.
async fn killed(db: &TempDb, now: SystemTime, table: &str) {
    let steps = db.steps().await;
    let mut count = Box::pin(run(db, now));
    let place = steps.until(count.as_mut(), async || wrote(db, now, table).await);
    assert!(place.await.is_none(), "no row in {table}");
    drop(count);
    steps.free().await;
}

/// The count of `now`, killed some milliseconds after its statement `n` could start: that one can still end later.
/// `None`: it was killed.
async fn killed_at(db: &TempDb, now: SystemTime, mut n: u64, ms: u64) -> Option<Option<Done>> {
    let steps = db.steps().await;
    let mut count = Box::pin(run(db, now));
    let place = steps.until(count.as_mut(), async || {
        n = n.saturating_sub(1);
        n == 0
    });
    let done = place.await;
    steps.free().await;
    match done {
        Some(done) => Some(done),
        None => (tokio::time::timeout(Duration::from_millis(ms), count).await).ok(),
    }
}

/// As if a week went by after the counts before the last one: a month can be counted from nothing.
async fn a_week_goes_by(db: &TempDb) {
    let sql = "ALTER TABLE counted UPDATE day = day - 7 WHERE number < (SELECT max(number) FROM counted) SETTINGS mutations_sync = 2";
    ch(db, sql).await;
}

/// What the results say now.
async fn says(db: &TempDb) -> Results {
    let of = RESULTS.iter().enumerate().map(|(n, (table, sums, _))| {
        let of: Vec<String> = sums.iter().map(|sum| format!("sum({sum})")).collect();
        format!(
            "SELECT toUInt64({n}) AS result, arrayStringConcat(array(* EXCEPT (number, {}) APPLY toString), ' ') AS key, \
             arrayStringConcat([{of}], ' ') AS sums FROM {table} \
             WHERE number IN (SELECT number FROM counted_now) GROUP BY key HAVING arrayExists(n -> n != 0, [{of}])",
            sums.join(", "),
            of = of.join(", "),
        )
    });
    let sql = of.collect::<Vec<_>>().join(" UNION ALL ");
    let rows: Vec<(u64, String, String)> = db.clickhouse().query(&sql).fetch_all().await.unwrap();
    let rows = rows.into_iter().map(|(result, key, sums)| {
        let table = RESULTS[usize::try_from(result).unwrap()].0;
        let sums = sums.split(' ').map(|n| n.parse().unwrap());
        ((table, key), sums.collect())
    });
    rows.collect()
}

/// The last count: its number, its day, its month, and the rows that it found wrong.
async fn last(db: &TempDb) -> Option<(u32, u16, Option<u32>, u64)> {
    let sql = "SELECT number, day, month, wrong FROM counted ORDER BY number DESC LIMIT 1";
    db.clickhouse().query(sql).fetch_optional().await.unwrap()
}

/// Lives the days of a world: on some mornings no count runs, on others one or more are killed, at any place. After each run
/// the results are those of the whole record on the day of the last count.
async fn live(seed: u64, events: u8, days: u16) {
    let mut dice = Dice(seed);
    let world = World::new(&mut dice, events, days);
    let db = &database(&world).await;
    let _collect = db.collect().await;
    let (mut number, mut want, mut seconds) = (0, Results::new(), 0);
    let mut acts: Vec<Act> = Vec::new();
    for day in D..D + days {
        arrives(db, &world, day).await;
        morning(db, &world, day + 1).await;
        // A removed pubkey leaves this one table before the night counts.
        for (_, taken) in world.removals.iter().filter(|r| r.0 == day + 1) {
            if let Taken::Pubkey(n) = taken {
                let name = letters(*n, 8);
                want.retain(|(table, key), _| *table != "pubkey_day" || !key.contains(&name));
            }
        }
        if day + 1 < D + days && (dice.one_in(4) || world.early && day == D) {
            continue;
        }
        loop {
            seconds += 1;
            let now = after(day, seconds);
            let ran = if dice.one_in(3) {
                killed_at(db, now, 1 + dice.below(100), dice.below(30)).await
            } else {
                Some(run(db, now).await)
            };
            if let Some(Some(done)) = ran {
                assert_eq!(done.disagree, [0; 0], "seed {seed}, day {day}");
            }
            let newest = last(db).await;
            if let Some((newest, counted, month, wrong)) = newest
                && newest != number
            {
                number = newest;
                acts.push(Act {
                    day: counted,
                    morning: day + 1,
                    month,
                });
                want = world.results(&acts);
                assert_eq!(wrong, 0, "seed {seed}, day {counted}, month {month:?}");
                if month.is_none() {
                    a_week_goes_by(db).await;
                }
            }
            differs(&says(db).await, &want, &format!("seed {seed}, {newest:?}"));
            if rests(db, now).await {
                break;
            }
        }
        assert_eq!(last(db).await.unwrap().1, day, "seed {seed}");
    }
    assert!(acts.iter().any(|act| act.month.is_some()), "seed {seed}");
}

/// Fails with the rows that are not as they must be, and not with all of them.
#[track_caller]
fn differs(is: &Results, want: &Results, when: &str) {
    let keys: BTreeSet<_> = is.keys().chain(want.keys()).collect();
    let differs = keys
        .into_iter()
        .filter(|key| is.get(*key) != want.get(*key));
    let differs: Vec<_> = differs
        .map(|key| (key, is.get(key), want.get(key)))
        .collect();
    assert!(differs.is_empty(), "{when}: is, wanted: {differs:?}");
}

// Property: after each night each result is what a count of the whole record gives, whatever the order in which copies,
// removals and the relay map came, and however often a count was late or killed; and a month from nothing finds nothing
// wrong. Source of truth: `World::results`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sum_of_nights_is_the_whole_record() {
    // Each night gives a seed of its own (.github/workflows/ci.yml): small worlds that live longer.
    let seed: Option<u64> = std::env::var("SEED").ok().and_then(|s| s.parse().ok());
    let worlds: Vec<(u64, u8, u16)> = match seed {
        None => vec![(FIXED, 200, 5)],
        Some(seed) => (0..4).map(|n| (seed + n, 40, 12)).collect(),
    };
    stream::iter(worlds)
        .for_each_concurrent(4, |(seed, events, days)| live(seed, events, days))
        .await;
}

// Property: before the first day is closed the record is counted as it stands, from its first minutes on, and again after ten
// times what the last count took, a minute at least. It says what the record held when it began, whatever comes in between its
// steps, so no part is above its whole. Each count replaces the one before, and so does the first night, also when a removal took events of
// the first day before it; and no later night takes them away again. Source of truth: `World::results`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_open_day_has_numbers() {
    let mut world = World::new(&mut Dice(5), 40, 5);
    for row in &mut world.rows {
        if (D + 2..=D + 4).contains(&row.day) {
            row.day = D;
        }
    }
    let first = (world.rows.iter()).filter(|r| r.day == D && r.url != FILE);
    let first: BTreeSet<usize> = first.map(|r| r.event).collect();
    assert!(first.len() > 4, "{first:?}");
    let taken = first.into_iter().zip([D + 1, D + 2, D + 1, D + 2]);
    world.removals = taken
        .map(|(event, day)| (day, Taken::Event(event)))
        .collect();
    let db = database(&world).await;
    let _collect = db.collect().await;
    let at = |day: u16, minutes: u64| {
        UNIX_EPOCH + Duration::from_secs(u64::from(day) * DAY + minutes * 60)
    };
    assert!(rests(&db, at(D, 1)).await, "nothing to count");
    let says_all = async |world: &World, acts: &[Act]| {
        assert_eq!(says(&db).await, world.results(acts));
        let sql = "SELECT length(numbers), toUInt64(toUnixTimestamp(until)) FROM counted ORDER BY number DESC LIMIT 1";
        let (numbers, until): (usize, u64) = db.clickhouse().query(sql).fetch_one().await.unwrap();
        assert_eq!(numbers, acts.len());
        until
    };
    morning(&db, &world, D).await;
    arrives(&db, &world, D).await;
    let done = run(&db, at(D, 10)).await.unwrap();
    assert_eq!(done.count, Count::Open(D));
    assert_eq!(
        says_all(&world, &[Act::night(D, D)]).await,
        u64::from(D) * DAY + 600
    );
    // The clock of the product says when it ended, and the one of the test when the next is asked for.
    for (took, rest) in [(2, 60), (90, 900)] {
        let ended = format!(
            "ALTER TABLE counted UPDATE ended = until + {took} WHERE true SETTINGS mutations_sync = 2"
        );
        ch(&db, &ended).await;
        let ended = at(D, 10) + Duration::from_secs(took);
        assert!(rests(&db, ended + Duration::from_secs(rest - 1)).await);
        assert!(!rests(&db, ended + Duration::from_secs(rest)).await);
    }
    // the first day is not closed yet when the second begins
    morning(&db, &world, D + 1).await;
    let all = world.rows.clone();
    let is_late = |row: &Row| row.day == D + 1 && row.event.is_multiple_of(2);
    let late: Vec<Row> = all.iter().filter(|row| is_late(row)).cloned().collect();
    world.rows.retain(|row| !is_late(row));
    arrives(&db, &world, D + 1).await;
    let open = "UPDATE collect_stop SET clean = false; DELETE FROM batch WHERE writer = 'bulk'";
    pg(&db, open).await;
    // one more row comes in before each step of the count
    let mut come = World {
        events: world.events.clone(),
        ..World::default()
    };
    let steps = db.steps().await;
    let mut count = Box::pin(run(&db, at(D + 1, 1)));
    let mut left = late.into_iter();
    let done = steps.until(count.as_mut(), async || {
        if let Some(row) = left.next() {
            come.rows = vec![row];
            comes_in(&db, &come, D + 1).await;
        }
        false
    });
    let done = done.await.unwrap().unwrap();
    drop(count);
    steps.free().await;
    assert_eq!(left.len(), 0, "rows that did not come in");
    assert_eq!(come.rows.len(), 1, "no row came in");
    assert_eq!(done.count, Count::Open(D + 1));
    says_all(&world, &[Act::night(D + 1, D + 1)]).await;
    world.rows = all;
    pg(&db, "UPDATE collect_stop SET clean = true").await;
    morning(&db, &world, D + 2).await;
    let mut nights = Vec::new();
    for day in [D, D + 1] {
        let done = run(&db, after(D + 1, 0)).await.unwrap();
        assert_eq!(done.count, Count::Night(day));
        nights.push(Act::night(day, D + 2));
        assert_eq!(says_all(&world, &nights).await, (u64::from(day) + 1) * DAY);
    }
}

// Property: one night counts events of more months than ClickHouse takes in one insert by itself (100): strangers choose the
// months. Source of truth: `World::results`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_night_counts_any_number_of_months() {
    let mut world = World::default();
    for n in 0..101 {
        let mut id = [0; 32];
        id[0] = n;
        let created_at = 1_577_836_800 + u64::from(n) * 31 * DAY;
        world.events.push(Event {
            id,
            created_at,
            kind: 1,
            ..Event::default()
        });
        world.rows.extend([1, 2].map(|url| Row {
            event: usize::from(n),
            url,
            change: 0,
            method: "live",
            with_auth: false,
            import: 0,
            day: D,
        }));
    }
    let months: BTreeSet<u32> = world.events.iter().map(Event::part).collect();
    assert_eq!(months.len(), 101);
    let db = database(&world).await;
    let _collect = db.collect().await;
    arrives(&db, &world, D).await;
    let url = db.postgres_url();
    let of_a_night = Limits {
        slice: 1_000,
        ..LIMITS
    };
    let all = counts::run(job(&db, &url), after(D, 0), of_a_night).await;
    all.unwrap().unwrap();
    differs(
        &says(&db).await,
        &world.results(&[Act::night(D, D + 1)]),
        "",
    );
}

// Property: anybody can write receipts that state all bitcoin there is: five of them are more than 64 bits hold, and the
// amounts stay right, added to those of a night before, when a removal takes four of them, and when the numbers of the nights
// become one. Source of truth: 21,000,000 BTC in millisats, by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_largest_amounts_stay_right() {
    const ALL: i128 = 2_100_000_000_000_000_000;
    let tags = [
        ["bolt11", "lnbc210000001rest"],
        ["p", ID],
        ["description", PAID],
    ];
    let days = [D, D + 1, D + 1, D + 1, D + 1, D + 1];
    let mut world = World::default();
    for (n, day) in (0..).zip(days) {
        world.events.push(Event {
            id: [n; 32],
            created_at: u64::from(D) * DAY + u64::from(n),
            kind: 9735,
            tags: tags.map(|t| t.map(str::to_owned).to_vec()).to_vec(),
            ..Event::default()
        });
        world.rows.push(Row {
            event: usize::from(n),
            url: 1,
            change: 0,
            method: "live",
            with_auth: false,
            import: 0,
            day,
        });
    }
    (world.removals).extend((0..5).map(|event| (D + 2, Taken::Event(event))));
    let db = database(&world).await;
    let _collect = db.collect().await;
    let stated = async || -> Vec<String> {
        ch(&db, "OPTIMIZE TABLE zap_day FINAL").await;
        ch(&db, "OPTIMIZE TABLE zap_pubkey_month FINAL").await;
        let sql = "SELECT toString(sum(msat)) FROM zap_day WHERE number IN (SELECT number FROM counted_now) \
                   UNION ALL SELECT toString(sum(msat)) FROM zap_pubkey_month \
                   WHERE number IN (SELECT number FROM counted_now) GROUP BY side";
        db.clickhouse().query(sql).fetch_all().await.unwrap()
    };
    for (day, left) in [(D, 1), (D + 1, 6), (D + 2, 1)] {
        morning(&db, &world, day).await;
        arrives(&db, &world, day).await;
        run(&db, after(day, 0)).await.unwrap();
        let all = (left * ALL).to_string();
        assert_eq!(stated().await, [all.clone(), all.clone(), all], "{day}");
    }
    // as if the three nights were 150 days ago
    let old = "ALTER TABLE counted UPDATE numbers = arrayMap(n -> (n.1, n.2 - 150), numbers) WHERE true SETTINGS mutations_sync = 2";
    ch(&db, old).await;
    let done = run(&db, after(D + 2, 60)).await.unwrap();
    assert_eq!(done.count, Count::Fold(D - 148));
    assert_eq!(
        stated().await,
        [ALL.to_string(), ALL.to_string(), ALL.to_string()]
    );
}

// Property: nearly each event can have relays of its own, and what comes back to the program has never more rows than there are
// relays. A relay is a mirror by way of another one too, and the last events of fewer than 1 in 1,000 have no relay of their own.
// Source of truth: `World::results`, and the log of the engine.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_more_comes_back_than_there_are_relays() {
    let mut world = World::default();
    for n in 0..=2_100_u16 {
        // 3 has all but the last one. 1 and 2 lack one of 100 that the other has, so each is a mirror of 3 and not of the other.
        // 4 to 7 have what the bits of n say.
        let has = |relay: u32| match relay {
            1 | 2 => n < 2_100 && u32::from(n / 21) + 1 != relay,
            3 => n < 2_100,
            _ => n >> (relay - 3) & 1 == 1,
        };
        let [high, low] = n.to_be_bytes();
        let mut id = [high; 32];
        id[31] = low;
        world.events.push(Event {
            id,
            created_at: NOVEMBER + 20 * DAY + u64::from(n),
            kind: 1,
            ..Event::default()
        });
        world
            .rows
            .extend((1..=7).filter(|relay| has(*relay)).map(|url| Row {
                event: usize::from(n),
                url,
                change: 0,
                method: "live",
                with_auth: false,
                import: 0,
                day: D,
            }));
    }
    let db = database(&world).await;
    let _collect = db.collect().await;
    arrives(&db, &world, D).await;
    let url = db.postgres_url();
    let limits = Limits {
        slice: 10_000,
        ..LIMITS
    };
    let done = counts::run(job(&db, &url), after(D, 0), limits).await;
    assert_eq!(done.unwrap().unwrap().count, Count::Night(D));
    let sql = "SELECT max(result_rows) FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? \
               AND query_kind = 'Select' AND startsWith(query_id, 'bulk:')";
    let most: Vec<u64> = db.query_log(sql, 1).await;
    assert!((1..=7).contains(&most[0]), "{most:?}");
    let says = says(&db).await;
    differs(&says, &world.results(&[Act::night(D, D)]), "");
    let rest = ("relays_for_most", "202611 1 0".to_owned());
    assert_eq!(says.get(&rest), Some(&vec![1]));
}

// Property: a count that is killed anywhere says nothing before its end and all after it, and the next one is whole: a night
// and a month from nothing, each at the places between which the tables differ. Source of truth: `World::results`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_count_killed_anywhere_says_nothing() {
    let mut world = World::new(&mut Dice(2), 60, 5);
    world.removals.clear();
    // one that waits for the night, and is done with at its end
    let event = world.rows.iter().find(|r| r.day == D && r.url != FILE);
    (world.removals).push((D + 2, Taken::Event(event.unwrap().event)));
    let db = database(&world).await;
    let _collect = db.collect().await;
    arrives(&db, &world, D).await;
    run(&db, after(D, 0)).await.unwrap();
    let mut acts = vec![Act::night(D, D + 1)];
    let (mut seconds, mut want) = (0, world.results(&acts));
    arrives(&db, &world, D + 1).await;
    morning(&db, &world, D + 2).await;
    for month in [None, Some(())] {
        for place in ["touched", RESULTS[0].0, "pubkey_life", "counted"] {
            seconds += 1;
            killed(&db, after(D + 1, seconds), place).await;
            if place == "counted" {
                let (_, day, of, wrong) = last(&db).await.unwrap();
                assert_eq!((of.is_some(), wrong), (month.is_some(), 0));
                acts.push(Act {
                    month: of,
                    ..Act::night(day, D + 2)
                });
                want = world.results(&acts);
                a_week_goes_by(&db).await;
            }
            differs(&says(&db).await, &want, &format!("{month:?}, {place}"));
        }
    }
    arrives(&db, &world, D + 2).await;
    morning(&db, &world, D + 3).await;
    next(&db, after(D + 2, 0)).await;
    acts.push(Act::night(D + 2, D + 3));
    differs(&says(&db).await, &world.results(&acts), "the next night");
}

// Property: a row of the record that is there twice, in parts that no merge joined yet, counts once, in a night, after a removal
// and in a month from nothing, which finds nothing wrong. So they stand after a start of collect that wrote the rows in doubt again, after
// an import that was cut, and after a restore. Source of truth: `World::results`, which has each row once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_row_that_is_there_twice_counts_once() {
    const RECORD: [&str; 3] = ["copy_changes", "events", "ids"];
    let mut world = World::new(&mut Dice(2), 120, 4);
    let first = world.rows.iter().find(|r| r.day == D && r.url != FILE);
    world.removals = vec![(D + 2, Taken::Event(first.unwrap().event))];
    let db = database(&world).await;
    let _collect = db.collect().await;
    let merges = async |word: &str| {
        for table in RECORD {
            ch(&db, &format!("SYSTEM {word} MERGES {table}")).await;
        }
    };
    let mut acts = Vec::new();
    for day in D..D + 3 {
        arrives(&db, &world, day).await;
        // a removal waits for its mutations, which stand with the merges
        merges("START").await;
        morning(&db, &world, day + 1).await;
        merges("STOP").await;
        // the count itself deletes from the last one, so its merges go on
        for table in RECORD.into_iter().chain(["removed_copies"]) {
            let again = format!(
                "INSERT INTO {table} SELECT * FROM {table} SETTINGS max_partitions_per_insert_block = 0"
            );
            ch(&db, &again).await;
        }
        let sql = "SELECT min(n) FROM (SELECT count() AS n FROM copy_changes \
                   GROUP BY created_at, id, relay_url_id, change_number, method, with_auth, import_id)";
        let least: u64 = db.clickhouse().query(sql).fetch_one().await.unwrap();
        assert!(least > 1);
        let done = run(&db, after(day, 0)).await.unwrap();
        assert_eq!(done.count, Count::Night(day));
        acts.push(Act::night(day, day + 1));
        differs(&says(&db).await, &world.results(&acts), &format!("{day}"));
    }
    a_week_goes_by(&db).await;
    let done = run(&db, after(D + 2, 1)).await.unwrap();
    let Count::Month(month) = done.count else {
        panic!("{done:?}")
    };
    assert!(done.wrong.iter().all(|(_, rows)| *rows == 0), "{done:?}");
    acts.push(Act {
        month: Some(month),
        ..acts[2]
    });
    differs(&says(&db).await, &world.results(&acts), "the month");
}

// Property: what was asked to be deleted is looked at on the day of the request and 30 days later, by a night and by a month from
// nothing. Source of truth: `World::results`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_to_delete_is_looked_at_again() {
    const DAYS: [u16; 4] = [D, D + 1, D + 30, D + 31];
    let acts_to = |day: u16| -> Vec<Act> {
        let days = DAYS.into_iter().filter(|d| *d <= day);
        days.map(|d| Act::night(d, d + 1)).collect()
    };
    let asked = |says: &Results, day: u16| {
        let day = format!(" {day} ");
        says.keys()
            .any(|k| k.0 == "deletion_day" && k.1.contains(&day))
    };
    let worlds = (1..).map(|seed| {
        let mut world = World::new(&mut Dice(seed), 200, 4);
        world.removals.clear();
        // Nothing comes between the second day and 30 days after the first.
        let later = |day: u16| if day > D + 1 { day + 28 } else { day };
        world.rows.iter_mut().for_each(|r| r.day = later(r.day));
        // A morning goes with the count of the day before it.
        let of_morning = |day: u16| later(day - 1) + 1;
        world.map.iter_mut().for_each(|m| m.3 = of_morning(m.3));
        world
    });
    // Its first two days each have a request that counts.
    let both = |world: &World| {
        let says = world.results(&acts_to(D + 31));
        asked(&says, D) && asked(&says, D + 1)
    };
    let world = worlds.take(50).find(both).unwrap();
    let db = database(&world).await;
    let _collect = db.collect().await;
    for day in DAYS {
        arrives(&db, &world, day).await;
        morning(&db, &world, day + 1).await;
        let done = run(&db, after(day, 0)).await.unwrap();
        assert_eq!(done.count, Count::Night(day));
        let says = says(&db).await;
        assert_eq!(asked(&says, D), day >= D + 30);
        differs(&says, &world.results(&acts_to(day)), &format!("{day}"));
        if day == D + 1 {
            // as if nights with nothing new went by
            let sql = "ALTER TABLE counted UPDATE day = day + 28, until = until + INTERVAL 28 DAY WHERE number = (SELECT max(number) FROM counted) SETTINGS mutations_sync = 2";
            ch(&db, sql).await;
        }
    }
    let before = "ALTER TABLE counted UPDATE month = 202611 WHERE number = (SELECT min(number) FROM counted) SETTINGS mutations_sync = 2";
    ch(&db, before).await;
    let done = run(&db, after(D + 31, 1)).await.unwrap();
    assert_eq!(done.count, Count::Month(202_612));
    let mut acts = acts_to(D + 31);
    acts.push(Act {
        month: Some(202_612),
        ..acts[3]
    });
    differs(&says(&db).await, &world.results(&acts), "the month");
}

// Property: rows that are lost, and rows that come twice, are told by the next night, and mended by the next count of their
// month from nothing. Source of truth: `World::results`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wrong_number_is_told_and_mended() {
    let mut world = World::new(&mut Dice(FIXED), 200, 4);
    world.removals.clear();
    world.map.clear();
    world.rows.iter_mut().for_each(|r| r.day = r.day.min(D + 1));
    let db = database(&world).await;
    let _collect = db.collect().await;
    let month = 202_612;
    for day in [D, D + 1] {
        arrives(&db, &world, day).await;
        let done = run(&db, after(day, 0)).await.unwrap();
        assert_eq!(done.disagree, [0; 0]);
    }
    for (n, (table, ..)) in RESULTS.iter().enumerate() {
        let damage = if n % 2 == 0 {
            format!("DELETE FROM {table} WHERE month = {month}")
        } else {
            format!("INSERT INTO {table} SELECT * FROM {table} WHERE month = {month}")
        };
        ch(&db, &damage).await;
    }
    arrives(&db, &world, D + 2).await;
    let done = run(&db, after(D + 2, 0)).await.unwrap();
    assert_eq!(done.disagree, [month]);
    // as if the month before was the last one
    let before = "ALTER TABLE counted UPDATE month = 202611 WHERE number = (SELECT min(number) FROM counted) SETTINGS mutations_sync = 2";
    ch(&db, before).await;
    a_week_goes_by(&db).await;
    let done = run(&db, after(D + 2, 1)).await.unwrap();
    assert_eq!(done.count, Count::Month(month));
    assert!(done.disagree.is_empty(), "{done:?}");
    let wrong: BTreeSet<&str> = done.wrong.iter().map(|(table, _)| table.as_str()).collect();
    // The days of the last 30 are made new each night, so nothing was left to mend.
    let lasting = RESULTS.iter().filter(|r| !r.2.is_made_whole());
    assert_eq!(wrong, lasting.map(|r| r.0).collect());
    // What the last day of December said of its 30 days stays, and was made from wrong numbers.
    let lasts = |found: Results| -> Results {
        let of = |table: &str| ["pubkeys_30_days", "lost_30_days", "copies_apart"].contains(&table);
        found.into_iter().filter(|(key, _)| !of(key.0)).collect()
    };
    let nights = [D, D + 1, D + 2].map(|day| Act::night(day, day + 1));
    let month = Act {
        month: Some(month),
        ..nights[2]
    };
    let acts = [&nights[..], &[month]].concat();
    differs(&lasts(says(&db).await), &lasts(world.results(&acts)), "");
}

// Property: what the rule of what is kept took stays in the numbers: a month that lost a part is never counted from nothing,
// and the others are. Under a wider rule the month is counted from nothing once: what comes in again is not there twice, and
// what the record never had counts too. Source of truth: the results before the rule, and then those of the events.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_month_that_lost_a_part_keeps_its_numbers() {
    let mut world = World::default();
    let seconds = |month| *Partition::new(month).unwrap().seconds().start();
    // All of them within the 30 days of each night.
    let (first, middle) = (seconds(202_611) + 15 * DAY, seconds(202_611) + 20 * DAY);
    let later = seconds(202_612);
    let events = [
        (later, 1),
        (first, 1),
        (middle, 1),
        (first, 9735),
        (first, 7),
    ];
    for (n, (created_at, kind)) in (0..).zip(events) {
        let tags = [
            ["e", ID],
            ["p", ID],
            ["bolt11", "lnbc210n1rest"],
            ["description", PAID],
        ];
        world.events.push(Event {
            id: [n; 32],
            created_at,
            kind,
            tags: tags.map(|t| t.map(str::to_owned).to_vec()).to_vec(),
            ..Event::default()
        });
        world.rows.push(Row {
            event: usize::from(n),
            url: 1,
            change: 0,
            method: "live",
            with_auth: false,
            import: 0,
            day: D,
        });
    }
    let of = |results: Results| -> Results {
        let of_30_days = |t: &str| t.ends_with("30_days") || t == "events_on_lists";
        results
            .into_iter()
            .filter(|((t, _), _)| !of_30_days(t))
            .collect()
    };
    let db = database(&world).await;
    let _collect = db.collect().await;
    // The last one is found only under the wider rule.
    let new = world.rows.pop().unwrap();
    arrives(&db, &world, D).await;
    run(&db, after(D, 0)).await.unwrap();
    let right = says(&db).await;
    keeps_from(&db, middle).await;
    // Two months in turn: the one that is whole, and that one again.
    for day in [D + 1, D + 2] {
        arrives(&db, &World::default(), day).await;
        let done = run(&db, after(day, 0)).await.unwrap();
        assert_eq!(done.count, Count::Night(day));
        a_week_goes_by(&db).await;
        let done = run(&db, after(day, 1)).await.unwrap();
        assert_eq!(done.count, Count::Month(202_612));
    }
    differs(&of(says(&db).await), &of(right.clone()), "under the rule");
    // A removal has such a month not counted again either: what its events said stays.
    world.removals.push((D + 3, Taken::Event(2)));
    morning(&db, &world, D + 3).await;
    arrives(&db, &World::default(), D + 3).await;
    run(&db, after(D + 3, 0)).await.unwrap();
    let of_events = |results: Results| -> Results {
        let is_one = |t: &str| RESULTS.iter().any(|r| r.0 == t && r.2 == From::Events);
        results
            .into_iter()
            .filter(|((t, _), _)| is_one(t))
            .collect()
    };
    let is = of_events(says(&db).await);
    differs(&is, &of_events(right), "after a removal");

    let again = D + 4;
    pg(&db, "UPDATE keep_rule SET floor = 0").await;
    world.rows.push(new);
    for event in [1, 3, 4] {
        world.rows[event].day = again;
    }
    arrives(&db, &world, again).await;
    run(&db, after(again, 0)).await.unwrap();
    let done = run(&db, after(again, 1)).await.unwrap();
    assert_eq!(done.count, Count::Month(202_611));
    assert!(rests(&db, after(again, 2)).await);
    let night = Act::night(again, again + 1);
    let month = Act {
        month: Some(202_611),
        ..night
    };
    let want = world.results(&[night, month]);
    differs(&of(says(&db).await), &of(want), "under the wider rule");
}

// Property: a removal that ends while a count reads the record makes that count say nothing, wherever it comes, and the next
// one knows it. Source of truth: `World::results` with and without the removal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_in_the_middle_of_a_count_is_whole() {
    // Three events of the first day, one to take at each place.
    let of_first_day = |world: &World| -> BTreeSet<usize> {
        let first = world.rows.iter().filter(|r| r.day == D && r.url != FILE);
        first.map(|r| r.event).collect()
    };
    let mut worlds = (1..).map(|seed| World::new(&mut Dice(seed), 120, 5));
    let mut world = worlds.find(|world| of_first_day(world).len() > 2).unwrap();
    let events = of_first_day(&world);
    world.removals.clear();
    world.map.clear();
    let db = database(&world).await;
    let _collect = db.collect().await;
    arrives(&db, &world, D).await;
    run(&db, after(D, 0)).await.unwrap();
    // After the first read of the record, after the first result, and when the count says its numbers and is not done with the
    // removals of before.
    let places = ["touched", RESULTS[0].0, "counted"];
    for ((day, place), event) in (D + 1..).zip(places).zip(events) {
        arrives(&db, &world, day).await;
        world.removals.push((day + 1, Taken::Event(event)));
        let steps = db.steps().await;
        let mut count = Box::pin(run(&db, after(day, 0)));
        let there = async || wrote(&db, after(day, 0), place).await;
        assert!(steps.until(count.as_mut(), there).await.is_none());
        morning(&db, &world, day + 1).await;
        steps.free().await;
        // Only after its last look a count does not know of it, and the next night takes it out.
        let knows = if count.await.is_some() {
            assert_eq!(place, places[2]);
            day
        } else {
            assert_ne!(place, places[2]);
            next(&db, after(day, 1)).await;
            day + 1
        };
        let want = world.results(&[Act::night(day, knows)]);
        differs(&says(&db).await, &want, place);
    }
    arrives(&db, &world, D + 4).await;
    run(&db, after(D + 4, 0)).await.unwrap();
    differs(
        &says(&db).await,
        &world.results(&[Act::night(D + 4, D + 5)]),
        "the next night",
    );
    let sql = "SELECT count() FROM removed_copies";
    let left: u64 = db.clickhouse().query(sql).fetch_one().await.unwrap();
    assert_eq!(left, 0, "no night needs them any more");
}

/// What each result says of each of `days`, by month.
async fn states(db: &TempDb, days: &[u16]) -> Vec<(u16, String, u32, String)> {
    let of = RESULTS.iter().map(|(table, sums, _)| {
        let sums: Vec<String> = sums.iter().map(|sum| format!("sum({sum})")).collect();
        format!(
            "SELECT arrayJoin(arrayFilter(d -> d >= of[number], {days:?}::Array(UInt16))) AS day, '{table}' AS result, month, \
             toString([{}]) AS sums FROM {table} WHERE mapContains(of, number) GROUP BY day, month",
            sums.join(", ")
        )
    });
    let sql = format!(
        "WITH (SELECT CAST(numbers, 'Map(UInt32, UInt16)') FROM counted ORDER BY number DESC LIMIT 1) AS of \
         SELECT * FROM ({}) ORDER BY ALL",
        of.collect::<Vec<_>>().join(" UNION ALL ")
    );
    db.clickhouse().query(&sql).fetch_all().await.unwrap()
}

// Property: the days of a month that ended more than 90 days before the last count become one state, that of the end of the
// month, and every later day and every other month end keeps its own, also when the count is killed anywhere; then nothing is
// left to do, and the next night takes the old rows away. Source of truth: the states read before, and the calendar.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn old_days_become_the_end_of_their_month() {
    // 2026-06-01 and the ends of June, July and August; August ended 90 days before 2026-11-29.
    const FIRST: u16 = 20_605;
    const ENDS: [u16; 3] = [20_634, 20_665, 20_696];
    const LAST: u16 = ENDS[2] + 90;
    let is_counted = |day: &u16| day.is_multiple_of(9) || ENDS.contains(day) || LAST - day < 2;
    let days: Vec<u16> = (FIRST..=LAST).filter(is_counted).collect();
    let numbers: Vec<(usize, u16)> = (1..).zip(days.iter().copied()).collect();
    let db = database(&World::default()).await;
    let _collect = db.collect().await;
    for (table, sums, _) in RESULTS {
        let values = vec!["toInt64(cityHash64(number) % 9) - 3"; sums.len()].join(", ");
        let sql = format!(
            "INSERT INTO {table} (number, month, {}) SELECT number + 1, 202606 + number % 3, {values} FROM numbers({})",
            sums.join(", "),
            days.len()
        );
        ch(&db, &sql).await;
    }
    let counted = format!(
        "INSERT INTO counted (number, day, numbers, until, ended) SELECT {}, {LAST}, {numbers:?}, toDateTime(({LAST} + 1) * 86400), now64(3)",
        days.len()
    );
    ch(&db, &counted).await;
    // A day is closed in a record that has a copy.
    let mut world = World::default();
    world.events.push(Event {
        id: [1; 32],
        kind: 1,
        ..Event::default()
    });
    world.rows.push(Row {
        event: 0,
        url: 1,
        change: 0,
        method: "live",
        with_auth: false,
        import: 0,
        day: LAST,
    });
    let kept = |folds: usize| -> Vec<u16> {
        let later = days.iter().filter(|day| **day > ENDS[folds - 1]);
        ENDS[..folds].iter().chain(later).copied().collect()
    };
    let has_days = async |days: &[u16]| {
        let sql = "SELECT arraySort(numbers.day) FROM counted ORDER BY number DESC LIMIT 1";
        let has: Vec<u16> = db.clickhouse().query(sql).fetch_one().await.unwrap();
        assert_eq!(has, days);
    };
    arrives(&db, &world, LAST).await;
    let mut days = kept(2);
    let mut before = states(&db, &days).await;
    for (seconds, place) in (1..).zip([RESULTS[0].0, RESULTS[RESULTS.len() - 1].0]) {
        killed(&db, after(LAST, seconds), place).await;
        assert_eq!(states(&db, &days).await, before, "{place}");
    }
    for (seconds, end) in (3..).zip(&ENDS[..2]) {
        let done = next(&db, after(LAST, seconds)).await;
        assert_eq!(done.count, Count::Fold(*end));
        assert_eq!(states(&db, &days).await, before, "{end}");
    }
    assert!(rests(&db, after(LAST, 5)).await);
    has_days(&days).await;

    world.rows[0].day = LAST + 1;
    arrives(&db, &world, LAST + 1).await;
    let done = next(&db, after(LAST + 1, 0)).await;
    assert_eq!(done.count, Count::Night(LAST + 1));
    for (table, ..) in RESULTS {
        let sql = format!(
            "SELECT count() FROM {table} WHERE number NOT IN (SELECT number FROM counted_now)"
        );
        let left: u64 = db.clickhouse().query(&sql).fetch_one().await.unwrap();
        assert_eq!(left, 0, "{table}");
    }
    // That night August ended 91 days before.
    days = kept(3);
    before = states(&db, &days).await;
    let done = next(&db, after(LAST + 1, 1)).await;
    assert_eq!(done.count, Count::Fold(ENDS[2]));
    assert_eq!(states(&db, &days).await, before);
    days.push(LAST + 1);
    has_days(&days).await;
}
