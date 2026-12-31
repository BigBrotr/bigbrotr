//! The questions that the statistics answer, one file each. A file holds all that is said of its question once; what counts
//! it, asks it and shows it is one frame for all of them, in the crates that do so. The SQL stands here as text: this crate
//! sends none.

mod arrival_spread;
mod asked;
mod live_arrival;
mod row;

/// For the old list of the questions, which goes with the last of them.
pub(crate) use arrival_spread::QUESTION as ARRIVAL_SPREAD;
pub use arrival_spread::Spread;
pub use asked::{After, Asked, Parameter, Since, Takes, month_of};
pub use row::{Cell, Column, Line, Row, Rows, Table, Word};

/// The statistics that maintain counts by these files.
pub const COUNTS: &[&Count] = &[&arrival_spread::COUNT];

/// The questions that a reader can ask.
pub const QUESTIONS: &[&Question] = &[&arrival_spread::QUESTION];

/// What maintain counts from the record, day by day.
#[derive(Debug)]
pub struct Count {
    /// The name of the table, and of the view of `bb` by which it is read.
    pub table: &'static str,
    /// What a row is, for the reader of the schema.
    pub row: &'static str,
    /// What a row is of beside its day: the name, the type and the meaning of each column. `month` and `kind` are two of
    /// them, because a removal takes a month or a kind.
    pub columns: &'static [(&'static str, &'static str, &'static str)],
    /// So many days after an event came, all that its row says of it is known, and the event counts.
    pub waits_days: u16,
    /// What the statement reads.
    pub reads: &'static Source,
    /// Writes the rows of the events that came first from `{first}` to `{last}`, of one piece of the record: the number
    /// of the statement `{fill}`, the day, the columns, and how many events. One piece and one day after the other give
    /// the same sums as all in one.
    pub insert: &'static str,
}

/// A view of the record by which counts read it, one piece after the other.
#[derive(Debug)]
pub struct Source {
    /// The table of the record that it is of: a count of all goes through its partitions, the months of `created_at`.
    pub table: &'static str,
    /// The statement that makes the view.
    pub view: &'static str,
    /// The second of `created_at` in the middle of a piece that did not fit in the memory of a statement.
    pub middle: &'static str,
    /// Gives a row when an address that is of another relay in the map `{map}` than in the older one `{from}` has rows here.
    /// Else the new map changes no number.
    pub moved: &'static str,
}

/// What a reader asks of the numbers of a count, and all that is said of it. The command, the resource, the file and the page
/// are made from this one value.
#[derive(Debug)]
pub struct Question {
    /// Its word in the command and in the path.
    pub name: &'static str,
    pub asks: &'static str,
    /// What is counted, and what the numbers do not say: a sentence each.
    pub how: &'static [&'static str],
    pub count: &'static Count,
    pub takes: &'static [Takes],
    /// Arguments of the command that a reader can copy.
    pub example: &'static str,
    /// Gives the rows, with a column `month` as `YYYY-MM`, of the days up to `{to}` and of what the request asks: the first
    /// days of its months `{since}` and `{until}`, and its `{kinds}`, an empty list for all of them. It groups by its
    /// columns, so nothing found is no row, and never a row of zeros.
    pub select: &'static str,
    /// The orders of the rows, the one without `sort` first: its first row is the one that answers in a sentence.
    pub orders: &'static [Order],
    pub rows: Rows,
    /// The questions that a reader asks next.
    pub then: &'static [&'static str],
}

/// An order of rows.
#[derive(Clone, Copy, Debug)]
pub struct Order {
    /// Its word in `sort`.
    pub word: &'static str,
    /// By these columns, which are different in every two rows.
    pub by: &'static str,
}

impl Question {
    pub fn path(&self) -> String {
        format!("/v1/stats/{}", self.name)
    }
}

impl Count {
    /// The columns of a row after its number, in the order of the table.
    pub fn names(&self) -> String {
        let of_all = self.columns.iter().map(|(name, _, _)| *name);
        let names: Vec<&str> = ["day"]
            .into_iter()
            .chain(of_all)
            .chain(["events"])
            .collect();
        names.join(", ")
    }
}
