Title: The store writes the user's alias decision for the next map version, and the map reload ages from the last reload that loaded
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store
Depends on: #675

Replaces: #703

**Goal.** `store::canon` writes the user's alias decision as a registry transition with reason `operator`, which the next daily step turns into a map version, and counts the reload age from the last reload that loaded, so that an alias changes only the mapping and a failed reload delays nothing.

**Context.** `docs/spec/data.md#canonical`: every version kept; a cycle or a chain over 8 steps maps to itself (`RelayMapCycle`); reload trigger 4 (an operator decision since the last reload, `docs/spec/cli.md#relay`) and trigger 1, which counts from the last reload that `SYSTEM RELOAD DICTIONARY` answered, kept in the checkpoint of the job row `canon` (finding of 2026-12-19 on #703). `docs/spec/census.md#alias-row`, `#scheme-pair`, `#alias-test`: `--of` needs a relay that is no alias, inside the scope of an alias, else exit 2 (4 for an unknown URL); the target row is locked and read again; `--none` gives `active`, health `unknown` and `recheck_at` now (#706 needs it). Map: #675 (`crates/store/src/canon.rs`).

**Design.** `canon::alias(url, target)` and `canon::unalias(url)`: one transaction for the `relay` row and its `relay_state_log` row. `canon::check_chains()` returns the addresses that `compute` already maps to themselves. `canon::reload` writes `{version, at}` into the `canon` checkpoint once `SYSTEM RELOAD` answered; `daily` reads the age there and reloads on an `operator` log row newer than it. Out of scope: the command and the rebuild (#705), the census side (#706), the alias test (v0.5).

**Acceptance**
- [ ] `canon::alias_writes_version`: `alias(A, B)` gives A `state = alias`, `alias_of = B`, `alias_method = operator` and one `relay_state_log` row with reason `operator`; the next `daily` writes a version one higher in which A maps to B, and the old version stays
- [ ] `canon::alias_refusals`: another host or port, a `ws` target for a `wss` address, an alias target, and A = B change nothing (exit 2); an unknown URL is exit 4; `ws://h` and `ws://h/x` to `wss://h` are allowed
- [ ] `canon::chain_after_decision`: with C an alias of A, `alias(A, B)` leaves C `alias_of = A` and maps C → B; `unalias(A)` maps C → A and sets A `recheck_at` now
- [ ] `canon::cycle_maps_to_self`: a cycle of 2 and a chain of 9 steps (import decisions) map each address to itself, and `check_chains()` names them
- [ ] `canon::failed_reload_ages_nothing` (fault injection): `alias`, then `daily` with a refused `canon_loader`, writes no checkpoint; the next `daily` reloads; `sightings` is unchanged
- [ ] Part of `docs/EXIT.md#v0.4` row 5: Relay map undo
