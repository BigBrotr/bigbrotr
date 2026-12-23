Title: The nip11 check keeps each NIP-11 document version once with its extracted fields, and its row holds the conformance codes
Type: Feature
Labels: critical
Milestone: v0.5
Lane: census, core, store, store-schema

Replaces: #732, #2256

**Goal.** The census runs `nip11` at its cadence: a `checks` row per check with the document hashes, conformance codes and `rule_version`; a `docs` row per document version with its `facts`.

**Context.** Go on from the branch `732-nip11-document-versions` (281a4303b): `census::nip11` is there, no role calls it. `docs/spec/census.md#checks`, `#nip11-rules`, `#check-result`, `#cadence`; `docs/spec/data.md#census-tables`, `#fold`; `DECISIONS.md` "The census extracts NIP-11 once". Fetch: `net::fetch`.

**Design.** `conformance` and `rule_version` go into the `CREATE` of `checks`, last. `CensusEpoch` gets a `docs` step before `checks`, with its id. `census_reads` gives, per relay, the newest `nip11` row with a document, and `first_at` of a stored sha256. A `docs` row is written when `doc_norm` changes, else `doc` names the stored version; a lower `rule_version` there: the same body again, new facts, same `first_at`.

The interval of a host stays under the 60 of today and counts the `GET`: ⌈relays ÷ 20⌉ × 30 min, from one `core` function for `census::checks` and `store::lookup::relay`. 40 relays stay at 60 min: the pace line does not change. Out of scope: the part of the census (`#host-part`) and the row "2 an hour" of `collect.md#limits` (`v05-census-host-part`); the `GET` of validation, which only the alias test reads (#1098); readers of `facts`; 30166 tags (#739).

**Acceptance**
- [ ] `nip11::volatile_document`: three hourly checks of the replay `CatchAll` document give 3 `checks` rows with one `doc_norm`, 1 `docs` row, every `doc` found in `docs`; a changed `software` gives a second
- [ ] `nip11::limit_and_absence`: 1 MiB + 1 byte gives `fail`, no `docs` row; no document gives `fail` `http` 404, `[]` and 0, the relay stays `active`; after a failed `open`, `nip11` runs
- [ ] `nip11::cadence` (fake clock): every second check of an `up` relay; a `down` one at its first answered round; a `dormant` one with an answered re-check. `host_intervals`: 20 relays 30 min, 21 and 40 60 min, 41 90 min
- [ ] `nip11::facts_with_document`: `docs.facts` reads into `Nip11Check` with the stated keys only: a string `max_limit` absent, a retention `time` `null` kept; a second relay with the document keeps `first_at`. `nip11::conformance_in_row`: one body with and without `Access-Control-Allow-Origin` differs only by `cors`, sorted, version 1
- [ ] `nip11::facts_follow_the_rules`: with stored rows of `rule_version` 0, the next check writes the same `sha256` and `first_at` with `facts` and version 1; `docs FINAL` holds one row each
- [ ] `nip11::logs_hold_no_relay_bytes` (`crates/census/tests/nip11.rs`, in process, every level): marker strings in every field; `schema::tables_match_data_md`, `schema_md_is_fresh`
