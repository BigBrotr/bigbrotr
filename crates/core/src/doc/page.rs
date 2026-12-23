//! The keys that every page ends with (docs/spec/api.md#pagination).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The keys that every page ends with (docs/spec/api.md#pagination); a page document flattens them after the
/// fields of its object, so the key order of the examples holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Page {
    /// The keyset cursor of the next page: base64url, no padding, of `{"k": <sort key of the last row>, "f": <filter
    /// hash>}`; null at the end, and nowhere else: a page with it can have fewer items than asked, also none.
    pub next: Option<String>,
    /// The read path the plan chose.
    pub plan: String,
    /// The time `w` of the last acknowledged batch: every row received before it is in the answer.
    pub as_of_ms: i64,
}

/// The keys that a page of a statistics document ends with (docs/spec/api.md#res-stats). It has no `as_of_ms`: its
/// numbers are complete to `cut.as_of`, not to the last acknowledged batch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StatsPage {
    /// The keyset cursor of the next page, as in [`Page`]; null on the last page.
    pub next: Option<String>,
    /// The read path the plan chose.
    pub plan: String,
}
