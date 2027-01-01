//! The statistics. Each is a line in `STATISTICS`: its name, its question and how it is counted; the Guide prints the
//! same lines. A new one is a line here and its blocks in the answer, never a page of code.

use std::borrow::Cow;
use std::collections::BTreeMap;

use bigbrotr_core::time::Date;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};

use crate::events::{self, Row};
use crate::filter::{AS_OF, Asked, Choice, KIND, choice, main};
use crate::list::{List, Total};
use crate::page::{
    AsOf, CountedTo, Line, Page, Part, Section, Step, Table, pairs, quiet, text, way,
};
use crate::say::Unit;
use crate::shape::{
    self, At, Count, Counts, Course, Hours, Matrix, Measure, Moved, OverTime, ReadFrom, over_time,
};
use crate::things::Names;
use crate::to::{Place, To};

pub(crate) struct Statistic {
    /// Its word in the address, in the command and in the JSON, its name, and the one number of it in the list.
    pub count: Count,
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
    count: Count,
    group: Group,
    what: &'static str,
    counted: &'static str,
    choices: &'static [Choice],
) -> Statistic {
    Statistic {
        count,
        group,
        what,
        counted,
        choices,
    }
}

/// A number that changed later stands there as it was.
const AS_OF_WHICH: &str =
    "As of a day: each of the last 90 days, and each month end, with the numbers of that day.";
const DAY: &[Choice] = &[AS_OF];
const OF_KIND: &[Choice] = &[AS_OF, KIND];
const RELAY: Choice = choice("Relay", "relay", &[]);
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
        Count::new("events", "Events"),
        Group::Events,
        "By the month that is written in them.",
        "Each signed event once, on however many relays it is, by the month written in it. Each version of a list or of user metadata is one event. “By the day they were found” uses the day on which the first relay had it here. By NIP: the sum of the kinds that the NIP defines; a NIP that defines no kind has no line.",
        DAY,
    ),
    of(
        Count::of(Unit::Seconds, "delay", "Delay").note("half of the events within"),
        Group::Events,
        "From the time written in an event to the first relay.",
        "The time at which the first relay sent the event, less the time written in it. Only events that came live. Half of the events came within the time that is shown: the end of a step, so the true time is a little less. Where the clock of an author is ahead, the time is below zero.",
        OF_KIND,
    ),
    of(
        Count::new("most-cited-events", "Most cited events").note("pubkeys, the most cited"),
        Group::Events,
        "By the pubkeys that replied, reacted, reposted, quoted or zapped on one day.",
        "Pubkeys that replied to the event, reacted to it, reposted, quoted or zapped it on that day. A pubkey counts once.",
        &[AS_OF, KIND, CITED],
    ),
    of(
        Count::new("zaps", "Zaps"),
        Group::Events,
        "Receipts of zaps.",
        "Events of kind 9735. The sats are stated in the receipts, by the invoice. Any service can sign a receipt of any amount.",
        DAY,
    ),
    of(
        Count::new("hours-of-the-week", "Hours of the week").note("in the busiest hour"),
        Group::Events,
        "When events are written, UTC.",
        "Events by the hour written in them, UTC, average of the weeks chosen.",
        &[KIND, WEEKS],
    ),
    of(
        Count::new("active-pubkeys", "Active pubkeys"),
        Group::Pubkeys,
        "Pubkeys that signed an event in a month.",
        "Pubkeys that signed one event or more in the month. New: the first event is of this month. Came back: active before, not in the month before. One-time pubkeys of gift wraps are left out.",
        OF_KIND,
    ),
    of(
        Count::of(Unit::Share, "returning-pubkeys", "Returning pubkeys").note("one month later"),
        Group::Pubkeys,
        "New pubkeys that are active again later.",
        "Pubkeys by the month of their first event. The share that signed one event or more in the later month. First to last event: pubkeys with no event for 90 days.",
        DAY,
    ),
    of(
        Count::of(Unit::Share, "most-active-pubkeys", "Most active pubkeys")
            .note("share of the first 100"),
        Group::Pubkeys,
        "Their share of all events.",
        "Pubkeys in the order of their events in 30 days, and the share of all events that they signed.",
        OF_KIND,
    ),
    of(
        Count::new("followers", "Followers").note("pubkeys with 10 or more"),
        Group::Pubkeys,
        "By the newest follow list of each pubkey.",
        "Pubkeys whose newest follow list (kind 3) names this pubkey. Who is in no list is not counted.",
        DAY,
    ),
    of(
        Count::of(Unit::Average, "copies-per-event", "Copies per event").note("relays, on average"),
        Group::Copies,
        "On how many relays one event is.",
        "Relays on which the event is found, or was found at the last check before the relay gave no answer. “Id only” counts as a copy. Each version of a list or of user metadata is one event. Mirrors as one: of the last full month, relays count as one when each has 99 % of the events of the other, and 10,000 or more.",
        OF_KIND,
    ),
    of(
        Count::new("relays-for-most-events", "Relays for most events").note("for 90 % of them"),
        Group::Copies,
        "Relays that together have most events.",
        "Relays that are online, events of the last full month. First the relay with the most events, then each time the one that adds the most. It is a small set, not proved to be the smallest. On a large record this is counted on one event in 16, and the page says so.",
        DAY,
    ),
    of(
        Count::new("events-in-common", "Events in common").note("pairs with 90 % or more"),
        Group::Copies,
        "Pairs of relays that have the same events.",
        "For two relays, the events found on both, and their share of the events of each. A pair has 90 % in common when each of the two has 90 % or more of the other. Relays with 1,000 events or more; of these the 1,000 largest at most.",
        &[AS_OF, RELAY],
    ),
    of(
        Count::new("no-longer-found", "No longer found").note("copies, 30 days"),
        Group::Copies,
        "Copies that were found, and are not at the last check.",
        "Copies that were found, and were not in a complete answer of the relay later. What else is known: there is a newer version, its author requested its deletion, it expired (NIP-40), or the oldest event of the relay is newer. A copy can be in more than one row or in none. On no relay: no relay has it, and one or more had it.",
        DAY,
    ),
    of(
        Count::new("deletion-requests", "Deletion requests"),
        Group::Copies,
        "Requests, and the copies of the events that they name.",
        "Events of kind 5, and the copies that existed when the relay got the request, checked 30 days later: of events that the request names by their id. A request counts for events of its own author only. Requests to vanish are events of kind 62 (NIP-62), and name all events of their author.",
        DAY,
    ),
    of(
        Count::new("relays-online", "Relays online"),
        Group::Relays,
        "Now, and by month.",
        "Relays whose last check opened a connection and answered. The errors are those of the last check.",
        DAY,
    ),
    of(
        Count::new("relay-lists", "Relay lists"),
        Group::Relays,
        "The relays that pubkeys name for writing and reading.",
        "The newest relay list (kind 10002) of each pubkey. Events on the relays of the list: of the events that a pubkey signed in 30 days, those found on a relay that the list names for writing; on a large record of one event in 16, and the page says so.",
        DAY,
    ),
    of(
        Count::of(Unit::Share, "groups-of-relays", "Groups of relays")
            .note("only with one company"),
        Group::Relays,
        "What is found only with one company, country, software or operator.",
        "Relays with events, events of the last full month. Found there: on a relay of the group. Only there: on no relay outside it. Company, AS number and country come from the IP address and a public registry; software and operator from the relay itself. A relay of which this is not known is outside each group, and behind a CDN the company is the CDN. On a large record this is counted on one event in 16, and the page says so.",
        DAY,
    ),
];

impl Statistic {
    pub(crate) fn place(&self) -> Place {
        match self.count.key {
            "groups-of-relays" => Place::Groups,
            slug => Place::Statistic(slug),
        }
    }
}

/// The word of each statistic, in the order of the list.
pub fn words() -> impl Iterator<Item = &'static str> {
    STATISTICS.iter().map(|one| one.count.key)
}

/// The choices of the list of all statistics.
pub const CHOICES_OF_ALL: [Choice; 1] = [AS_OF];

/// The choices of one: each statistic has some of them.
pub const CHOICES: [Choice; 5] = [AS_OF, KIND, WEEKS, CITED, RELAY];

/// The names of the choices of the statistic `word` in an address.
pub fn choices(word: &str) -> impl Iterator<Item = &'static str> {
    let of = STATISTICS.iter().find(|one| one.count.key == word);
    let of = of.map_or(DAY, |one| one.choices);
    of.iter().map(|one| one.name)
}

/// How the statistic `slug` is counted, in the Guide.
pub(crate) fn how(slug: &'static str) -> Line {
    let guide = To {
        section: slug,
        ..To::from(Place::Guide)
    };
    way("How it is counted").to(guide).into()
}

/// The answer of `/v1/statistics`: one number of each, by month.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct All {
    pub as_of: u64,
    /// Up to when it is counted; `null` before the first count.
    pub counted_to: Option<CountedTo>,
    pub asked: Asked,
    /// Why there is no number of sets of relays, in words; `null`: there is one, or nobody knows.
    pub no_whole_month: Option<String>,
    #[serde(flatten)]
    pub each: Each,
    pub hours: Option<Hours>,
}

/// Each statistic of the list, whatever is known of it. It is made by asking for every one, so none can be left out.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Each {
    /// By its word: `counted` or `no_data`.
    #[serde(serialize_with = "by_word")]
    #[schemars(schema_with = "words_and_definitions")]
    statistics: Vec<(&'static str, Stands)>,
    /// Each statistic under its word, in the same months.
    over_time: OverTime,
}

/// What is known of a statistic.
#[derive(Clone, Debug)]
pub enum Stand {
    Counted {
        now: Option<Moved>,
        values: Vec<Option<f64>>,
        /// It was counted on one event in so many; 1: on all.
        one_in: u8,
    },
    NoData,
}

/// The same without the numbers, which stand in the months.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Stands {
    Counted,
    NoData,
}

impl Each {
    /// From the first month on; `stand` is asked for each word of the list.
    pub fn of(
        start: Date,
        read_from: Option<ReadFrom>,
        mut stand: impl FnMut(&'static str) -> Stand,
    ) -> Each {
        let mut statistics = Vec::new();
        let mut counts = Vec::new();
        for one in &STATISTICS {
            let (stands, now, values, one_in) = match stand(one.count.key) {
                Stand::Counted {
                    now,
                    values,
                    one_in,
                } => (Stands::Counted, now, values, one_in),
                Stand::NoData => (Stands::NoData, None, vec![], 1),
            };
            statistics.push((one.count.key, stands));
            counts.push(Course {
                count: one.count.one_in(one_in),
                now,
                values,
            });
        }
        let months = counts.iter().map(|one| one.values.len()).max();
        for course in &mut counts {
            course.values.resize(months.unwrap_or(0).max(1), None);
        }
        let over_time = OverTime {
            start,
            step: Step::Month,
            open: true,
            counts,
            read_from,
        };
        Each {
            statistics,
            over_time,
        }
    }

    /// The statistics of a group in one table, each a line with its link.
    fn table(&self, group: Group) -> Vec<Part> {
        let of_group = STATISTICS.iter().zip(&self.over_time.counts);
        let of_group = of_group.filter(|(one, _)| one.group == group);
        let line =
            |(one, course): (&Statistic, &Course)| self.over_time.line(course, Some(one.place()));
        vec![Part::Table(Table::over_time(
            "By month",
            of_group.map(line).collect(),
        ))]
    }
}

fn by_word<S: Serializer>(all: &[(&'static str, Stands)], out: S) -> Result<S::Ok, S::Error> {
    out.collect_map(all.iter().copied())
}

/// Every word, with its name and how it is counted: `/openapi.json` defines each statistic, and the site takes it from there.
fn words_and_definitions(generator: &mut SchemaGenerator) -> Schema {
    let stands = generator.subschema_for::<Stands>();
    let one = |one: &Statistic| {
        let mut of = stands.clone();
        of.insert("title".to_owned(), one.count.name.into());
        of.insert("description".to_owned(), one.counted.into());
        (one.count.key, of)
    };
    let properties: BTreeMap<&str, Schema> = STATISTICS.iter().map(one).collect();
    let required: Vec<&str> = words().collect();
    json_schema!({ "type": "object", "properties": properties, "required": required })
}

/// The sections of its page, each with the list of the answer that stands in it.
pub const SECTIONS_OF_ALL: &[(&str, &str)] = &[
    ("events", "over_time"),
    ("pubkeys", "over_time"),
    ("copies", "over_time"),
    ("relays", "over_time"),
    ("hours", "hours"),
    ("other-pages", ""),
];

pub fn all(s: &All) -> Page {
    let mut rows = vec![vec![Section::first(vec![s.asked.form(&[AS_OF])])]];
    for (group, id, name) in GROUPS {
        rows.push(vec![Section {
            list: "over_time".to_owned(),
            ..Section::new(id, name, s.each.table(group)).open()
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
        text(" · "),
        text("Reports").to(Place::Kind(1984)),
        text(" · "),
        text("Hashtags, clients, other protocols, hosts of files").to(Place::Tags),
        text(" · "),
        text("How far back we read").to(Place::Installation),
    ];
    rows.push(vec![Section::new(
        "other-pages",
        "On other pages",
        vec![Part::Line(others)],
    )]);
    let read = s
        .each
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
        as_of: AsOf::Now,
        rows,
        groups: vec![],
    }
    .because(s.no_whole_month.as_ref())
    .counted(s.counted_to)
}

/// The answer of `/v1/statistics/NAME`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct One {
    pub as_of: u64,
    /// Up to when it is counted; `null` before the first count.
    pub counted_to: Option<CountedTo>,
    pub asked: Asked,
    /// Its word, one of the list.
    pub statistic: &'static str,
    pub names: Names,
    /// Why there is no number of sets of relays, in words; `null`: there is one, or nobody knows.
    pub no_whole_month: Option<String>,
    pub facts: Vec<Measure>,
    pub over_time: Option<OverTime>,
    /// The first one answers the question.
    #[serde(serialize_with = "by_id")]
    #[schemars(with = "BTreeMap<String, Option<Form>>")]
    pub blocks: Vec<Block>,
}

#[derive(Clone, Debug)]
pub struct Block {
    /// Its word in the JSON (with `_`) and in the address of the page.
    pub id: &'static str,
    pub name: &'static str,
    pub note: Cow<'static, str>,
    /// `None` is "no data".
    pub form: Option<Form>,
    /// Where the whole list stands.
    pub all: Option<To>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum Form {
    /// The head of the column with the names, and the numbers.
    #[serde(serialize_with = "without_head")]
    #[schemars(with = "Counts")]
    Counts(&'static str, Counts),
    /// The parts of a whole, over time.
    Layers(OverTime),
    Hours(Hours),
    Matrix(Matrix),
    Events(List<Row>),
}

fn without_head<S: Serializer>(_: &str, counts: &Counts, out: S) -> Result<S::Ok, S::Error> {
    counts.serialize(out)
}

fn by_id<S: Serializer>(blocks: &[Block], out: S) -> Result<S::Ok, S::Error> {
    let mut map = out.serialize_map(Some(blocks.len()))?;
    for block in blocks {
        map.serialize_entry(&shape::list_of(block.id), &block.form)?;
    }
    map.end()
}

impl Form {
    fn parts(&self, at: At) -> Vec<Part> {
        let part = match self {
            Form::Counts(first, counts) => {
                return counts.parts_of(counts.table(first, at.names, at.now));
            }
            Form::Layers(counts) => counts.layers(),
            Form::Hours(hours) => hours.grid(),
            Form::Matrix(matrix) => matrix.grid(at.names),
            Form::Events(list) => Part::Table(events::table(at, &list.rows, true)),
        };
        vec![part]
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
    fn rows(&self) -> Option<(usize, Total)> {
        match self {
            Form::Counts(_, counts) => Some((counts.rows.len(), counts.total.into())),
            Form::Events(list) => Some((list.rows.len(), list.of())),
            _ => None,
        }
    }
}

/// The sections that the page of a statistic can have, each with its list: every statistic has some of them.
pub const SECTIONS: &[(&str, &str)] = &[
    ("over-time", "over_time"),
    ("families", "blocks.families"),
    ("nips", "blocks.nips"),
    ("relays", "blocks.relays"),
    ("by-kind", "blocks.by_kind"),
    ("now", "blocks.now"),
    ("errors", "blocks.errors"),
    ("pairs", "blocks.pairs"),
    ("largest", "blocks.largest"),
    ("to-first", "blocks.to_first"),
    ("first-relays", "blocks.first_relays"),
    ("months", "blocks.months"),
    ("amounts", "blocks.amounts"),
    ("targets", "blocks.targets"),
    ("services", "blocks.services"),
    ("events", "blocks.events"),
    ("by-events", "blocks.by_events"),
    ("new-and-back", "blocks.new_and_back"),
    ("first", "blocks.first"),
    ("again", "blocks.again"),
    ("first-to-last", "blocks.first_to_last"),
    ("by-followers", "blocks.by_followers"),
    ("hours", "blocks.hours"),
    ("mirrors", "blocks.mirrors"),
    ("in-order", "blocks.in_order"),
    ("reasons", "blocks.reasons"),
    ("sizes", "blocks.sizes"),
];

pub fn one(s: &One) -> Page {
    let at = At {
        names: &s.names,
        now: s.as_of,
    };
    let statistic = STATISTICS.iter().find(|one| one.count.key == s.statistic);
    let section = |block: &Block| {
        let list = format!("blocks.{}", shape::list_of(block.id));
        let form = block.form.as_ref();
        let section = Section::of(block.id, block.name, list, form, |form| form.parts(at));
        let section = if block.note.is_empty() {
            section
        } else {
            section.note(block.note.clone())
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
    if statistic.is_some_and(|one| one.choices.iter().any(|choice| choice.name == AS_OF.name)) {
        facts.push(Part::Line(quiet(AS_OF_WHICH).into()));
    }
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
        title: text(statistic.map_or(s.statistic, |one| one.count.name)).into(),
        about: [text(format!("{what} "))]
            .into_iter()
            .chain(how(s.statistic))
            .collect(),
        as_of: AsOf::Now,
        rows,
        groups: vec![],
    }
    .because(s.no_whole_month.as_ref())
    .counted(s.counted_to)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: an address can name each choice that the form of a statistic has. Source of truth: the list of the statistics.
    #[test]
    fn each_choice_of_a_statistic_has_a_name_in_the_address() {
        for word in words() {
            for name in choices(word) {
                assert!(CHOICES.iter().any(|one| one.name == name), "{word}: {name}");
            }
        }
    }
}
