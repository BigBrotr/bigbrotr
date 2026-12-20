Title: The store writes the rows of an import run under its job lock, with src = N, import ids and a pause for a prune
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store
Depends on: v04-schema-stats-tables

**Goal.** `store` gives the import its one door to the record: a writer of one import run that writes `events` and `sightings` with `src = N` under the job lock `import:<N>`, gives each insert an import id, writes one `batch` row per block, and pauses while a prune holds `prune_pause`, so that `jobs::io::import` writes no row of the record itself.

**Context.** `docs/spec/code.md#dependency-rules` (only `store::Writer` writes events and sightings). `docs/spec/data.md#import`: `src = N`, `batch` rows with `writer = 'import:<id>'`, fsync off with one final sync, blocks of at most 1,000,000 rows. `docs/spec/data.md#writer-stopped`, "The import id": `import:<database>:<run>:<n>:<token>`, built and read by the store function of the chain ids; an import sends each insert only after a read on the session of its lock. `docs/spec/collect.md#prune-pause` step 3: the import takes its lock and writes its `running` job row before it reads `prune_pause`, reads it again before each block, and when it is held ends the block, frees its lock, waits, takes it again. `docs/spec/data.md#postgresql` (job lock, the checkpoint of a `running` row). `crates/store/src/writer.rs` writes `src = 0` only. The `imports` table and `import_id`: #v04-schema-stats-tables.

**Design.** `Store::import(run) -> ImportWriter`: takes the job lock, writes the job row, `block(rows)` (the pause read, the inserts with their import ids and `fsync_after_insert = 0`, the `batch` row and the checkpoint), `finish()` (`SYSTEM SYNC` of the written tables, the job row `done`). The seal time of a block, its `ins`, comes from a `Clock`, as in the chain, so a test seals blocks on a past day. The ids function of `writer-stopped` gains the import form and `import_stopped(run)`. Out of scope: parsing, admission and the counters (#v04-io-import-run), the prune's wait (#v04-ops-import-stopped).

**Acceptance**
- [ ] `import_writer::rows_and_batches`: two blocks give `events` and `sightings` rows with `src = N` equal to the input by the test's own SQL, two `batch` rows with `writer = 'import:<N>'`, and the job row `done`
- [ ] `import_writer::ids`: each insert of a run has its own import id, two parallel blocks get no code 216, and `import_stopped(run)` is false while one of them runs
- [ ] `import_writer::pauses_for_a_prune`: with `prune_pause` held between two blocks, the second waits, the job lock is free, and the block goes on after the unlock
- [ ] `import_writer::lost_session_sends_nothing` (fault injection): the backend of the lock session terminated before a block: no insert of that block lands, and the writer returns an error
