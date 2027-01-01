//! The forms of data that many answers share: a table of numbers about some things, counts over time, a picture of two
//! things against each other. Each is one JSON form and one table, so a new count is a line, not a page.

use std::borrow::Cow;
use std::collections::BTreeMap;

use bigbrotr_core::Kind;
use bigbrotr_core::doc::sats;
use bigbrotr_core::kinds::Family;
use bigbrotr_core::num;
use bigbrotr_core::time::Date;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use serde_json::{Value as Json, json};

use crate::filter::{Asked, Choice};
use crate::page::{
    Cell, Column, CountedTo, Dot, Fact, Grid, Layers, Line, Message, Order, Part, Role, Section,
    Series, Sign, Step, Table, Text, Where, below, code, no_data, quiet, strong, text, whole,
};
use crate::say::{self, Unit};
use crate::things::{self, Names, RelayState, Standing};
use crate::to::{Place, To};

/// What stands in place of a number that a sample is too small for.
const TOO_FEW: &str = "too few events to say";

/// What is counted: its name in the JSON and on a page, and what its numbers are.
#[derive(Clone, Copy, Debug)]
pub struct Count {
    pub key: &'static str,
    pub name: &'static str,
    /// Small words behind the name or the number: `half of the events within`.
    pub note: &'static str,
    pub unit: Unit,
    /// It was counted on one event in so many; 1: on all.
    pub one_in: u8,
}

impl Count {
    pub const fn new(key: &'static str, name: &'static str) -> Count {
        Count::of(Unit::Count, key, name)
    }

    pub const fn share(key: &'static str, name: &'static str) -> Count {
        Count::of(Unit::Share, key, name)
    }

    pub const fn of(unit: Unit, key: &'static str, name: &'static str) -> Count {
        Count {
            key,
            name,
            note: "",
            unit,
            one_in: 1,
        }
    }

    pub const fn one_in(self, one_in: u8) -> Count {
        Count { one_in, ..self }
    }

    /// `from one event in 16`; empty when all were counted.
    fn sample(self) -> String {
        match self.one_in {
            0 | 1 => String::new(),
            n => format!("from one event in {n}"),
        }
    }

    pub const fn note(self, note: &'static str) -> Count {
        Count { note, ..self }
    }
}

/// Counts that stand on several pages.
pub const SHARE_ONE_RELAY: Count = Count::share("on_one_relay_only", "On one relay only");
pub const BY_MONTH: Count = Count::new("by_month", "By month");
pub const IN_BOTH: Count = Count::new("in_both", "In both");
pub const EVENTS: Count = Count::new("events", "Events");
pub const PUBKEYS: Count = Count::new("pubkeys", "Pubkeys");
pub const RELAYS: Count = Count::new("relays", "Relays");
pub const KINDS: Count = Count::new("kinds", "Kinds");
pub const COPIES: Count = Count::new("copies", "Copies");
pub const ON_NO_OTHER: Count = Count::new("on_no_other_relay", "On no other relay");
pub const NO_LONGER_FOUND: Count = Count::new("no_longer_found", "No longer found");
pub const AVERAGE_COPIES: Count = Count::of(Unit::Average, "copies_per_event", "Copies per event");
pub const DELAY: Count =
    Count::of(Unit::Seconds, "delay_s", "Delay").note("half of the events within");

/// What a row is about.
#[derive(Clone, Debug)]
pub enum Thing {
    Relay(String),
    /// Two or more relays together.
    Relays(Vec<String>),
    /// By its key, hex.
    Pubkey(String),
    Kind(u16),
    Family(Family),
    /// Empty for the kinds that no NIP defines.
    Nip(String),
    Tag(String),
    /// A tag and one of its values.
    Value(String, String),
    /// The same among other things, so with what the tag is: `newyear hashtag`.
    ValueOf(String, String),
    Day(Date),
    Month(Date),
    /// A step of a number: from, to; open at one side with `None`.
    Range(Option<u64>, Option<u64>, Unit),
    /// A word of ours: `newer version`.
    Word(&'static str),
    /// A name that strangers gave: a company, a software.
    Name(String),
    /// So many others together.
    Others(u64),
}

impl Thing {
    fn fields(&self) -> Vec<(&'static str, Json)> {
        match self {
            Thing::Relay(url) => vec![("relay", json!(url))],
            Thing::Relays(urls) => vec![("relays", json!(urls))],
            Thing::Pubkey(key) => vec![("pubkey", json!(key))],
            Thing::Kind(kind) => vec![("kind", json!(kind))],
            Thing::Family(family) => vec![("family", json!(things::family(*family)))],
            Thing::Nip(nip) => vec![("nip", json!(nip))],
            Thing::Tag(name) => vec![("tag", json!(name))],
            Thing::Value(tag, value) | Thing::ValueOf(tag, value) => {
                vec![("tag", json!(tag)), ("value", json!(value))]
            }
            Thing::Day(day) => vec![("day", json!(day.to_string()))],
            Thing::Month(month) => vec![("month", json!(month_key(*month)))],
            Thing::Range(from, to, _) => vec![("from", json!(from)), ("to", json!(to))],
            Thing::Word(words) => vec![("name", json!(key_of(words)))],
            Thing::Name(name) => vec![("name", json!(name))],
            Thing::Others(n) => vec![("others", json!(n))],
        }
    }

    pub(crate) fn line(&self, names: &Names) -> Line {
        match self {
            Thing::Relay(url) => things::relay(url).into(),
            Thing::Relays(urls) => {
                let mut line = Vec::new();
                for (i, url) in urls.iter().enumerate() {
                    line.extend((i > 0).then(|| text(" and ")));
                    line.push(things::relay(url));
                }
                line
            }
            Thing::Pubkey(key) => things::pubkey(names, key).into(),
            Thing::Kind(kind) => things::kind(*kind).into(),
            Thing::Family(family) => text(say::capital(things::family(*family))).into(),
            Thing::Nip(nip) if nip.is_empty() => text("no NIP").into(),
            Thing::Nip(nip) => text(things::nip(nip))
                .to(To::from(Place::Kinds).with("nip", nip.clone()))
                .into(),
            Thing::Tag(name) => things::tag(name),
            Thing::Value(tag, value) => things::value(tag, value).into(),
            Thing::ValueOf(tag, value) => things::value_of(tag, value),
            Thing::Day(day) => text(say::day(*day)).into(),
            Thing::Month(month) => text(say::month(*month)).into(),
            Thing::Range(from, to, unit) => text(say::range(*from, *to, *unit)).into(),
            Thing::Word(words) => text(*words).into(),
            Thing::Name(name) => text(name.clone()).into(),
            Thing::Others(n) => quiet(say::many(*n, "other", "others")).into(),
        }
    }
}

/// `older_than_30_days`, `2021-01`
fn key_of(words: &str) -> String {
    words
        .to_lowercase()
        .replace([' ', '-'], "_")
        .replace(',', "")
}

fn month_key(month: Date) -> String {
    let (year, month, _) = month.ymd();
    format!("{year:04}-{month:02}")
}

/// What stands in a row beside its name.
#[derive(Clone, Debug)]
pub enum Value {
    Number(f64),
    /// Millisats that receipts state. Together they can be more than a number of JSON holds, so there it is a text of digits.
    Msat(i128),
    Thing(Thing),
    Standing(Standing),
    /// Unix seconds.
    At(u64),
    /// Against a time before: 0.55 is 55 % more.
    Change(f64),
    /// By month, from the month of the date; the last month is not over.
    Months(Date, Vec<Option<f64>>),
    /// A share of so few events of a sample that it says nothing.
    TooFew,
    NoData,
}

impl From<u64> for Value {
    fn from(n: u64) -> Value {
        Value::Number(num::float(n))
    }
}

impl From<f64> for Value {
    fn from(n: f64) -> Value {
        Value::Number(n)
    }
}

/// A count as a whole number, a share or an average as it is.
fn number(n: f64, unit: Unit) -> Json {
    match unit {
        Unit::Count | Unit::Bytes => json!(num::whole(n)),
        Unit::Share | Unit::Seconds | Unit::Average => json!(n),
    }
}

impl Value {
    fn json(&self, unit: Unit) -> Json {
        match self {
            Value::Number(n) => number(*n, unit),
            Value::Msat(n) => json!(n.to_string()),
            Value::Thing(thing) => match thing.fields().pop() {
                Some((_, value)) => value,
                None => Json::Null,
            },
            Value::Standing(now) => json!(now),
            Value::At(at) => json!(at),
            Value::Change(ratio) => json!(ratio),
            Value::Months(from, values) => {
                let values = values.iter().map(|n| n.map(|n| number(n, unit)));
                json!({"from": month_key(*from), "values": values.collect::<Vec<_>>()})
            }
            Value::TooFew | Value::NoData => Json::Null,
        }
    }

    fn cell(&self, unit: Unit, names: &Names, as_of: u64) -> Cell {
        match self {
            Value::Number(n) => say::exact(*n, unit).into(),
            Value::Msat(n) => sats(*n).into(),
            Value::Thing(thing) => thing.line(names).into(),
            Value::Standing(now) => things::standing(now, as_of).into(),
            Value::At(at) => say::near(*at, as_of).into(),
            Value::Change(ratio) => say::moved(1e6 * (1.0 + ratio), 1e6, Unit::Count).into(),
            Value::Months(start, values) => Cell::Series(Series {
                start: *start,
                step: Step::Month,
                values: values.clone(),
                unit,
                line: false,
                open: true,
            }),
            Value::TooFew => quiet(TOO_FEW).into(),
            Value::NoData => no_data().into(),
        }
    }
}

/// Some things and their numbers, the largest first or in the order of their steps.
#[derive(Clone, Debug)]
pub struct Counts {
    pub columns: Vec<Count>,
    pub rows: Vec<(Thing, Vec<Value>)>,
    /// Of the whole list; `None`: there are more, and it is not known how many.
    pub total: Option<u64>,
    /// What the first column adds up to with all rows; its rows are parts of it. `None` when they are not.
    pub whole: Option<u64>,
    /// The numbers can be too high by some events that are stored twice for a while.
    pub approximate: bool,
    /// The number of the first row that stands here, from 1.
    pub first: u64,
    pub next: Option<String>,
}

impl Counts {
    /// All rows of a list, each with one number, parts of `whole`.
    pub fn parts(count: Count, rows: Vec<(Thing, u64)>, all: u64) -> Counts {
        Counts {
            columns: vec![count],
            total: Some(whole(rows.len())),
            rows: rows
                .into_iter()
                .map(|(thing, n)| (thing, vec![n.into()]))
                .collect(),
            whole: Some(all),
            approximate: false,
            first: 1,
            next: None,
        }
    }

    /// The first rows of a list of `total`.
    pub fn first(
        columns: Vec<Count>,
        rows: Vec<(Thing, Vec<Value>)>,
        total: impl Into<Option<u64>>,
    ) -> Counts {
        Counts {
            columns,
            rows,
            total: total.into(),
            whole: None,
            approximate: false,
            first: 1,
            next: None,
        }
    }

    /// The first column has parts of `all`.
    pub fn of(self, all: u64) -> Counts {
        Counts {
            whole: Some(all),
            ..self
        }
    }

    /// The table, and under it which of its numbers come from a sample.
    pub(crate) fn parts_of(&self, table: Table) -> Vec<Part> {
        let of = |one_in: u8| {
            let columns = self.columns.iter().filter(|one| one.one_in == one_in);
            let names: Vec<&str> = columns.map(|one| one.name).collect();
            names.join(", ")
        };
        let sampled = self.columns.iter().find(|one| !one.sample().is_empty());
        let mut parts = vec![Part::Table(table)];
        parts.extend(sampled.map(|one| {
            let words = format!("{}: {}.", of(one.one_in), one.sample());
            Part::Line(quiet(words).into())
        }));
        parts
    }

    /// `name` is the head of the first column.
    pub(crate) fn table(&self, name: &str, names: &Names, as_of: u64) -> Table {
        let row = |(thing, values): &(Thing, Vec<Value>)| -> Vec<Cell> {
            let mut cells = vec![thing.line(names).into()];
            for (i, (value, count)) in values.iter().zip(&self.columns).enumerate() {
                let cell = match value {
                    Value::Number(n) if self.approximate => {
                        say::count(say::rounded(num::whole(*n))).into()
                    }
                    value => value.cell(count.unit, names, as_of),
                };
                cells.push(cell);
                match (i, self.whole, value) {
                    (0, Some(all), Value::Number(n)) => {
                        let share = n / num::float(all.max(1));
                        cells.extend([say::share(share).into(), Cell::Bar(n / self.most())]);
                    }
                    (0, Some(_), _) => cells.extend([vec![].into(), vec![].into()]),
                    _ => {}
                }
            }
            cells
        };
        let mut columns = vec![Column::new(name, Role::Words)];
        let order = (0..self.columns.len()).find(|i| self.is_ordered(*i));
        for (i, count) in self.columns.iter().enumerate() {
            let is_first = i == 0 && self.whole.is_none();
            let is_time =
                |row: &(Thing, Vec<Value>)| matches!(row.1.get(i), Some(Value::Months(..)));
            let role = match i {
                _ if self.rows.iter().any(is_time) => Role::Time,
                0 if is_first => Role::Main,
                0..3 => Role::Side,
                _ => Role::Less,
            };
            let is_number = |row: &(Thing, Vec<Value>)| {
                matches!(
                    row.1.get(i),
                    Some(Value::Number(_) | Value::Msat(_) | Value::At(_) | Value::Change(_))
                )
            };
            columns.push(Column {
                right: self.rows.iter().any(is_number),
                order: (self.whole.is_none() && order == Some(i)).then_some(Order::Down),
                ..match self.approximate {
                    true => Column::new(format!("{}, about", count.name), role),
                    false => Column::new(count.name, role),
                }
            });
            if i == 0 && self.whole.is_some() {
                let share = Column::number("Share", Role::Main);
                columns.extend([share, Column::new("", Role::Bar)]);
            }
        }
        Table::new(columns, self.rows.iter().map(row).collect())
    }

    /// `400 wrong signature, 12 wrong id`
    pub(crate) fn in_words(&self) -> String {
        let row = |(thing, values): &(Thing, Vec<Value>)| match values.first() {
            Some(Value::Number(n)) => {
                let name = crate::page::words(&thing.line(&Names::new()));
                Some(format!("{} {name}", say::count(num::whole(*n))))
            }
            _ => None,
        };
        let rows: Vec<String> = self.rows.iter().filter_map(row).collect();
        rows.join(", ")
    }

    /// The numbers of one column.
    fn numbers(&self, column: usize) -> impl Iterator<Item = f64> {
        self.rows
            .iter()
            .filter_map(move |(_, values)| match values.get(column) {
                Some(Value::Number(n)) => Some(*n),
                _ => None,
            })
    }

    fn most(&self) -> f64 {
        self.numbers(0).fold(f64::MIN_POSITIVE, f64::max)
    }

    fn is_ordered(&self, column: usize) -> bool {
        self.numbers(column).count() > 1 && self.numbers(column).is_sorted_by(|a, b| a >= b)
    }
}

/// A row as an object: what it is about, then its numbers.
struct Row<'r>(&'r Counts, &'r (Thing, Vec<Value>));

impl Serialize for Row<'_> {
    fn serialize<S: Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        let mut map = out.serialize_map(None)?;
        let (thing, values) = self.1;
        for (key, value) in thing.fields() {
            map.serialize_entry(key, &value)?;
        }
        for (count, value) in self.0.columns.iter().zip(values) {
            map.serialize_entry(count.key, &value.json(count.unit))?;
        }
        map.end()
    }
}

/// Each number that comes from a sample, with one event in how many.
fn sample<'c, M: SerializeMap>(
    map: &mut M,
    counts: impl Iterator<Item = &'c Count>,
) -> Result<(), M::Error> {
    let sampled = counts.filter(|one| !one.sample().is_empty());
    let sampled: BTreeMap<&str, u8> = sampled.map(|one| (one.key, one.one_in)).collect();
    match sampled.is_empty() {
        true => Ok(()),
        false => map.serialize_entry("sample", &sampled),
    }
}

impl Serialize for Counts {
    fn serialize<S: Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        let rows: Vec<Row> = self.rows.iter().map(|row| Row(self, row)).collect();
        let mut map = out.serialize_map(None)?;
        map.serialize_entry("total", &self.total)?;
        if let Some(whole) = self.whole {
            map.serialize_entry("whole", &whole)?;
        }
        if self.approximate {
            map.serialize_entry("approximate", &true)?;
        }
        sample(&mut map, self.columns.iter())?;
        map.serialize_entry("first", &self.first)?;
        map.serialize_entry("rows", &rows)?;
        map.serialize_entry("next", &self.next)?;
        map.end()
    }
}

/// A number now and at the time before: the 30 days before these, the last month that is over.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
pub struct Moved {
    pub now: f64,
    pub before: Option<f64>,
}

impl Moved {
    pub fn new(now: f64, before: f64) -> Moved {
        Moved {
            now,
            before: Some(before),
        }
    }

    /// `+6.3 %`; empty when nothing is known of the time before.
    pub(crate) fn change(self, unit: Unit) -> String {
        let change = |before| say::moved(self.now, before, unit);
        self.before.map_or(String::new(), change)
    }
}

/// One count over time. `None` is a time without data.
#[derive(Clone, Debug)]
pub struct Course {
    pub count: Count,
    pub now: Option<Moved>,
    pub values: Vec<Option<f64>>,
}

/// Several counts on the same days or months.
#[derive(Clone, Debug)]
pub struct OverTime {
    pub start: Date,
    pub step: Step,
    /// The last step is not over.
    pub open: bool,
    pub counts: Vec<Course>,
    /// From which relays these are, where that matters.
    pub read_from: Option<ReadFrom>,
}

/// The relays of which all events of the last whole month were read, and how much these weigh: a relay weighs its share
/// of the copies found in the last 30 days.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
pub struct ReadFrom {
    pub relays: u64,
    pub of: u64,
    pub share_of_events: f64,
}

impl ReadFrom {
    pub(crate) fn words(self) -> String {
        let share = say::share(self.share_of_events);
        let relays = [self.relays, self.of].map(say::count).join(" of ");
        format!("From {relays} relays, which have {share} of the events.")
    }
}

impl OverTime {
    fn series(&self, course: &Course) -> Series {
        Series {
            start: self.start,
            step: self.step,
            values: course.values.clone(),
            unit: course.count.unit,
            line: course.count.unit != Unit::Count,
            open: self.open,
        }
    }

    /// All counts in one table, and under it from which relays they are.
    pub(crate) fn table(&self, first: &str) -> Vec<Part> {
        let lines = self.counts.iter().map(|one| self.line(one, None));
        let mut parts = vec![Part::Table(Table::over_time(first, lines.collect()))];
        parts.extend(
            self.read_from
                .map(|read| Part::Line(vec![quiet(read.words())])),
        );
        parts
    }

    /// The line of one count, with the place that its name opens.
    pub(crate) fn line(&self, course: &Course, to: Option<Place>) -> (Line, Line, String, Series) {
        let Count {
            name, note, unit, ..
        } = course.count;
        let mut name = vec![match to {
            Some(place) => text(name).to(place),
            None => text(name),
        }];
        for words in [note.to_owned(), course.count.sample()] {
            if !words.is_empty() {
                name.push(below(format!(" {words}")));
            }
        }
        let now = course
            .now
            .map_or_else(no_data, |moved| text(say::exact(moved.now, unit)));
        let change = course.now.map_or(String::new(), |moved| moved.change(unit));
        (name, now.into(), change, self.series(course))
    }

    /// Of one count alone, with a scale.
    pub(crate) fn chart(&self) -> Vec<Part> {
        let parts = self.counts.iter();
        parts.map(|one| Part::Chart(self.series(one))).collect()
    }

    /// The counts as parts of one whole.
    pub(crate) fn layers(&self) -> Part {
        let len = self.counts.first().map_or(0, |course| course.values.len());
        let step = |i: usize| {
            let values = self
                .counts
                .iter()
                .map(|c| c.values.get(i).copied().flatten());
            values.collect::<Option<Vec<f64>>>()
        };
        let values: Vec<_> = (0..len).map(step).collect();
        if values.iter().all(Option::is_none) {
            return Part::Line(no_data().into());
        }
        Part::Layers(Layers {
            start: self.start,
            step: self.step,
            names: self.counts.iter().map(|c| c.count.name).collect(),
            values,
        })
    }
}

impl Serialize for OverTime {
    fn serialize<S: Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        struct Step_<'o>(&'o OverTime, usize);
        impl Serialize for Step_<'_> {
            fn serialize<S: Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
                let date = crate::page::nth(self.0.start, self.0.step, self.1);
                let mut map = out.serialize_map(None)?;
                match self.0.step {
                    Step::Day => map.serialize_entry("day", &date.to_string())?,
                    Step::Month => map.serialize_entry("month", &month_key(date))?,
                }
                for course in &self.0.counts {
                    let value = course.values.get(self.1).copied().flatten();
                    let value = value.map(|n| number(n, course.count.unit));
                    map.serialize_entry(course.count.key, &value)?;
                }
                map.end()
            }
        }
        struct Now<'o>(&'o OverTime);
        impl Serialize for Now<'_> {
            fn serialize<S: Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
                out.collect_map(self.0.counts.iter().map(|one| (one.count.key, one.now)))
            }
        }
        let len = self.counts.iter().map(|one| one.values.len()).max();
        let rows: Vec<Step_> = (0..len.unwrap_or(0)).map(|i| Step_(self, i)).collect();
        let mut map = out.serialize_map(None)?;
        map.serialize_entry("now", &Now(self))?;
        map.serialize_entry("open", &self.open)?;
        map.serialize_entry("read_from", &self.read_from)?;
        sample(&mut map, self.counts.iter().map(|one| &one.count))?;
        map.serialize_entry("rows", &rows)?;
        map.end()
    }
}

/// Events by hour of the week, UTC: 168 numbers, the first is Monday, 00:00 to 01:00.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Hours(pub Vec<u64>);

const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

impl Hours {
    pub(crate) fn grid(&self) -> Part {
        let row = |(name, hours): (&&str, &[u64])| {
            let dots = hours.iter().map(|n| Dot::Amount(num::float(*n)));
            ((*name).to_owned(), dots.collect())
        };
        Part::Grid(Grid {
            columns: (0..24).map(|hour| hour.to_string()).collect(),
            rows: DAYS.iter().zip(self.0.chunks(24)).map(row).collect(),
        })
    }
}

/// A share for each row and each column. The columns are the relays of the rows, or the months after that of the row;
/// a row ends where nothing can be known yet.
#[derive(Clone, Debug)]
pub struct Matrix {
    pub rows: Vec<(Thing, Vec<Option<f64>>)>,
}

impl Matrix {
    pub(crate) fn grid(&self, names: &Names) -> Part {
        let most = self.rows.iter().map(|(_, values)| values.len()).max();
        let most = most.unwrap_or(0);
        let row = |(i, (thing, values)): (usize, &(Thing, Vec<Option<f64>>))| {
            let is_relay = matches!(thing, Thing::Relay(_));
            let name = crate::page::words(&thing.line(names));
            let name = if is_relay {
                format!("{} {name}", i + 1)
            } else {
                name
            };
            let dot = |at: usize| match values.get(at) {
                _ if is_relay && at == i => Dot::Nothing,
                Some(Some(share)) => Dot::Amount(*share),
                Some(None) => Dot::NoData,
                None => Dot::Nothing,
            };
            (name, (0..most).map(dot).collect())
        };
        Part::Grid(Grid {
            columns: (1..=most).map(|n| n.to_string()).collect(),
            rows: self.rows.iter().enumerate().map(row).collect(),
        })
    }
}

impl Serialize for Matrix {
    fn serialize<S: Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        out.collect_seq(self.rows.iter().map(|(thing, values)| {
            let mut row: serde_json::Map<String, Json> = serde_json::Map::new();
            let fields = thing.fields().into_iter();
            row.extend(fields.map(|(key, value)| (key.to_owned(), value)));
            row.insert("shares".to_owned(), json!(values));
            row
        }))
    }
}

/// One fact that is a number: `In 30 days 2,466,140 +6.3 %`.
#[derive(Clone, Debug)]
pub struct Measure {
    pub count: Count,
    pub now: Option<Moved>,
    /// What the number is of: the day of the highest one, the pubkey with the most.
    pub of: Option<Thing>,
}

impl Measure {
    pub(crate) fn fact(&self, names: &Names, is_first: bool) -> Fact {
        let sample = self.count.sample();
        let Some(moved) = self.now else {
            let none = match sample.is_empty() {
                true => no_data(),
                false => quiet(TOO_FEW),
            };
            return Fact::new(self.count.name, none);
        };
        let amount = say::exact(moved.now, self.count.unit);
        let amount = if is_first {
            strong(amount)
        } else {
            text(amount)
        };
        let mut more: Line = Vec::new();
        for words in [
            moved.change(self.count.unit),
            self.count.note.to_owned(),
            sample,
        ] {
            if !words.is_empty() {
                more.extend((!more.is_empty()).then(|| quiet(" ")));
                more.push(quiet(words));
            }
        }
        if let Some(of) = &self.of {
            more.extend((!more.is_empty()).then(|| quiet(", ")));
            more.extend(of.line(names));
        }
        Fact::new(self.count.name, amount).more(more)
    }
}

impl Serialize for Measure {
    fn serialize<S: Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        let mut map = out.serialize_map(None)?;
        map.serialize_entry("name", self.count.key)?;
        let value = |n: f64| number(n, self.count.unit);
        map.serialize_entry("now", &self.now.map(|moved| value(moved.now)))?;
        map.serialize_entry("before", &self.now.and_then(|m| m.before).map(value))?;
        sample(&mut map, std::iter::once(&self.count))?;
        for (key, value) in self.of.iter().flat_map(Thing::fields) {
            if key != "name" {
                map.serialize_entry(key, &value)?;
            }
        }
        map.end()
    }
}

/// Each is written by hand, as its rows have the names of what was counted: the description says what stands in all of them.
macro_rules! described {
    ($($name:ident: $schema:tt;)*) => {$(
        impl JsonSchema for $name {
            fn schema_name() -> Cow<'static, str> {
                stringify!($name).into()
            }

            fn json_schema(_: &mut SchemaGenerator) -> Schema {
                json_schema!($schema)
            }
        }
    )*};
}

described! {
    CountedTo: {
        "type": "string",
        "description": "A day, `2026-12-31`; while the first day is not over, a time of it, `2027-01-01T10:15:00Z`.",
    };
    Counts: {
        "type": "object",
        "required": ["total", "first", "rows", "next"],
        "properties": {
            "total": {"type": ["integer", "null"], "description": "Of the whole list; null when it is not known."},
            "whole": {"type": "integer", "description": "What the first number adds up to with all rows."},
            "approximate": {"type": "boolean", "description": "The numbers are not exact: they can be too high by some events that are stored twice for a while, or are made from a sample. Left out where they are exact."},
            "sample": {"type": "object", "description": "The numbers that were counted on one event in so many, by their names; left out where all events were counted.", "additionalProperties": {"type": "integer"}},
            "first": {"type": "integer", "description": "The number of the first row that stands here, from 1."},
            "rows": {"type": "array", "items": {"type": "object", "properties": {}}},
            "next": {
                "type": ["string", "null"],
                "description": "What to ask for as `after` to get the rows behind these; `null` at the end.",
            },
        },
    };
    OverTime: {
        "type": "object",
        "required": ["now", "open", "read_from", "rows"],
        "properties": {
            "now": {"type": "object", "description": "Each number now and at the time before."},
            "open": {"type": "boolean", "description": "The last day or month is not over."},
            "read_from": {"type": ["object", "null"], "description": "From which relays these are, where that matters."},
            "sample": {"type": "object", "description": "The numbers that were counted on one event in so many, by their names; left out where all events were counted.", "additionalProperties": {"type": "integer"}},
            "rows": {
                "type": "array",
                "description": "A day or a month, and its numbers; `null` is a time without data.",
                "items": {"type": "object", "properties": {}},
            },
        },
    };
    Matrix: {"type": "array", "items": {"type": "object", "properties": {}}};
    Measure: {
        "type": "object",
        "required": ["name", "now", "before"],
        "properties": {
            "name": {"type": "string"},
            "now": {"type": ["number", "null"]},
            "before": {"type": ["number", "null"]},
            "sample": {"type": "object", "description": "One event in so many was counted; left out where all were. Then `now` is `null` where so few events say nothing.", "additionalProperties": {"type": "integer"}},
        },
    };
}

/// What a table needs to print its things: the names of the pubkeys, and the time from which `3 h ago` counts.
#[derive(Clone, Copy)]
pub(crate) struct At<'a> {
    pub names: &'a Names,
    pub now: u64,
}

impl At<'_> {
    /// The section of a table of numbers; `null` says "No data". `first` is the head of the column with the names.
    /// The list stands in the JSON under `id`.
    pub(crate) fn counts(
        self,
        id: &'static str,
        name: &'static str,
        first: &str,
        counts: &Option<Counts>,
    ) -> Section {
        Section::of(id, name, list_of(id), counts.as_ref(), |counts| {
            counts.parts_of(counts.table(first, self.names, self.now))
        })
    }

    /// The same for the first rows of a list, with how many there are and, when there are more, the way to them.
    pub(crate) fn first_of(
        self,
        id: &'static str,
        name: &'static str,
        first: &str,
        counts: &Option<Counts>,
        all: impl Into<To>,
    ) -> Section {
        let section = self.counts(id, name, first, counts);
        match counts {
            Some(counts) => section.all(counts.rows.len(), counts.total, all),
            None => section,
        }
    }
}

/// A place that is one list: what can be chosen, and the rows.
pub(crate) struct Listed<'a> {
    pub place: Place,
    pub asked: &'a Asked,
    pub choices: &'a [Choice],
    pub id: &'static str,
    pub name: &'static str,
    /// The head of the column with the names.
    pub first: &'a str,
}

impl Listed<'_> {
    /// `None`: nothing is counted.
    pub(crate) fn section(&self, at: At, counts: &Option<Counts>) -> Section {
        let form = self.asked.form(self.choices);
        let Some(counts) = counts else {
            let none = Part::Line(vec![no_data()]);
            return Section::new(self.id, self.name, vec![form, none]).open();
        };
        let mut parts = vec![form];
        if counts.rows.is_empty() && self.asked.0.is_empty() {
            parts.push(Part::Line(vec![no_data()]));
        } else if counts.rows.is_empty() {
            let all = text("All").to(self.place.clone());
            let nothing = text("Nothing here is like this.");
            parts.push(Message::nothing(nothing, vec![all.into()]));
        } else {
            let next = self.asked.next(self.place.clone(), &counts.next);
            let table = counts.table(self.first, at.names, at.now);
            parts.extend(counts.parts_of(table.pages(counts.first, counts.total, next)));
        }
        Section {
            list: list_of(self.id),
            ..Section::new(self.id, self.name, parts)
        }
        .count(counts.total)
        .open()
    }
}

/// The event that this installation signed about the thing of the page (NIP-66, NIP-85).
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Signed {
    pub event: crate::event::Signed,
    /// The relay of this installation, where clients read it.
    pub relay: String,
}

impl Signed {
    pub(crate) fn section(&self, at: At) -> Section {
        let kind = self.event.kind;
        let signed = say::minute(self.event.created_at, at.now);
        let guide = To {
            section: "in-a-client",
            ..To::from(Place::Guide)
        };
        let facts = vec![
            Fact::new("Signed", signed),
            Fact::new("Author", things::pubkey(at.names, &self.event.pubkey)),
            Fact::new("Kind", things::kind(kind)).more(quiet(things::nip(Kind(kind).nip()))),
            Fact::new("Read it at", code(self.relay.clone())),
            Fact::new("In a client", text("How to use it").to(guide)),
        ];
        let json = Part::Text(Text::Code(crate::event::json(&self.event)));
        Section::new("signed", "Signed event", vec![json, Part::Facts(facts)])
            .note("These facts, for a client.")
    }
}

/// The name in the JSON of what stands in the section `id`.
pub(crate) fn list_of(id: &str) -> String {
    id.replace('-', "_")
}

/// The section "Over time", by month.
pub(crate) fn over_time(counts: &Option<OverTime>) -> Section {
    let counts = counts.as_ref();
    Section::of("over-time", "Over time", "over_time", counts, |counts| {
        counts.table("By month")
    })
}

/// A day in the JSON: `2026-12-30`.
pub(crate) fn day<S: Serializer>(day: &Date, out: S) -> Result<S::Ok, S::Error> {
    out.collect_str(day)
}

/// The same, or `null`.
pub(crate) fn some_day<S: Serializer>(day: &Option<Date>, out: S) -> Result<S::Ok, S::Error> {
    day.map(|day| day.to_string()).serialize(out)
}

/// A month in the JSON: `2026-12`.
pub(crate) fn month<S: Serializer>(month: &Date, out: S) -> Result<S::Ok, S::Error> {
    out.serialize_str(&month_key(*month))
}

/// The states that the relays of a field are in.
pub trait State: Copy + Ord + Serialize + 'static {
    const ALL: &'static [Self];
}

/// The field in the JSON: how many relays are in each state.
pub(crate) fn numbers<T: State, S: Serializer>(
    relays: &Option<Vec<T>>,
    out: S,
) -> Result<S::Ok, S::Error> {
    let numbers = relays.as_ref().map(|relays| {
        let mut numbers: BTreeMap<T, u64> = T::ALL.iter().map(|state| (*state, 0)).collect();
        relays
            .iter()
            .for_each(|state| *numbers.entry(*state).or_default() += 1);
        numbers
    });
    numbers.serialize(out)
}

/// Whether a relay has one event or more of a kind, of a tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Has {
    Found,
    NotFound,
    NotChecked,
}

impl State for RelayState {
    const ALL: &'static [RelayState] = &RelayState::ALL;
}

impl State for Has {
    const ALL: &'static [Has] = &[Has::Found, Has::NotFound, Has::NotChecked];
}

/// The field of the relays that have it.
pub(crate) fn found(relays: &Option<Vec<Has>>) -> Part {
    let Some(relays) = relays else {
        return Part::Line(vec![text("Relays: "), no_data()]);
    };
    let sign = |found: &Has| match found {
        Has::Found => Sign::Yes,
        Has::NotFound => Sign::No,
        Has::NotChecked => Sign::Unknown,
    };
    Part::Where(Where {
        relays: relays.iter().map(sign).collect(),
        key: vec![
            (Sign::Yes, "found", None),
            (Sign::No, "not found", None),
            (Sign::Unknown, "not checked", None),
        ],
        small: false,
    })
}

/// `Events 134,011,743  22.9 % of all`
pub(crate) fn all_time(events: u64, share: Option<f64>) -> Fact {
    let share = share.map(|share| quiet(format!("{} of all", say::share(share))));
    Fact::number("Events", events, "", "").more(share.into_iter().collect::<Line>())
}

pub(crate) fn in_30_days(events: Option<Moved>) -> Fact {
    Fact::of("In 30 days", events, |moved| {
        Fact::new("In 30 days", say::exact(moved.now, Unit::Count))
            .more(quiet(moved.change(Unit::Count)))
    })
}

/// `Pubkeys 2,904,118  188,402 in 30 days`
pub(crate) fn of_which(name: &'static str, all: Option<u64>, in_30_days: Option<u64>) -> Fact {
    Fact::of(name, all, |all| {
        let recent = in_30_days.map(|n| quiet(format!("{} in 30 days", say::count(n))));
        Fact::new(name, say::count(all)).more(recent.into_iter().collect::<Line>())
    })
}

/// `Copies per event 4.3 on average; 27.3 % are on one relay only`
pub(crate) fn copies(average: Option<f64>, on_one_relay_only: Option<f64>) -> Fact {
    Fact::of("Copies per event", average, |average| {
        let alone = on_one_relay_only.map_or(String::new(), |share| {
            format!("; {} are on one relay only", say::share(share))
        });
        Fact::new("Copies per event", format!("{average:.1}"))
            .more(quiet(format!("on average{alone}")))
    })
}
