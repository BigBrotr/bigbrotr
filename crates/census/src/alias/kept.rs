//! What a run keeps of the answers of its tests, so that a test that finds no room goes on where it stopped and asks
//! nothing twice (docs/spec/census.md#kept-answers).

use std::cmp::Reverse;
use std::collections::HashMap;
use std::hash::Hash;

use bigbrotr_core::url::RelayUrl;

use super::{Answer, Document};
use crate::discover::mark;

/// What was not used for this long goes (start value). The budget gives a test its room within an hour.
pub(super) const KEPT_MS: i64 = 7_200_000;
/// The endpoints with kept answers, and the URLs whose test goes on, at most (start value): 30 MB for both, 70 at most.
const KEPT: usize = 2_000;

/// Values by `K`, at most `KEPT`. When it is full the domain with the most gives its oldest one, so nobody pushes out what
/// is kept for others with the names of one domain.
#[derive(Debug)]
pub(super) struct Kept<K, V> {
    of: HashMap<K, Entry<V>>,
}

#[derive(Debug)]
struct Entry<V> {
    domain: u64,
    /// Its last use.
    at_ms: i64,
    value: V,
}

impl<K, V> Default for Kept<K, V> {
    fn default() -> Kept<K, V> {
        Kept { of: HashMap::new() }
    }
}

impl<K: Clone + Eq + Hash, V> Kept<K, V> {
    pub(super) fn get(&mut self, key: &K, at_ms: i64) -> Option<&mut V> {
        let entry = self.of.get_mut(key);
        let entry = entry.filter(|e| at_ms < e.at_ms.saturating_add(KEPT_MS))?;
        entry.at_ms = at_ms;
        Some(&mut entry.value)
    }

    /// Keeps `value`, which is about a host of `url`.
    pub(super) fn put(&mut self, key: K, url: &RelayUrl, at_ms: i64, value: V) {
        if self.of.len() >= KEPT && !self.of.contains_key(&key) {
            self.make_room(at_ms);
        }
        let domain = mark(url.domain());
        let entry = Entry {
            domain,
            at_ms,
            value,
        };
        self.of.insert(key, entry);
    }

    pub(super) fn remove(&mut self, key: &K) {
        self.of.remove(key);
    }

    fn make_room(&mut self, at_ms: i64) {
        self.of
            .retain(|_, e| at_ms < e.at_ms.saturating_add(KEPT_MS));
        if self.of.len() < KEPT {
            return;
        }
        let mut domains: HashMap<u64, usize> = HashMap::new();
        for entry in self.of.values() {
            *domains.entry(entry.domain).or_default() += 1;
        }
        let first = self.of.iter().max_by_key(|(_, e)| {
            let has = domains.get(&e.domain).copied();
            (has, Reverse(e.at_ms))
        });
        if let Some(first) = first.map(|(key, _)| key.clone()) {
            self.of.remove(&first);
        }
    }
}

/// The `until` of a look and the answers of its two URLs. `None`: a side gave no valid answer.
type Answers = (i64, Option<[Answer; 2]>);

/// What the test of one URL learned.
#[derive(Debug, Default)]
pub(super) struct Said {
    /// By the mark of the other URL and the number of the look.
    pub(super) looks: HashMap<(u64, usize), Answers>,
    /// By the mark of the URL.
    pub(super) documents: HashMap<u64, Document>,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use bigbrotr_core::url::canonical;

    use super::*;

    // Property: what is kept has a bound, and a stranger with many names of one domain, or many addresses, pushes out his
    // own: of each other domain the one entry stays, whatever its age. What nobody used for 2 h is gone. Source of truth:
    // docs/spec/census.md#kept-answers; the entries counted here.
    #[test]
    fn a_domain_pushes_out_its_own() {
        let url = |text: &str| canonical(text).unwrap();
        let mut kept: Kept<String, usize> = Kept::default();
        kept.put("real".into(), &url("wss://relay.real.example"), 0, 0);
        kept.put("address".into(), &url("wss://203.0.114.1"), 1, 0);
        for n in 0..3 * KEPT {
            let name = url(&format!("wss://h{n}.flood.example"));
            kept.put(format!("name {n}"), &name, 2, n);
        }
        assert_eq!(kept.of.len(), KEPT);
        assert!(kept.get(&"real".into(), 3).is_some());
        assert!(kept.get(&"address".into(), KEPT_MS).is_some());
        assert!(kept.get(&"real".into(), 3 + KEPT_MS).is_none());
    }
}
