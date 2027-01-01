//! The documents for a reader who sees no secret relay path (docs/spec/api.md#access): every caller of serve without an
//! `ops` token. What an event holds stays as its author signed it.

use super::{
    ChecksDoc, CoverageItems, Nip11VersionDoc, Nip11VersionsDoc, ReadingsDoc, RelayDoc, RelaysDoc,
};
use crate::url::canonical;

/// A document that names relays.
pub trait NamesRelays {
    /// Writes each relay with a secret path in its `/…` form and takes its links away. A set in the order of its
    /// URLs (the addresses of a relay, a content group) gets the order of what it shows, for the place of an item would
    /// tell a part of its path.
    fn hide_paths(&mut self);
}

/// Whether `url` had a secret path.
fn hide(url: &mut String) -> bool {
    match canonical(url) {
        Ok(relay) if relay.secret_path() => {
            *url = relay.shown();
            true
        }
        _ => false,
    }
}

fn hide_all<'a>(urls: impl IntoIterator<Item = &'a mut String>) {
    for url in urls {
        hide(url);
    }
}

/// The addresses of a relay. A relay with a secret path has no document for this reader, so `url` and the links
/// hold none.
impl NamesRelays for RelayDoc {
    fn hide_paths(&mut self) {
        hide_all(&mut self.aliases);
        self.aliases.sort_unstable();
        hide_all(self.twin.iter_mut().chain(&mut self.alias_of));
    }
}

impl NamesRelays for RelaysDoc {
    fn hide_paths(&mut self) {
        for item in &mut self.items {
            if hide(&mut item.url) {
                item.links = None;
            }
        }
    }
}

impl NamesRelays for ChecksDoc {
    fn hide_paths(&mut self) {
        if hide(&mut self.relay) {
            self.links.self_ = None;
        }
    }
}

impl NamesRelays for ReadingsDoc {
    fn hide_paths(&mut self) {
        if hide(&mut self.relay) {
            self.links.self_ = None;
        }
    }
}

impl NamesRelays for Nip11VersionsDoc {
    fn hide_paths(&mut self) {
        if hide(&mut self.relay) {
            self.links.self_ = None;
        }
    }
}

impl NamesRelays for Nip11VersionDoc {
    fn hide_paths(&mut self) {
        if hide(&mut self.relay) {
            self.links.self_ = None;
        }
    }
}

impl NamesRelays for CoverageItems {
    fn hide_paths(&mut self) {
        if let CoverageItems::Relays(items) = self {
            hide_all(items.iter_mut().map(|i| &mut i.relay));
        }
    }
}
