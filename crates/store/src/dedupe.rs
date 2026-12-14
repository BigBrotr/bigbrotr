//! What the writer is told about the id of a copy (docs/spec/code.md#interfaces). The map that answers it, its
//! window loads and its fallback read come with the dedupe map (docs/spec/collect.md#dedupe-map).

/// The answer of the dedupe map for the id of an admitted copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// No body of this id is stored or in an open epoch: the copy brings its body.
    New,
    /// The body is stored or in an open epoch, with the signature of this fingerprint: the copy is only a sighting.
    Known { sig8: [u8; 8] },
    /// The map cannot tell; the fallback read on the `events` key decides. The writer writes the body: a body row
    /// of a stored id is harmless, because the version rule keeps the row with the earliest `ins` (docs/spec/data.md#events).
    Unsure,
}
