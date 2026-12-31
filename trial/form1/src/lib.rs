//! crates/core/src/questions.rs in the new form. `Source`, `Takes` and the text of the live arrival are those of the branch, cut
//! short here: nothing of them changes.

mod arrival_spread;
mod column;

pub use column::{Cell, Column, Of, Table, Word};

pub const QUESTIONS: &[&Question] = &[&arrival_spread::QUESTION];

/// What maintain counts from the record, day by day.
#[derive(Debug)]
pub struct Count {
    /// The name of the table, and of the view of `bb` by which it is read.
    pub table: &'static str,
    /// What a row is, for the reader of the schema.
    pub row: &'static str,
    /// What a row is of beside its day. `month` and `kind` are two of them, because a removal takes a month or a kind.
    pub columns: &'static [Column],
    /// So many days after an event came, all that its row says of it is known, and the event counts.
    pub waits_days: u16,
    /// What the statement reads.
    pub reads: &'static Source,
    /// Writes the rows of the events that came first from `{first}` to `{last}`, of one piece of the record: the number
    /// of the statement `{fill}`, the day, the columns, and how many events. One piece and one day after the other give
    /// the same sums as all in one.
    pub insert: &'static str,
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
    /// The columns of its rows: in the document, in the file, and in the list that the terminal and the page show, page after page.
    pub columns: &'static [Column],
    /// Gives the columns, of the days up to `{to}` and of what the request asks: the first days of its months `{since}` and
    /// `{until}`, and its `{kinds}`, an empty list for all of them. It groups by its columns, so nothing found is no row, and
    /// never a row of zeros.
    pub select: &'static str,
    /// The orders of the rows, the one without `sort` first: its first row is the one that answers in a sentence.
    pub orders: &'static [Order],
    /// The answer of one row as a sentence, the number first. A name in braces is that column.
    pub says: &'static str,
    pub months: Months,
    pub picture: Picture,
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

/// The table month by month of one kind: a column for each value of `by`, and `number` in it.
#[derive(Clone, Copy, Debug)]
pub struct Months {
    pub says: &'static str,
    pub by: &'static str,
    pub number: &'static str,
}

/// The picture of the rows of one month and one kind.
#[derive(Clone, Copy, Debug)]
pub enum Picture {
    /// A line for each of them: how long it took until a half, 95 % and all of its `events` were there.
    Within {
        of: &'static str,
        events: &'static str,
        within: [&'static str; 3],
        lines: &'static str,
        axis: &'static str,
    },
}

/// The month of `created_at`, UTC.
pub(crate) const MONTH: Column = Column {
    name: "month",
    head: "Month",
    of: Of::Month,
    means: "The month of created_at, UTC.",
};
pub(crate) const KIND: Column = Column {
    name: "kind",
    head: "Kind",
    of: Of::Kind,
    means: "The kind of the events.",
};

/// As in the branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Takes {
    Months,
    Kinds,
}
/// As in the branch.
#[derive(Debug)]
pub struct Source;
pub(crate) const LIVE_ARRIVAL: Source = Source;
