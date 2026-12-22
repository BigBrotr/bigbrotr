Title: Over HTTP an anonymous reader gets no number of one relay that holds a withheld kind, and no cost of a read shows one
Type: Feature
Labels: critical
Milestone: v0.6
Lane: core, serve, store
Depends on: #791, #787, #797, v04-serve-withheld-kinds-core, v06-data-relay-statistics-without-withheld, v06-serve-index-stats-index-resolve, v06-serve-route-names-meta

**Goal.** A `public` installation gives no visitor a way round the rule of the withheld kinds: not a total that no kind splits, not the cost of a read, not a second route to the same fact.

**Context.** `docs/spec/api.md#withheld` (points 1, 2, 5, 6 and 10; the four tests), `#access` (the fixed charge of a read that names a key), `#conventions` (the `etag` of the body that the caller gets), `docs/spec/security.md#public-mode`. The core holds the rule by the class of the caller (#v04-serve-withheld-kinds-core); the access layer of #791 makes the caller. `relay_day` counts the pairs of a withheld kind apart, and the other statistics of one relay are built without them (#v06-data-relay-statistics-without-withheld).

**Design.** The access layer passes `Anonymous` to every read of a public route. In the relay documents: `kinds` of `/v1/stats/relays/{relay}` has no item of a withheld kind; `events_30d` (also as a sort key) and `days` are the count less `withheld`; `received`, and `found` and `missing` of a session, are `null` with `token_required`. An anonymous read that names a key is charged a fixed 100,000 rows (start value); its `query-too-broad` has no `estimate` and `fits` `null`; `over_budget` is decided from the rows of the kinds that the reader sees. `resolve` answers as the resource does. `GET /v1` and `/v1/meta` hold `anonymous.withheld_kinds`. Ordinary cases: a relay with only withheld kinds (zeros); a token (every number whole). Out of scope: the pages; the relay interface (#v09-serve-relay-withheld-kinds); `export --public`.

**Acceptance**
- [ ] `access::withheld_counts_whole_ended_periods` over HTTP: kind 4 by an ended day and month equals the test's own SQL on `/v1/events/count` and `/v1/stats/events`; one hour, the running day, `relay=` and a filter with a key give no number
- [ ] `access::withheld_events_change_no_answer` (real engines): after new kind 4 and 1059 events dated today on one relay, by a key that also has public events, every public route but the read of such an event by its id gives the same body, `etag`, status and charge as before, but for `as_of_ms`; `days` and `events_30d` of that relay are unchanged
- [ ] `access::public_never_lists_withheld` over every route of the router, `resolve` among them: no item, no `not_found` and no cursor names an event of a withheld kind, but for the read by that id; with a `read` token every one is there
- [ ] `meta::anonymous_names_the_withheld_kinds`: `/v1/meta` and `GET /v1` hold `anonymous.withheld_kinds` equal to the set of `core::kinds`
