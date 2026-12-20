Title: lookup::address_counts gives the distinct addresses and the CDN addresses of a set of relays, from the newest open check of each
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store

Replaces: #630

**Goal.** `lookup::address_counts` gives, for each set of relays that a caller names, the distinct addresses that the newest `open` of its relays used, CDN addresses apart, so every relay count can carry its addresses.

**Context.** The address read of #630, split off so that the census checks (#1751) wait for it alone. `docs/spec/census.md#reading` (the latest `open`, an overlay relay counts its host name, CDN addresses apart), `docs/spec/api.md#res-relays` (`counts.addresses`), `docs/spec/cli.md#census`. Callers: `census status`, its `active` and `dormant` lines (#1751), and `counts` of `RelaysDoc` (`collected`, `known`). The `checks` rows of both writers carry `ip` and `cdn` (`docs/spec/census.md#check-result`). `relay_latest` holds no address, and the census writes it only from #1758 on.

**Design.** In `crates/store/src/lookup/`: one read of the newest `open` row of each relay in `checks` that ran (never a `skip`), of either writer, with its `ip` and `cdn` and the network and host name of the relay; then in Rust, for each given set of relay ids, the distinct `ip` with an empty `cdn` and the distinct `ip` with a provider. The `ip` is that of the newest row: an older row never stands in for a newest row with no `ip` (`argMax` skips a NULL: see `bb.relay_check_latest`). An overlay relay counts its host name. An `ip` whose rows disagree on `cdn` (the ranges file changed) counts once, by its newest row. It reads as the user of the `Store`: `reader` for the CLI, `census` for the census. The PR adds `lookup::address_counts` to `docs/spec/code.md#workspace` (`Spec change:`). Out of scope: the documents, `census status` (#1751).

**Acceptance**
- [ ] `lookup::address_counts`: `open` rows of 6 relays on 2 addresses and of 3 relays on 1 address with a CDN provider give 9 relays on 2 addresses and 1 CDN address; for two sets that share an address, each count equals the test's own SQL
- [ ] `lookup::address_counts_newest_row`: a relay whose newest `open` has no `ip`, after one that had, counts none; a `skip` row newer than a check that ran changes nothing; a collect `open` newer than the census one counts its `ip`; an address whose rows disagree on `cdn` counts once, by its newest row; a tor relay counts its host name
- [ ] `lookup::address_counts_users`: the same counts as the ClickHouse users `reader` and `census`; a relay with no `open` row and an empty set give 0
