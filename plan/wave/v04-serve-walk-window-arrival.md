Title: Every page of a walk has the window of the first, and a walk by arrival starts and ends at an instant
Type: Feature
Labels: critical
Milestone: v0.4
Lane: serve
Depends on: v04-serve-filter-grammar, v04-store-epoch-number, #2319, #2004

**Goal.** A service follows what arrived since a date, whoever wrote it, and a walk that starts with `24h` or `now` reads one window on every page.

**Context.** `docs/spec/api.md#pagination` ("All pages of a walk have one window"), `#arrival` ("Where the walk starts", "What an arrival is"), `docs/spec/flow.md#epoch-number`. Today `Filter::hash()` of `crates/query/src/filter.rs` takes the times in seconds, so page 2 of a span has another hash; the walk by arrival (#685, #2319) starts at the first epoch. An epoch number is the millisecond of its seal (#v04-store-epoch-number); a block of an import is an epoch with `by_arrival` rows (#2004).

**Design.** The hash takes a span and `now` as written and every other time as its instant; the cursor of such a filter holds `b`, the two instants of page 1, and a later page reads them there. `arrived_since` is a position: the first row whose epoch number is at or after the instant, with no read of `batch`. `arrived_since=now` gives an empty page and the cursor of the end. With `arrived_until`, `next` is `null` on the page that reaches the last epoch at or before it, once the end of the walk is at or after it. Cases: `arrived_since` before the first epoch; an epoch at the bound; a day as `arrived_until`. Out of scope: the cut of a statistics walk (#700); HTTP (#787).

**Acceptance**
- [ ] `arrival_starts_at_an_instant` (real engines): with epochs before, at and after an instant T, `arrived_since=T` gives every id of the epoch at T and of the later ones once, none of the earlier; `arrived_until=T` gives the epoch at T as its last, and `next` is `null` once a later epoch is acknowledged; `now` gives no item, and its cursor brings the next epoch; the same with T inside a run of import blocks, with T after the last epoch of collect, and on a record of an import alone
- [ ] `walk::one_window`: page 2 of `--since 24h`, asked one hour later with the cursor of page 1, has the bounds of page 1 and its hash
- [ ] `arrival_waits_for_an_open_epoch` (real engines, `bigbrotr query --sort arrived_ms`): the writer `import:7` has an open number, taken with `open_epoch::take`, and collect acknowledges two epochs above it; the walk gives no row above the open number; after the block is written and acknowledged, the walk gives its rows, then those of the two epochs, each id once
