//! One relay: how it answers, what it states and what was found, which events it has.

use schemars::JsonSchema;
use serde::Serialize;

use crate::filter::{Asked, Choice, choice};
use crate::list::List;
use crate::page::groups;
use crate::page::{
    AsOf, Bit, Cell, Column, Fact, Line, Message, Page, Part, Role, Section, Sign, Table, Text,
    Where, care, code, no_data, pairs, quiet, text,
};
use crate::say;
use crate::shape::{At, Counts, OverTime, Signed, State, over_time};
use crate::things::{Names, RelayState, Standing, address, pubkey, relay, standing};
use crate::to::{Place, To};

/// The answer of `/v1/relay/URL`. `null` is "no data"; what the relay does not state is `null` in `stated`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Relay {
    pub as_of: u64,
    pub url: String,
    pub now: Standing,
    /// The last check, and what it gave when that was no answer: `too many requests`.
    pub checked_at: Option<u64>,
    pub words: Option<String>,
    /// The operator of this installation does not want it looked at.
    pub excluded_since: Option<u64>,
    pub known_since: u64,
    /// Where the address was first found: `a relay list`.
    pub found_in: Option<&'static str>,
    /// Addresses that differ by one or two letters.
    pub nearly_the_same: Vec<String>,
    pub names: Names,
    /// Its document (NIP-11); `null` when it gives none.
    pub stated: Option<Stated>,
    pub found: Found,
    /// Other addresses that give the same events, and since when that is known.
    pub other_addresses: Vec<OtherAddress>,
    pub hosting_company: Option<String>,
    pub country: Option<String>,
    /// `clearnet`, `tor`
    pub network: &'static str,
    /// For each of the last 90 days whether it answered; `null` for a day without a check.
    pub days: Vec<Option<bool>>,
    pub answered: Option<f64>,
    pub opened_in_ms: Option<u64>,
    /// The pubkeys whose relay list (kind 10002) names it.
    pub in_relay_lists: Option<u64>,
    /// What was read of it; `null` for a relay of which no event was read.
    pub events: Option<Events>,
    pub over_time: Option<OverTime>,
    pub kinds: Option<Counts>,
    /// Its events by the number of other relays that have them.
    pub copies: Option<Counts>,
    /// Copies of 30 days, by what else is known of them.
    pub no_longer_found: Option<Counts>,
    pub pubkeys: Option<Counts>,
    /// The relays with most events in common: in both, share of its events, share of the other's.
    pub in_common: Option<Counts>,
    /// What the reader chose of `checks`.
    pub asked: Asked,
    pub checks: Option<List<Check>>,
    pub read_back: Option<ReadBack>,
    pub versions: Option<List<Change>>,
    pub how_we_read: Option<HowWeRead>,
    pub signed: Option<Signed>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct OtherAddress {
    pub url: String,
    pub since: u64,
}

#[derive(Clone, Debug, Default, Serialize, JsonSchema)]
pub struct Stated {
    pub name: Option<String>,
    pub description: Option<String>,
    pub pubkey: Option<String>,
    pub contact: Option<String>,
    /// `open`, `restricted`, `payment required`, `auth required`
    pub writes: Option<String>,
    pub payment_required: Option<bool>,
    /// `5,000 sats one time, for writes`
    pub fees: Option<String>,
    pub auth_required: Option<bool>,
    pub max_message_length: Option<u64>,
    pub max_limit: Option<u64>,
    pub max_subscriptions: Option<u64>,
    /// How long it keeps reactions (kind 7).
    pub reactions_kept_days: Option<u64>,
    pub nips: Vec<u16>,
    pub software: Option<String>,
}

/// What its answers showed. `null` where nothing was found out.
#[derive(Clone, Debug, Default, Serialize, JsonSchema)]
pub struct Found {
    /// It asked for a proof of a pubkey (NIP-42).
    pub auth_asked: Option<bool>,
    pub largest_event: Option<u64>,
    pub most_in_one_answer: Option<u64>,
    /// The third subscription was closed: 2.
    pub most_subscriptions: Option<u64>,
    pub oldest_reaction_days: Option<u64>,
    /// Events whose author asked this relay to delete them, and how many of them it has no more.
    pub deletions_asked: Option<u64>,
    pub deletions_done: Option<u64>,
    /// Pubkeys that asked it to forget all their events (NIP-62), and those of whom it has none any more.
    pub vanish_asked: Option<u64>,
    pub vanish_done: Option<u64>,
    /// The events that it gave and that are not kept, by what is wrong with them.
    pub not_valid: Option<Counts>,
    pub encrypted_direct_messages: Option<u64>,
    /// Ids that it listed (NIP-77), and those of them that it did not give when asked.
    pub ids_listed: Option<u64>,
    pub ids_not_given: Option<u64>,
    /// How many times it compared ids (NIP-77).
    pub negentropy: Option<u64>,
    /// Searches (NIP-50), and how many of them found something.
    pub searches: Option<u64>,
    pub searches_with_events: Option<u64>,
    pub certificate_until: Option<u64>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Events {
    pub total: u64,
    /// Its place among the relays by events, and how many have events.
    pub place: Option<(u64, u64)>,
    pub last_at: Option<u64>,
    pub on_no_other_relay: Option<u64>,
    /// In 30 days.
    pub no_longer_found: Option<u64>,
    pub found_again: Option<u64>,
    /// Of its events of 30 days that it had first, half came within so many seconds of the time written in them; and the same
    /// of the events of all relays.
    pub delay_s: Option<f64>,
    pub delay_of_all_s: Option<f64>,
    /// The share of its events of 30 days that it had first.
    pub first: Option<f64>,
    /// How much of its events each relay has, always in the same order.
    #[serde(serialize_with = "crate::shape::numbers")]
    #[schemars(with = "Option<std::collections::BTreeMap<Common, u64>>")]
    pub on_other_relays: Option<Vec<Common>>,
}

/// How much of the events of the page another relay has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Common {
    OverHalf,
    TenToFifty,
    Less,
    NotChecked,
}

impl State for Common {
    const ALL: &'static [Common] = &[
        Common::OverHalf,
        Common::TenToFifty,
        Common::Less,
        Common::NotChecked,
    ];
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Check {
    pub at: u64,
    /// What the connection was opened for: `check`, `reading`, `live`.
    pub r#type: &'static str,
    pub now: RelayState,
    /// What came when it was no answer: `host name not found`.
    pub words: Option<String>,
    pub opened_in_ms: Option<u64>,
    pub first_event_in_ms: Option<u64>,
    /// How long each step of the connection took.
    pub steps: Option<Steps>,
}

#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
pub struct Steps {
    pub name_ms: u64,
    pub connection_ms: u64,
    pub tls_ms: u64,
    pub upgrade_ms: u64,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct ReadBack {
    /// The month up to which all was read, and whether that is its first event.
    pub to: Option<u64>,
    pub is_first_event: bool,
    /// The share of each month that was read.
    pub by_month: Option<OverTime>,
    /// Months that are not read whole, and what the last reading gave: `the relay closed the connection`.
    pub not_whole: Vec<NotWhole>,
    /// Since when new events come live.
    pub live_since: Option<u64>,
    /// The last time it refused us in 30 days.
    pub refused_at: Option<u64>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct NotWhole {
    /// The first second of the month.
    pub month: u64,
    pub share: f64,
    pub last_reading_at: Option<u64>,
    pub words: String,
}

/// A change of its own document.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Change {
    pub at: u64,
    /// The name in NIP-11: `max_message_length`.
    pub field: String,
    pub before: String,
    pub after: String,
}

/// How this installation reads it.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct HowWeRead {
    /// The name that it gives itself: `bigbrotr/0.5.0 (+https://…)`.
    pub user_agent: String,
    pub contact: Option<String>,
    pub connections_open: u64,
    pub new_connections_an_hour: u64,
    pub live: bool,
    pub negentropy: bool,
    pub check_every_ms: u64,
    /// Until when nothing is asked, and why: `rate-limited`.
    pub waits_until: Option<u64>,
    pub waits_for: Option<String>,
}

/// What a connection is opened for: each is a check.
pub const TYPES: [&str; 3] = ["check", "reading", "live"];

/// What a reader can choose of its checks.
pub const CHOICES: [Choice; 3] = [
    choice(
        "Opened for",
        "type",
        &[
            ("", "All"),
            ("check", "A check"),
            ("reading", "Reading"),
            ("live", "New events"),
        ],
    ),
    choice("Since, as 2026-11-30", "since", &[]),
    choice("Until, as 2026-11-30", "until", &[]),
];

/// The sections of its page, each with the list of the answer that stands in it.
pub const SECTIONS: &[(&str, &str)] = &[
    ("checks", "checks"),
    ("versions", "versions"),
    ("stated-and-found", ""),
    ("nearly-the-same", ""),
    ("over-time", "over_time"),
    ("kinds", "kinds"),
    ("pubkeys", "pubkeys"),
    ("copies", "copies"),
    ("no-longer-found", "no_longer_found"),
    ("in-common", "in_common"),
    ("read-back", "read_back.by_month"),
    ("what-we-ask", ""),
    ("signed", ""),
];

pub fn page(r: &Relay) -> Page {
    let at = At {
        names: &r.names,
        now: r.as_of,
    };
    let here = || To::from(Place::Relay(r.url.clone()));
    let of_this = |place: Place| To::from(place).with("relay", r.url.clone());
    let name = r.stated.as_ref().and_then(|s| s.name.clone());
    let about = r.stated.as_ref().and_then(|s| s.description.clone());

    let mut first: Vec<Part> = about
        .map(|t| Part::Text(Text::Prose(t)))
        .into_iter()
        .collect();
    let others = r.events.as_ref().and_then(|e| e.on_other_relays.as_ref());
    let mut rows = match others {
        Some(others) => {
            first.extend([
                Part::Title("Its events on other relays".into()),
                Part::Where(field(others)),
            ]);
            vec![vec![
                Section::first(first),
                Section::first(vec![Part::Facts(facts(r))]),
            ]]
        }
        None => {
            first.push(Part::Facts(facts(r)));
            vec![vec![Section::first(first)]]
        }
    };
    if !r.nearly_the_same.is_empty() {
        let mut near: Line = Vec::new();
        for url in &r.nearly_the_same {
            near.extend((!near.is_empty()).then(|| text(" · ")));
            near.push(relay(url));
        }
        let near = vec![Part::Line(near)];
        rows.push(vec![
            Section::new("nearly-the-same", "Nearly the same name", near).open(),
        ]);
    }
    rows.extend(stated_and_found(r).map(|section| vec![section]));
    let mut answers = Vec::new();
    answers.extend(r.checks.as_ref().map(|list| checks(r, list)));
    answers.extend(r.versions.as_ref().map(|list| {
        let section = versions(r, list);
        match (list.total, &r.stated) {
            (Some(0), None) => section.none("Its document was not read yet."),
            (Some(0), Some(_)) => {
                section.none("It did not change since the first time that we read it.")
            }
            _ => section,
        }
    }));
    let mut holds = Vec::new();
    if r.events.is_some() {
        holds.push(vec![over_time(&r.over_time)]);
        holds.extend(pairs([
            at.counts("kinds", "Kinds", "Kind", &r.kinds),
            at.counts("pubkeys", "Pubkeys", "Pubkey", &r.pubkeys),
            at.counts("copies", "Copies", "Other relays", &r.copies)
                .note("Its events on other relays."),
            at.counts(
                "no-longer-found",
                "No longer found",
                "What else is known",
                &r.no_longer_found,
            )
            .note("30 days."),
        ]));
        let all = of_this(Place::Statistic("events-in-common"));
        holds.push(vec![at.first_of(
            "in-common",
            "Events in common",
            "Relay",
            &r.in_common,
            all,
        )]);
    }
    let mut reading = Vec::new();
    reading.extend(r.read_back.as_ref().map(|back| read_back(r, back)));
    reading.extend(r.how_we_read.as_ref().map(|how| how_we_read(r, how)));
    reading.extend(r.signed.as_ref().map(|signed| signed.section(at)));
    let groups = groups([
        ("answers", "Does it answer", pairs(answers)),
        ("holds", "What it holds and loses", holds),
        ("reading", "How we read it", pairs(reading)),
    ]);
    let mut about = vec![code(r.url.clone())];
    if r.events.is_some() {
        about.extend([
            text(" · "),
            text("Compare").to(crate::compare::with(&r.url)),
        ]);
    }
    Page {
        to: here(),
        title: text(name.unwrap_or_else(|| address(&r.url).to_owned())).into(),
        about,
        as_of: AsOf::Now,
        rows,
        groups,
    }
}

fn field(others: &[Common]) -> Where {
    let sign = |common: &Common| match common {
        Common::OverHalf => Sign::Yes,
        Common::TenToFifty => Sign::Part,
        Common::Less => Sign::No,
        Common::NotChecked => Sign::Unknown,
    };
    Where {
        relays: others.iter().map(sign).collect(),
        key: vec![
            (Sign::Yes, "over half", None),
            (Sign::Part, "10 to 50 %", None),
            (Sign::No, "less", None),
            (Sign::Unknown, "not checked", None),
        ],
        small: false,
    }
}

/// `online`, `never answered`, `excluded`: the first fact of a relay.
fn now(r: &Relay) -> Fact {
    if let Some(since) = r.excluded_since {
        let words = format!(
            "by the operator of this installation, since {}",
            day(since, r)
        );
        return Fact::new("Now", care("Excluded")).more(quiet(words));
    }
    let checked = r
        .checked_at
        .map(|at| quiet(format!("checked {}", say::near(at, r.as_of))));
    Fact::new("Now", standing(&r.now, r.as_of)).more(checked.into_iter().collect::<Line>())
}

fn day(at: u64, r: &Relay) -> String {
    say::short_day(at, r.as_of)
}

pub(crate) fn facts(r: &Relay) -> Vec<Fact> {
    let n = |n: u64| say::count(n);
    let mut facts = vec![now(r)];
    facts.extend(
        r.words
            .as_ref()
            .map(|words| Fact::new("Last answer", text(words.clone()))),
    );
    if r.days.iter().any(Option::is_some) {
        let share = r
            .answered
            .map(|share| quiet(format!("answered {}", say::share(share))));
        facts.push(Fact::new("90 days", days(&r.days)).more(share.into_iter().collect::<Line>()));
    }
    match &r.events {
        Some(e) => {
            let place = e
                .place
                .map(|(place, of)| quiet(format!("number {} of {} relays", n(place), n(of))));
            let last = e
                .last_at
                .map(|at| quiet(format!("the last one {}", say::near(at, r.as_of))));
            let more: Line = place.or(last).into_iter().collect();
            facts.push(Fact::number("Events", e.total, "", "").more(more));
            facts.push(Fact::of(
                "On no other relay",
                e.on_no_other_relay,
                |alone| {
                    let share = say::share(
                        bigbrotr_core::num::float(alone)
                            / bigbrotr_core::num::float(e.total.max(1)),
                    );
                    Fact::new("On no other relay", n(alone)).more(quiet(share))
                },
            ));
            facts.push(Fact::of("No longer found", e.no_longer_found, |gone| {
                let again = e.found_again.filter(|again| *again > 0);
                let again =
                    again.map_or(String::new(), |again| format!(", {} found again", n(again)));
                Fact::new("No longer found", n(gone)).more(quiet(format!("30 days{again}")))
            }));
        }
        // it was read, and its events are not counted yet
        None if r.read_back.is_some() => facts.push(Fact::new("Events", no_data())),
        None => facts.push(Fact::new("Events", "not checked")),
    }
    let stated = r.stated.as_ref();
    facts.extend(stated.and_then(|s| s.writes.clone()).map(|writes| {
        let fees = stated.and_then(|s| s.fees.clone()).map(quiet);
        Fact::new("Writes", writes).more(fees.into_iter().collect::<Line>())
    }));
    if let Some(e) = &r.events {
        let seconds = |s: f64| say::amount(s, crate::say::Unit::Seconds);
        facts.push(Fact::of("Delay", e.delay_s, |delay| {
            let all = e.delay_of_all_s.map_or(String::new(), |all| {
                format!("; all relays {}", seconds(all))
            });
            let words = format!("where it was the first{all}");
            Fact::new("Delay", seconds(delay)).more(quiet(words))
        }));
        facts.push(Fact::of("First with an event", e.first, |share| {
            Fact::new("First with an event", say::share(share))
                .more(quiet("of its events, 30 days"))
        }));
    }
    facts.extend(
        r.opened_in_ms
            .map(|ms| Fact::new("Answers in", say::quick(ms))),
    );
    facts.push(Fact::of("In relay lists", r.in_relay_lists, |lists| {
        Fact::new(
            "In relay lists",
            format!("of {}", say::many(lists, "pubkey", "pubkeys")),
        )
    }));
    if let Some(key) = stated.and_then(|s| s.pubkey.as_ref()) {
        facts.push(Fact::new("Pubkey", pubkey(&r.names, key)));
    }
    facts.extend(
        stated
            .and_then(|s| s.contact.clone())
            .map(|to| Fact::new("Contact", to)),
    );
    facts.extend(r.other_addresses.iter().map(|other| {
        let since = format!("gives the same events, found {}", day(other.since, r));
        Fact::new("Other address", code(other.url.clone())).more(quiet(since))
    }));
    let group = |name, value: &Option<String>| value.clone().map(|value| Fact::new(name, value));
    facts.extend(group("Hosting company", &r.hosting_company));
    facts.extend(group("Country", &r.country));
    facts.push(Fact::new("Network", r.network));
    let found = r.found_in.map(|from| quiet(format!("from {from}")));
    let known = say::date(r.known_since).map_or(String::new(), say::day);
    facts.push(Fact::new("Known since", known).more(found.into_iter().collect::<Line>()));
    facts
}

/// On which of its last days it answered: words when all are alike, else one sign for each.
pub(crate) fn days(days: &[Option<bool>]) -> Cell {
    let all = |wanted| !days.is_empty() && days.iter().all(|day| *day == Some(wanted));
    if all(true) {
        return "always online".into();
    }
    if all(false) {
        return "no answer".into();
    }
    let sign = |answered: &Option<bool>| match answered {
        Some(true) => Sign::Yes,
        Some(false) => Sign::NoAnswer,
        None => Sign::Unknown,
    };
    Cell::Signs(days.iter().map(sign).collect())
}

/// The three answers to a field of the document of a relay: its value, "not stated" where a document was read, and "No data"
/// where none was ever read. Every page and every terminal takes it from here; the JSON has `null` for `stated` as a whole
/// when none was read.
pub(crate) fn of_document<S>(stated: Option<&S>, value: Option<String>) -> Bit {
    match (stated, value) {
        (None, _) => no_data(),
        (Some(_), Some(value)) => text(value),
        (Some(_), None) => quiet("not stated"),
    }
}

/// What, what the relay states, and what was found.
pub(crate) type Statement = (&'static str, Option<String>, Option<String>);

pub(crate) fn stated(r: &Relay) -> Vec<Statement> {
    let none = Stated::default();
    let s = r.stated.as_ref().unwrap_or(&none);
    let f = &r.found;
    let n = say::count;
    let yes = |is: bool| if is { "yes" } else { "no" }.to_owned();
    let bytes = |n: u64| say::many(n, "byte", "bytes");
    let days = |n: u64| say::many(n, "day", "days");
    let of = |part: Option<u64>, of: Option<u64>| part.zip(of);
    let auth = f
        .auth_asked
        .map(|is| if is { "asked" } else { "not asked" }.to_owned());
    let deletions = of(f.deletions_done, f.deletions_asked);
    let ids = of(f.ids_not_given, f.ids_listed);
    let searches = of(f.searches_with_events, f.searches);
    let nips: Vec<String> = s.nips.iter().map(u16::to_string).collect();
    vec![
        ("Writes", s.writes.clone(), None),
        (
            "Payment required",
            s.payment_required.map(|is| match &s.fees {
                Some(fees) if is => format!("yes: {fees}"),
                _ => yes(is),
            }),
            None,
        ),
        ("Auth required", s.auth_required.map(yes), auth),
        (
            "Max message length",
            s.max_message_length.map(bytes),
            f.largest_event
                .map(|size| format!("an event of {}", bytes(size))),
        ),
        (
            "Max limit",
            s.max_limit.map(n),
            f.most_in_one_answer
                .map(|most| format!("{} in one answer", say::many(most, "event", "events"))),
        ),
        (
            "Max subscriptions",
            s.max_subscriptions.map(n),
            f.most_subscriptions.map(n),
        ),
        (
            "Reactions kept",
            s.reactions_kept_days.map(days),
            f.oldest_reaction_days
                .map(|age| format!("one of {}", days(age))),
        ),
        (
            "Deletion requests",
            s.nips.contains(&9).then(|| "NIP-09".to_owned()),
            deletions
                .map(|(gone, all)| format!("{} of {} events no longer found", n(gone), n(all))),
        ),
        (
            "Requests to vanish",
            s.nips.contains(&62).then(|| "NIP-62".to_owned()),
            of(f.vanish_done, f.vanish_asked)
                .map(|(gone, all)| format!("no event left of {} of {} pubkeys", n(gone), n(all))),
        ),
        (
            "Events not valid",
            None,
            f.not_valid
                .as_ref()
                .filter(|bad| bad.whole > Some(0))
                .map(|bad| {
                    let all = say::many(bad.whole.unwrap_or(0), "event", "events");
                    format!("{all}: {}", bad.in_words())
                }),
        ),
        (
            "Encrypted direct messages",
            None,
            f.encrypted_direct_messages
                .map(|events| format!("{} of kind 4", say::many(events, "event", "events"))),
        ),
        (
            "Negentropy",
            s.nips.contains(&77).then(|| "NIP-77".to_owned()),
            f.negentropy.map(|times| say::many(times, "time", "times")),
        ),
        (
            "Ids listed",
            None,
            ids.map(|(missing, all)| format!("{} ids, {} of them not given", n(all), n(missing))),
        ),
        (
            "Search",
            s.nips.contains(&50).then(|| "NIP-50".to_owned()),
            searches.map(|(some, all)| {
                format!(
                    "{}, {} with events",
                    say::many(all, "search", "searches"),
                    n(some)
                )
            }),
        ),
        ("NIPs", (!nips.is_empty()).then(|| nips.join(", ")), None),
        ("Software", s.software.clone(), None),
        (
            "Certificate",
            None,
            f.certificate_until
                .map(|at| format!("valid to {}", day(at, r))),
        ),
    ]
}

/// What it says of itself beside what its answers showed. A line that says nothing on both sides is left out; `None`: no line.
fn stated_and_found(r: &Relay) -> Option<Section> {
    let mut rows = stated(r);
    rows.retain(|(_, stated, found)| stated.is_some() || found.is_some());
    if rows.is_empty() {
        return None;
    }
    let row = |(what, stated, found): Statement| -> Vec<Cell> {
        vec![
            what.into(),
            of_document(r.stated.as_ref(), stated).into(),
            found.unwrap_or_default().into(),
        ]
    };
    let columns = vec![
        Column::new("What", Role::Name),
        Column::new("States", Role::Side),
        Column::new("Found", Role::Side),
    ];
    let table = Table::new(columns, rows.into_iter().map(row).collect());
    let parts = vec![Part::Table(table)];
    Some(Section::new("stated-and-found", "Stated and found", parts))
}

fn steps(steps: Steps) -> Vec<Line> {
    let each = [
        ("Host name", steps.name_ms),
        ("Connection", steps.connection_ms),
        ("TLS", steps.tls_ms),
        ("Upgrade to WebSocket", steps.upgrade_ms),
    ];
    let line = |(name, ms): (&str, u64)| vec![quiet(format!("{name} ")), text(say::quick(ms))];
    each.map(line).into()
}

fn checks(r: &Relay, checks: &List<Check>) -> Section {
    let ms = |ms: Option<u64>| ms.map_or(String::new(), say::quick);
    let row = |check: &Check| -> Vec<Cell> {
        let words = check
            .words
            .clone()
            .unwrap_or_else(|| check.now.words().to_owned());
        vec![
            say::minute(check.at, r.as_of).into(),
            opened_for(check.r#type).into(),
            crate::page::sign(check.now.sign(), words).into(),
            ms(check.opened_in_ms).into(),
            ms(check.first_event_in_ms).into(),
            Cell::Fold("Steps", check.steps.map(steps).unwrap_or_default()),
        ]
    };
    let columns = vec![
        Column::new("Time, UTC", Role::Name),
        Column::new("Opened for", Role::Side),
        Column::new("Answer", Role::Main),
        Column::number("Opened in", Role::Side),
        Column::number("First event in", Role::Side),
        Column::new("", Role::Fold),
    ];
    let rows = if checks.rows.is_empty() && !r.asked.0.is_empty() {
        let all = text("All checks").to(To::from(Place::Relay(r.url.clone())));
        Message::nothing(text("No check is like this."), vec![all.into()])
    } else {
        let table = Table::new(columns, checks.rows.iter().map(row).collect());
        Part::Table(table.pages(checks.first, checks.total, next(r, "checks", checks)))
    };
    let section = Section::of("checks", "Checks", "checks", Some(&()), |()| {
        vec![r.asked.form(&CHOICES), rows]
    })
    .count(checks.total);
    match checks.total {
        Some(0) if r.asked.0.is_empty() => section.none("No check yet."),
        _ => section,
    }
}

/// The rows behind those of `list`, in its section.
fn next<T>(r: &Relay, section: &'static str, list: &List<T>) -> Option<To> {
    let next = r.asked.next(Place::Relay(r.url.clone()), &list.next)?;
    Some(To { section, ..next })
}

/// The words of its form.
fn opened_for(name: &str) -> &'static str {
    let found = CHOICES[0].values.iter().find(|(value, _)| *value == name);
    found.map_or("", |(_, words)| words)
}

fn read_back(r: &Relay, back: &ReadBack) -> Section {
    let month = |at: u64| say::date(at).map_or(String::new(), say::month);
    let mut facts = vec![Fact::of("Read back to", back.to, |to| {
        let first = back.is_first_event.then(|| quiet("its first event"));
        Fact::new("Read back to", month(to)).more(first.into_iter().collect::<Line>())
    })];
    facts.extend(back.not_whole.iter().map(|part| {
        let last = part
            .last_reading_at
            .map_or("not asked yet".to_owned(), |at| {
                format!(
                    "the last reading, {}: {}",
                    say::minute(at, r.as_of),
                    part.words
                )
            });
        let share = format!("{}, {} read", month(part.month), say::share(part.share));
        Fact::new("Not whole", share).more(quiet(last))
    }));
    facts.push(match back.live_since {
        Some(at) => {
            let since = quiet(format!("since {}", say::minute(at, r.as_of)));
            Fact::new("New events", "as they come").more(since)
        }
        None => Fact::new("New events", "not live"),
    });
    facts.push(match back.refused_at {
        Some(at) => Fact::new("Refused us", say::minute(at, r.as_of)).more(quiet("the last time")),
        None => Fact::new("Refused us", "never").more(quiet("30 days")),
    });
    let chart = |months: &OverTime| months.chart();
    let months = Section::of(
        "read-back",
        "How far back we read",
        "read_back.by_month",
        back.by_month.as_ref(),
        chart,
    );
    let mut section = months.note("Share of each month, and of this month up to now.");
    section.parts.push(Part::Facts(facts));
    section
}

fn versions(r: &Relay, versions: &List<Change>) -> Section {
    let row = |change: &Change| -> Vec<Cell> {
        vec![
            say::capital(&change.field.replace('_', " ")).into(),
            day(change.at, r).into(),
            change.before.clone().into(),
            change.after.clone().into(),
        ]
    };
    let columns = vec![
        Column::new("What", Role::Name),
        Column::new("Seen first", Role::Main),
        Column::new("Before", Role::Side),
        Column::new("After", Role::Side),
    ];
    let table = Table::new(columns, versions.rows.iter().map(row).collect());
    let table = table.pages(
        versions.first,
        versions.total,
        next(r, "versions", versions),
    );
    let section = Section::of("versions", "Versions", "versions", Some(&()), |()| {
        vec![Part::Table(table)]
    });
    let section = section.note("Of its own document.");
    section.count(versions.total)
}

/// What this installation asks a relay, and how its operator can limit that.
pub(crate) fn what_we_ask(asked: &HowWeRead) -> Vec<Fact> {
    let how = [
        asked.live.then(|| "new events, as they come".to_owned()),
        asked
            .negentropy
            .then(|| "negentropy of the last hour, each hour".to_owned()),
        Some(format!(
            "one check each {}",
            say::span(asked.check_every_ms)
        )),
    ];
    let how: Vec<String> = how.into_iter().flatten().collect();
    let open = match asked.connections_open {
        0 => "none kept open".to_owned(),
        open => format!("{} kept open", say::count(open)),
    };
    let most = format!(
        "at most {} new ones an hour",
        say::count(asked.new_connections_an_hour)
    );
    let mut facts = vec![
        Fact::new("Our name", code(asked.user_agent.clone())),
        Fact::new("Connections", open).more(quiet(most)),
        Fact::new("Questions", how.join("; ")),
    ];
    facts.extend([
        Fact::new("We write", "nothing"),
        Fact::new("To limit us", "state a limit (NIP-11), or answer 429")
            .more(quiet("we wait and ask less")),
        Fact::new("To stop us", "answer 403 to bigbrotr").more(quiet("then one question a day")),
    ]);
    facts.extend(asked.contact.clone().map(|to| Fact::new("Contact", to)));
    facts
}

fn how_we_read(r: &Relay, asked: &HowWeRead) -> Section {
    let mut facts = what_we_ask(asked);
    if let Some(until) = asked.waits_until.filter(|until| *until > r.as_of) {
        let why = asked.waits_for.clone().unwrap_or_default();
        facts.push(
            Fact::new("We wait", format!("until {}", say::minute(until, r.as_of))).more(quiet(why)),
        );
    }
    let guide = To {
        section: "relay-operators",
        ..To::from(Place::Guide)
    };
    Section::new("what-we-ask", "What we ask", vec![Part::Facts(facts)])
        .ways(text("All about how relays are read").to(guide).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a field of the document has three answers, and "not stated" is said only of a document that was read.
    // Source of truth: the words of the product, "no data is said, never guessed".
    #[test]
    fn nothing_is_said_of_a_document_that_was_never_read() {
        let (read, value) = (Stated::default(), || Some("open".to_owned()));
        let words = |stated: Option<&Stated>, value| of_document(stated, value).text;
        assert_eq!(words(Some(&read), value()), "open");
        assert_eq!(words(Some(&read), None), "not stated");
        assert_eq!(words(None, None), "No data");
    }
}
