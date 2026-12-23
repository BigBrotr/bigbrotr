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

pub use ask::{Paging, Range, When};
pub use authors::{AuthorsAsk, authors};
pub use cited::{CitedAsk, cited};
pub(crate) use collection::collections;
pub use deletions::{DeletionsAsk, deletions};
pub use events::{EventsAsk, events};
pub use overlap::{OverlapAsk, overlap};
pub use relay::{RelayAsk, relay};
pub use replication::{ReplicationAsk, replication};
