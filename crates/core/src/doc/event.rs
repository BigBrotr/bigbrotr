//! An event as the documents have it: its body, the level at which it is stored, and its marks.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The seven fields of NIP-01, hex in lower case; `lean` has `content` null, `meta` also `tags` and `sig`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventBody {
    /// The event id, lower-case hex.
    #[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
    pub id: String,
    /// The public key of the author, lower-case hex.
    #[schemars(title = "Author")]
    #[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
    pub pubkey: String,
    pub created_at: u64,
    /// The kind number.
    pub kind: u16,
    /// The tags of the event as signed; null at the level `meta`.
    pub tags: Option<Vec<Vec<String>>>,
    /// The content of the event as signed; null at a level that does not keep it.
    pub content: Option<String>,
    /// The signature, lower-case hex; null at the level `meta`.
    #[schemars(title = "Signature")]
    #[schemars(regex(pattern = "^[0-9a-f]{128}$"))]
    pub sig: Option<String>,
}

// docs/spec/api.md#conventions.
/// The storage level of the stored body; only a `full` event is a valid Nostr event. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Stored {
    Full,
    Lean,
    Meta,
}

/// What a later event or the time changed for this one. A mark is null while its table is not built.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Marks {
    /// A kind 5 by the same author targets it.
    pub deletion_requested: Option<bool>,
    /// A NIP-40 `expiration` in the past.
    pub expired: Option<bool>,
    /// A kind 62 of the author covers it.
    pub vanish_requested: Option<bool>,
    /// A newer version of a replaceable or addressable event exists.
    pub replaced: bool,
}
