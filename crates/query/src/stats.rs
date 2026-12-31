//! The statistics questions (docs/spec/api.md#res-stats). Each answers from the tables that serve it, with the cut that
//! its numbers rest on, the line to cite them with, and their denominators, so the same request at the same cut gives
//! the same answer.

mod ask;
mod author_volume;
mod authors;
mod cited;
mod collection;
mod compare;
mod cursor;
mod delay;
mod deletion_compliance;
mod deletions;
pub(crate) mod door;
pub(crate) mod events;
mod first_month;
mod frame;
mod groups;
mod headline;
mod index;
mod new;
mod no_holder_left;
mod one_group;
mod overlap;
mod place;
mod relay;
mod relay_census;
mod relay_reach;
mod replication;
mod selective_absence;
mod spot_checks;
mod zaps;

use bigbrotr_core::questions::COUNTS;

pub use ask::{Paging, Range, Since, When, day_number, insert_day};
pub use author_volume::{AuthorVolumeAsk, author_volume};
pub use authors::{AuthorsAsk, authors};
pub use cited::{CitedAsk, cited};
pub(crate) use collection::{Asked, collections, reaches};
pub use delay::{DelayAsk, GIFT_WRAP, delay};
pub use deletion_compliance::{DeletionComplianceAsk, deletion_compliance};
pub use deletions::{DeletionsAsk, deletions};
pub use events::{EventsAsk, events};
pub use groups::{GroupsAsk, Sort};
pub use headline::{SummaryAsk, summary};
pub use index::{index, questions};
pub use no_holder_left::{NoHolderLeftAsk, no_holder_left};
pub use one_group::{OneGroupAsk, one_group};
pub use overlap::{MOST_LARGEST, OverlapAsk, overlap};
pub use relay::{RelayAsk, relay};
pub use relay_census::{RelayCensusAsk, relay_census};
pub use relay_reach::{MAX_REACH_DAYS, RelayReachAsk, relay_reach};
pub use replication::{ReplicationAsk, replication};
pub use selective_absence::{SelectiveAbsenceAsk, selective_absence};
pub use spot_checks::{SpotCheckSort, SpotChecksAsk, spot_checks};
pub use zaps::{Zapped, ZapsAsk, zaps};

/// The tables that the job of a day fills for these questions: with one of them behind, the statistics of the last day
/// are not complete.
pub(crate) fn daily_tables() -> Vec<&'static str> {
    let of = [
        &authors::TABLES,
        &cited::TABLES,
        &delay::TABLES,
        &deletions::TABLES,
        &events::TABLES,
        &relay::TABLES,
        &replication::SEEN,
        &spot_checks::TABLES,
        &zaps::TABLES,
    ];
    // not the log of the requests: it waits for an index while the counts of the day are there, and says what these two hold
    let tables = of.iter().flat_map(|t| t.needed.iter().chain(t.daily));
    let tables = tables.filter(|table| **table != deletions::LOG);
    let tables = tables.chain(&["current", "deletion"]);
    let tables = tables.chain(COUNTS.iter().map(|count| &count.table));
    let tables: std::collections::BTreeSet<&str> = tables.copied().collect();
    tables.into_iter().collect()
}
