Title: The nip11 check keeps each NIP-11 document version once with its extracted fields, and its row holds the conformance codes
Type: Feature
Labels: critical
Milestone: v0.5
Lane: census, core, store, store-schema, app, collect, net
Depends on: #645

Replaces: #732, #2256

**Goal.** The census runs `nip11` at its cadence: a `checks` row per check with the document hashes, conformance codes and `rule_version`; a `docs` row per document version with its `facts`.

**Context.** Go on from the branch `732-nip11-document-versions` (281a4303b): `census::nip11` is there, no role calls it. `docs/spec/census.md#checks`, `#nip11-rules`, `#check-result`, `#cadence`; `docs/spec/data.md#census-tables`, `#fold`; `docs/spec/collect.md#limits`. Fetch: `net::fetch`.

**Design.** `conformance` and `rule_version` go into the `CREATE` of `checks`, last. `CensusEpoch` gets a `docs` step before `checks`. `census_reads` gives, per relay, the newest `nip11` row with a document, and `first_at` of a stored sha256. A `docs` row is written when `doc_norm` changes, else `doc` names the stored version; a lower `rule_version` there: the same body again, new facts, same `first_at`.

The `GET` is a turn of its own, 20 s after its `open`. The interval of a host stays under the 60 and counts it: ⌈relays ÷ 20⌉ × 30 min, one `core` function for `census::checks` and `store::lookup::relay`; the pace line at 40 relays stays. `budget.rs` counts max(read + 1, 3) for the others at a relay. Out of scope: `#host-part` (`v05-census-host-part`), the `GET` of validation (#1098), readers of `facts`, 30166 (#739).

**Acceptance**
- [ ] `nip11::volatile_document`: three hourly checks of the replay `CatchAll` document give 3 `checks` rows with one `doc_norm`, 1 `docs` row, every `doc` in `docs`; a changed `software` gives a second
- [ ] `nip11::limit_and_absence`: 1 MiB + 1 byte gives `fail`, no `docs` row; no document gives `http` 404, `[]` and 0; after a failed `open`, `nip11` runs. `nip11::cadence`: every second check; `down` at its first answered round; `dormant` with an answered re-check
- [ ] `nip11::facts_with_document`: `docs.facts` reads into `Nip11Check`: a string `max_limit` absent, a retention `time` `null` kept; a second relay keeps `first_at`. `nip11::conformance_in_row`: only `cors` differs without the header
- [ ] `nip11::facts_follow_the_rules`: after rows of `rule_version` 0 the same `sha256` and `first_at` with `facts` and version 1
- [ ] `nip11::logs_hold_no_relay_bytes` (`crates/census/tests/nip11.rs`); `schema::tables_match_data_md`, `schema_md_is_fresh`
- [ ] New numbers: `checks_dial` (`nip11` `fail` `http`), `round_paced` (906 rows, 121 s), `late_not_failed` (60 rows; the `GET` counts in the next hour), `budget_enforced` (`open` + `nip11` rows at least 10; `conns_hour` = upgrades + `GET`s), `others_counted_before_the_first_dial` (0, 0, 9), `addr::table_matches_spec` (3 an hour), `host_intervals` (20 relays 30 min; 21 and 40 60 min; 41 90 min)
