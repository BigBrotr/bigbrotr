//! Who reads an event of a restricted kind from a relay: a party of it, which is its author or a key of its `p` tags
//! (docs/spec/api.md#restricted-events). The kinds are those of `RESTRICTED`, which no other place lists.
//!
//! A filter is read in parts that share no event: what everyone may read, the restricted events that a key of the reader
//! signed, and those of others that name one. Each part of a party is led by its keys (`Share::leads`), so no read
//! touches a restricted event of others, and neither the rows of a request nor its time say that there are any.

use std::sync::Arc;

use bigbrotr_core::kinds::RESTRICTED;
use bigbrotr_core::{Event, Kind, PubKey};

use crate::filter::Filter;
use crate::plan::{Path, Table};

/// The keys that a reader has proven, sorted, as `Filter::matches` wants the lists of a filter. With none, no restricted
/// event is for it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Party {
    keys: Arc<[PubKey]>,
    /// The same as a `p` tag writes them: an event can have thousands, and is held against each subscription.
    hex: Arc<[String]>,
}

/// The events of a filter that one read gives.
pub(crate) struct Part {
    pub(crate) filter: Filter,
    pub(crate) share: Share,
}

/// Which events of a filter a part has, by their party.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Share {
    /// Those of the kinds that everyone may read.
    #[default]
    Open,
    /// The restricted ones that a key of the reader signed: the `authors` of the part.
    Signed,
    /// The restricted ones of other authors with a `p` tag of a key of the reader: the `#p` of the part.
    Addressed {
        /// Of a key of the reader: the part above has them.
        not_by: Party,
        /// The `#p` that the filter itself has.
        and_p: Option<Vec<String>>,
    },
}

impl Party {
    /// The number of the keys.
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn has(&self, key: &PubKey) -> bool {
        self.keys.binary_search(key).is_ok()
    }

    /// With `key` beside them.
    #[must_use]
    pub fn with(&self, key: PubKey) -> Party {
        if self.has(&key) {
            return self.clone();
        }
        let mut keys: Vec<PubKey> = self.keys.iter().copied().chain([key]).collect();
        keys.sort_unstable();
        Party {
            hex: keys.iter().map(|key| hex::encode(key.0)).collect(),
            keys: keys.into(),
        }
    }

    pub(crate) fn keys(&self) -> &[PubKey] {
        &self.keys
    }

    /// The restricted kinds that `f` names while no key is proven. It reads the filter alone: a refusal that looked at the
    /// events would say that there are some.
    pub fn withheld(&self, f: &Filter) -> Vec<u16> {
        let of = f.kinds.iter().copied().filter(|_| self.is_empty());
        of.filter(|kind| Kind(*kind).is_restricted()).collect()
    }

    pub(crate) fn may_read(&self, event: &Event) -> bool {
        let is_named = |tag: &Vec<String>| match tag.as_slice() {
            [name, value, ..] => name == "p" && self.hex.binary_search(value).is_ok(),
            _ => false,
        };
        !event.kind.is_restricted()
            || self.has(&event.pubkey)
            || !self.is_empty() && event.tags.iter().any(is_named)
    }

    /// The parts of `f`, each of its events in one of them.
    pub(crate) fn parts(&self, f: &Filter) -> Vec<Part> {
        let is_restricted = |kind: &u16| Kind(*kind).is_restricted();
        let (named, open): (Vec<u16>, Vec<u16>) = f.kinds.iter().copied().partition(is_restricted);
        let has_every_kind = f.kinds.is_empty();
        let mut parts = Vec::new();
        if has_every_kind || !open.is_empty() {
            parts.push(Part {
                filter: Filter {
                    kinds: open,
                    without_restricted: has_every_kind,
                    ..f.clone()
                },
                share: Share::Open,
            });
        }
        let kinds = match has_every_kind {
            true => RESTRICTED.iter().map(|kind| kind.0).collect(),
            false => named,
        };
        if self.is_empty() || kinds.is_empty() {
            return parts;
        }
        let (mine, others): (Vec<PubKey>, Vec<PubKey>) = match f.authors.is_empty() {
            true => (self.keys.to_vec(), Vec::new()),
            false => f.authors.iter().copied().partition(|key| self.has(key)),
        };
        let of_others = f.authors.is_empty() || !others.is_empty();
        if !mine.is_empty() {
            parts.push(Part {
                filter: Filter {
                    kinds: kinds.clone(),
                    authors: mine,
                    ..f.clone()
                },
                share: Share::Signed,
            });
        }
        if of_others {
            let mut tags = f.tags.clone();
            let and_p = tags.insert('p', self.hex.to_vec());
            parts.push(Part {
                filter: Filter {
                    kinds,
                    authors: others,
                    tags,
                    ..f.clone()
                },
                share: Share::Addressed {
                    not_by: self.clone(),
                    and_p,
                },
            });
        }
        parts
    }
}

impl Share {
    /// Whether a walk of `path` reads no restricted event of others.
    pub(crate) fn leads(&self, path: &Path) -> bool {
        match self {
            Share::Open => true,
            Share::Signed => {
                matches!(path.main, Table::Events | Table::ByAuthor) && path.sets.is_empty()
            }
            Share::Addressed { .. } => path.main == Table::Tags('p') && path.sets.is_empty(),
        }
    }
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::EventId;

    use super::*;

    const ME: PubKey = PubKey([1; 32]);
    const MINE_TOO: PubKey = PubKey([2; 32]);
    const X: PubKey = PubKey([3; 32]);
    const Y: PubKey = PubKey([4; 32]);

    fn event(kind: u16, pubkey: PubKey, p: &[PubKey]) -> Event {
        Event {
            id: EventId([9; 32]),
            pubkey,
            created_at: 1,
            kind: Kind(kind),
            tags: p
                .iter()
                .map(|key| vec!["p".to_owned(), hex::encode(key.0)])
                .collect(),
            content: String::new(),
            sig: [0; 64],
        }
    }

    /// With its lists sorted, as `Filter::parse` gives them.
    fn filter(kinds: &[u16], authors: &[PubKey], p: &[PubKey]) -> Filter {
        let mut f = Filter {
            kinds: kinds.to_vec(),
            authors: authors.to_vec(),
            limit: 10,
            ..Filter::default()
        };
        if !p.is_empty() {
            let mut p: Vec<String> = p.iter().map(|key| hex::encode(key.0)).collect();
            p.sort();
            f.tags.insert('p', p);
        }
        f
    }

    /// Whether the read of `part` gives `event`, as its statement says it.
    fn gives(part: &Part, event: &Event) -> bool {
        let names = |values: &[String]| event.tags.iter().any(|tag| values.contains(&tag[1]));
        part.filter.matches(event)
            && match &part.share {
                Share::Open | Share::Signed => true,
                Share::Addressed { not_by, and_p } => {
                    !not_by.has(&event.pubkey) && and_p.as_deref().is_none_or(names)
                }
            }
    }

    // Property: each event that a filter matches and that the reader may have is in exactly one part, and no other event
    // is in any: for no key, one and two, for a kind of the set and others, with the reader as the author, as the first or
    // the second `p` tag, as both and as none. Source of truth: the rule of docs/spec/api.md#restricted-events, written
    // here once more over the event.
    #[test]
    fn each_event_in_one_part() {
        let nobody = Party::default();
        let one = nobody.with(ME);
        let two = one.with(MINE_TOO);
        assert_eq!((one.with(ME).len(), two.len()), (1, 2));
        let mut events = Vec::new();
        for kind in [1, 4, 78, 1059, 30078] {
            for author in [ME, MINE_TOO, X] {
                for p in [
                    &[][..],
                    &[ME],
                    &[X, ME],
                    &[ME, MINE_TOO],
                    &[X, Y],
                    &[Y, MINE_TOO],
                ] {
                    events.push(event(kind, author, p));
                }
            }
        }
        for party in [&nobody, &one, &two] {
            for kinds in [&[][..], &[1], &[4], &[1, 1059], &[78, 30078]] {
                for authors in [&[][..], &[ME], &[X], &[ME, X]] {
                    for p in [&[][..], &[X], &[ME], &[Y, ME]] {
                        let f = filter(kinds, authors, p);
                        let parts = party.parts(&f);
                        for e in &events {
                            let is_party = party.has(&e.pubkey)
                                || e.tags
                                    .iter()
                                    .any(|t| party.keys().iter().any(|k| hex::encode(k.0) == t[1]));
                            let is_open = e.kind == Kind(1);
                            let want = f.matches(e) && (is_open || is_party);
                            let given = parts.iter().filter(|part| gives(part, e)).count();
                            assert_eq!(given, usize::from(want), "{party:?} {f:?} {e:?}");
                            assert_eq!(party.may_read(e), is_open || is_party);
                        }
                    }
                }
            }
        }
        assert_eq!(
            nobody.withheld(&filter(&[1, 4, 30078], &[], &[])),
            [4, 30078]
        );
        assert!(nobody.withheld(&filter(&[], &[], &[])).is_empty());
        assert!(one.withheld(&filter(&[4], &[], &[])).is_empty());
    }
}
