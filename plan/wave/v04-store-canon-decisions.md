Title: The store writes the user's alias decision for the next map version, and the map reload ages from the last version that loaded
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store
Depends on: #675

Replaces: #703

**Goal.** `store::canon` writes the user's alias decision, which the next daily step turns into a map version, and keeps the loaded version in a checkpoint that every load writes, so that neither a failed reload nor a crash in it loses a rebuild.

**Context.** `docs/spec/data.md#canonical`: a cycle or a chain over 8 steps maps to itself (`RelayMapCycle`); triggers 1 and 4 read the checkpoint of the job row `canon`, which an answered `SYSTEM RELOAD DICTIONARY` and a load outside the reload write (`LIFETIME(0)`: ClickHouse loads the newest version at its start). `docs/spec/census.md#alias-row`, `#scheme-pair`, `#alias-test`: the target row is locked and read again; `--none` gives `active`, health `unknown`, `recheck_at` now (#706).

**Design.** `canon::alias` and `canon::unalias`: one transaction for the `relay` row and its log row. `check_chains()` returns what `compute` maps to itself. `reload` writes `{version, at}` once answered. `daily` reads `max(version)`, then the written map up to it; if the dictionary equals it and the checkpoint holds another version or none, it writes `{version, at: now}`: trigger 1 counts from the first step that found the load. `daily` reloads on a newer `operator` row. Out of scope: the command and the rebuild (#705), the census side (#706).

**Acceptance**
- [ ] `canon::alias_writes_version`: `alias(A, B)` gives A `state = alias`, `alias_of = B`, `alias_method = operator` and one log row `operator`; the next `daily` writes a version one higher with A → B, and the old version stays
- [ ] `canon::alias_refusals`: another host or port, a `ws` target for a `wss` address, an alias target, and A = B change nothing (exit 2); an unknown URL is exit 4; `ws://h` and `ws://h/x` to `wss://h` pass
- [ ] `canon::chain_after_decision`: with C an alias of A, `alias(A, B)` maps C → B; `unalias(A)` maps C → A and sets `recheck_at` now, also two steps deep; `sightings` keeps its rows and checksums
- [ ] `canon::cycle_maps_to_self`: a cycle of 2 and a chain of 9 steps map to themselves, and `check_chains()` names them
- [ ] `canon::failed_reload_ages_nothing`, `canon::load_outside_reload` (fault injection): `daily` with a refused `canon_loader` writes V + 1 and no checkpoint, and the next `daily` reloads; when the dictionary loads V + 1 outside `reload` (the test's own `SYSTEM RELOAD DICTIONARY`), the next `daily` writes the checkpoint V + 1 once: a later `daily` keeps its `at` (`canon::daily_waits_seven_days` passes)
- [ ] Part of `docs/EXIT.md#v0.4` row 5: Relay map undo
