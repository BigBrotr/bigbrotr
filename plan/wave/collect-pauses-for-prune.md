Title: collect pauses while a prune removes bodies and resumes with a new dedupe map, so a copy that comes back after the prune brings its body
Type: Task
Labels: critical, correctness
Milestone: v0.3
Lane: collect
Depends on: prune-pauses-collect, #644

**Goal.** After `prune --before` ends `done` beside a running collect, a copy of a removed event brings its body, also when collect lost its lock session during the prune.

**Context.** PR #1493 (#664); plan PR #1503. Spec: docs/spec/collect.md#prune-pause, docs/spec/collect.md#start-stop-crash, docs/spec/flow.md#move-order. Code: the pause of #644, `load_map` and `Shared.ids` in `crates/bigbrotr/src/collect/mod.rs`.

**Design.** The governor tick reads `prune::pause_held` with the announcement. Held: the pause of #644 (every cold and held row written), then close the writer, which frees the collect lock. `Writer::session_ids()` holds a second `Arc` of the lock connection (`Shared.ids`, cloned by every actor): every clone drops before the close, else the lock stays held; a `SessionIds::next` after the close would take the lock again and get `CollectFenced`, so none runs before the resume. Free again: open the writer, read `pause_held` again, `load_map` into a new map, no open window, the relay status rows as at a start, then the `pos` statement and step 6. Start step 2: a held pause after the lock closes the writer and waits. `CollectFenced` from the chain: exit 1 as on `CollectLocked`. Out of scope: the prune (#prune-pauses-collect).

**Acceptance** (through the collect role, by SQL)
- [ ] `collect::copy_after_prune_stores_its_body`: E of 2024-11 from relay A acknowledged; `prune --before 2025-01` to `done`; relay B sends E: `events` holds E, its sighting on B is written, `doctor` exits 0.
- [ ] `collect::cold_rows_go_before_the_drop`: a `Known` copy of E in the 2024-11 cold buffer when the prune asks: written before the drop; `sightings_without_event` 0.
- [ ] `collect::neg_session_open_across_the_pause` (race): a NIP-77 session holds the `neg` sighting of E: it ends `interrupted`, no `neg` sighting of E lands after the drop, and E is fetched as new after the resume.
- [ ] `collect::start_waits_for_the_pause`: a start while `prune_pause` is held frees the collect lock and writes nothing; after `done` its first copy of E stores the body. The same after a collect killed while paused.
- [ ] `collect::lost_lock_session_during_a_prune` (fault injection): E is `Known`, the relays quiet; the test ends the backend of the collect lock (`pg_terminate_backend`) when `pause_held` is true; relay B sends E after `done`. collect has paused, or exits 1 with `collect-fenced` and is started again; the copy of E stores its body, `doctor` exits 0.
- [ ] Hostile and restricted: relay A sends E every 100 ms across the pause: one body row of E after `done` (`FINAL`); no new grant.
