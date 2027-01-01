//! The forms of data that many answers share: a table of numbers about some things, counts over time, a picture of two
//! things against each other. Each is one JSON form and one table, so a new count is a line, not a page.

use bigbrotr_core::Kind;
use bigbrotr_core::kinds::Family;
use bigbrotr_core::num;
use bigbrotr_core::time::Date;
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use serde_json::{Value as Json, json};

use crate::page::{
    Cell, Column, Dot, Fact, Grid, Layers, Line, Order, Part, Role, Section, Series, Step, Table,
    Text, code, no_data, quiet, strong, text, whole,
};
use crate::say::{self, Unit};
use crate::things::{self, Names, Standing};
use crate::to::{Place, To};

/// What is counted: its name in the JSON and on a page, and what its numbers are.
#[derive(Clone, Copy, Debug)]
pub struct Count {
    pub key: &'static str,
    pub name: &'static str,
    /// Small words behind the name or the number: `half of the events within`.
    pub note: &'static str,
    pub unit: Unit,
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
        }
    }

    pub const fn note(self, note: &'static str) -> Count {
        Count { note, ..self }
    }
}

/// Counts that stand on several pages.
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
    Tag(String),
    /// A tag and one of its values.
    Value(String, String),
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
            Thing::Tag(name) => vec![("tag", json!(name))],
            Thing::Value(tag, value) => vec![("tag", json!(tag)), ("value", json!(value))],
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
            Thing::Tag(name) => things::tag(name),
            Thing::Value(tag, value) => things::value(tag, value).into(),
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
    Thing(Thing),
    Standing(Standing),
    /// Unix seconds.
    At(u64),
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
            Value::Thing(thing) => match thing.fields().pop() {
                Some((_, value)) => value,
                None => Json::Null,
            },
            Value::Standing(now) => json!(now),
            Value::At(at) => json!(at),
            Value::NoData => Json::Null,
        }
    }

    fn cell(&self, unit: Unit, names: &Names, as_of: u64) -> Cell {
        match self {
            Value::Number(n) => say::exact(*n, unit).into(),
            Value::Thing(thing) => thing.line(names).into(),
            Value::Standing(now) => things::standing(now, as_of).into(),
            Value::At(at) => say::near(*at, as_of).into(),
            Value::NoData => no_data().into(),
        }
    }
}

/// Some things and their numbers, the largest first or in the order of their steps.
#[derive(Clone, Debug)]
pub struct Counts {
    pub columns: Vec<Count>,
    pub rows: Vec<(Thing, Vec<Value>)>,
    /// Of the whole list.
    pub total: u64,
    /// What the first column adds up to with all rows; its rows are parts of it. `None` when they are not.
    pub whole: Option<u64>,
    pub next: Option<String>,
}

impl Counts {
    /// All rows of a list, each with one number, parts of `whole`.
    pub fn parts(count: Count, rows: Vec<(Thing, u64)>, all: u64) -> Counts {
        Counts {
            columns: vec![count],
            total: whole(rows.len()),
            rows: rows
                .into_iter()
                .map(|(thing, n)| (thing, vec![n.into()]))
                .collect(),
            whole: Some(all),
            next: None,
        }
    }

    /// The first rows of a list of `total`.
    pub fn first(columns: Vec<Count>, rows: Vec<(Thing, Vec<Value>)>, total: u64) -> Counts {
        Counts {
            columns,
            rows,
            total,
            whole: None,
            next: None,
        }
    }

    /// `name` is the head of the first column.
    pub(crate) fn table(&self, name: &str, names: &Names, as_of: u64) -> Table {
        let row = |(thing, values): &(Thing, Vec<Value>)| -> Vec<Cell> {
            let mut cells = vec![thing.line(names).into()];
            for (i, (value, count)) in values.iter().zip(&self.columns).enumerate() {
                cells.push(value.cell(count.unit, names, as_of));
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
        for (i, count) in self.columns.iter().enumerate() {
            let is_first = i == 0 && self.whole.is_none();
            let role = if is_first { Role::Main } else { Role::Side };
            let is_number = |row: &(Thing, Vec<Value>)| {
                matches!(row.1.get(i), Some(Value::Number(_) | Value::At(_)))
            };
            columns.push(Column {
                right: self.rows.iter().any(is_number),
                order: (is_first && self.is_ordered()).then_some(Order::Down),
                ..Column::new(count.name, role)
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

    /// The first number of each row that has one.
    fn firsts(&self) -> impl Iterator<Item = f64> {
        self.rows
            .iter()
            .filter_map(|(_, values)| match values.first() {
                Some(Value::Number(n)) => Some(*n),
                _ => None,
            })
    }

    fn most(&self) -> f64 {
        self.firsts().fold(f64::MIN_POSITIVE, f64::max)
    }

    fn is_ordered(&self) -> bool {
        self.firsts().count() > 1 && self.firsts().is_sorted_by(|a, b| a >= b)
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

impl Serialize for Counts {
    fn serialize<S: Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        let rows: Vec<Row> = self.rows.iter().map(|row| Row(self, row)).collect();
        let mut map = out.serialize_map(None)?;
        map.serialize_entry("total", &self.total)?;
        if let Some(whole) = self.whole {
            map.serialize_entry("whole", &whole)?;
        }
        map.serialize_entry("rows", &rows)?;
        map.serialize_entry("next", &self.next)?;
        map.end()
    }
}

/// A number now and at the time before: the 30 days before these, the last month that is over.
#[derive(Clone, Copy, Debug, Serialize)]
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
#[derive(Clone, Copy, Debug, Serialize)]
pub struct ReadFrom {
    pub relays: u64,
    pub of: u64,
    pub share_of_events: f64,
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
        let row = |course: &Course| {
            let mut name = vec![text(course.count.name)];
            if !course.count.note.is_empty() {
                name.push(quiet(format!(" {}", course.count.note)));
            }
            let unit = course.count.unit;
            let now = course
                .now
                .map_or(String::new(), |m| say::exact(m.now, unit));
            let change = course.now.map_or(String::new(), |m| m.change(unit));
            (name, now, change, self.series(course))
        };
        let table = Table::over_time(first, self.counts.iter().map(row).collect());
        let mut parts = vec![Part::Table(table)];
        parts.extend(self.read_from.map(|read| {
            let share = say::share(read.share_of_events);
            let relays = [read.relays, read.of].map(say::count).join(" of ");
            let words = format!("From {relays} relays, which have {share} of the events.");
            Part::Line(vec![quiet(words)])
        }));
        parts
    }

    /// Of one count alone, with a scale.
    pub(crate) fn chart(&self) -> Vec<Part> {
        let charts = self.counts.iter().map(|one| Part::Chart(self.series(one)));
        charts.collect()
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
        Part::Layers(Layers {
            start: self.start,
            step: self.step,
            names: self.counts.iter().map(|c| c.count.name).collect(),
            values: (0..len).map(step).collect(),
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
        map.serialize_entry("rows", &rows)?;
        map.end()
    }
}

/// Events by hour of the week, UTC: 168 numbers, the first is Monday, 00:00 to 01:00.
#[derive(Clone, Debug, Serialize)]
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
        let Some(moved) = self.now else {
            return Fact::new(self.count.name, no_data());
        };
        let amount = say::exact(moved.now, self.count.unit);
        let amount = if is_first {
            strong(amount)
        } else {
            text(amount)
        };
        let mut more: Line = Vec::new();
        for words in [moved.change(self.count.unit), self.count.note.to_owned()] {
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
        for (key, value) in self.of.iter().flat_map(Thing::fields) {
            if key != "name" {
                map.serialize_entry(key, &value)?;
            }
        }
        map.end()
    }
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
            vec![Part::Table(counts.table(first, self.names, self.now))]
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

/// The event that this installation signed about the thing of the page (NIP-66, NIP-85).
#[derive(Clone, Debug, Serialize)]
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

/// A month in the JSON: `2026-12`.
pub(crate) fn month<S: Serializer>(month: &Date, out: S) -> Result<S::Ok, S::Error> {
    out.serialize_str(&month_key(*month))
}
