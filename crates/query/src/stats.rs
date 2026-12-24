//! The statistics questions (docs/spec/api.md#res-stats). Each answers from the tables that serve it, with the cut that
//! its numbers rest on, the line to cite them with, and their denominators, so the same request at the same cut gives
//! the same answer.

mod ask;
mod author_volume;
mod authors;
mod collection;
mod cursor;
mod delay;
mod deletions;
pub(crate) mod events;
mod frame;
mod groups;
mod headline;
mod index;
mod overlap;
mod relay;
mod replication;

pub use ask::{Paging, Range, When};
pub use author_volume::{AuthorVolumeAsk, author_volume};
pub use authors::{AuthorsAsk, authors};
pub(crate) use collection::collections;
pub use delay::{DelayAsk, delay};
pub use deletions::{DeletionsAsk, deletions};
pub use events::{EventsAsk, events};
pub use groups::{GroupsAsk, Sort};
pub use headline::{SummaryAsk, summary};
pub use index::index;
pub use overlap::{OverlapAsk, overlap};
pub use relay::{RelayAsk, relay};
pub use replication::{ReplicationAsk, replication};
