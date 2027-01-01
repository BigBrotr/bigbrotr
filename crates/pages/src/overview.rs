//! The first page: what is held, how it moves, what changed.

use schemars::JsonSchema;
use serde::Serialize;

use crate::changes::{self, Changes};
use crate::events::{self, Row};
use crate::list::List;
use crate::page::{AsOf, CountedTo, Fact, Line, Page, Part, Section, Where, pairs, quiet, text};
use crate::say;
use crate::shape::{self, At, Counts, OverTime, over_time};
use crate::things::{self, Names, RelayState};
use crate::to::{Place, To};

/// The answer of `/v1/overview`. A new installation has `null` for what needs more days.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Overview {
    pub as_of: u64,
    /// The name of this installation, and since when it runs.
    pub installation: Option<String>,
    pub since: Option<u64>,
    /// Up to when all is counted but `relays`, `events`, `newest_ms`, `reading_back`, `changes` and `latest`, which are of now.
    pub counted_to: Option<CountedTo>,
    pub names: Names,
    /// The state of each relay, always in the same order.
    #[serde(serialize_with = "shape::numbers")]
    #[schemars(with = "Option<std::collections::BTreeMap<RelayState, u64>>")]
    pub relays: Option<Vec<RelayState>>,
    pub events: u64,
    pub newest_ms: Option<i64>,
    /// By the same count as `copies`.
    pub events_counted: Option<u64>,
    /// The events on the relays, each copy once.
    pub copies: Option<u64>,
    pub pubkeys: Option<u64>,
    pub pubkeys_in_30_days: Option<u64>,
    pub copies_per_event: Option<f64>,
    pub on_one_relay_only: Option<f64>,
    pub relays_for_90_percent: Option<u64>,
    /// Half of the events reach a relay within this time.
    pub delay_s: Option<f64>,
    pub no_longer_found_in_30_days: Option<u64>,
    /// While the events of before are read: the share that is done, and the time that is left.
    pub reading_back: Option<ReadingBack>,
    pub events_by_month: Option<OverTime>,
    pub over_time: Option<OverTime>,
    pub changes: Option<Changes>,
    pub kinds: Option<Counts>,
    pub latest: Option<List<Row>>,
}

#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
pub struct ReadingBack {
    pub done: f64,
    pub left_ms: Option<u64>,
}

impl ReadingBack {
    pub(crate) fn fact(self) -> Fact {
        let left = self
            .left_ms
            .map(|ms| quiet(format!("about {} left", say::span(ms))));
        Fact::new("Reading back", format!("{} done", say::share(self.done)))
            .more(left.into_iter().collect::<Line>())
    }
}

/// The sections of its page, each with the list of the answer that stands in it.
pub const SECTIONS: &[(&str, &str)] = &[
    ("relays", ""),
    ("events-by-month", "events_by_month"),
    ("over-time", "over_time"),
    ("changes", ""),
    ("kinds", "kinds"),
    ("latest", "latest"),
];

pub fn page(o: &Overview) -> Page {
    let at = At {
        names: &o.names,
        now: o.as_of,
    };
    let relays = match &o.relays {
        Some(relays) => Part::Where(field(relays)),
        None => Part::Line(vec![text("Relays: "), crate::page::no_data()]),
    };
    let known = o
        .relays
        .as_ref()
        .map_or(0, |relays| crate::page::whole(relays.len()));
    let mut rows = vec![
        vec![Section::first(vec![Part::Search(String::new())])],
        vec![
            Section::new("relays", "Relays", vec![relays])
                .count(known)
                .open(),
            Section::first(counts(o)),
        ],
    ];
    let to = o
        .counted_to
        .map(|to| format!(", counted to {}", to.words()));
    let to = to.unwrap_or_default();
    if let Some(months) = &o.events_by_month {
        let chart = Section::of(
            "events-by-month",
            "Events",
            "events_by_month",
            Some(months),
            OverTime::chart,
        );
        rows.push(vec![
            chart.note(format!("By month{to}. The last one is still open.")),
        ]);
    }
    if o.over_time.is_some() {
        rows.push(vec![over_time(&o.over_time)]);
    }
    let all = || To::from(Place::Changes);
    if let Some(changes) = &o.changes {
        rows.push(vec![
            changes::in_short(changes, at).ways(text("All changes").to(all()).into()),
        ]);
    }
    let latest = o.latest.as_ref().map(|list| {
        let table = |list: &List<Row>| vec![Part::Table(events::table(at, &list.rows, true))];
        Section::of("latest", "Latest events", "latest", Some(list), table).all(
            list.rows.len(),
            list.of(),
            Place::Events,
        )
    });
    rows.extend(pairs([at.first_of(
        "kinds",
        "Kinds",
        "Kind",
        &o.kinds,
        Place::Kinds,
    )]));
    rows.extend(latest.map(|section| vec![section]));
    let since = o.since.and_then(say::date);
    let since = since.map_or(String::new(), |day| format!(", since {}", say::day(day)));
    let here = match &o.installation {
        Some(name) => format!("{name}, one installation of BigBrotr"),
        None => "this installation of BigBrotr".to_owned(),
    };
    let page = Page {
        to: Place::Overview.into(),
        title: text("What Nostr relays hold").into(),
        about: text(format!("Found, kept and counted by {here}{since}.")).into(),
        as_of: AsOf::Now,
        rows,
        groups: vec![],
    };
    // what it holds is of now, so a day stands beside the counts alone
    match o.counted_to {
        Some(_) => page,
        None => page.not_counted(),
    }
}

/// The relays by state, each state with the list of its relays.
pub(crate) fn field(relays: &[RelayState]) -> Where {
    let list = |state: RelayState| To::from(Place::Relays).with("now", state.key());
    Where {
        relays: relays.iter().map(|state| state.sign()).collect(),
        key: RelayState::ALL
            .map(|state| (state.sign(), state.words(), Some(list(state))))
            .into(),
        small: false,
    }
}

/// What is of now, and under it what one count says: never a number of the one beside a number of the other.
fn counts(o: &Overview) -> Vec<Part> {
    let newest = o.newest_ms.map(|ms| {
        quiet(format!(
            "the newest {}",
            say::ago(things::seconds(ms), o.as_of)
        ))
    });
    let newest: Line = newest.into_iter().collect();
    let mut now = vec![Fact::number("Events now", o.events, "", "").more(newest)];
    now.extend(o.reading_back.map(ReadingBack::fact));
    let counted = o.counted_to.map_or("Counted".to_owned(), |to| {
        format!("Counted to {}", to.words())
    });
    vec![
        Part::Facts(now),
        Part::Title(counted),
        Part::Facts(facts(o)),
    ]
}

fn facts(o: &Overview) -> Vec<Fact> {
    let mut facts = vec![Fact::of("Events", o.events_counted, |n| {
        Fact::new("Events", say::count(n))
    })];
    let active = o
        .pubkeys_in_30_days
        .map(|n| quiet(format!("{} active in 30 days", say::count(n))));
    facts.push(
        Fact::of("Pubkeys", o.pubkeys, |n| {
            Fact::new("Pubkeys", say::count(n))
        })
        .more(active.into_iter().collect::<Line>()),
    );
    facts.push(shape::copies(o.copies_per_event, o.on_one_relay_only));
    facts.push(Fact::of("Copies", o.copies, |n| {
        Fact::new("Copies", say::count(n))
    }));
    facts.push(Fact::of(
        "Relays for most events",
        o.relays_for_90_percent,
        |n| {
            let to = text(say::many(n, "relay", "relays"))
                .to(Place::Statistic("relays-for-most-events"));
            Fact::new("Relays for most events", to).more(quiet("have 90 % of them"))
        },
    ));
    facts.push(Fact::of("Delay", o.delay_s, |delay| {
        Fact::new(
            "Delay",
            text(say::exact(delay, say::Unit::Seconds)).to(Place::Statistic("delay")),
        )
        .more(quiet("half of the events reach a relay within this time"))
    }));
    facts.push(Fact::of(
        "No longer found",
        o.no_longer_found_in_30_days,
        |n| {
            let to = text(say::many(n, "copy", "copies")).to(Place::Statistic("no-longer-found"));
            Fact::new("No longer found", to).more(quiet("30 days"))
        },
    ));
    facts
}
