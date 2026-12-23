Title: A new event of the last 48 h or of an open window takes no read of the body store
Type: Bug
Labels: correctness, critical
Milestone: v0.3
Lane: collect, store, app
Depends on: #2270, #2556, #2555, #2135

**Goal.** collect takes a miss in the dedupe map as a new event with no read, wherever the map is proven to hold the id of every stored body, and still writes no stored body again as new.

**Context.** Rule, order, numbers, rejected ways: `docs/spec/collect.md#proven-ranges`, `#dedupe-map`; `DECISIONS.md` "Proven ranges". The read took 1.76 of the 2.15 cores of ClickHouse on staging and never found a row (#2591). With a cold page cache a full queue passes the memory of the engine and is sent again with no end. Code: `crates/store/src/dedupe/`, `crates/store/src/writer/import.rs`, `crates/bigbrotr/src/collect/` (`admit.rs`, `history.rs`, `flow.rs`, `mod.rs`), `crates/bigbrotr/src/status/stages.rs`. Scripts: `/work/scratch/2591-study`.

**Design.** `Map::lookup` also takes `created_at`. One function of `store::dedupe` takes a range, streams the ids of `events` into the map in small steps (admission never waits for a whole load) and marks it proven: the live range, its next hours, a window whose count differs, every range after an import. The hold of #2135 for a history copy of the last 48 h (`Open::hold`) goes, with its sentence in `#dedupe-map`: the live range holds these ids, one rule; `flow.md#history-memory` counts them in the 48 h part. Out of scope: how a window is sized, the local sets, the audit (#755).

**Acceptance**
- [ ] `dedupe::proven_range_lacks_no_body` and `dedupe::live_range_moves`, as `#proven-ranges` states them. `dedupe::stored_without_sighting_is_known` keeps its three cases and its end (a sighting, no second body row); only the call of `lookup` and the answer after the window load change (`Known`, was `Unsure`)
- [ ] `collect::new_event_takes_no_read`, counted in `system.query_log`, also for a copy that comes while its window loads
- [ ] `collect::import_ends_the_proof` and `import_writer::waits_for_two_ticks`, also for a run that goes on after the pause of a prune
- [ ] The fallback statement is that of `#dedupe-map`: a test reads `pread` in its `Settings` in `system.query_log`. At 14 M events, with 5 and with 15 parts, the PR gives its CPU a key, its memory with 50,000 keys, and the CPU of the loads of one hour of staging (54 windows of 60 s in the live range, 2 months below it): under 1% of the reads of today for the same new events
- [ ] `status collect` prints `unproven` (`stages.dedupe.unproven_share`), equal to the count of a test with new events inside and outside the ranges
- [ ] Owner: after the merge the lead writes here `unproven` and the cores of the read on staging at 5 MB/s and at 20 MB/s
