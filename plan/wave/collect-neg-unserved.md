Title: A NIP-77 session ends ok with its unserved ids counted, unless they are above 1% of its need ids and at least 10, so an id that a relay never serves no longer stops its history
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect
Depends on: store-neg-unserved-window

**Goal.** One function of `collect::scheduler` ends a NIP-77 session by `docs/spec/collect.md#nip77`; `/metrics` counts them.

**Context.** The owner's decisions of 2026-12-15 (`DECISIONS.md`). `collect-scheduler-runs` (plan PR #1383) and #collect-neg-unserved-runs call it.

**Design.** `scheduler/unserved.rs`, no clock, no I/O. `Tally`, one per NIP-77 session: `need(n)` per piece; `wanted(id)` for every need id without a body that the session passes to `Store::want`, also when an earlier session left its row; `failed(id)` at the id's third failed attempt; `sighted(id)` at the ack of an epoch with a sighting of the id on the session's relay. It holds an id only from its `wanted`: `sighted` removes it, `failed` marks it, in any order; any other call is dropped. From 1,000,000 failed ids on, a failure only adds to the count and no `sighted` lowers it. `Tally::end(self, status, window, &Counter) -> End`: `missing` counts the failed ids; `ok` becomes `violation` with `t_from = t_to` when `missing × 100 > need` and `missing ≥ 10`, else keeps its window; any other status stays and covers nothing; `unserved` holds the first 100 failed ids; the counter `bb_bigbrotr_unserved_ids_total` adds `missing` once. Out of scope: the runner, the `wanted` rows, presence (#store-schema-presence-unserved).

**Acceptance**
- [ ] `neg::unserved_id_covers_window`: a `nip77` replay relay announces 1 id of 10,000 in its newest month that it never serves (`Hostile::Advertise`) and holds an older month. Through `plan::next`, `Handle::history`, `Handle::fetch`, the `Tally` and the store writer, its first 2 `neg` sessions cover both months `ok` (`Relay.covered`, read from `sessions FINAL`), the first with `missing` 1 and that id in `unserved`; the counter reads 1
- [ ] `unserved::tally_matches_model`: a proptest against a model, `need` 1 to 20,000, `wanted`, `failed` and `sighted` in any order (race), also of ids never wanted: an id counts exactly when, after its `wanted`, it has a `failed` and no `sighted`; the Tally holds exactly the open and the failed ids; `violation` exactly when `missing × 100 > need` and `missing ≥ 10`; `unserved` is the first 100
- [ ] `unserved::bounded`: hostile: 2,000,000 `sighted` calls on ids never wanted leave the Tally with 0 ids; 1,000,010 ids wanted and failed, then each sighted: it holds 1,000,000 ids and `missing` is 1,000,010
- [ ] `unserved::hostile_edges`: `need` 1,000 with 10 unserved: `ok` with its window; with 11: `violation`, nothing covered; `need` 500 with 9: `ok`; with 10: `violation`; `interrupted` and `inconsistent` stay, covering nothing; restricted: a kind 1059 id counts as any other
