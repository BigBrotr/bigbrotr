Title: A stopped writer frees its open epoch numbers: the import that goes on, and maintain for an import or a collect that nobody starts again
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store, app
Depends on: #2004, v04-store-epoch-number

**Goal.** A writer that was stopped inside an epoch does not hold the walk by arrival: its open number is freed once no process of it can write.

**Context.** `docs/spec/flow.md#epoch-number`, rule 3. `docs/spec/data.md#writer-stopped`: collect has stopped when no session holds its lock and no query with a chain id runs; an import, when no session holds its job lock `import:<run>` and no query with an import id of that run runs (`import_stopped(run)`, #2004). `docs/spec/collect.md#collect-fence`. `open_epoch::release`: #v04-store-epoch-number. The tick of `maintain`: `crates/bigbrotr/src/maintain.rs`.

**Design.** `Store::free_stopped_writers(now)` does one PostgreSQL transaction for each writer of `open_epoch`: it takes the lock of the writer with no wait, and with the lock and the rule of `writer-stopped` it deletes the rows of that writer; else it leaves them. For `collect` it runs only when `at_ms` of the `collect` part of the `governor` row is more than 10 minutes old, and it writes a new fence token in the transaction. `ImportWriter` calls the same release for its own run after its wait and before its first insert. `maintain` calls it at each tick and logs one line for each writer that it freed. Ordinary cases: no open row; a run that is running; two stopped runs; a run with the job row `done`. Out of scope: the release at the start of collect (#v04-store-epoch-number).

**Acceptance**
- [ ] `import_writer::stopped_run_frees_its_numbers`: an open row of a run whose job lock is free and whose inserts have ended is deleted by `free_stopped_writers`; while a session holds the job lock of the run, the row stays
- [ ] `import_writer::run_that_goes_on_frees_first`: a run that goes on from its checkpoint with an open row of its earlier process deletes that row before its first insert, and its next block has a new number
- [ ] `maintain::tick_frees_stopped_imports`: after one tick of `maintain` with open rows of two stopped runs and of one running run, `open_epoch` holds only the row of the running one, and the log has one line for each freed run
- [ ] `maintain::tick_frees_a_dead_collect`: with an open row of `collect`, a free collect lock and a heartbeat 11 minutes old in a `governor` row that a job's tick made new, one tick deletes the row, and a writer that had lost its session ends with `collect-fenced` at its next take; with a heartbeat 1 minute old, or with the lock held, the row and the token stay
