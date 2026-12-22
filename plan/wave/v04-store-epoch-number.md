Title: Every writer takes the number of its epoch in open_epoch at the seal, and the walk by arrival ends below the lowest open number
Type: Feature
Labels: critical
Milestone: v0.4
Lane: store, store-schema, app

**Goal.** The chain of collect and an import share one line of epoch numbers, on which no row lands at or below a position that a reader of `by_arrival` has passed.

**Context.** `docs/spec/flow.md#epoch-number` (the four rules, and why they hold), `docs/spec/data.md#postgresql` (`open_epoch`, `batch.epoch`), `docs/spec/collect.md#start-stop-crash` step 3.0, `docs/spec/flow.md#status`. Today `Writer::open` of `crates/store/src/writer.rs` reads the highest number of `batch` and `epoch_journal` once and counts in memory (`next_epoch`), so a second writer fails on the key of `batch`. `crates/bigbrotr/src/status/text.rs` prints the number as `epoch N` in a column of 17 characters.

**Design.** The PostgreSQL schema file gains `open_epoch`, edited in place. Row functions in `crates/store/src/pg/rows/open_epoch.rs`: `take(writer, seal_ms)` is one transaction, the advisory lock `epoch_number` and then one statement that computes the number and writes the row; `release(writer)`; `end_of_walk()` is one statement. The writer of collect takes the number when it seals an epoch, in place of its counter, with the seal time of its `Clock`. An epoch that is sent again keeps its number. The acknowledgement deletes the open row in its transaction. `Writer::complete_journal` ends with the release of the rows of `collect`. `status --stages` prints the last acknowledged epoch as the time of its seal. Tests that plant small `batch` numbers stay. Ordinary cases: the first epoch of an empty database; a seal in the millisecond of the epoch before; a clock behind the last number; an epoch with no body row. Out of scope: the numbers of an import (#2004); the release of a stopped import (#v04-store-import-frees-numbers); the walk that reads the end (#2319).

**Acceptance**
- [ ] `epoch::numbers_rise_across_writers` (real engines): two writers take numbers in turn, with clocks that differ and one that goes back; each number is above every `batch` and `open_epoch` number of that moment
- [ ] `epoch::end_of_walk`: a case table of `batch` and `open_epoch` rows (no row; only open rows; an open row below, between and above the acknowledged ones) gives the end of rule 4
- [ ] `chain::ack_frees_the_number`: after an acknowledged epoch of collect, `batch` has its number and `open_epoch` no row of it; a commit that failed leaves the row, and the epoch sent again has the same number; after `complete_journal` no row of `collect` is left
- [ ] `schema::tables_match_data_md` passes with `open_epoch`
- [ ] `status::chain_row_shows_the_seal_time`: with a last `batch` row of 10:42:08.212 UTC, `bigbrotr status --stages` prints `epoch 10:42:08Z` in the chain row
