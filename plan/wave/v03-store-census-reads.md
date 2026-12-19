Title: The store gives the census its reads and the budget of a URL with no relay row: relays with health, due candidates, host budgets, rows of a time range, canary counts
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store

**Goal.** The census and `relay add` read every row and count every dial through `Store` or `Coordination`, never an engine client (`docs/spec/code.md#dependency-rules`, rule 7).

**Context.** Reviews of plan PRs #1724 and #1730: no door gives health, `checks` or `rounds`; `count_connection`, `pause_host` and `read_host` need a relay or host id that a candidate lacks (`docs/spec/collect.md#limits`). `docs/spec/census.md#health-evidence`, `#canary`. Lock and `census_status`: PR #1724; address counts: #630.

**Design.** Module `crates/store/src/census_reads.rs`; typed rows with the enums of `core`:
- `Store::census_relays()`: each `active` or `dormant` relay with a host: id, URL, host id and name, network, state, health, `state_at`, `recheck_at`, `refused_since`; one snapshot.
- `Store::state_log_heads(relays)`, from PostgreSQL: per relay its newest log row, the `at` of its newest `answered` row, its newest change of state, whether it was ever `active` or `alias`.
- `Store::due_candidates(now, limit)`: `candidate::due`. `Coordination::host(host, at)`: `relay_status::read_host`.
- For a URL with no relay row: `Coordination::url_host(url, at)` (the pause and counts of its host, when the host has relays), `count_url` (in the row of the host's lowest relay id), `pause_url` (`pause_host` of that host); with no relay of the host, nothing.
- `Store::census_rows(from, to)`: the `open`, `read` and overlapping `live` rows of both writers in `[from, to)`, in `at` order, as `core::relay_state::{Open, Read}`.
- `Store::rounds(from, to)`. `Store::canary_counts(from, to)`: census `read` rows per relay and host, by status, reason, `auth_challenge`.

Its PR names the doors in `docs/spec/code.md#workspace` (`Spec change:`).

**Acceptance**
- [ ] `census_reads::registry_equals_sql`: on a seeded registry (every state and health; no `relay_status` or log row; an import pseudo relay) `census_relays`, `state_log_heads`, `due_candidates` and `Coordination::host` (two relays of one host, across an hour and a day) equal the test's own SQL
- [ ] `census_reads::url_budget`: a URL of a host with 2 relays reads their pause and summed counts, `count_url` adds 1 to the host's sum, `pause_url` reaches both rows; a URL of an unknown host gives `None` and writes nothing
- [ ] `census_reads::rows_by_time`: rows at both edges of a range, a `live` row from before it into it, and a range across a month give the rows of `docs/spec/census.md#health-evidence`, in `at` order
- [ ] `census_reads::canary_and_rounds`: census `read` rows of 8 days on 12 relays of 10 hosts give the test's own `GROUP BY` of 7 days; collect rows never count; `rounds` gives its range
- [ ] Hostile and restricted: a stored URL that the URL rules refuse fails only its relay; every read passes as the ClickHouse user `census`
