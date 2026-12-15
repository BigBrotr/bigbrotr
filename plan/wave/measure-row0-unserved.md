Title: Load test row 0 does not count as missing an id that an ok NIP-77 session counted unserved, and still finds every other missing id
Type: Task
Milestone: v0.2
Lane: measure
Depends on: #518

**Goal.** Row 0 of the load test judges an `ok` `neg` session as `docs/EXIT.md#load-test` row 0 and `docs/spec/flow.md#load-test` row 0 now say: an id with no sighting on its relay is not missing when the session counted it unserved.

**Context.** By the owner's decision of 2026-12-15 (`docs/spec/collect.md#nip77`, "Unserved ids"), a `neg` session ends `ok` with up to 1% of its need ids (or up to 9) announced and never served, with no sighting, counted in `missing`, the first 100 in `unserved`. The harness of #518 (PR #1376, `crates/replay/src/loadtest/row0.rs`) checks every `ok` history session strictly, so a correct build fails row 0 when a held id's 3 attempts end in silence under row 3.

**Design.** In the SQL of `row0::check`, per `ok` `neg` session: the ids of its window that the server announced and that have no sighting on its relay are exempt when they are at most its `missing` and, with `missing` ≤ 100, each in its `unserved`; else all of them count as missing. The 100 is the limit of the `unserved` list (`docs/spec/data.md#sessions`), no pass value of row 0: the cell of `docs/EXIT.md#load-test` cites it and does not repeat it, `pass::ROWS` row 0 keeps its two items (`missing`, `extra`), and `row0.rs` holds the limit as a constant of its own that names `data.md#sessions` (the harness is an oracle and shares no code with collect). The report line names the exempt ids: `0 missing · 0 extra · 1 unserved over 4 steps`. Out of scope: row 6 of the v0.2 table (`tests/acceptance`, the owner's).

**Acceptance**
- [ ] `loadtest::row0_exempts_unserved`: a planted `ok` `neg` row with `missing` 1 and `unserved` [E] over a window where the log says E was announced and no sighting of E exists: row 0 prints `0 missing` and `1 unserved`
- [ ] `loadtest::row0_unserved_hostile`: hostile: the same with `unserved` [F] (E not listed), or with `missing` 0, or with two ids lacking a sighting and `missing` 1: each prints `1 missing`; with `missing` 150, 100 ids in `unserved` and 2 others lacking a sighting: `0 missing`
- [ ] `loadtest::row0_finds_a_missing_copy` and `loadtest::pass_values_match_exit_md` pass unchanged, and an `interrupted` `neg` row with `unserved` [E] exempts nothing
