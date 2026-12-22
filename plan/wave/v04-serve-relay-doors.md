Title: Query answers relay, relays, checks, sessions and the event scan through store::lookup, each statement under the request's limits
Type: Feature
Labels: critical
Milestone: v0.4
Lane: serve, store
Depends on: #683, #2165

**Goal.** `Query::relay`, `Query::relays`, `Query::checks`, `Query::sessions` and `Query::event_scan` give the documents of the v0.3 lookups with the errors of the core and the operator budget on each statement, so `relay show`, `relay list` and `event --scan` can call the core (#702) and serve has a door for each (#788).

**Context.** `docs/spec/code.md`, "The read doors" (from v0.4 `Query` calls the same `store::lookup` functions, and the CLI calls `Query`), `#workspace` (the `Query` methods). `docs/spec/api.md#res-relays`, `#res-relay` (`-/checks`, `-/sessions`), `#res-event` (`event --scan`), `#budget` (the row and time settings with each statement), `#pagination`. The lookups are `relay`, `relays`, `checks`, `sessions` and `event_scan` of `crates/store/src/lookup.rs`; their statements carry no setting (`scan`: a read of `bb.event` from `since`). `read::doors_through_query` of #702 fails on any call to `store::lookup` from `crates/bigbrotr/src/`, and no issue named these methods (the review of PR #2224). The relay list filters: #2165.

**Design.** Each method calls its lookup with the collect settings that `Query::new` takes once, and maps `LookupError` as `Query::event` does. The lookups take an optional limits value that they send with each statement (`max_rows_to_read`, `max_execution_time`); a refusal for the row limit (code 158) is `422 query-too-broad`. The cursors stay those of the lookups. Hostile, race and restricted cases: relay URLs with `%2D`, `-` and an IPv6 literal (`docs/spec/api.md#relay-path`); a relay registered during a walk of the list; a scan whose `since` passes the budget. Out of scope: the v0.4 statistics fields (#v04-serve-relay-collection), `docs` and `relay_counts` (#v06-store-docs-relay-counts).

**Acceptance**
- [ ] `query::relay_doors_equal_lookup`: on a `TempDb` with 6 relays (one alias, one not collected), checks and sessions, each method gives the document of its lookup for the same input, byte for byte without `as_of_ms`, for each scope and sort of the list and each filter of `-/checks` and `-/sessions`
- [ ] `query::relay_door_errors`: a URL not in the registry gives `404 not-found` naming the relay; a cursor of the checks of relay A sent for relay B, or for the sessions of A, gives `400 cursor-filter-mismatch`; `limit` 501 gives `400 invalid-filter` naming `limit`
- [ ] `query::relay_pages_walk`: 1,234 checks of one relay walked with `limit` 500 give three pages, each row once, newest first, and `next` `null` on the last
- [ ] `query::scan_under_budget`: `event_scan` finds a stored id from a `since` before it; with a budget below the rows of the scan it gives `422 query-too-broad` whose `fix` names `since`, and its statement in `system.query_log` carries the settings of the budget
