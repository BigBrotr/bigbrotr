Title: The census opens its connections at its quarter of [resources] new_connections_per_second, and a check that waits for its turn is late and gets no fail row
Type: Feature
Milestone: v0.3
Lane: census, app
Depends on: #1900, v03-net-pace-gap, #1828

Replaces: #1751, #634

**Goal.** Every open of the census waits for its turn in the census part of the key, one open every ⌈4,000 / value⌉ ms, so a round never starts its 200 parallel checks in one second.

**Context.** A part of the census checks (#634, #1751) beside #1900, which keeps its six boxes: what waits for #634 or #1751 waits for this issue too (`tools/next`, "Replaces:"). `DECISIONS.md`, the row of `[resources] new_connections_per_second`; `docs/spec/census.md#pace`, item 6; `docs/spec/config.md#resources`. With no pace a round of 302 due relays opens about 200 connections in one second, and a network path of the development host broke at 5 a second. `Table::pace(gap)`: #v03-net-pace-gap. The census gap of `config::Derived`: #1828. The role (`crates/bigbrotr/src/census.rs`, lane app) reads no configuration file today.

**Design.** `bigbrotr census` reads the file as `config check` does and gives the census gap of `Derived` to `bigbrotr_census`, which calls `table.pace(gap)` once on its one `addr::Table`, before its first dial. Every later dial path of the census (validation, #1753) takes that table. The start line of the role logs the gap. The wait for a turn is like the wait for the 4 opens a second of an address: outside the open timeout and `ms`, never a `fail` or `skip` row. The `at` of a row stays the start of its check, the instant of its count in the shared budget (`docs/EXIT.md#v0.3` row 11 counts the connections of a clock hour from `checks`). Out of scope: `relay add`, the parts (`Derived`), a pace that adapts.

**Acceptance**
- [ ] `census::round_paced`: at the key 20, a round with 302 due replay relays on distinct addresses opens them at least 200 ms apart, all within 61 s, and every check has its `ok` row (test clock; the replay relays' own list of upgrade instants is the oracle)
- [ ] `census::late_not_failed`: at the key 1 (gap 4 s), 20 relays counted in the last 10 s of a UTC clock hour open over the next 80 s: no `fail` or `skip` row, and each `open` row has its `at` in the hour of its count (the test's own list of count instants)
- [ ] `bigbrotr census` with `new_connections_per_second = 5` in its file logs a gap of 800 ms on its start line; with 0 it exits 2 with the rule of `config check` and opens nothing
