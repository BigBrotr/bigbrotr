//! The read path of a filter (docs/spec/api.md#read-paths): one path per filter shape, the first row of the table that
//! the filter allows. Pure: the table test of `choose` is the whole rule.

use crate::filter::{EventSort, Filter};

/// A read path. `as_str` is the informative `plan` of every page: a client must not branch on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    /// `ids`: `id_index` (8-byte id prefix), then the key of `events`.
    IdIndex,
    /// `coordinates`: the key of `events` with the current-state rules (docs/spec/data.md#current-state).
    Address,
    /// `authors` + `kinds`: the key of `events`.
    EventsKey,
    /// `authors` without `kinds`: `by_author`, then the key of `events`.
    ByAuthor,
    /// A single-letter tag: `tags`, then the key of `events`.
    Tags,
    /// `kinds`, no author, no tag: `by_time`, then the key of `events` (the global feed).
    ByTime,
    /// Only `since` / `until`, or no field: `by_time` on the window, with no condition on the kind.
    Window,
    /// `sort = arrived_ms`: the walk of `by_arrival` (docs/spec/api.md#arrival).
    Arrival,
    /// `relay` with no field that an earlier row reads: `sightings` by `created_at`, then `id_index` and the key of
    /// `events`.
    RelaySightings,
    /// `search`: the text index, whatever else the filter has: the ranking needs every match.
    Search,
}

impl Plan {
    pub fn as_str(self) -> &'static str {
        match self {
            Plan::IdIndex => "id_index",
            Plan::Address => "address",
            Plan::EventsKey => "events_key",
            Plan::ByAuthor => "by_author",
            Plan::Tags => "tags",
            Plan::ByTime | Plan::Window => "by_time",
            Plan::Arrival => "arrival",
            Plan::RelaySightings => "relay_sightings",
            Plan::Search => "search",
        }
    }
}

/// The first path of docs/spec/api.md#read-paths that `f` allows. A search ranks every match, so it allows only its own
/// row, and a path by `created_at` gives no arrival order, so neither does `sort = arrived_ms`; `relay` is a row of its
/// own only when no earlier row reads the filter, and is a condition on the rows of that row otherwise.
pub fn choose(f: &Filter) -> Plan {
    if f.search.is_some() {
        Plan::Search
    } else if f.sort == EventSort::ArrivedMs {
        Plan::Arrival
    } else if !f.ids.is_empty() {
        Plan::IdIndex
    } else if !f.coordinates.is_empty() {
        Plan::Address
    } else if !f.authors.is_empty() && !f.kinds.is_empty() {
        Plan::EventsKey
    } else if !f.authors.is_empty() {
        Plan::ByAuthor
    } else if !f.tags.is_empty() {
        Plan::Tags
    } else if !f.kinds.is_empty() {
        Plan::ByTime
    } else if f.relay.is_some() {
        Plan::RelaySightings
    } else {
        Plan::Window
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use bigbrotr_core::nip19::Coordinate;
    use bigbrotr_core::url::canonical;
    use bigbrotr_core::{EventId, Kind, PubKey};

    use super::{Plan, choose};
    use crate::filter::{EventSort, Filter};

    fn filter(edit: impl FnOnce(&mut Filter)) -> Filter {
        let mut f = Filter {
            limit: 100,
            ..Filter::default()
        };
        edit(&mut f);
        f
    }

    // Property: one filter per row of the table gets the path of its row, and a filter that two rows allow gets the
    // earlier one. Source of truth: the table of docs/spec/api.md#read-paths, row by row, read by hand.
    #[test]
    fn choose_table() {
        let id = EventId([1; 32]);
        let pk = PubKey([2; 32]);
        let address = Coordinate {
            kind: Kind(30023),
            pubkey: pk,
            d: "a".to_owned(),
        };
        let relay = canonical("wss://relay.example.com").unwrap();
        let tag = BTreeMap::from([('t', vec!["nostr".to_owned()])]);
        let rows: Vec<(&str, Filter, Plan)> = vec![
            ("ids", filter(|f| f.ids = vec![id]), Plan::IdIndex),
            (
                "coordinates",
                filter(|f| f.coordinates = vec![address.clone()]),
                Plan::Address,
            ),
            (
                "authors + kinds",
                filter(|f| {
                    f.authors = vec![pk];
                    f.kinds = vec![1];
                }),
                Plan::EventsKey,
            ),
            ("authors", filter(|f| f.authors = vec![pk]), Plan::ByAuthor),
            ("one tag", filter(|f| f.tags = tag.clone()), Plan::Tags),
            ("kinds", filter(|f| f.kinds = vec![1]), Plan::ByTime),
            (
                "kinds + time",
                filter(|f| {
                    f.kinds = vec![1];
                    f.since = Some(10);
                    f.until = Some(20);
                }),
                Plan::ByTime,
            ),
            ("only since", filter(|f| f.since = Some(10)), Plan::Window),
            ("nothing", filter(|_| ()), Plan::Window),
            (
                "arrival",
                filter(|f| f.sort = EventSort::ArrivedMs),
                Plan::Arrival,
            ),
            (
                "relay",
                filter(|f| f.relay = Some(relay.clone())),
                Plan::RelaySightings,
            ),
            (
                "relay + time",
                filter(|f| {
                    f.relay = Some(relay.clone());
                    f.since = Some(10);
                }),
                Plan::RelaySightings,
            ),
            (
                "search",
                filter(|f| f.search = Some("relays".to_owned())),
                Plan::Search,
            ),
            // two rows: the earlier one
            (
                "ids + coordinates",
                filter(|f| {
                    f.ids = vec![id];
                    f.coordinates = vec![address.clone()];
                }),
                Plan::IdIndex,
            ),
            (
                "ids + authors + kinds",
                filter(|f| {
                    f.ids = vec![id];
                    f.authors = vec![pk];
                    f.kinds = vec![1];
                }),
                Plan::IdIndex,
            ),
            (
                "coordinates + tag",
                filter(|f| {
                    f.coordinates = vec![address.clone()];
                    f.tags = tag.clone();
                }),
                Plan::Address,
            ),
            (
                "authors + tag",
                filter(|f| {
                    f.authors = vec![pk];
                    f.tags = tag.clone();
                }),
                Plan::ByAuthor,
            ),
            (
                "tag + kinds",
                filter(|f| {
                    f.tags = tag.clone();
                    f.kinds = vec![7];
                }),
                Plan::Tags,
            ),
            (
                "kinds + relay",
                filter(|f| {
                    f.kinds = vec![1];
                    f.relay = Some(relay.clone());
                }),
                Plan::ByTime,
            ),
            (
                "relay + search",
                filter(|f| {
                    f.relay = Some(relay.clone());
                    f.search = Some("x".to_owned());
                }),
                Plan::Search,
            ),
            (
                "ids + search",
                filter(|f| {
                    f.ids = vec![id];
                    f.search = Some("x".to_owned());
                }),
                Plan::Search,
            ),
            (
                "ids + arrival",
                filter(|f| {
                    f.ids = vec![id];
                    f.sort = EventSort::ArrivedMs;
                }),
                Plan::Arrival,
            ),
        ];
        for (row, f, plan) in rows {
            assert_eq!(choose(&f), plan, "{row}");
        }
        assert_eq!(Plan::Window.as_str(), "by_time");
        assert_eq!(Plan::RelaySightings.as_str(), "relay_sightings");
    }
}
