Title: The relay document and the relay list carry their v0.4 statistics: events in 30 days, the days, seen only here and the history of the sessions
Type: Feature
Labels: critical
Milestone: v0.4
Lane: serve, store
Depends on: v04-serve-relay-doors, #700

**Goal.** `Query::relay` fills `collection` (`events_30d`, `days`, `seen_only_here`, `history`) and `Query::relays` fills `events_30d`, `seen_only_here` and `history` of each item before the page is sorted and cut, so `relay show` and `relay list` print the v0.4 fields that #702 promises, and the default sort of the list is by events.

**Context.** `docs/spec/api.md#res-relay` (`collection`: from the statistics tables, `null` for a relay that is not collected), `#res-relays` (`sort=events_30d`, `seen_only_here`, `history`), `#denominators`, `#conventions` ("Missing words"). `crates/store/src/lookup/relays.rs` sets the three fields to `None`, then sorts (`Sort::Events30d`), applies the cursor and truncates: a value that the core adds after it cannot order the list. `lookup/relay.rs` sets `collection: None`. #700 gives the count of a relay (`stats::relay_list_events_30d`) and owns `query::stats`; tables: `relay_day` (#689), `seen_only_here` (#697); denominators: #693, #690.

**Design.** The core reads the values of every collected relay first, over the `bb.*` views, in one function for both documents: `events_30d` and `days` from `relay_day`; `seen_only_here` of the last complete month with `query::denominator::month_kindless`; `history` from the `req` and `neg` sessions. `lookup::relays` takes them as a map by relay id and puts them into the items before its filter, sort and cut; the cursor stays its own (value, URL). Hostile, race and restricted cases: an alias (no `collection`); a relay seen only through an import; a value that changes between two pages (no error); a table being rebuilt (its last good state, as #700). Out of scope: `removals` (#746), the text (#702).

**Acceptance**
- [ ] `query::relay_collection`: on the fixture of `coverage_tables_equal_sessions` with 3 insert days done, `collection` of a collected relay equals the direct queries: `events_30d` and `days` over `events` and the local `sightings` through the relay map, `seen_only_here` with its denominators, `history` over its sessions
- [ ] `query::relay_list_by_events`: collected relays `wss://a` (1 event), `wss://b` (5), `wss://c` (9) and `wss://d`, known and not collected: with the default sort, scope `known` and `limit` 2 the first page is `c, b`, the page of its cursor `a, d`; `d` has the three fields `null` with `missing` "not collected"
- [ ] `query::relay_list_v04_fields`: each item of the list carries the `events_30d`, `seen_only_here` and `history` of its relay document
- [ ] `query::collection_low_coverage`: a month with `weighted_ratio` 0.7 sets `low_coverage` on `seen_only_here` of every relay, and the number is still given
