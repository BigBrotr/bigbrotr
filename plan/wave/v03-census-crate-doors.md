Title: The census crate joins the workspace, holds the census lock through store and stores one round per 5-minute slice
Milestone: v0.3
Lane: census, app
Locks: deps
Depends on: v03-store-census-doors, #562, #499, #553

Replaces: #563

**Goal.** `bigbrotr census` takes the census lock, stores each 5-minute round as a `rounds` row through the census writer and serves its metrics, and `bigbrotr census status` prints the v0.3 census document, with no engine client in `crates/census`.

**Context.** The work of #563 and its draft PR #1717, which stopped on rule 7 (`docs/spec/code.md#dependency-rules`); the doors are #v03-store-census-doors. `docs/spec/census.md#overview`, `docs/spec/code.md#roles` and `docs/spec/code.md#workspace`, `docs/spec/census.md#reading` and `docs/spec/cli.md#census` (`bigbrotr.census.status/1`, the v0.3 lines), `docs/spec/flow.md#metrics` (`bb_census_relays{state,health}`, `bb_census_last_round_timestamp_seconds`, `bb_census_canary_ok`). One census per database (`docs/spec/data.md#postgresql`). A round is a 5-min slice (start value), counted from 1 and never reset (`docs/spec/census.md#check-result`); a time with no `rounds` row judges nothing (`docs/spec/census.md#canary`). Writes go through the 10 s epochs of #562. Compose calls `bigbrotr health census` (`docs/spec/deploy.md#compose-yaml`).

**Design.** `crates/census` joins the workspace (lock `deps`); `bigbrotr_census::CensusCmd` holds the role and `census status` (one flatten line, lane app). `cycle::run(cfg, store)`: `Store::census_lock()`, then rounds numbered from `Store::last_round() + 1` on an injected clock, each closed at a slice boundary (`monitor` 1, `started`, `finished`, `canary`, `status`, `subjects`, `families`); `CensusLock::lost()` ends the role with exit 1. Until the canary exists a round is stored `ok`. `census status` renders `Store::census_status()`; a field of a later issue prints 0. `health census` exits 0 once the lock is held and a round is stored. `deploy/census.yaml` is the role's Compose piece. Out of scope: checks, judging, canary, refusals, validation; the v0.5 status lines.

**Acceptance**
- [ ] `cycle::second_census_exits_1`: a second `bigbrotr census` on the same database exits 1 with one stderr line while the first keeps running; the first exits 1 when its lock session is terminated
- [ ] `cycle::rounds_tile_time`: over 1 simulated hour `rounds` has 12 rows with `monitor` 1, each `started` equal to the `finished` before; a stop of 10 simulated minutes leaves a gap with no row, and the next run numbers on from the last stored round
- [ ] `status::counts_equal_registry`: on a seeded registry `bigbrotr census status --json` has `"format": "bigbrotr.census.status/1"` and counts by state and health equal to `SELECT state, health, count(*) FROM relay GROUP BY 1, 2`; the text has the v0.3 lines of `docs/spec/census.md#reading`
- [ ] The census metrics port serves `bb_census_relays`, `bb_census_last_round_timestamp_seconds` and `bb_census_canary_ok` with HELP lines, and `bigbrotr health census` exits 1 before the first stored round and 0 after it
- [ ] `deploy/census.yaml` exists, and `cargo test --locked -p bigbrotr-census` passes in `tools/gate full` (`docs/EXIT.md#v0.3` row 9: Census on replay relays; outage drill)
