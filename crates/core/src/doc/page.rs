//! The keys that every page ends with (docs/spec/api.md#pagination).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The keys that every page ends with (docs/spec/api.md#pagination); a page document flattens them after the
/// fields of its object, so the key order of the examples holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Page {
    /// The keyset cursor of the next page: base64url, no padding, of `{"k": <sort key of the last row>, "f": <filter
    /// hash>}`; null on the last page of a walk by `created_at`.
    pub next: Option<String>,
    /// The read path the plan chose.
    pub plan: String,
    /// The time `w` of the last acknowledged batch: every row received before it is in the answer.
    pub as_of_ms: i64,
}
