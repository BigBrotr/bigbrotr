Title: Every page of a walk has the window of the first, and a walk by arrival starts and ends at an instant
Type: Feature
Labels: critical
Milestone: v0.4
Lane: serve, store-schema
Depends on: v04-serve-filter-grammar

**Goal.** A service follows "everything that arrived since yesterday" from a date, and a walk that starts with `24h` or `now` reads one window on every page.

**Context.** `docs/spec/api.md#pagination` ("All pages of a walk have one window"), `#arrival` ("Where the walk starts"). Today `Filter::hash()` of `crates/query/src/filter.rs` takes the times in seconds, so page 2 of a span has another hash, and the walk by arrival starts at the first epoch (`crates/query/src/walk.rs`, #685). The PostgreSQL table `batch` has one row per epoch (15.8 M a year), the primary key `epoch` and no index on the time `w`; no code deletes a row.

**Design.** The hash takes a span and `now` as written and every other time as its instant; the cursor of such a filter holds `b`, the two instants of page 1, and a later page reads them there. `arrived_since` and `arrived_until` map an instant to an epoch by a search on the key of `batch`: `w` of the rows of the writer `collect` grows with the epoch, so about 24 key reads find it, and a step that lands on a row of an import moves to the next row of `collect`. The row function is in `crates/store/src/pg/rows/`; the schema does not change. `arrived_since=now` gives an empty page and a cursor; past `arrived_until` `next` is `null`. Ordinary cases: `arrived_since` before the first epoch; an instant inside a run of import rows; an epoch whose `w` equals the bound; a day as `arrived_until`. Out of scope: the cut of a statistics walk (#700); HTTP (#787).

**Acceptance**
- [ ] `arrival_starts_at_an_instant` (real engines): with epochs before, at and after an instant T, `arrived_since=T` gives every id of the epoch at T and of the later ones once and none of the earlier; `arrived_until=T` gives the epoch at T as its last and then `next` `null`; `now` gives no item and a cursor that brings the next epoch
- [ ] `walk::one_window`: page 2 of `--since 24h`, asked one hour later with the cursor of page 1, has the bounds of page 1 and its hash
- [ ] `arrival::epoch_search_is_bounded` (real engines): on a `batch` of 100,000 rows with a run of 500 import rows, the search of an instant inside the run reads at most 600 rows, and of an instant elsewhere at most 30
