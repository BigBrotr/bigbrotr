Title: lookup::address_counts gives the distinct addresses and the CDN addresses of a set of relays, from the newest open check of each
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store

Replaces: #630

**Goal.** `lookup::address_counts` gives, for each set of relays that a caller names, the distinct addresses that the newest `open` check of its relays used, CDN addresses apart, so every relay count can carry its addresses.

**Context.** The address read of #630, split off so that the census checks (#1751) wait for it alone. `docs/spec/census.md#reading` (the rule), `docs/spec/api.md#res-relays` (`counts.addresses`), `docs/spec/cli.md#census`. Callers: `census status`, its `active` and `dormant` lines (#1751), and `counts` of `RelaysDoc`. Reading surfaces take the census rows only (`method` below 128), collect rows are life-cycle evidence (`docs/spec/census.md#check-result`). `relay_latest` holds no address.

**Design.** In `crates/store/src/lookup/`: one read of the newest census `open` row of each relay in `checks` with status `ok` or `fail` (a `skip` or `unknown` row says nothing of the relay), its `ip` and `cdn`, and the network and host name of the relay; then in Rust, for each given set of relay ids, the distinct `ip` with an empty `cdn` and the distinct `ip` with a provider. The `ip` is that of the newest row: an older row never stands in for a newest row with no `ip` (`argMax` skips a NULL: see `bb.relay_check_latest`). An overlay relay with such a row counts its host name. An `ip` whose rows disagree on `cdn` counts once, by its newest row. It reads as the user of the `Store`: `reader` or `census`. `Spec change:` lines: `docs/spec/code.md#workspace` (the function) and `docs/spec/api.md#res-relays` (the counts by value read their addresses here, not from `relay_latest`). Out of scope: the documents, `census status` (#1751).

**Acceptance**
- [ ] `lookup::address_counts`: `open` rows of 6 relays on 2 addresses and of 3 relays on 1 address with a CDN provider give 9 relays on 2 addresses and 1 CDN address; for two sets that share an address, each count equals the test's own SQL
- [ ] `lookup::address_counts_newest_row`: a relay whose newest `open` has no `ip`, after one that had, counts none; a `skip` or `unknown` row newer than an `ok` one changes nothing; a newer collect `open` changes nothing; an address whose rows disagree on `cdn` counts once, by its newest row; a tor relay with an `open` row counts its host name
- [ ] `lookup::address_counts_users`: the same counts as the ClickHouse users `reader` and `census`; a relay with no such row, a tor relay included, and an empty set give 0
