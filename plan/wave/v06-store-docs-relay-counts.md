Title: The NIP-11 versions of a relay and the relay counts have their lookups and their Query doors, on the rows of the relay list
Type: Feature
Labels: critical
Milestone: v0.6
Lane: store, serve
Depends on: v04-serve-relay-collection, #728, #746, #2165

**Goal.** `lookup::docs` gives `bigbrotr.docs/1` and one NIP-11 version of a relay, `lookup::relay_counts` gives `bigbrotr.relay_counts/1`, and `Query::docs` and `Query::relay_counts` call them, so the routes `-/docs`, `-/docs/{sha256}` and `/v1/relays/counts` of #788 have their builders.

**Context.** `docs/spec/api.md#res-relay` (`…/-/docs`: the NIP-11 versions with sha256 and the first and last time fetched; `…/-/docs/{sha256}`: `{"sha256", "fetched_ms", "document"}`, or `"raw"` when the body is not valid JSON), `#res-relays` (`/v1/relays/counts?by=state|health|network|country&scope=`: the filters of `/v1/relays`; a relay with no value under `null`; with `by=country` a relay on a CDN address under `"cdn"`, never under a country), `docs/spec/web.md#map` (its source). Tables: `checks.doc` and `docs` (#728). `lookup::relays` gives `country: None`; #746 fills it in the core from the latest `geo` check.

**Design.** Both lookups beside `lookup::relays` in `crates/store/src/lookup/`. `docs` reads the `nip11` rows of the relay's addresses that have a `doc`, one item per `doc`, newest first; with a sha256 it gives that version from its `docs` row. `relay_counts` takes the `RelayFilter` and the values by relay id that `Query::relays` hands to `lookup::relays` (#v04-serve-relay-collection), the `country` of #746 among them, and groups the same filtered rows, so the list and the map never differ. Hostile, race and restricted cases: a body of 1 MiB that is not JSON (`raw`); a sha256 that only another relay served (`404`); a relay added to the registry during the read (one snapshot). Out of scope: the routes (#788), the NIP-11 fields (#732).

**Acceptance**
- [ ] `lookup::relay_counts`: 9 relays over states, healths and two networks: each `by` of `state`, `health`, `network` and each `scope` gives items, `total`, `addresses`, `addresses_cdn` and `scopes` equal to the test's own SQL; `total` and `scopes` equal `counts` of `lookup::relays` on the same rows
- [ ] `query::relays_by_country`: `geo` checks give 3 relays `DE`, 2 `US`, and `US` for the address in the test CDN ranges that 2 more relays share; 2 relays have none: `by=country` gives `DE` 3, `US` 2, `"cdn"` 2 and `null` 2, and the filter `country=DE` of the list gives the same 3 relays
- [ ] `lookup::docs`: a relay with three versions, one not valid JSON: the page lists each sha256 with its first and last fetch, newest first; one version gives the parsed document, or `raw` for the third; a sha256 that only another relay served gives `404 not-found`
- [ ] `query::docs_and_counts_doors`: `Query::docs` and `Query::relay_counts` give the documents of their lookups, and a relay that is not in the registry gives `404 not-found`
