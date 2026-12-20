Title: The chain writes by_arrival beside events, synced, with no deadline and no skip, inside the acknowledgement
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store
Depends on: #619, v04-schema-stats-tables

Replaces: #684

**Goal.** The chain writes one `by_arrival` row per body row in the `events` step, synced, with no deadline and no skip, so that an epoch is never acknowledged without its `by_arrival` rows and a client that walks by arrival never misses a row.

**Context.** `docs/spec/data.md#locators` (`by_arrival`: one row per body row with the epoch number of the batch that acknowledges it; about 11 B per event, estimate). `docs/spec/flow.md#epoch` step 2: `events` with one INSERT per month partition and, in parallel, `by_arrival` with one INSERT; the acknowledgement covers the record tables and `by_arrival`; the other locators keep their 2 s deadline and their skip above 300 parts. `docs/spec/data.md#writer-stopped`: from v0.4 the `by_arrival` insert carries a chain id. `docs/spec/data.md#unclean-stop`: from v0.4 the crash drill checks a `by_arrival` row for every acknowledged body row. The table and the `INSERT` grant of `collect`: #v04-schema-stats-tables. The chain: #619.

**Design.** `Epoch` carries the `by_arrival` rows; `chain::run` writes them beside `events` with the chain id of the table, and fails the epoch as for `events` when that insert fails; the start of collect sends its replace with this id too. Out of scope: the rebuild of `by_arrival` (#v04-ops-by-arrival-rebuild), the arrival walk (#685).

**Acceptance**
- [ ] `chain::by_arrival_never_skipped`: the other locators have more than 300 parts in a partition and skip; `by_arrival` holds a row for every body row of every acknowledged epoch, by the test's own SQL over `events` and `batch`
- [ ] `chain::failure_at_each_step_acknowledges_nothing` passes with the `by_arrival` step added: the right on `by_arrival` revoked, `commit` returns an error and W does not move
- [ ] `chain::by_arrival_after_cache_loss` (fault injection): a page-cache loss made as the crash drill makes it (`docs/spec/code.md#crash-drill`) leaves a `by_arrival` row for every body row of every acknowledged epoch
- [ ] `start::replace_covers_by_arrival`: a running `by_arrival` insert with the chain id ends before the start of collect goes on (`docs/spec/data.md#writer-stopped`)
- [ ] The bytes per event of `by_arrival` and the chain time that its synced insert adds at 10 × live, measured on the replay server and written into `docs/spec/data.md#locators`, whose "Open:" line then keeps only the read cost of an arrival page (#685)
- [ ] Part of `docs/EXIT.md#v0.4` row 6: Arrival walk, and row 9: Crash drill with the statistics
