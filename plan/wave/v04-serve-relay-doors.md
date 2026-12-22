Title: Query answers relay, relays, checks, sessions and the event scan through store::lookup, each statement under the limits of its door
Type: Feature
Labels: critical
Milestone: v0.4
Lane: serve, store
Depends on: #683, #2165

**Goal.** `Query::relay`, `Query::relays`, `Query::checks`, `Query::sessions` and `Query::event_scan` give the documents of the v0.3 lookups with the errors of the core, the relay doors under the operator budget and the scan under the limits of SQL, so `relay show`, `relay list` and `event --scan` can call the core (#702) and serve has a door for each (#788).

**Context.** `docs/spec/code.md`, "The read doors", `#workspace`. `docs/spec/api.md#res-relays`, `#res-relay` (`-/checks`, `-/sessions`), `#res-event` (`event --scan`), `#budget`, `#pagination`. A scan reads whole months of `events` (`created_at` is the third key column), over 200 M rows on a busy archive, and it is the fix that `index-incomplete` prints. The lookups (`crates/store/src/lookup.rs`) send no setting with their statements. `read::doors_through_query` of #702 fails on a call to `store::lookup` from `crates/bigbrotr/src/`.

**Design.** Each method calls its lookup with the collect settings of `Query::new` and maps `LookupError` as `Query::event` does. The lookups take an optional limits value that they send with each statement (`max_rows_to_read`, `max_execution_time`); a refusal for rows or time (codes 158, 159) is `422 query-too-broad`. `event_scan` sends none, as `bigbrotr sql`: the profile of `reader` holds (600 s). The cursors stay those of the lookups. Hostile, race and restricted cases: relay URLs with `%2D`, `-` and an IPv6 literal (`docs/spec/api.md#relay-path`); a relay registered during a walk of the list; a scan over its 600 s (`422`). Out of scope: the v0.4 statistics fields (#v04-serve-relay-collection), `docs` and `relay_counts` (#v06-store-docs-relay-counts).

**Acceptance**
- [ ] `query::relay_doors_equal_lookup`: on a `TempDb` with 6 relays (one alias, one not collected), checks and sessions, each method gives the document of its lookup for the same input, byte for byte without `as_of_ms`, for each scope and sort of the list and each filter of `-/checks` and `-/sessions`
- [ ] `query::relay_door_errors`: a URL not in the registry gives `404 not-found` naming the relay; a cursor of the checks of relay A sent for relay B, or for the sessions of A, gives `400 cursor-filter-mismatch`; `limit` 501 gives `400 invalid-filter` naming `limit`
- [ ] `query::relay_pages_walk`: 1,234 checks of one relay walked with `limit` 500 give three pages, each row once, newest first, and `next` `null` on the last
- [ ] `query::scan_under_sql_limits`: among 50,000 events of one month, with a request budget of 1,000 rows, `event_scan` finds a stored id from a `since` one day before it, and `checks` gives `422 query-too-broad`; in `system.query_log` only the second has `max_rows_to_read`; an unknown id gives `404 not-found`
