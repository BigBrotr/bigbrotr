//! The documents for a reader who sees no secret relay path (docs/spec/api.md#access): every caller of serve without an
//! `ops` token. What an event holds stays as its author signed it.

use super::stats::Items;
use super::{
    AuthorDoc, ChecksDoc, CoverageItems, DeletionComplianceDoc, EventRelay, EventRelaysDoc,
    EventsDoc, Nip11VersionDoc, Nip11VersionsDoc, OneGroupDoc, OneGroupItem, OverlapDoc, RelayDoc, RelayReachDoc, RelaysDoc,
    SelectiveAbsenceDoc, SessionsDoc, SpotChecksDoc, StatsRelayDoc,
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

impl NamesRelays for SessionsDoc {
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

impl NamesRelays for EventRelay {
    fn hide_paths(&mut self) {
        hide(&mut self.relay);
        hide_all(self.sightings.iter_mut().filter_map(|s| s.alias.as_mut()));
    }
}

impl NamesRelays for EventRelaysDoc {
    fn hide_paths(&mut self) {
        for item in &mut self.items {
            item.hide_paths();
        }
    }
}

/// The relays that `with=relays` gives to each item.
impl NamesRelays for EventsDoc {
    fn hide_paths(&mut self) {
        let items = self.items.iter_mut().flatten();
        let seen = items.flat_map(|item| item.relays.iter_mut().flatten().flatten());
        hide_all(seen.map(|seen| &mut seen.relay));
    }
}

impl NamesRelays for AuthorDoc {
    fn hide_paths(&mut self) {
        // The order of `relay_list` stays: the list itself is an event, which everybody reads.
        let list = self.relay_list.iter_mut().flatten();
        hide_all(list.map(|declared| declared.relay_mut()));
        hide_all(self.found_on.iter_mut().flatten().map(|f| &mut f.relay));
    }
}

impl NamesRelays for CoverageItems {
    fn hide_paths(&mut self) {
        if let CoverageItems::Relays(items) = self {
            hide_all(items.iter_mut().map(|i| &mut i.relay));
        }
    }
}

impl NamesRelays for StatsRelayDoc {
    fn hide_paths(&mut self) {
        if hide(&mut self.relay) {
            self.links.self_ = None;
        }
        hide_all(self.overlap.iter_mut().flatten().map(|o| &mut o.relay));
        hide_all(self.reach.iter_mut().map(|reach| &mut reach.relay));
    }
}

impl NamesRelays for OverlapDoc {
    fn hide_paths(&mut self) {
        for pair in self.items.iter_mut().flatten() {
            hide_all([&mut pair.relay_a, &mut pair.relay_b]);
        }
        for month in &mut self.groups.months {
            for group in &mut month.joined {
                hide_all(&mut *group);
                group.sort_unstable();
            }
            month.joined.sort_unstable();
        }
    }
}

impl NamesRelays for SpotChecksDoc {
    fn hide_paths(&mut self) {
        hide_all(self.relays_mut());
    }
}

impl NamesRelays for DeletionComplianceDoc {
    fn hide_paths(&mut self) {
        hide_all(self.relays_mut());
    }
}

impl NamesRelays for SelectiveAbsenceDoc {
    fn hide_paths(&mut self) {
        hide_all(self.relays_mut());
    }
}

impl NamesRelays for RelayReachDoc {
    fn hide_paths(&mut self) {
        hide_all(self.relays_mut());
    }
}

/// A relay of which the property is not known is a group of its own, under its URL.
impl NamesRelays for OneGroupDoc {
    fn hide_paths(&mut self) {
        let items = self.items.iter_mut().flat_map(Items::iter_mut);
        hide_all(items.filter_map(|item| match item {
            OneGroupItem::Counted(group) => group.name.as_mut(),
            OneGroupItem::NotRecorded(_) => None,
        }));
    }
}
