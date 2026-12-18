Title: The store gives the census its reads: the relays with their health, the due candidates, the host budget, the rows of a time range and the canary counts
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store

**Goal.** The census of #v03-census-checks, #v03-census-validation, #v03-census-judge and #v03-census-canary reads every row through `Store` or `Coordination`, so `crates/census` needs no engine client (`docs/spec/code.md#dependency-rules`, rule 7).

**Context.** The review of plan PR #1724 ("The open risk"): no door gives health, the host budget, `checks` or `rounds`. `docs/spec/census.md#health-evidence` (a `live` row counts for each slice it overlaps), `#canary`, `#reading` (addresses: the `checks` row of each relay's latest census `open`). The lock and `census_status`: PR #1724.

**Design.** Module `crates/store/src/census_reads.rs` (not PR #1724's `census.rs`); typed rows with the enums of `core`:
- `Store::census_relays()`: each `active` or `dormant` relay with a host: id, URL, host id and name, network, state, health, `state_at`, `recheck_at`, `refused_since`; one snapshot.
- `Store::state_log_heads(relays)`: per relay its newest `relay_state_log` row, the `at` of its newest `answered` row and its newest change of state: what rebuilds `core::relay_state::Relay`.
- `Store::due_candidates(now, limit)`: `candidate::due`. `Coordination::host(host, at)`: `relay_status::read_host`.
- `Store::census_rows(from, to)`: `open` and `read` rows of both writers with `at` in `[from, to)` and `live` rows that overlap it, in `at` order, with the fields of `core::relay_state::{Open, Read}`.
- `Store::rounds(from, to)`. `Store::canary_counts(from, to)`: census `read` rows per relay and host, counted by status, reason and `auth_challenge`; the census applies the answer rule.
- `Store::addresses(relays)`: distinct and CDN addresses; one function with `store::lookup` (#630).

ClickHouse reads run as the store's user (`census` in the role). Its PR names the reads in `docs/spec/code.md#workspace` (`Spec change:`). Out of scope: writes (#v03-store-census-writes).

**Acceptance**
- [ ] `census_reads::registry_equals_sql`: on a seeded registry (every state and health; no `relay_status` or log row; an import pseudo relay) `census_relays`, `state_log_heads`, `due_candidates` and `Coordination::host` (two relays of one host; hour and day roll over at the injected `at`) equal the test's own SQL
- [ ] `census_reads::rows_by_time`: rows at both edges of a range, a `live` row from before it into it, and a range across a month give exactly the rows of `docs/spec/census.md#health-evidence`, in `at` order
- [ ] `census_reads::canary_and_rounds`: census `read` rows of 8 days on 12 relays of 10 hosts give the test's own `GROUP BY` of 7 days; collect rows never count; `rounds` gives its range
- [ ] `census_reads::address_counts`: 6 relays on 2 addresses and 3 on an address of a test CDN ranges file give 2 addresses and 1 CDN address
- [ ] Hostile and restricted: a stored URL that the URL rules refuse fails only its relay; every read passes as the ClickHouse user `census`
