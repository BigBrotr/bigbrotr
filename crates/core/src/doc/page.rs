//! The keys that every page ends with (docs/spec/api.md#pagination).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Links, StatsLinks};

/// The items of a page of a request that names no `limit` (docs/spec/api.md#pagination).
pub const DEFAULT_LIMIT: u16 = 100;

/// What an answer cost, beside the path of its read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Cost {
    /// The rows that ClickHouse read for it. An event whose copies no merge has joined yet is a row for each copy. Null for
    /// a request without a token on a public installation: the rows are also those of the events that it does not get.
    pub rows: Option<u64>,
    /// The time of the read, in milliseconds.
    pub ms: u64,
}

/// A document that says what it cost.
pub trait Costed {
    fn cost_mut(&mut self) -> &mut Cost;
}

/// `costed!(EventsDoc: page.cost)`: where a document has it.
macro_rules! costed {
    ($($doc:ident: $($at:tt).+),+ $(,)?) => {
        $(impl $crate::doc::Costed for $doc {
            fn cost_mut(&mut self) -> &mut $crate::doc::Cost {
                &mut self.$($at).+
            }
        })+
    };
}
pub(crate) use costed;

/// The keys that every page ends with (docs/spec/api.md#pagination); a page document flattens them after the
/// fields of its object, so the key order of the examples holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Page {
    /// The cursor of the next page, to send as `cursor`; null on the last page.
    pub next: Option<String>,
    /// The read path the plan chose.
    pub plan: String,
    pub cost: Cost,
    /// Every row that collect put into an epoch before this time, by live or by history, is in the answer.
    pub as_of_ms: i64,
    pub links: Links,
}

/// The keys that a page of a statistics document ends with (docs/spec/api.md#res-stats). It has no `as_of_ms`: its
/// numbers are complete to the insert day `cut.as_of`, not to the newest epoch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StatsPage {
    /// The cursor of the next page, to send as `cursor`; null on the last page.
    pub next: Option<String>,
    /// The read path the plan chose.
    pub plan: String,
    pub cost: Cost,
    pub links: StatsLinks,
}
