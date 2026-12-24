//! What the record has of the collected relays (docs/spec/api.md#res-relay, `collection`), as its caller read it: the
//! relay document and each item of the relay list show the same values.

use std::collections::HashMap;

use bigbrotr_core::doc::{Collection, MissingWord, Reach, RelayItem};

/// The values of every collected relay, or of the one that a document asks for.
#[derive(Clone, Debug, Default)]
pub struct Collections {
    /// By registry number.
    pub of: HashMap<u32, Collection>,
    /// Those of a relay that no row of the record names.
    pub other: Collection,
    /// The fields that no relay has a value of, each with its word.
    pub missing: Vec<(&'static str, MissingWord)>,
    /// The reach of every relay that has a share, collected or not: the census measures it, for the relay list alone.
    pub reach: HashMap<u32, Reach>,
    /// Why no relay has a reach; `None`: a relay without one was not measured.
    pub no_reach: Option<MissingWord>,
}

impl Collections {
    /// Those of a relay that collect does not read. Its document shows them when collect began to read it meanwhile.
    pub fn not_collected() -> Collections {
        let fields = [
            "events_30d",
            "days",
            "seen_on_no_other",
            "removals",
            "history",
        ];
        Collections {
            missing: fields.map(|f| (f, MissingWord::NotCollected)).to_vec(),
            ..Collections::default()
        }
    }

    /// The `collection` of the relay with the number `relay`, and the paths that its document adds to `missing`.
    pub(super) fn object(&self, relay: u32) -> (Collection, Vec<(String, MissingWord)>) {
        let missing = self.missing.iter();
        let missing = missing.map(|(field, word)| (format!("collection.{field}"), *word));
        (self.of(relay).clone(), missing.collect())
    }

    /// Fills the fields of the record of `item`, the item of the relay with the number `relay`.
    pub(super) fn fill(&self, item: &mut RelayItem, relay: u32) {
        let of = self.of(relay);
        item.events_30d = of.events_30d;
        item.seen_on_no_other.clone_from(&of.seen_on_no_other);
        item.removals.clone_from(&of.removals);
        item.history.clone_from(&of.history);
        let missing = self.missing.iter().filter(|(field, _)| *field != "days");
        let missing = missing.map(|(field, word)| ((*field).to_owned(), *word));
        item.missing.0.extend(missing);
    }

    /// Fills the reach of `item`, the item of the relay with the number `relay`.
    pub(super) fn fill_reach(&self, item: &mut RelayItem, relay: u32) {
        item.reach = self.reach.get(&relay).cloned();
        if item.reach.is_none() {
            let word = self.no_reach.unwrap_or(MissingWord::NotMeasured);
            item.missing.0.push(("reach".to_owned(), word));
        }
    }

    fn of(&self, relay: u32) -> &Collection {
        self.of.get(&relay).unwrap_or(&self.other)
    }
}
