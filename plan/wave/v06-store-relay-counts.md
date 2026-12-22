Title: The store builds bigbrotr.relay_counts/1, the relays and their addresses per state, health, network or country, so /v1/relays/counts has a document to serve
Type: Feature
Labels: critical
Milestone: v0.6
Lane: store, core
Depends on: #746

**Goal.** `Query` builds `bigbrotr.relay_counts/1` for `by` = `state`, `health`, `network` or `country` and `scope` = `collected` or `known`, with the filters of `/v1/relays`, so #788 serves `/v1/relays/counts` with it.

**Context.** `docs/spec/api.md#documents` (`bigbrotr.relay_counts/1`: an object, no CLI command, v0.6), `docs/spec/api.md#res-relays` (the paragraph and the example of `/v1/relays/counts`: `items` of `value`, `relays`, `addresses`, `addresses_cdn`; `null` for a relay with no value; `"cdn"` for a relay on a CDN address with `by=country`; `total`, the distinct addresses of all, `scopes`; "the same registry and `relay_latest` rows as `counts` of `/v1/relays`, and the same addresses (`lookup::address_counts`)"). `crates/core/src/doc/relay.rs` has `RegistryCounts` and `AddressCounts` of the relay list; `crates/store/src/lookup/addresses.rs` `address_counts`. #788 serves the route "with the document that `Query` builds" and names #746, which builds no such document; #800 leaves it out (found by the review of plan PR #2228). The filters and `country` of the list: #746.

**Design.** A type in `crates/core/src/doc/` with the field names of the example. One read takes the relays of the scope that the filters of `lookup::relays` select, groups them by the value, and counts the addresses of each group with `lookup::address_counts`; the top `addresses` count each address once. Hostile, race and restricted cases: an address shared by relays of two values counts in both items and once at the top; an empty registry gives `items` `[]` and totals 0; a relay that changes health during the read is counted under one value only. Out of scope: the route and its parameter errors (#788), the map page (#815).

**Acceptance**
- [ ] `lookup::relay_counts_by` (real engines): 20 relays across states, health, networks and countries, two on one address, one on a CDN address, one with no `geo` row: for each `by` and `scope` each item equals the test's own SQL; the CDN relay is under `"cdn"` with `by=country`, the relay with no `geo` under `null`; the shared address counts once at the top
- [ ] `lookup::relay_counts_filters`: with `network` `tor` and with `nip` 40 the items count only the matching relays and `scopes` stay the totals; the sum of `relays` equals `matching` of `bigbrotr.relays/1` with the same filter
- [ ] The type serializes the example of `docs/spec/api.md#res-relays` byte for byte after a read back
