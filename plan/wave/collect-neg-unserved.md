Title: A NIP-77 session ends ok with its unserved ids counted, unless they are above 1% of its need ids and at least 10, so an id that a relay never serves no longer stops its history
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect
Depends on: store-neg-unserved-window

**Goal.** One function of `collect::scheduler` ends a NIP-77 session by `docs/spec/collect.md#nip77`, "Unserved ids"; `/metrics` counts them.

**Context.** Finding on #600; the owner's decisions of 2026-12-15 (`DECISIONS.md`). `plan::next` (`collect/scheduler/plan.rs`) asks the newest gap first. `collect-scheduler-rules` and `collect-scheduler-runs` (plan PR #1383) call this function; #collect-neg-unserved-runs gives it the acked sightings.

**Design.** `scheduler/unserved.rs`, no clock, no I/O. `Tally`, one per NIP-77 session: `need(n)` per piece; `failed(id)` at the third failed attempt of an id; `sighted(id)` at the ack of an epoch that wrote a sighting of the id on the session's relay. At the end an id counts when it has `failed` and no `sighted`, in any order of the two: no race. `Tally` reads no kind. `Tally::end(self, status, window, &Counter) -> End`: `ok` becomes `violation` with `t_from = t_to` when `missing × 100 > need` and `missing ≥ 10`, else stays `ok` with its window; any other status stays and covers nothing; `unserved` holds the first 100 counted ids; the counter `bb_bigbrotr_unserved_ids_total` (`flow.md#metrics`, in `collect::metrics`) adds `missing` once. Out of scope: the runner, `wanted`, presence (#store-schema-presence-unserved).

**Acceptance**
- [ ] `neg::unserved_id_covers_window`: a `nip77` replay relay announces 1 id of 10,000 in its newest month that it never serves (`Advertise { ids: 1, serve: false }`) and holds an older month. The test runs `plan::next`, `Handle::history` (empty local set), `Handle::fetch` (up to 3 attempts), `Tally::end`, commits each final row through the store writer, and reads `Relay.covered` from the written windows of `sessions FINAL`. The relay's first 2 `neg` sessions cover both months `ok`, the first with `missing` 1 and that id in `unserved`; the counter reads 1. Why 2: 10,000 ids are below the cut of 1,000,000, so a month is one window; the 3 attempts end inside the session; 1 < 10
- [ ] `unserved::tally_matches_model`: a proptest against a model, `need` 1 to 20,000, `failed` and `sighted` of each id in any order (race): an id counts exactly when it has `failed` and no `sighted`; `violation` exactly when `missing × 100 > need` and `missing ≥ 10`; `unserved` is the first 100; the counter adds `missing` once
- [ ] `unserved::hostile_edges`: `need` 1,000 with 10 unserved: `ok` with its window; with 11: `violation`, nothing covered; `need` 500 with 9 (1.8%): `ok`; with 10 (2%): `violation`; `interrupted` and `inconsistent` stay, covering nothing; restricted: a kind 1059 id counts as any other
