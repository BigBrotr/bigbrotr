Title: The nip11 check keeps each NIP-11 document version once with its extracted fields, its row holds the conformance codes, and the census keeps to its part of a host's connections
Type: Feature
Labels: critical
Milestone: v0.5
Lane: census, core, store, store-schema, app

Replaces: #732, #2256

**Goal.** The census runs `nip11` at its cadence: one `checks` row per check with the document hashes, the conformance codes and `rule_version`; one `docs` row per version with its `facts`; at most 10 new connections an hour to a host.

**Context.** Go on from the branch `732-nip11-document-versions` (281a4303b): `census::nip11` is there. `docs/spec/census.md#checks`, `#nip11-rules`, `#check-result`, `#cadence`, `#host-part`; `docs/spec/data.md#census-tables`, `#fold`; `DECISIONS.md`: "The census extracts NIP-11 once", "The census has a part of 10". Fetch: `net::fetch`.

**Design.** `conformance` and `rule_version` go into the `CREATE` of `checks`, last. `CensusEpoch` gets a `docs` step before `checks`, with its census id. `census_reads` gives, per relay, the newest `nip11` row with a document, and `first_at` of a stored sha256. A `docs` row is written when `doc_norm` changes, else `doc` names the stored version; a lower `rule_version` in that row: the named body again, new facts, same `first_at`. One `core` function gives the interval of a host to `census::checks` and `store::lookup::relay`. `pace.host_ceiling_per_h` becomes `host_census_per_h` (10), and the pace line ends "(the census opens at most 10 new connections an hour to a host)": code, `census.md#reading`, `cli.md`, `api.md` and `crates/bigbrotr/tests/read.rs` together; `collect.md#limits`: census 3 an hour to a relay, 10 to a host. Out of scope: readers of `facts`, 30166 tags (#739).

**Acceptance**
- [ ] `nip11::volatile_document`: three hourly checks of the replay `CatchAll` document give 3 `checks` rows with one `doc_norm`, 1 `docs` row, every `doc` found in `docs`; a changed `software` gives a second
- [ ] `nip11::limit_and_absence`: 1 MiB + 1 byte gives `fail`, no `docs` row; no document gives `fail` `http` 404, `[]` and 0, the relay stays `active`; after a failed `open`, `nip11` runs. `nip11::conformance_in_row`: one body with and without `Access-Control-Allow-Origin` differs only by `cors`, sorted, version 1
- [ ] `nip11::facts_with_document`: `docs.facts` reads into `Nip11Check` with the stated keys only: a string `max_limit` absent, a retention `time` `null` kept; a second check writes no `docs` row, a second relay keeps `first_at`
- [ ] `nip11::facts_follow_the_rules`: with stored rows of `rule_version` 0, also of the volatile document, the next check writes the same `sha256` and `first_at` with `facts` and version 1; `docs FINAL` holds one row each
- [ ] `checks::host_part` as `census.md#exit-tests` states it; the intervals of `#host-part` from the `core` function, and in `relay show`
- [ ] `logs_hold_no_relay_bytes` also runs the census, with marker strings in every NIP-11 field; `schema::tables_match_data_md` with the two columns required, `schema_md_is_fresh`
