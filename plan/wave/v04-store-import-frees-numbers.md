Title: A stopped import frees its open epoch numbers: the run that goes on, and maintain at each tick
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store, app
Depends on: #2004, v04-store-epoch-number

**Goal.** An import that was stopped inside a block does not hold the walk by arrival: its open number is freed as soon as no process of the run can write.

**Context.** `docs/spec/flow.md#epoch-number`, rule 3 (a number with no acknowledgement is released only after its writer has stopped). `docs/spec/data.md#writer-stopped`, "The import id": the writer of an import has stopped when no session holds its job lock `import:<run>` and no query with an import id of that run runs (`import_stopped(run)`, #2004). `docs/spec/data.md#import`, "A block is an epoch". `open_epoch::release`: #v04-store-epoch-number. The tick of `maintain`: `crates/bigbrotr/src/maintain.rs`.

**Design.** `Store::free_stopped_imports()`: for each writer `import:<run>` of `open_epoch`, one PostgreSQL transaction takes the job lock of the run with no wait; with the lock and `import_stopped(run)` it deletes the rows of that writer; else it leaves them. So no run starts between the check and the delete. `ImportWriter` calls the same release for its own run after its wait and before its first insert. `maintain` calls `free_stopped_imports` at each tick and logs one line for each run that it freed, with the numbers. Ordinary cases: no open row; a run that is running; two stopped runs; a run with the job row `done`. Out of scope: the numbers of collect (#v04-store-epoch-number).

**Acceptance**
- [ ] `import_writer::stopped_run_frees_its_numbers`: an open row of a run whose job lock is free and whose inserts have ended is deleted by `free_stopped_imports`; while a session holds the job lock of the run, the row stays
- [ ] `import_writer::run_that_goes_on_frees_first`: a run that goes on from its checkpoint with an open row of its earlier process deletes that row before its first insert, and its next block has a new number
- [ ] `maintain::tick_frees_stopped_imports`: after one tick of `maintain` with open rows of two stopped runs and of one running run, `open_epoch` holds only the row of the running one, and the log has one line for each freed run
