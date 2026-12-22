Title: The relay document and the relay list carry their v0.4 statistics: events in 30 days, the days, seen only here and the history of the sessions
Type: Feature
Milestone: v0.4
Lane: serve
Depends on: v04-serve-relay-doors, #700

**Goal.** `Query::relay` fills `collection` (`events_30d`, `days`, `seen_only_here`, `history`) and `Query::relays` fills `seen_only_here` and `history` of each item, with their denominators and missing words, so `relay show` and `relay list` print the v0.4 fields that #702 promises.

**Context.** `docs/spec/api.md#res-relay` (`collection`: from the statistics tables with provenance `all`, `null` for a relay that is not collected), `#res-relays` (`events_30d` "seen by this installation"; `seen_only_here` with `share`, `declared` and the denominators; `history` with `from`, `covered_ratio`, `last_status`), `#denominators`, `#conventions` ("Missing words"). `crates/store/src/lookup/relay.rs` sets `collection: None`, and `lookup/relays.rs` sets `seen_only_here` and `history` to `None`. #700 fills `events_30d` of the list (`stats::relay_list_events_30d`) and owns `query::stats`; the tables are `relay_day` (#689) and `seen_only_here` (#697); the denominators come from #693 and #690. No issue fills `collection` or the two list fields (the plan of 2026-12-22), and #702 (`read::doors_through_query`) prints them.

**Design.** In the query core, over the `bb.*` views as `query::stats` reads them: `events_30d` and `days` from `relay_day`; `seen_only_here` of the last complete month from `bb.seen_only_here` with `query::denominator::month_kindless`; `history` from the relay's `req` and `neg` sessions. One function fills both documents, so a relay has the same values in each. Hostile, race and restricted cases: an alias (no `collection`); a relay seen only through an import (no import pseudo relay is counted); a table being rebuilt (its last good state, as #700). Out of scope: `removals` (#746), the text (#702).

**Acceptance**
- [ ] `query::relay_collection`: on the fixture of `coverage_tables_equal_sessions` with 3 insert days done, `collection` of a collected relay equals the direct queries: `events_30d` and `days` over `events` and the local `sightings` through the relay map, `seen_only_here` with its denominators, and `history` over its `req` and `neg` sessions
- [ ] `query::relay_list_v04_fields`: each item of the relay list carries the `seen_only_here` and `history` of its relay document; a known relay that is not collected has both `null` with `missing` "not collected"; `sort=events_30d` puts the `null` relays last
- [ ] `query::collection_low_coverage`: a month with `weighted_ratio` 0.7 sets `low_coverage` on `seen_only_here` of every relay, and the number is still given
