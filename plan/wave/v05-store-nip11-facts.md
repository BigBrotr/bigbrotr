Title: relay show, relay show --checks and relay list give the NIP-11 fields as the relay states them, and relay list --requires payment reads them
Type: Feature
Labels: critical
Milestone: v0.5
Lane: store
Depends on: v05-store-check-facts, v05-census-nip11-facts, #733, #2165

**Goal.** `latest.nip11`, the `nip11` items of the checks page, and `software`, `version` and `declared_nips` of the relay list come from the stored facts of the latest `nip11` check, which also decides `--requires payment`.

**Context.** `docs/spec/api.md#res-relay`, `docs/spec/api.md#res-relays` (the filters `nip`, `software`, `requires`), `docs/spec/census.md#checks` ("`declared_nips` is the NIP-11 `supported_nips` of the latest `nip11` check"), `docs/spec/census.md#check-result` (`docs`). `crates/store/src/lookup/relays.rs` `item()` sets the three list fields to `None`; `Requires::Payment` of #2165 matches no relay before v0.5 (#2182: "the last `nip11` check"). `relay_latest` of every type: #733. #746 takes `declared_nips` for `nip` from here.

**Design.** The mapping of #v05-store-check-facts takes `conformance_errors` and `rule_version` from the row and the `facts` of its `doc` from `docs` with `FINAL` (the row of the newest rules); a row with no document gives the fields `null` and `[]`. The relay list takes the same check as `relay show` (the newest census row that ran) from the `nip11` rows of `relay_latest`, one per relay, joined with `docs` in one statement; only a relay whose row there is a `skip` reads `checks` by the key `(type, host, relay)`, so no read scans every `nip11` row. A `facts` value that does not read into the type is a `LookupError::Row`. Hostile, race and restricted cases: a 64 KiB `software` with control characters is returned as stored; a `doc` not yet in `docs` gives `null` fields; a reader with no `SELECT` on `docs` gets the problem of the lookup. Out of scope: `tested_nips` (#746), the text (#748).

**Acceptance**
- [ ] `lookup::nip11_facts` (real engines): three documents (every field; one key of `limitation`; a `retention` entry `"time": null`): `latest.nip11` and the checks items equal the stored facts key for key, with the codes and version of their row; a `fail` row gives the fields `null` and `[]`; a body written again under rule version 2 gives its version-2 facts
- [ ] `lookup::relay_list_nip11`: on 4 relays (a document; a document then a `fail` row 1 h later; a document then a `skip` `monitor` row; none) the three fields equal those of `latest.nip11`: `null` for the second, the document for the third; `nip` 40 selects by `declared_nips`; `requires` `payment` lists only the relays whose latest check states `payment_required` true
- [ ] `lookup::nip11_facts_refused`: a `facts` value of another shape (an array; `max_limit` as a string) gives the problem of the lookup for the relay and its checks page, and no field of it
