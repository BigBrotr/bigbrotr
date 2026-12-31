//! What a column of a table or of an answer is, and the rows of an answer as they are shown. What gives, prints or draws an
//! answer knows only what stands here, and no question by its name.

use serde_json::value::RawValue;
use serde_json::{Map, Value, json};

use super::Question;

#[derive(Clone, Copy, Debug)]
pub struct Column {
    pub name: &'static str,
    /// Over its cells.
    pub head: &'static str,
    pub of: Of,
    /// For the reader of the schema and of the document.
    pub means: &'static str,
}

/// What stands in a column. Its type in the engine, its form in the document and its cell come from this one word.
#[derive(Clone, Copy, Debug)]
pub enum Of {
    /// `YYYY-MM`.
    Month,
    Kind,
    /// So many relays or more, and fewer than the next of these.
    Relays(&'static [u8]),
    Events,
    /// Less than so many milliseconds.
    Under,
    /// The address of a relay.
    Relay,
    /// A public key in hex.
    Author,
    /// A part of a whole, 0 to 1.
    Share,
    /// This, or null where nobody knows it, for this reason.
    Known(&'static Of, &'static str),
    /// Each step of the time with its events, for a program: a table shows no list.
    Steps,
}

/// What stands in a cell. The terminal and the page write it each in its own way.
#[derive(Clone, Debug, PartialEq, PartialOrd)]
pub enum Cell {
    Month(String),
    Kind(u16),
    /// From so many relays up to so many; `None`: or more.
    Relays(u8, Option<u8>),
    Events(u64),
    Under(u32),
    Relay(String),
    Author(String),
    Share(f64),
    /// Nobody knows, for this reason.
    NotKnown(&'static str),
    List,
}

impl Column {
    /// Its type in a table, and in the rows of `Question::select`.
    pub fn sql(&self) -> String {
        self.of.sql()
    }

    pub fn schema(&self) -> Value {
        let mut schema = self.of.schema();
        schema["title"] = self.head.into();
        schema["description"] = match self.of {
            Of::Known(_, why) => format!("{} Null: {why}.", self.means).into(),
            _ => self.means.into(),
        };
        schema
    }
}

impl Of {
    fn sql(&self) -> String {
        let of = match self {
            Of::Relay | Of::Author => "String",
            Of::Share => "Float64",
            Of::Known(of, _) => return format!("Nullable({})", of.sql()),
            Of::Month => "Date",
            Of::Kind => "UInt16",
            Of::Relays(_) => "UInt8",
            Of::Events => "UInt64",
            Of::Under => "UInt32",
            Of::Steps => "Array(Tuple(UInt32, UInt64))",
        };
        of.to_owned()
    }

    fn schema(&self) -> Value {
        let whole =
            |bits: u8| json!({"type": "integer", "minimum": 0, "format": format!("uint{bits}")});
        match self {
            Of::Month => json!({"type": "string", "pattern": "^[0-9]{4}-[0-9]{2}$"}),
            Of::Kind => whole(16),
            Of::Relays(_) => whole(8),
            Of::Events => whole(64),
            Of::Under => whole(32),
            Of::Steps => {
                json!({"type": "array", "items": {"type": "array", "prefixItems": [whole(32), whole(64)]}})
            }
            Of::Relay => json!({"type": "string"}),
            Of::Author => json!({"type": "string", "pattern": "^[0-9a-f]{64}$"}),
            Of::Share => json!({"type": "number", "minimum": 0, "maximum": 1}),
            Of::Known(of, _) => json!({"anyOf": [of.schema(), {"type": "null"}]}),
        }
    }

    /// `value` as a column of this has it; `None`: it is something else, a null where it is known.
    fn cell(&self, value: &Value) -> Option<Cell> {
        Some(match self {
            Of::Month => Cell::Month(value.as_str()?.to_owned()),
            Of::Kind => Cell::Kind(value.as_u64()?.try_into().ok()?),
            Of::Relays(steps) => {
                let from = value.as_u64()?.try_into().ok()?;
                let next = steps.iter().find(|step| **step > from);
                Cell::Relays(from, next.map(|next| next - 1))
            }
            Of::Events => Cell::Events(value.as_u64()?),
            Of::Under => Cell::Under(value.as_u64()?.try_into().ok()?),
            Of::Relay => Cell::Relay(value.as_str()?.to_owned()),
            Of::Author => Cell::Author(value.as_str()?.to_owned()),
            Of::Share => Cell::Share(value.as_f64()?),
            Of::Known(_, why) if value.is_null() => Cell::NotKnown(why),
            Of::Known(of, _) => of.cell(value)?,
            Of::Steps => value.as_array().map(|_| Cell::List)?,
        })
    }
}

/// A piece of a sentence.
#[derive(Clone, Debug, PartialEq)]
pub enum Word {
    Text(&'static str),
    Cell(Cell),
}

/// The rows of an answer, a cell for each column of the question.
#[derive(Debug)]
pub struct Table {
    pub question: &'static Question,
    pub rows: Vec<Vec<Cell>>,
}

impl Table {
    /// An error says which column a row has not, or has in another form.
    pub fn of(question: &'static Question, rows: &[Box<RawValue>]) -> Result<Table, String> {
        let row = |row: &RawValue| {
            let row: Map<String, Value> =
                serde_json::from_str(row.get()).map_err(|e| e.to_string())?;
            let cell = |column: &Column| {
                let cell = row.get(column.name).and_then(|value| column.of.cell(value));
                cell.ok_or_else(|| format!("{} is no {:?}", column.name, column.of))
            };
            question.columns.iter().map(cell).collect()
        };
        let rows = rows.iter().map(|of| row(of)).collect::<Result<_, _>>()?;
        Ok(Table { question, rows })
    }

    /// The cell of `row` in the column `name`.
    pub fn cell<'a>(&self, row: &'a [Cell], name: &str) -> Option<&'a Cell> {
        let mut columns = self.question.columns.iter();
        row.get(columns.position(|column| column.name == name)?)
    }

    /// `Question::says` of the first row; none where nobody knows a part of it.
    pub fn said(&self) -> Option<Vec<Word>> {
        let row = self.rows.first()?;
        let mut words = Vec::new();
        for (i, part) in self.question.says.split(['{', '}']).enumerate() {
            words.push(match i % 2 {
                0 => Word::Text(part),
                _ => match self.cell(row, part)? {
                    Cell::NotKnown(_) => return None,
                    cell => Word::Cell(cell.clone()),
                },
            });
        }
        Some(words)
    }
}
