Title: collect pauses while a prune removes bodies and resumes with a new dedupe map, so a copy that comes back after the prune brings its body
Type: Task
Labels: critical, correctness
Milestone: v0.3
Lane: collect
Depends on: prune-pauses-collect, #644

**Goal.** Beside a running collect, after `prune --before` ends `done`, a copy of a removed event brings its body, and no row of collect lands without its body.

**Context.** PR #1493 (#664) and the plan review of PR #1503. Decision: the `DECISIONS.md` row "A prune that removes bodies pauses collect". Spec: docs/spec/collect.md#prune-pause (steps 2, 4), docs/spec/collect.md#start-stop-crash (step 2, "An upgrade"), docs/spec/flow.md#move-order (item 5). Code: the pause of #644, `load_map` in `crates/bigbrotr/src/collect/mod.rs`.

**Design.** The governor tick reads `prune::pause_held` (#prune-pauses-collect) with the announcement. Held: the pause of #644 (stop reading, write every cold and held row and the last epoch, close every session at W), then close the writer, which frees the collect lock. Free again: open the writer, read `pause_held` again, drop the map, `load_map`, the scheduler with no open window, then the `pos` statement and step 6. Start step 2: a held pause after the lock closes the writer and waits. With an announcement too, resume when both are gone. Out of scope: the prune side; a writer that takes its lock again after a lost session (study #1500).

**Acceptance** (the collect role, the engines of compose.yaml, replay relays; by SQL)
- [ ] `collect::copy_after_prune_stores_its_body`: E of 2024-11 from relay A acknowledged; `prune --before 2025-01` to `done`; relay B sends E: `events` holds E, its sighting on B is written, `doctor` exits 0.
- [ ] `collect::cold_rows_go_before_the_drop`: a `Known` copy of E in the 2024-11 cold buffer (under 8,192 rows and 300 s) when the prune asks: written before the drop; `sightings_without_event` 0 at `done`.
- [ ] `collect::neg_session_open_across_the_pause` (race): a NIP-77 session of relay C on 2024-11 holds the `neg` sighting of E: it ends `interrupted`, no `neg` sighting of E lands after the drop; after the resume its window loads no removed id and E is fetched as new.
- [ ] `collect::start_waits_for_the_pause`: a start while `prune_pause` is held frees the collect lock and writes nothing; after `done` it goes on, and its first copy of E stores the body.
- [ ] Hostile and restricted: relay A sends E every 100 ms across the pause and the resume: one body row of E after `done` (`FINAL`), `doctor` exits 0; collect runs as its own users, no new grant.
- [ ] Fault injection: collect killed while paused: the prune ends `done`; the next start waits for no pause, and its first copy of E stores the body.
