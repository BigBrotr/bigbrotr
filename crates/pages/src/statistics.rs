//! The statistics. Each is a line in `STATISTICS`: its name, its question and how it is counted; the Guide prints the
//! same lines. A new one is a line here and its blocks in the answer, never a page of code.

use bigbrotr_core::time::Date;
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};

use crate::events::{self, Row};
use crate::filter::{AS_OF, Asked, Choice, KIND, choice, main};
use crate::list::List;
use crate::page::{Line, Page, Part, Section, pairs, quiet, text};
use crate::say;
use crate::shape::{self, At, Counts, Hours, Matrix, Measure, OverTime, over_time};
use crate::things::Names;
use crate::to::{Place, To};

pub(crate) struct Statistic {
    /// Its word in the address, in the command and in the JSON.
    pub slug: &'static str,
    pub name: &'static str,
    pub group: Group,
    /// What it counts, in one line.
    pub what: &'static str,
    /// The whole definition, for the Guide.
    pub counted: &'static str,
    /// What a reader can choose there.
    choices: &'static [Choice],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Group {
    Events,
    Pubkeys,
    Copies,
    Relays,
}

const GROUPS: [(Group, &str, &str); 4] = [
    (Group::Events, "events", "Events"),
    (Group::Pubkeys, "pubkeys", "Pubkeys"),
    (Group::Copies, "copies", "Copies"),
    (Group::Relays, "relays", "Relays"),
];

const fn of(
    slug: &'static str,
    name: &'static str,
    group: Group,
    what: &'static str,
    counted: &'static str,
    choices: &'static [Choice],
) -> Statistic {
    Statistic {
        slug,
        name,
        group,
        what,
        counted,
        choices,
    }
}

const DAY: &[Choice] = &[AS_OF];
const OF_KIND: &[Choice] = &[AS_OF, KIND];
const WEEKS: Choice = choice(
    "Weeks",
    "weeks",
    &[("", "The last 4"), ("52", "The last 52")],
);
const CITED: Choice = main(choice(
    "Cited with",
    "cited_with",
    &[
        ("", "Anything"),
        ("replies", "Replies"),
        ("reactions", "Reactions"),
        ("reposts", "Reposts"),
        ("quotes", "Quotes"),
        ("zaps", "Zaps"),
    ],
));

pub(crate) const STATISTICS: [Statistic; 17] = [
    of(
        "events",
        "Events",
        Group::Events,
        "By the month that is written in them.",
        "Each signed event once, on however many relays it is, by the month written in it. Each version of a list or of user metadata is one event. “By the day they were found” uses the day on which the first relay had it here. By NIP: the sum of the kinds that the NIP defines; a NIP that defines no kind has no line.",
        DAY,
    ),
    of(
        "delay",
        "Delay",
        Group::Events,
        "From the time written in an event to the first relay.",
        "The time at which the first relay sent the event, less the time written in it. Only events that came live. Where the clock of an author is ahead, the time is below zero.",
        OF_KIND,
    ),
    of(
        "most-cited-events",
        "Most cited events",
        Group::Events,
        "By the pubkeys that replied, reacted, reposted, quoted or zapped on one day.",
        "Pubkeys that replied to the event, reacted to it, reposted, quoted or zapped it on that day. A pubkey counts once.",
        &[AS_OF, KIND, CITED],
    ),
    of(
        "zaps",
        "Zaps",
        Group::Events,
        "Receipts of zaps.",
        "Events of kind 9735. The sats are those of the invoice in the receipt. Any service can sign a receipt.",
        DAY,
    ),
    of(
        "hours-of-the-week",
        "Hours of the week",
        Group::Events,
        "When events are written, UTC.",
        "Events by the hour written in them, UTC, average of the weeks chosen.",
        &[KIND, WEEKS],
    ),
    of(
        "active-pubkeys",
        "Active pubkeys",
        Group::Pubkeys,
        "Pubkeys that signed an event in a month.",
        "Pubkeys that signed one event or more in the month. New: the first event is of this month. Came back: active before, not in the month before. One-time pubkeys of gift wraps are left out.",
        OF_KIND,
    ),
    of(
        "returning-pubkeys",
        "Returning pubkeys",
        Group::Pubkeys,
        "New pubkeys that are active again later.",
        "Pubkeys by the month of their first event. The share that signed one event or more in the later month. First to last event: pubkeys with no event for 90 days.",
        DAY,
    ),
    of(
        "most-active-pubkeys",
        "Most active pubkeys",
        Group::Pubkeys,
        "Their share of all events.",
        "Pubkeys in the order of their events in 30 days, and the share of all events that they signed.",
        OF_KIND,
    ),
    of(
        "followers",
        "Followers",
        Group::Pubkeys,
        "By the newest follow list of each pubkey.",
        "Pubkeys whose newest follow list (kind 3) names this pubkey.",
        DAY,
    ),
    of(
        "copies-per-event",
        "Copies per event",
        Group::Copies,
        "On how many relays one event is.",
        "Relays on which the event is found, or was found at the last check before the relay gave no answer. “Id only” counts as a copy. Older versions of a list or of user metadata are left out. Mirrors as one: relays with 99 % of their events in common count as one relay.",
        OF_KIND,
    ),
    of(
        "relays-for-most-events",
        "Relays for most events",
        Group::Copies,
        "Relays that together have most events.",
        "Relays that are online, events of the last full month. First the relay with the most events, then each time the one that adds the most. It is a small set, not proved to be the smallest.",
        DAY,
    ),
    of(
        "events-in-common",
        "Events in common",
        Group::Copies,
        "Pairs of relays that have the same events.",
        "For two relays, the events found on both, and their share of the events of each. Relays with 1,000 events or more; of these the 1,000 largest at most.",
        &[AS_OF, choice("Relay", "relay", &[])],
    ),
    of(
        "no-longer-found",
        "No longer found",
        Group::Copies,
        "Copies that were found, and are not at the last check.",
        "Copies that were found, and were not in a complete answer of the relay later. What else is known: there is a newer version, its author requested its deletion, it expired (NIP-40), or the oldest event of the relay is newer. A copy can be in more than one row or in none. On no relay: no relay has it, and one or more had it.",
        DAY,
    ),
    of(
        "deletion-requests",
        "Deletion requests",
        Group::Copies,
        "Requests, and the copies of the events that they name.",
        "Events of kind 5, and the copies that existed when the relay got the request, checked 30 days later. A request counts for events of its own author only. Requests to vanish are events of kind 62 (NIP-62), and name all events of their author.",
        DAY,
    ),
    of(
        "relays-online",
        "Relays online",
        Group::Relays,
        "Now, and by month.",
        "Relays whose last check opened a connection and answered. The errors are those of the last check.",
        DAY,
    ),
    of(
        "relay-lists",
        "Relay lists",
        Group::Relays,
        "The relays that pubkeys name for writing and reading.",
        "The newest relay list (kind 10002) of each pubkey. Events on the relays of the list: of the events that a pubkey signed in 30 days, those found on a relay that the list names for writing.",
        DAY,
    ),
    of(
        "groups-of-relays",
        "Groups of relays",
        Group::Relays,
        "What is found only with one company, country, software or operator.",
        "Relays with events, events of the last full month. Found there: on a relay of the group. Only there: on no relay outside it. Company, AS number and country come from the IP address and a public registry; software and operator from the relay itself.",
        DAY,
    ),
];

impl Statistic {
    pub(crate) fn place(&self) -> Place {
        match self.slug {
            "groups-of-relays" => Place::Groups,
            slug => Place::Statistic(slug),
        }
    }
}

/// How the statistic `slug` is counted, in the Guide.
pub(crate) fn how(slug: &'static str) -> Line {
    let guide = To {
        section: slug,
        ..To::from(Place::Guide)
    };
    text("How it is counted").to(guide).into()
}

/// The answer of `/v1/statistics`: one number of each, by month.
#[derive(Clone, Debug, Serialize)]
pub struct All {
    pub as_of: u64,
    #[serde(serialize_with = "shape::day")]
    pub counted_to: Date,
    pub asked: Asked,
    /// Each statistic under its word, in the same months.
    pub over_time: OverTime,
    /// The statistics without a number yet, and why.
    pub not_yet: Vec<NotYet>,
    pub hours: Option<Hours>,
}

#[derive(Clone, Debug, Serialize)]
pub struct NotYet {
    pub statistic: &'static str,
    /// The day of its first number, when that is known.
    #[serde(serialize_with = "some_day")]
    pub from: Option<Date>,
}

fn some_day<S: Serializer>(day: &Option<Date>, out: S) -> Result<S::Ok, S::Error> {
    day.map(|day| day.to_string()).serialize(out)
}

pub fn all(s: &All) -> Page {
    let mut rows = vec![vec![Section::first(vec![s.asked.form(&[AS_OF])])]];
    for (group, id, name) in GROUPS {
        let of_group: Vec<&Statistic> =
            STATISTICS.iter().filter(|one| one.group == group).collect();
        let counts = OverTime {
            counts: of_group
                .iter()
                .filter_map(|one| {
                    s.over_time
                        .counts
                        .iter()
                        .find(|course| course.count.key == one.slug)
                })
                .cloned()
                .collect(),
            read_from: None,
            ..s.over_time.clone()
        };
        let link = |key: &str| {
            STATISTICS
                .iter()
                .find(|one| one.slug == key)
                .map(Statistic::place)
        };
        let mut parts = if counts.counts.is_empty() {
            vec![]
        } else {
            counts.linked("By month", link)
        };
        let waits = of_group.iter().filter_map(|one| {
            let wait = s.not_yet.iter().find(|wait| wait.statistic == one.slug)?;
            let from = wait.from.map_or("not counted yet".to_owned(), |day| {
                format!("from {}", say::day(day))
            });
            Some(crate::page::Fact::new(one.name, quiet(from)))
        });
        let waits: Vec<_> = waits.collect();
        if !waits.is_empty() {
            parts.push(Part::Facts(waits));
        }
        let list = if counts.counts.is_empty() {
            ""
        } else {
            "over_time"
        };
        rows.push(vec![Section {
            list: list.to_owned(),
            ..Section::new(id, name, parts).open()
        }]);
    }
    let hours = Section::of(
        "hours",
        "Hours of the week",
        "hours",
        s.hours.as_ref(),
        |hours| vec![hours.grid()],
    );
    rows.push(vec![
        hours
            .note("UTC. Stronger is more.")
            .ways(how("hours-of-the-week")),
    ]);
    let others = vec![
        text("Replies, quotes, length").to(Place::Kind(1)),
        text("Reports").to(Place::Kind(1984)),
        text("Hashtags, clients, other protocols, hosts of files").to(Place::Tags),
        text("How far back we read").to(Place::Installation),
    ];
    rows.push(vec![Section::new(
        "other-pages",
        "On other pages",
        vec![Part::Ways(others)],
    )]);
    let read = s
        .over_time
        .read_from
        .map_or(String::new(), |read| format!(" {}", read.words()));
    Page {
        to: s.asked.to(Place::Statistics),
        title: text("Statistics").into(),
        about: text(format!(
            "{} counts, as of each of the last 90 days and of each month end.{read}",
            STATISTICS.len()
        ))
        .into(),
        as_of: Some(say::day(s.counted_to)),
        rows,
        groups: vec![],
    }
}

/// The answer of `/v1/statistics/NAME`.
#[derive(Clone, Debug, Serialize)]
pub struct One {
    pub as_of: u64,
    #[serde(serialize_with = "shape::day")]
    pub counted_to: Date,
    pub asked: Asked,
    /// Its word, one of the list.
    pub statistic: &'static str,
    pub names: Names,
    pub facts: Vec<Measure>,
    pub over_time: Option<OverTime>,
    /// The first one answers the question.
    #[serde(serialize_with = "by_id")]
    pub blocks: Vec<Block>,
}

#[derive(Clone, Debug)]
pub struct Block {
    /// Its word in the JSON (with `_`) and in the address of the page.
    pub id: &'static str,
    pub name: &'static str,
    pub note: &'static str,
    /// `None` is "no data".
    pub form: Option<Form>,
    /// Where the whole list stands.
    pub all: Option<To>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(untagged)]
pub enum Form {
    /// The head of the column with the names, and the numbers.
    Counts(#[serde(skip)] &'static str, Counts),
    /// The parts of a whole, over time.
    Layers(OverTime),
    Hours(Hours),
    Matrix(Matrix),
    Events(List<Row>),
}

fn by_id<S: Serializer>(blocks: &[Block], out: S) -> Result<S::Ok, S::Error> {
    let mut map = out.serialize_map(Some(blocks.len()))?;
    for block in blocks {
        map.serialize_entry(&shape::list_of(block.id), &block.form)?;
    }
    map.end()
}

impl Form {
    fn part(&self, at: At) -> Part {
        match self {
            Form::Counts(first, counts) => Part::Table(counts.table(first, at.names, at.now)),
            Form::Layers(counts) => counts.layers(),
            Form::Hours(hours) => hours.grid(),
            Form::Matrix(matrix) => matrix.grid(at.names),
            Form::Events(list) => Part::Table(events::table(at, &list.rows, true)),
        }
    }

    /// It needs the whole width.
    fn is_wide(&self) -> bool {
        match self {
            Form::Counts(_, counts) => counts.columns.len() > 2,
            Form::Layers(_) => false,
            Form::Hours(_) | Form::Matrix(_) | Form::Events(_) => true,
        }
    }

    /// The rows that stand here, and those of the whole list.
    fn rows(&self) -> Option<(usize, u64)> {
        match self {
            Form::Counts(_, counts) => Some((counts.rows.len(), counts.total)),
            Form::Events(list) => Some((list.rows.len(), list.total)),
            _ => None,
        }
    }
}

pub fn one(s: &One) -> Page {
    let at = At {
        names: &s.names,
        now: s.as_of,
    };
    let statistic = STATISTICS.iter().find(|one| one.slug == s.statistic);
    let section = |block: &Block| {
        let list = format!("blocks.{}", shape::list_of(block.id));
        let section = Section::of(block.id, block.name, list, block.form.as_ref(), |form| {
            vec![form.part(at)]
        });
        let section = if block.note.is_empty() {
            section
        } else {
            section.note(block.note)
        };
        match (&block.all, block.form.as_ref().and_then(Form::rows)) {
            (Some(all), Some((shown, total))) => section.all(shown, total, all.clone()),
            _ => section,
        }
    };
    let is_wide = |block: &Block| block.form.as_ref().is_some_and(Form::is_wide);
    let facts = s
        .facts
        .iter()
        .enumerate()
        .map(|(i, one)| one.fact(at.names, i == 0));
    let mut facts = vec![Part::Facts(facts.collect())];
    facts.extend(statistic.map(|one| s.asked.form(one.choices)));
    let facts = Section::first(facts);
    let mut blocks = s.blocks.iter();
    let mut rows = match blocks.next() {
        Some(first) if is_wide(first) => vec![vec![section(first).open()], vec![facts]],
        Some(first) => vec![vec![section(first).open(), facts]],
        None => vec![vec![facts]],
    };
    if s.over_time.is_some() {
        rows.push(vec![over_time(&s.over_time)]);
    }
    let (wide, halves): (Vec<_>, Vec<_>) = blocks.partition(|block| is_wide(block));
    rows.extend(pairs(halves.into_iter().map(section)));
    rows.extend(wide.into_iter().map(|block| vec![section(block)]));
    let what = statistic.map_or("", |one| one.what);
    Page {
        to: s.asked.to(Place::Statistic(s.statistic)),
        title: text(statistic.map_or(s.statistic, |one| one.name)).into(),
        about: [text(format!("{what} "))]
            .into_iter()
            .chain(how(s.statistic))
            .collect(),
        as_of: Some(say::day(s.counted_to)),
        rows,
        groups: vec![],
    }
}
