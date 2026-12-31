//! The rows of an answer. A question has a type for them; what gives, prints or draws an answer knows only what stands here.

use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::value::RawValue;

use crate::doc::schema_of;

/// The head of a column, and its cell of a row.
pub type Column<R> = (&'static str, fn(&R) -> Cell);

/// A row as the engine gives it, an item of the document and a line of the file, and how it is shown.
pub trait Row: Serialize + DeserializeOwned + JsonSchema + 'static {
    /// The columns of a table.
    const COLUMNS: &'static [Column<Self>];

    /// What the numbers of `by_month` are.
    const BY_MONTH: &'static str;

    /// The one number of the row, then the sentence around it.
    fn said(&self) -> Vec<Word>;

    /// Its number in a table of the months: the month, the column, the number.
    fn by_month(&self) -> (String, Cell, Cell);

    /// What the lines of the picture are, and what its axis is. A picture is of one month and one kind.
    const PICTURE: [&'static str; 2];

    fn line(&self) -> Line;
}

/// How long it took until a half, 95 % and all of `events` were there: each less than so many milliseconds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub of: Cell,
    pub events: u64,
    pub within_ms: [u32; 3],
}

/// What stands in a cell. The terminal and the page write it each in its own way.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Cell {
    /// `YYYY-MM`.
    Month(String),
    Kind(u16),
    /// From so many relays up to so many; `None`: or more.
    Relays(u8, Option<u8>),
    Events(u64),
    /// Less than so many milliseconds.
    Under(u32),
}

/// A piece of a sentence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Word {
    Text(&'static str),
    Cell(Cell),
}

/// The rows of an answer as they are shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    /// Of the first row; empty without one.
    pub said: Vec<Word>,
    pub heads: Vec<&'static str>,
    pub rows: Vec<Vec<Cell>>,
    /// `Row::BY_MONTH`.
    pub of_months: &'static str,
    pub by_month: Vec<(String, Cell, Cell)>,
    /// `Row::PICTURE`.
    pub picture: [&'static str; 2],
    pub lines: Vec<Line>,
}

/// The type of the rows of one question, with its name forgotten, so that all questions stand in one list.
#[derive(Clone, Copy)]
pub struct Rows {
    /// The names of its fields, in their order.
    pub names: fn() -> Vec<String>,
    pub schema: fn(&mut SchemaGenerator) -> Schema,
    pub table: fn(&[Box<RawValue>]) -> serde_json::Result<Table>,
}

impl Rows {
    pub const fn of<R: Row>() -> Rows {
        Rows {
            names: names::<R>,
            schema: SchemaGenerator::subschema_for::<R>,
            table: table::<R>,
        }
    }
}

impl fmt::Debug for Rows {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Rows").field(&(self.names)()).finish()
    }
}

fn names<R: Row>() -> Vec<String> {
    let schema = schema_of::<R>();
    let names = schema.get("required").and_then(|names| names.as_array());
    let names = names.into_iter().flatten().filter_map(|name| name.as_str());
    names.map(str::to_owned).collect()
}

fn table<R: Row>(rows: &[Box<RawValue>]) -> serde_json::Result<Table> {
    let rows = rows.iter().map(|row| serde_json::from_str(row.get()));
    let rows: Vec<R> = rows.collect::<serde_json::Result<_>>()?;
    let cells = |row| R::COLUMNS.iter().map(|(_, cell)| cell(row)).collect();
    Ok(Table {
        said: rows.first().map(R::said).unwrap_or_default(),
        heads: R::COLUMNS.iter().map(|(head, _)| *head).collect(),
        rows: rows.iter().map(cells).collect(),
        of_months: R::BY_MONTH,
        by_month: rows.iter().map(R::by_month).collect(),
        picture: R::PICTURE,
        lines: rows.iter().map(R::line).collect(),
    })
}
