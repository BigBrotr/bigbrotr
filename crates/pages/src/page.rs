//! A page: what it is called, and its parts in rows. It holds words that are ready to read, signs and links, and says
//! nothing of tags, classes, columns or colours: those belong to `html` and `text`.

use bigbrotr_core::num;
use bigbrotr_core::time::Date;
use serde::Serialize;

use crate::filter::AS_OF;
use crate::list::Total;
use crate::say::{self, Unit};
use crate::to::To;

pub struct Page {
    pub to: To,
    pub title: Line,
    /// One line about the thing.
    pub about: Line,
    pub as_of: AsOf,
    /// What answers first.
    pub rows: Rows,
    /// The rest of a long page, in the order in which one asks.
    pub groups: Vec<Group>,
}

/// One to three sections stand side by side; where there is no room, one after the other.
pub type Rows = Vec<Vec<Section>>;

/// Sections that answer one question.
pub struct Group {
    pub id: &'static str,
    /// `What it writes`
    pub name: &'static str,
    pub rows: Rows,
}

/// The time of what a page shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsOf {
    Now,
    Day(Date),
    Counted(CountedTo),
    /// The first count is not made.
    NotCounted,
}

/// Up to when something is counted. In JSON `2026-12-31`, or `2027-01-01T10:15:00Z` while that day is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(into = "String")]
pub enum CountedTo {
    /// To its end.
    Day(Date),
    /// To this second of the day, before the first day is closed.
    Open(Date, u64),
}

impl CountedTo {
    pub(crate) fn words(self) -> String {
        match self {
            CountedTo::Day(day) => say::day(day),
            CountedTo::Open(day, until) => format!("{}, {}", say::day(day), say::hour(until)),
        }
    }
}

impl From<CountedTo> for String {
    fn from(to: CountedTo) -> String {
        match to {
            CountedTo::Day(day) => day.to_string(),
            CountedTo::Open(day, until) => format!("{day}T{}Z", say::clock(until)),
        }
    }
}

/// When the first number is there: the open day is counted too.
pub const FIRST_COUNT: &str = "the first numbers come some minutes after the start";

impl AsOf {
    /// Empty for now.
    pub fn words(self) -> String {
        match self {
            AsOf::Now => String::new(),
            AsOf::Day(day) => format!("As of {}", say::day(day)),
            AsOf::Counted(to) => format!("As of {}", to.words()),
            AsOf::NotCounted => format!("Nothing is counted yet: {FIRST_COUNT}."),
        }
    }
}

impl Page {
    /// Its numbers are counted up to `to`; `None`: nothing is counted yet.
    pub(crate) fn counted(self, to: Option<CountedTo>) -> Page {
        match to {
            Some(to) => Page {
                as_of: AsOf::Counted(to),
                ..self
            },
            None => self.not_counted(),
        }
    }

    /// With `why`, a sentence that stands first, above what says "No data" for that reason.
    pub(crate) fn because(mut self, why: Option<&String>) -> Page {
        let line = why.map(|why| Section::first(vec![Part::Line(text(why.clone()).into())]));
        self.rows.splice(0..0, line.map(|line| vec![line]));
        self
    }

    /// Before the first count one sentence at the top says when it is made, in place of "No data" in each block. A page
    /// that lacks nothing stays as it is.
    pub(crate) fn not_counted(mut self) -> Page {
        let groups = self.groups.iter_mut().map(|group| &mut group.rows);
        let mut all: Vec<&mut Rows> = [&mut self.rows].into_iter().chain(groups).collect();
        let sections = all.iter_mut().flat_map(|rows| rows.iter_mut().flatten());
        let lacks = sections.map(Section::take_no_data).filter(|lacks| *lacks);
        if lacks.count() == 0 {
            return self;
        }
        for rows in all {
            for row in rows.iter_mut() {
                row.iter_mut().for_each(Section::without_days);
                row.retain(|section| !section.parts.is_empty());
            }
            rows.retain(|row| !row.is_empty());
        }
        self.groups.retain(|group| !group.rows.is_empty());
        self.as_of = AsOf::NotCounted;
        self
    }

    /// All its sections.
    pub fn sections(&self) -> impl Iterator<Item = &Section> {
        let groups = self.groups.iter().map(|group| &group.rows);
        [&self.rows].into_iter().chain(groups).flatten().flatten()
    }
}

pub struct Section {
    /// Its address in the page and its option in the terminal.
    pub id: &'static str,
    /// Empty for what stands directly under the title.
    pub name: String,
    /// How many: `214`, `412 KB`.
    pub count: String,
    pub note: Line,
    /// The list of the JSON with what stands here, as a file of its own: `relays`, `cited_by.kinds`. Empty for none.
    pub list: String,
    /// The terminal prints it only when it is asked for by its id.
    pub asked: bool,
    pub parts: Vec<Part>,
}

impl Section {
    /// What stands directly under the title.
    pub fn first(parts: Vec<Part>) -> Section {
        Section {
            asked: false,
            ..Section::new("", "", parts)
        }
    }

    pub fn new(id: &'static str, name: impl Into<String>, parts: Vec<Part>) -> Section {
        Section {
            id,
            name: name.into(),
            count: String::new(),
            note: Vec::new(),
            list: String::new(),
            asked: true,
            parts: parts.into_iter().flat_map(Part::into_drawn).collect(),
        }
    }

    /// The section of a block that the answer can lack: `None` says "No data".
    pub fn of<T>(
        id: &'static str,
        name: impl Into<String>,
        list: impl Into<String>,
        block: Option<&T>,
        parts: impl FnOnce(&T) -> Vec<Part>,
    ) -> Section {
        let parts = block.map_or_else(|| vec![Part::Line(vec![no_data()])], parts);
        let list = block.map_or_else(String::new, |_| list.into());
        Section {
            list,
            ..Section::new(id, name, parts)
        }
    }

    /// Takes out what says "No data" and nothing else, and says whether there was any. Where only links and choices
    /// are left, they go too.
    fn take_no_data(&mut self) -> bool {
        let mut lacks = false;
        let mut kept: Vec<Part> = Vec::new();
        for mut part in std::mem::take(&mut self.parts) {
            let (took, rest) = part.take_no_data();
            lacks |= took;
            if rest {
                kept.push(part);
            } else if matches!(kept.last(), Some(Part::Title(_))) {
                kept.pop();
            }
        }
        let says = |part: &Part| !matches!(part, Part::Ways(_) | Part::Filter(_));
        if !lacks || kept.iter().any(says) {
            self.parts = kept;
        }
        lacks
    }

    /// There is no day to choose.
    fn without_days(&mut self) {
        self.parts.retain_mut(|part| match part {
            Part::Filter(fields) => {
                fields.retain(|field| field.name != AS_OF.name);
                !fields.is_empty()
            }
            _ => true,
        });
    }

    /// Nothing for a list that nobody counts.
    pub fn count(self, n: impl Into<Total>) -> Section {
        Section {
            count: n.into().words().unwrap_or_default(),
            ..self
        }
    }

    pub fn note(self, note: impl Into<String>) -> Section {
        Section {
            note: quiet(note).into(),
            ..self
        }
    }

    /// The terminal prints it without being asked.
    pub fn open(self) -> Section {
        Section {
            asked: false,
            ..self
        }
    }

    /// Links to go on, under its parts.
    pub fn ways(mut self, ways: Line) -> Section {
        self.parts.push(Part::Ways(ways));
        self
    }

    /// A list with nothing in it: one sentence in place of a number and a table without rows.
    pub fn none(self, sentence: &str) -> Section {
        Section {
            list: String::new(),
            parts: vec![Part::Line(text(sentence).into())],
            ..self
        }
    }

    /// The first `shown` rows of a list of `total` stand here; the way to the rest when there is one.
    pub fn all(self, shown: usize, total: impl Into<Total>, to: impl Into<To>) -> Section {
        let total = total.into();
        if total.n == Some(0) {
            return self.none("None.");
        }
        let section = self.count(total);
        if total.n.is_some_and(|n| whole(shown) >= n) {
            return section;
        }
        let way = match total.words() {
            Some(n) if total.is_about => format!("All, {n}"),
            Some(n) => format!("All {n}"),
            None => "All".to_owned(),
        };
        section.ways(text(way).to(to).into())
    }
}

pub enum Part {
    Text(Text),
    Where(Where),
    Facts(Vec<Fact>),
    Table(Table),
    Chart(Series),
    Layers(Layers),
    Grid(Grid),
    Thread(Vec<Post>),
    Message(Message),
    Line(Line),
    /// A small head inside a section.
    Title(String),
    /// Links to go on, under a part.
    Ways(Line),
    /// The views of a list, each with its number; the one without a link is shown.
    Tabs(Vec<(Bit, u64)>),
    Filter(Vec<Field>),
    /// The large search, with what was asked.
    Search(String),
    /// Where a token is given.
    Login,
}

impl Part {
    /// Takes out what says "No data": whether there was any, and whether something else is left.
    fn take_no_data(&mut self) -> (bool, bool) {
        match self {
            Part::Line(line) => {
                let lacks = is_no_data(line);
                (lacks, !lacks)
            }
            Part::Facts(facts) => {
                let all = facts.len();
                facts.retain(|fact| !fact.value.is_no_data());
                (facts.len() < all, !facts.is_empty())
            }
            Part::Table(table) => (table.take_no_data(), true),
            _ => (false, true),
        }
    }

    /// What is drawn over time begins at the first step with data, and a line says so: a long time without data would
    /// leave no room for what there is. One step alone draws nothing: it is a fact.
    fn into_drawn(mut self) -> Vec<Part> {
        let first = match &mut self {
            Part::Chart(series) => {
                let Some(lead) = series.lead() else {
                    return vec![Part::Line(no_data().into())];
                };
                series.cut(lead)
            }
            Part::Layers(layers) => lead(&layers.values).and_then(|n| {
                let first = cut(&mut layers.start, layers.step, &mut layers.values, n);
                first.map(|date| layers.step.name(date))
            }),
            // a head over no rows says nothing
            Part::Table(table) if table.rows.is_empty() => {
                return vec![Part::Line(text("None.").into())];
            }
            // the counts of a table stand on one time
            Part::Table(table) => {
                let all = table
                    .rows
                    .iter_mut()
                    .flatten()
                    .filter_map(|cell| match cell {
                        Cell::Series(series) => Some(series),
                        _ => None,
                    });
                let mut all: Vec<&mut Series> = all.collect();
                let lead = all.iter().filter_map(|series| series.lead()).min();
                let firsts = all.iter_mut().map(|series| series.cut(lead.unwrap_or(0)));
                firsts.fold(None, |first, one| first.or(one))
            }
            _ => None,
        };
        let part = match self {
            Part::Chart(series) => series.drawn(),
            part => part,
        };
        let before =
            first.map(|first| Part::Line(quiet(format!("No data before {first}.")).into()));
        [part].into_iter().chain(before).collect()
    }

    /// It draws a time without data, so the sign stands under it with its words.
    pub(crate) fn has_gap(&self) -> bool {
        let cell = |cell: &Cell| match cell {
            Cell::Signs(signs) => signs.contains(&Sign::Unknown),
            Cell::Series(series) => series.values.contains(&None),
            Cell::Line(_) | Cell::Bar(_) | Cell::Fold(..) => false,
        };
        match self {
            Part::Table(table) => table.rows.iter().flatten().any(cell),
            Part::Facts(facts) => facts.iter().any(|fact| cell(&fact.value)),
            Part::Chart(series) => series.values.contains(&None),
            Part::Layers(layers) => layers.values.contains(&None),
            Part::Grid(grid) => {
                let mut dots = grid.rows.iter().flat_map(|(_, dots)| dots);
                dots.any(|dot| *dot == Dot::NoData)
            }
            _ => false,
        }
    }
}

/// The sections by twos, side by side.
pub(crate) fn pairs(sections: impl IntoIterator<Item = Section>) -> Vec<Vec<Section>> {
    let mut sections = sections.into_iter().peekable();
    let mut rows = Vec::new();
    while sections.peek().is_some() {
        rows.push(sections.by_ref().take(2).collect());
    }
    rows
}

/// The groups that have something.
pub(crate) fn groups<const N: usize>(
    groups: [(&'static str, &'static str, Rows); N],
) -> Vec<Group> {
    let groups = groups.into_iter().filter(|(_, _, rows)| !rows.is_empty());
    groups
        .map(|(id, name, rows)| Group { id, name, rows })
        .collect()
}

/// A piece of a line. Its text can be a stranger's: the printers make it safe.
#[derive(Clone, Debug)]
pub struct Bit {
    pub text: String,
    pub look: Look,
    pub to: Option<To>,
}

pub type Line = Vec<Bit>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Plain,
    /// The number that a person comes for.
    Strong,
    Quiet,
    /// Quiet, on a line of its own under the name of a row.
    Below,
    /// An id, an address, a command.
    Code,
    /// A word that only leads on to another page; a terminal leaves it out.
    Way,
    /// A word that asks for care: "no answer", "to do".
    Care,
    Sign(Sign),
}

/// The state of an event on a relay, or of a relay. It is never shown without a word or a number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Sign {
    /// Found; online.
    Yes,
    /// Id only, another version; online, auth required.
    Part,
    /// No longer found.
    Was,
    Refuses,
    /// An answer that is none of a relay.
    Error,
    /// Not found.
    No,
    NoAnswer,
    /// Not checked; no data.
    Unknown,
}

impl Bit {
    fn new(text: impl Into<String>, look: Look) -> Bit {
        Bit {
            text: text.into(),
            look,
            to: None,
        }
    }

    pub fn to(self, to: impl Into<To>) -> Bit {
        Bit {
            to: Some(to.into()),
            ..self
        }
    }
}

pub fn text(text: impl Into<String>) -> Bit {
    Bit::new(text, Look::Plain)
}

pub fn strong(text: impl Into<String>) -> Bit {
    Bit::new(text, Look::Strong)
}

pub fn quiet(text: impl Into<String>) -> Bit {
    Bit::new(text, Look::Quiet)
}

pub fn below(text: impl Into<String>) -> Bit {
    Bit::new(text, Look::Below)
}

pub fn code(text: impl Into<String>) -> Bit {
    Bit::new(text, Look::Code)
}

pub fn way(text: impl Into<String>) -> Bit {
    Bit::new(text, Look::Way)
}

pub fn care(text: impl Into<String>) -> Bit {
    Bit::new(text, Look::Care)
}

pub fn sign(sign: Sign, word: impl Into<String>) -> Bit {
    Bit::new(word, Look::Sign(sign))
}

const NO_DATA: &str = "No data";

pub fn no_data() -> Bit {
    sign(Sign::Unknown, NO_DATA)
}

fn is_no_data(line: &Line) -> bool {
    line.iter()
        .any(|bit| bit.look == Look::Sign(Sign::Unknown) && bit.text == NO_DATA)
}

/// Whether something is so, in a table: empty for "no".
pub(crate) fn yes(so: Option<bool>) -> Cell {
    match so {
        Some(true) => "yes".into(),
        Some(false) => "".into(),
        None => no_data().into(),
    }
}

/// Under what was drawn with a gap.
pub(crate) fn gap() -> Bit {
    sign(Sign::Unknown, "no data")
}

/// The text alone, for a title of a window or a description.
pub fn words(line: &Line) -> String {
    line.iter().map(|bit| bit.text.as_str()).collect()
}

pub enum Text {
    /// What an author wrote to be read.
    Prose(String),
    /// JSON, encrypted text, a command.
    Code(String),
}

/// Where something is: how many relays are in each state, and each relay at its own place.
pub struct Where {
    /// One for each relay, always in the same order.
    pub relays: Vec<Sign>,
    /// The states in their order, each with its word and the list of its relays.
    pub key: Vec<(Sign, &'static str, Option<To>)>,
    /// It stands beside something else that comes first.
    pub small: bool,
}

impl Where {
    /// The states that a relay is in, and how many are; the first one of the key stands there also with zero.
    pub fn counted(&self) -> impl Iterator<Item = (Bit, String)> {
        let many = |sign| self.relays.iter().filter(|s| **s == sign).count();
        let rows = self.key.iter().enumerate().map(move |(i, (s, word, to))| {
            let (n, mut bit) = (many(*s), sign(*s, *word));
            bit.to.clone_from(to);
            (i == 0 || n > 0).then(|| (bit, say::count(whole(n))))
        });
        rows.flatten()
    }
}

pub struct Fact {
    pub name: &'static str,
    pub value: Cell,
    /// What belongs to the value and is not it.
    pub more: Line,
}

impl Fact {
    pub fn new(name: &'static str, value: impl Into<Cell>) -> Fact {
        Fact {
            name,
            value: value.into(),
            more: Vec::new(),
        }
    }

    /// The fact that a person comes for: its number is set large.
    pub fn number(name: &'static str, n: u64, one: &str, more: &str) -> Fact {
        let word = match if n == 1 { one } else { more } {
            "" => String::new(),
            word => format!(" {word}"),
        };
        Fact::new(name, vec![strong(say::count(n)), text(word)])
    }

    /// `None` says "No data".
    pub fn of<T>(name: &'static str, value: Option<T>, fact: impl FnOnce(T) -> Fact) -> Fact {
        value.map_or_else(|| Fact::new(name, no_data()), fact)
    }

    pub fn more(self, more: impl Into<Line>) -> Fact {
        Fact {
            more: more.into(),
            ..self
        }
    }
}

impl From<Bit> for Line {
    fn from(bit: Bit) -> Line {
        vec![bit]
    }
}

pub struct Table {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Cell>>,
    /// The name of each row in an address, `/guide#busy`; empty when no address names a row.
    pub anchors: Vec<&'static str>,
    pub pages: Option<Pages>,
}

/// Which rows of a longer list stand here.
pub struct Pages {
    /// The number of the first row, from 1.
    pub first: u64,
    pub total: Total,
    pub next: Option<To>,
}

pub struct Column {
    /// With a link when the list can be ordered by it, or when it is a thing itself.
    pub name: Bit,
    pub role: Role,
    pub right: bool,
    pub order: Option<Order>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    Up,
    Down,
}

/// What a column is for. It decides how it stands on a wide page, on a phone and in a terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// What the row is about.
    Name,
    /// The same, when it is a text of any length.
    Words,
    /// What a person looks for beside the name.
    Main,
    Side,
    /// A text that says itself what it is.
    Text,
    /// Goes first when there is no room.
    Less,
    /// `Cell::Bar`
    Bar,
    /// `Cell::Signs`
    Days,
    /// `Cell::Series`
    Time,
    /// `Cell::Fold`
    Fold,
}

pub enum Cell {
    Line(Line),
    /// A part of the widest bar of the column, 0 to 1.
    Bar(f64),
    /// One sign for each day.
    Signs(Vec<Sign>),
    Series(Series),
    /// One step away: a word that opens, and the lines behind it.
    Fold(&'static str, Vec<Line>),
}

impl From<Line> for Cell {
    fn from(line: Line) -> Cell {
        Cell::Line(line)
    }
}

impl From<Bit> for Cell {
    fn from(bit: Bit) -> Cell {
        Cell::Line(vec![bit])
    }
}

impl From<String> for Cell {
    fn from(words: String) -> Cell {
        let line = if words.is_empty() {
            vec![]
        } else {
            vec![text(words)]
        };
        Cell::Line(line)
    }
}

impl From<&str> for Cell {
    fn from(words: &str) -> Cell {
        words.to_owned().into()
    }
}

impl Cell {
    fn is_no_data(&self) -> bool {
        matches!(self, Cell::Line(line) if is_no_data(line))
    }

    fn is_empty(&self) -> bool {
        match self {
            Cell::Line(line) => line.is_empty(),
            Cell::Signs(signs) => signs.is_empty(),
            Cell::Fold(_, lines) => lines.is_empty(),
            Cell::Bar(_) | Cell::Series(_) => false,
        }
    }
}

impl Column {
    pub fn new(name: impl Into<String>, role: Role) -> Column {
        Column {
            name: text(name),
            role,
            right: false,
            order: None,
        }
    }

    /// Of numbers: they stand at the right.
    pub fn number(name: impl Into<String>, role: Role) -> Column {
        Column {
            right: true,
            ..Column::new(name, role)
        }
    }

    pub fn ordered(self, order: Order) -> Column {
        Column {
            order: Some(order),
            ..self
        }
    }
}

impl Table {
    /// A column that says nothing in any row is left out.
    pub fn new(columns: Vec<Column>, rows: Vec<Vec<Cell>>) -> Table {
        let says = |i: usize| rows.iter().any(|r| r.get(i).is_some_and(|c| !c.is_empty()));
        let keep: Vec<bool> = (0..columns.len()).map(says).collect();
        fn kept<T>(items: Vec<T>, keep: &[bool]) -> Vec<T> {
            let pairs = items.into_iter().zip(keep);
            pairs
                .filter_map(|(item, keep)| keep.then_some(item))
                .collect()
        }
        Table {
            columns: kept(columns, &keep),
            rows: rows.into_iter().map(|row| kept(row, &keep)).collect(),
            anchors: Vec::new(),
            pages: None,
        }
    }

    /// Parts of a whole, each with its number, its share and a bar. The share is counted here, from the number.
    pub fn shares(names: [&str; 2], parts: Vec<(Bit, u64)>, whole: u64) -> Table {
        let most = parts.iter().map(|(_, n)| *n).max().unwrap_or(0).max(1);
        let ratio = |n: u64, of: u64| num::float(n) / num::float(of.max(1));
        let row = |(name, n): (Bit, u64)| {
            vec![
                name.into(),
                say::count(n).into(),
                say::share(ratio(n, whole)).into(),
                Cell::Bar(ratio(n, most)),
            ]
        };
        let [name, number] = names;
        let columns = vec![
            Column::new(name, Role::Words),
            Column::number(number, Role::Side),
            Column::number("Share", Role::Main),
            Column::new("", Role::Bar),
        ];
        Table::new(columns, parts.into_iter().map(row).collect())
    }

    /// Takes out the column of the numbers when it says "No data" in each row, and says whether it did.
    fn take_no_data(&mut self) -> bool {
        let at = self.columns.iter().position(|one| one.role == Role::Main);
        let lacks = |i: &usize| {
            self.rows
                .iter()
                .all(|row| row.get(*i).is_some_and(Cell::is_no_data))
        };
        let Some(at) = at.filter(lacks).filter(|_| !self.rows.is_empty()) else {
            return false;
        };
        self.columns.remove(at);
        for row in &mut self.rows {
            row.remove(at);
        }
        true
    }

    /// Several counts on the same time: each with its value now, its change, its first value and its course. One that
    /// was never known has no course.
    pub fn over_time<N: Into<Cell>>(first: &str, rows: Vec<(Line, N, String, Series)>) -> Table {
        let row = |(name, now, change, series): (Line, N, String, Series)| {
            let known = series.values.iter().enumerate();
            let first = known.into_iter().find_map(|(i, v)| v.map(|v| (i, v)));
            let first = first.map_or(vec![], |(i, v)| {
                let at = quiet(format!(" · {}", series.at(i)));
                vec![text(say::amount(v, series.unit)), at]
            });
            let is_known = series.is_known();
            vec![
                name.into(),
                now.into(),
                change.into(),
                first.into(),
                if is_known {
                    Cell::Series(series)
                } else {
                    "".into()
                },
            ]
        };
        let columns = vec![
            Column::new(first, Role::Name),
            Column::number("Now", Role::Main),
            Column::number("Change", Role::Less),
            Column::number("First", Role::Less),
            Column::new("", Role::Time),
        ];
        Table::new(columns, rows.into_iter().map(row).collect())
    }

    /// The counts of a table stand on one time, so the words of it stand once, in the head of the column.
    pub(crate) fn time(&self, column: usize) -> Option<&Series> {
        let role = self.columns.get(column)?.role;
        let cells = self.rows.iter().filter_map(|row| row.get(column));
        let mut series = cells.filter_map(|cell| match cell {
            Cell::Series(series) => Some(series),
            _ => None,
        });
        series.next().filter(|_| role == Role::Time)
    }

    pub fn anchors(self, anchors: Vec<&'static str>) -> Table {
        Table { anchors, ..self }
    }

    pub fn pages(self, first: u64, total: impl Into<Total>, next: Option<To>) -> Table {
        let total = total.into();
        let is_whole = first == 1
            && total
                .n
                .map_or(next.is_none(), |n| whole(self.rows.len()) >= n);
        let pages = (!is_whole).then_some(Pages { first, total, next });
        Table { pages, ..self }
    }
}

/// One count over time. `None` is a time without data: a gap, never a zero.
#[derive(Clone)]
pub struct Series {
    pub start: Date,
    pub step: Step,
    pub values: Vec<Option<f64>>,
    pub unit: Unit,
    /// A share or an average has no area: it is a line.
    pub line: bool,
    /// The last step is not over.
    pub open: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Day,
    Month,
}

impl Series {
    /// At one time at least.
    pub(crate) fn is_known(&self) -> bool {
        self.values.iter().any(Option::is_some)
    }

    pub fn most(&self) -> f64 {
        self.values.iter().flatten().fold(0.0, |a, b| a.max(*b))
    }

    /// The words of the axis, each with the step at which it stands.
    pub fn axis(&self) -> Vec<(usize, String)> {
        axis(self.start, self.step, self.values.len())
    }

    /// The name of one step: `Nov 2026`, `14 Nov 2026`.
    pub fn at(&self, i: usize) -> String {
        self.step.name(nth(self.start, self.step, i))
    }

    fn lead(&self) -> Option<usize> {
        lead(&self.values)
    }

    /// Without its first `n` steps; the name of the step with which it then begins.
    fn cut(&mut self, n: usize) -> Option<String> {
        let first = cut(&mut self.start, self.step, &mut self.values, n);
        first.map(|date| self.step.name(date))
    }

    fn drawn(self) -> Part {
        let [Some(value)] = self.values.as_slice() else {
            return Part::Chart(self);
        };
        let value = text(say::exact(*value, self.unit));
        let mut line = vec![quiet(format!("{} ", self.at(0))), value];
        line.extend(self.open.then(|| quiet(" up to now")));
        Part::Line(line)
    }
}

impl Step {
    fn name(self, date: Date) -> String {
        match self {
            Step::Day => say::day(date),
            Step::Month => say::month(date),
        }
    }
}

/// The steps before the first one with data; `None` when there is none.
fn lead<T>(values: &[Option<T>]) -> Option<usize> {
    values.iter().position(Option::is_some)
}

/// Takes the first `n` steps out, and gives the new start.
fn cut<T>(start: &mut Date, step: Step, values: &mut Vec<T>, n: usize) -> Option<Date> {
    values.drain(..n.min(values.len()));
    *start = nth(*start, step, n);
    (n > 0).then_some(*start)
}

pub(crate) fn nth(start: Date, step: Step, i: usize) -> Date {
    match step {
        Step::Day => Date::from_days(start.days() + i64::try_from(i).unwrap_or(0)),
        Step::Month => (0..i).fold(start.month_start(), |date, _| date.next_month()),
    }
}

/// Years for more than two years of months, each third month for fewer; for days about six dates.
fn axis(start: Date, step: Step, len: usize) -> Vec<(usize, String)> {
    let dates = (0..len).map(|i| (i, nth(start, step, i)));
    let short = |words: String| {
        words
            .rsplit_once(' ')
            .map_or(String::new(), |w| w.0.to_owned())
    };
    match step {
        Step::Month if len > 24 => {
            let first = dates.filter(|(i, date)| *i == 0 || date.ymd().1 == 1);
            let mut years: Vec<_> = first.map(|(i, d)| (i, d.ymd().0.to_string())).collect();
            // a first year with a few months has no room for its name
            if years.get(1).is_some_and(|(i, _)| *i < 6) {
                years.remove(0);
            }
            years
        }
        Step::Month => dates.step_by(3).map(|(i, d)| (i, say::month(d))).collect(),
        Step::Day => {
            let every = len.div_ceil(6).max(1);
            let dates = dates.step_by(every);
            dates.map(|(i, d)| (i, short(say::day(d)))).collect()
        }
    }
}

/// How the parts of a whole moved. Each step has one value for each name; `None` is a time without data.
pub struct Layers {
    pub start: Date,
    pub step: Step,
    pub names: Vec<&'static str>,
    pub values: Vec<Option<Vec<f64>>>,
}

impl Layers {
    /// The share of each part, for the steps with data.
    pub fn shares(&self) -> Vec<Option<Vec<f64>>> {
        let share = |values: &Vec<f64>| {
            let whole: f64 = values.iter().sum();
            values
                .iter()
                .map(|v| v / whole.max(f64::MIN_POSITIVE))
                .collect()
        };
        self.values.iter().map(|v| v.as_ref().map(share)).collect()
    }

    pub fn axis(&self) -> Vec<(usize, String)> {
        axis(self.start, self.step, self.values.len())
    }
}

/// Two things against each other, where the pattern is the answer.
pub struct Grid {
    pub columns: Vec<String>,
    /// The name of each row and its cells.
    pub rows: Vec<(String, Vec<Dot>)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Dot {
    Amount(f64),
    NoData,
    /// Nothing can stand there: a relay against itself, a month that did not come yet.
    Nothing,
}

impl Grid {
    /// The names of the columns, and whether there is room for each: of many, each third one is enough.
    pub(crate) fn heads(&self) -> impl Iterator<Item = (&str, bool)> {
        let every = if self.columns.len() > 20 { 3 } else { 1 };
        let names = self.columns.iter().enumerate();
        names.map(move |(i, name)| (name.as_str(), i.is_multiple_of(every)))
    }

    /// 0 for nothing, then four steps up to the largest amount.
    pub fn step(&self, amount: f64) -> u8 {
        let dots = self.rows.iter().flat_map(|(_, dots)| dots);
        let most = dots.fold(0.0, |most: f64, dot| match dot {
            Dot::Amount(amount) => most.max(*amount),
            Dot::NoData | Dot::Nothing => most,
        });
        let quarter = most / 4.0;
        (0..4)
            .filter(|i| amount > f64::from(*i) * quarter)
            .count()
            .try_into()
            .unwrap_or(4)
    }
}

/// An event of a thread.
pub struct Post {
    pub depth: usize,
    /// Who and when.
    pub by: Line,
    pub text: Line,
    /// The event of this page.
    pub here: bool,
}

pub struct Message {
    pub title: String,
    pub text: Line,
    pub ways: Vec<Line>,
    /// A failure of ours.
    pub failed: bool,
}

impl Message {
    /// A question without an answer, and what else can be asked.
    pub fn nothing(words: impl Into<Line>, ways: Vec<Line>) -> Part {
        Part::Message(Message {
            title: "Nothing found".to_owned(),
            text: words.into(),
            ways,
            failed: false,
        })
    }
}

pub struct Field {
    pub label: &'static str,
    /// Its name in the address.
    pub name: &'static str,
    /// It stands behind "All filters" where there is little room.
    pub less: bool,
    pub input: Input,
}

pub enum Input {
    Words(String),
    /// Value and label of each, and which one is chosen.
    Choice(Vec<(String, String)>, usize),
    /// Several lines: SQL.
    Long(String),
}

pub(crate) fn whole(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}
