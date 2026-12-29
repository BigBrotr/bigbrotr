//! What the record has of the collected relays (docs/spec/api.md#res-relay, `collection`), as its caller read it: the
//! relay document and each item of the relay list show the same values.

use std::collections::HashMap;

use bigbrotr_core::doc::{
    Collection, DeclaredBy, DmWithoutAuth, MissingWord, Reach, RelayItem, RelayKeeps,
};

/// The values of a field by registry number, or the word for why no relay has one.
pub type Part<T> = Result<HashMap<u32, T>, MissingWord>;

/// The values of every relay, or of the one that a document asks for.
#[derive(Clone, Debug)]
pub struct Collections {
    /// By registry number.
    pub of: HashMap<u32, Collection>,
    /// Those of a relay that no row of the record names.
    pub other: Collection,
    /// The fields that no relay has a value of, each with its word, by their path in `Collection`.
    pub missing: Vec<(&'static str, MissingWord)>,
    /// The events of the record that have a sighting of each relay, collected or not, imported or not; a relay with none is
    /// not here. `None`: the caller did not count them.
    pub events: Option<Part<u64>>,
    /// The reach of every relay that has a share, collected or not: the census measures it.
    pub reach: Part<Reach>,
    /// The authors that name each relay, collected or not; a relay that no list names is not here.
    pub declared_by: Part<DeclaredBy>,
    /// What the audits measured of each relay, with nothing `declared`; a relay that none compared is not here.
    pub keeps: HashMap<u32, RelayKeeps>,
    /// The direct messages that each relay gave with no login.
    pub dm_without_auth: Part<DmWithoutAuth>,
    /// Those of a relay that no list names, with the day of the lists.
    pub no_author: Option<DeclaredBy>,
}

/// The values of an installation whose collect does not run.
impl Default for Collections {
    fn default() -> Collections {
        Collections {
            of: HashMap::new(),
            other: Collection::default(),
            missing: Vec::new(),
            events: None,
            reach: Err(MissingWord::NotMeasured),
            declared_by: Err(MissingWord::NotCollected),
            keeps: HashMap::new(),
            dm_without_auth: Err(MissingWord::NotCollected),
            no_author: None,
        }
    }
}

impl Collections {
    /// The `collection` of the relay with the number `relay`, and the paths that its document adds to `missing`.
    pub(super) fn object(&self, relay: u32) -> (Collection, Vec<(String, MissingWord)>) {
        let of = self.of(relay);
        let missing = self.missing(of);
        let missing = missing.map(|(field, word)| (format!("collection.{field}"), word));
        (of.clone(), missing.collect())
    }

    /// The fields of `of` that are missing for a known cause: those of every relay, and its removals when no audit
    /// compared it.
    fn missing(&self, of: &Collection) -> impl Iterator<Item = (&'static str, MissingWord)> {
        let removals = ("removals", MissingWord::NotAudited);
        let known = |(field, _): &(&str, MissingWord)| *field == removals.0;
        let is_known = of.removals.is_some() || self.missing.iter().any(known);
        let own = (!is_known).then_some(removals);
        let deleted = of.removals.as_ref().map(|removals| removals.deleted);
        let is_there = move |(field, _): &(&str, MissingWord)| {
            deleted == Some(None) || *field != "removals.deleted"
        };
        self.missing.iter().copied().filter(is_there).chain(own)
    }

    /// Fills the fields of the record of `item`, the item of the relay with the number `relay`.
    pub(super) fn fill(&self, item: &mut RelayItem, relay: u32) {
        let of = self.of(relay);
        item.events_30d = of.events_30d;
        item.seen_on_no_other.clone_from(&of.seen_on_no_other);
        item.removals.clone_from(&of.removals);
        item.history.clone_from(&of.history);
        let missing = self.missing(of);
        let missing = missing.filter(|(field, _)| !matches!(*field, "days" | "arrived_first"));
        let missing = missing.map(|(field, word)| (field.to_owned(), word));
        item.missing.0.extend(missing);
    }

    /// The events of the record that have a sighting of the relay with the number `relay`.
    pub(super) fn events(&self, relay: u32) -> Option<Result<u64, MissingWord>> {
        Some(match self.events.as_ref()? {
            Ok(events) => Ok(events.get(&relay).copied().unwrap_or(0)),
            Err(word) => Err(*word),
        })
    }

    fn of(&self, relay: u32) -> &Collection {
        self.of.get(&relay).unwrap_or(&self.other)
    }
}
