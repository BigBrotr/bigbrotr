//! The questions that the statistics answer, one file each. A file holds all that is said of its question once; what counts
//! it, asks it and shows it is one frame for all of them, in the crates that do so. The SQL stands here as text: this crate
//! sends none.

mod arrival_spread;

/// The statistics that maintain counts by these files.
pub const COUNTS: &[&Count] = &[&arrival_spread::COUNT];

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
    /// Writes the rows of the events that came first from `{first}` to `{last}`, of one piece of the record: the number
    /// of the statement `{fill}`, the day, the columns, and how many events. One piece and one day after the other give
    /// the same sums as all in one.
    pub insert: &'static str,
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
