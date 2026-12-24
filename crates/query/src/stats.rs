//! The statistics questions (docs/spec/api.md#res-stats). Each answers from the tables that serve it, with the cut that
//! its numbers rest on, the line to cite them with, and their denominators, so the same request at the same cut gives
//! the same answer.

mod ask;
mod authors;
mod cited;
mod collection;
mod cursor;
mod deletions;
pub(crate) mod events;
mod frame;
mod overlap;
mod relay;
mod replication;

pub use ask::{Paging, Range, When, insert_day};
pub use authors::{AuthorsAsk, authors};
pub use cited::{CitedAsk, cited};
pub(crate) use collection::collections;
pub use deletions::{DeletionsAsk, deletions};
pub use events::{EventsAsk, events};
pub use overlap::{OverlapAsk, overlap};
pub use relay::{RelayAsk, relay};
pub use replication::{ReplicationAsk, replication};

/// The tables that the job of a day fills for these questions: with one of them behind, the statistics of the last day
/// are not complete.
pub(crate) fn daily_tables() -> Vec<&'static str> {
    let of = [
        &authors::TABLES,
        &deletions::TABLES,
        &events::TABLES,
        &relay::TABLES,
        &replication::SEEN,
    ];
    let tables = of.iter().flat_map(|t| t.needed.iter().chain(t.daily));
    let tables: std::collections::BTreeSet<&str> = tables.copied().collect();
    tables.into_iter().collect()
}
