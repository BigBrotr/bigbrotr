//! The reads of the registry and of the facts of the relays, as the ClickHouse user of the store and with the limits of
//! the request (`Door`).

mod door;
mod facts;
mod heard;
mod names;
pub(crate) mod registry;
mod relay;

use std::fmt;

#[cfg(feature = "testkit")]
use bigbrotr_core::EventId;

#[cfg(feature = "testkit")]
use crate::Store;

use crate::Error;
use crate::locator::Incomplete;

pub use door::{Door, Limit, Limits};
pub use facts::{Fact, Facts, facts, with_lower_limit};
pub use heard::{LiveReading, heard};
pub use names::{NeverAnswered, last_tries, never_answered};
pub use registry::{
    Address, Collect, Log, Registered, Relays, addresses, all as registered, excluded,
    not_compared, one as registered_one, silent, starting,
};
pub(crate) use relay::system_time;
pub use relay::{
    LISTED_DOWN_HOLD_S, SEEN_ON_NO_OTHER_HIGH, SEEN_ON_NO_OTHER_OF, place, silent_word,
};

/// Why a lookup gives no document. Exit codes of docs/spec/cli.md#exit-codes.
#[derive(Debug)]
pub enum LookupError {
    /// No stored event, and the id index is complete (`404 not-found`).
    NotFound,
    /// No row in an `ids` that can lack that of a stored event: the record may hold the event
    /// (`503 index-incomplete`, docs/spec/api.md#read-paths).
    IndexIncomplete(Incomplete),
    /// The relay of a presence question or of a relay document is not in the registry.
    NoRelay,
    /// A view gave a row outside its documented words: a bug of the view, never an answer.
    Row {
        view: &'static str,
        detail: String,
    },
    Store(Error),
}

impl LookupError {
    pub fn exit_code(&self) -> u8 {
        match self {
            LookupError::NotFound | LookupError::NoRelay => 4,
            LookupError::IndexIncomplete(_) | LookupError::Row { .. } => 1,
            LookupError::Store(e) => e.exit_code(),
        }
    }
}

impl From<Error> for LookupError {
    fn from(e: Error) -> LookupError {
        LookupError::Store(e)
    }
}

impl From<Incomplete> for LookupError {
    fn from(e: Incomplete) -> LookupError {
        LookupError::IndexIncomplete(e)
    }
}

impl fmt::Display for LookupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LookupError::NotFound => f.write_str("not found: no event with this id in the record"),
            LookupError::IndexIncomplete(Incomplete { progress: None, .. }) => {
                f.write_str("cannot answer now: this event is being stored")
            }
            LookupError::IndexIncomplete(_) => f.write_str(
                "cannot answer now: the id index is being rebuilt, so the record may hold this event",
            ),
            LookupError::NoRelay => f.write_str("not found: no relay with this URL in the registry"),
            LookupError::Row { view, detail } => write!(f, "{view} gave a row outside its words: {detail}"),
            LookupError::Store(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for LookupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            LookupError::Store(e) => Some(e),
            _ => None,
        }
    }
}

/// `Ok` for an event that `ids` finds, `IndexIncomplete` where it can lack its row, else `NotFound`, for the tests that
/// break an engine.
#[cfg(feature = "testkit")]
pub async fn find(store: &Store, id: &EventId) -> Result<(), LookupError> {
    let found = crate::door::find(store, *id).await?;
    found.map(drop).ok_or(LookupError::NotFound)
}
