Title: relay show, relay show --checks and relay list give the NIP-11 fields as the relay states them, and relay list --requires payment reads them
Type: Feature
Labels: critical
Milestone: v0.5
Lane: store
Depends on: v05-store-check-facts, v05-census-nip11-facts, #2165

**Goal.** `latest.nip11`, each `nip11` item of the checks page, and `software`, `version` and `declared_nips` of each relay of the list come from the stored facts, and `--requires payment` selects the relays whose NIP-11 states `payment_required` true.

**Context.** `docs/spec/api.md#res-relay` (`latest.nip11`; `limitation` and `retention` as the relay states them), `docs/spec/api.md#res-relays` (`software`, `version`, `declared_nips`, the filters `nip`, `software`, `requires`), `docs/spec/census.md#check-result` (`conformance`, `rule_version`, `docs.facts`). `crates/store/src/lookup/relays.rs` `item()` sets the three list fields to `None`, and `Requires::Payment` of #2165 (PR #2191) matches no relay before v0.5. #746 (its Goal names every v0.5 field of the list) takes `declared_nips` for its `nip` filter from here; #748 prints the fields.

**Design.** The mapping of #v05-store-check-facts takes the `facts` of the row's `doc` from `docs` and `conformance_errors` and `rule_version` from the row; a row with no document gives the fields `null` and `[]`. The relay list reads, for every relay that its filters judge, the newest census `nip11` row with a document and its facts in one statement; `--requires payment` is `limitation.payment_required` true there. A `facts` value that does not read into the type is a `LookupError::Row`, never a guessed field. Hostile, race and restricted cases: a 64 KiB `software` with control characters is returned as stored; a `doc` whose `docs` row is not stored yet gives the fields `null`, as a row with no document; a reader with no `SELECT` on `docs` gets the problem of the lookup. Out of scope: `tested_nips` (#746), the text (#748).

**Acceptance**
- [ ] `lookup::nip11_facts` (real engines): `nip11` rows of three documents (every field; one key of `limitation`; a `retention` entry with `"time": null`): `latest.nip11` and the checks items equal the stored facts key for key, with `conformance_errors` and `rule_version` of their row, by the test's own SQL; a `fail` row gives the fields `null` and `[]`
- [ ] `lookup::relay_list_nip11`: on 3 relays (two documents, one with none) the relay list gives `software`, `version` and `declared_nips` of the newest `nip11` row with a document, `null` for the third; `nip` 40 selects by `declared_nips`; `requires` `payment` lists only the relay whose facts state `payment_required` true
- [ ] `lookup::nip11_facts_refused`: a `facts` value of another shape (an array; `max_limit` as a string) gives the problem of the lookup for the relay and its checks page, and no field of it
