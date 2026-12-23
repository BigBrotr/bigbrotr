Title: A new event of the last 48 h or of an open window takes no read of the body store
Type: Bug
Labels: correctness, critical
Milestone: v0.3
Lane: collect, store
Depends on: #2270, #2556, #2555

**Goal.** collect takes a miss in the dedupe map as a new event with no read, wherever the map is proven to hold the id of every stored body, and still writes no stored body again as new.

**Context.** Rule, order, numbers and rejected ways: `docs/spec/collect.md#proven-ranges`, `#dedupe-map`; `DECISIONS.md` "Proven ranges". The read took 1.76 of the 2.15 cores of ClickHouse on staging and never found a row (#2591). At a full month a full queue also needs more memory than the engine has, and is sent again with no end. Code: `crates/store/src/dedupe/` (`Map::lookup`, `expire`, `load_window`, `load_held`, `fallback::rows`), `crates/store/src/writer/import.rs` (`Store::import`, `wait_unlocked`), `crates/bigbrotr/src/collect/admit.rs` (`copy`, `next_read`, `tick`), `history.rs` (`open`), `flow.rs` (`tick`), `mod.rs` (`load_map`). Scripts of the study: `/work/scratch/2591-study` (`bench.py`, `gen.sh`, `fill_big.sh`).

**Design.** One function of `store::dedupe` takes a range, streams the ids of `events` into the map in small steps, so the admission stage never waits for a whole load, and marks it proven: the live range, its next day, a window whose count differs, every range after an import. `lookup` answers `New` for a miss in a proven range; the lower end of the live range moves only in `expire`. The signal "an import can write" is one statement of the store, read before the tick writes the `governor` row. The fallback statement also serves the chain and the import. Out of scope: how a window is sized, the local sets, the audit (#755).

**Acceptance**
- [ ] `dedupe::proven_range_lacks_no_body` and `dedupe::live_range_moves`, as `#proven-ranges` states them; `dedupe::stored_without_sighting_is_known` passes unchanged
- [ ] `collect::new_event_takes_no_read`: counted in `system.query_log`, also with a copy that comes while the window loads
- [ ] `collect::import_ends_the_proof`, `import_writer::waits_for_two_ticks`: also a run that goes on after the pause of a prune, and one killed in a block (no proof until its number is released)
- [ ] The fallback statement is that of `#dedupe-map`; the PR gives its CPU a key and its memory with 10, 300 and 20,000 keys at 14 M events, and the CPU of the loads for each new event: at most a quarter of the read of today, the same with 5 and with 15 parts
- [ ] Owner: after the merge the lead writes here the cores of the read on staging at 5 MB/s and at 20 MB/s
