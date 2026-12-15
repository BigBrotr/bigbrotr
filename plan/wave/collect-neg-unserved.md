Title: A NIP-77 session ends ok with its unserved ids counted, up to 1% of its need ids, so an id that a relay never serves no longer stops its history
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect

**Goal.** One function of `collect::scheduler` ends a NIP-77 session by `docs/spec/collect.md#nip77`, "Unserved ids": `ok` with its window while its unserved ids are at most 1% of its need ids, else `violation`; `/metrics` counts them.

**Context.** Finding on #600 (comment 7721343969); the owner's decision of 2026-12-15 (`DECISIONS.md`). On `dev`, `plan::next` (`crates/bigbrotr/src/collect/scheduler/plan.rs`) asks the newest gap first. `collect-scheduler-rules` (each third failed attempt) and `collect-scheduler-runs` (the final row) of plan PR #1383 call this function.

**Design.** `scheduler/unserved.rs`, no clock, no I/O. `Tally`, one per NIP-77 session: `need(n)` per piece; `failed(id)` at the third failed attempt of an id; `body(id)` when a body of an id of the session is admitted. An id counts only when its `failed` comes before every `body`. `Tally` reads no kind: the restricted set exempts no unserved id. `Tally::end(self, status, window, &Counter) -> End { status, window, missing, unserved }`: `ok` stays `ok` with its window when `missing × 100 ≤ need`, else becomes `violation` with `t_from = t_to`; any other status stays and covers nothing; `unserved` holds the first 100 counted ids; the counter `bb_bigbrotr_unserved_ids_total` (`docs/spec/flow.md#metrics`, registered in `collect::metrics`) adds `missing` once. Out of scope: the role's runner, the `wanted` rows, presence (#store-schema-presence-unserved).

**Acceptance**
- [ ] `neg::unserved_id_covers_window`: a `nip77` replay relay announces 1 id of 10,000 in its newest month that it never serves (`Advertise { ids: 1, serve: false }`) and holds an older month. The test runs `plan::next`, `Handle::history` (empty local set), `Handle::fetch` (up to 3 attempts), `Tally::end`, and puts each written window in `Relay.covered`. The relay's first 2 `neg` sessions cover both months `ok`, the first with `missing` 1 and that id in `unserved`; the counter reads 1. Why 2: 10,000 ids are below the cut of 1,000,000, so a month is one window; the 3 attempts end inside the session; 1 of 10,000 is 0.01%
- [ ] `unserved::tally_matches_model`: a proptest against a model, `need` 1 to 20,000, `failed` and `body` of each id in any order (race): an id counts exactly when its `failed` comes first; `ok` stays exactly when `missing × 100 ≤ need`; `unserved` is the first 100; the counter adds `missing` once
- [ ] `unserved::hostile_edges`: `need` 10,000 with 100 unserved: `ok` with its window; with 101: `violation`, nothing covered; `need` 50 with 1: `violation`; `interrupted` and `inconsistent` stay, covering nothing; a kind 1059 id counts as any other
